//! 窗口根视图：标题栏标签、侧栏文件树、工具栏、编辑区（语义 / 源码 / 分栏）、大纲浮卡、搜索与浮动统计。
//!
//! 每个标签持有一个窗口化 DocumentHost；完整正文、历史与保存归共享文档会话服务。

use crate::editor::ViewMode;
use crate::nomo_mark::{document_host::{DocumentHost, DocumentEvent, EditTarget, OutlineHeading as Heading}, native_port::NativeWindowPort, session_window::WindowRequest};
use crate::text_document::markdown_session::MarkdownDocumentSessionManager;
use crate::settings::{DocumentNavigationLayout, EditorMode, Settings, StatsMetric};
use crate::theme::Theme;
use crate::ui::components::{ButtonKind, IconName, button, floating_card, icon, slider, small_icon_button, tooltip};
use crate::ui::components::{SIDEBAR_ROW_CONTENT_HEIGHT as TREE_ROW_CONTENT_HEIGHT, SIDEBAR_ROW_GAP as TREE_ROW_GAP, SIDEBAR_ROW_HEIGHT as TREE_ROW_HEIGHT, SIDEBAR_ROW_HOVER as TREE_ROW_HOVER, SIDEBAR_ROW_ICON_SIZE as TREE_ROW_ICON_SIZE, sidebar_row};
use crate::ui::file_tree::FileTree;
use crate::ui::home::{self, Home, HomeEvent, library::{Library, Change as LibraryChange, ReadingPosition}};
use crate::nomo_mark::{link_edit::LinkDraft, protocol::ControlError};
use crate::ui::editor_popovers::{EditorPopover, EditorPopoverEvent, EditorPopoverKind};
use crate::ui::text_field::{FieldEvent, TextField};
use crate::ui::toolbar_i18n::ToolbarLocale;
use crate::ui::chrome::{Chrome, ChromeState, ChromeEvent, ChromeCapability, ChromeCommand, TITLEBAR_HEIGHT, ViewMenuState};
use crate::ui::workspace_surface::{TAB_RAIL_HEIGHT, WorkspaceSurface, tab_inset};
use crate::ui::motion::{self, MotionPreference, ScalarMotion};
use crate::ui::{dialogs::{self, SaveChoice}, toast::Toast};
use crate::ui::popup::{popup, PopupAnchor, PopupPlacement};
use crate::window_placement::WindowPlacement;
use gpui::{
    Animation, AnimationExt, AnyElement, App, AppContext, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, MouseButton, ParentElement, PathPromptOptions, Render, ScrollHandle, ScrollStrategy,
    SharedString, StatefulInteractiveElement, Styled, Subscription, Task, Transformation, UniformListScrollHandle, Window,
    actions, div, ease_in_out, prelude::*, px, radians, uniform_list,
};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

mod explorer;
mod empty_sidebar;
mod explorer_actions;
mod explorer_delete;
mod explorer_ui;
mod explorer_label;
mod explorer_preview;
mod explorer_search;
mod outline;
mod reviews;
mod search;
mod global_search;
mod image_manager;
mod quick_open;
mod focus_mode;
use search::SearchPanel;
mod navigation;
mod toolbar;
mod status;
mod application_dialogs;
pub(crate) use application_dialogs::refresh_interface_locales;
mod mini;
mod document_transition;
mod open_requests;
mod preview_tab;
mod startup;
pub(crate) use startup::WindowStart;
use startup::{Startup, WorkspacePage};
mod recovery_ui;
mod export;
mod print;
mod comparison;
#[cfg(feature = "automation")]
mod automation;
use comparison::{TabItem, ComparisonState};
use open_requests::{OpenRequests, OpenRequest, AfterOpen};
use explorer::ExplorerState;

actions!(
    workspace,
    [
        NewFile, NewWindow, OpenFile, OpenFolder, Save, SaveAs, ExportHtml, ExportPdf, ExportWord, ExportImage, ExportCleanMarkdown, PrintDocument,
        CloseTab, CloseWorkspace, NextTab, PrevTab, Find, FindReplace, ToggleFind, ToggleReplace, FindNext, FindPrev, GlobalFind, OpenImageManager,
        ToggleSource, ModeSemantic, ModeSource, ModeSplit, ToggleEditLock, ToggleOutline, ToggleSidebar, ToggleToolbar,
        ToggleCompactMode, ToggleFocusMode,
        BrowseOpenReviews, BrowseResolvedReviews, BrowseDetachedReviews, AddReview,
        OutlineRight, OutlineLeftTabs, OutlineLeftSplit, ResetOutlinePosition,
        ToggleDocumentLineNumbers, ToggleCodeLineNumbers, ToggleZoomControl, ToggleWritingStats, ToggleLintIndicator, ToggleEditLockButton,
        ToggleTheme, FollowSystemTheme, ToggleTypography, Underline, Highlight, ZoomIn, ZoomOut, ZoomReset, Bold, Italic, Strike, InlineCode, Link,
        Heading1, Heading2, Heading3, Heading4, Heading5, Heading6, ClearFormatting, Paragraph, Quote, BulletList, OrderedList, TaskList, CodeBlock, Table,
        MathBlock, InsertImage, InsertFootnote, InsertToc, InsertCallout, InsertDetails, BlockComment, EditFrontMatter, Rule, PromoteHeading, DemoteHeading, OpenSettings, OpenCommunity, ReportIssue, ShowHome, RecoverDocuments, ToggleMini, Quit
    ]
);

pub(crate) struct Tab {
    key: u64,
    document: Entity<DocumentHost>,
    pub(crate) mode: EditorMode,
    preview: bool,
    // 仅自动留下的白纸延迟显示标签，首段草稿与空白页的复用条件分开判断。
    defer_tab: bool,
    enter_started: Option<Instant>,
    dirty: bool,
    dirty_animation_started: Option<Instant>,
    hover: ScalarMotion,
    close_hover: ScalarMotion,
    active_color: ScalarMotion,
    hidden_hover: ScalarMotion,
    autosave: Option<Task<()>>,
    outline_scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

struct PendingSave {
    document: Entity<DocumentHost>,
    path: PathBuf,
    follow_current: bool,
    close_after: bool,
}

struct OpeningDocument {
    id: u64,
    generation: u64,
    path: Option<PathBuf>,
    request: WindowRequest,
    preview: bool,
    anchor: Option<String>,
}

enum FileStart {
    FirstLineEnd(u64),
    Reading(ReadingPosition),
}

const TREE_ROW_PADDING: f32 = 8.0;
const TREE_ROW_INDENT: f32 = 12.0;
const TREE_LIST_TOP_PADDING: f32 = 4.0;
const TREE_CHEVRON_SLOT: f32 = 16.0;
const TREE_CHEVRON_SIZE: f32 = 12.0;
const TREE_SELECTION_DURATION: Duration = Duration::from_millis(180);
const TREE_CHEVRON_DURATION: Duration = Duration::from_millis(200);
const PAGE_TITLE_FADE: Duration = Duration::from_millis(120);

fn tree_row(indent: f32) -> gpui::Div {
    sidebar_row().pl(px(indent)).pr(px(4.0))
}

fn tree_root_row() -> gpui::Div {
    tree_row(TREE_ROW_INDENT).text_size(px(15.0)).font_weight(FontWeight::SEMIBOLD)
}

// 树行号包含固定的根目录和临时新建行，滚动列表从根目录的第一个子项开始。
// 定位根目录时仍回到列表顶部。
fn tree_list_index(tree_row: usize, insertion: Option<usize>) -> usize {
    tree_row.saturating_sub(1) + usize::from(insertion.is_some_and(|at| at <= tree_row))
}

fn tree_chevron_slot() -> gpui::Div {
    div().w(px(TREE_CHEVRON_SLOT)).h_full().flex_none().flex().items_center()
}

#[derive(Clone, Copy)]
struct TabRailLayout {
    height: f32,
    left_pad: f32,
    right_pad: f32,
    titlebar_drag: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct TreeSelection {
    path: PathBuf,
    index: usize,
    depth: usize,
}

impl TreeSelection {
    fn position(&self) -> (f32, f32) {
        (32.0 + self.depth as f32 * 12.0, self.index as f32 * TREE_ROW_HEIGHT + 8.0)
    }
}

#[derive(Clone)]
struct TreeSelectionAnimation {
    id: usize,
    started: Instant,
    from: (f32, f32),
    to: (f32, f32),
}

fn tree_selection_ease(progress: f32) -> f32 {
    1.0 - (1.0 - progress).powi(3)
}

impl TreeSelectionAnimation {
    fn position(&self) -> (f32, f32) {
        let progress = (self.started.elapsed().as_secs_f32() / TREE_SELECTION_DURATION.as_secs_f32()).min(1.0);
        let progress = tree_selection_ease(progress);
        (
            self.from.0 + (self.to.0 - self.from.0) * progress,
            self.from.1 + (self.to.1 - self.from.1) * progress,
        )
    }
}

fn tree_selection_marker(index: usize, depth: usize, animation: Option<&TreeSelectionAnimation>, color: gpui::Hsla) -> AnyElement {
    let target = (32.0 + depth as f32 * 12.0, 8.0);
    let marker = div().absolute().w(px(2.0)).h(px(14.0)).rounded_full().bg(color).opacity(0.88);
    if let Some(animation) = animation.filter(|animation| animation.started.elapsed() < TREE_SELECTION_DURATION) {
        let from = (animation.from.0, animation.from.1 - index as f32 * TREE_ROW_HEIGHT);
        let id = animation.id;
        marker.with_animation(
            ("tree-selection", id),
            Animation::new(TREE_SELECTION_DURATION).with_easing(tree_selection_ease),
            move |marker, progress| marker
                .left(px(from.0 + (target.0 - from.0) * progress))
                .top(px(from.1 + (target.1 - from.1) * progress)),
        ).into_any_element()
    } else {
        marker.left(px(target.0)).top(px(target.1)).into_any_element()
    }
}

#[derive(Clone)]
struct TreeChevronAnimation {
    path: PathBuf,
    id: usize,
    started: Instant,
    from: f32,
    to: f32,
}

impl TreeChevronAnimation {
    fn rotation(&self) -> f32 {
        let progress = (self.started.elapsed().as_secs_f32() / TREE_CHEVRON_DURATION.as_secs_f32()).min(1.0);
        self.from + (self.to - self.from) * ease_in_out(progress)
    }
}

fn tree_chevron(expanded: bool, path: Option<&Path>, animation: Option<&TreeChevronAnimation>, color: gpui::Hsla) -> AnyElement {
    let target = if expanded { 0.0 } else { -std::f32::consts::FRAC_PI_2 };
    let arrow = icon(IconName::ChevronDown, TREE_CHEVRON_SIZE, color);
    if let Some(animation) = animation.filter(|animation| {
        path.is_some_and(|path| path == animation.path) && animation.started.elapsed() < TREE_CHEVRON_DURATION
    }) {
        let (id, from, to) = (animation.id, animation.from, animation.to);
        arrow.with_animation(
            ("tree-chevron", id),
            Animation::new(TREE_CHEVRON_DURATION).with_easing(ease_in_out),
            move |arrow, progress| arrow.with_transformation(Transformation::rotate(radians(from + (to - from) * progress))),
        ).into_any_element()
    } else {
        arrow.with_transformation(Transformation::rotate(radians(target))).into_any_element()
    }
}

#[derive(Clone)]
struct DocumentServices {manager:MarkdownDocumentSessionManager,_lease:std::sync::Arc<crate::text_document::markdown_session::SessionLease>}
impl gpui::Global for DocumentServices {}

/// 浮层只保留窗口身份/选区和弱文档引用；丢弃时释放输入框及订阅。
struct PendingPopover {
    document: gpui::WeakEntity<DocumentHost>,
    target: EditTarget,
    link: Option<LinkDraft>,
    view: Entity<EditorPopover>,
    _subscription: Subscription,
}

pub struct Workspace {
    focus: FocusHandle,
    home_visible: bool,
    rendered_home_visible: bool,
    layout_preview: Option<bool>,
    sidebar_motion: Option<(motion::Spring<1>, Instant)>,
    focus_mode: focus_mode::FocusMode,
    home_slide: Option<home::SidebarSlide>,
    page_title_started: Option<Instant>,
    link_modifier: bool,
    home: Entity<Home>,
    quick_open: Option<quick_open::Panel>,
    start_blank: bool,
    library: Entity<Library>,
    _home_subscription: Subscription,
    _library_subscription: Subscription,
    chrome: Entity<Chrome>,
    _chrome_subscription: Subscription,
    _motion_activation: Subscription,
    _motion_observer: Subscription,
    normal_window_bounds: gpui::Bounds<gpui::Pixels>,
    _window_bounds_observer: Option<Subscription>,
    #[cfg(target_os = "linux")]
    motion_query: Option<Task<()>>,
    services: Option<MarkdownDocumentSessionManager>,
    owner: String,
    opening: Vec<OpeningDocument>,
    open_requests: OpenRequests,
    pending_saves: Vec<PendingSave>,
    export_job: Option<export::ExportJob>,
    pending_document_transition: Option<document_transition::PendingDocumentTransition>,
    pending_tree_click: Option<Task<()>>,
    deferred_open: Option<OpenRequest>,
    tree_animation: Option<TreeChevronAnimation>,
    tree_animation_id: usize,
    tree_selection: Option<TreeSelection>,
    tree_selection_animation: Option<TreeSelectionAnimation>,
    tree_selection_animation_id: usize,
    close_prompt: bool,
    closing_window: bool,
    waiting_library_close: bool,
    pub(crate) tabs: Vec<Tab>,
    pub(crate) active: usize,
    comparison: ComparisonState,
    tab_scroll: ScrollHandle,
    toolbar_visible_tools: usize,
    toolbar_trigger_bounds: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    toolbar_popup_anchors: [Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>; 6],
    toolbar_popup: Option<toolbar::ToolbarPopup>,
    toolbar_popup_focus: FocusHandle,
    toolbar_target: Option<bool>,
    toolbar_motion: Option<(Instant, usize, f32, f32, Duration)>,
    toolbar_motion_id: usize,
    toolbar_motion_task: Option<Task<()>>,
    toolbar_mode_target: Option<f32>,
    toolbar_mode_motion: Option<(Instant, usize, f32, f32)>,
    toolbar_mode_motion_id: usize,
    tab_overflow: Rc<Cell<bool>>,
    tab_menu_open: bool,
    tab_menu_button_bounds: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    tab_action_hover: ScalarMotion,
    surface: WorkspaceSurface,
    status_ui: status::StatusUi,
    mini: mini::MiniState,
    tree: Option<FileTree>,
    explorer: ExplorerState,
    pub(crate) search: Option<SearchPanel>,
    search_position: Option<gpui::Point<gpui::Pixels>>,
    last_search: String,
    global_search: Option<global_search::SearchWindowState>,
    image_manager: Option<image_manager::ImageManagerState>,
    search_destination: Option<(u64, global_search::Jump)>,
    popover: Option<PendingPopover>,
    outline_scroll: UniformListScrollHandle,
    outline_ui: outline::OutlineUi,
    review_ui: reviews::ReviewUi,
    navigation: navigation::NavigationState,
    empty_sidebar: empty_sidebar::EmptySidebar,
    tree_scroll: UniformListScrollHandle,
    /// 待显示的短提示；渲染时消费，同一条消息再次出现也会重新计时。
    notice: Option<SharedString>,
    failure_notice: Option<SharedString>,
    last_notice: Option<SharedString>,
    toast: Option<Entity<Toast>>,
    /// 工具栏内容宽度滑杆是否正在拖动。
    width_dragging: bool,
    startup: Startup,
    application_dialogs: application_dialogs::ApplicationDialogs,
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Workspace {
    pub fn new(
        start: WindowStart,
        normal_window_bounds: gpui::Bounds<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // 只有进程首窗查询上次会话。一起恢复的其他窗口由首窗直接交付布局。
        let startup = start.initial(cx.try_global::<DocumentServices>().is_none()
            && cx.global::<Settings>().bool("restoreSessionOnStartup"));
        let start_blank = startup.page(true, None).needs_blank(cx.global::<Settings>().compact_mode);
        let home_visible = startup == Startup::Ready && !start_blank;
        let library = home::library::shared(cx);
        // 编辑页独占连体标签轮廓；主页使用平面左右分栏。
        let surface = WorkspaceSurface::default();
        let home = cx.new(|cx| Home::new(library.clone(), home_visible, window, cx));
        let home_subscription = cx.subscribe_in(&home, window, |workspace, _, event, window, cx| match event {
            HomeEvent::Open { path, directory } => workspace.open_record(path, *directory, window, cx),
            HomeEvent::OpenWindow(path, folder) => workspace.open_batch([OpenRequest {
                path: Some(path.clone()), new_window: true,
                check_record: Some(if *folder { home::EntryKind::Folder } else { home::EntryKind::File }),
                ..Default::default()
            }], window, cx),
            HomeEvent::OpenFavoriteFolder(path) => workspace.open_batch([OpenRequest {
                path: Some(path.clone()),
                favorite_folder: true,
                check_record: Some(home::EntryKind::Folder),
                ..Default::default()
            }], window, cx),
            HomeEvent::NewFile => workspace.new_file(window, cx),
            HomeEvent::OpenFile => workspace.prompt_open(false, window, cx),
            HomeEvent::OpenFolder => workspace.prompt_open(true, window, cx),
            HomeEvent::Place { item, placement } => workspace.place_tree_entry(item.clone(), placement.clone(), cx),
        });
        let mut last_library_error = None;
        let library_subscription = cx.observe_in(&library, window, move |workspace, library, window, cx| {
            if let Some(tree) = &mut workspace.tree { tree.set_order(library.read(cx).snapshot.order.clone()); }
            if workspace.explorer.drag.committing && !library.read(cx).is_busy() && (workspace.explorer.drag.order_only() || library.read(cx).error.is_some()) { workspace.explorer.drag.end(workspace.explorer.reduce_motion); }
            let error = library.read(cx).error.as_ref();
            let error_key = error.map(|error| {
                let mut hash = DefaultHasher::new();
                error.hash(&mut hash);
                hash.finish()
            });
            // 任务结束也会 notify；持续的同一个后台错误只提示一次，恢复后允许再次提示。
            if !workspace.home_visible && error_key != last_library_error {
                if let Some(error) = error { workspace.failure_notice = Some(error.render(super::toolbar_i18n::ToolbarLocale::current(cx)).into()); }
            }
            last_library_error = error_key;
            workspace.refresh_quick_library(cx);
            if workspace.waiting_library_close && !library.read(cx).is_busy() {
                workspace.waiting_library_close = false;
                if workspace.tabs.is_empty() && workspace.opening.is_empty() {
                    crate::save_closing_workspace_placement(workspace, window, cx);
                    window.remove_window();
                }
            }
            cx.notify();
        });
        // 一个应用共享索引/搜索/统计服务；进程目录避免第二实例清理活动缓存。
        let service = if let Some(service)=cx.try_global::<DocumentServices>() {Ok(service.manager.clone())} else {
            let root = crate::settings::config_path().and_then(|p|p.parent().map(|p|p.join("gpui-sessions")))
                .unwrap_or_else(||std::env::temp_dir().join("nomo-gpui-sessions"))
                .join(format!("{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()));
            crate::text_document::markdown_session::SessionLease::acquire(&root).and_then(|lease| MarkdownDocumentSessionManager::new(root).map(|manager| {cx.set_global(DocumentServices{manager:manager.clone(),_lease:std::sync::Arc::new(lease)});manager}))
        };
        let service_error=service.as_ref().err().map(|e|ToolbarLocale::current(cx).app_format("workspace.sessionFailed", &[("error", &e.to_string())]).into());
        let this=cx.entity().downgrade();
        window.on_window_should_close(cx,move |window,cx| this.update(cx,|workspace,cx| workspace.request_close_window(window,cx)).unwrap_or(true));
        let chrome=cx.new(Chrome::new);
        let chrome_subscription=cx.subscribe_in(&chrome,window,|workspace,_,event,window,cx|workspace.chrome_event(event,window,cx));
        let window_bounds_observer = (!cfg!(windows)).then(|| {
            let workspace = cx.weak_entity();
            // Mini 会在借用 Workspace 时同步尺寸通知。由 Chrome 接收，等当前更新结束再记录。
            chrome.update(cx, |_, cx| cx.observe_window_bounds(window, move |_, window, cx| {
                let gpui::WindowBounds::Windowed(bounds) = window.window_bounds() else { return; };
                if window.is_maximized() { return; }
                let workspace = workspace.clone();
                cx.defer(move |cx| {
                    let _ = workspace.update(cx, |workspace, _| {
                        if !workspace.mini.has_native_bounds() { workspace.normal_window_bounds = bounds; }
                    });
                });
            }))
        });
        if window.is_window_active() { cx.set_global(crate::LastActiveWorkspace(window.window_handle())); }
        let motion_activation = cx.observe_window_activation(window, |workspace, window, cx| {
            if window.is_window_active() {
                cx.set_global(crate::LastActiveWorkspace(window.window_handle()));
                #[cfg(target_os = "macos")]
                cx.notify();
                if let Some(tree)=&workspace.tree {crate::webdav::offline::request(&tree.root);}
                workspace.refresh_system_motion(cx);
                if !workspace.home_visible {
                    for tab in &workspace.tabs {
                        if tab.document.read(cx).is_visible() {
                            tab.document.update(cx, |host, cx| host.check_visible_images(cx));
                        }
                    }
                }
                if let Some(document)=workspace.document(){let _=document.update(cx,|host,cx|host.set_active(true,cx));}
                if workspace.home_visible { workspace.home.update(cx, |home, cx| home.refresh(cx)); }
                workspace.resume_application_dialogs(window, cx);
            } else {
                workspace.explorer.preview.clear();
                workspace.finish_navigation_resize(cx);
            }
        });
        let motion_observer = cx.observe_global::<MotionPreference>(|workspace, cx| {
            let reduced = cx.global::<MotionPreference>().reduced;
            workspace.set_motion_preference(reduced);
            cx.notify();
        });
        Theme::arm_ui_transition(cx);
        let mut workspace = Self {
            focus: cx.focus_handle(),
            home_visible, home, library, link_modifier: false,
            quick_open: None, start_blank,
            rendered_home_visible: home_visible,
            layout_preview: None,
            sidebar_motion: None,
            focus_mode: Default::default(),
            home_slide: None,
            page_title_started: None,
            _home_subscription: home_subscription,
            _library_subscription: library_subscription,
            chrome,
            _chrome_subscription: chrome_subscription,
            _motion_activation: motion_activation,
            _motion_observer: motion_observer,
            normal_window_bounds,
            _window_bounds_observer: window_bounds_observer,
            #[cfg(target_os = "linux")]
            motion_query: None,
            services: service.ok(),
            owner: format!("workspace-{:?}",cx.entity_id()),
            opening: Vec::new(), open_requests: OpenRequests::default(), pending_saves: Vec::new(), export_job: None, pending_document_transition: None, pending_tree_click: None, deferred_open: None,
            tree_animation: None, tree_animation_id: 0,
            tree_selection: None, tree_selection_animation: None, tree_selection_animation_id: 0,
            close_prompt:false, closing_window:false, waiting_library_close:false,
            tabs: Vec::new(),
            active: 0,
            comparison: ComparisonState::new(cx),
            tab_scroll: ScrollHandle::new(),
            toolbar_visible_tools: 0,
            toolbar_trigger_bounds: Rc::new(Cell::new(None)),
            toolbar_popup_anchors: std::array::from_fn(|_| Rc::new(Cell::new(None))),
            toolbar_popup: None,
            toolbar_popup_focus: cx.focus_handle(),
            toolbar_target: None,
            toolbar_motion: None,
            toolbar_motion_id: 0,
            toolbar_motion_task: None,
            toolbar_mode_target: None,
            toolbar_mode_motion: None,
            toolbar_mode_motion_id: 0,
            tab_overflow: Rc::new(Cell::new(false)),
            tab_menu_open: false,
            tab_menu_button_bounds: Rc::new(Cell::new(None)),
            tab_action_hover: ScalarMotion::default(),
            surface,
            status_ui: status::StatusUi::new(cx),
            tree: None,
            explorer: ExplorerState::default(),
            search: None,
            search_position: None,
            last_search: String::new(),
            global_search: None,
            image_manager: None,
            search_destination: None,
            popover: None,
            outline_scroll: UniformListScrollHandle::new(),
            outline_ui: outline::OutlineUi::new(window, cx),
            review_ui: reviews::ReviewUi::default(),
            navigation: navigation::NavigationState::new(cx),
            empty_sidebar: empty_sidebar::EmptySidebar::default(),
            tree_scroll: UniformListScrollHandle::new(),
            notice: None,
            failure_notice: service_error,
            last_notice: None,
            toast: None,
            width_dragging: false,
            startup,
            application_dialogs: Default::default(),
            mini: Default::default(),
        };
        workspace.refresh_system_motion(cx);
        workspace.init_layout_store(cx);
        workspace.init_tree_search(window, cx);
        workspace.observe_tree_visibility(window, cx);
        window.focus(&workspace.focus, cx);
        workspace.start_application_dialogs(window, cx);
        if let WindowStart::Open(paths) = start {
            for path in paths {
                workspace.enqueue_open_request(OpenRequest {
                    path: Some(path), external: true, ..Default::default()
                }, cx);
            }
            if startup == Startup::WaitingForLayout && (workspace.services.is_none() || !workspace.has_startup_layout(cx)) {
                workspace.startup = Startup::Opening;
            }
            workspace.drain_open_requests(window, cx);
        } else if let WindowStart::ParentFolder { root, child } = start {
            workspace.open_batch([OpenRequest {
                path: Some(root), folder_child: Some(child), ..Default::default()
            }], window, cx);
        }
        #[cfg(feature = "automation")]
        workspace.start_automation(window, cx);
        workspace
    }

    fn set_motion_preference(&mut self, reduced: bool) {
        self.explorer.reduce_motion = reduced;
        self.outline_ui.set_reduced_motion(reduced);
        self.surface.set_reduced_motion(reduced);
        self.tab_action_hover.retime(reduced, Duration::from_millis(150));
        for tab in &mut self.tabs {
            tab.hover.retime(reduced, Duration::from_millis(150));
            tab.close_hover.retime(reduced, Duration::from_millis(150));
            tab.active_color.retime(reduced, Duration::from_millis(150));
            tab.hidden_hover.retime(reduced, Duration::from_millis(120));
        }
        if reduced {
            self.page_title_started = None;
            self.tree_animation = None;
            self.tree_selection_animation = None;
            self.explorer.scroll_animation = None;
        }
    }

    fn apply_system_motion(&mut self, reduced: bool, cx: &mut Context<Self>) {
        self.set_motion_preference(reduced);
        if reduced { Theme::finish_ui_transition(cx); }
        if cx.global::<MotionPreference>().reduced != reduced {
            cx.set_global(MotionPreference { reduced });
        }
        cx.notify();
    }

    fn refresh_system_motion(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "windows")]
        self.apply_system_motion(explorer::system_reduce_motion(), cx);
        #[cfg(target_os = "macos")]
        self.apply_system_motion(motion::macos_reduce_motion(), cx);
        #[cfg(target_os = "linux")]
        {
            let query = cx.background_executor().spawn(motion::linux_reduce_motion());
            self.motion_query = Some(cx.spawn(async move |workspace, cx| {
                let result = query.await;
                let _ = workspace.update(cx, |workspace, cx| match result {
                    Ok(reduced) => workspace.apply_system_motion(reduced, cx),
                    Err(error) => eprintln!("{error}"),
                });
            }));
        }
    }

    pub(crate) fn tab(&self) -> Option<&Tab> {
        if self.home_visible { None } else { self.tabs.get(self.active) }
    }

    pub(crate) fn show_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if cx.global::<Settings>().compact_mode {
            self.toggle_quick_open(window, cx);
            return;
        }
        if self.closing_window || window.has_active_prompt() { return; }
        if self.folder_open_pending() { self.cancel_close(cx); }
        self.startup = Startup::Ready;
        self.open_requests.fallback_tab = None;
        self.next_open_intent();
        self.open_requests.pending.clear();
        self.open_requests.checking_record.take();
        self.pending_tree_click.take();
        self.deferred_open = None;
        for opening in &self.opening { opening.request.cancel(); }
        if self.home_visible { return; }
        if let Some(document) = self.document() {
            if !self.prepare_document_transition(&document, false, window, cx, |workspace, window, cx| workspace.show_home(window, cx)) { return; }
        }
        if !self.leave_mini(window, cx) { return; }
        if !self.show_members(&[], cx) { return; }
        if let Some(document) = self.document() {
            document.update(cx, |host, cx| host.finish_draft_title(cx));
        }
        self.record_layout(cx);
        for opening in &self.opening { opening.request.cancel(); }
        self.pending_tree_click.take();
        self.deferred_open = None;
        self.popover = None;
        self.toolbar_popup = None;
        self.tab_menu_open = false;
        self.dismiss_search(cx);
        self.close_status(cx);
        self.outline_ui.clear_document();
        self.finish_navigation_resize(cx);
        self.home_visible = true;
        self.navigation.tree_visible = false;
        self.suspend_tree(cx);
        self.surface.clear();
        self.home.update(cx, |home, cx| home.set_active(true, cx));
        window.set_window_title("Nomo");
        window.focus(&self.home.focus_handle(cx), cx);
        cx.notify();
    }

