use super::*;
use crate::ui::file_tree::{IgnoreRules, supported_document};
use std::{
    collections::{HashMap, HashSet},
    fs,
    sync::atomic::Ordering,
};
use tokio::sync::mpsc::Sender;

pub(super) struct OpenDoc {
    pub target: Target,
    pub title: String,
    pub source: Source,
}

pub(super) enum Source {
    Live(NativeWindowPort),
    Draft(crate::text_document::markdown_session::RecoveryCandidate),
    Saved,
    Unavailable,
}

impl OpenDoc {
    pub(super) fn search(
        &self,
        pattern: &Pattern,
        limit: usize,
        cancel: &AtomicBool,
        progress: crate::text_document::workspace_search::Progress<'_>,
    ) -> crate::text_document::TextDocumentResult<FileMatches> {
        match &self.source {
            Source::Live(port) => {
                port.manager
                    .scan_workspace_document(&port.owner, &port.document_id, pattern, limit, cancel, progress)
            }
            Source::Draft(draft) => draft.scan_workspace_draft(pattern, limit, cancel, progress),
            Source::Unavailable => Err(crate::text_document::TextDocumentError::new(
                "draft-unavailable",
                "草稿正文暂时不可用",
            )),
            Source::Saved => self.target.path.as_ref().map_or_else(
                || Ok(FileMatches::default()),
                |p| pattern.file(p, limit, cancel, progress),
            ),
        }
    }
}

#[derive(Default)]
pub(super) struct Batch {
    pub groups: Vec<Group>,
    pub files: usize,
    pub total: u64,
    pub failed: usize,
    pub preview: bool,
}

struct Scanner {
    pattern: Pattern,
    cancel: Arc<AtomicBool>,
    sender: Sender<Batch>,
    batch: Batch,
    last_send: Instant,
    remaining: usize,
}

