//! 快速入口只读取当前候选的短摘要，不为预览加载文档或触发云端同步。
use super::super::explorer_preview::content;
pub(super) use super::super::explorer_preview::content::{LIMIT, format_size, format_time};
use crate::ui::file_tree::supported_document;
use std::{fs, path::Path, time::SystemTime};

const ROWS: usize = 6;
// 即使目录中全是非文档文件，也只检查开头一小批条目。
const MAX_CHECKS: usize = 64;

pub(super) enum Content {
    File { excerpt: String, modified: Option<SystemTime>, size: Option<u64> },
    Folder { entries: Vec<(String, bool)>, more: bool },
}

pub(super) fn load(path: &Path, folder: bool, live: Option<&str>) -> Option<Content> {
    if !folder {
        let content::PreviewContent { excerpt, modified, size } = content::load(path, live)?;
        return Some(Content::File { excerpt, modified, size });
    }
    // 只列出已经落地的直属子项。完整的离线目录清单还包含待下载项，且会读完整个目录。
    let local;
    let dir = if crate::webdav::is_remote(path) {
        local = crate::webdav::offline::local_path(path).ok()?;
        local.as_path()
    } else {
        path
    };
    let mut entries = Vec::with_capacity(ROWS);
    let mut more = false;
    for (i, child) in fs::read_dir(dir).ok()?.enumerate() {
        if i == MAX_CHECKS {
            more = true;
            break;
        }
        let child = child.ok()?;
        let name = child.file_name();
        let label = name.to_string_lossy();
        if label.starts_with('.') { continue; }
        let kind = child.file_type().ok()?;
        if !kind.is_dir() && !(kind.is_file() && supported_document(Path::new(&name))) {
            continue;
        }
        if entries.len() == ROWS {
            more = true;
            break;
        }
        let label = label.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        entries.push((label, kind.is_dir()));
    }
    Some(Content::Folder { entries, more })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_preview_uses_live_markdown_and_saved_file_size() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("draft.md");
        fs::write(&path, "old").unwrap();
        let Some(Content::File { excerpt, size, .. }) = load(&path, false, Some("# **当前草稿**")) else {
            panic!("expected file preview");
        };
        assert_eq!(excerpt, "当前草稿");
        assert_eq!(size, Some(3));
    }

    #[test]
    fn folder_preview_only_shows_direct_children_and_limits_rows() {
        let fixture = tempfile::tempdir().unwrap();
        let dir = fixture.path();
        assert!(load(&dir.join("missing"), true, None).is_none());
        fs::create_dir(dir.join("笔记")).unwrap();
        for name in ["笔记/nested.md", "note.md", "image.png", ".nomo-sync-draft.md"] {
            fs::write(dir.join(name), "").unwrap();
        }
        let Some(Content::Folder { entries, more }) = load(dir, true, None) else {
            panic!("expected folder preview");
        };
        assert!(!more);
        assert_eq!(entries.len(), 2);
        assert!(entries.contains(&("笔记".into(), true)));
        assert!(entries.contains(&("note.md".into(), false)));
        for i in 0..5 {
            fs::write(dir.join(format!("{i}.txt")), "").unwrap();
        }
        let Some(Content::Folder { entries, more }) = load(dir, true, None) else {
            panic!("expected folder preview");
        };
        assert_eq!(entries.len(), 6);
        assert!(more);
    }
}
