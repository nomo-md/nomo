//! 同一批记录投影到不同页面，列表和卡片共享过滤、排序与定位。
use super::menus::Overlay;
use super::*;
use crate::settings::{HOME_VIEW, Settings};
use crate::ui::text_field::{FieldEvent, TextField};
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(super) enum Page {
    #[default]
    Recent,
    Folders,
    Favorites,
    Archive,
    Search,
}

impl Page {
    pub fn title(self) -> &'static str {
        match self {
            Self::Recent => "home.recent",
            Self::Folders => "home.folders",
            Self::Favorites => "home.favorites",
            Self::Archive => "home.archived",
            Self::Search => "home.results",
        }
    }
    pub fn sortable(self) -> bool {
        matches!(self, Self::Recent | Self::Folders | Self::Favorites)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::ui) enum Filter {
    #[default]
    All,
    Ungrouped,
    Group(i64),
}

impl Filter {
    pub(in crate::ui) fn includes(self, group: Option<i64>) -> bool {
        match self {
            Self::All => true,
            Self::Ungrouped => group.is_none(),
            Self::Group(id) => group == Some(id),
        }
    }
}

#[derive(Default)]
pub(super) struct Projection {
    pub section: Page,
    pub filter: Filter,
    query: String,
    pub titles: HashMap<PathBuf, SharedString>,
}

impl Projection {
    pub fn page(&self) -> Page {
        if self.query.is_empty() { self.section } else { Page::Search }
    }

    pub fn project(&self, snapshot: &Snapshot) -> Vec<Node> {
        let page = self.page();
        let catalog = &snapshot.catalog;
        let mut seen = HashSet::new();
        let mut result = Vec::new();
        let terms: Vec<_> = self.query.split_whitespace().collect();
        let mut add = |entry: Entry, directory: bool| {
            let path = &entry.path;
            let archived = catalog.is_archived(path);
            if archived != (page == Page::Archive) && page != Page::Search {
                return;
            }
            if page == Page::Folders && !self.filter.includes(catalog.members.get(path).copied()) { return; }
            if page == Page::Search {
                if !seen.insert(path.clone()) {
                    return;
                }
                let text = format!(
                    "{} {} {}",
                    display_path(path),
                    self.titles.get(path).map_or("", |t| t.as_ref()),
                    catalog.group_name(path).unwrap_or_default()
                )
                .to_lowercase();
                if !terms.iter().all(|term| text.contains(term)) {
                    return;
                }
            }
            let root = if directory { path.as_path() } else { path.parent().unwrap_or(path) }.into();
            result.push(Node { entry, root, directory });
        };
        if page != Page::Favorites {
            for (entry, directory) in snapshot.home_entries() {
                if page == Page::Recent && directory || matches!(page, Page::Folders | Page::Archive) && !directory {
                    continue;
                }
                add(entry.clone(), directory);
            }
        }
        if matches!(page, Page::Search | Page::Favorites) {
            for favorite in &snapshot.favorites {
                let records = if favorite.directory { &snapshot.folders } else { &snapshot.recent };
                let entry = records.iter().find(|e| e.path == favorite.path).cloned().unwrap_or_else(|| Entry {
                    path: favorite.path.clone(),
                    opened: 0,
                    revision: 0,
                });
                add(entry, favorite.directory);
            }
        }
        match page {
            Page::Search => result.sort_by_key(|node| catalog.is_archived(&node.entry.path)),
            Page::Archive => {
                result.sort_by_key(|node| std::cmp::Reverse(catalog.archives.get(&node.entry.path).copied()))
            }
            _ => {}
        }
        result
    }
}

pub(super) use crate::ui::file_manager::display_path;

pub(super) fn parent_hint(path: &Path) -> String {
    path.parent().filter(|_| !crate::webdav::is_root(path)).map(entry_name).unwrap_or_default().to_string()
}

/// 只在同名条目中向上补一级，直到能区分；不在列表中铺开绝对路径。
pub(super) fn hints<'a>(items: impl Iterator<Item = (&'a Path, bool)>) -> HashMap<PathBuf, String> {
    duplicate_path_hints(items.map(|(path, folder)| {
        (path, if folder { entry_name(path) } else { document_name(path) })
    }))
}

