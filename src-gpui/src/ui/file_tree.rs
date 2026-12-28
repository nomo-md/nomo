//! 侧栏目录快照：后台按需读取，保留展开状态并限制目录缓存的总字节数。

use crate::settings::FileTreeSort;
use crate::ui::toolbar_i18n::UiMessage;
use icu_collator::options::{CollatorOptions, Strength};
use icu_collator::CollatorBorrowed;
use icu_locale_core::locale;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::SystemTime;
use unicode_normalization::UnicodeNormalization;

/// 缓存估算包含路径、名称、搜索键、Arc 和两份可见行索引；刷新时最多并存一份新快照。
pub const TREE_CACHE_BYTES: usize = 32 * 1024 * 1024;
const DIRECTORY_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
const EXPANDED_PATH_BYTES: usize = 2 * 1024 * 1024;
const IGNORE_FILE_BYTES: u64 = 256 * 1024;
const DOCUMENT_EXTENSIONS: &[&str] = &["md", "markdown", "txt", "json"];

static NAME_COLLATOR: LazyLock<CollatorBorrowed<'static>> = LazyLock::new(|| {
    let mut options = CollatorOptions::default();
    options.strength = Some(Strength::Secondary);
    CollatorBorrowed::try_new(locale!("zh-u-co-pinyin").into(), options)
        .expect("compiled ICU data includes Chinese pinyin collation")
});

#[derive(Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub resolved_path: Option<PathBuf>,
    pub name: String,
    pub search_name: String,
    pub is_dir: bool,
    pub has_children: bool,
    pub pending_download: bool,
}

impl Entry {
    /// 快照排序与目录二分查找共用同一顺序，比较结果相同的名称用原始路径区分。
    fn cmp_sibling(&self, is_dir: bool, name: &str, path: &Path) -> Ordering {
        is_dir.cmp(&self.is_dir)
            .then_with(|| NAME_COLLATOR.compare(&self.name, name))
            .then_with(|| self.path.as_path().cmp(path))
    }
}

#[derive(Clone)]
pub struct Row {
    pub depth: usize,
    pub entry: Arc<Entry>,
    pub expanded: bool,
    pub can_expand: bool,
    pub loading: bool,
}

struct CachedDirectory {
    snapshot: DirectorySnapshot,
    touched: u64,
}

pub struct DirectorySnapshot {
    entries: Arc<[Arc<Entry>]>,
    // 只有时间模式另存名称索引，供目录二分查找和恢复手动顺序。两份索引共享条目。
    by_name: Option<Arc<[Arc<Entry>]>>,
    sort: FileTreeSort,
    bytes: usize,
    unchanged_from: Option<Arc<[Arc<Entry>]>>,
}

impl DirectorySnapshot {
    fn named_entries(&self) -> &[Arc<Entry>] {
        self.by_name.as_deref().unwrap_or(&self.entries)
    }

    pub(crate) fn into_entries(self) -> (Arc<[Arc<Entry>]>, usize) {
        (self.entries, self.bytes)
    }

    /// 对比目录快照在后台执行，避免大目录的逐项比较占用界面线程。
    pub fn compare_previous(&mut self, previous: Option<Arc<[Arc<Entry>]>>) {
        self.unchanged_from = previous.filter(|entries| entries.as_ref() == self.entries.as_ref());
    }
}

#[derive(Debug)]
pub enum ScanError<E = String> {
    Cancelled,
    DirectoryUnavailable(E),
    Failed(E),
}

pub struct FileTree {
    pub root: PathBuf,
    pub inferred_from_file: bool,
    expanded: HashSet<PathBuf>,
    expanded_bytes: usize,
    children: HashMap<PathBuf, CachedDirectory>,
    cache_bytes: usize,
    clock: u64,
    loading: HashSet<PathBuf>,
    rows: Arc<[Row]>,
    order: Arc<super::home::library::TreeOrder>,
    sort: FileTreeSort,
}

impl FileTree {
    pub fn new(root: PathBuf) -> Self {
        let mut expanded = HashSet::new();
        expanded.insert(root.clone());
        Self {
            expanded_bytes: path_cost(&root),
            inferred_from_file: false,
            root,
            expanded,
            children: HashMap::new(),
            cache_bytes: 0,
            clock: 0,
            loading: HashSet::new(),
            rows: Arc::from([]),
            order: Arc::default(),
            sort: FileTreeSort::Name,
        }
    }

