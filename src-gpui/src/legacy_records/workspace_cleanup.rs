use super::{CONFIG_BYTES, config_bytes, decode_config};
use serde_json::Value;
use std::path::Path;

const RECOVERY: &str = "gpuiLegacyWorkspaceRecovery";

pub(super) fn is_workspace_key(key: &str) -> bool {
    key == "workspaceTabs" || key.starts_with("workspaceTabs:")
}

pub(super) fn readable_tab(tab: &Value) -> bool {
    if tab["draftId"].as_str().is_some_and(|id| !id.is_empty() && !super::valid_draft_id(id)) { return false; }
    ["nativePath", "fileName", "markdown", "draftId", "documentId"]
        .iter().any(|field| tab[*field].is_string())
}

// 损坏的布局可能仍把正文放在嵌套的标签里。恢复入口沿用原有的草稿身份和读取方式。
fn collect_drafts(value: &mut Value, drafts: &mut Vec<Value>) {
    match value {
        Value::Object(fields) => {
            if fields.get("markdown").is_some_and(Value::is_string)
                || fields.get("draftId").and_then(Value::as_str).is_some_and(super::valid_draft_id) {
                let mut tab = serde_json::Map::new();
                for name in ["id", "fileName", "nativePath", "markdown", "draftId"] {
                    if fields.get(name).is_some_and(Value::is_string) {
                        if name == "draftId" && !fields[name].as_str().is_some_and(super::valid_draft_id) { continue; }
                        tab.insert(name.into(), fields.remove(name).unwrap());
                    }
                }
                // 布局已不可用，不能假定内嵌正文与磁盘一致。
                tab.insert("dirty".into(), Value::Bool(true));
                drafts.push(Value::Object(tab));
            }
            for child in fields.values_mut() { collect_drafts(child, drafts); }
        }
        Value::Array(items) => {
            for child in items { collect_drafts(child, drafts); }
        }
        _ => {}
    }
}

fn has_text(value: &Value) -> bool {
    match value {
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => items.iter().any(has_text),
        Value::Object(fields) => fields.values().any(has_text),
        _ => false,
    }
}

fn rescue(value: &mut Value, drafts: &mut Vec<Value>, unreadable: &mut Vec<Value>) {
    collect_drafts(value, drafts);
    if has_text(value) { unreadable.push(value.take()); }
}

pub(super) fn take_recovered_tabs(config: &mut Value) -> Option<Value> {
    let tabs = config.get_mut("workspace")?.get_mut(RECOVERY)?.get_mut("tabs")?;
    tabs.is_array().then(|| tabs.take())
}

// 只调整启动历史。无法解码的原始数据可能含有唯一一份正文，单独隔离供人工找回。
fn clean(config: &mut Value) -> Result<usize, String> {
    let mut removed = 0;
    let mut drafts = Vec::new();
    let mut unreadable = Vec::new();
    for section in ["app", "workspace"] {
        let Some(settings) = config.get_mut(section).and_then(|s| s.get_mut("settings"))
            .and_then(Value::as_object_mut) else { continue };
        settings.retain(|key, entry| {
            let encoded = section == "app";
            if encoded && !is_workspace_key(key) { return true; }
            let mut decoded;
            let record = if encoded {
                match entry["value_json"].as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()) {
                    Some(value) => { decoded = value; &mut decoded }
                    None => {
                        collect_drafts(entry, &mut drafts);
                        unreadable.push(entry.take());
                        removed += 1;
                        return false;
                    }
                }
            } else { &mut *entry };
            let Some(tabs) = record.get_mut("tabs").and_then(Value::as_array_mut) else {
                rescue(record, &mut drafts, &mut unreadable);
                removed += 1;
                return false;
            };
            let before = tabs.len();
            let mut index = 0;
            let mut shifted = false;
            tabs.retain_mut(|tab| {
                let original = index;
                index += 1;
                if readable_tab(tab) {
                    // 早期无 id 草稿使用原数组下标生成恢复标记。
                    if shifted && !tab["id"].is_string() {
                        let workspace = if encoded { key.clone() } else { format!("workspaceTabs:{key}") };
                        tab["id"] = Value::String(format!("{workspace}:{original}"));
                    }
                    return true;
                }
                rescue(tab, &mut drafts, &mut unreadable);
                shifted = true;
                false
            });
            if before == tabs.len() { return true; }
            removed += before - tabs.len();
            if tabs.is_empty() {
                rescue(record, &mut drafts, &mut unreadable);
                return false;
            }
            if encoded { entry["value_json"] = Value::String(record.to_string()); }
            true
        });
    }
    if !drafts.is_empty() || !unreadable.is_empty() {
        let workspace = config.as_object_mut().ok_or("旧配置根节点无效")?
            .entry("workspace").or_insert_with(|| serde_json::json!({}));
        let recovery = workspace.as_object_mut().ok_or("无法保留旧工作区草稿")?
            .entry(RECOVERY).or_insert_with(|| serde_json::json!({}));
        let recovery = recovery.as_object_mut().ok_or("旧工作区草稿保留区无效")?;
        for (key, items) in [("tabs", drafts), ("unreadable", unreadable)] {
            if !items.is_empty() {
                recovery.entry(key).or_insert_with(|| Value::Array(Vec::new()))
                    .as_array_mut().ok_or("旧工作区草稿保留区无效")?.extend(items);
            }
        }
    }
    Ok(removed)
}

pub(super) fn load(root: &Path, persist: bool) -> Result<Value, String> {
    let original = config_bytes(root)?;
    let mut config = decode_config(original.as_deref())?;
    let removed = clean(&mut config)?;
    if removed == 0 || !persist { return Ok(config); }
    // 只在发布时占用设置写锁。其他版本若在此期间写入配置，放弃旧快照并留待重试。
    let lock = crate::settings::config_lock_file(root).map_err(|e| e.to_string())?;
    lock.try_lock().map_err(|e| format!("旧配置正在使用，稍后重试：{e}"))?;
    let path = root.join("config.json");
    if !std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?.is_file() {
        return Err("配置不是普通文件，原记录已保留".into());
    }
    let bytes = serde_json::to_vec(&config).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > CONFIG_BYTES { return Err("保留草稿后配置超过容量，原记录已保留".into()); }
    crate::file_system::write_file_atomically_checked(&path,
        |file| std::io::Write::write_all(file, &bytes).map_err(|e| e.to_string()),
        || if config_bytes(root)? == original { Ok(()) } else { Err("旧配置已变化，稍后重试".into()) })?;
    drop(lock);
    super::log_workspace(root, &format!("已清理 {removed} 条无法读取的工作区或标签记录"));
    Ok(config)
}
