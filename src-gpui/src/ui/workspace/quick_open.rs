//! 精简模式的快速入口。仅展示和搜索主页记录。
use super::*;
use crate::ui::file_manager::display_path;
use home::GroupFilter;
use gpui::EventEmitter;
use std::collections::HashMap;
use std::sync::Arc;

mod model;
mod library;
mod actions;
mod backdrop;
mod preview;
mod preview_content;
mod overview;
mod view;
use model::{Item, Scope, Target};

pub(super) struct Panel {
    pub(super) view: Entity<Picker>,
    _subscription: Subscription,
    document: Option<(u64, u64)>,
    root: Option<PathBuf>,
    restore: FocusHandle,
}

enum Choice {
    Select(Target),
    New,
    Browse(bool),
    OpenWindow(PathBuf, bool),
    RevealError(String),
    Cancel,
}

impl Workspace {
    fn quick_document(&self, cx: &App) -> Option<(u64, u64)> {
        self.tab().map(|tab| (tab.key, tab.document.read(cx).status().revision))
    }

    fn quick_items(&self, cx: &App) -> Vec<Item> {
        // 标签只给已有主页记录补充状态，方便直接切回文档，不单独列出。
        let current = self.tab().map(|tab| tab.key);
        let mut tabs = HashMap::new();
        for tab in &self.tabs {
            let doc = tab.document.read(cx);
            if let Some(path) = doc.path() {
                tabs.insert(home::library::record_path(&path).into_owned(), library::TabState {
                    key: tab.key, current: current == Some(tab.key), dirty: doc.is_dirty(cx),
                });
            }
        }
        for (key, saved) in self.unloaded_tabs() {
            if let Some(path) = &saved.path {
                tabs.entry(home::library::record_path(path).into_owned()).or_insert(library::TabState {
                    key, current: current == Some(key), dirty: saved.dirty,
                });
            }
        }
        library::collect(&self.library.read(cx).snapshot, &tabs)
    }

    // 只响应已发布的记录变更，忽略队列忙闲通知。面板保持打开，保留搜索词和当前分类。
    pub(super) fn refresh_quick_library(&self, cx: &mut Context<Self>) {
        let Some(panel) = &self.quick_open else { return };
        let snapshot = self.library.read(cx).snapshot.clone();
        if Arc::ptr_eq(&panel.view.read(cx).snapshot, &snapshot) { return; }
        let entries = self.quick_items(cx);
        panel.view.update(cx, |picker, cx| {
            let previous = picker.selected_item().map(|item| item.target.clone());
            picker.snapshot = snapshot;
            picker.items = entries;
            picker.refresh(previous, cx);
        });
    }