    pub fn root_name(&self) -> String {
        if let Some(name) = crate::webdav::root_name(&self.root) { return name; }
        self.root.file_name().map_or_else(
            || self.root.display().to_string(),
            |name| name.to_string_lossy().nfc().collect(),
        )
    }

    pub fn rows(&self) -> Arc<[Row]> {
        self.rows.clone()
    }

    pub(crate) fn set_order(&mut self, order: Arc<super::home::library::TreeOrder>) {
        if Arc::ptr_eq(&order, &self.order) { return; }
        self.order = order;
        if self.sort == FileTreeSort::Name { self.rebuild(); }
    }

    pub(crate) fn sort(&self) -> FileTreeSort { self.sort }

    /// 切换到时间排序时保留可见行，待后台逐目录替换。切回名称可直接复用索引。
    pub(crate) fn set_sort(&mut self, sort: FileTreeSort) -> bool {
        if self.sort == sort { return false; }
        self.sort = sort;
        if sort == FileTreeSort::Name {
            for directory in self.children.values_mut() {
                let snapshot = &mut directory.snapshot;
                if let Some(entries) = snapshot.by_name.take() {
                    let extra = std::mem::size_of_val(entries.as_ref());
                    snapshot.bytes -= extra;
                    self.cache_bytes -= extra;
                    snapshot.entries = entries;
                    snapshot.sort = sort;
                }
            }
            self.rebuild();
        }
        true
    }

    pub fn cached_entries(&self, path: &Path) -> Option<Arc<[Arc<Entry>]>> {
        self.children.get(path).filter(|dir| dir.snapshot.sort == self.sort).map(|dir| dir.snapshot.entries.clone())
    }

    pub(crate) fn cached_folder(&self, path: &Path) -> Option<&Entry> {
        let entries = self.children.get(path.parent()?)?.snapshot.named_entries();
        let name = path.file_name()?.to_string_lossy();
        let index = entries.binary_search_by(|entry| entry.cmp_sibling(true, &name, path)).ok()?;
        Some(&entries[index])
    }

    pub fn root_expanded(&self) -> bool {
        self.expanded.contains(&self.root)
    }

    pub fn toggle_root(&mut self) -> Result<bool, String> { self.toggle_root_message().map_err(String::from) }

    pub(crate) fn toggle_root_message(&mut self) -> Result<bool, UiMessage> {
        let root = self.root.clone();
        self.toggle_message(&root)
    }

    pub fn toggle(&mut self, path: &Path) -> Result<bool, String> { self.toggle_message(path).map_err(String::from) }

    pub(crate) fn toggle_message(&mut self, path: &Path) -> Result<bool, UiMessage> {
        if self.expanded.remove(path) {
            self.expanded_bytes = self.expanded_bytes.saturating_sub(path_cost(path));
            self.rebuild();
            return Ok(false);
        }
        let cost = path_cost(path);
        if self.expanded_bytes.saturating_add(cost) > EXPANDED_PATH_BYTES {
            return Err(UiMessage::new("tree.tooManyExpanded"));
        }
        self.expanded.insert(path.to_path_buf());
        self.expanded_bytes += cost;
        self.clock = self.clock.wrapping_add(1);
        if let Some(cached) = self.children.get_mut(path) { cached.touched = self.clock; }
        self.rebuild();
        Ok(true)
    }

    pub fn expand(&mut self, path: &Path) -> Result<(), String> { self.expand_message(path).map_err(String::from) }

    pub(crate) fn expand_message(&mut self, path: &Path) -> Result<(), UiMessage> {
        if !self.expanded.contains(path) {
            self.toggle_message(path)?;
        }
        Ok(())
    }

    pub fn collapse_all(&mut self) {
        let root_expanded = self.root_expanded();
        self.expanded.clear();
        if root_expanded { self.expanded.insert(self.root.clone()); }
        self.expanded_bytes = if root_expanded { path_cost(&self.root) } else { 0 };
        self.rebuild();
    }

