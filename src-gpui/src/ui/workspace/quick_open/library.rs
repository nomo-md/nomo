//! 在快速打开面板内投影主页的记录。只读当前快照，不探测路径是否存在。
use super::model::{Item, Scope, Target};
use crate::ui::{
    file_manager::display_path,
    home::{self, library::{Snapshot, record_path}},
};
use std::{cmp::Reverse, collections::{HashMap, HashSet}, path::{Path, PathBuf}};

pub(super) struct TabState {
    pub key: u64,
    pub dirty: bool,
    pub current: bool,
}

pub(super) fn collect(
    snapshot: &Snapshot, tabs: &HashMap<PathBuf, TabState>,
    current_folder: Option<&Path>, folder_tabs: &HashMap<PathBuf, usize>,
) -> Vec<Item> {
    let current_folder = current_folder.map(record_path);
    let catalog = &snapshot.catalog;
    let favorites: HashSet<_> = snapshot.favorites.iter().map(|f| (f.path.as_path(), f.directory)).collect();
    let recent: HashSet<_> = snapshot.recent.iter().map(|entry| entry.path.as_path()).collect();
    let entries = snapshot.home_entries();
    let mut result = Vec::with_capacity(favorites.len() + entries.len());
    let mut archived = Vec::new();
    let mut archived_paths = HashSet::new();
    let sources = snapshot.favorites.iter().map(|f| (Scope::Favorites, &f.path, f.directory))
        .chain(entries.iter().filter(|(_, dir)| *dir).map(|(entry, _)| (Scope::Folders, &entry.path, true)))
        .chain(entries.iter().filter(|(_, dir)| !*dir).map(|(entry, _)| (Scope::Recent, &entry.path, false)));
    for (scope, path, folder) in sources {
        let archive = catalog.is_archived(path);
        if archive && !archived_paths.insert(path) { continue; }
        let (label, target) = if folder {
            let target = if catalog.roots.contains(path) { Target::Folder(path.clone()) }
                else { Target::FavoriteFolder(path.clone()) };
            (home::entry_name(path).to_string(), target)
        } else {
            let label = catalog.titles.get(path).cloned().unwrap_or_else(|| home::document_name(path).to_string());
            (label, Target::File(path.clone()))
        };
        let mut item = Item::new(scope, label, String::new(), target, path.clone());
        let key = record_path(path);
        if folder {
            item.current = current_folder.as_deref() == Some(key.as_ref());
            // 收藏的子目录可能只是定位到文件树，不能把所属目录的标签算在它名下。
            if !item.current && matches!(item.target, Target::Folder(_)) {
                item.restore_tabs = folder_tabs.get(key.as_ref()).copied().unwrap_or_default();
            }
        } else if let Some(tab) = tabs.get(key.as_ref()) {
            item.target = Target::Tab(tab.key);
            item.current = tab.current;
            item.dirty = tab.dirty;
        }
        if archive {
            item.scope = Scope::Archive;
            archived.push(item);
        } else {
            result.push(item);
        }
    }
    archived.sort_by_key(|item| Reverse(catalog.archives.get(&item.path).copied()));
    result.extend(archived);

    // 按实际显示的标题消歧。同一路径在收藏和最近记录中重复出现，不应导致展示绝对路径。
    let mut seen = HashSet::new();
    let hints = home::duplicate_path_hints(result.iter().filter_map(|item| {
        let path = item.path.as_path();
        seen.insert(path).then(|| (path, item.label.clone().into()))
    }));
    for item in &mut result {
        let path = item.path.as_path();
        let folder = matches!(item.target, Target::Folder(_) | Target::FavoriteFolder(_));
        item.favorite = favorites.contains(&(path, folder));
        item.root = folder && catalog.roots.contains(path);
        item.recent = !folder && recent.contains(path);
        item.group = catalog.group_name(path).map(str::to_owned);
        item.archived = catalog.is_archived(path);
        item.detail = hints.get(path).cloned().unwrap_or_else(|| parent_label(path));
    }
    result
}