// 用各处实际展示的名称分组。主页隐藏 Markdown 扩展名，Mini 保留完整文件名。
pub(in crate::ui) fn duplicate_path_hints<'a>(items: impl Iterator<Item = (&'a Path, SharedString)>) -> HashMap<PathBuf, String> {
    let mut names: HashMap<String, Vec<&Path>> = HashMap::new();
    for (path, name) in items {
        names.entry(name.to_lowercase()).or_default().push(path);
    }
    let mut result = HashMap::new();
    for paths in names.values().filter(|v| v.len() > 1) {
        let parents: Vec<Vec<_>> = paths
            .iter()
            .map(|p| {
                let mut parts = Vec::new();
                if !crate::webdav::is_root(p) {
                    for parent in p.ancestors().skip(1) {
                        parts.push(entry_name(parent).to_string());
                        if crate::webdav::is_root(parent) {
                            break;
                        }
                    }
                }
                parts
            })
            .collect();
        for (i, path) in paths.iter().enumerate() {
            let parts = &parents[i];
            let depth = (1..=parts.len())
                .find(|&n| parents.iter().enumerate().all(|(j, other)| i == j || other.get(..n) != Some(&parts[..n])));
            let hint = depth.map_or_else(
                || display_path(path),
                |n| parts[..n].iter().rev().cloned().collect::<Vec<_>>().join(" / "),
            );
            result.insert(path.to_path_buf(), hint);
        }
    }
    result
}

/// 滚动、键盘选择和绘制必须使用同一套行号。归档从新行开始，标题不占数据索引。
#[derive(Clone, Copy)]
pub(super) struct Sections {
    columns: usize,
    count: usize,
    split: usize,
    cards: bool,
}
impl Sections {
    fn archive_row(self) -> usize {
        self.split.div_ceil(self.columns)
    }
    pub fn heading(self, row: usize) -> bool {
        self.split < self.count && self.archive_row() == row
    }
    pub fn row_height(self, width: f32) -> f32 {
        if self.cards { card_height(width) + CARD_LIFT + GRID_GAP + self.extra_height() } else { list_row_height(width) }
    }
    pub fn layout_height(self, layout: GridLayout) -> f32 {
        if self.cards { self.row_height(layout.card_width) } else { layout.list_value(list_row_height) }
    }
    pub fn extra_height(self) -> f32 {
        if self.cards && self.split < self.count { 26. } else { 0. }
    }
    pub fn rows(self) -> usize {
        self.archive_row()
            + (self.count - self.split).div_ceil(self.columns)
            + usize::from(!self.cards && self.split < self.count)
    }
    pub fn index(self, row: usize) -> usize {
        if row < self.archive_row() {
            row * self.columns
        } else {
            (self.split + row.saturating_sub(self.archive_row() + usize::from(!self.cards)) * self.columns)
                .min(self.count)
        }
    }
    /// GPUI 的 Top 滚到行起点。阴影留白在行外，减去它会在每次切回时跳到上一行。
    fn anchor_index(self, offset: f32, height: f32, previous: Option<usize>) -> usize {
        let row = ((offset.max(0.) / height).round() as usize).min(self.rows().saturating_sub(1));
        previous.filter(|&i| i < self.count && self.row(i) == row).unwrap_or_else(|| self.index(row))
    }

    pub fn row(self, index: usize) -> usize {
        if index < self.split {
            index / self.columns
        } else {
            self.archive_row() + usize::from(!self.cards) + (index - self.split) / self.columns
        }
    }
}

#[derive(Default)]
struct Bookmark {
    top: Option<PathBuf>,
    selected: Option<PathBuf>,
}

pub(super) struct Views {
    pub projection: Projection,
    pub query: Entity<TextField>,
    pub name: Entity<TextField>,
    pub cards: bool,
    pub selected: Option<PathBuf>,
    pub overlay: Option<Overlay>,
    pub removal_focus: Option<bool>,
    pub history: history::History,
    pub shortcuts: Vec<library::FavoriteEntry>,
    pub shortcut_hints: HashMap<PathBuf, String>,
    pub pending_top: Option<PathBuf>,
    anchor: Option<PathBuf>,
    previous: Bookmark,
    _events: [Subscription; 2],
}