    fn document(&self) -> Option<Entity<DocumentHost>> { self.tab().map(|tab|tab.document.clone()) }

    #[cfg(feature = "automation")]
    pub fn open_path(&mut self,path:&Path,window:&mut Window,cx:&mut Context<Self>) {
        if self.waiting_library_close { self.waiting_library_close=false; self.cancel_close(cx); }
        self.pending_tree_click.take();
        self.deferred_open=None;
        self.enqueue_open_request(OpenRequest {
            path: Some(path.to_path_buf()),
            choose_window: true,
            home_folder: self.home_visible && path.is_dir(),
            ..Default::default()
        }, cx);
        self.drain_open_requests(window, cx);
    }

    fn cancel_preview_opens(&self, except: Option<&Path>) {
        for opening in &self.opening {
            if opening.preview && opening.path.as_deref() != except {
                opening.request.cancel();
            }
        }
    }

    fn open_path_with_preview(&mut self,path:&Path,preview:bool,window:&mut Window,cx:&mut Context<Self>) {
        self.open_path_with_anchor(path,preview,None,window,cx);
    }

    fn open_markdown_link(&mut self,path:&Path,anchor:Option<String>,window:&mut Window,cx:&mut Context<Self>) {
        self.pending_tree_click.take();
        self.deferred_open=None;
        self.open_path_with_anchor(path,false,anchor,window,cx);
    }

    fn open_path_with_anchor(&mut self,path:&Path,preview:bool,anchor:Option<String>,window:&mut Window,cx:&mut Context<Self>) {
        self.enqueue_open(Some(path.to_path_buf()), preview, anchor, false, cx);
        self.drain_open_requests(window, cx);
    }

    fn open_path_now(&mut self, mut request: OpenRequest, window: &mut Window, cx: &mut Context<Self>) {
        if !self.mini.owns_open(request.generation) && self.mini.origin().is_none() && !self.leave_mini(window,cx) {return;}
        let Some(path) = request.path.take() else { return; };
        let generation = request.generation;
        if self.explorer.mutating.iter().any(|busy| path.starts_with(busy)) {self.notice=Some(ToolbarLocale::current(cx).app_text("workspace.fileBusy").into());cx.notify();return;}
        let folder_request = request.home_folder || request.folder_child.is_some();
        let remote_folder = crate::webdav::is_remote(&path) && folder_request;
        let metadata = if crate::webdav::is_remote(&path) { crate::webdav::offline::local_path(&path).and_then(std::fs::metadata) } else { path.metadata() };
        if request.search_jump.is_some() && !metadata.as_ref().is_ok_and(|entry| entry.is_file()) {
            if let Some(jump) = request.search_jump.take() { jump.stale(cx); }
            return;
        }
        if folder_request && !remote_folder && !metadata.as_ref().is_ok_and(|meta| meta.is_dir()) {
            let cause = metadata.err().map_or(std::io::ErrorKind::NotFound, |error| error.kind());
            let message = home::EntryKind::Folder.access_error(&path, cause);
            self.failure_notice = Some(message.render(ToolbarLocale::current(cx)).into());
            cx.notify();
            return;
        }
        let metadata = metadata.ok();
        if request.document_only && metadata.as_ref().is_some_and(|metadata| !metadata.is_file()) {
            let locale = ToolbarLocale::current(cx);
            let message = locale.app_format("workspace.openFailed", &[("error", locale.app_text("preview.notFile"))]);
            self.failure_notice = Some(message.into());
            cx.notify();
            return;
        }
        if remote_folder || metadata.is_some_and(|metadata| metadata.is_dir()) {
            self.cancel_preview_opens(None);
            let root=crate::webdav::document_path(&path);
            let reveal = request.folder_child.map(|child| root.join(child));
            self.open_folder_workspace(root, reveal, None, window, cx);
            return;
        }
        let path = crate::webdav::document_path(&path);
        if self.explorer.mutating.iter().any(|busy| path.starts_with(busy)) {self.notice=Some(ToolbarLocale::current(cx).app_text("workspace.fileBusy").into());cx.notify();return;}
        let anchor = request.anchor.take();
        if request.external && generation == self.open_requests.generation {
            self.open_requests.external_target = Some(path.clone());
        }
        if let Some(key)=self.saved_path_key(&path) {
            if generation == self.open_requests.generation {
                self.open_saved_member_at(key, generation, anchor, request.search_jump.take(), window, cx);
            }
            return;
        }
        if let Some(jump) = request.search_jump.take() { self.search_destination = Some((generation, jump)); }
        let preview=request.preview && cx.global::<Settings>().bool("filePreviewEnabled");
        self.cancel_preview_opens(Some(&path));
        if let Some(index)=self.tabs.iter().position(|tab|tab.document.read(cx).path().as_ref()==Some(&path)) {
            if !preview {self.tabs[index].preview=false;}
            self.activate_after_open(index,generation,AfterOpen {anchor,record_recent:true,..Default::default()},window,cx);
            return;
        }
        if let Some(opening)=self.opening.iter_mut().find(|opening|opening.path.as_ref()==Some(&path) && opening.request.check().is_ok()) {
            opening.generation = generation;
            if !preview {opening.preview=false;}
            if anchor.is_some() {opening.anchor=anchor;}
            return;
        }
        // 同一路径的过期请求必须先释放会话，才能重新打开。
        if self.opening.iter().any(|opening|opening.path.as_ref()==Some(&path)) {
            self.deferred_open=Some(OpenRequest { path: Some(path), preview, anchor, ..request });
            return;
        }
        let source = if request.newly_created { application_dialogs::OpenSource::NewFile } else { application_dialogs::OpenSource::File };
        self.open_document_from(Some(path),preview,anchor,source,generation,window,cx);
    }

    fn open_tree_file(&mut self,path:PathBuf,click_count:usize,window:&mut Window,cx:&mut Context<Self>) {
        self.pending_tree_click.take();
        self.deferred_open=None;
        let path = crate::webdav::document_path(&path);
        self.cancel_preview_opens(Some(&path));
        if click_count>=2 {
            self.open_path_with_preview(&path,false,window,cx);
        } else {
            self.pending_tree_click=Some(cx.spawn_in(window,async move |this,cx| {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let _=this.update_in(cx,|workspace,window,cx|workspace.open_path_with_preview(&path,true,window,cx));
            }));
        }
    }

    fn sync_tree_selection(&mut self, animate: bool, cx: &App) {
        let next = self.tab().and_then(|tab| tab.document.read(cx).path()).and_then(|path| {
            let rows = self.tree.as_ref()?.rows();
            let insertion = self.tree_create_insertion(&rows);
            rows.iter().enumerate()
                .find(|(_, row)| !row.entry.is_dir && (row.entry.path == path || row.entry.resolved_path.as_ref() == Some(&path)))
                .map(|(index, row)| {
                    let index = tree_list_index(index + 1, insertion);
                    TreeSelection { path, index, depth: row.depth }
                })
        });
        let changed = self.tree_selection != next;
        if animate && !changed { return; }

        let previous = self.tree_selection.take();
        let previous_animation = self.tree_selection_animation.take();
        let (offset, height) = {
            let scroll = self.tree_scroll.0.borrow();
            (f32::from(scroll.base_handle.offset().y), f32::from(scroll.base_handle.bounds().size.height))
        };
        let visible = |index: usize| {
            let top = index as f32 * TREE_ROW_HEIGHT + offset;
            height > 0.0 && top < height && top + TREE_ROW_HEIGHT > 0.0
        };

        if animate && changed {
            if let (Some(previous), Some(next)) = (&previous, &next) {
                if !self.explorer.reduce_motion && visible(previous.index) && visible(next.index) {
                    let from = previous_animation.as_ref()
                        .filter(|animation| animation.started.elapsed() < TREE_SELECTION_DURATION)
                        .map(TreeSelectionAnimation::position)
                        .unwrap_or_else(|| previous.position());
                    self.tree_selection_animation_id = self.tree_selection_animation_id.wrapping_add(1);
                    self.tree_selection_animation = Some(TreeSelectionAnimation {
                        id: self.tree_selection_animation_id,
                        started: Instant::now(),
                        from,
                        to: next.position(),
                    });
                }
            }
            if let Some(next) = &next {
                if height > 0.0 { self.tree_scroll.scroll_to_item(next.index, ScrollStrategy::Top); }
            }
        }
        self.tree_selection = next;
    }

    fn animate_tree_chevron(&mut self,path:PathBuf,expanded:bool) {
        if self.explorer.reduce_motion { self.tree_animation=None; return; }
        let from=self.tree_animation.as_ref()
            .filter(|animation|animation.path==path && animation.started.elapsed()<TREE_CHEVRON_DURATION)
            .map(TreeChevronAnimation::rotation)
            .unwrap_or(if expanded {-std::f32::consts::FRAC_PI_2} else {0.0});
        let to=if expanded {0.0} else {-std::f32::consts::FRAC_PI_2};
        self.tree_animation_id=self.tree_animation_id.wrapping_add(1);
        self.tree_animation=Some(TreeChevronAnimation {path,id:self.tree_animation_id,started:Instant::now(),from,to});
    }

