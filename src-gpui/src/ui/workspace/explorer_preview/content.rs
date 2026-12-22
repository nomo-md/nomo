//! 文件树悬停只在后台读取页首，不创建文档会话，也不访问 Markdown 引用的资源。
use crate::ui::toolbar_i18n::ToolbarLocale;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use std::{fs, io::Read, path::Path, time::SystemTime};

pub(in crate::ui::workspace) const LIMIT: usize = 8192;
const MAX_CHARS: usize = 350;

pub(in crate::ui::workspace) struct PreviewContent {
    pub(in crate::ui::workspace) excerpt: String,
    pub(in crate::ui::workspace) modified: Option<SystemTime>,
    pub(in crate::ui::workspace) size: Option<u64>,
}

pub(in crate::ui::workspace) fn load(path: &Path, live: Option<&str>) -> Option<PreviewContent> {
    // WebDAV 仅解析已挂载的离线副本。不能用可能触发同步下载的 read_file。
    let local;
    let disk = if crate::webdav::is_remote(path) {
        local = crate::webdav::offline::local_path(path).ok();
        local.as_deref()
    } else {
        Some(path)
    };
    let decoded;
    let (source, metadata) = if let Some(live) = live {
        let metadata = disk.and_then(|p| fs::metadata(p).ok()).filter(fs::Metadata::is_file);
        (&live[..live.floor_char_boundary(live.len().min(LIMIT))], metadata)
    } else {
        let path = disk?;
        if !path.is_file() { return None; }
        let file = fs::File::open(path).ok()?;
        let metadata = file.metadata().ok()?;
        let mut bytes = Vec::new();
        file.take(LIMIT as u64).read_to_end(&mut bytes).ok()?;
        decoded = crate::ui::home::decode_head(&bytes);
        (decoded.as_str(), Some(metadata))
    };
    let plain;
    let text = if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")) {
        plain = markdown_text(source);
        plain.as_str()
    } else {
        source
    };
    let mut chars = text.trim().chars();
    let mut excerpt: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() { excerpt.push('…'); }
    Some(PreviewContent {
        excerpt,
        modified: metadata.as_ref().and_then(|m| m.modified().ok()),
        size: metadata.map(|m| m.len()),
    })
}

fn markdown_text(source: &str) -> String {
    let options = Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_MATH | Options::ENABLE_GFM | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_PLUSES_DELIMITED_METADATA_BLOCKS;
    let mut text = String::new();
    let mut metadata = false;
    for event in Parser::new_ext(source, options) {
        match event {
            Event::Start(Tag::MetadataBlock(_)) => metadata = true,
            Event::End(TagEnd::MetadataBlock(_)) => metadata = false,
            _ if metadata => continue,
            // 图片保留替代文字，链接只保留可见文本。
            Event::Text(value) | Event::Code(value) | Event::InlineMath(value) | Event::DisplayMath(value) => text.push_str(&value),
            Event::End(TagEnd::TableCell) => text.push(' '),
            Event::SoftBreak | Event::HardBreak | Event::Rule
            | Event::End(TagEnd::Heading(_) | TagEnd::Paragraph | TagEnd::Item | TagEnd::CodeBlock
                | TagEnd::TableRow | TagEnd::TableHead) => {
                if !text.ends_with('\n') { text.push('\n'); }
            }
            _ => {}
        }
        if text.len() > MAX_CHARS * 4 { break; }
    }
    text
}

pub(in crate::ui::workspace) fn format_size(size: u64) -> String {
    if size < 1024 { return format!("{size} B"); }
    let mut value = size as f64 / 1024.0;
    for unit in ["KB", "MB", "GB", "TB"] {
        if value < 1024.0 { return format!("{value:.1} {unit}"); }
        value /= 1024.0;
    }
    format!("{value:.1} PB")
}

pub(in crate::ui::workspace) fn format_time(modified: SystemTime, locale: ToolbarLocale) -> String {
    let pattern = match locale.code() {
        "en-US" => "%b %-d, %Y %H:%M",
        "ru-RU" => "%d.%m.%Y %H:%M",
        _ => "%Y年%-m月%-d日 %H:%M",
    };
    chrono::DateTime::<chrono::Local>::from(modified).format(pattern).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_shows_readable_lines_without_metadata_or_resource_paths() {
        let input = "---\ntitle: secret\n---\n# 正文\n\n**内容**和[链接](https://example.org)\n![照片](image.png)\n\n- [x] \x60完成\x60";
        assert_eq!(markdown_text(input).trim(), "正文\n内容和链接\n照片\n完成");
    }

    #[test]
    fn live_head_wins_and_footer_describes_the_saved_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("draft.MD");
        fs::write(&path, "old").unwrap();
        let content = load(&path, Some("# 新正文")).unwrap();
        assert_eq!(content.excerpt, "新正文");
        assert_eq!(content.size, Some(3));
        assert_eq!(content.modified, fs::metadata(&path).unwrap().modified().ok());
        assert_eq!(load(&path, Some("")).unwrap().excerpt, "");
        let missing = dir.path().join("missing.md");
        assert!(load(&missing, None).is_none());
        assert_eq!(load(&missing, Some("未保存")).unwrap().excerpt, "未保存");
    }

    #[test]
    fn bounded_read_ignores_the_tail_and_preserves_plain_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.txt");
        let head = "# **原样**";
        let input = format!("{head}{}界后文", " ".repeat(LIMIT - head.len() - 1));
        fs::write(&path, &input).unwrap();
        let content = load(&path, None).unwrap();
        assert_eq!(content.size, Some(input.len() as u64));
        assert_eq!(content.excerpt, head);
        let long = "中".repeat(MAX_CHARS + 1);
        assert_eq!(load(&path, Some(&long)).unwrap().excerpt, format!("{}…", "中".repeat(MAX_CHARS)));
    }

    #[test]
    fn footer_uses_local_time_and_compact_file_size() {
        use chrono::TimeZone;
        let local = chrono::Local.with_ymd_and_hms(2026, 10, 22, 17, 21, 0).unwrap();
        assert_eq!(format_time(local.into(), ToolbarLocale::fallback()), "2026年10月22日 17:21");
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(3686), "3.6 KB");
        assert_eq!(format_size(50 * 1024 * 1024), "50.0 MB");
    }
}