    pub fn rename_subtree(&mut self, old: &Path, new: &Path) {
        let next_root = self.root.strip_prefix(old).ok().map(|suffix| {
            if suffix.as_os_str().is_empty() { new.to_path_buf() } else { new.join(suffix) }
        });
        let mut affected: Vec<_> = self.expanded.iter().filter(|path| path.starts_with(old)).cloned().collect();
        affected.sort_by_key(|path| usize::from(path != &self.root));
        for path in &affected {
            self.expanded.remove(path);
            self.expanded_bytes = self.expanded_bytes.saturating_sub(path_cost(path));
        }
        for path in affected {
            if let Ok(suffix) = path.strip_prefix(old) {
                let replacement = new.join(suffix);
                let cost = path_cost(&replacement);
                if self.expanded_bytes.saturating_add(cost) <= EXPANDED_PATH_BYTES {
                    self.expanded.insert(replacement);
                    self.expanded_bytes += cost;
                }
            }
        }
        let cached: Vec<_> = self.children.keys().filter(|path| path.starts_with(old)).cloned().collect();
        for path in cached {
            if let Some(directory) = self.children.remove(&path) { self.cache_bytes = self.cache_bytes.saturating_sub(directory.snapshot.bytes); }
        }
        if let Some(root) = next_root { self.root = root; }
        self.rebuild();
    }

    pub fn is_visible_directory(&self, path: &Path) -> bool {
        if !path.starts_with(&self.root) || !self.expanded.contains(path) {
            return false;
        }
        let mut cursor = path;
        while cursor != self.root {
            let Some(parent) = cursor.parent() else { return false; };
            if !self.expanded.contains(parent) { return false; }
            if self.cached_folder(cursor).is_none() { return false; }
            cursor = parent;
        }
        true
    }

    pub fn needs_load(&self, path: &Path) -> bool {
        !self.loading.contains(path)
            && self.children.get(path).is_none_or(|dir| dir.snapshot.sort != self.sort)
            && self.is_visible_directory(path)
    }

    pub fn begin_load(&mut self, path: &Path, force: bool) -> bool {
        if self.loading.contains(path)
            || (!force && self.children.get(path).is_some_and(|dir| dir.snapshot.sort == self.sort))
            || !self.is_visible_directory(path) {
            return false;
        }
        self.loading.insert(path.to_path_buf());
        if !self.children.contains_key(path) { self.rebuild(); }
        true
    }

    pub fn cancel_load(&mut self, path: &Path) {
        self.loading.remove(path);
        if !self.children.contains_key(path) { self.rebuild(); }
    }

    pub fn cancel_all_loads(&mut self) {
        if !self.loading.is_empty() { self.loading.clear(); self.rebuild(); }
    }

    pub(super) fn invalidate_snapshots(&mut self) {
        self.children.clear();
        self.cache_bytes = 0;
        self.loading.clear();
        self.rebuild();
    }

    pub fn loading(&self, path: &Path) -> bool {
        self.loading.contains(path) && !self.children.contains_key(path)
    }