    pub(super) fn sync_compact_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let compact = cx.global::<Settings>().compact_mode;
        if !compact {
            self.start_blank = false;
            if self.quick_open.is_some() {
                self.dismiss_quick_open(window, cx);
                if self.tabs.is_empty() && self.tree.is_none() { self.show_home(window, cx); }
            }
            return;
        }
        if let Some(panel) = &self.quick_open
            && (panel.document != self.quick_document(cx)
                || panel.root.as_ref() != self.tree.as_ref().map(|t| &t.root)
                || self.mini.active())
        {
            if !self.mini.active() && panel.view.read(cx).field.focus_handle(cx).is_focused(window) {
                self.dismiss_quick_open(window, cx);
            } else { self.quick_open = None; }
        }
        if self.home_visible && !self.tab_interaction_busy(window) {
            // 从普通模式的主页打开精简模式，先恢复原来的工作区。
            self.home_visible = false;
            self.home.update(cx, |home, cx| home.set_active(false, cx));
            if !self.tabs.is_empty() { self.activate(self.active, window, cx); }
            else {
                self.resume_tree(cx);
                window.focus(&self.focus, cx);
                self.start_blank = true;
            }
        }
        // 等会话恢复和系统打开请求先选定文档。每次进入空工作区只新建一次。
        if self.start_blank && self.startup == Startup::Ready && !self.tab_interaction_busy(window) {
            self.start_blank = false;
            if self.tabs.is_empty() && self.comparison.items.is_empty() && self.opening.is_empty()
                && self.open_requests.pending.is_empty() && !self.waiting_library_close
            {
                self.new_file(window, cx);
            }
        }
    }

    fn dismiss_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.quick_open.take() {
            if !window.has_active_prompt() { window.focus(&panel.restore, cx); }
            cx.notify();
        }
    }

    pub(super) fn toggle_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_quick_scope(Scope::All, window, cx);
    }

    pub(super) fn open_quick_folders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_quick_scope(Scope::Folders, window, cx);
    }

    pub(super) fn open_sidebar_folder(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let favorite = !self.library.read(cx).snapshot.catalog.roots.contains(&path);
        self.open_batch([OpenRequest {
            path: Some(path), favorite_folder: favorite,
            home_folder: !favorite, choose_window: !favorite,
            check_record: Some(home::EntryKind::Folder), ..Default::default()
        }], window, cx);
    }

    fn toggle_quick_scope(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_open.is_some() { self.dismiss_quick_open(window, cx); return; }
        if self.tab_interaction_busy(window) || self.home_visible { return; }
        if let Some(doc) = self.document()
            && !self.prepare_document_transition(&doc, false, window, cx, move |w, window, cx| {
                if cx.global::<Settings>().compact_mode && w.quick_open.is_none() {
                    w.toggle_quick_scope(scope, window, cx);
                }
            }) { return; }
        self.pending_tree_click = None;
        let transient_focus = self.popover.take().is_some() || self.toolbar_popup.is_some();
        self.toolbar_popup = None;
        self.tab_menu_open = false;
        self.dismiss_tab_menu(window, cx);
        self.explorer.menu = None;
        self.cancel_outline_drag(cx);
        self.close_status(cx);
        self.explorer.preview.clear();
        self.chrome.update(cx, |chrome, cx| chrome.dismiss_if_open(window, cx));
        let document = self.quick_document(cx);
        let root = self.tree.as_ref().map(|tree| tree.root.clone());
        let items = self.quick_items(cx);
        let restore = window.focused(cx).filter(|_| !transient_focus)
            .or_else(|| self.document().map(|doc| doc.focus_handle(cx)))
            .unwrap_or_else(|| self.focus.clone());
        let workspace = cx.weak_entity();
        let view = cx.new(|cx| Picker::new(workspace, self.library.clone(), items, cx));
        let subscription = cx.subscribe_in(&view, window, |w, picker, event, window, cx| {
            let Some(panel) = &w.quick_open else { return };
            if &panel.view != picker { return; }
            if !matches!(event, Choice::RevealError(_)) { w.dismiss_quick_open(window, cx); }
            if w.tab_interaction_busy(window) { return; }
            match event {
                Choice::RevealError(message) => { w.failure_notice = Some(message.clone().into()); cx.notify(); }
                Choice::Cancel => {}
                Choice::New => w.new_file(window, cx),
                Choice::Browse(folder) => w.prompt_open(*folder, window, cx),
                Choice::OpenWindow(path, folder) => w.open_batch([OpenRequest {
                    path: Some(path.clone()), new_window: true,
                    check_record: Some(if *folder { home::EntryKind::Folder } else { home::EntryKind::File }),
                    ..Default::default()
                }], window, cx),
                Choice::Select(Target::Tab(key)) => {
                    if let Some(mut item) = w.comparison.item(*key) {
                        item.focus(*key);
                        w.activate_item(item, window, cx);
                    }
                }
                Choice::Select(Target::File(path)) => {
                    // 空窗口沿用主页的所属目录。已有工作区时打开单个文档，保留原文件树。
                    let root = if w.tree.is_none() && (w.tabs.is_empty()
                        || (w.comparison.items.len() == 1 && w.replaceable_blank(cx).is_some())) {
                        w.library.read(cx).snapshot.catalog.root(path).map(Path::to_path_buf)
                    } else { None };
                    w.open_batch([OpenRequest {
                        path: Some(path.clone()), choose_window: true, document_only: true,
                        check_record: Some(home::EntryKind::File), home_file_root: root, ..Default::default()
                    }], window, cx);
                }
                Choice::Select(Target::Folder(path) | Target::FavoriteFolder(path)) => {
                    w.open_sidebar_folder(path.clone(), window, cx);
                }
            }
        });
        if scope == Scope::All {
            window.focus(&view.read(cx).field.focus_handle(cx), cx);
        } else {
            view.update(cx, |picker, cx| picker.set_scope(scope, window, cx));
        }
        self.quick_open = Some(Panel { view, document, root, restore, _subscription: subscription });
        cx.notify();
    }
}

