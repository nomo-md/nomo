//! 快速打开的候选与排序。只处理快照，不读磁盘或文档正文。
use crate::ui::home::library::record_path;
use std::{collections::HashSet, path::PathBuf};
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    All,
    Recent,
    Folders,
    Favorites,
    Archive,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Tab(u64),
    File(PathBuf),
    Folder(PathBuf),
    FavoriteFolder(PathBuf),
}

#[derive(Clone, Debug)]
pub(super) struct Item {
    pub scope: Scope,
    pub label: String,
    pub detail: String,
    pub target: Target,
    pub path: PathBuf,
    pub dirty: bool,
    pub current: bool,
    pub restore_tabs: usize,
    pub favorite: bool,
    pub group: Option<String>,
    pub archived: bool,
    pub root: bool,
    pub recent: bool,
}

impl Item {
    pub fn new(
        scope: Scope, label: String, detail: String, target: Target, path: PathBuf,
    ) -> Self {
        Self {
            scope, label, detail, target, path, dirty: false, current: false,
            restore_tabs: 0, favorite: false, group: None, archived: false, root: false, recent: false,
        }
    }
}

fn fold(text: &str) -> String {
    text.to_lowercase().nfc().map(|c| if c == '\\' { '/' } else { c }).collect()
}

// 仅在名字里允许跳字，避免长目录中散落的几个字母也命中。
fn gaps(name: &str, term: &str) -> Option<usize> {
    let mut rest = name;
    let mut skipped = 0;
    for (i, ch) in term.chars().enumerate() {
        let (prefix, suffix) = rest.split_once(ch)?;
        if i > 0 { skipped += prefix.chars().count(); }
        rest = suffix;
    }
    Some(skipped)
}

// 首先按需要跳字的词数排序，再按精确度排序。名称已命中时省去路径转换。
fn score(item: &Item, terms: &[&str]) -> Option<(usize, usize)> {
    if terms.is_empty() { return Some((0, 0)); }
    let name = fold(&item.label);
    let mut filename = None;
    let mut detail = None;
    let mut group = None;
    let mut path = None;
    let mut fuzzy = 0;
    let mut cost = 0;
    for &term in terms {
        if name == term { continue; }
        // 主页的显示标题可能来自一级标题。真实文件名要比上层目录优先。
        let alias = filename.get_or_insert_with(|| fold(&crate::ui::home::entry_name(&item.path))).as_str();
        if alias == term { continue; }
        cost += if name.starts_with(term) || alias.starts_with(term) {
            1
        } else if name.contains(term) || alias.contains(term) {
            2
        } else if detail.get_or_insert_with(|| fold(&item.detail)).contains(term)
            || item.group.as_deref().is_some_and(|name| group.get_or_insert_with(|| fold(name)).contains(term))
        {
            3
        } else if term.len() > 1
            && path.get_or_insert_with(|| fold(&crate::ui::file_manager::display_path(&item.path))).contains(term)
        {
            4
        } else {
            fuzzy += 1;
            gaps(&name, term).or_else(|| gaps(alias, term))?
        };
    }
    Some((fuzzy, cost))
}

pub(super) fn filter(items: &[Item], scope: Scope, query: &str) -> Vec<usize> {
    let query = fold(query);
    let terms: Vec<_> = query.split_whitespace().collect();
    let mut seen = HashSet::new();
    let mut ranked: Vec<((usize, usize), usize)> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        if scope != Scope::All && scope != item.scope { continue; }
        // 归档页只列可还原的工作区，归档中的文件与子目录仍可通过“全部”搜索。
        if scope == Scope::Archive && !item.root { continue; }
        if scope == Scope::All && terms.is_empty() && item.archived { continue; }
        let Some(score) = score(item, &terms) else { continue };
        // 同一条记录可能同时属于收藏和最近文档，概览优先保留收藏的位置。
        if scope == Scope::All && !seen.insert(record_path(&item.path)) { continue; }
        ranked.push((score, index));
    }
    // 同分按主页原始顺序排列。
    if !terms.is_empty() { ranked.sort_unstable(); }
    ranked.into_iter().map(|(_, index)| index).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(scope: Scope, label: &str, path: &str) -> Item {
        let path = PathBuf::from(path);
        Item::new(scope, label.into(), String::new(), Target::File(path.clone()), path)
    }

    #[test]
    fn overview_merges_duplicate_records_but_preserves_each_category() {
        let items = [
            item(Scope::Favorites, "稿件", "notes/a.md"),
            item(Scope::Recent, "稿件", "notes/a.md"),
            item(Scope::Recent, "稿件", "other/a.md"),
        ];
        assert_eq!(filter(&items, Scope::All, " "), [0, 2]);
        assert_eq!(filter(&items, Scope::All, "notes/a"), [0]);
        assert_eq!(filter(&items, Scope::Recent, ""), [1, 2]);
        assert_eq!(filter(&items, Scope::Favorites, "稿件"), [0]);
    }

    #[test]
    fn filename_beats_shared_parent_even_when_the_document_has_a_different_title() {
        let items = [
            item(Scope::Recent, "随笔", "quick-access/notes/a.md"),
            item(Scope::Recent, "器材清单", "quick-access/notes/Quartz.md"),
        ];
        assert_eq!(filter(&items, Scope::All, "q"), [1]);
        assert_eq!(filter(&items, Scope::All, "notes/quartz"), [1]);
        assert_eq!(filter(&items, Scope::All, "quick-access"), [0, 1]);
    }

    #[test]
    fn matches_unicode_and_directory_terms_and_prefers_contiguous_names() {
        let items = [
            item(Scope::Recent, "旅途计划", "Café/a.md"),
            item(Scope::Recent, "旧旅计", "Café/b.md"),
            item(Scope::Recent, "旅计表", "Café/c.md"),
            item(Scope::Recent, "旅计", "Café/d.md"),
            item(Scope::Recent, "旅计", "Café/e.md"),
            item(Scope::Recent, "旅计", "other/f.md"),
        ];
        assert_eq!(filter(&items, Scope::All, "  旅计  CAFE\u{301}  "), [3, 4, 2, 1, 0]);
        assert_eq!(filter(&items, Scope::Recent, r"CAFÉ\D.MD"), [3]);
        assert!(filter(&items, Scope::Recent, "旅计 不存在").is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn recent_and_favorite_paths_share_library_identity() {
        let items = [
            item(Scope::Recent, "稿件", r"\\?\C:\notes\a.md"),
            item(Scope::Favorites, "稿件", "C:/notes/a.md"),
        ];
        assert_eq!(filter(&items, Scope::All, ""), [0]);
        assert_eq!(filter(&items, Scope::Favorites, ""), [1]);
    }
}
