//! 有界图片资产扫描（当前文档 / 当前工作区）与系统回收站安全清理。
use crate::nomo_mark::native_port::NativeWindowPort;
use crate::nomo_mark::nomo_syntax::{front_matter_end, html_tag};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const MAX_DOC_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SCAN_FILES: usize = 4_000;
const MAX_ASSETS: usize = 1_500;
const MAX_OCCURRENCES_PER_ASSET: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Scope {
    Document,
    Workspace,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ImageKind {
    Local,
    Remote,
    Base64,
}

#[derive(Clone)]
pub(super) struct ImageOccurrence {
    pub doc_path: Option<PathBuf>,
    pub doc_title: String,
    pub doc_id: Option<String>,
    pub byte: u64,
    pub line: u64,
    pub raw_src: String,
}

#[derive(Clone)]
pub(super) struct ImageAsset {
    pub key: String,
    pub kind: ImageKind,
    pub name: String,
    pub display_path: String,
    pub resolved: Option<PathBuf>,
    pub local_path: Option<PathBuf>,
    pub exists: bool,
    pub file_bytes: Option<u64>,
    pub occurrences: Vec<ImageOccurrence>,
}

impl ImageAsset {
    pub(super) fn is_missing(&self) -> bool {
        self.kind == ImageKind::Local && !self.exists
    }

    pub(super) fn is_unused(&self) -> bool {
        self.kind == ImageKind::Local && self.exists && self.occurrences.is_empty()
    }
}

pub(super) struct OpenDocSnapshot {
    pub path: Option<PathBuf>,
    pub title: String,
    pub doc_id: String,
    pub port: NativeWindowPort,
    pub revision: u64,
}

pub(super) struct ScanInput {
    pub scope: Scope,
    pub root: Option<PathBuf>,
    pub active_doc: Option<OpenDocSnapshot>,
    pub open_docs: Vec<OpenDocSnapshot>,
}

pub(super) struct ScanResult {
    pub assets: Vec<ImageAsset>,
    pub truncated: bool,
}

fn is_markdown_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdx"))
}

fn normalize_key(path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| clean_path(path));
    let raw = canonical.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    if cfg!(windows) {
        stripped.replace('\\', "/").to_ascii_lowercase()
    } else {
        stripped.to_owned()
    }
}

fn clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

pub(super) fn display_relative(root: Option<&Path>, path: &Path) -> String {
    if let Some(root) = root {
        let norm_root = fs::canonicalize(root).unwrap_or_else(|_| clean_path(root));
        let norm_path = fs::canonicalize(path).unwrap_or_else(|_| clean_path(path));
        if let Ok(rel) = norm_path.strip_prefix(&norm_root) {
            return rel.to_string_lossy().replace('\\', "/");
        }
        if let Ok(rel) = path.strip_prefix(root) {
            return rel.to_string_lossy().replace('\\', "/");
        }
    }
    let raw = path.to_string_lossy();
    raw.strip_prefix(r"\\?\").unwrap_or(&raw).replace('\\', "/")
}

pub(super) fn relative_markdown_path(doc_dir: Option<&Path>, target: &Path) -> String {
    let raw = if let Some(base) = doc_dir {
        let base_c = fs::canonicalize(base).unwrap_or_else(|_| clean_path(base));
        let target_c = fs::canonicalize(target).unwrap_or_else(|_| clean_path(target));
        let base_parts: Vec<_> = base_c.components().collect();
        let target_parts: Vec<_> = target_c.components().collect();
        let common = base_parts
            .iter()
            .zip(target_parts.iter())
            .take_while(|(a, b)| a == b)
            .count();
        if common > 0 {
            let mut rel = PathBuf::new();
            for _ in common..base_parts.len() {
                rel.push("..");
            }
            for comp in &target_parts[common..] {
                rel.push(comp);
            }
            rel.to_string_lossy().replace('\\', "/")
        } else {
            display_relative(None, target)
        }
    } else {
        display_relative(None, target)
    };
    raw.replace(' ', "%20")
}

pub(super) fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn read_port_source(
    port: &NativeWindowPort,
    revision: u64,
    cancel: &AtomicBool,
) -> Option<String> {
    let status = port.status().ok()?;
    if status.revision != revision || status.byte_length == 0 {
        return Some(String::new());
    }
    let limit = status.byte_length.min(MAX_DOC_BYTES);
    let mut text = String::with_capacity(limit.min(256 * 1024) as usize);
    let mut cursor = 0u64;
    const CHUNK: u64 = 64 * 1024;
    while cursor < limit {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        let end = (cursor + CHUNK).min(limit);
        let window = port.read_window(revision, cursor..end).ok()?;
        let from = (cursor - window.from_byte) as usize;
        let to = (end - window.from_byte) as usize;
        if let Some(slice) = window.text.get(from..to) {
            text.push_str(slice);
        }
        cursor = end;
    }
    Some(text)
}

fn line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, byte) in source.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