pub(super) struct Picker {
    workspace: gpui::WeakEntity<Workspace>,
    preview: preview::Preview,
    backdrop: backdrop::Backdrop,
    library: Entity<Library>,
    snapshot: Arc<home::library::Snapshot>,
    menu: Option<actions::Menu>,
    group_filter: GroupFilter,
    overview: overview::Overview,
    field: Entity<TextField>,
    _input: Subscription,
    scope: Scope,
    query: String,
    items: Vec<Item>,
    rows: Vec<usize>,
    selected: usize,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<Choice> for Picker {}

impl Picker {
    fn new(
        workspace: gpui::WeakEntity<Workspace>, library: Entity<Library>, items: Vec<Item>, cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release(|picker, cx| picker.backdrop.release(cx)).detach();
        let field = cx.new(|cx| {
            let mut field = TextField::new(ToolbarLocale::current(cx).app_text("quickOpen.placeholder"), cx);
            field.set_quick_open_style();
            field
        });
        let input = cx.subscribe(&field, |this, field, event, cx| {
            let field = field.read(cx);
            if field.is_composing() || this.menu.is_some() { return; }
            match event {
                FieldEvent::Cancel => cx.emit(Choice::Cancel),
                FieldEvent::Submit { .. } => this.choose(cx),
                FieldEvent::Changed => {
                    this.query = field.content.trim().to_owned();
                    this.refresh(None, cx);
                }
            }
        });
        let mut rows = model::filter(&items, Scope::All, "");
        let overview = overview::Overview::build(&items, &mut rows);
        Self {
            workspace, preview: preview::Preview::default(), backdrop: backdrop::Backdrop::default(),
            snapshot: library.read(cx).snapshot.clone(), library, menu: None, overview,
            group_filter: GroupFilter::All,
            field, _input: input,
            scope: Scope::All, query: String::new(), items, rows,
            selected: 0, scroll: UniformListScrollHandle::new(),
        }
    }

    fn refresh(&mut self, previous: Option<Target>, cx: &mut Context<Self>) {
        self.preview.clear();
        let items = &self.items;
        let mut rows = model::filter(items, self.scope, &self.query);
        if self.scope == Scope::Folders {
            let catalog = &self.snapshot.catalog;
            if let GroupFilter::Group(id) = self.group_filter
                && !catalog.groups.iter().any(|g| g.0 == id) {
                self.group_filter = GroupFilter::All;
            }
            rows.retain(|&index| {
                self.group_filter.includes(catalog.members.get(&items[index].path).copied())
            });
        }
        self.overview = if self.scope == Scope::All && self.query.is_empty() {
            overview::Overview::build(items, &mut rows)
        } else { overview::Overview::default() };
        self.selected = previous.as_ref().and_then(|target| {
            rows.iter().position(|&index| &items[index].target == target)
        }).unwrap_or(0);
        if previous.is_none() || self.selected == 0 {
            self.scroll = UniformListScrollHandle::new();
        } else {
            self.scroll.scroll_to_item(self.overview.line(self.selected), ScrollStrategy::Nearest);
        }
        self.rows = rows;
        cx.notify();
    }

    fn selected_item(&self) -> Option<&Item> {
        self.items.get(*self.rows.get(self.selected)?)
    }

    fn choose(&self, cx: &mut Context<Self>) {
        if let Some(item) = self.selected_item() {
            cx.emit(Choice::Select(item.target.clone()));
        }
    }
}
