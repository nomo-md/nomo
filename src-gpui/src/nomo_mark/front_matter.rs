//! 文档属性按原文读取，保存时仅定位模板日期的字节范围。
#[derive(Default)]
pub(crate) struct Metadata {
    pub title: String,
    pub status: String,
    pub created: String,
    pub updated: String,
    pub tags: Vec<String>,
    pub extra: usize,
    pub warning: bool,
}

fn scalar(value: &str) -> Option<String> {
    let value = value.trim();
    if value.starts_with('"') { return serde_json::from_str::<String>(value).ok(); }
    if let Some(value) = value.strip_prefix('\'').and_then(|value| value.strip_suffix('\'')) { return Some(value.replace("''", "'")); }
    if value.starts_with(['[', '{', '|', '>', '&', '*', '!']) { return None; }
    Some(value.split(" #").next().unwrap_or("").trim().to_owned())
}

fn date_range(raw: &str) -> Option<std::ops::Range<usize>> {
    let value = raw.trim_start_matches([' ', '\t']);
    let end = value.find([' ', '\t']).unwrap_or(value.len());
    let rest = value[end..].trim_start();
    if !rest.is_empty() && !rest.starts_with('#') { return None; }
    let token = &value[..end];
    let (date, quote_len) = match token.as_bytes().first() {
        Some(&q @ (b'\'' | b'"')) => (token.strip_prefix(q as char)?.strip_suffix(q as char)?, 1),
        _ => (token, 0),
    };
    if date.len() != 10 || !date.bytes().enumerate().all(|(i, b)| {
        if matches!(i, 4 | 7) { b == b'-' } else { b.is_ascii_digit() }
    }) { return None; }
    let start = raw.len() - value.len() + quote_len;
    Some(start..start + date.len())
}

/// 只匹配单行、顶层且唯一的 updated 日期。偏移指向日期本身，保留引号和行尾注释。
pub(super) fn updated_date_range(block: &str) -> Option<std::ops::Range<usize>> {
    let mut lines = block.split_inclusive('\n');
    let mut offset = lines.next()?.len();
    let mut found = None;
    let mut in_updated = false;
    for line in lines {
        let start = offset;
        offset += line.len();
        let line = line.trim_end_matches(['\r', '\n']);
        if matches!(line, "---" | "...") { break; }
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') { continue; }
        if trimmed.len() != line.len() {
            if in_updated { return None; } // 多行标量
            continue;
        }
        in_updated = false;
        let Some((key, value)) = line.split_once(':') else { continue; };
        if key.trim_end() != "updated" { continue; }
        if found.is_some() || !value.starts_with([' ', '\t']) { return None; }
        let date = date_range(value)?;
        let at = start + key.len() + 1;
        found = Some(at + date.start..at + date.end);
        in_updated = true;
    }
    found
}

pub(crate) fn read(raw: &str) -> Metadata {
    let mut out = Metadata::default();
    let mut tags = false;
    for line in raw.lines().skip(1) {
        let trim = line.trim();
        if matches!(trim, "---" | "...") { break; }
        if trim.is_empty() || trim.starts_with('#') { continue; }
        if tags && trim.starts_with("- ") {
            if let Some(tag) = scalar(&trim[2..]).filter(|value| !value.is_empty()) { out.tags.push(tag); }
            else { out.warning = true; }
            continue;
        }
        if line.starts_with([' ', '\t']) { if tags { out.warning = true; } continue; }
        tags = false;
        let Some((key, value)) = line.split_once(':') else { out.warning = true; continue; };
        let key = key.trim();
        if key == "tags" {
            tags = value.trim().is_empty();
            if tags { continue; }
            let value = value.trim();
            if let Some(list) = value.strip_prefix('[').and_then(|value| value.strip_suffix(']')) {
                // 引号内的逗号属于标签内容。
                let mut quote = None; let mut escaped = false; let mut start = 0;
                for (at, ch) in list.char_indices().chain(std::iter::once((list.len(), ','))) {
                    if escaped { escaped = false; continue; }
                    if quote == Some('"') && ch == '\\' { escaped = true; continue; }
                    if quote == Some(ch) { quote = None; }
                    else if quote.is_none() && matches!(ch, '\'' | '"') { quote = Some(ch); }
                    else if ch == ',' && quote.is_none() {
                        if let Some(tag) = scalar(&list[start..at]).filter(|value| !value.is_empty()) { out.tags.push(tag); }
                        else if !list[start..at].trim().is_empty() { out.warning = true; }
                        start = at + 1;
                    }
                }
                out.warning |= quote.is_some();
            } else if let Some(tag) = scalar(value) { if !tag.is_empty() { out.tags.push(tag); } }
            else { out.warning = true; }
            continue;
        }
        let target = match key {
            "title" => &mut out.title, "status" => &mut out.status,
            "created" | "date" => &mut out.created, "updated" => &mut out.updated,
            _ => { out.extra += 1; continue; }
        };
        if matches!(key, "created" | "date" | "updated") && let Some(range) = date_range(value) {
            *target = value[range].to_owned();
            continue;
        }
        if let Some(value) = scalar(value) { *target = value; } else { out.warning = true; }
    }
    out
}