    // 精简模式启动和关闭最后一篇共用空白页。已有文档或打开请求时不抢占焦点。
    fn ensure_blank_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() && self.comparison.items.is_empty()
            && !self.home_visible && !self.closing_window && !self.folder_open_pending()
            && self.opening.is_empty() && self.open_requests.pending.is_empty()
        {
            let generation = self.next_open_intent();
            self.open_document_from(None, false, None, application_dialogs::OpenSource::BlankPage, generation, window, cx);
        }
    }

    fn open_document_from(&mut self,path:Option<PathBuf>,preview:bool,anchor:Option<String>,source:application_dialogs::OpenSource,generation:u64,window:&mut Window,cx:&mut Context<Self>) {
        let Some(manager)=self.services.clone() else {return;};
        // 已核准关闭的标签走关闭门禁，不能再次提交已明确放弃的失败输入。
        let blank_page = matches!(source, application_dialogs::OpenSource::BlankPage);
        let replacing_last = blank_page && self.comparison.last_close.is_some();
        if !blank_page && let Some(current)=self.document() {
            let (path, anchor, source) = (path.clone(), anchor.clone(), source.clone());
            if !self.prepare_document_transition(&current, false, window, cx, move |workspace, window, cx| {
                workspace.open_document_from(path, preview, anchor, source, generation, window, cx);
            }) { return; }
        }
        if !self.begin_recovery_attempt(&source,cx) { self.cancel_saved_request(&source);return; }
        self.mark_saved_loading(&source);
        let request=WindowRequest::default();
        let open_profile=crate::open_profile::OpenProfile::begin();
        let loading_profile=open_profile.clone();
        // 查询服务按 owner 取消任务；每文档独立 owner 防止后台标签误取消活动文档。
        let id=comparison::next_tab_key();
        let layout_doc=self.saved_open_document(&source);
        let replace_blank = match &source {
            application_dialogs::OpenSource::File | application_dialogs::OpenSource::NewFile
                if path.is_some() => self.replaceable_blank(cx),
            application_dialogs::OpenSource::Recovery(_, _, None, _) | application_dialogs::OpenSource::DiskRecovery(_, None, _)
                if self.is_blank_page(cx) => self.replaceable_blank(cx),
            _ => None,
        };
        let owner=match &source { application_dialogs::OpenSource::Reload(document,_) | application_dialogs::OpenSource::DiskRecovery(_,Some(document),_) | application_dialogs::OpenSource::Recovery(_,false,Some(document),_) => document.read(cx).port().owner, _ => format!("{}:document-{}",self.owner,id) };
        let first_file_open = path.is_some() && anchor.is_none()
            && matches!(&source, application_dialogs::OpenSource::File | application_dialogs::OpenSource::NewFile);
        let reading_position = path.as_ref().filter(|_| first_file_open && matches!(source, application_dialogs::OpenSource::File))
            .map(|path| self.library.update(cx, |library, cx| library.reading_position(path.clone(), cx)));
        self.opening.push(OpeningDocument {id,generation,path:path.clone(),request:request.clone(),preview,anchor});
        let requested=path.clone();
        let recovery=match &source {application_dialogs::OpenSource::Recovery(candidate,copy,_,_)=>Some((candidate.clone(),*copy)),application_dialogs::OpenSource::Layout(_,Some(candidate))=>Some((candidate.clone(),false)),_=>None};
        let fresh=matches!(&source,application_dialogs::OpenSource::Reload(_,_)|application_dialogs::OpenSource::DiskRecovery(_,_,_));
        if !blank_page { self.last_notice=Some(ToolbarLocale::current(cx).app_text("workspace.opening").into()); }
        let mut restored_layout=layout_doc;
        let task=cx.background_executor().spawn(async move {
            request.check()?;
            let port=match recovery {
                Some((candidate,copy)) => { let status=manager.adopt_recovery(&owner,&candidate,copy,||request.check().is_err()).map_err(|error|ControlError::HostFailure(error.to_string()))?; NativeWindowPort {manager,owner,document_id:status.document_id} },
                None if fresh => { let status=manager.open_with_policy(&owner,path.clone(),None,true).map_err(|error|ControlError::HostFailure(error.to_string()))?; NativeWindowPort {manager,owner,document_id:status.document_id} },
                _ => NativeWindowPort::open_in(manager,owner,path.clone(),path.is_none().then(String::new))?,
            };
            if let Some(profile)=&loading_profile {profile.stage("session_ready_ms");}
            let position = match reading_position {
                Some(receive) => receive.await.unwrap_or_else(|error| {
                    crate::app_logger::warn("Home", &format!("未能取得文档阅读位置：{error}"));
                    None
                }),
                None => None,
            };
            let loaded=(|| {
                if let Some(saved)=&mut restored_layout {if let Some(line)=saved.legacy_line.take() {
                    let byte=port.manager.legacy_line_byte(&port.owner,&port.document_id,line,||request.check().is_err()).map_err(|error|ControlError::HostFailure(error.to_string()))?;
                    saved.byte=byte;
                    if saved.selection==crate::nomo_mark::protocol::DocumentSelection::default() {saved.selection=crate::nomo_mark::protocol::DocumentSelection::caret(byte);}
                }}
                let status = port.status()?;
                if let Some(position) = position {
                    match port.load_reading_position(status.revision, position.byte.min(status.byte_length), &request) {
                        Ok((loaded, byte)) => return Ok((loaded, Some(FileStart::Reading(ReadingPosition { byte, ..position })))),
                        Err(ControlError::Stale) => return Err(ControlError::Stale),
                        Err(error) => crate::app_logger::warn("Workspace", &format!("无法加载上次阅读处：{error}")),
                    }
                }
                if first_file_open {
                    return port.load_first_line_end(status.revision, &request).map(|(loaded, byte)| (loaded, Some(FileStart::FirstLineEnd(byte))));
                }
                let loaded = match restored_layout.as_ref().map(|doc| doc.byte) {
                    Some(byte) if byte > 0 => port.load_group(status.revision, byte.min(status.byte_length), None, &request)?,
                    _ => port.load_initial_group(status.revision, &request)?,
                };
                Ok((loaded, None))
            })();
            if let (Some(profile),Ok((loaded, _)))=(&loading_profile,&loaded) {
                profile.stage("window_ready_ms");
                if let Ok(progress)=port.manager.query_structure(&port.owner,loaded.index.clone(),crate::text_document::StructureQuery::Progress) {
                    profile.value("indexed_bytes_at_window",progress.indexed_bytes);
                    profile.value("document_bytes",progress.total_bytes);
                }
            }
            Ok::<_,ControlError>((port,loaded,restored_layout))
        });
        cx.spawn_in(window,async move |this,cx| {
            let (result,cleanup,layout_doc)=match task.await {
                Ok((port,Ok(loaded),layout))=>(Ok((port.clone(),loaded)),Some(port),layout),
                Ok((port,Err(error),layout))=>(Err(error),Some(port),layout),
                Err(error)=>(Err(error),None,None),
            };
            // 文件也可能在窗口选择或后台加载期间失联。只在实际打开失败时复核源路径。
            let access_error = if matches!(&source, application_dialogs::OpenSource::File)
                && matches!(&result, Err(ControlError::HostFailure(_))) && let Some(path) = requested.clone() {
                cx.background_executor().spawn(async move { home::EntryKind::File.check_access(&path).err() }).await
            } else { None };
            let completed_path=requested.clone();
            let accepted=this.update_in(cx,|workspace,window,cx| {
                let Some(opening)=workspace.opening.iter().find(|opening|opening.id==id) else {return false;};
                if opening.request.check().is_err() {return false;}
                let preview=opening.preview && cx.global::<Settings>().bool("filePreviewEnabled");
                let anchor=opening.anchor.clone();
                let generation=opening.generation;
                // 过期的预览不能替换用户刚刚切回的文档。固定打开仍按队列完成。
                if preview && generation != workspace.open_requests.generation { return false; }
                match result {
                    Ok((port,(loaded, file_start)))=> {
                        let mode=match &source {application_dialogs::OpenSource::Layout(_,_)=>layout_doc.as_ref().map(|doc|doc.mode).unwrap_or(EditorMode::Semantic),application_dialogs::OpenSource::Reload(previous,_)|application_dialogs::OpenSource::DiskRecovery(_,Some(previous),_)|application_dialogs::OpenSource::Recovery(_,false,Some(previous),_)=>workspace.tabs.iter().find(|tab|tab.document==*previous).map(|tab|tab.mode).unwrap_or(cx.global::<Settings>().default_mode),_=>cx.global::<Settings>().default_mode};
                        let mut status=match port.status(){Ok(status)=>status,Err(e)=>{workspace.notice=Some(e.to_string().into());return false;}};
                        let lock_on_open = match &source {
                            application_dialogs::OpenSource::Reload(previous, _)
                            | application_dialogs::OpenSource::DiskRecovery(_, Some(previous), _)
                            | application_dialogs::OpenSource::Recovery(_, false, Some(previous), _) => previous.read(cx).editing_locked(),
                            application_dialogs::OpenSource::NewFile => false,
                            _ => cx.global::<Settings>().bool("openMarkdownReadOnly")
                                && status.path.as_deref().map(Path::new).is_some_and(comparison::markdown_path),
                        };
                        if lock_on_open && !status.editing_locked {
                            if let Err(error) = port.set_editing_locked(true) {
                                workspace.failure_notice = Some(error.to_string().into());
                                return false;
                            }
                            status.editing_locked = true;
                        }
                        let mut adapter=match crate::nomo_mark::host::WindowHostAdapter::new(loaded.input,format!("workspace-window-{id}"),0,loaded.context) {
                            Ok(adapter)=>adapter,Err(e)=>{workspace.notice=Some(e.to_string().into());return false;}
                        };
                        let file_start = file_start.filter(|_| anchor.is_none());
                        if let Some(start) = &file_start {
                            let byte = match start { FileStart::FirstLineEnd(byte) => *byte, FileStart::Reading(position) => position.byte };
                            adapter.selection = crate::nomo_mark::protocol::DocumentSelection::caret(byte);
                        }
                        let focus_before_open=workspace.tab().map(|tab|tab.key);
                        let mut reload_selection=None;
                        let mut tab_key=match &source {application_dialogs::OpenSource::Layout(key,_)=>*key,_=>id};
                        if let application_dialogs::OpenSource::Recovery(_,false,Some(previous),revision)=&source {
                            let Some(index)=workspace.tabs.iter().position(|tab|tab.document==*previous) else {return false;};
                            if workspace.review_ui.has_draft(previous) || previous.read(cx).status().revision!=*revision || previous.read(cx).is_dirty(cx) {
                                workspace.failure_notice=Some(ToolbarLocale::current(cx).app_text("workspace.draftChanged").into());return false;
                            }
                            workspace.cancel_export_for(previous);
                            if let Err(error)=previous.update(cx,|host,cx|host.close_document(false,cx)){workspace.failure_notice=Some(error.to_string().into());return false;}
                            application_dialogs::clear_external_after_save(workspace,previous,cx);
                            workspace.forget_document_transition(previous);
                            workspace.pending_saves.retain(|pending|pending.document!=*previous);
                            tab_key=workspace.tabs.remove(index).key;workspace.active=workspace.active.saturating_sub(usize::from(index<workspace.active)).min(workspace.tabs.len().saturating_sub(1));
                        }
                        let replacement=match &source {application_dialogs::OpenSource::Reload(previous,revision)=>Some((previous,*revision,true)),application_dialogs::OpenSource::DiskRecovery(_,Some(previous),revision)=>Some((previous,*revision,false)),_=>None};
                        if let Some((previous,revision,discard))=replacement {
                            let Some(index)=workspace.tabs.iter().position(|tab|tab.document==*previous) else {return false;};
                            if workspace.review_ui.has_draft(previous) || previous.read(cx).status().revision!=revision {workspace.failure_notice=Some(ToolbarLocale::current(cx).app_text("workspace.reloadChanged").into());return false;}
                            reload_selection=Some(previous.read(cx).selection(cx));
                            workspace.cancel_export_for(previous);
                            if let Err(error)=previous.update(cx,|host,cx|host.close_document(discard,cx)) {workspace.failure_notice=Some(error.to_string().into());return false;}
                            application_dialogs::clear_external_after_save(workspace,previous,cx);
                            workspace.forget_document_transition(previous);
                            workspace.pending_saves.retain(|pending|pending.document!=*previous);
                            tab_key=workspace.tabs.remove(index).key; workspace.active=workspace.active.saturating_sub(usize::from(index<workspace.active)).min(workspace.tabs.len().saturating_sub(1));
                            workspace.dismiss_search(cx); workspace.popover=None;
                        }
                        let document=cx.new(|cx|DocumentHost::workspace(port,adapter,status,if mode==EditorMode::Source {ViewMode::Source}else{ViewMode::Semantic},open_profile,cx));
                        application_dialogs::mark_recovered_change(workspace,&document,&source,cx);
                        if mode==EditorMode::Split {if let Err(e)=document.update(cx,|host,cx|host.change_mode(mode,cx)) {workspace.notice=Some(e.to_string().into());return false;}}
                        if replacing_last && !workspace.finish_last_tab_close(window, cx) { return false; }
                        let subscriptions=workspace.subscribe_document(&document,window,cx);
                        if !blank_page { let _=document.update(cx,|host,cx|host.set_active(false,cx)); }
                        if let Some(FileStart::Reading(position)) = file_start {
                            document.update(cx, |host, cx| host.restore_file_viewport(position.byte, position.fraction, cx));
                        }
                        if matches!(&source, application_dialogs::OpenSource::File | application_dialogs::OpenSource::NewFile) {
                            if let Some(path) = document.read(cx).path() {
                                let heading = home::library::heading(&path, document.read(cx).loaded_start(cx));
                                workspace.library.update(cx, |library, cx| library.change(LibraryChange::Opened(path, heading), cx));
                            }
                        }
                        let takes_placeholder = (replace_blank.is_some() && workspace.is_blank_page(cx))
                            || (layout_doc.is_none() && workspace.replace_unloaded_placeholder(cx));
                        let dirty=document.read(cx).is_dirty(cx);
                        let defer_tab = blank_page || (layout_doc.as_ref().is_some_and(|saved| saved.is_placeholder())
                            && open_requests::pristine_blank(document.read(cx).status()));
                        let (index, replace_blank) = workspace.mount_opened_tab(Tab {
                            key: tab_key, document, mode, preview: preview && !dirty, defer_tab,
                            enter_started: (!defer_tab).then(Instant::now),
                            dirty, dirty_animation_started: dirty.then(Instant::now), hover: ScalarMotion::default(),
                            close_hover: ScalarMotion::default(), active_color: ScalarMotion::settled(blank_page),
                            hidden_hover: ScalarMotion::default(), autosave: None, outline_scroll: UniformListScrollHandle::new(),
                            _subscriptions: subscriptions,
                        }, replace_blank, window, cx);
                        if let Some(index)=focus_before_open.and_then(|key|workspace.tab_index(key)) {workspace.active=index;}
                        if generation!=workspace.open_requests.generation && tab_key!=id && !workspace.home_visible {
                            if let Some(item)=workspace.tab().and_then(|tab|workspace.comparison.item(tab.key)) {workspace.show_members(&item.keys(),cx);}
                        }
                        let save_as=matches!(&source, application_dialogs::OpenSource::Recovery(_,true,_,_));
                        if let Some(saved)=&layout_doc {
                            let document=workspace.tabs[index].document.clone();
                            document.update(cx, |host,cx|{
                                let selection=if matches!(&source,application_dialogs::OpenSource::Layout(_,Some(_))) && host.status().revision!=saved.revision {
                                    host.status().selection.as_ref().map(|s|crate::nomo_mark::protocol::DocumentSelection{anchor_byte:s.anchor_byte,head_byte:s.head_byte}).unwrap_or(saved.selection)
                                } else {saved.selection};
                                host.restore_workspace_position(saved.byte,saved.fraction,selection,cx);
                            });
                        } else {
                            // 批量打开时首个成功的文件先接替白纸，后续文件按顺序追加。后一个打开失败也有可用正文。
                            let generation = if blank_page || (takes_placeholder && !workspace.open_requests.pending.is_empty()) {
                                workspace.open_requests.generation
                            } else { generation };
                            workspace.activate_after_open(index,generation,AfterOpen {anchor,selection:reload_selection,save_as,replace_blank,..Default::default()},window,cx);
                            workspace.record_layout(cx);
                        }
                        true
                    }
                    Err(error) => {
                        let locale = ToolbarLocale::current(cx);
                        let message = match access_error {
                            Some(message) => message.render(locale),
                            None => {
                                let detail = match error { ControlError::HostFailure(reason) => reason, other => other.to_string() };
                                locale.app_format("workspace.openFailed", &[("error", &detail)])
                            }
                        };
                        workspace.failure_notice = Some(message.into());
                        cx.notify();
                        false
                    }
                }
            }).unwrap_or(false);
            let mut recovery_finished=accepted;
            if accepted {if let application_dialogs::OpenSource::DiskRecovery(candidate,_,_)=&source {
                let candidate=candidate.clone();
                let manager=cleanup.as_ref().map(|port|port.manager.clone());
                if let Some(manager)=manager {
                    if let Err(error)=cx.background_executor().spawn(async move{manager.dismiss_recovery(&candidate)}).await {
                        recovery_finished=false;
                        let _=this.update_in(cx,|workspace,_,cx|{workspace.failure_notice=Some(ToolbarLocale::current(cx).app_format("workspace.draftCleanupFailed", &[("error", &error.to_string())]).into());cx.notify();});
                    }
                }
            }}
            let cleanup_error=if !accepted {
                let _=this.update_in(cx,|workspace,_,_| {
                    if let Some(opening)=workspace.opening.iter().find(|opening|opening.id==id) {opening.request.cancel();}
                });
                if let Some(port)=cleanup {cx.background_executor().spawn(async move {port.release_unmounted()}).await.err()} else {None}
            } else {None};
            let _=this.update_in(cx,|workspace,window,cx| {
                let mut completed_path=completed_path.clone();
                if let Some(index)=workspace.opening.iter().position(|opening|opening.id==id) {
                    completed_path=workspace.opening[index].path.clone().or(completed_path);
                    workspace.opening.remove(index);
                }
                let retry = completed_path.as_ref().is_some_and(|completed| {
                    workspace.deferred_open.as_ref().and_then(|request| request.path.as_ref()) == Some(completed)
                });
                if let Some(error)=cleanup_error {
                    if retry {workspace.deferred_open=None;}
                    workspace.notice=Some(ToolbarLocale::current(cx).app_format("workspace.sessionCleanupFailed", &[("error", &error.to_string())]).into());
                    cx.notify();
                } else if retry {
                    if let Some(request)=workspace.deferred_open.take() {
                        workspace.open_path_now(request,window,cx);
                    }
                }
                if replacing_last && !accepted && workspace.comparison.closing.is_some() {
                    workspace.cancel_close(cx);
                }
                workspace.finish_recovery_attempt(&source,recovery_finished,cx);
                workspace.resume_last_tab_close(window, cx);
                if let application_dialogs::OpenSource::Layout(key,_) = &source {workspace.finish_saved_open(*key,accepted,window,cx);} else {workspace.advance_saved_open(window,cx);}
                workspace.drain_open_requests(window,cx);
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    fn subscribe_document(&self, document: &Entity<DocumentHost>, window: &mut Window, cx: &mut Context<Self>) -> Vec<Subscription> {
        vec![
            cx.subscribe_in(document,window,|workspace,document,event,window,cx| {
                match event {
                    DocumentEvent::Changed=>{
                        // 修订已提交。即使随后保存或撤销回原文，也保留此标签及其历史。
                        if let Some(tab)=workspace.tabs.iter_mut().find(|tab|tab.document==*document) {
                            tab.preview=false;
                        }
                        workspace.schedule_autosave(document.clone(),window,cx);
                    }
                    DocumentEvent::Failure(message)=>workspace.failure_notice=Some(message.clone().into()),
                    DocumentEvent::Notice(message)=>workspace.notice=Some(message.clone().into()),
                    DocumentEvent::OpenMarkdownLink {path,anchor}=>workspace.open_markdown_link(path,anchor.clone(),window,cx),
                    DocumentEvent::TocSettled(warning)=>{
                        if let Some(warning)=warning {
                            let locale=crate::ui::toolbar_i18n::ToolbarLocale::current(cx);
                            workspace.notice=Some(format!("{}: {warning}",locale.text("toc_warning")).into());
                        }
                        if let Some(index)=workspace.pending_saves.iter().position(|pending| pending.document==*document) {
                            let pending=workspace.pending_saves.remove(index);
                            if warning.is_some() && document.read(cx).has_failed_input(cx) {
                                let locale=crate::ui::toolbar_i18n::ToolbarLocale::current(cx);
                                workspace.notice=Some(format!("{}: {}",locale.text("save_blocked"),warning.as_deref().unwrap_or("")).into());
                                workspace.cancel_close(cx);
                            } else {
                                workspace.save_path(pending.document,pending.path,pending.follow_current,pending.close_after,window,cx);
                            }
                        }
                    },
                    DocumentEvent::Review(id) => {
                        if workspace.document().as_ref() == Some(document) {
                            workspace.open_review(id.clone(), window, cx);
                        }
                    }
                    DocumentEvent::Saved=>{workspace.refresh_tree(cx);workspace.sync_tree_selection(false,cx);},
                    DocumentEvent::FileStateChanged=>workspace.record_layout(cx),
                    DocumentEvent::Status|DocumentEvent::ToolbarState=>{},
                }
                cx.notify();
            }),
            cx.observe(document,|_,_,cx|cx.notify()),
        ]
    }

    fn activate(&mut self,index:usize,window:&mut Window,cx:&mut Context<Self>) {
        let generation=self.next_open_intent();
        self.activate_after_open(index,generation,AfterOpen::default(),window,cx);
    }

    fn activate_after_open(&mut self,index:usize,generation:u64,after:AfterOpen,window:&mut Window,cx:&mut Context<Self>) {
        if generation!=self.open_requests.generation {return;}
        if index>=self.tabs.len() {return;}
        let document=self.tabs[index].document.clone();
        if let Some(current)=self.document() {
            let target = self.tabs[index].document.downgrade();
            let after=after.clone();
            if !self.prepare_document_transition(&current, false, window, cx, move |workspace, window, cx| {
                if let Some(index) = target.upgrade().and_then(|target| workspace.tabs.iter().position(|tab| tab.document == target)) {
                    workspace.activate_after_open(index, generation, after, window, cx);
                }
            }) { return; }
        }
        if self.document().as_ref() != Some(&document) {
            let target = document.downgrade();
            let after=after.clone();
            if !self.prepare_document_transition(&document, false, window, cx, move |workspace, window, cx| {
                if let Some(index) = target.upgrade().and_then(|target| workspace.tabs.iter().position(|tab| tab.document == target)) {
                    workspace.activate_after_open(index, generation, after, window, cx);
                }
            }) { return; }
        }
        let key=self.tabs[index].key;
        let desired=self.comparison.item(key).map(|item|item.keys()).unwrap_or_else(||vec![key]);
        if self.mini.owns_open(generation) {
            if !self.switch_mini_document(index, window, cx) { return; }
        } else {
            // 从主窗再次打开已弹出的文章，只定位并聚焦现有小窗。
            if self.mini.origin().is_none() && !self.leave_mini(window,cx) {return;}
            if !self.show_members(&desired, cx) { return; }
        }
        if let Some(current) = self.document() && current != document {
            current.update(cx, |host, cx| host.finish_draft_title(cx));
        }
        if let Some(item)=self.comparison.item_mut(key) { item.focus(key); }
        let index = if let Some(blank) = after.replace_blank {
            self.replace_blank_after_open(blank, key, cx);
            let Some(index) = self.tab_index(key) else { return; };
            index
        } else { index };
        if self.active != index { self.dismiss_search(cx); }
        if self.active!=index && desired.len()==2 {
            self.outline_ui.clear_document();
        }
        let from_home = self.home_visible;
        self.quick_open = None;
        self.start_blank = false;
        self.home_visible = false;
        self.home.update(cx, |home, cx| home.set_active(false, cx));
        if let Some(path) = document.read(cx).path().filter(|_| after.record_recent) {
            let heading = home::library::heading(&path, document.read(cx).loaded_start(cx));
            self.library.update(cx, |library, cx| library.change(LibraryChange::Opened(path, heading), cx));
        }
        self.popover=None;
        self.toolbar_popup=None;
        self.close_status(cx);
        self.active=index;
        // 文件真正取得焦点后才推导目录。只换文件树，不切换工作区或移交草稿。
        let external = self.open_requests.external_target.take();
        if (self.tree.is_none() || external.is_some())
            && let Some(path) = document.read(cx).path()
            && self.tree.as_ref().is_none_or(|tree| tree.inferred_from_file
                && external.as_ref() == Some(&path) && !path.starts_with(&tree.root))
            && let Some(parent) = path.parent()
        {
            self.replace_tree(parent.to_owned(), cx);
            if let Some(tree) = &mut self.tree { tree.inferred_from_file = true; }
        }
        self.tab_menu_open=false;
        if let Some(position)=self.comparison.position(key) {self.tab_scroll.scroll_to_item(position);}
        self.record_layout(cx);
        self.sync_tree_selection(!from_home && !self.explorer.has_folder_reveal(), cx);
        window.set_window_title(&format!("{} — Nomo",document.read(cx).display_title(cx)));
        if !window.has_active_prompt() { window.focus(&document.focus_handle(cx), cx); }
        self.last_notice=None;
        if self.search_destination.as_ref().is_some_and(|(id, jump)| *id == generation && jump.belongs_to(document.read(cx))) {
            let (_, jump) = self.search_destination.take().expect("checked destination");
            self.reveal_search_hit(document.clone(), jump, generation, cx);
        } else if let Some(selection)=after.selection {
            let byte=selection.head_byte.min(document.read(cx).status().byte_length);
            document.update(cx,|host,cx|host.navigate(byte,Some(crate::nomo_mark::protocol::DocumentSelection::caret(byte)),cx));
        } else if let Some(anchor)=after.anchor {document.update(cx,|host,cx|host.anchor(anchor,cx));}
        if after.save_as {self.save_document(&document,true,false,window,cx);}
        cx.notify();
    }
    pub(crate) fn set_mode(&mut self,mode:EditorMode,window:&mut Window,cx:&mut Context<Self>) {
        let Some(document)=self.document() else{return;};
        if let Some(pair)=self.active_pair() {
            if mode != EditorMode::Split { self.change_pair_mode(pair, mode, window, cx); }
            return;
        }
        let target = document.downgrade();
        if !self.prepare_document_transition(&document, false, window, cx, move |workspace, window, cx| {
            if workspace.document().as_ref() == target.upgrade().as_ref() { workspace.set_mode(mode, window, cx); }
        }) { return; }
        if !self.leave_mini(window,cx) {return;}
        match document.update(cx,|host,cx|host.change_mode(mode,cx)) {
            Ok(())=>{self.popover=None;self.toolbar_popup=None;self.close_status(cx);self.tabs[self.active].mode=mode;
                let preference=match mode { EditorMode::Semantic=>"semantic", EditorMode::Source=>"source", EditorMode::Split=>"split" };
                Settings::set(cx, "editorMode", serde_json::json!(preference));
                self.record_layout(cx);
                window.focus(&document.focus_handle(cx), cx);}
            Err(e)=>self.notice=Some(e.to_string().into()),
        }
        cx.notify();
    }
    fn close_tab(&mut self,index:usize,window:&mut Window,cx:&mut Context<Self>) {
        if self.mini.origin().is_some() { self.return_from_mini(window, cx); return; }
        if self.close_prompt || self.comparison.closing.is_some() || self.folder_open_pending() || window.has_active_prompt() {return;}
        let Some(tab)=self.tabs.get(index) else{return;};
        if let Some(pair)=self.comparison.item(tab.key).and_then(TabItem::pair) {
            self.close_pair(pair, window, cx); return;
        }
        let document=tab.document.clone();
        let target = document.downgrade();
        if !self.prepare_document_transition(&document, true, window, cx, move |workspace, window, cx| {
            if let Some(index) = target.upgrade().and_then(|target| workspace.tabs.iter().position(|tab| tab.document == target)) {
                workspace.close_tab(index, window, cx);
            }
        }) { return; }
        if !self.closing_window && !self.can_close_document_tab(cx) { return; }
        if !self.leave_mini(window,cx) {return;}
        if !document.read(cx).is_dirty(cx) {self.remove_tab(&document,false,window,cx);return;}
        self.close_prompt=true;
        let response=dialogs::confirm_document_close(document.read(cx).title_message(),document.read(cx).has_failed_input(cx),window,cx);
        cx.spawn_in(window,async move |this,cx| {
            let choice=response.await;
            let _=this.update_in(cx,|workspace,window,cx| {
                workspace.close_prompt=false;
                match choice {
                    SaveChoice::Save=>workspace.save_document(&document,false,true,window,cx),
                    SaveChoice::Discard=>workspace.remove_tab(&document,true,window,cx),
                    SaveChoice::Cancel=>{workspace.cancel_close(cx);}
                }
                cx.notify();
            });
        }).detach();
    }
    fn file_reading_position(host: &DocumentHost, cx: &App) -> Option<(PathBuf, ReadingPosition)> {
        let path = host.path()?;
        let (byte, fraction) = host.workspace_reading_position(cx)?;
        Some((path, ReadingPosition { byte, fraction }))
    }

    fn remember_positions(&self, positions: Vec<(PathBuf, ReadingPosition)>, cx: &mut Context<Self>) {
        if !positions.is_empty() {
            self.library.update(cx, |library, cx| library.change(LibraryChange::RememberPositions(positions), cx));
        }
    }

    fn remove_tab(&mut self,document:&Entity<DocumentHost>,discard:bool,window:&mut Window,cx:&mut Context<Self>) {
        let Some(key) = self.tabs.iter().find(|tab| tab.document == *document).map(|tab| tab.key) else { return; };
        self.cancel_export_for(document);
        if self.prepare_last_tab_close(key, document.read(cx).status().revision, discard, window, cx) { return; }
        let position = Self::file_reading_position(document.read(cx), cx);
        if let Err(e)=document.update(cx,|host,cx|host.close_document(discard,cx)) {self.notice=Some(e.to_string().into());self.cancel_close(cx);cx.notify();return;}
        if let Some(position) = position { self.remember_positions(vec![position], cx); }
        let previous=self.tabs.get(self.active).map(|tab|tab.key);
        if let Some(position)=self.remove_closed_tab(document,discard,cx) {
            self.finish_tab_removal(previous,position,window,cx);
        }
    }
    fn remove_closed_tab(&mut self,document:&Entity<DocumentHost>,discard:bool,cx:&mut Context<Self>) -> Option<usize> {
        let index=self.tabs.iter().position(|tab|tab.document==*document)?;
        application_dialogs::clear_external_after_save(self,document,cx);
        self.forget_document_transition(document);
        self.review_ui.forget(document);
        if self.popover.as_ref().and_then(|p|p.document.upgrade()).as_ref()==Some(document) {self.popover=None;}
        self.pending_saves.retain(|pending| &pending.document != document);
        let pos=self.comparison.position(self.tabs[index].key).unwrap_or(0);
        if self.active == index { self.dismiss_search(cx); }
        let key=self.tabs.remove(index).key;
        self.note_closed_layout(key,document,discard,cx);
        self.comparison.remove_member(key);
        Some(pos)
    }
    fn finish_tab_removal(&mut self,previous:Option<u64>,pos:usize,window:&mut Window,cx:&mut Context<Self>) {
        let next=previous.filter(|key|self.tab_index(*key).is_some()).or_else(||self.comparison.items.get(pos.min(self.comparison.items.len().saturating_sub(1))).map(|item|item.focused()));
        self.active=next.and_then(|key|self.tab_index(key)).unwrap_or(0);
        self.record_layout(cx);
        if let Some(item)=next.and_then(|key|self.comparison.item(key)) && !self.closing_window && !self.folder_open_pending() && self.comparison.batch.is_empty() && self.load_saved_item(item,window,cx) {return;}
        self.after_tabs_removed(window,cx);
        self.ensure_blank_page(window, cx);
    }
    fn after_tabs_removed(&mut self,window:&mut Window,cx:&mut Context<Self>) {
        if self.tabs.is_empty() {
            // 文档已全部关闭，不把历史提示带到空页面；新产生的待显示错误仍由 render 处理。
            self.last_notice=None;
            self.toast=None;
            self.sync_tree_selection(false,cx);
            self.popover=None;
            self.toolbar_popup=None;
            self.tab_menu_open=false;
            self.dismiss_search(cx);
            self.close_status(cx);
            self.outline_ui.clear_document();
            self.surface.clear();
            window.set_window_title("Nomo");
            if self.closing_window {
                if self.request_close_window(window,cx) {window.remove_window();}
            } else if !self.home_visible && !window.has_active_prompt() {
                window.focus(&self.focus,cx);
            }
        }
        else if !self.folder_open_pending() {if !self.home_visible || self.closing_window {self.activate(self.active,window,cx);}if self.closing_window {self.close_tab(self.active,window,cx);}}
        if !self.closing_window && !self.folder_open_pending() {self.next_batch_close(window,cx);}
        cx.notify();
    }
    pub(crate) fn window_placement(&self, window: &Window, cx: &App) -> Option<WindowPlacement> {
        if self.mini.has_native_bounds() { return self.mini.main_window_placement; }
        WindowPlacement::capture(window, self.normal_window_bounds, cx)
    }

    pub(crate) fn request_close_window(&mut self,window:&mut Window,cx:&mut Context<Self>)->bool {
        if let Some(close) = &mut self.comparison.last_close {
            close.close_window = true;
            return false;
        }
        if window.has_active_prompt() || self.close_prompt || self.comparison.closing.is_some() {return false;}
        if self.folder_open_pending() {self.cancel_close(cx);}
        if self.closing_window && !self.tabs.is_empty() {return false;}
        if let Some(document)=self.document() {
            if !self.prepare_document_transition(&document, true, window, cx, |workspace, window, cx| {
                if workspace.request_close_window(window, cx) { window.remove_window(); }
            }) { return false; }
        }
        if self.mini.active() { self.return_from_mini(window,cx); return false; }
        if !self.application_dialogs.close_approved {self.choose_close_behavior(window,cx);return false;}
        if !self.opening.is_empty() || !self.open_requests.pending.is_empty() {
            self.cancel_close(cx);
            self.reveal_window(window,cx);
            self.notice=Some(ToolbarLocale::current(cx).app_text("workspace.openingClose").into());cx.notify();return false;
        }
        if self.tabs.is_empty() {
            if !self.closing_window {self.flush_layout(cx);}
            if self.library.read(cx).is_busy() {
                self.waiting_library_close=true;
                self.notice=Some(ToolbarLocale::current(cx).app_text("workspace.savingHome").into());cx.notify();return false;
            }
            crate::save_closing_workspace_placement(self, window, cx);
            return true;
        }
        if !self.closing_window {self.begin_window_close(window,cx);}
        false
    }
    fn cancel_close(&mut self, cx: &mut Context<Self>) {
        self.cancel_folder_open();
        self.comparison.closing = None;
        self.comparison.last_close = None;
        self.comparison.batch.clear();
        self.closing_window = false;
        self.application_dialogs.close_approved = false;
        self.record_layout(cx);
        crate::cancel_quit(cx);
    }
    pub(crate) fn can_quit_to_install(&mut self, window:&mut Window,cx:&mut Context<Self>) -> bool {
        if window.has_active_prompt() || self.closing_window || self.application_dialogs.busy || !self.opening.is_empty()
            || !self.open_requests.pending.is_empty() || self.pending_document_transition.is_some() || !self.pending_saves.is_empty() {
            self.reveal_window(window,cx);
            self.notice=Some(ToolbarLocale::current(cx).app_text("workspace.restartBusy").into()); cx.notify(); return false;
        }
        true
    }
    fn close_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mini.origin().is_some() { self.return_from_mini(window, cx); return; }
        if window.has_active_prompt() || self.close_prompt || self.closing_window { return; }
        let mut others = cx.windows().into_iter().filter(|handle| *handle != window.window_handle())
            .filter_map(|handle| handle.downcast::<Self>()).peekable();
        if others.peek().is_none() || cx.global::<Settings>().string("closeWindowBehavior") == "close-to-tray"
            || others.any(|other| other.read(cx).is_ok_and(|workspace| workspace.application_dialogs.tray_hidden))
        {
            cx.defer(crate::quit_workspaces);
        } else if self.request_quit(window, cx) {
            window.remove_window();
        }
    }

    pub(crate) fn request_quit(&mut self,window:&mut Window,cx:&mut Context<Self>)->bool {
        if window.has_active_prompt() || self.close_prompt {self.reveal_window(window,cx);crate::cancel_quit(cx);return false;}
        if self.closing_window && !self.tabs.is_empty() {return false;}
        if let Some(document)=self.document() {
            if !self.prepare_document_transition(&document, true, window, cx, |workspace, window, cx| {
                if workspace.request_quit(window, cx) { window.remove_window(); }
            }) { return false; }
        }
        if !self.leave_mini(window,cx) {crate::cancel_quit(cx);return false;}
        if crate::quit_requires_save_confirmation(cx) && self.tabs.iter().any(|tab|tab.document.read(cx).is_dirty(cx)){self.reveal_window(window,cx);}
        self.application_dialogs.close_approved=true;
        self.request_close_window(window,cx)
    }
    fn prompt_open(&mut self,directories:bool,window:&mut Window,cx:&mut Context<Self>) {
        if self.mini.origin().is_none() && !self.leave_mini(window,cx) {return;}
        // 捕获发起选择器时的入口，异步返回后不再按页面状态重新决定窗口策略。
        let choose_window = !directories || !self.home_visible;
        let response=cx.prompt_for_paths(PathPromptOptions {files:!directories,directories,multiple:!directories,prompt:Some(ToolbarLocale::current(cx).app_text("menu.openFile").into())});
        cx.spawn_in(window,async move |this,cx| {
            if let Ok(Ok(Some(paths)))=response.await {let _=this.update_in(cx,|workspace,window,cx| {
                let requests = paths.into_iter().map(|path| OpenRequest { path: Some(path), choose_window, ..Default::default() });
                workspace.open_batch(requests, window, cx);
            });}
        }).detach();
    }
    fn request_manual_save(&mut self, document: &Entity<DocumentHost>, save_as: bool, window: &mut Window, cx: &mut Context<Self>) {
        // 单标签及 Mini 也必须收尾输入；重试成功仅确认事务，不代表交互保护已结束。
        let target = document.downgrade();
        if !self.prepare_document_transition(document, false, window, cx, move |workspace, window, cx| {
            if let Some(document) = target.upgrade().filter(|doc|workspace.tabs.iter().any(|tab|tab.document==*doc)) {
                workspace.save_document(&document,save_as,false,window,cx);
            }
        }) { return; }
        self.save_document(document,save_as,false,window,cx);
    }
    fn save_document(&mut self,document:&Entity<DocumentHost>,save_as:bool,close_after:bool,window:&mut Window,cx:&mut Context<Self>) {
        if !save_as && self.resolve_external_before_save(document,window,cx){if close_after {self.cancel_close(cx);}return;}
        let existing=document.read(cx).path();
        if !save_as {if let Some(path)=existing.clone() {self.save_path(document.clone(),path,true,close_after,window,cx);return;}}
        let response=match document.update(cx,|host,cx| {
            host.set_save_directory(self.tree.as_ref().map(|tree|tree.root.as_path()));
            host.prompt_save_path(window,cx)
        }) {
            Ok(response)=>response,
            Err(error)=>{self.failure_notice=Some(error.to_string().into());self.cancel_close(cx);cx.notify();return;}
        };
        let document=document.clone();
        cx.spawn_in(window,async move |this,cx| {
            let result=response.await;
            let _=this.update_in(cx,|workspace,window,cx| {
                match result {
                    Ok(Some(path))=>workspace.save_path(document,path,false,close_after,window,cx),
                    Ok(None)=>workspace.cancel_close(cx),
                    Err(error)=>{workspace.failure_notice=Some(error.to_string().into());workspace.cancel_close(cx);cx.notify();}
                }
            });
        }).detach();
    }
    fn save_path(&mut self,document:Entity<DocumentHost>,path:PathBuf,follow_current:bool,close_after:bool,window:&mut Window,cx:&mut Context<Self>) {
        if !self.tabs.iter().any(|tab|tab.document==document) {return;}
        // 另存为选择器或关闭确认返回前，侧栏可能又开始输入。自动保存不抢先提交草稿。
        if (!follow_current || close_after) && !self.finish_review_draft(&document, window, cx) { self.cancel_close(cx); return; }
        let remote_target = crate::webdav::is_remote(&path);
        if remote_target && follow_current && !close_after && document.update(cx, |host, _| host.queue_webdav_save_if_busy()) {
            return;
        }
        if !document.update(cx,|host,cx|host.toc_ready_for_save(cx)) {
            if let Some(pending)=self.pending_saves.iter_mut().find(|pending|pending.document==document) {
                pending.close_after |= close_after;
            } else {
                self.pending_saves.push(PendingSave {document,path,follow_current,close_after});
            }
            return;
        }
        let (port, captured)=match document.update(cx,|host,cx|host.begin_workspace_save(follow_current && !close_after, cx)) {Ok(value)=>value,Err(e)=>{self.failure_notice=Some(e.to_string().into());self.cancel_close(cx);cx.notify();return;}};
        let snapshot=cx.global::<Settings>().snapshot_before_save;
        let task=cx.background_executor().spawn(async move {
            port.save_captured(captured, if follow_current { None } else { Some(path) }, snapshot)
        });
        cx.spawn_in(window,async move |this,cx| {
            let result=task.await;
            let _=this.update_in(cx,|workspace,window,cx| {
                let (success, queued) = document.update(cx, |host,cx| host.finish_workspace_save(result, remote_target, cx));
                if success {
                    self::application_dialogs::clear_external_after_save(workspace,&document,cx);
                    if let Some(path) = document.read(cx).path() {
                        let heading = home::library::heading(&path, document.read(cx).loaded_start(cx));
                        workspace.library.update(cx, |library, cx| library.change(LibraryChange::Saved(path, heading), cx));
                    }
                    if !follow_current || !document.read(cx).path().as_deref().is_some_and(crate::webdav::is_remote) {
                        workspace.refresh_tree(cx);
                    }
                    workspace.sync_tree_selection(false,cx);
                    if workspace.document().as_ref()==Some(&document) {window.set_window_title(&format!("{} — Nomo",document.read(cx).display_title(cx)));}
                    if remote_target && !close_after && document.read(cx).is_dirty(cx) {
                        if queued { workspace.save_document(&document, false, false, window, cx); }
                        else { workspace.schedule_autosave(document.clone(), window, cx); }
                    }
                    if close_after && workspace.comparison.closing.is_some() {workspace.continue_group_save(&document,window,cx);} else if close_after {if workspace.review_ui.has_draft(&document) || document.read(cx).is_dirty(cx) {workspace.cancel_close(cx);workspace.notice=Some(ToolbarLocale::current(cx).app_text("workspace.saveChanged").into());}else{workspace.remove_tab(&document,false,window,cx);}}
                } else {
                    workspace.cancel_close(cx);
                    if document.read(cx).save_conflict() {
                        workspace.pause_conflicting_save(&document, window, cx);
                    }
                }
                cx.notify();
            });
        }).detach();
    }
    fn schedule_autosave(&mut self,document:Entity<DocumentHost>,window:&mut Window,cx:&mut Context<Self>) {
        if self.external_save_blocked(&document,cx){return;}
        let Some(delay)=cx.global::<Settings>().autosave else{return;};
        if document.read(cx).path().is_none() {return;}
        let Some(tab)=self.tabs.iter_mut().find(|tab|tab.document==document) else{return;};
        tab.autosave=Some(cx.spawn_in(window,async move |this,cx| {
            cx.background_executor().timer(delay).await;
            let _=this.update_in(cx,|workspace,window,cx| {
                if document.read(cx).is_dirty(cx) && !workspace.external_save_blocked(&document, cx) {
                    workspace.save_document(&document,false,false,window,cx);
                }
            });
        }));
    }

    // ---- 大纲 ----

    // ---- 格式命令 ----

    fn choose_images(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_prompt() || self.closing_window || self.application_dialogs.busy { return; }
        let Some(document) = self.document() else { return; };
        if document.read(cx).editing_locked() { return; }
        let weak = document.downgrade();
        if !self.prepare_document_transition(&document, false, window, cx, move |workspace, window, cx| {
            if weak.upgrade().as_ref() == workspace.document().as_ref() { workspace.choose_images(window, cx); }
        }) { return; }
        document.update(cx, |host, cx| host.choose_images(window, cx));
    }

    fn with_document(&mut self, window: &mut Window, cx: &mut Context<Self>, update: impl FnOnce(&mut DocumentHost, &mut Context<DocumentHost>)) {
        let Some(tab) = self.tab() else { return };
        let buffer = tab.document.clone();
        if buffer.read(cx).editing_locked() { return; }
        let primary = tab.document.clone();
        buffer.update(cx, update);
        window.focus(&primary.focus_handle(cx), cx);
    }

    pub(crate) fn zoom(&mut self, delta: f32, cx: &mut Context<Self>) {
        let current = (cx.global::<Settings>().zoom * 100.0).round() as i64;
        let next = if delta == 0.0 { 100 } else { current + (delta * 100.0).round() as i64 };
        self.set_status_zoom(next, true, cx);
    }

    fn open_inline_math(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.document() else { return; };
        let target = match document.read(cx).edit_target(cx) { Ok(target) => target, Err(error) => { self.notice=Some(error.to_string().into());cx.notify();return; } };
        if let Err(error) = document.update(cx, |host, cx| host.begin_inline_math(&target, window, cx)) { self.notice=Some(crate::ui::toolbar_i18n::ToolbarLocale::current(cx).error(&error).into());cx.notify(); }
    }

    fn open_inline_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.document() else { return; };
        if let Err(error) = document.update(cx, |host, cx| host.begin_inline_comment(window, cx)) {
            self.notice = Some(crate::ui::toolbar_i18n::ToolbarLocale::current(cx).error(&error).into()); cx.notify();
        }
    }

    fn open_block_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.document() else { return; };
        let target = document.clone();
        if !self.prepare_document_transition(&document, false, window, cx, move |workspace, window, cx| {
            if workspace.document().as_ref() == Some(&target) { workspace.open_block_comment(window, cx); }
        }) { return; }
        if let Err(error) = document.update(cx, |host, cx| host.begin_block_comment(window, cx)) {
            self.notice = Some(crate::ui::toolbar_i18n::ToolbarLocale::current(cx).error(&error).into()); cx.notify();
        }
    }

    fn open_front_matter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.document() else { return; };
        let target = document.clone();
        if !self.prepare_document_transition(&document, false, window, cx, move |workspace, window, cx| {
            if workspace.document().as_ref() == Some(&target) { workspace.open_front_matter(window, cx); }
        }) { return; }
        if let Err(error) = document.update(cx, |host, cx| host.edit_front_matter(window, cx)) {
            self.notice = Some(crate::ui::toolbar_i18n::ToolbarLocale::current(cx).error(&error).into()); cx.notify();
        }
    }

    fn open_editor_popover(&mut self,kind:EditorPopoverKind,window:&mut Window,cx:&mut Context<Self>) {
        self.open_editor_popover_at(kind, None, window, cx);
    }
    fn open_editor_popover_at(&mut self,kind:EditorPopoverKind,toolbar_position:Option<gpui::Point<gpui::Pixels>>,window:&mut Window,cx:&mut Context<Self>) {
        if toolbar_position.is_some() && self.popover.as_ref().is_some_and(|pending| pending.view.read(cx).kind() == kind) {
            self.popover = None;
            if let Some(document) = self.document() { window.focus(&document.focus_handle(cx), cx); }
            cx.notify();
            return;
        }
        let Some(document)=self.document() else{return;};
        let draft=if kind==EditorPopoverKind::Link {
            document.read(cx).link_draft(cx).map(|(target,link)|(target,Some(link)))
        }else {document.read(cx).edit_target(cx).map(|target|(target,None))};
        let (target,link)=match draft {Ok(value)=>value,Err(error)=>{self.notice=Some(error.to_string().into());cx.notify();return;}};
        let anchor = if let Some(position) = toolbar_position {
            let index = if kind == EditorPopoverKind::Table { toolbar::TABLE_ANCHOR } else { toolbar::LINK_ANCHOR };
            let bounds = self.toolbar_anchor(index);
            self.toolbar_trigger_bounds.set(bounds.get());
            PopupAnchor::Tracked(bounds, position)
        } else {
            self.toolbar_trigger_bounds.set(None);
            PopupAnchor::Bounds(document.read(cx).selection_anchor(cx).unwrap_or_else(||
                gpui::Bounds::new(gpui::point(px(24.0), px(110.0)), gpui::size(px(0.0), px(0.0)))))
        };
        let view=cx.new(|cx| {
            let mut view=match &link {
                Some(draft)=>EditorPopover::new_link(draft.text.clone(),draft.display_href(),draft.active,cx),
                None=>EditorPopover::new_table(cx),
            };
            view.set_popup_anchor(anchor);
            view
        });
        let subscription=cx.subscribe_in(&view,window,|workspace,view,event,window,cx|workspace.editor_popover_event(&view,event,window,cx));
        window.focus(&view.focus_handle(cx), cx);
        self.toolbar_popup=None;
        self.popover=Some(PendingPopover {document:document.downgrade(),target,link,view,_subscription:subscription});
        self.last_notice=None;
        cx.notify();
    }
    fn editor_popover_event(&mut self,view:&Entity<EditorPopover>,event:&EditorPopoverEvent,window:&mut Window,cx:&mut Context<Self>) {
        let Some(pending)=self.popover.as_ref().filter(|pending|pending.view==*view) else{return;};
        let document=pending.document.upgrade();
        let is_current=document.is_some() && document==self.document();
        if matches!(event,EditorPopoverEvent::Dismiss) {
            self.popover=None;
            if is_current {if let Some(document)=document {window.focus(&document.focus_handle(cx), cx);}}
            cx.notify();return;
        }
        let result=if !is_current {Err(ControlError::Stale)}else if let Some(document)=document.as_ref() {
            document.update(cx,|host,cx|match event {
                EditorPopoverEvent::ApplyLink{text,href}=>pending.link.as_ref().ok_or(ControlError::InvalidRange).and_then(|draft|host.apply_link(&pending.target,draft,text,Some(href),cx)),
                EditorPopoverEvent::RemoveLink=>pending.link.as_ref().ok_or(ControlError::InvalidRange).and_then(|draft|host.apply_link(&pending.target,draft,&draft.text,None,cx)),
                EditorPopoverEvent::InsertTable{rows,columns}=>host.insert_table(&pending.target,*rows,*columns,cx),
                EditorPopoverEvent::Dismiss=>Ok(()),
            })
        }else{Err(ControlError::Stale)};
        match result {
            Ok(())=>{self.popover=None;if let Some(document)=document {window.focus(&document.focus_handle(cx), cx);}},
            Err(error)=>view.update(cx,|view,cx|view.set_error(Some(crate::ui::toolbar_i18n::ToolbarLocale::current(cx).error(&error).into()),cx)),
        }
        cx.notify();
    }

    // ---- 渲染 ----

    fn chrome_event(&mut self, event:&ChromeEvent, window:&mut Window, cx:&mut Context<Self>) {
        match event {
            ChromeEvent::OpenRecent { path, folder } => self.open_record(path, *folder, window, cx),
            ChromeEvent::RemoveRecent(path) => self.library.update(cx, |library, cx| library.change(LibraryChange::Remove { path: path.clone(), folder: false }, cx)),
            ChromeEvent::ClearRecent => self.library.update(cx, |library, cx| library.change(LibraryChange::ClearRecent, cx)),
            ChromeEvent::CloseWindow=>{if self.request_close_window(window,cx){window.remove_window();}},
            ChromeEvent::Quit=>cx.defer(crate::quit_workspaces),
            ChromeEvent::NewWindow=>crate::open_workspace(Vec::new(),cx),
            ChromeEvent::Command(ChromeCommand::Heading(level))=>self.with_document(window,cx,|host,cx|host.set_heading(*level,cx)),
            ChromeEvent::Command(ChromeCommand::AdjustHeading { increase })=>self.with_document(window,cx,|host,cx|host.command(crate::nomo_mark::commands::EditIntent::AdjustHeading { increase: *increase },cx)),
            ChromeEvent::Command(ChromeCommand::ClearFormatting)=>self.with_document(window,cx,|host,cx|host.command(crate::nomo_mark::commands::EditIntent::ClearFormatting,cx)),
            ChromeEvent::Command(ChromeCommand::MathInline)=>self.open_inline_math(window,cx),
            ChromeEvent::Command(ChromeCommand::InlineComment)=>self.open_inline_comment(window,cx),
            ChromeEvent::Command(ChromeCommand::BlockComment)=>self.open_block_comment(window,cx),
            ChromeEvent::Export(format)=>self.export_document(*format,window,cx),
            ChromeEvent::FrontMatter=>self.open_front_matter(window,cx),
            ChromeEvent::Command(ChromeCommand::Callout)=>self.with_document(window,cx,|host,cx|host.insert_block("> [!NOTE]\n> ",12,cx)),
            ChromeEvent::Command(ChromeCommand::Details)=>self.with_document(window,cx,|host,cx|host.command(crate::nomo_mark::commands::EditIntent::InsertDetails,cx)),
            ChromeEvent::Command(ChromeCommand::Footnote)=>self.with_document(window,cx,|host,cx|host.insert_footnote(cx)),
            ChromeEvent::Command(ChromeCommand::Toc)=>self.with_document(window,cx,|host,cx|host.insert_toc(cx)),
            ChromeEvent::Command(ChromeCommand::Diagram(kind))=>{let template=toolbar::diagram_template(*kind, &cx.global::<Settings>().string("defaultDiagramType"));self.with_document(window,cx,|host,cx|host.command(crate::nomo_mark::commands::EditIntent::InsertDiagram(template.into()),cx));},
            ChromeEvent::LinkPicker=>self.open_editor_popover(EditorPopoverKind::Link,window,cx),
            ChromeEvent::TablePicker=>self.open_editor_popover(EditorPopoverKind::Table,window,cx),
            ChromeEvent::ToggleSidebar => self.toggle_sidebar(window, cx),
            ChromeEvent::ToggleMini=>self.toggle_mini(window,cx),
            ChromeEvent::SoftwareUpdate=>crate::ui::updates::action(window,cx),
        }
    }
    fn render_hidden_tabs(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.tab_menu_open {
            for tab in &mut self.tabs { tab.hidden_hover.reset(); }
            return None;
        }
        let button_bounds = self.tab_menu_button_bounds.get()?;
        let viewport = self.tab_scroll.bounds();
        let offset = self.tab_scroll.offset().x;
        let reduced = self.explorer.reduce_motion;
        let show_tooltips = self.tab_tooltips_enabled();
        let workspace = cx.entity().downgrade();
        let rows: Vec<AnyElement> = self.tab_rows(cx).into_iter().enumerate().filter_map(|(index, row)| {
            let bounds = self.tab_scroll.bounds_for_item(index)?;
            if bounds.left() + offset >= viewport.left() && bounds.right() + offset <= viewport.right() { return None; }
            let item=row.item;
            let tab=row.tab.map(|index| &self.tabs[index]);
            let key=item.first();
            let dirty=row.dirty;
            let hover=tab.map_or(0.0, |tab| tab.hidden_hover.value());
            let active=self.tabs.get(self.active).is_some_and(|tab|item.contains(tab.key));
            let row = div().id(("hidden-tab", key)).h(px(30.0)).px(px(8.0)).flex().flex_none()
                .items_center().gap(px(8.0)).rounded(px(5.0)).cursor_default()
                .text_color(if active { theme.heading } else { motion::color(theme.muted, theme.fg, hover) })
                .bg(gpui::Hsla::from(gpui::rgba(0x80808014)).opacity(hover))
                .when(tab.is_none(), |el| el.hover(|style| style.text_color(theme.fg).bg(gpui::rgba(0x80808014))))
                .when(active, |el| el.font_weight(FontWeight::SEMIBOLD))
                .child(icon(if row.favorite { IconName::StarFilled } else { IconName::FileText }, 13.0, theme.accent))
                .child(row.label(tab.is_some_and(|tab| tab.preview), show_tooltips, theme.border, |label, _| label))
                .when(show_tooltips && row.show_member_names, |el| el.tooltip(Self::tab_tooltip(key, workspace.clone())))
                .children(dirty.then(|| div().size(px(6.0)).rounded_full().bg(theme.accent)))
                .on_hover(cx.listener(move |workspace, hovered: &bool, _, cx| {
                    let reduced = workspace.explorer.reduce_motion;
                    if let Some(tab) = workspace.tabs.iter_mut().find(|tab| tab.key == key) {
                        tab.hidden_hover.set(*hovered, reduced, Duration::from_millis(120));
                        cx.notify();
                    }
                }))
                .when(cfg!(windows),|row|row.on_mouse_down(MouseButton::Right,cx.listener(move|w,event:&gpui::MouseDownEvent,win,cx|{
                    w.tab_menu_open=false;w.open_tab_context(item,event.position,win,cx);
                })))
                .on_mouse_down(MouseButton::Middle, cx.listener(move |workspace, _, window, cx| {
                    cx.stop_propagation();
                    workspace.tab_menu_open = false;
                    workspace.close_item(item, window, cx);
                    cx.notify();
                }))
                .on_click(cx.listener(move |workspace, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    workspace.activate_item(item, window, cx);
                }));
            Some(row.into_any_element())
        }).collect();
        let trigger_bounds = self.tab_menu_button_bounds.clone();
        let menu = div().id("hidden-tabs-menu").w(px(240.0)).max_h(px(320.0)).p(px(4.0))
            .flex().flex_col().overflow_y_scroll().rounded(px(8.0)).bg(theme.surface)
            .border_1().border_color(theme.border).shadow_lg().occlude()
            .on_mouse_down_out(cx.listener(move |workspace, event: &gpui::MouseDownEvent, _, cx| {
                if !trigger_bounds.get().is_some_and(|bounds| bounds.contains(&event.position)) {
                    workspace.tab_menu_open = false;
                    cx.notify();
                }
            }))
            .children(rows);
        Some(gpui::deferred(popup("hidden-tabs-enter",
            PopupAnchor::Tracked(self.tab_menu_button_bounds.clone(), button_bounds.bottom_right()),
            PopupPlacement::BelowRight, menu, reduced)).with_priority(5).into_any_element())
    }

