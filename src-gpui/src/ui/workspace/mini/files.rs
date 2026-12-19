//! 独立的临时目录视图。关闭时释放快照和查询，只保留展开目录、滚动位置和上次的文档路径。
use super::*;
use crate::ui::file_tree::{self, Row, ScanError};
use gpui::EventEmitter;
use std::collections::HashSet;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use unicode_normalization::UnicodeNormalization;

const ROW: f32 = 32.0;
const MAX_RESULTS: usize = 2_000;

pub(super) enum FileChoice { Open(PathBuf), Dismiss }

#[derive(Default)]
pub(super) struct FilePosition {
    expanded: Vec<PathBuf>,
    current: Option<PathBuf>,
    offset: f32,
}

struct Work {
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}
impl Drop for Work {
    fn drop(&mut self) { self.cancel.store(true, Ordering::Release); }
}

#[derive(Default)]
struct Matches {
    rows: Vec<Row>,
    failed: usize,
    limited: bool,
}

// 只枚举名称，绝不读取正文。复用树的格式过滤、目录循环检测、忽略规则和离线目录。
fn search_names(root: &Path, query: &str, ignore: bool, cancel: &AtomicBool) -> Matches {
    let mut found = Matches::default();
    let mut pending = vec![root.to_path_buf()];
    let mut bytes = 0usize;
    while let Some(dir) = pending.pop() {
        if cancel.load(Ordering::Acquire) { break; }
        bytes = bytes.saturating_sub(dir.as_os_str().len() + 64);
        let snapshot = match file_tree::scan_directory_message(root, &dir, ignore, cancel) {
            Ok(snapshot) => snapshot,
            Err(ScanError::Cancelled) => break,
            Err(_) => { found.failed += 1; continue; }
        };
        let (entries, _) = snapshot.into_entries();
        let start = pending.len();
        for entry in entries.iter() {
            if cancel.load(Ordering::Acquire) { return found; }
            if entry.is_dir && entry.has_children {
                bytes += entry.path.as_os_str().len() + 64;
                pending.push(entry.path.clone());
            } else if !entry.is_dir && entry.search_name.contains(query) {
                bytes += entry.path.as_os_str().len() + entry.name.len() + entry.search_name.len() + 256;
                found.rows.push(Row { depth: 1, entry: entry.clone(), expanded: false, can_expand: false, loading: false });
            }
            if bytes >= file_tree::TREE_CACHE_BYTES || found.rows.len() >= MAX_RESULTS {
                found.limited = true;
                return found;
            }
        }
        pending[start..].reverse();
    }
    found
}

pub(super) struct MiniFiles {
    tree: FileTree,
    current: Option<PathBuf>,
    region: crate::ui::mini::MenuRegion,
    field: Entity<TextField>,
    _input: Subscription,
    scan: Option<Work>,
    failed: HashSet<PathBuf>,
    error: Option<SharedString>,
    search: Option<Work>,
    results: Option<Matches>,
    selected: usize,
    restore: Option<FilePosition>,
    scroll: UniformListScrollHandle,
    search_scroll: UniformListScrollHandle,
    drag: Option<f32>,
}

impl EventEmitter<FileChoice> for MiniFiles {}