impl Views {
    pub fn new(window: &mut Window, cx: &mut Context<Home>) -> Self {
        let locale = ToolbarLocale::current(cx);
        let query = cx.new(|cx| {
            let mut input = TextField::new(locale.app_text("home.search"), cx);
            input.set_emoji_search_style(cx);
            input.set_tab_stop();
            input
        });
        let name = cx.new(|cx| {
            let mut input = TextField::new(locale.app_text("home.groupName"), cx);
            input.set_dialog_style();
            input
        });
        let events = [
            cx.subscribe_in(&query, window, |home, field, event, window, cx| match event {
                FieldEvent::Changed => home.find(field.read(cx).content.trim().to_lowercase(), cx),
                FieldEvent::Submit { .. } => home.open_selected(cx),
                FieldEvent::Cancel => home.escape(window, cx),
            }),
            cx.subscribe_in(&name, window, |home, _, event, window, cx| match event {
                FieldEvent::Submit { .. } => home.accept_dialog(window, cx),
                FieldEvent::Cancel => home.escape(window, cx),
                FieldEvent::Changed => cx.notify(),
            }),
        ];
        Self {
            query,
            name,
            _events: events,
            cards: cx.global::<Settings>().string(HOME_VIEW) == "cards",
            projection: Default::default(),
            selected: None,
            overlay: None,
            removal_focus: None,
            previous: Default::default(),
            pending_top: None,
            anchor: None,
            history: history::History::new(cx),
            shortcuts: Vec::new(),
            shortcut_hints: HashMap::new(),
        }
    }
    pub fn update(&mut self, snapshot: &Snapshot) {
        let catalog = &snapshot.catalog;
        if let Filter::Group(id) = self.projection.filter
            && !catalog.groups.iter().any(|(key, _)| *key == id)
        {
            self.projection.filter = Filter::All;
        }
        self.history.update(snapshot);
        self.shortcuts =
            snapshot.favorites.iter().filter(|entry| !catalog.is_archived(&entry.path)).take(5).cloned().collect();
        for (path, title) in &catalog.titles {
            self.projection.titles.entry(path.clone()).or_insert_with(|| title.clone().into());
        }
        self.shortcut_hints = hints(self.shortcuts.iter().map(|f| (f.path.as_path(), f.directory)));
        self.projection
            .titles
            .retain(|path, _| snapshot.recent.iter().any(|entry| &entry.path == path) || snapshot.is_favorite(path));
    }
}

impl Home {
    pub(super) fn page(&self) -> Page {
        self.views.projection.page()
    }