    fn preview_blank(&self) -> bool {
        // 从主页切入精简才会新建白纸。已经打开的空文件夹沿用原工作区的空页。
        self.layout_preview == Some(true) && (self.home_visible || self.start_blank)
    }

    fn compact_layout(&self, settings: &Settings) -> bool {
        self.layout_preview.unwrap_or(settings.compact_mode)
    }

    fn preparing_blank(&self) -> bool {
        self.preview_blank() || (self.layout_preview.is_none() && self.start_blank) || !self.opening.is_empty()
    }

    fn render_tabs(&mut self, theme: &Theme, page_title_opacity: f32, layout: TabRailLayout, cx: &mut Context<Self>) -> impl IntoElement {
        let bar = self.tab_rail(layout, cx);
        // 异步创建白纸的第一帧还没有文档，避免先单独闪出一个加号。
        let starting_blank = self.comparison.items.is_empty() && self.preparing_blank();
        if starting_blank || self.awaiting_first_title(cx).is_some() {
            // 只去掉标签、加号和凸起轮廓，保留正文位置与精简模式的窗口拖动区。
            self.surface.clear();
            self.comparison.rail.set(None);
            self.tab_overflow.set(false);
            self.tab_menu_button_bounds.set(None);
            self.tab_menu_open = false;
            self.tab_action_hover.reset();
            return bar;
        }
        let inset = tab_inset(layout.height);
        let tab_height = layout.height - inset;
        let rows=self.tab_rows(cx);
        let tab_count=rows.len();
        let reduced = self.explorer.reduce_motion;
        let surface = self.surface.clone();
        let tab_scroll = self.tab_scroll.clone();
        if tab_count == 0 { surface.clear(); }
        let focused=self.tabs.get(self.active).map(|tab|tab.key);
        let highlight=self.comparison.highlight;
        let show_tooltips = !self.tab_menu_open && self.tab_tooltips_enabled();
        let weak_workspace = cx.entity().downgrade();
        let tabs: Vec<AnyElement> = rows.into_iter().enumerate().map(|(index,row)| {
                let item=row.item;
                let key=item.first();
                let active=focused.is_some_and(|key|item.contains(key));
                let dirty=row.dirty;
                if let Some(tab_index)=row.tab {
                    let tab=&mut self.tabs[tab_index];
                    // 已显示过的标签在撤销换段、清空内容或关闭其他文档后继续显示。
                    tab.defer_tab = false;
                    if tab.dirty != dirty {
                        tab.dirty = dirty;
                        tab.dirty_animation_started = dirty.then(Instant::now);
                    }
                }
                // 恢复中的标签只读取布局元数据，共用外观但不创建文档宿主或动画状态。
                let tab=row.tab.map(|index| &self.tabs[index]);
                let enter_duration = Duration::from_millis(if reduced { 90 } else { 180 });
                let animate = tab.and_then(|tab| tab.enter_started).is_some_and(|start| start.elapsed() < enter_duration);
                let tab_id = tab.map(|tab| tab.document.entity_id());
                let hover = tab.map_or(0.0, |tab| tab.hover.value());
                let close_hover = tab.map_or(0.0, |tab| tab.close_hover.value());
                let active_color = tab.map_or(0.0, |tab| tab.active_color.value());
                // 新标签已有独立入场，回到已打开标签时才叠加页头过渡。
                let title_opacity = if active && !animate { page_title_opacity } else { 1.0 };
                let tab_text = motion::color(motion::color(theme.muted, theme.fg, hover), theme.heading, active_color).opacity(title_opacity);
                let tab_icon_color = if row.favorite { theme.accent } else { motion::color(theme.muted, theme.accent, active_color) };
                let dirty_indicator = dirty.then(|| {
                    let dot = div().size(px(6.0)).flex_none().rounded_full().bg(theme.accent);
                    let duration = Duration::from_millis(if reduced { 80 } else { 120 });
                    if let Some(tab) = tab.filter(|tab| tab.dirty_animation_started.is_some_and(|started| started.elapsed() < duration)) {
                        dot.with_animation(("tab-dirty", tab.document.entity_id()), Animation::new(duration).with_easing(tree_selection_ease),
                            move |dot, progress| dot.opacity(if reduced { 0.78 + 0.22 * progress } else { progress })).into_any_element()
                    } else { dot.into_any_element() }
                });
                let close = div().id(("close", index)).size(px(14.0)).flex().flex_none()
                    .when(tab.is_none(), |el| el.group("document-tab-close"))
                    .items_center().justify_center().rounded_full().cursor_default()
                    .bg(gpui::Hsla::from(gpui::rgba(0x80808033)).opacity(close_hover))
                    .child(icon(IconName::Close, 12.0, motion::color(theme.muted, theme.palette_fg[0], close_hover))
                        .when(tab.is_none(), |icon| icon.group_hover("document-tab-close", |style| style.text_color(theme.palette_fg[0]))))
                    .opacity(if active { 1.0 } else { hover })
                    .when(tab.is_none(), |el| el.group_hover("document-tab", |style| style.opacity(1.0))
                        .hover(|style| style.bg(gpui::rgba(0x80808033))))
                    .on_hover(cx.listener(move |workspace, hovered: &bool, _, cx| {
                        let reduced = workspace.explorer.reduce_motion;
                        if let Some(tab) = workspace.tabs.iter_mut().find(|tab| tab.key == key) {
                            tab.close_hover.set(*hovered, reduced, Duration::from_millis(150));
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, |_,_,cx|cx.stop_propagation())
                    .on_click(cx.listener(move |workspace, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        workspace.close_item(item, window, cx);
                    }));
                let (min_width, max_width) = if item.pair().is_some() { (200.0, 320.0) } else { (120.0, 180.0) };
                let tab_element = div()
                    .id(("tab", key))
                    .when(tab.is_none(), |el| el.group("document-tab"))
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .min_w(px(min_width))
                    .max_w(px(max_width))
                    .h(px(tab_height))
                    .pb(px(inset))
                    .px(px(12.0))
                    .rounded_t(px(12.0))
                    .text_size(px(13.0))
                    .cursor_default()
                    .text_color(tab_text)
                    .bg(gpui::Hsla::from(gpui::rgba(0x8080800f)).opacity(hover * (1.0 - active_color)))
                    .when(layout.titlebar_drag && cfg!(target_os = "windows"), |el| el.occlude())
                    .when(tab.is_none(), |el| el.hover(|style| style.text_color(theme.fg).bg(gpui::rgba(0x8080800f))))
                    .when(active, |el| el.font_weight(FontWeight::SEMIBOLD))
                    .children(tab_id.filter(|_| active).map(|tab_id| surface.tab_marker(tab_id, index, tab_count, tab_scroll.clone())))
                    .child(icon(if row.favorite { IconName::StarFilled } else { IconName::FileText }, 14.0, tab_icon_color.opacity(title_opacity)))
                    .child(row.label(tab.is_some_and(|tab| tab.preview), show_tooltips, theme.border, |label, member| {
                        label.on_mouse_down(MouseButton::Left, cx.listener(move |w, event: &gpui::MouseDownEvent, win, cx| {
                            if event.modifiers.alt {
                                cx.stop_propagation();
                                w.arm_tab_drag(item, Some(member), event.position, win, cx);
                            }
                        }))
                    }))
                    .when(show_tooltips && row.show_member_names, |el| el.tooltip(Self::tab_tooltip(key, weak_workspace.clone())))
                    .children(Self::drop_marker(highlight,item,index,tab_count,theme))
                    .on_mouse_down(MouseButton::Middle, cx.listener(move |workspace, _, window, cx| {
                        cx.stop_propagation();
                        workspace.close_item(item, window, cx);
                    }))
                    .when(cfg!(windows), |el| el
                        .on_mouse_down(MouseButton::Right, cx.listener(move |w, e: &gpui::MouseDownEvent, win, cx| {
                            if layout.titlebar_drag {
                                w.chrome.update(cx, |chrome, cx| chrome.dismiss_if_open(win, cx));
                                cx.stop_propagation();
                            }
                            w.open_tab_context(item, e.position, win, cx);
                        }))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |w, e: &gpui::MouseDownEvent, win, cx| {
                            if layout.titlebar_drag {
                                w.chrome.update(cx, |chrome, cx| chrome.dismiss_if_open(win, cx));
                                cx.stop_propagation();
                            }
                            w.arm_tab_drag(item, None, e.position, win, cx);
                        })))
                    .when(!cfg!(windows) && layout.titlebar_drag, |el| el
                        .on_mouse_down(MouseButton::Left, cx.listener(|w, _, win, cx| {
                            w.chrome.update(cx, |chrome, cx| chrome.dismiss_if_open(win, cx));
                            cx.stop_propagation();
                        }))
                        .on_mouse_down(MouseButton::Right, cx.listener(|w, _, win, cx| {
                            w.chrome.update(cx, |chrome, cx| chrome.dismiss_if_open(win, cx));
                            cx.stop_propagation();
                        })))
                    .children(dirty_indicator)
                    .when(row.can_close, |el| el.child(close))
                    .on_hover(cx.listener(move |workspace, hovered: &bool, _, cx| {
                        let reduced = workspace.explorer.reduce_motion;
                        if let Some(tab) = workspace.tabs.iter_mut().find(|tab| tab.key == key) {
                            tab.hover.set(*hovered, reduced, Duration::from_millis(150));
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |workspace, event: &ClickEvent, window, cx| {
                        if workspace.drag_suppresses_click() {return;}
                        workspace.pending_tree_click.take();
                        workspace.deferred_open=None;
                        workspace.cancel_preview_opens(None);
                        if event.click_count()>=2 {
                            if let Some(idx)=workspace.tab_index(item.first()) {workspace.tabs[idx].preview=false;}
                        }
                        workspace.activate_item(item, window, cx);
                    }));
                if let Some(tab_id) = tab_id.filter(|_| animate) {
                    tab_element.with_animation(
                        ("tab-enter", tab_id),
                        Animation::new(enter_duration).with_easing(tree_selection_ease),
                        move |tab, progress| if reduced { tab.opacity(0.78 + 0.22 * progress) }
                            else { tab.relative().top(px((1.0-progress)*5.0)).opacity(progress) },
                    ).into_any_element()
                } else {
                    tab_element.into_any_element()
                }
            })
            .collect();
        let overflow = self.tab_overflow.get();
        let hidden_tabs = self.render_hidden_tabs(theme, cx);
        let overflow_state = self.tab_overflow.clone();
        let measured_scroll = self.tab_scroll.clone();
        let button_bounds = self.tab_menu_button_bounds.clone();
        let overflow_marker = gpui::canvas(
            move |bounds, _, _| button_bounds.set(Some(bounds)),
            |_, _, _, _| {},
        ).absolute().top_0().left_0().size_full();
        let action_hover = self.tab_action_hover.value();
        let action_button = |id, name| div().id(id).size(px(28.0)).flex().flex_none()
            .items_center().justify_center().rounded(px(5.0)).cursor_pointer()
            .bg(gpui::Hsla::from(gpui::rgba(0x8080801a)).opacity(action_hover))
            .when(layout.titlebar_drag, |el| el
                .when(cfg!(target_os = "windows"), |el| el.occlude())
                .on_mouse_down(MouseButton::Left, cx.listener(|w, _, win, cx| {
                    w.chrome.update(cx, |chrome, cx| chrome.dismiss_if_open(win, cx));
                    cx.stop_propagation();
                }))
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation()))
            .child(icon(name, 14.0, motion::color(theme.muted, theme.fg, action_hover)))
            .on_hover(cx.listener(|workspace, hovered: &bool, _, cx| {
                workspace.tab_action_hover.set(*hovered, workspace.explorer.reduce_motion, Duration::from_millis(150));
                cx.notify();
            }));
        let action = if overflow {
            action_button("tab-overflow", IconName::ChevronDown)
                .relative().child(overflow_marker).children(hidden_tabs)
                .tooltip(tooltip(ToolbarLocale::current(cx).app_text("workspace.hiddenTabs")))
                .on_click(cx.listener(|workspace, _: &ClickEvent, _, cx| {
                    workspace.tab_menu_open = !workspace.tab_menu_open;
                    cx.notify();
                })).into_any_element()
        } else {
            action_button("new-tab", IconName::Plus)
                .tooltip(tooltip(format!("{} {}", ToolbarLocale::current(cx).app_text("home.newFile"), super::shortcuts::current("new-file", cx))))
                .on_click(cx.listener(|workspace, _: &ClickEvent, window, cx| workspace.new_file(window, cx)))
                .into_any_element()
        };
        let rail=self.comparison.rail.clone();
        let documents = div().relative().h_full().flex_1().min_w(px(0.0)).flex().items_end()
            .child(gpui::canvas(move|bounds,_,_|rail.set(Some(bounds)),|_,_,_,_|{}).absolute().top_0().left_0().size_full())
            .child(
                div().on_children_prepainted(move |_, window, _| {
                    let overflow = measured_scroll.max_offset().x > px(0.0);
                    if overflow_state.replace(overflow) != overflow {
                        let weak_workspace = weak_workspace.clone();
                        window.on_next_frame(move |_, cx| {
                            let _ = weak_workspace.update(cx, |workspace, cx| {
                                workspace.tab_action_hover.reset();
                                if !workspace.tab_overflow.get() { workspace.tab_menu_open = false; }
                                cx.notify();
                            });
                        });
                    }
                })
                    .id("tab-scroll")
                    .min_w(px(0.0))
                    .h(px(tab_height))
                    .flex()
                    .items_end()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll)
                    .children(tabs),
            )
            .child(div().ml(px(4.0)).w(px(28.0)).flex().flex_none()
                .when(layout.titlebar_drag, |slot| slot.h(px(layout.height)))
                .when(!layout.titlebar_drag, |slot| slot.h(px(28.0)).mb(px(2.0)))
                .items_center().justify_center().child(action));
        bar.child(documents)
    }