impl MiniFiles {
    pub(super) fn new(mut tree: FileTree, current: Option<PathBuf>,
        mut position: FilePosition, region: crate::ui::mini::MenuRegion, cx: &mut Context<Self>) -> Self {
        let locale = ToolbarLocale::current(cx);
        let field = cx.new(|cx| {
            let mut field = TextField::new(locale.app_text("navigation.search"), cx);
            field.set_emoji_search_style(cx);
            field
        });
        let input = cx.subscribe(&field, |this, field, event, cx| {
            let field = field.read(cx);
            if field.is_composing() { return; }
            match event {
                FieldEvent::Cancel => cx.emit(FileChoice::Dismiss),
                FieldEvent::Submit { .. } => this.choose(this.selected, cx),
                FieldEvent::Changed => this.filter(field.content.trim().to_lowercase().nfc().collect(), cx),
            }
        });
        let root = tree.root.clone();
        for dir in position.expanded.drain(..).filter(|p| p.starts_with(&root)) {
            let _ = tree.expand_message(&dir);
        }
        if let Some(path) = &current && path.starts_with(&root) {
            for dir in path.ancestors().skip(1).take_while(|p| *p != root) {
                let _ = tree.expand_message(dir);
            }
        }
        let mut files = Self {
            tree, current, region, field, _input: input, scan: None, failed: HashSet::new(), error: None,
            search: None, results: None, selected: 0, restore: Some(position),
            scroll: UniformListScrollHandle::new(), search_scroll: UniformListScrollHandle::new(), drag: None,
        };
        files.load_next(cx);
        files
    }

    pub(super) fn search_focus(&self, cx: &App) -> gpui::FocusHandle {
        self.field.focus_handle(cx)
    }

    pub(super) fn position(&self) -> FilePosition {
        FilePosition {
            expanded: self.tree.refresh_paths(),
            current: self.current.clone(),
            offset: f32::from(self.scroll.0.borrow().base_handle.offset().y),
        }
    }

    fn load_next(&mut self, cx: &mut Context<Self>) {
        if self.scan.is_some() { return; }
        let root = self.tree.root.clone();
        let next = std::iter::once(&root).chain(self.tree.rows().iter()
            .filter(|r| r.expanded).map(|r| &r.entry.path))
            .find(|dir| !self.failed.contains(*dir) && self.tree.needs_load(dir)).cloned();
        let Some(dir) = next else {
            if let Some(position) = self.restore.take() {
                let index = self.current_row();
                if self.results.is_none() { self.selected = index.unwrap_or(0); }
                if position.current == self.current {
                    self.scroll.0.borrow().base_handle.set_offset(gpui::point(px(0.0), px(position.offset)));
                } else if let Some(index) = index {
                    self.scroll.scroll_to_item(index, ScrollStrategy::Center);
                }
            }
            return;
        };
        if !self.tree.begin_load(&dir, false) { return; }
        let ignore = cx.global::<Settings>().bool("respectGitIgnore");
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let path = dir.clone();
        let scan = cx.background_executor().spawn(async move {
            file_tree::scan_directory_message(&root, &path, ignore, &flag)
        });
        let task = cx.spawn(async move |this, cx| {
            let result = scan.await;
            let _ = this.update(cx, |files, cx| {
                files.scan = None;
                let selected = files.tree.rows().get(files.selected).map(|r| r.entry.path.clone());
                let outcome = match result {
                    Ok(snapshot) => files.tree.complete_load_message(&dir, snapshot),
                    Err(ScanError::Cancelled) => return,
                    Err(ScanError::Failed(error) | ScanError::DirectoryUnavailable(error)) => {
                        files.tree.cancel_load(&dir);
                        Err(error)
                    }
                };
                if let Err(message) = outcome {
                    files.failed.insert(dir);
                    files.error = Some(message.render(ToolbarLocale::current(cx)).into());
                }
                if files.results.is_none() && let Some(path) = selected {
                    files.selected = files.tree.rows().iter().position(|r| r.entry.path == path).unwrap_or(0);
                }
                files.load_next(cx);
                cx.notify();
            });
        });
        self.scan = Some(Work { cancel, _task: task });
    }