    pub(crate) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.views.overlay.is_some() {
            return;
        }
        self.views.query.read(cx).focus_handle(cx).focus(window, cx);
        self.views.query.update(cx, |field, cx| field.select_all_text(cx));
    }

    pub(super) fn sections(&self, columns: usize, count: usize) -> Sections {
        let split = if self.page() == Page::Search {
            self.browser.grid.partition_point(|node| !self.snapshot.catalog.is_archived(&node.entry.path))
        } else {
            count
        };
        Sections { columns, count, split, cards: self.views.cards }
    }

    pub(super) fn sidebar_anchor(&mut self, sections: Sections, row: usize) -> usize {
        let grid = &self.browser.grid;
        let start = sections.index(row);
        let end = sections.index(row + 1).min(grid.len());
        // 只在当前行找上一次的锚点。取中间一张可减少换列时整行的横移距离。
        let index = self.views.anchor.as_ref()
            .and_then(|path| grid.get(start..end)?.iter().position(|node| &node.entry.path == path))
            .map_or((start + end) / 2, |column| start + column);
        self.views.anchor = grid.get(index).map(|node| node.entry.path.clone());
        index
    }

    fn bookmark(&self) -> Bookmark {
        let top = self.grid_layout.and_then(|layout| {
            let sections = self.sections(layout.columns, self.browser.grid.len());
            let height = sections.layout_height(layout);
            let offset = -f32::from(self.grid_scroll.0.borrow().base_handle.offset().y);
            let previous = self
                .views
                .anchor
                .as_ref()
                .and_then(|path| self.browser.grid.iter().position(|node| &node.entry.path == path));
            let index = sections.anchor_index(offset, height, previous);
            self.browser.grid.get(index).map(|n| n.entry.path.clone())
        });
        Bookmark { top, selected: self.views.selected.clone() }
    }

    fn reset_view(&mut self, bookmark: Bookmark, cx: &mut Context<Self>) {
        self.views.anchor = bookmark.top.clone();
        self.views.pending_top = bookmark.top;
        self.views.selected = bookmark.selected;
        self.views.overlay = None;
        self.grid_scroll = UniformListScrollHandle::new();
        self.grid_layout = None;
        self.dragging = None;
        self.grid_drag = Default::default();
        self.grid_drag_rows = None;
        self.grid_positions.clear();
        self.views.history.cancel();
        self.card_motion.clear();
        self.visible_folders.clear();
        self.clear_previews(cx);
        self.browser.suspend();
        self.sync_browser(cx);
        cx.notify();
    }

    pub(super) fn set_cards(&mut self, cards: bool, cx: &mut Context<Self>) {
        if self.views.cards == cards {
            return;
        }
        let mut anchor = self.bookmark();
        if let Some(selected) = &anchor.selected
            && let Some(layout) = self.grid_layout
            && let Some(index) = self.browser.grid.iter().position(|n| &n.entry.path == selected)
        {
            let scroll = self.grid_scroll.0.borrow();
            let sections = self.sections(layout.columns, self.browser.grid.len());
            let height = sections.layout_height(layout);
            let y = sections.row(index) as f32 * height + f32::from(scroll.base_handle.offset().y);
            if y + height > 0. && y < f32::from(scroll.base_handle.bounds().size.height) {
                anchor.top = Some(selected.clone())
            }
        }
        self.views.cards = cards;
        Settings::set(cx, HOME_VIEW, serde_json::json!(if cards { "cards" } else { "list" }));
        self.reset_view(anchor, cx);
    }

    pub(super) fn navigate(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.views.projection.section = page;
        self.views.projection.query.clear();
        self.views.query.update(cx, |field, cx| field.set_text("", cx));
        self.focus.focus(window, cx);
        self.reset_view(Bookmark::default(), cx);
    }

    pub(super) fn filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.views.projection.filter = filter;
        self.reset_view(Bookmark::default(), cx);
    }

    fn find(&mut self, query: String, cx: &mut Context<Self>) {
        if query == self.views.projection.query {
            return;
        }
        if self.page() != Page::Search {
            self.views.previous = self.bookmark();
        }
        self.views.projection.query = query;
        if self.page() == Page::Search {
            self.reset_view(Bookmark::default(), cx);
            self.views.selected = self.browser.grid.first().map(|node| node.entry.path.clone());
        } else {
            let previous = std::mem::take(&mut self.views.previous);
            self.reset_view(previous, cx);
        }
    }

    pub(super) fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.views.overlay.take().is_none() {
            self.views.query.update(cx, |field, cx| field.set_text("", cx));
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn open_node(&mut self, path: PathBuf, directory: bool, cx: &mut Context<Self>) {
        if self.page() == Page::Search {
            self.views.selected = Some(path.clone());
        }
        if directory && !self.snapshot.catalog.roots.contains(&path) && self.snapshot.is_folder_favorite(&path) {
            cx.emit(HomeEvent::OpenFavoriteFolder(path));
        } else {
            cx.emit(HomeEvent::Open { path, directory });
        }
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(node) = self.browser.grid.iter().find(|n| Some(&n.entry.path) == self.views.selected.as_ref()) {
            self.open_node(node.entry.path.clone(), node.directory, cx);
        }
    }

    pub(super) fn keyboard(&mut self, event: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &*event.keystroke.key;
        if self.views.query.read(cx).is_composing() || self.views.name.read(cx).is_composing() {
            return;
        }
        if self.views.overlay.is_none() && self.history_key(key, window, cx) {
            cx.stop_propagation();
            return;
        }
        if key == "escape" {
            if cx.has_active_drag() {
                self.release_drag(cx);
                cx.stop_active_drag(window);
                cx.notify()
            } else {
                self.escape(window, cx)
            }
        } else if matches!(self.views.overlay, Some(Overlay::Delete(_) | Overlay::Clear(_))) {
            // 清空记录和删除分组默认取消，键盘明确选中后才执行。
            match key {
                "tab" | "left" | "right" | "up" | "down" => {
                    self.views.removal_focus = Some(!self.views.removal_focus.unwrap_or(false));
                    cx.notify();
                }
                "enter" | "space" if !event.is_held => {
                    if self.views.removal_focus == Some(true) {
                        self.accept_dialog(window, cx);
                    } else {
                        self.escape(window, cx);
                    }
                }
                _ => {}
            }
            window.prevent_default();
        } else if self.views.overlay.is_some() {
            if key == "enter" {
                self.accept_dialog(window, cx);
            } else {
                return;
            }
        } else if key == "enter" {
            self.open_selected(cx)
        } else if matches!(key, "up" | "down") && !self.browser.grid.is_empty() {
            let grid = &self.browser.grid;
            let columns = self.grid_layout.map_or(1, |layout| layout.columns);
            let index = grid
                .iter()
                .position(|n| Some(&n.entry.path) == self.views.selected.as_ref())
                .map_or(0, |i| if key == "up" { i.saturating_sub(columns) } else { (i + columns).min(grid.len() - 1) });
            self.views.selected = Some(grid[index].entry.path.clone());
            let sections = self.sections(columns, grid.len());
            self.grid_scroll.scroll_to_item(sections.row(index), gpui::ScrollStrategy::Nearest);
            cx.notify();
        } else {
            return;
        }
        cx.stop_propagation();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str) -> Entry {
        Entry { path: path.into(), opened: 100, revision: 0 }
    }

    #[test]
    fn list_drop_uses_the_release_position_even_without_a_final_move() {
        let mut snapshot = Snapshot::default();
        snapshot.recent = (0..10).map(|i| entry(&format!("doc-{i}.md"))).collect();
        let grid = Projection::default().project(&snapshot);
        for width in [516., 956.] {
            let height = list_row_height(width);
            let scroll = UniformListScrollHandle::new();
            scroll.0.borrow().base_handle.set_offset(gpui::point(px(0.), px(-3. * height - 18.)));
            let mut drag = crate::ui::tree_drag::TreeDrag::default();
            drag.begin(&grid[5].drag(), Home::drag_rows(&grid), 0, false);
            assert!(drag.placement().is_none());
            let release = px(4.75 * height - 18.);
            let (row, after) = list_drop_target(&scroll, release, height);
            assert_eq!((row, after), (7, true));
            assert!(drag.reorder_at(row, after, false));
            assert_eq!(drag.placement().unwrap().before.as_ref(), Some(&grid[8].entry.path));
            // 若最后一次移动已在该位置插入空行，松手不能再前进一步。
            assert!(!drag.reorder_at(row, after, false));
            assert_eq!(drag.placement().unwrap().before.as_ref(), Some(&grid[8].entry.path));
        }
    }

    #[test]
    fn repeated_view_switches_keep_the_same_record_even_in_the_last_column() {
        let list = Sections { columns: 1, count: 200, split: 200, cards: false };
        let cards = Sections { columns: 3, cards: true, ..list };
        assert_eq!(cards.anchor_index(363. * 4., 363., None), 12);
        for (width, height) in [(583., 46.), (584., 42.)] {
            assert_eq!(list.row_height(width), height);
            assert_eq!(list.anchor_index(height * 12. - 4., height, None), 12);
            let mut index = 14;
            for _ in 0..10 {
                index = cards.anchor_index(cards.row(index) as f32 * 363., 363., Some(index));
                index = list.anchor_index(list.row(index) as f32 * height, height, Some(index));
                assert_eq!(index, 14);
            }
        }
        assert_eq!(cards.anchor_index(363. * 6., 363., Some(14)), 18);
    }

    #[test]
    fn search_combines_path_cached_title_group_and_separates_archives() {
        let mut snapshot = Snapshot::default();
        snapshot.folders = vec![entry("notes"), entry("old")];
        snapshot.recent = vec![entry("old/README.md"), entry("notes/README.md")];
        let catalog = &mut snapshot.catalog;
        catalog.roots.extend(snapshot.folders.iter().map(|e| e.path.clone()));
        catalog.archives.insert("old".into(), 11);
        catalog.groups.push((7, "计划".into()));
        catalog.members.insert("notes".into(), 7);

        let mut projection = Projection::default();
        assert_eq!(projection.page(), Page::Recent);
        assert_eq!(projection.project(&snapshot).len(), 1);
        projection.section = Page::Folders;
        projection.filter = Filter::Group(7);
        assert_eq!(projection.project(&snapshot).len(), 1);
        projection.section = Page::Archive;
        assert_eq!(projection.project(&snapshot)[0].entry.path, Path::new("old"));
        projection.query = "readme".into();
        let results = projection.project(&snapshot);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].entry.path, Path::new("notes/README.md"));
        assert_eq!(results[1].entry.path, Path::new("old/README.md"));
        projection.titles.insert("notes/README.md".into(), "Draft 设计".into());
        projection.query = "计划 设计 draft readme.md".into();
        assert_eq!(projection.project(&snapshot).len(), 1);
        assert!(!projection.page().sortable());
    }

    #[test]
    fn repeated_parent_names_show_the_shortest_unique_suffix() {
        let paths =
            [Path::new("a/docs/note.md"), Path::new("b/docs/note.md"), Path::new("c/note.md"), Path::new("solo.md")];
        let hints = hints(paths.iter().map(|p| (*p, false)));
        assert_eq!(hints[paths[0]], "a / docs");
        assert_eq!(hints[paths[1]], "b / docs");
        assert_eq!(hints[paths[2]], "c");
        assert!(!hints.contains_key(paths[3]));
    }

    #[test]
    fn archive_heading_never_swallow_or_duplicate_matches() {
        for columns in 1..=5 {
            for split in 0..=11 {
                for cards in [true, false] {
                    if !cards && columns > 1 {
                        continue;
                    }
                    let sections = Sections { columns, count: 11, split, cards };
                    let mut seen = Vec::new();
                    for row in 0..sections.rows() {
                        for index in sections.index(row)..sections.index(row + 1) {
                            assert_eq!(sections.row(index), row);
                            seen.push(index);
                        }
                    }
                    assert_eq!(seen, (0..11).collect::<Vec<_>>());
                }
            }
        }
    }

    #[test]
    fn card_hover_press_release_and_reduced_motion_remain_reversible() {
        let start = Instant::now();
        let at = |i| start + Duration::from_millis(i * 16u64);
        let mut document = document_card::DocumentMotion::default();
        document.retarget(true, false, at(0), false);
        for i in 1..30 {
            document.advance(at(i), false);
        }
        let up = document.values().0;
        assert!(up > 0.95);
        document.retarget(true, true, at(30), false);
        for i in 31..42 {
            document.advance(at(i), false);
        }
        assert!(document.values().0 < up);
        document.retarget(false, false, at(42), true);
        assert_eq!(document.values(), (0., 0.));
        assert!(!document.running());

        let mut folder = folder_card::FolderFx::default();
        folder.hover(true);
        folder.pose(at(0), false);
        folder.press();
        let opening = folder.pose(at(1), false);
        assert!(opening.open > 0. && opening.open < 1. && opening.dip > 0.);
        assert!(opening.papers[0] > opening.papers[1] && opening.papers[1] > opening.papers[2]);
        assert_ne!(opening.front, opening.open);
        folder.hover(false);
        for i in 2..120 {
            folder.pose(at(i), false);
        }
        assert!(!folder.running());
        folder.hover(true);
        let reduced = folder.pose(at(120), true);
        assert_eq!(reduced.papers, [0.; 3]);
        assert_eq!(reduced.front, 0.);
        assert!(!folder.running());
    }
}