fn line_number(starts: &[usize], byte: usize) -> u64 {
    starts.partition_point(|&s| s <= byte) as u64
}

/// 提取 Markdown 图片语法 `![alt](src)` 与 HTML `<img src="...">` 的字节位置、行号和源地址。
pub(super) fn extract_markdown_images(source: &str) -> Vec<(u64, u64, String)> {
    let fm_end = front_matter_end(source).unwrap_or(0);
    let starts = line_starts(source);
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_MATH;
    let body = &source[fm_end..];
    let images = crate::nomo_mark::image_paths::project(body, body, options);
    let parser = Parser::new_ext(&images.text, options);
    let mut out = Vec::new();
    let mut in_comment = false;
    let mut raw_element: Option<String> = None;
    let mut img_depth = 0usize;
    for (event, range) in parser.into_offset_iter() {
        let rel_range = images.original(range);
        let range = rel_range.start + fm_end..rel_range.end + fm_end;
        match event {
            Event::Start(Tag::Image { dest_url, .. }) => {
                if img_depth == 0 && raw_element.is_none() && !in_comment {
                    let line = line_number(&starts, range.start);
                    out.push((range.start as u64, line, dest_url.to_string()));
                }
                img_depth += 1;
            }
            Event::End(TagEnd::Image) => img_depth = img_depth.saturating_sub(1),
            Event::Html(_) | Event::InlineHtml(_) if img_depth == 0 => {
                let Some(html) = source.get(range.clone()) else {
                    continue;
                };
                let mut at = 0;
                while at < html.len() {
                    if in_comment {
                        let Some(end) = html[at..].find("-->") else {
                            break;
                        };
                        at += end + 3;
                        in_comment = false;
                        continue;
                    }
                    let Some(next) = html[at..].find('<') else {
                        break;
                    };
                    let start = at + next;
                    at = start + 1;
                    if raw_element.is_none() && html[start..].starts_with("<!--") {
                        in_comment = true;
                        at = start + 4;
                        continue;
                    }
                    if raw_element.is_some() && !html[start..].starts_with("</") {
                        continue;
                    }
                    let Some(tag) = html_tag(html, start) else {
                        continue;
                    };
                    at = tag.end;
                    if let Some(name) = &raw_element {
                        if tag.closing && &tag.name == name {
                            raw_element = None;
                        }
                    } else if !tag.closing {
                        match tag.name.as_str() {
                            "script" | "style" | "textarea" | "pre" | "code" => {
                                raw_element = Some(tag.name)
                            }
                            "img" => {
                                if let Some(src) = tag.attrs.get("src") {
                                    let decoded = html_escape::decode_html_entities(src).into_owned();
                                    let byte = range.start + start;
                                    let line = line_number(&starts, byte);
                                    out.push((byte as u64, line, decoded));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn base64_format_and_size(src: &str) -> (String, u64) {
    let header = src.split_once(',').map(|(h, _)| h).unwrap_or("");
    let fmt = header
        .strip_prefix("data:image/")
        .and_then(|rest| rest.split([';', '+']).next())
        .unwrap_or("img")
        .to_ascii_uppercase();
    let payload_len = src.split_once(',').map_or(0, |(_, b)| b.len() as u64);
    let approx_bytes = payload_len * 3 / 4;
    (fmt, approx_bytes)
}

fn register_occurrence(
    map: &mut BTreeMap<String, ImageAsset>,
    root: Option<&Path>,
    doc_path: Option<&Path>,
    doc_title: &str,
    doc_id: Option<&str>,
    byte: u64,
    line: u64,
    raw_src: &str,
    truncated: &mut bool,
) {
    let base_dir = doc_path.and_then(Path::parent);
    let occurrence = ImageOccurrence {
        doc_path: doc_path.map(Path::to_owned),
        doc_title: doc_title.to_owned(),
        doc_id: doc_id.map(str::to_owned),
        byte,
        line,
        raw_src: raw_src.to_owned(),
    };
    if crate::embedded_images::is_data(raw_src) {
        let resolved_key = crate::embedded_images::key(raw_src);
        let key = format!("data:{}", resolved_key.to_string_lossy());
        let (fmt, approx) = base64_format_and_size(raw_src);
        if let Some(asset) = map.get_mut(&key) {
            if asset.occurrences.len() < MAX_OCCURRENCES_PER_ASSET {
                asset.occurrences.push(occurrence);
            }
            return;
        }
        if map.len() >= MAX_ASSETS {
            *truncated = true;
            return;
        }
        map.insert(
            key.clone(),
            ImageAsset {
                key,
                kind: ImageKind::Base64,
                name: format!("Base64 ({fmt})"),
                display_path: format!("data:image/{}", fmt.to_ascii_lowercase()),
                resolved: Some(resolved_key),
                local_path: None,
                exists: true,
                file_bytes: Some(approx),
                occurrences: vec![occurrence],
            },
        );
        return;
    }

    let resolved = crate::images::resolve_source(raw_src, base_dir);
    let is_remote = raw_src.starts_with("http://")
        || raw_src.starts_with("https://")
        || resolved
            .as_ref()
            .is_some_and(|p| p.to_str().is_some_and(|s| s.starts_with("http://") || s.starts_with("https://")));
    if is_remote {
        let url_str = resolved
            .as_ref()
            .and_then(|p| p.to_str())
            .unwrap_or(raw_src)
            .to_owned();
        let key = format!("url:{url_str}");
        if let Some(asset) = map.get_mut(&key) {
            if asset.occurrences.len() < MAX_OCCURRENCES_PER_ASSET {
                asset.occurrences.push(occurrence);
            }
            return;
        }
        if map.len() >= MAX_ASSETS {
            *truncated = true;
            return;
        }
        let name = url::Url::parse(&url_str)
            .ok()
            .and_then(|u| {
                u.path_segments()
                    .and_then(|s| s.rev().find(|seg| !seg.is_empty()))
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| url_str.clone());
        map.insert(
            key.clone(),
            ImageAsset {
                key,
                kind: ImageKind::Remote,
                name,
                display_path: url_str.clone(),
                resolved: Some(PathBuf::from(url_str)),
                local_path: None,
                exists: true,
                file_bytes: None,
                occurrences: vec![occurrence],
            },
        );
        return;
    }

    // 本地图片（相对路径或绝对路径）
    let local_path = resolved.clone().or_else(|| {
        let decoded = crate::markdown::render::percent_decode(raw_src);
        let p = PathBuf::from(decoded);
        if p.is_absolute() {
            Some(p)
        } else {
            base_dir.map(|b| clean_path(&b.join(&p))).or(Some(p))
        }
    });
    let key = local_path
        .as_ref()
        .map(|p| format!("file:{}", normalize_key(p)))
        .unwrap_or_else(|| format!("raw:{raw_src}"));
    if let Some(asset) = map.get_mut(&key) {
        if asset.occurrences.len() < MAX_OCCURRENCES_PER_ASSET {
            asset.occurrences.push(occurrence);
        }
        return;
    }
    if map.len() >= MAX_ASSETS {
        *truncated = true;
        return;
    }
    let meta = local_path.as_ref().and_then(|p| fs::metadata(p).ok());
    let exists = meta.as_ref().is_some_and(|m| m.is_file());
    let file_bytes = meta.filter(|m| m.is_file()).map(|m| m.len());
    let name = local_path
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| raw_src.to_owned());
    let display_path = local_path
        .as_ref()
        .map(|p| display_relative(root.or(base_dir), p))
        .unwrap_or_else(|| raw_src.to_owned());
    map.insert(
        key.clone(),
        ImageAsset {
            key,
            kind: ImageKind::Local,
            name,
            display_path,
            resolved: exists.then(|| local_path.clone()).flatten(),
            local_path,
            exists,
            file_bytes,
            occurrences: vec![occurrence],
        },
    );
}

fn walk_workspace(
    root: &Path,
    cancel: &AtomicBool,
    images: &mut Vec<PathBuf>,
    markdowns: &mut Vec<PathBuf>,
    truncated: &mut bool,
) {
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Acquire) {
            return;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if cancel.load(Ordering::Acquire) {
                return;
            }
            visited += 1;
            if visited > MAX_SCAN_FILES {
                *truncated = true;
                return;
            }
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with('.')
                || matches!(
                    name_str.as_ref(),
                    "node_modules" | "target" | ".git" | ".artifacts" | "dist" | "build"
                )
            {
                continue;
            }
            let Ok(ft) = entry.file_type() else { continue; };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() {
                if crate::images::is_image_extension(&path) {
                    if images.len() < MAX_ASSETS {
                        images.push(path);
                    } else {
                        *truncated = true;
                    }
                } else if is_markdown_extension(&path) {
                    markdowns.push(path);
                }
            }
        }
    }
}

pub(super) fn run_scan(input: ScanInput, cancel: &AtomicBool) -> Option<ScanResult> {
    let mut map: BTreeMap<String, ImageAsset> = BTreeMap::new();
    let mut truncated = false;
    match input.scope {
        Scope::Document => {
            if let Some(doc) = &input.active_doc {
                let text = read_port_source(&doc.port, doc.revision, cancel)?;
                for (byte, line, src) in extract_markdown_images(&text) {
                    if cancel.load(Ordering::Acquire) {
                        return None;
                    }
                    register_occurrence(
                        &mut map,
                        input.root.as_deref(),
                        doc.path.as_deref(),
                        &doc.title,
                        Some(&doc.doc_id),
                        byte,
                        line,
                        &src,
                        &mut truncated,
                    );
                }
            }
        }
        Scope::Workspace => {
            let Some(root) = &input.root else {
                return Some(ScanResult {
                    assets: Vec::new(),
                    truncated: false,
                });
            };
            let mut disk_images = Vec::new();
            let mut md_files = Vec::new();
            walk_workspace(root, cancel, &mut disk_images, &mut md_files, &mut truncated);
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            // 先登记磁盘上的全部本地图片，后续交叉引用即可自动区分“已引用”与“未引用”。
            for path in disk_images {
                if cancel.load(Ordering::Acquire) {
                    return None;
                }
                let key = format!("file:{}", normalize_key(&path));
                let file_bytes = fs::metadata(&path).ok().map(|m| m.len());
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let display_path = display_relative(Some(root), &path);
                map.entry(key.clone()).or_insert_with(|| ImageAsset {
                    key,
                    kind: ImageKind::Local,
                    name,
                    display_path,
                    resolved: Some(path.clone()),
                    local_path: Some(path),
                    exists: true,
                    file_bytes,
                    occurrences: Vec::new(),
                });
            }
            // 已打开标签优先使用内存会话中的最新内容。
            let mut open_paths = HashSet::new();
            for doc in &input.open_docs {
                if cancel.load(Ordering::Acquire) {
                    return None;
                }
                if let Some(p) = &doc.path {
                    open_paths.insert(normalize_key(p));
                }
                let Some(text) = read_port_source(&doc.port, doc.revision, cancel) else {
                    continue;
                };
                for (byte, line, src) in extract_markdown_images(&text) {
                    register_occurrence(
                        &mut map,
                        Some(root),
                        doc.path.as_deref(),
                        &doc.title,
                        Some(&doc.doc_id),
                        byte,
                        line,
                        &src,
                        &mut truncated,
                    );
                }
            }
            for md_path in md_files {
                if cancel.load(Ordering::Acquire) {
                    return None;
                }
                if open_paths.contains(&normalize_key(&md_path)) {
                    continue;
                }
                let Ok(meta) = fs::metadata(&md_path) else {
                    continue;
                };
                if meta.len() > MAX_DOC_BYTES {
                    continue;
                }
                let Ok(text) = fs::read_to_string(&md_path) else {
                    continue;
                };
                let title = md_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                for (byte, line, src) in extract_markdown_images(&text) {
                    register_occurrence(
                        &mut map,
                        Some(root),
                        Some(&md_path),
                        &title,
                        None,
                        byte,
                        line,
                        &src,
                        &mut truncated,
                    );
                }
            }
        }
    }
    let mut assets: Vec<ImageAsset> = map.into_values().collect();
    // 排序：断链最前提醒 → 已引用 → 未引用，同组按文件名排序。
    assets.sort_by(|a, b| {
        let rank = |asset: &ImageAsset| -> u8 {
            if asset.is_missing() {
                0
            } else if !asset.occurrences.is_empty() {
                1
            } else {
                2
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Some(ScanResult { assets, truncated })
}

/// 仅将本地图片移入系统回收站/废纸篓，绝不执行不可逆硬删除。
pub(super) fn move_to_trash(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err("文件不存在或已被移除".into());
    }
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::{
            FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
            SHFILEOPSTRUCTW, SHFileOperationW,
        };
        use windows::core::PCWSTR;
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let raw = canonical.to_string_lossy();
        let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        let mut wide: Vec<u16> = clean.encode_utf16().collect();
        wide.push(0);
        wide.push(0); // SHFileOperationW 要求双 NUL 结尾。
        let mut op = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: PCWSTR(wide.as_ptr()),
            fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
            ..Default::default()
        };
        let code = unsafe { SHFileOperationW(&mut op) };
        if code == 0 && !op.fAnyOperationsAborted.as_bool() {
            Ok(())
        } else {
            Err(format!("移入回收站失败（错误码 {code}）"))
        }
    }
    #[cfg(target_os = "macos")]
    {
        let escaped = path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!("tell application \"Finder\" to delete POSIX file \"{escaped}\"");
        let status = std::process::Command::new("osascript")
            .args(["-e", &script])
            .status()
            .map_err(|e| format!("调用系统废纸篓失败：{e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err("移入系统废纸篓失败".into())
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let status = std::process::Command::new("gio")
            .arg("trash")
            .arg(path)
            .status()
            .or_else(|_| std::process::Command::new("trash-put").arg(path).status())
            .map_err(|e| format!("无法调用系统回收站（需要 gio 或 trash-cli）：{e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err("移入系统回收站失败".into())
        }
    }
}

/// 安全重命名同目录内的本地图片文件（不覆盖已有文件）。
pub(super) fn rename_local_file(old_path: &Path, raw_new_name: &str) -> Result<PathBuf, String> {
    let trimmed = raw_new_name.trim();
    if trimmed.is_empty() || trimmed.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) {
        return Err("文件名包含非法字符或为空".into());
    }
    let Some(parent) = old_path.parent() else {
        return Err("无法定位图片所在目录".into());
    };
    let mut new_name = trimmed.to_owned();
    if Path::new(&new_name).extension().is_none()
        && let Some(ext) = old_path.extension().and_then(|e| e.to_str())
    {
        new_name.push('.');
        new_name.push_str(ext);
    }
    let new_path = parent.join(&new_name);
    if new_path == old_path {
        return Ok(new_path);
    }
    if new_path.exists() {
        return Err(format!("目标文件已存在：{new_name}"));
    }
    fs::rename(old_path, &new_path).map_err(|e| format!("重命名失败：{e}"))?;
    Ok(new_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_265_scan_and_editor_agree_on_destinations_and_offsets() {
        use crate::nomo_mark::{image_properties::ImageProperties, parse::fixture};

        for (target, path, title) in [
            ("my photo.png", "my photo.png", ""),
            ("  my photo.png\t\"标题\"  ", "my photo.png", "标题"),
            ("图 片/第一  张 (2).jpg \"第 (一) 张\"", "图 片/第一  张 (2).jpg", "第 (一) 张"),
            ("../a b/shot(v1 (2)).png '标题'", "../a b/shot(v1 (2)).png", "标题"),
            ("./a b.png (说明)", "./a b.png", "说明"),
            (r"./a b/图\(1\).png", "./a b/图(1).png", ""),
            (r"./a\ b/my\ photo\ 1.png", "./a b/my photo 1.png", ""),
            ("./A &amp; B/图.png", "./A & B/图.png", ""),
            ("./a%20b.png \"原题\"", "./a%20b.png", "原题"),
            ("<a b.png> '原题'", "a b.png", "原题"),
            ("a.png (原题)", "a.png", "原题"),
        ] {
            let image = format!("![图]({target})");
            let raw = format!("{image}{{width=75%}}");
            let source = format!("首行\r\n\r\n前{raw}后 ![二](b.png)");
            let start = source.find('!').unwrap();
            let second = source.rfind('!').unwrap();
            let parsed = fixture(&source);
            assert_eq!(&*parsed.source, source);
            let nodes: Vec<_> = parsed.nodes.iter().filter(|n| n.kind == "image")
                .map(|n| &source[n.source.clone()]).collect();
            assert_eq!(nodes, [image.as_str(), "![二](b.png)"]);
            let range = start..start + raw.len();
            let props = crate::nomo_mark::table_inline::image_properties(&parsed, &range)
                .unwrap_or_else(|| panic!("missing image at {range:?} in {source}"));
            assert_eq!((&*props.src, &*props.title, &*props.alt, &*props.width), (path, title, "图", "75%"));
            assert_eq!(ImageProperties::read(&raw).as_ref(), Some(&props));
            assert_eq!(props.write(&raw, true, "\r\n").unwrap(), raw);
            assert_eq!(extract_markdown_images(&source), [
                (start as u64, 3, path.to_owned()), (second as u64, 3, "b.png".to_owned())
            ], "{source}");
        }
    }

    #[test]
    fn issue_265_preserves_code_links_and_literal_text() {
        use crate::nomo_mark::parse::fixture;

        let literal = "![图](my photo.png)";
        let source = format!(
            "```md\n{literal}\n```\n\n    {literal}\n\n`{literal}` \\{literal} [链接](my photo.png) \
             [原链接](doc.md \"标题\") ![远程](https://example.org/my photo.png) ![未完](a b.png\n\n\
             [![真图](real photo.png)](index.md)"
        );
        let parsed = fixture(&source);
        let start = source.find("![真图]").unwrap();
        assert_eq!(extract_markdown_images(&source), [(start as u64, 9, "real photo.png".into())]);
        let images: Vec<_> = parsed.nodes.iter().filter(|n| n.kind == "image")
            .map(|n| &source[n.source.clone()]).collect();
        assert_eq!(images, ["![真图](real photo.png)"]);
        assert!(parsed.events.iter().any(|(e, _)| matches!(e, Event::Code(t) if t.as_ref() == literal)));
        assert_eq!(parsed.events.iter().filter(|(e, _)| matches!(e, Event::Text(t) if t.trim() == literal)).count(), 2);
        let links: Vec<_> = parsed.events.iter().filter_map(|(event, _)| match event {
            Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.as_ref()),
            _ => None,
        }).collect();
        assert_eq!(links, ["doc.md", "index.md"]);
    }

    #[test]
    fn issue_265_workspace_counts_each_spelling_of_the_same_local_image() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let folder = root.join("My Image.assets");
        fs::create_dir(&folder).unwrap();
        let path = folder.join("image-20260820230216064.png");
        image::RgbaImage::new(2, 2).save(&path).unwrap();
        for dest in [
            "./My%20Image.assets/image-20260820230216064.png",
            "<./My Image.assets/image-20260820230216064.png>",
            "./My Image.assets/image-20260820230216064.png",
        ] {
            let source = format!("![image-20260820230216064]({dest})");
            fs::write(root.join("note.md"), &source).unwrap();
            let result = run_scan(ScanInput {
                scope: Scope::Workspace, root: Some(root.to_owned()), active_doc: None, open_docs: vec![],
            }, &AtomicBool::new(false)).unwrap();
            assert!(!result.truncated);
            assert_eq!(result.assets.len(), 1, "{source}");
            let asset = &result.assets[0];
            assert_eq!(asset.local_path.as_ref(), Some(&path));
            assert_eq!(asset.occurrences.len(), 1, "{source} unused={}", asset.is_unused());
            assert!(!asset.is_unused() && !asset.is_missing());
        }
    }
}