fn parent_label(path: &Path) -> String {
    if crate::webdav::is_root(path) { return String::new(); }
    let Some(parent) = path.parent() else { return String::new() };
    if parent.file_name().is_none() { display_path(parent) } else { home::entry_name(parent).to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::model::filter;
    use crate::ui::home::library::{Entry, FavoriteEntry};

    fn entry(path: &str) -> Entry {
        Entry { path: path.into(), opened: 1, revision: 0 }
    }

    fn favorite(path: &str, directory: bool) -> FavoriteEntry {
        FavoriteEntry { path: path.into(), directory, added: 1 }
    }

    #[test]
    fn folder_hints_distinguish_current_root_saved_tabs_and_favorite_subfolders() {
        let mut snapshot = Snapshot::default();
        snapshot.folders = vec![entry("here"), entry("notes"), entry("empty")];
        snapshot.catalog.roots.extend(snapshot.folders.iter().map(|e| e.path.clone()));
        snapshot.favorites = vec![favorite("notes", true), favorite("notes/sub", true)];
        let counts = HashMap::from([("here".into(), 6), ("notes".into(), 4), ("notes/sub".into(), 2)]);
        let items = collect(&snapshot, &HashMap::new(), Some(Path::new("here")), &counts);
        assert_eq!(items.len(), 5);
        for item in &items {
            assert_eq!(item.current, item.path == Path::new("here"));
            assert_eq!(item.restore_tabs, if item.path == Path::new("notes") { 4 } else { 0 });
        }
        assert_eq!(filter(&items, Scope::All, "notes").len(), 2);
        assert!(filter(&items, Scope::All, "4").is_empty());
    }

    #[test]
    fn favorite_keeps_its_category_but_activates_the_open_document() {
        let mut snapshot = Snapshot::default();
        let file = "notes/work/report.md";
        snapshot.favorites = vec![favorite(file, false), favorite("notes/work", true)];
        snapshot.recent = vec![entry(file)];
        snapshot.folders = vec![entry("notes")];
        snapshot.catalog.roots.insert("notes".into());
        snapshot.catalog.groups.push((7, "项目".into()));
        snapshot.catalog.members.insert("notes".into(), 7);
        snapshot.catalog.titles.insert(file.into(), "行程安排".into());
        let tabs = HashMap::from([
            (record_path(Path::new(file)).into_owned(), TabState { key: 7, dirty: true, current: true }),
            ("only-tab.md".into(), TabState { key: 8, dirty: false, current: false }),
        ]);
        let items = collect(&snapshot, &tabs, None, &HashMap::new());
        assert_eq!(items.len(), 4);
        assert_eq!(filter(&items, Scope::All, ""), [0, 1, 2]);
        assert!(filter(&items, Scope::All, "only-tab").is_empty());
        assert_eq!(filter(&items, Scope::Favorites, ""), [0, 1]);
        assert_eq!(filter(&items, Scope::Folders, ""), [2]);
        assert_eq!(filter(&items, Scope::Recent, ""), [3]);
        for i in [0, 3] {
            let item = &items[i];
            assert!(item.dirty && item.current && item.favorite && item.recent);
            assert_eq!(item.target, Target::Tab(7));
            assert_eq!(item.detail, "work");
        }
        assert_eq!(items[0].label, "行程安排");
        assert_eq!(items[1].target, Target::FavoriteFolder("notes/work".into()));
        assert!(items[2].root && !items[1].root);
        assert!(filter(&items, Scope::All, "项目 报告").is_empty());
        assert_eq!(filter(&items, Scope::All, "项目 行程 report.md"), [0]);
    }

    #[test]
    fn archived_roots_hide_their_records_except_in_search_and_leave_nested_workspaces_active() {
        let mut snapshot = Snapshot::default();
        snapshot.folders = vec![entry("old"), entry("old/nested"), entry("new")];
        snapshot.recent = vec![entry("old/log.md"), entry("old/nested/log.md"), entry("new/log.md")];
        snapshot.favorites = vec![favorite("old", true), favorite("old/log.md", false)];
        snapshot.catalog.roots.extend(snapshot.folders.iter().map(|e| e.path.clone()));
        snapshot.catalog.archives.insert("old".into(), 3);
        let items = collect(&snapshot, &HashMap::new(), None, &HashMap::new());
        let archived = filter(&items, Scope::Archive, "");
        assert_eq!(archived.len(), 1);
        let root = &items[archived[0]];
        assert!(root.root && root.archived && root.favorite);
        assert_eq!(root.target, Target::Folder("old".into()));
        assert_eq!(filter(&items, Scope::Folders, "").len(), 2);
        assert!(filter(&items, Scope::Favorites, "").is_empty());
        assert_eq!(filter(&items, Scope::Recent, "").len(), 2);
        assert_eq!(filter(&items, Scope::All, "").len(), 4);
        let hits = filter(&items, Scope::All, "old/log");
        assert_eq!(hits.len(), 1);
        assert!(items[hits[0]].archived);
        assert_eq!(items[hits[0]].label, "log");
    }

    #[test]
    fn repeated_titles_get_only_the_distinguishing_directories() {
        let mut snapshot = Snapshot::default();
        snapshot.recent = vec![entry("base/a/notes/index.md"), entry("base/b/notes/index.md")];
        let items = collect(&snapshot, &HashMap::new(), None, &HashMap::new());
        assert_eq!(items[0].detail, "a / notes");
        assert_eq!(items[1].detail, "b / notes");
    }
}