    fn filter(&mut self, query: String, cx: &mut Context<Self>) {
        self.search = None;
        self.drag = None;
        self.search_scroll = UniformListScrollHandle::new();
        if query.is_empty() {
            self.results = None;
            self.selected = self.current_row().unwrap_or(0);
        } else {
            self.selected = 0;
            self.results = Some(Matches::default());
            let root = self.tree.root.clone();
            let ignore = cx.global::<Settings>().bool("respectGitIgnore");
            let cancel = Arc::new(AtomicBool::new(false));
            let flag = cancel.clone();
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(120)).await;
                if flag.load(Ordering::Acquire) { return; }
                let worker_flag = flag.clone();
                let found = cx.background_executor().spawn(async move {
                    search_names(&root, &query, ignore, &worker_flag)
                }).await;
                let _ = this.update(cx, |files, cx| {
                    if flag.load(Ordering::Acquire) { return; }
                    files.results = Some(found);
                    files.search = None;
                    cx.notify();
                });
            });
            self.search = Some(Work { cancel, _task: task });
        }
        cx.notify();
    }

    fn current_row(&self) -> Option<usize> {
        let path = self.current.as_ref()?;
        self.tree.rows().iter().position(|row| &row.entry.path == path)
    }

    fn row(&self, index: usize) -> Option<Row> {
        match &self.results {
            Some(matches) => matches.rows.get(index).cloned(),
            None => self.tree.rows().get(index).cloned(),
        }
    }

    fn count(&self) -> usize {
        self.results.as_ref().map_or_else(|| self.tree.rows().len(), |matches| matches.rows.len())
    }

    fn handle(&self) -> &UniformListScrollHandle {
        if self.results.is_some() { &self.search_scroll } else { &self.scroll }
    }

    fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.row(index) else { return; };
        let path = &row.entry.path;
        if !row.entry.is_dir {
            cx.emit(FileChoice::Open(path.clone()));
            return;
        }
        if !row.can_expand && !row.expanded { return; }
        self.restore = None;
        self.selected = index;
        self.failed.remove(path);
        self.error = self.tree.toggle_message(path).err().map(|e| e.render(ToolbarLocale::current(cx)).into());
        self.load_next(cx);
        cx.notify();
    }

    fn key(&mut self, event: &gpui::KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mods = event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform || self.field.read(cx).is_composing() { return; }
        let count = self.count();
        if count == 0 { return; }
        let key = event.keystroke.key.as_str();
        let index = self.selected.min(count-1);
        let handle = self.handle().0.borrow().base_handle.clone();
        let offset = -f32::from(handle.offset().y);
        let bottom = offset + f32::from(handle.bounds().size.height);
        let off_screen = (index+1) as f32 * ROW <= offset || index as f32 * ROW >= bottom;
        let next = match key {
            "down" if off_screen => ((offset/ROW).ceil() as usize).min(count-1),
            "up" if off_screen => ((bottom/ROW).floor() as usize).saturating_sub(1).min(count-1),
            "down" => (index+1).min(count-1),
            "up" => index.saturating_sub(1),
            "left" | "right" if self.results.is_none() => {
                let rows = self.tree.rows();
                let row = &rows[index];
                if row.entry.is_dir && row.expanded == (key == "left") {
                    self.choose(index, cx);
                    index
                } else if key == "left" {
                    rows[..index].iter().rposition(|r| r.depth < row.depth).unwrap_or(index)
                } else if row.expanded && index+1 < count && rows[index+1].depth > row.depth {
                    index+1
                } else { index }
            }
            _ => return,
        };
        self.restore = None;
        self.selected = next;
        self.handle().scroll_to_item(next, ScrollStrategy::Nearest);
        cx.stop_propagation();
        cx.notify();
    }
}

mod view;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn mini_files_search_closed_folders_by_name_only_and_honor_tree_rules() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        for folder in ["周末/照片", "target", "private"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        fs::write(root.join(".gitignore"), "private/\n").unwrap();
        for path in ["周末/照片/Camera.md", "target/camera.md", "private/camera.md", "camera.png", "note.md"] {
            fs::write(root.join(path), "camera").unwrap();
        }
        let cancel = AtomicBool::new(false);
        let result = search_names(root, "camera", true, &cancel);
        assert_eq!(result.failed, 0);
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0].entry.path, root.join("周末/照片/Camera.md"));
        assert_eq!(search_names(root, "camera", false, &cancel).rows.len(), 2);
        cancel.store(true, Ordering::Release);
        assert!(search_names(root, "camera", false, &cancel).rows.is_empty());
    }
}