    fn tab_rail(&self, layout: TabRailLayout, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let mut bar = div()
            .id("tabs")
            .relative()
            .h(px(layout.height))
            .w_full()
            .flex()
            .flex_none()
            .items_end()
            .pl(px(layout.left_pad))
            .pr(px(layout.right_pad));
        if layout.titlebar_drag {
            #[cfg(target_os = "windows")]
            {
                bar = bar.child(crate::ui::window_chrome::drag_surface("compact-tabs-drag")
                    .on_mouse_down(MouseButton::Left, cx.listener(|workspace, _, window, cx| {
                        workspace.chrome.update(cx, |chrome, cx| chrome.dismiss_if_open(window, cx));
                    }))
                    .on_mouse_down(MouseButton::Right, cx.listener(|workspace, event: &gpui::MouseDownEvent, window, cx| {
                        workspace.chrome.update(cx, |chrome, cx| chrome.open_window_menu(event.position, window, cx));
                        cx.stop_propagation();
                    })));
            }
            #[cfg(target_os = "macos")]
            {
                bar = bar
                    .on_mouse_down(MouseButton::Left, cx.listener(|workspace, event: &gpui::MouseDownEvent, window, cx| {
                        workspace.chrome.update(cx, |chrome, cx| chrome.dismiss_if_open(window, cx));
                        if event.click_count == 2 { window.titlebar_double_click(); } else { window.start_window_move(); }
                    }))
                    .on_mouse_down(MouseButton::Right, cx.listener(|workspace, event: &gpui::MouseDownEvent, window, cx| {
                        workspace.chrome.update(cx, |chrome, cx| chrome.open_window_menu(event.position, window, cx));
                        cx.stop_propagation();
                    }));
            }
            #[cfg(target_os = "linux")]
            {
                bar = self.chrome.read(cx).titlebar_drag(bar, true)
                    .on_mouse_down(MouseButton::Left, cx.listener(|workspace, _, window, cx| {
                        workspace.chrome.update(cx, |chrome, cx| chrome.dismiss_if_open(window, cx));
                    }))
                    .on_mouse_down(MouseButton::Right, cx.listener(|workspace, event: &gpui::MouseDownEvent, window, cx| {
                        workspace.chrome.update(cx, |chrome, cx| chrome.open_window_menu(event.position, window, cx));
                        cx.stop_propagation();
                    }));
            }
        }
        bar
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mini.active() {
            self.toggle_mini_files(window, cx);
            return;
        }
        if self.home_visible {
            Settings::toggle(cx, "homeSidebarHidden");
            return;
        }
        if Self::leave_focus_mode(cx) && self.explorer.sidebar_visible(cx.global::<Settings>()) { return; }
        let sidebar_focused = self.explorer.search_field.as_ref()
            .is_some_and(|field| field.focus_handle(cx).is_focused(window))
            || self.explorer.edit.as_ref().is_some_and(|edit| edit.field.focus_handle(cx).is_focused(window));
        if sidebar_focused && self.explorer.sidebar_visible(cx.global::<Settings>()) {
            // 收起会移除文件树的输入框，快捷键仍需有窗口内的焦点。
            let focus = self.document().map(|doc| doc.focus_handle(cx)).unwrap_or_else(|| self.focus.clone());
            window.focus(&focus, cx);
        }
        let was_temporarily_visible = std::mem::take(&mut self.explorer.sidebar_temporarily_visible);
        if was_temporarily_visible && !cx.global::<Settings>().show_sidebar {
            // 用户收起临时展开的文件树时，配置已经是收起。
            cx.notify();
        } else {
            Settings::toggle(cx, "sidebarHidden");
        }
    }