    /// 仅刷新根目录与当前可见、已展开的目录，折叠分支保留展开记录但不后台扫描。
    pub fn refresh_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if self.root_expanded() { paths.push(self.root.clone()); }
        paths.extend(self.rows.iter().filter(|row| row.entry.is_dir && row.expanded).map(|row| row.entry.path.clone()));
        paths
    }

    pub fn complete_load(&mut self, path: &Path, snapshot: DirectorySnapshot) -> Result<(), String> {
        self.complete_load_message(path, snapshot).map_err(String::from)
    }

    pub(crate) fn complete_load_message(&mut self, path: &Path, mut snapshot: DirectorySnapshot) -> Result<(), UiMessage> {
        self.loading.remove(path);
        if snapshot.sort != self.sort || !self.is_visible_directory(path) {
            self.rebuild();
            return Ok(());
        }
        if snapshot.unchanged_from.take().is_some_and(|previous| {
            self.children.get(path).is_some_and(|cached| Arc::ptr_eq(&cached.snapshot.entries, &previous))
        }) {
            self.clock = self.clock.wrapping_add(1);
            if let Some(cached) = self.children.get_mut(path) { cached.touched = self.clock; }
            return Ok(());
        }
        let old = self.children.get(path).map_or(0, |entry| entry.snapshot.bytes);
        while self.cache_bytes.saturating_sub(old).saturating_add(snapshot.bytes) > TREE_CACHE_BYTES {
            let victim = self.children.iter()
                .filter(|(candidate, _)| candidate.as_path() != path && !self.is_visible_directory(candidate))
                .min_by_key(|(_, entry)| entry.touched)
                .map(|(candidate, _)| candidate.clone());
            let Some(victim) = victim else {
                self.rebuild();
                return Err(UiMessage::new("tree.cacheBudget").arg("size", "32 MiB"));
            };
            if let Some(entry) = self.children.remove(&victim) {
                self.cache_bytes = self.cache_bytes.saturating_sub(entry.snapshot.bytes);
            }
        }
        if let Some(previous) = self.children.remove(path) {
            self.cache_bytes = self.cache_bytes.saturating_sub(previous.snapshot.bytes);
        }
        self.clock = self.clock.wrapping_add(1);
        self.cache_bytes = self.cache_bytes.saturating_add(snapshot.bytes);
        self.children.insert(path.to_path_buf(), CachedDirectory { snapshot, touched: self.clock });
        self.rebuild();
        Ok(())
    }

    fn rebuild(&mut self) {
        let mut rows = Vec::new();
        if self.root_expanded() {
            self.walk(&self.root, 1, &mut rows);
        }
        self.rows = rows.into();
    }

    fn walk(&self, dir: &Path, depth: usize, rows: &mut Vec<Row>) {
        let Some(children) = self.children.get(dir) else { return; };
        let mut ordered;
        let entries = if self.sort == FileTreeSort::Name && self.order.0.contains_key(dir) {
            ordered = children.snapshot.entries.to_vec();
            self.order.sort(dir, &mut ordered, |entry| &entry.path);
            ordered.as_slice()
        } else { children.snapshot.entries.as_ref() };
        for entry in entries {
            let expanded = entry.is_dir && self.expanded.contains(&entry.path);
            // 展开目录以自己的子项快照为准；首次读取完成前保留收起入口。
            let can_expand = if expanded {
                self.children.get(&entry.path).is_none_or(|children| !children.snapshot.entries.is_empty())
            } else {
                entry.has_children
            };
            rows.push(Row {
                depth,
                entry: entry.clone(),
                expanded,
                can_expand,
                loading: self.loading(&entry.path),
            });
            if expanded {
                self.walk(&entry.path, depth + 1, rows);
            }
        }
    }
}

fn path_cost(path: &Path) -> usize {
    path.as_os_str().len().saturating_mul(2).saturating_add(96)
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), ScanError<UiMessage>> {
    if cancel.load(AtomicOrdering::Acquire) { Err(ScanError::Cancelled) } else { Ok(()) }
}

/// 单次扫描只持有一个有界快照；目录变更通过取消标记和调用方的代次失效。
pub fn scan_directory(root: &Path, dir: &Path, cancel: &AtomicBool) -> Result<DirectorySnapshot, ScanError> {
    scan_directory_message(root, dir, false, cancel).map_err(|error| match error {
        ScanError::Cancelled => ScanError::Cancelled,
        ScanError::DirectoryUnavailable(message) | ScanError::Failed(message) => ScanError::Failed(message.to_string()),
    })
}

pub(crate) fn scan_directory_message(root: &Path, dir: &Path, respect_gitignore: bool, cancel: &AtomicBool) -> Result<DirectorySnapshot, ScanError<UiMessage>> {
    scan_directory_sorted(root, dir, respect_gitignore, FileTreeSort::Name, cancel)
}

struct ScannedEntry {
    entry: Entry,
    cyclic: bool,
    modified: Option<SystemTime>,
}