impl Scanner {
    fn collect(
        &mut self,
        target: Target,
        title: String,
        result: crate::text_document::TextDocumentResult<FileMatches>,
    ) {
        match result {
            Ok(found) if found.total > 0 => {
                self.batch.files += 1;
                self.batch.total += found.total;
                self.remaining -= found.hits.len();
                if !found.hits.is_empty() {
                    self.batch.groups.push(Group {
                        target,
                        title,
                        found,
                        folded: false,
                    });
                }
            }
            Err(e) if e.code != "task-cancelled" => self.batch.failed += 1,
            _ => {}
        }
        if self.last_send.elapsed() >= Duration::from_millis(45) && (self.batch.files > 0 || self.batch.failed > 0) {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.sender.blocking_send(std::mem::take(&mut self.batch)).is_err() {
            self.cancel.store(true, Ordering::Release);
        }
        self.last_send = Instant::now();
    }

    fn document(&mut self, doc: OpenDoc) {
        let start = Instant::now();
        let mut preview = false;
        let result = doc.search(&self.pattern, self.remaining, &self.cancel, &mut |found| {
            if found.total == 0 {
                if preview {
                    let _ = self.sender.blocking_send(Batch::default());
                    preview = false;
                }
                return;
            }
            // 长文件先发布一屏；完成后以最终结果替换，避免每块重复克隆已显示的命中。
            if preview || found.hits.is_empty() || start.elapsed() < Duration::from_millis(60) {
                return;
            }
            let _ = self.sender.blocking_send(std::mem::take(&mut self.batch));
            let group = Group {
                title: doc.title.clone(),
                target: doc.target.clone(),
                folded: false,
                found: FileMatches {
                    total: found.total,
                    hits: found.hits.iter().take(64).cloned().collect(),
                },
            };
            preview = self
                .sender
                .blocking_send(Batch {
                    preview: true,
                    groups: vec![group],
                    ..Default::default()
                })
                .is_ok();
        });
        self.collect(doc.target, doc.title, result);
        if preview {
            self.flush();
        }
    }

    fn tree(&mut self, root: &Path, documents: Vec<OpenDoc>, respect_gitignore: bool) {
        let mut open_dirs: HashMap<PathBuf, Vec<OpenDoc>> = HashMap::new();
        for doc in documents {
            if let Some(parent) = doc
                .target
                .path
                .as_deref()
                .filter(|p| p.starts_with(root) && supported_document(p))
                .and_then(Path::parent)
            {
                open_dirs.entry(parent.to_owned()).or_default().push(doc);
            }
        }
        // 保留当前遍历分支的目录迭代器，不复制整个工作区文件列表。
        let mut stack = Vec::new();
        let mut directory = Some(root.to_path_buf());
        while !self.cancel.load(Ordering::Acquire) {
            if let Some(dir) = directory.take() {
                let disk_dir = if crate::webdav::is_remote(&dir) { crate::webdav::offline::local_path(&dir) } else { Ok(dir.clone()) };
                match (disk_dir.and_then(fs::read_dir), IgnoreRules::load(root, &dir, respect_gitignore)) {
                    (Ok(entries), Ok(rules)) => {
                        let mut visited = HashSet::new();
                        for doc in open_dirs.remove(&dir).unwrap_or_default() {
                            if self.cancel.load(Ordering::Acquire) {
                                return;
                            }
                            let Some(path) = &doc.target.path else {
                                continue;
                            };
                            let Some(name) = path.file_name() else {
                                continue;
                            };
                            if !rules.is_ignored(root, path, &name.to_string_lossy(), false)
                                && visited.insert(name.to_owned())
                            {
                                self.document(doc);
                            }
                        }
                        stack.push((entries, rules, visited));
                    }
                    _ => self.batch.failed += 1,
                }
            }
            let Some((entries, rules, visited)) = stack.last_mut() else {
                break;
            };
            let Some(entry) = entries.next() else {
                stack.pop();
                continue;
            };
            let Ok(entry) = entry else {
                self.batch.failed += 1;
                continue;
            };
            let name = entry.file_name();
            if visited.contains(&name) {
                continue;
            }
            let name = name.to_string_lossy();
            let Ok(kind) = entry.file_type() else {
                self.batch.failed += 1;
                continue;
            };
            if kind.is_dir() && name.starts_with('.') {
                continue;
            }
            let path = if crate::webdav::is_remote(root) { crate::webdav::document_path(&entry.path()) } else { entry.path() };
            if rules.is_ignored(root, &path, &name, kind.is_dir()) {
                continue;
            }
            #[cfg(windows)]
            if kind.is_dir() {
                use std::os::windows::fs::MetadataExt;
                match entry.metadata() {
                    Ok(meta) if meta.file_attributes() & (0x2 | 0x400) != 0 => continue,
                    Err(_) => {
                        self.batch.failed += 1;
                        continue;
                    }
                    _ => {}
                }
            }
            if kind.is_dir() {
                directory = Some(path);
                continue;
            }
            if !kind.is_file() || !supported_document(&path) {
                continue;
            }
            self.document(OpenDoc {
                target: Target {
                    path: Some(path),
                    document: None,
                },
                title: name.into_owned(),
                source: Source::Saved,
            });
        }
    }
}

pub(super) fn run(
    root: Option<PathBuf>,
    documents: Vec<OpenDoc>,
    pattern: Pattern,
    respect_gitignore: bool,
    cancel: Arc<AtomicBool>,
    sender: Sender<Batch>,
) {
    let mut scan = Scanner {
        pattern,
        cancel,
        sender,
        batch: Batch::default(),
        last_send: Instant::now() - Duration::from_secs(1),
        remaining: MAX_HITS,
    };
    if let Some(root) = root {
        scan.tree(&root, documents, respect_gitignore);
    } else {
        for doc in documents {
            if scan.cancel.load(Ordering::Acquire) {
                return;
            }
            scan.document(doc);
        }
    }
    if !scan.cancel.load(Ordering::Acquire) {
        scan.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gitignore_preference_controls_workspace_search() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        let dir = root.join("note");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("api.md"), "needle").unwrap();
        fs::write(dir.join("note.md"), "needle").unwrap();
        fs::write(root.join(".gitignore"), "note.md\n").unwrap();

        for enabled in [false, true] {
            let (sender, mut receiver) = tokio::sync::mpsc::channel(16);
            run(Some(root.to_path_buf()), Vec::new(), Pattern::new("needle", false, false).unwrap(), enabled, Arc::default(), sender);
            let mut names = HashSet::new();
            while let Some(batch) = receiver.blocking_recv() {
                assert_eq!(batch.failed, 0);
                names.extend(batch.groups.into_iter().map(|group| group.title));
            }
            assert!(names.contains("api.md"));
            assert_eq!(names.contains("note.md"), !enabled);
            assert_eq!(names.len(), if enabled { 1 } else { 2 });
        }
    }
}