    fn sidebar_frame(&mut self, visible: bool, full_width: f32, window: &Window) -> motion::SidebarFrame {
        let now = Instant::now();
        if self.rendered_home_visible {
            let slide = self.home_slide.get_or_insert_with(|| home::SidebarSlide::new(visible, now));
            let frame = slide.advance(visible, full_width, self.explorer.reduce_motion, now);
            if frame.progress != f32::from(visible) { window.request_animation_frame(); }
            return frame;
        }
        let target = if visible { 1.0 } else { 0.0 };
        let (spring, last) = self.sidebar_motion.get_or_insert_with(|| {
            (motion::Spring::new([target], 420.0, 31.0), now)
        });
        let elapsed = now.saturating_duration_since(std::mem::replace(last, now));
        let reduced = self.explorer.reduce_motion;
        if spring.target != [target] {
            // 以最后绘制的位置反向，取消旧方向的速度和剩余进度。
            spring.target = [target];
            spring.v = [0.0];
        } else if !reduced && spring.running() {
            spring.step(elapsed.as_secs_f32());
        }
        // 编辑区一旦占满目标宽度就停止，不再为裁剪区外的回弹重画正文。
        if reduced || (!visible && spring.p[0] <= 0.0) || (visible && spring.p[0] >= 1.0) {
            spring.snap();
        }
        if spring.running() {
            window.request_animation_frame();
        }
        motion::SidebarFrame { full_width, progress: spring.p[0], target_visible: visible }
    }