// 时间仅在本次后台扫描内使用。先排名称，再稳定地按时间排序，同一时间或时间未知时保留拼音顺序。
fn sorted_snapshot(mut items: Vec<ScannedEntry>, bytes: usize, sort: FileTreeSort) -> DirectorySnapshot {
    items.sort_by(|a, b| a.entry.cmp_sibling(b.entry.is_dir, &b.entry.name, &b.entry.path));
    if sort == FileTreeSort::Name {
        let entries = items.into_iter().map(|item| Arc::new(item.entry)).collect();
        return DirectorySnapshot { entries, by_name: None, sort, bytes, unchanged_from: None };
    }

    let mut timed: Vec<_> = items.into_iter().map(|item| (Arc::new(item.entry), item.modified)).collect();
    let by_name = timed.iter().map(|(entry, _)| entry.clone()).collect();
    timed.sort_by(|(a, left), (b, right)| {
        b.is_dir.cmp(&a.is_dir).then_with(|| match (left, right) {
            (Some(l), Some(r)) if sort == FileTreeSort::ModifiedDescending => r.cmp(l),
            (Some(l), Some(r)) => l.cmp(r),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        })
    });
    let entries = timed.into_iter().map(|(entry, _)| entry).collect();
    DirectorySnapshot { entries, by_name: Some(by_name), sort, bytes, unchanged_from: None }
}

pub(crate) fn scan_directory_sorted(root: &Path, dir: &Path, respect_gitignore: bool, sort: FileTreeSort, cancel: &AtomicBool) -> Result<DirectorySnapshot, ScanError<UiMessage>> {
    check_cancel(cancel)?;
    let timed = sort != FileTreeSort::Name;
    let index_bytes = if timed { std::mem::size_of::<Arc<Entry>>() } else { 0 };
    if crate::webdav::is_remote(root) {
        let failed = |cause| ScanError::Failed(UiMessage::raw(cause));
        let dav = crate::webdav::offline::Offline::for_path(dir).map_err(failed)?;
        let list: Box<dyn Iterator<Item = (crate::webdav::Entry, Option<SystemTime>)>> = if timed {
            Box::new(dav.list_with_modified(dir).map_err(failed)?.into_iter())
        } else {
            Box::new(dav.list(dir, true).map_err(failed)?.into_iter().map(|item| (item, None)))
        };
        let mut entries = Vec::new();
        let mut bytes = path_cost(dir);
        for (item, modified) in list {
            check_cancel(cancel)?;
            let path = dir.join(&item.name);
            if !item.directory && !supported_document(&path) { continue; }
            let name = item.name;
            let search_name = name.to_lowercase().nfc().collect::<String>();
            bytes += path_cost(&path) + name.len() + search_name.len() + std::mem::size_of::<Entry>() + index_bytes + 128;
            if bytes > DIRECTORY_SNAPSHOT_BYTES { return Err(ScanError::Failed(UiMessage::new("tree.snapshotBudget").arg("size", "16 MiB"))); }
            let entry = Entry { path, resolved_path: None, name, search_name, is_dir: item.directory, has_children: item.directory, pending_download: item.pending };
            entries.push(ScannedEntry { entry, cyclic: false, modified });
        }
        return Ok(sorted_snapshot(entries, bytes, sort));
    }
    let iter = std::fs::read_dir(dir).map_err(|error| ScanError::DirectoryUnavailable(UiMessage::new("tree.readDirectory").arg("error", error)))?;
    let rules = IgnoreRules::load(root, dir, respect_gitignore)?;
    let mut entries = Vec::new();
    let mut bytes = path_cost(dir);
    let resolved_dir = dir.canonicalize().ok();
    let through_link = resolved_dir.as_ref().is_some_and(|resolved| resolved != dir);
    for item in iter {
        check_cancel(cancel)?;
        let item = item.map_err(|error| ScanError::Failed(UiMessage::new("tree.readEntry").arg("error", error)))?;
        let raw_name = item.file_name().to_string_lossy().into_owned();
        let path = item.path();
        let kind = item.file_type().map_err(|error| ScanError::Failed(UiMessage::new("tree.readType").arg("error", error)))?;
        let linked = kind.is_symlink();
        let metadata = if linked { std::fs::metadata(&path).ok() } else { None };
        let is_dir = if linked { metadata.as_ref().is_some_and(|metadata| metadata.is_dir()) } else { kind.is_dir() };
        let is_file = if linked { metadata.as_ref().is_some_and(|metadata| metadata.is_file()) } else { kind.is_file() };
        if rules.is_ignored(root, &path, &raw_name, is_dir) {
            continue;
        }
        if !is_dir && !(is_file && supported_document(&path)) {
            continue;
        }
        let resolved_path = (linked || through_link).then(|| path.canonicalize().ok()).flatten();
        let name: String = raw_name.nfc().collect();
        let search_name: String = name.to_lowercase().nfc().collect();
        let cyclic = linked && is_dir && resolved_path.as_ref().is_some_and(|target| {
            dir.ancestors().take_while(|ancestor| ancestor.starts_with(root))
                .any(|ancestor| ancestor.canonicalize().ok().as_ref() == Some(target))
        });
        bytes = bytes.saturating_add(path_cost(&path))
            .saturating_add(resolved_path.as_deref().map_or(0, path_cost))
            .saturating_add(name.len())
            .saturating_add(search_name.len())
            .saturating_add(std::mem::size_of::<Entry>() + 2 * std::mem::size_of::<Row>() + index_bytes + 64);
        if bytes > DIRECTORY_SNAPSHOT_BYTES {
            return Err(ScanError::Failed(UiMessage::new("tree.snapshotBudget").arg("size", "16 MiB")));
        }
        let modified = if timed {
            let metadata = if linked { metadata } else { item.metadata().ok() };
            metadata.and_then(|meta| meta.modified().ok())
        } else { None };
        let entry = Entry { path, resolved_path, name, search_name, is_dir, has_children: false, pending_download: false };
        entries.push(ScannedEntry { entry, cyclic, modified });
    }
    // 先释放父目录迭代器，再探测子目录，避免长时间占用目录句柄。
    for ScannedEntry { entry, cyclic, .. } in &mut entries {
        if entry.is_dir && !*cyclic { entry.has_children = has_visible_children(root, &entry.path, &rules, cancel)?; }
    }
    check_cancel(cancel)?;
    Ok(sorted_snapshot(entries, bytes, sort))
}