    fn toggle_toolbar(&mut self, cx: &mut Context<Self>) {
        if !self.home_visible && Self::leave_focus_mode(cx) && cx.global::<Settings>().show_toolbar { return; }
        if cx.global::<Settings>().show_toolbar { self.popover = None; self.toolbar_popup = None; self.width_dragging = false; }
        Settings::toggle(cx, "toolbarHidden");
        cx.notify();
    }

    fn new_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(origin) = self.mini.origin() { self.forward_mini_open(origin, OpenRequest::default(), window, cx); return; }
        if !self.leave_mini(window,cx) {return;}
        if self.waiting_library_close { self.waiting_library_close=false; self.cancel_close(cx); }
        self.pending_tree_click.take();
        self.deferred_open=None;
        self.cancel_preview_opens(None);
        self.enqueue_open(None,false,None,false,cx);
        self.drain_open_requests(window,cx);
    }



    fn render_empty(&mut self, theme: &Theme, title_opacity: f32, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .child(div().size(px(44.0)).rounded(px(10.0)).bg(theme.hover).flex().items_center().justify_center().child(icon(IconName::FileText, 20.0, theme.accent_strong)))
            .child(div().text_size(px(17.0)).font_weight(FontWeight::BOLD).text_color(theme.heading).opacity(title_opacity)
                .child(ToolbarLocale::current(cx).app_text("workspace.emptyTitle")))
            .child(div().text_size(px(13.0)).text_color(theme.muted).child(ToolbarLocale::current(cx).app_text("workspace.emptyDescription")))
            .children(self.last_notice.clone().map(|notice|div().max_w(px(560.0)).text_size(px(13.0)).text_color(theme.fg).child(notice)))
            .child(
                div()
                    .flex()
                    .gap(px(8.0))
                    .mt(px(8.0))
                    .child(button("empty-new", ToolbarLocale::current(cx).app_text("home.newFile"), Some(IconName::SquarePen), ButtonKind::Primary, theme).on_click(cx.listener(|w, _: &ClickEvent, window, cx| w.new_file(window, cx))))
                    .child(button("empty-open", ToolbarLocale::current(cx).app_text("home.openFile"), Some(IconName::FileText), ButtonKind::Secondary, theme).on_click(cx.listener(|w, _: &ClickEvent, window, cx| w.prompt_open(false, window, cx))))
                    .child(button("empty-folder", ToolbarLocale::current(cx).app_text("home.openFolder"), Some(IconName::FolderOpen), ButtonKind::Secondary, theme).on_click(cx.listener(|w, _: &ClickEvent, window, cx| w.prompt_open(true, window, cx)))),
            )
    }
}



/// 插入代码块，语言取设置“默认代码块语言”。
fn insert_code_block(buffer: &mut DocumentHost, cx: &mut Context<DocumentHost>) {
    let language = cx.global::<Settings>().default_code_language.clone();
    buffer.command(crate::nomo_mark::commands::EditIntent::InsertCodeBlock(language), cx);
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::frame_profile::frame_begin();
        if self.layout_preview.is_none() { self.sync_compact_workspace(window, cx); }
        match crate::frame_profile::autoscroll_step() {
            Some(true) => window.on_next_frame(|window, cx| {
                crate::frame_profile::input();
                window.dispatch_action(Box::new(crate::editor::PageDown), cx);
            }),
            Some(false) => window.request_animation_frame(),
            None => {}
        }
        let mini = self.mini.active();
        let mini_frame = self.mini.shell_frame();
        let shell_visible = !mini || mini_frame.is_some();
        let shell_visibility = mini_frame.map_or(if mini { 0.0 } else { 1.0 }, |frame| frame.visibility);
        // 确认框期间保留待显示消息，避免 Toast 在被遮挡时已经计时结束。
        if !window.has_active_prompt() {
            let failure = self.failure_notice.take();
            let is_failure = failure.is_some();
            if let Some(message) = failure.or_else(|| self.notice.take()) {
                self.last_notice = Some(message.clone());
                if is_failure { self.notice = None; }
                let duration = Duration::from_millis(if is_failure { 3500 } else { 1500 });
                if let Some(toast) = &self.toast { toast.update(cx, |toast, cx| toast.show(message, duration, cx)); }
                else { self.toast = Some(cx.new(|cx| Toast::new(message, duration, cx))); }
            }
        }
        let reduced = self.explorer.reduce_motion;
        let page = self.displayed_page(cx);
        let show_home = page == WorkspacePage::Home;
        // 页面已经切换才开始淡入；不保留旧视图，也不参与打开、焦点或正文绘制。
        if self.rendered_home_visible != show_home {
            self.rendered_home_visible = show_home;
            self.home.update(cx, |home, cx| home.set_active(show_home, cx));
            self.page_title_started = (!reduced).then(Instant::now);
            // 切页按当前显隐和完整宽度绘制，不续播上一页的侧栏收放。
            self.sidebar_motion = None;
            self.home_slide = None;
        }
        let mut page_title_opacity = 1.0;
        if let Some(started) = self.page_title_started {
            let elapsed = started.elapsed();
            if elapsed >= PAGE_TITLE_FADE || reduced {
                self.page_title_started = None;
            } else {
                let progress = elapsed.as_secs_f32() / PAGE_TITLE_FADE.as_secs_f32();
                page_title_opacity = 0.65 + 0.35 * motion::ease(progress);
                window.request_animation_frame();
            }
        }
        let active_item=self.tabs.get(self.active).and_then(|tab|self.comparison.item(tab.key));
        for tab in &mut self.tabs {
            tab.active_color.set(active_item.is_some_and(|item|item.contains(tab.key)), reduced, Duration::from_millis(150));
        }
        let animate_ui = Theme::ui_transition_active(cx) || self.tab_action_hover.running()
            || self.tabs.iter().any(|tab| tab.hover.running() || tab.close_hover.running()
                || tab.active_color.running() || tab.hidden_hover.running());
        let theme = Theme::ui(cx);
        let mut settings = cx.global::<Settings>().clone();
        settings.compact_mode = self.compact_layout(&settings);
        let locale = crate::ui::toolbar_i18n::ToolbarLocale::current(cx);
        let ui_font = Some(settings.string("uiFontFamily")).filter(|name| !name.trim().is_empty()).unwrap_or_else(|| crate::theme::ui_font_family().into());
        let mode = if let WorkspacePage::Document(mode) = page { Some(mode) } else { None };
        let waiting = page == WorkspacePage::Waiting;
        let focus = self.focus_frame(&settings, window, cx);
        if self.active_pair().is_none() {
            self.comparison.pane_focus=None;
            self.comparison.resizing=false;
            if let Some(document)=self.document(){document.update(cx,|host,cx|host.set_workspace_focus(true,cx));}
        }
        if mode.is_none() { self.outline_ui.clear_document(); }
        if let Some(pair) = self.active_pair() {
            for key in [pair.left, pair.right] {
                if let Some(document) = self.host_for(key) {
                    document.update(cx, |host, cx| {
                        host.set_workspace_focus(key == pair.focused, cx);
                        host.set_review_outline(None, cx);
                    });
                }
            }
        }
        if !mini && let Some(area) = self.outline_ui.bounds.get() && let Some(document) = self.document() {
            let width = f32::from(area.size.width);
            let outline_width = self.outline_ui.floating_width(width, &settings);
            document.update(cx, |host, cx| host.update_outline_layout(width, settings.content_width_percent, outline_width, cx));
        }
        self.sync_navigation(window, cx);
        let outline_visible = self.outline_visible(cx);
        let status=self.document().map(|document|document.read(cx).status().clone());
        let compact_doc = !show_home && !mini && settings.compact_mode;
        let sidebar_visible = if show_home {
            settings.show_home_sidebar
        } else {
            self.explorer.sidebar_visible(&settings)
        };
        let mut view_menu = ViewMenuState::from_settings(&settings);
        view_menu.sidebar_visible = sidebar_visible;
        let chrome_mode = mode.or_else(|| self.preview_blank().then_some(settings.default_mode));
        view_menu.mode = chrome_mode;
        view_menu.editing_locked = status.as_ref().is_some_and(|status| status.editing_locked);
        view_menu.split_available = self.active_pair().is_none();
        view_menu.outline_visible = outline_visible;
        #[cfg(target_os = "macos")]
        if self.layout_preview.is_none()
            && cx.try_global::<crate::LastActiveWorkspace>().is_some_and(|active| active.0 == window.window_handle())
        {
            view_menu.sync_native(cx);
        }
        // 精简模式将文档标签和顶栏按钮排在同一行，保留连体圆角卡片。
        let show_tabs = page.has_workspace() && shell_visible;
        let tab_rail_height = if compact_doc { TITLEBAR_HEIGHT } else { TAB_RAIL_HEIGHT };
        self.surface.set_rail_height(if show_tabs { tab_rail_height } else { 0.0 });
        let viewport_width = f32::from(window.viewport_size().width);
        let default_sidebar_width = if viewport_width < home::COMPACT_WINDOW_WIDTH { 208.0 } else { 250.0 };
        let saved_sidebar_width = settings.value("documentSidebarWidth").as_f64().filter(|width| width.is_finite()).map(|width| (width as f32).clamp(180.0, 500.0));
        let sidebar_width = self.explorer.sidebar_width.or(saved_sidebar_width).unwrap_or(default_sidebar_width).min((viewport_width - 420.0).max(180.0));
        let sidebar_frame = if mini || waiting {
            motion::SidebarFrame::default()
        } else {
            self.sidebar_frame(sidebar_visible, sidebar_width, window)
        };
        let column_fraction = if self.active_pair().is_none() && mode != Some(EditorMode::Split) {
            settings.content_width_percent
        } else { 0.0 };
        let sidebar_paper = sidebar_frame.transition_paper(viewport_width, column_fraction);
        let compact_sidebar_width = if compact_doc { sidebar_frame.occupied_width() } else { 0.0 };
        let update_state = crate::ui::updates::chrome_state(cx);
        let snapshot = &self.library.read(cx).snapshot;
        let recent = snapshot.recent.iter().filter(|entry| !snapshot.catalog.is_archived(&entry.path)).take(10).map(|entry| crate::ui::chrome::ChromeRecentEntry {
            path: entry.path.clone(), label: home::entry_name(&entry.path), folder: false, missing: false,
        }).collect();
        self.chrome.update(cx,|chrome,cx|chrome.set_state(ChromeState {
            view_menu,
            can_close_tab: self.can_close_document_tab(cx),
            can_undo:status.as_ref().is_some_and(|s|s.can_undo && !s.editing_locked),
            can_redo:status.as_ref().is_some_and(|s|s.can_redo && !s.editing_locked),
            recent, update: update_state,
            compact_document: compact_doc,
            compact_sidebar_width,
            capabilities:vec![ChromeCapability::Recent,ChromeCapability::NewWindow,ChromeCapability::HeadingLevels,ChromeCapability::HeadingAdjustment,ChromeCapability::ClearFormatting,ChromeCapability::LinkPicker,ChromeCapability::TablePicker,ChromeCapability::MathInline,ChromeCapability::Callout,ChromeCapability::Details,ChromeCapability::InlineComment,ChromeCapability::BlockComment,ChromeCapability::FrontMatter,ChromeCapability::Diagrams,ChromeCapability::Footnote,ChromeCapability::Toc]
                .into_iter().chain([ChromeCapability::SoftwareUpdate])
                .chain([
                    ChromeCapability::ExportHtml, ChromeCapability::ExportPdf, ChromeCapability::ExportWord, ChromeCapability::ExportImage,
                    ChromeCapability::ExportCleanMarkdown, ChromeCapability::Print,
                ].into_iter().filter(|_| self.export_job.is_none()))
                .chain((self.active_pair().is_none() && status.is_some() && crate::ui::mini::unavailable_reason(window).is_none()).then_some(ChromeCapability::Mini)).collect(),
            ..Default::default()
        },cx));
        // 两种布局都留一行顶部空间，避免指针唤出菜单时挤动正文和滚动条。
        let header_offset = focus.header_offset();
        let chrome = (shell_visible && !compact_doc).then(|| {
            let row = div().relative().top(header_offset).size_full().opacity(focus.header)
                .children((focus.header > 0.0).then(|| self.chrome.clone()));
            mini::shell_row(row.into_any_element(), px(TITLEBAR_HEIGHT), shell_visibility)
        });
        let chrome_overlay = (compact_doc && !waiting && focus.header > 0.0).then(|| {
            div().absolute().top(header_offset).left_0().right_0().h(px(TITLEBAR_HEIGHT))
                .opacity(focus.header).child(self.chrome.clone())
        });
        let tab_layout = if compact_doc {
            let left_inset = (Chrome::compact_left_width(compact_sidebar_width, window) - compact_sidebar_width).max(0.0);
            let right_width = Chrome::compact_right_width(update_state.is_some(), chrome_mode.is_some(), window);
            TabRailLayout {
                height: tab_rail_height,
                left_pad: left_inset + 18.0,
                right_pad: right_width + 24.0,
                titlebar_drag: true,
            }
        } else {
            TabRailLayout { height: TAB_RAIL_HEIGHT, left_pad: 18.0, right_pad: 0.0, titlebar_drag: false }
        };
        let mut tabs = (show_tabs && focus.header > 0.0).then(|| {
            let tabs = self.render_tabs(&theme, page_title_opacity, tab_layout, cx).into_any_element();
            mini::shell_row(tabs, px(tab_layout.height), shell_visibility)
        });
        let focus_tabs = if focus.overlay() {
            let overlay = tabs.take().map(|row| {
                // 只让连体标签的顶部轮廓出现在正文之上，裁掉原本在纸面背后的整块阴影。
                div().absolute().top(header_offset).w_full().h(px(tab_rail_height)).overflow_hidden()
                    .bg(theme.rail_bg).opacity(focus.header).occlude()
                    .child(div().relative().w_full().h(window.viewport_size().height)
                        .child(self.surface.background(theme.clone(), animate_ui))
                        .child(row)
                        .child(self.surface.outline(theme.clone())))
            });
            tabs = Some(div().flex_none().h(px(focus.rail_height(compact_doc))).into_any_element());
            overlay
        } else { None };
        let frame_visible = shell_visible && !focus.overlay();
        let sidebar = if !show_tabs {
            None
        } else {
            self.render_workspace_sidebar(sidebar_frame, &theme, window, cx).map(|sidebar| {
                if compact_doc {
                    div().w(px(sidebar_frame.occupied_width())).h_full().min_h_0().flex_none().flex().flex_col()
                        .child(div().w_full().h(px(TITLEBAR_HEIGHT)).flex_none())
                        .child(div().w_full().flex_1().min_h_0().child(sidebar))
                        .into_any_element()
                } else {
                    sidebar
                }
            })
        };
        let mut floating_outline = None;
        let main: AnyElement = match page {
            WorkspacePage::Waiting => div().flex_1().bg(theme.surface).into_any_element(),
            WorkspacePage::Home => {
                self.home.update(cx, |home, _| {
                    home.sidebar_frame = sidebar_frame;
                    home.title_opacity = page_title_opacity;
                });
                self.home.clone().into_any_element()
            }
            WorkspacePage::Empty if self.quick_open.is_some() || self.preparing_blank() => {
                div().size_full().into_any_element()
            }
            WorkspacePage::Empty => self.render_empty(&theme, page_title_opacity, cx).into_any_element(),
            WorkspacePage::Document(mode) => {
                let toolbar = if !shell_visible || compact_doc { None } else { self.render_toolbar_animated(settings.show_toolbar && !focus.active, &theme, mode, window, cx) };
                let tab = self.tab().expect("active tab");
                tab.document.update(cx, |host, _| host.set_save_directory(self.tree.as_ref().map(|tree|tree.root.as_path())));
                let editors = if let Some(pair)=self.active_pair() { self.render_comparison(pair, &theme, window, cx) } else { div().size_full().child(tab.document.clone()).into_any_element() };
                let previous_outline = self.outline_ui.panel_bounds.get();
                let outline = if !shell_visible || self.active_pair().is_some() { None } else { self.render_outline_panel(&theme, mini_frame.map_or(mode, |frame| frame.mode), window, cx) };
                let measured = self.outline_ui.bounds.clone();
                let weak = cx.entity().downgrade();
                let outline_measure = gpui::canvas(move |bounds, window, _| {
                    if measured.replace(Some(bounds)) != Some(bounds) {
                        let weak = weak.clone();
                        window.on_next_frame(move |_, cx| { let _ = weak.update(cx, |_, cx| cx.notify()); });
                    }
                }, |_, _, _, _| {}).absolute().top_0().left_0().size_full();
                floating_outline = outline.as_ref().and(previous_outline).filter(|_| self.outline_visible(cx));
                if let Some(document) = self.document() {
                    document.update(cx, |host, cx| host.set_review_outline(floating_outline, cx));
                }
                let reviews = if settings.reviews_enabled && shell_visible && !self.mini.active() {
                    self.render_review_list(floating_outline, &theme, cx)
                } else { None };
                let search = self.render_search(floating_outline, &theme, cx);
                let reveal_toolbar = (shell_visible && !compact_doc && !focus.active && !settings.show_toolbar && self.toolbar_motion.is_none()).then(|| {
                    div().id("reveal-toolbar").absolute().top_0().right(px(16.0)).w(px(32.0)).h(px(18.0))
                        .opacity(shell_visibility)
                        .flex().items_center().justify_center().rounded_b(px(4.0)).border_1()
                        .border_color(theme.border).bg(theme.rail_bg).cursor_pointer()
                        .hover(|style| style.bg(theme.hover))
                        .tooltip(tooltip(locale.tooltip("show-toolbar", "⌘⇧B")))
                        .child(icon(IconName::ChevronDown, 15.0, theme.muted))
                        .on_click(cx.listener(|workspace, _: &ClickEvent, _, cx| workspace.toggle_toolbar(cx)))
                });
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .children(toolbar)
                    .child(div().relative().flex_1().min_h_0()
                        .children((shell_visible || self.search.is_some()).then_some(outline_measure))
                        .child(self.mini.render_paper(editors, sidebar_paper, &theme)).children(outline)
                        .children(reviews).children(search).children(reveal_toolbar))
                    .into_any_element()
            }
        };
        let popover=self.popover.as_ref().map(|pending|gpui::deferred(pending.view.clone()).with_priority(4));
        let review_popup = if settings.reviews_enabled { self.render_review_popup(floating_outline, &theme, window, cx) } else { None };
        let toolbar_popup = self.render_toolbar_popup(&theme, cx);
        let tab_context = self.render_tab_context(&theme, cx);
        let tab_drag_ghost = self.drag_ghost(&theme,cx);
        let outline_menu = self.render_outline_menu(&theme, cx);
        let outline_drag_preview = self.render_outline_drag_preview(&theme);
        let toast = self.toast.clone().filter(|_|!window.has_active_prompt()).map(|toast| gpui::deferred(toast).with_priority(9));
        let update_notice=if window.has_active_prompt(){None}else{crate::ui::updates::render_notice(window,cx).map(|notice|gpui::deferred(notice).with_priority(10))};
        let status = if waiting || !shell_visible || compact_doc || focus.progress >= 1.0 { None } else {
            self.render_status_controls(shell_visibility * (1.0 - focus.progress), &theme, window, cx)
                .map(|status| div().absolute().inset_0().child(status).into_any_element())
        };
        let status_popup = if waiting || compact_doc || focus.active { None } else { self.render_status_popup(&theme, cx) };
        let mini_bar = self.render_mini_bar(cx);
        let root = div().id("workspace");
        #[cfg(windows)]
        let root = root.capture_any_mouse_up(Self::remember_tab_release)
            .on_mouse_up_out(MouseButton::Left, Self::remember_tab_release);
        let root = root
            .relative()
            .key_context("Workspace")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(motion::color(theme.rail_bg, theme.surface, focus.progress))
            .text_color(theme.fg)
            .font_family(ui_font)
            .on_drop(|paths: &gpui::ExternalPaths, window, cx| {
                Self::open_dropped_documents(paths, window, cx);
            })
            .capture_key_down(|_, _, _| crate::frame_profile::input())
            .when(self.mini.files_visible(), |root| root
                .capture_action(cx.listener(|workspace, _: &crate::nomo_mark::view::Dismiss, window, cx| {
                    workspace.dismiss_mini_files(window, cx);
                    cx.stop_propagation();
                })))
            .on_modifiers_changed(cx.listener(|workspace, event: &gpui::ModifiersChangedEvent, window, _| {
                let held = event.modifiers.control || event.modifiers.platform;
                if workspace.link_modifier != held {
                    workspace.link_modifier = held;
                    if !workspace.home_visible { window.refresh(); }
                }
            }))
            .on_mouse_move(cx.listener(|workspace, event: &gpui::MouseMoveEvent, _, cx| {workspace.comparison_mouse_move(event,cx);workspace.outline_mouse_move(event,cx);}))
            .on_mouse_up(MouseButton::Left, cx.listener(|workspace, _, window, cx| {workspace.finish_comparison_resize(cx);workspace.outline_mouse_up(window, cx);workspace.finish_navigation_resize(cx);}))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|workspace, event: &gpui::MouseUpEvent, window, cx| {workspace.finish_comparison_resize(cx);workspace.outline_mouse_up_out(event, window, cx);workspace.finish_navigation_resize(cx);}))
            .on_action(cx.listener(|w, _: &NewFile, window, cx| w.new_file(window, cx)))
            .on_action(cx.listener(|w, _: &ShowHome, window, cx| w.show_home(window, cx)))
            .on_action(cx.listener(|w, _: &RecoverDocuments, window, cx| w.show_recovery_list(window, cx)))
            .on_action(cx.listener(|w, _: &ToggleMini, window, cx| w.toggle_mini(window, cx)))
            .on_action(cx.listener(|w, _: &OpenFile, window, cx| w.prompt_open(false, window, cx)))
            .on_action(cx.listener(|w, _: &OpenFolder, window, cx| w.prompt_open(true, window, cx)))
            .on_action(cx.listener(|w, _: &Save, window, cx| {
                if let Some(buffer) = w.document() {
                    w.request_manual_save(&buffer,false,window,cx);
                }
            }))
            .on_action(cx.listener(|w, _: &ExportHtml, window, cx| w.export_document(crate::document_export::Format::Html, window, cx)))
            .on_action(cx.listener(|w, _: &ExportPdf, window, cx| w.export_document(crate::document_export::Format::Pdf, window, cx)))
            .on_action(cx.listener(|w, _: &ExportWord, window, cx| w.export_document(crate::document_export::Format::Word, window, cx)))
            .on_action(cx.listener(|w, _: &ExportImage, window, cx| w.export_document(crate::document_export::Format::Png, window, cx)))
            .when(settings.reviews_enabled && mode.is_some() && self.export_job.is_none(), |root| root
                .on_action(cx.listener(|w, _: &ExportCleanMarkdown, window, cx| w.export_document(crate::document_export::Format::CleanMarkdown, window, cx))))
            .on_action(cx.listener(|w, _: &PrintDocument, window, cx| w.print_document(window, cx)))
            .on_action(cx.listener(|w, _: &SaveAs, window, cx| {
                if let Some(buffer) = w.document() {
                    w.request_manual_save(&buffer,true,window,cx);
                }
            }))
            .when(!self.home_visible && self.can_close_document_tab(cx), |root| root
                .on_action(cx.listener(|w, _: &CloseTab, window, cx| w.close_tab(w.active, window, cx))))
            .on_action(cx.listener(|w, _: &NextTab, window, cx| {
                if !w.tabs.is_empty() {
                    w.cycle_item(true, window, cx);
                }
            }))
            .on_action(cx.listener(|w, _: &PrevTab, window, cx| {
                if !w.tabs.is_empty() {
                    w.cycle_item(false, window, cx);
                }
            }))
            .on_action(cx.listener(|w, _: &crate::nomo_mark::view::Dismiss, window, cx| {
                if w.cancel_review_popup(window, cx) { return; }
                if w.search.is_some() { w.close_search(window, cx); } else { cx.propagate(); }
            }))
            .on_action(cx.listener(|w, _: &Find, window, cx| w.open_search(false, window, cx)))
            .on_action(cx.listener(|w, _: &FindReplace, window, cx| w.open_search(true, window, cx)))
            .on_action(cx.listener(|w, _: &ToggleFind, window, cx| w.open_search(false, window, cx)))
            .on_action(cx.listener(|w, _: &ToggleReplace, window, cx| w.open_search(true, window, cx)))
            .on_action(cx.listener(|w, _: &FindNext, window, cx| w.step_match(true, window, cx)))
            .on_action(cx.listener(|w, _: &FindPrev, window, cx| w.step_match(false, window, cx)))
            .on_action(cx.listener(|w, _: &ToggleSource, window, cx| {
                let next = if w.tab().map(|tab| tab.mode) == Some(EditorMode::Source) { EditorMode::Semantic } else { EditorMode::Source };
                w.set_mode(next, window, cx);
            }))
            .when(mode.is_some(), |root| root
                .on_action(cx.listener(|w, _: &ModeSemantic, window, cx| w.set_mode(EditorMode::Semantic, window, cx)))
                .on_action(cx.listener(|w, _: &ModeSource, window, cx| w.set_mode(EditorMode::Source, window, cx)))
                .on_action(cx.listener(|w, _: &ToggleEditLock, window, cx| w.toggle_editing_lock(window, cx)))
                .on_action(cx.listener(|w, _: &ToggleOutline, _, cx| w.toggle_outline(cx))))
            .when(settings.reviews_enabled && mode.is_some(), |root| root
                .on_action(cx.listener(|w, _: &BrowseOpenReviews, window, cx| w.browse_reviews(reviews::Filter::Open, window, cx)))
                .on_action(cx.listener(|w, _: &BrowseResolvedReviews, window, cx| w.browse_reviews(reviews::Filter::Resolved, window, cx)))
                .on_action(cx.listener(|w, _: &BrowseDetachedReviews, window, cx| w.browse_reviews(reviews::Filter::Detached, window, cx))))
            .when(mode.is_some() && view_menu.split_available, |root| root
                .on_action(cx.listener(|w, _: &ModeSplit, window, cx| w.set_mode(EditorMode::Split, window, cx))))
            .on_action(cx.listener(|w, _: &ToggleSidebar, window, cx| w.toggle_sidebar(window, cx)))
            .on_action(cx.listener(|w, _: &GlobalFind, window, cx| w.open_global_search(None, window, cx)))
            .on_action(cx.listener(|w, _: &OpenImageManager, window, cx| w.open_image_manager(window, cx)))
            .on_action(cx.listener(|w, _: &ToggleToolbar, _, cx| w.toggle_toolbar(cx)))
            .on_action(cx.listener(|_, _: &ToggleCompactMode, _, cx| {
                Settings::toggle(cx, "compactMode");
                cx.notify();
            }))
            .on_action(cx.listener(|_, _: &ToggleFocusMode, _, cx| {
                Settings::toggle(cx, "focusMode");
                cx.notify();
            }))
            .on_action(cx.listener(|_, _: &OutlineRight, _, cx| Settings::set(cx, "documentNavigationLayout", serde_json::json!("right-outline"))))
            .on_action(cx.listener(|_, _: &OutlineLeftTabs, _, cx| Settings::set(cx, "documentNavigationLayout", serde_json::json!("left-tabs"))))
            .on_action(cx.listener(|_, _: &OutlineLeftSplit, _, cx| Settings::set(cx, "documentNavigationLayout", serde_json::json!("left-split"))))
            .on_action(cx.listener(|w, _: &ResetOutlinePosition, _, cx| w.reset_outline_position(cx)))
            .on_action(cx.listener(|_, _: &ToggleDocumentLineNumbers, _, cx| Settings::toggle(cx, "documentLineNumbersVisible")))
            .on_action(cx.listener(|_, _: &ToggleCodeLineNumbers, _, cx| Settings::toggle(cx, "codeBlockLineNumbersVisible")))
            .on_action(cx.listener(|_, _: &ToggleZoomControl, _, cx| Settings::toggle(cx, "zoomControlVisible")))
            .on_action(cx.listener(|_, _: &ToggleWritingStats, _, cx| Settings::toggle(cx, "writingStatsVisible")))
            .when(settings.markdown_lint_enabled, |root| root
                .on_action(cx.listener(|_, _: &ToggleLintIndicator, _, cx| Settings::toggle(cx, "markdownLintIndicatorVisible"))))
            .on_action(cx.listener(|_, _: &ToggleEditLockButton, _, cx| Settings::toggle(cx, "editLockButtonVisible")))
            .on_action(cx.listener(|_, _: &ToggleTheme, _, cx| Theme::toggle(cx)))
            .on_action(cx.listener(|_, _: &FollowSystemTheme, _, cx| Settings::set(cx, "themeMode", serde_json::json!("system"))))
            .on_action(cx.listener(|w, _: &Underline, window, cx| w.with_document(window, cx, |b, cx| b.wrap_selection("<u>", "</u>", cx))))
            .on_action(cx.listener(|w, _: &Highlight, window, cx| w.with_document(window, cx, |b, cx| b.wrap_selection("<mark>", "</mark>", cx))))
            .on_action(cx.listener(|_, _: &ToggleTypography, _, cx| Settings::toggle(cx, "typographyEnabled")))
            .on_action(cx.listener(|w, _: &ZoomIn, _, cx| w.zoom(0.05, cx)))
            .on_action(cx.listener(|w, _: &ZoomOut, _, cx| w.zoom(-0.05, cx)))
            .on_action(cx.listener(|w, _: &ZoomReset, _, cx| w.zoom(0.0, cx)))
            .on_action(cx.listener(|w, _: &Bold, window, cx| w.with_document(window, cx, |b, cx| b.wrap_selection("**", "**", cx))))
            .on_action(cx.listener(|w, _: &Italic, window, cx| w.with_document(window, cx, |b, cx| b.wrap_selection("*", "*", cx))))
            .on_action(cx.listener(|w, _: &Strike, window, cx| w.with_document(window, cx, |b, cx| b.wrap_selection("~~", "~~", cx))))
            .on_action(cx.listener(|w, _: &InlineCode, window, cx| w.with_document(window, cx, |b, cx| b.wrap_selection("`", "`", cx))))
            .on_action(cx.listener(|w, _: &Link, window, cx| w.open_editor_popover(EditorPopoverKind::Link,window,cx)))
            .on_action(cx.listener(|w, _: &Heading1, window, cx| w.with_document(window, cx, |b, cx| b.set_heading(1, cx))))
            .on_action(cx.listener(|w, _: &Heading2, window, cx| w.with_document(window, cx, |b, cx| b.set_heading(2, cx))))
            .on_action(cx.listener(|w, _: &Heading3, window, cx| w.with_document(window, cx, |b, cx| b.set_heading(3, cx))))
            .on_action(cx.listener(|w, _: &Heading4, window, cx| w.with_document(window, cx, |b, cx| b.set_heading(4, cx))))
            .on_action(cx.listener(|w, _: &Heading5, window, cx| w.with_document(window, cx, |b, cx| b.set_heading(5, cx))))
            .on_action(cx.listener(|w, _: &Heading6, window, cx| w.with_document(window, cx, |b, cx| b.set_heading(6, cx))))
            .on_action(cx.listener(|w, _: &PromoteHeading, window, cx| w.with_document(window, cx, |b, cx| b.command(crate::nomo_mark::commands::EditIntent::AdjustHeading { increase: true }, cx))))
            .on_action(cx.listener(|w, _: &DemoteHeading, window, cx| w.with_document(window, cx, |b, cx| b.command(crate::nomo_mark::commands::EditIntent::AdjustHeading { increase: false }, cx))))
            .on_action(cx.listener(|w, _: &ClearFormatting, window, cx| w.with_document(window,cx,|b,cx|b.command(crate::nomo_mark::commands::EditIntent::ClearFormatting,cx))))
            .on_action(cx.listener(|_, _: &NewWindow, _, cx|crate::open_workspace(Vec::new(),cx)))
            .on_action(cx.listener(|w, _: &Paragraph, window, cx| w.with_document(window, cx, |b, cx| b.set_heading(0, cx))))
            .on_action(cx.listener(|w, _: &Quote, window, cx| w.with_document(window, cx, |b, cx| b.toggle_line_prefix("> ", cx))))
            .on_action(cx.listener(|w, _: &BulletList, window, cx| w.with_document(window, cx, |b, cx| b.toggle_line_prefix("- ", cx))))
            .on_action(cx.listener(|w, _: &OrderedList, window, cx| w.with_document(window, cx, |b, cx| b.toggle_line_prefix("1. ", cx))))
            .on_action(cx.listener(|w, _: &TaskList, window, cx| w.with_document(window, cx, |b, cx| b.toggle_line_prefix("- [ ] ", cx))))
            .on_action(cx.listener(|w, _: &CodeBlock, window, cx| w.with_document(window, cx, |b, cx| insert_code_block(b, cx))))
            .on_action(cx.listener(|w, _: &Table, window, cx| w.open_editor_popover(EditorPopoverKind::Table,window,cx)))
            .on_action(cx.listener(|w, _: &MathBlock, window, cx| w.with_document(window, cx, |b, cx| b.command(crate::nomo_mark::commands::EditIntent::InsertMathBlock, cx))))
            .on_action(cx.listener(|w, _: &InsertImage, window, cx| {
                w.choose_images(window, cx);
            }))
            .on_action(cx.listener(|w, _: &InsertFootnote, window, cx| w.with_document(window, cx, |b, cx| b.insert_footnote(cx))))
            .on_action(cx.listener(|w, _: &InsertToc, window, cx| w.with_document(window, cx, |b, cx| b.insert_toc(cx))))
            .on_action(cx.listener(|w, _: &InsertCallout, window, cx| w.chrome_event(&ChromeEvent::Command(ChromeCommand::Callout), window, cx)))
            .on_action(cx.listener(|w, _: &InsertDetails, window, cx| w.chrome_event(&ChromeEvent::Command(ChromeCommand::Details), window, cx)))
            .on_action(cx.listener(|w, _: &BlockComment, window, cx| w.open_block_comment(window, cx)))
            .on_action(cx.listener(|w, _: &AddReview, window, cx| w.open_review(None, window, cx)))
            .on_action(cx.listener(|w, _: &EditFrontMatter, window, cx| w.open_front_matter(window, cx)))
            .on_action(cx.listener(|w, _: &Rule, window, cx| w.with_document(window, cx, |b, cx| b.command(crate::nomo_mark::commands::EditIntent::ToggleRule, cx))))
            .on_action(cx.listener(|w, _: &crate::editor::Undo, _, cx| {if let Some(doc)=w.document(){doc.update(cx,|h,cx|h.undo_redo(false,cx));}}))
            .on_action(cx.listener(|w, _: &crate::editor::Redo, _, cx| {if let Some(doc)=w.document(){doc.update(cx,|h,cx|h.undo_redo(true,cx));}}))
            .on_action(cx.listener(|w, _: &CloseWorkspace, window, cx| w.close_workspace(window, cx)))
            .on_action(cx.listener(|_, _: &Quit, _, cx|cx.defer(crate::quit_workspaces)))
            .children(chrome)
            .children(mini_bar)
            .children(popover)
            .children(review_popup)
            .children(toolbar_popup)
            .children(tab_drag_ghost).children(tab_context).children(outline_menu)
            .children(outline_drag_preview)
            .children(toast)
            .children(update_notice)
            .children(status_popup)
            .child(
                if !page.has_workspace() { main } else {
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .children(sidebar)
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .h_full()
                            .flex()
                            .flex_col()
                            .when(frame_visible, |el| el.child(mini::surface_layer(self.surface.background(theme.clone(), animate_ui), shell_visibility)))
                            .children(tabs)
                            .child(
                                div()
                                    .flex_1()
                                    .min_h(px(0.0))
                                    .min_w(px(0.0))
                                    .bg(theme.surface)
                                    .when(shell_visible, |el| el.rounded_tl(px(12.0 * shell_visibility * (1.0 - focus.progress))))
                                    .overflow_hidden()
                                    .child(main),
                            )
                            .when(frame_visible, |el| el.child(mini::surface_layer(self.surface.outline(theme), shell_visibility)))
                            .children(focus_tabs)
                            .children(status),
                    ).into_any_element()
                },
            )
            .children(chrome_overlay)
            .children(focus.active.then(|| self.focus_sensor(compact_doc, cx)))
            .children(self.quick_open.as_ref().map(|panel| panel.view.clone()));
        #[cfg(target_os = "linux")]
        let root = root.when(!mini, |root| root.children(super::window_chrome::resize_edges(window)));
        // 帧采样终点：作为根节点最后一个子元素在常规绘制末尾执行（延迟弹层除外）。
        root.child(gpui::canvas(|_, _, _| (), |_, _, _, _| crate::frame_profile::frame_end()).absolute().size_0())
    }
}