fn has_visible_children(root: &Path, dir: &Path, rules: &IgnoreRules, cancel: &AtomicBool) -> Result<bool, ScanError<UiMessage>> {
    let iter = match std::fs::read_dir(dir) {
        Ok(iter) => iter,
        // 保留展开入口，让用户在展开时看到明确的读取错误。
        Err(_) => return Ok(true),
    };
    for item in iter {
        check_cancel(cancel)?;
        let item = match item { Ok(item) => item, Err(_) => return Ok(true) };
        let name = item.file_name().to_string_lossy().into_owned();
        let path = item.path();
        let kind = match item.file_type() { Ok(kind) => kind, Err(_) => return Ok(true) };
        let metadata = if kind.is_symlink() { std::fs::metadata(&path).ok() } else { None };
        let is_dir = if kind.is_symlink() { metadata.as_ref().is_some_and(|value| value.is_dir()) } else { kind.is_dir() };
        let is_file = if kind.is_symlink() { metadata.as_ref().is_some_and(|value| value.is_file()) } else { kind.is_file() };
        if !rules.is_ignored(root, &path, &name, is_dir)
            && (is_dir || (is_file && supported_document(&path))) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn supported_document(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str())
        .is_some_and(|ext| DOCUMENT_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

struct IgnorePattern {
    value: String,
    negated: bool,
    directory_only: bool,
}

pub(super) struct IgnoreRules {
    patterns: Vec<IgnorePattern>,
}

impl IgnoreRules {
    pub(super) fn load(root: &Path, dir: &Path, respect_gitignore: bool) -> Result<Self, ScanError<UiMessage>> {
        let mut patterns: Vec<_> = [
            ".git/", ".hg/", ".svn/", "node_modules/", "target/", "dist/",
            "build/", "out/", "coverage/", ".next/", ".svelte-kit/", ".turbo/", ".cache/",
        ].into_iter().filter_map(parse_ignore).collect();
        if respect_gitignore {
            append_ignore_file(root, &mut patterns)?;
            if dir != root { append_ignore_file(dir, &mut patterns)?; }
        }
        Ok(Self { patterns })
    }

    pub(super) fn is_ignored(&self, root: &Path, path: &Path, name: &str, is_dir: bool) -> bool {
        let relative = path.strip_prefix(root).ok()
            .map(|value| value.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|| name.replace('\\', "/"));
        let mut ignored = false;
        for pattern in &self.patterns {
            if pattern.directory_only && !is_dir { continue; }
            let matched = if pattern.value.contains('/') {
                wildcard_match(&pattern.value, &relative) || relative.starts_with(&(pattern.value.clone() + "/"))
            } else {
                wildcard_match(&pattern.value, name)
            };
            if matched { ignored = !pattern.negated; }
        }
        ignored
    }
}

fn append_ignore_file(dir: &Path, patterns: &mut Vec<IgnorePattern>) -> Result<(), ScanError<UiMessage>> {
    let mut file = match std::fs::File::open(dir.join(".gitignore")) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(ScanError::Failed(UiMessage::new("tree.readIgnore").arg("error", error))),
    };
    let mut bytes = Vec::new();
    file.by_ref().take(IGNORE_FILE_BYTES + 1).read_to_end(&mut bytes)
        .map_err(|error| ScanError::Failed(UiMessage::new("tree.readIgnore").arg("error", error)))?;
    if bytes.len() as u64 > IGNORE_FILE_BYTES {
        return Err(ScanError::Failed(UiMessage::new("tree.ignoreBudget").arg("size", "256 KiB")));
    }
    let text = String::from_utf8(bytes).map_err(|error| ScanError::Failed(UiMessage::new("tree.ignoreEncoding").arg("error", error)))?;
    patterns.extend(text.lines().filter_map(parse_ignore));
    Ok(())
}

fn parse_ignore(line: &str) -> Option<IgnorePattern> {
    let mut value = line.trim();
    if value.is_empty() || value.starts_with('#') { return None; }
    let negated = value.starts_with('!');
    if negated { value = value.trim_start_matches('!').trim(); }
    if value.is_empty() { return None; }
    let directory_only = value.ends_with('/');
    let value = value.trim_start_matches('/').trim_end_matches('/').replace('\\', "/");
    (!value.is_empty()).then_some(IgnorePattern { value, negated, directory_only })
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern = pattern.as_bytes();
    let text = text.as_bytes();
    let (mut p, mut t, mut star, mut after_star) = (0, 0, None, 0);
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            p += 1;
            after_star = t;
        } else if let Some(index) = star {
            p = index + 1;
            after_star += 1;
            t = after_star;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' { p += 1; }
    p == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(tree: &FileTree) -> Vec<String> {
        tree.rows().iter().map(|row| row.entry.name.clone()).collect()
    }

    #[test]
    fn time_sort_breaks_ties_by_name_and_keeps_unknown_times_last() {
        let entry = |name: &str, is_dir, seconds: Option<u64>| ScannedEntry {
            entry: Entry {
                path: name.into(), resolved_path: None, name: name.into(), search_name: name.into(),
                is_dir, has_children: false, pending_download: seconds.is_none(),
            },
            cyclic: false,
            modified: seconds.map(|s| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s)),
        };
        for (sort, expected) in [
            (FileTreeSort::ModifiedDescending, ["folder", "new.md", "阿.md", "中.md", "a.md"]),
            (FileTreeSort::ModifiedAscending, ["folder", "阿.md", "中.md", "new.md", "a.md"]),
        ] {
            let snapshot = sorted_snapshot(vec![
                entry("中.md", false, Some(1)), entry("a.md", false, None),
                entry("阿.md", false, Some(1)), entry("folder", true, None), entry("new.md", false, Some(2)),
            ], 1024, sort);
            assert_eq!(snapshot.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn time_sort_refreshes_changed_rows_preserves_lookup_and_rejects_stale_results() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        let folder = root.join("z");
        std::fs::create_dir(&folder).unwrap();
        std::fs::create_dir(root.join("a")).unwrap();
        // 只重扫文件时间可控的子目录，避免两个新建目录本身的时间影响行复用断言。
        let set_time = |file: &str, seconds: u64| {
            let path = folder.join(file);
            let time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000 + seconds);
            std::fs::File::options().create(true).write(true).truncate(false).open(path).unwrap().set_modified(time).unwrap();
        };
        set_time("inside.md", 50);
        set_time("a.md", 10);
        set_time("b.md", 20);
        let scan = |dir: &Path, sort| scan_directory_sorted(root, dir, false, sort, &AtomicBool::new(false)).unwrap();
        let mut tree = FileTree::new(root.to_owned());
        let desc = FileTreeSort::ModifiedDescending;
        assert!(tree.set_sort(desc));
        tree.complete_load_message(root, scan(root, desc)).unwrap();
        assert!(tree.cached_folder(&folder).is_some());
        tree.expand(&folder).unwrap();
        tree.complete_load_message(&folder, scan(&folder, desc)).unwrap();
        let files = |tree: &FileTree| names(tree).into_iter().filter(|s| s.ends_with(".md")).collect::<Vec<_>>();
        assert_eq!(files(&tree), ["inside.md", "b.md", "a.md"]);
        let previous = tree.rows();
        let refresh = |tree: &mut FileTree| {
            let mut snapshot = scan(&folder, desc);
            snapshot.compare_previous(tree.cached_entries(&folder));
            tree.complete_load_message(&folder, snapshot).unwrap();
        };
        set_time("b.md", 30);
        refresh(&mut tree);
        assert!(Arc::ptr_eq(&previous, &tree.rows()), "时间变动但顺序不变时复用行");
        set_time("a.md", 40);
        refresh(&mut tree);
        assert_eq!(files(&tree), ["inside.md", "a.md", "b.md"]);

        tree.toggle(&folder).unwrap();
        tree.set_sort(FileTreeSort::ModifiedAscending);
        tree.complete_load_message(root, scan(root, tree.sort())).unwrap();
        tree.expand(&folder).unwrap();
        assert!(tree.needs_load(&folder), "折叠时跳过的目录应按新模式补扫");
        assert!(tree.begin_load(&folder, false));
        let late = scan(&folder, tree.sort());
        tree.set_sort(FileTreeSort::Name);
        tree.complete_load_message(&folder, late).unwrap();
        assert_eq!(names(&tree), ["a", "z", "a.md", "b.md", "inside.md"]);
        assert!(tree.children.values().all(|dir| dir.snapshot.by_name.is_none()));
        assert_eq!(tree.cache_bytes, tree.children.values().map(|dir| dir.snapshot.bytes).sum::<usize>());
        assert!(!tree.set_sort(FileTreeSort::Name));
    }

    #[test]
    fn gitignore_preference_controls_local_directory_scan() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        let dir = root.join("note");
        std::fs::create_dir_all(dir.join("node_modules")).unwrap();
        for name in ["api.md", "api-other.md", "note.md", "local.md"] {
            std::fs::write(dir.join(name), "# Test").unwrap();
        }
        std::fs::write(root.join(".gitignore"), "note.md\n").unwrap();
        std::fs::write(dir.join(".gitignore"), "local.md\n").unwrap();

        let scan = |enabled| {
            scan_directory_message(root, &dir, enabled, &AtomicBool::new(false))
                .unwrap().entries.iter().map(|entry| entry.name.clone()).collect::<HashSet<_>>()
        };
        assert_eq!(scan(false), ["api.md", "api-other.md", "note.md", "local.md"].map(String::from).into());
        assert_eq!(scan(true), ["api.md", "api-other.md"].map(String::from).into());

        let mut tree = FileTree::new(root.to_path_buf());
        let load = |tree: &mut FileTree, path: &Path, enabled| {
            tree.complete_load_message(path, scan_directory_message(root, path, enabled, &AtomicBool::new(false)).unwrap()).unwrap();
        };
        load(&mut tree, root, false);
        tree.expand(&dir).unwrap();
        load(&mut tree, &dir, false);
        assert!(tree.rows().iter().any(|row| row.entry.name == "note.md"));

        tree.invalidate_snapshots();
        assert!(tree.rows().is_empty());
        assert!(tree.needs_load(root));
        load(&mut tree, root, true);
        assert!(tree.needs_load(&dir));
        load(&mut tree, &dir, true);
        assert!(!tree.rows().iter().any(|row| row.entry.name == "note.md"));

        std::fs::write(dir.join(".gitignore"), [0xff]).unwrap();
        assert!(scan(false).contains("note.md"));
        assert!(scan_directory_message(root, &dir, true, &AtomicBool::new(false)).is_err());
    }
}
