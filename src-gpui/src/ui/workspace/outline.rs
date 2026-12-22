//! 左栏与右侧浮层共用的大纲：界面只消费结构索引的有限页，不持有正文。
use super::*;
use super::explorer_label::TreeLabel;
use crate::ui::toolbar_i18n::ToolbarLocale;
use crate::nomo_mark::document_host::{OutlineLayout, OutlineSnapshot};

const OUTLINE_PADDING: f32 = 14.0;
/// 编辑器组窄于此值时不显示大纲列。
const OUTLINE_GROUP_HIDE_BELOW: f32 = 320.0;

/// 宽为 `group` 的编辑器组最多分给大纲列多少。
fn group_column_limit(group: f32) -> Option<f32> {
    (group >= OUTLINE_GROUP_HIDE_BELOW).then(|| (group * 0.35).max(130.0))
}
const OUTLINE_MIN_WIDTH: f32 = 180.0;
const OUTLINE_MAX_WIDTH: f32 = 500.0;
const OUTLINE_COLUMN_WIDTH: f32 = 260.0;
const OUTLINE_EDGE_GAP: f32 = 8.0;
const MAX_ANIMATED_ROWS: usize = 64;
const FOLLOW_SCROLL_DURATION: Duration = Duration::from_millis(130);
const ACTIVE_HIGHLIGHT_DURATION: Duration = Duration::from_millis(120);

/// 大纲所在的容器：右侧浮层、文件树侧栏内嵌，或正文左侧独立一栏。
#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelHost { Floating, Sidebar, Column }

#[derive(Clone, Copy)]
struct OutlineRowStyle {
    docked: bool,
    height: f32,
    content_height: f32,
    padding: f32,
}

impl OutlineRowStyle {
    fn new(docked: bool) -> Self {
        if docked {
            Self { docked, height: TREE_ROW_HEIGHT, content_height: TREE_ROW_CONTENT_HEIGHT, padding: TREE_ROW_PADDING }
        } else {
            Self { docked, height: 32.0, content_height: 24.0, padding: OUTLINE_PADDING }
        }
    }

    fn current(cx: &App) -> Self {
        Self::new(cx.global::<Settings>().document_navigation_layout.outline_in_sidebar())
    }

    fn list_top_padding(self) -> f32 {
        if self.docked { TREE_LIST_TOP_PADDING } else { 0.0 }
    }

    fn first_visible_row(self, scroll_y: f32) -> usize {
        ((-scroll_y - self.list_top_padding()) / self.height).floor() as usize
    }

    fn follow_needs_center(self, row: usize, scroll_y: f32, list_height: f32) -> bool {
        let top = row as f32 * self.height + self.list_top_padding() + scroll_y;
        let margin = self.height.min(((list_height - self.height) * 0.5).max(0.0));
        top < margin || top + self.height > list_height - margin
    }

    fn trailing_rows(self, count: usize, list_height: f32) -> usize {
        if count as f32 * self.height + self.list_top_padding() <= list_height { return 0; }
        // 与正文搜索的尾部留白相同，使最后一个标题也能定位在可视区域中部。
        (list_height * 0.5 / self.height).ceil() as usize
    }

    fn center_offset(self, row: usize, count: usize, list_height: f32) -> f32 {
        let viewport = (list_height - self.list_top_padding()).max(0.0);
        let max = (count as f32 * self.height - viewport).max(0.0);
        -((row as f32 + 0.5) * self.height - viewport * 0.5).clamp(0.0, max)
    }

    fn follow_start_offset(self, current: f32, target: f32, list_height: f32) -> f32 {
        let delta = current - target;
        // 远距离直接落到目标附近，只动画最后两行的位移。
        if delta.abs() > list_height { target + delta.signum() * (2.0 * self.height).min(delta.abs()) }
        else { current }
    }

    fn row_top(self) -> f32 {
        if self.docked { (self.height - self.content_height) * 0.5 } else { 0.0 }
    }

    fn row(self, level: u8) -> gpui::Div {
        let depth = f32::from(level.saturating_sub(1));
        if self.docked {
            return if level == 1 { tree_root_row() } else { tree_row((depth + 1.0) * TREE_ROW_INDENT) };
        }
        div().w_full().h(px(self.content_height)).pl(px(depth * 16.0))
            .flex().items_center().gap(px(7.0)).rounded(px(4.0)).overflow_hidden().text_size(px(14.0))
    }

    fn chevron_slot(self) -> gpui::Div {
        if self.docked { return tree_chevron_slot(); }
        div().w(px(16.0)).h(px(self.content_height)).flex_none().flex().items_center().justify_center()
    }

    fn chevron(self, angle: f32, color: gpui::Hsla, theme: &Theme) -> impl IntoElement {
        let (size, color) = if self.docked { (TREE_CHEVRON_SIZE, theme.muted) } else { (13.0, color) };
        icon(IconName::ChevronDown, size, color).with_transformation(Transformation::rotate(radians(angle)))
    }

    fn can_fold(self, level: u8) -> bool {
        !self.docked || level > 1
    }

    fn row_icon(self, level: u8, theme: &Theme) -> Option<impl IntoElement> {
        (self.docked && level > 1).then(|| icon(IconName::FileText, TREE_ROW_ICON_SIZE, theme.muted))
    }

    fn label(self, title: String) -> gpui::Div {
        let number_len = if self.docked { 0 } else { number_prefix_len(&title) };
        div().flex_1().min_w_0().overflow_hidden()
            .child(TreeLabel::new(title).fade_prefix(number_len))
    }
}

#[cfg(test)]
mod tests {
    use super::{OutlineRowStyle, FollowScrollMotion, FOLLOW_SCROLL_DURATION};

    #[test]
    fn outline_follow_centers_rows_at_the_viewport_edges() {
        for docked in [false, true] {
            let style = OutlineRowStyle::new(docked);
            let height = style.height * 10.0;
            let scroll_y = -(style.height * 20.0 + style.list_top_padding());
            assert!(style.follow_needs_center(19, scroll_y, height));
            assert!(style.follow_needs_center(20, scroll_y, height));
            assert!(!style.follow_needs_center(25, scroll_y, height));
            assert!(style.follow_needs_center(29, scroll_y, height));
            assert!(style.follow_needs_center(40, scroll_y, height));
            assert_eq!(style.trailing_rows(2, height), 0);
            assert_eq!(style.trailing_rows(50, height), 5);
        }
    }

    #[test]
    fn outline_follow_motion_is_short_and_bounded_for_distant_targets() {
        let style = OutlineRowStyle::new(false);
        let list_height = 320.0;
        let target = style.center_offset(79, 85, list_height);
        let from = style.follow_start_offset(0.0, target, list_height);
        assert_eq!(from, target + 2.0 * style.height);
        assert_eq!(style.follow_start_offset(target + 96.0, target, list_height), target + 96.0);
        assert_eq!(style.center_offset(0, 85, list_height), 0.0);
        let motion = FollowScrollMotion { row: 79, from, to: target, started: std::time::Instant::now(), revision: 0, generation: 0 };
        assert_eq!(motion.offset_at(std::time::Duration::ZERO), from);
        let halfway = motion.offset_at(FOLLOW_SCROLL_DURATION / 2);
        assert!(target < halfway && halfway < from);
        assert_eq!(motion.offset_at(FOLLOW_SCROLL_DURATION), target);
    }
}

fn outline_drag_cursor(held: bool) -> gpui::CursorStyle {
    use gpui::CursorStyle::{ClosedHand, OpenHand, PointingHand};
    // GPUI 0.3.10 的 Windows 后端把 OpenHand 和 ClosedHand 都映射为普通箭头。
    if cfg!(windows) { PointingHand } else if held { ClosedHand } else { OpenHand }
}

#[derive(Clone)]
struct OutlineVisualRow {
    key: String,
    position: usize,
    level: u8,
    text: String,
    collapsed: bool,
    has_children: bool,
    active: bool,
}

#[derive(Clone)]
struct ProjectionBefore {
    revision: u64,
    generation: u64,
    rows: Rc<Vec<OutlineVisualRow>>,
    offset_y: f32,
    list_height: f32,
}

#[derive(Clone)]
struct ProjectionMotion {
    before: ProjectionBefore,
    started: Instant,
    duration: Duration,
}

impl ProjectionMotion {
    fn progress(&self) -> f32 {
        motion::ease((self.started.elapsed().as_secs_f32() / self.duration.as_secs_f32()).min(1.0))
    }
    fn running(&self) -> bool { self.started.elapsed() < self.duration }
}

struct RowHover { key: String, motion: ScalarMotion }

#[derive(Clone)]
struct ActiveMotion { from: Option<u64>, to: Option<u64>, from_weight: f32, to_weight: f32, started: Instant, duration: Duration }
impl ActiveMotion {
    fn new(from: Option<u64>, to: Option<u64>, previous: Option<&Self>, reduced: bool) -> Self {
        let from_weight = from.map_or(0.0, |byte| previous.map_or(1.0, |motion| motion.weight(byte)));
        let to_weight = to.map_or(0.0, |byte| previous.map_or(0.0, |motion| motion.weight(byte)));
        let duration = if reduced { Duration::from_millis(90) } else { ACTIVE_HIGHLIGHT_DURATION };
        Self { from, to, from_weight, to_weight, started: Instant::now(), duration }
    }
    fn progress(&self) -> f32 { motion::ease((self.started.elapsed().as_secs_f32() / self.duration.as_secs_f32()).min(1.0)) }
    fn running(&self) -> bool { self.started.elapsed() < self.duration }
    fn weight(&self, byte: u64) -> f32 {
        if self.to == Some(byte) { self.to_weight + (1.0 - self.to_weight) * self.progress() }
        else if self.from == Some(byte) { self.from_weight * (1.0 - self.progress()) }
        else { 0.0 }
    }
}

#[derive(Clone, Copy)]
struct FollowScrollMotion {
    row: usize,
    from: f32,
    to: f32,
    started: Instant,
    revision: u64,
    generation: u64,
}

impl FollowScrollMotion {
    fn new(row: usize, current: f32, style: OutlineRowStyle, count: usize, list_height: f32, snapshot: &OutlineSnapshot) -> Option<Self> {
        let to = style.center_offset(row, count, list_height);
        let from = style.follow_start_offset(current, to, list_height);
        if (from - to).abs() < 0.5 { return None; }
        let start = style.first_visible_row(from.max(to));
        let end = style.first_visible_row(from.min(to)).saturating_add((list_height / style.height).ceil() as usize + 2).min(snapshot.count);
        // 只在已缓存的可见范围内移动，避免在中间帧展示尚未加载的大纲页。
        if end.saturating_sub(start) > MAX_ANIMATED_ROWS || (start..end).any(|index| snapshot.row(index).is_none()) { return None; }
        Some(Self { row, from, to, started: Instant::now(), revision: snapshot.revision, generation: snapshot.view_generation })
    }

    fn offset_at(self, elapsed: Duration) -> f32 {
        let progress = (elapsed.as_secs_f32() / FOLLOW_SCROLL_DURATION.as_secs_f32()).min(1.0);
        self.from + (self.to - self.from) * motion::ease(progress)
    }
}

enum PanelDrag {
    Move { start: gpui::Point<gpui::Pixels>, origin: (f32, f32), current: (f32, f32), moved: bool },
    Resize {
        start_x: gpui::Pixels,
        start_width: f32,
        width: f32,
        anchor: PanelInset,
    },
}

#[derive(serde::Deserialize)]
struct SavedOutlinePosition {
    left: f32,
    top: f32,
    right: Option<f32>,
}

impl SavedOutlinePosition {
    fn load(area: gpui::Bounds<gpui::Pixels>, window: &Window, cx: &mut App) -> Option<Self> {
        let value = cx.global::<Settings>().value("outlinePanelPosition");
        if value["positioned"].as_bool() != Some(true) { return None; }
        let mut saved: Self = serde_json::from_value(value).ok()?;
        if !saved.left.is_finite() || !saved.top.is_finite() { return None; }
        if saved.right.is_none_or(|right| !right.is_finite()) {
            // 旧位置以默认宽度保存。首次显示已最大化时，优先用能容纳旧位置的还原窗口。
            let old_panel_width = 220.0;
            let width = f32::from(area.size.width);
            let restored_width = match window.window_bounds() {
                gpui::WindowBounds::Windowed(_) => width,
                gpui::WindowBounds::Maximized(bounds) | gpui::WindowBounds::Fullscreen(bounds) =>
                    f32::from(bounds.size.width - area.origin.x),
            };
            let reference_width = if restored_width > 900.0 && saved.left + old_panel_width + OUTLINE_EDGE_GAP <= restored_width {
                restored_width
            } else { width };
            // 手动打开的窄栏可能容不下旧坐标，等能还原原位置时再补记右边距。
            if saved.left + old_panel_width + OUTLINE_EDGE_GAP <= reference_width {
                saved.save(reference_width, old_panel_width, cx);
            }
        }
        Some(saved)
    }

    fn save(&mut self, area_width: f32, panel_width: f32, cx: &mut App) {
        self.right = Some((area_width - panel_width - self.left).max(OUTLINE_EDGE_GAP));
        Settings::set(cx, "outlinePanelPosition", serde_json::json!({
            "positioned": true, "left": self.left, "top": self.top, "right": self.right,
        }));
    }
}

#[derive(Clone, Copy)]
enum PanelInset { Left(f32), Right(f32) }

#[derive(Clone, Copy)]
struct FloatingPanel {
    inset: PanelInset,
    top: f32,
    width: f32,
    max_height: f32,
}

fn clamp_panel_inset(inset: f32, area: f32, panel: f32) -> f32 {
    inset.clamp(OUTLINE_EDGE_GAP, (area - panel - OUTLINE_EDGE_GAP).max(OUTLINE_EDGE_GAP))
}

fn panel_position(
    area: gpui::Bounds<gpui::Pixels>, saved: Option<&SavedOutlinePosition>, drag: Option<(f32, f32)>,
    default_right: f32, panel_width: f32,
) -> (PanelInset, f32) {
    let width = f32::from(area.size.width);
    let clamp_x = |inset| clamp_panel_inset(inset, width, panel_width);
    if let Some((left, top)) = drag {
        (PanelInset::Left(clamp_x(left)), top)
    } else if let Some(saved) = saved {
        let inset = match saved.right {
            Some(right) if right < saved.left => PanelInset::Right(clamp_x(right)),
            _ => PanelInset::Left(clamp_x(saved.left)),
        };
        (inset, saved.top)
    } else {
        (PanelInset::Right(clamp_x(default_right)), 168.0 - f32::from(area.origin.y))
    }
}

fn panel_vertical_space(
    area: gpui::Bounds<gpui::Pixels>, controls: Option<gpui::Bounds<gpui::Pixels>>,
    inset: PanelInset, width: f32, requested_top: f32, min_height: f32,
) -> (f32, f32) {
    let left = match inset { PanelInset::Left(x) => area.left() + px(x), PanelInset::Right(x) => area.right() - px(x + width) };
    let right = left + px(width);
    let bottom = controls.filter(|bounds| left < bounds.right() && right > bounds.left())
        .map_or(area.bottom(), |bounds| area.bottom().min(bounds.top()));
    let safe_bottom = (f32::from(bottom - area.top()) - OUTLINE_EDGE_GAP).max(0.0);
    let min_top = OUTLINE_EDGE_GAP.min(safe_bottom);
    let top = requested_top.clamp(min_top, (safe_bottom - min_height).max(min_top));
    (top, safe_bottom - top)
}

struct OutlineMenu { position: gpui::Point<gpui::Pixels>, heading: Option<Heading>, revision: u64 }
struct SectionDrag {
    start: gpui::Point<gpui::Pixels>, pointer: gpui::Point<gpui::Pixels>, source: Heading,
    target: Option<Heading>, placement: crate::text_document::markdown_session::OutlinePlacement,
    revision: u64, moving: bool, valid: bool, generation: u64,
}
pub(super) struct OutlineUi {
    pub bounds: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    pub sidebar_bounds: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    column_bounds: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    pub(super) panel_bounds: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    focus: FocusHandle,
    keyboard_focus_visible: bool,
    selected: usize,
    selected_key: Option<String>,
    selected_revision: u64,
    min_panel_height: f32,
    list_height: f32,
    document_id: Option<String>,
    showing: bool,
    visibility: ScalarMotion,
    exit_snapshot: Option<OutlineSnapshot>,
    pending_projection: Option<ProjectionBefore>,
    projection_motion: Option<ProjectionMotion>,
    active_target: Option<u64>,
    active_motion: Option<ActiveMotion>,
    follow_motion: Option<FollowScrollMotion>,
    row_hovers: Vec<RowHover>,
    panel_drag: Option<PanelDrag>,
    menu: Option<OutlineMenu>,
    section_drag: Option<SectionDrag>,
    auto_scroll: Option<Task<()>>,
    suppress_click: bool,
    drag_generation: u64,
    _activation: Subscription,
}
impl OutlineUi {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let activation = cx.observe_window_activation(window, |workspace, window, cx| {
            if !window.is_window_active() { workspace.outline_ui.panel_drag = None; workspace.outline_ui.section_drag = None; workspace.outline_ui.auto_scroll = None; workspace.outline_ui.menu = None; workspace.outline_ui.follow_motion = None; cx.notify(); }
        });
        Self { bounds: Rc::new(Cell::new(None)), sidebar_bounds: Rc::new(Cell::new(None)), column_bounds: Rc::new(Cell::new(None)), panel_bounds: Rc::new(Cell::new(None)), focus: cx.focus_handle(), keyboard_focus_visible: true, selected: 0, selected_key: None, selected_revision: 0, min_panel_height: 0.0, list_height: 24.0, document_id: None,
            showing: false, visibility: ScalarMotion::default(), exit_snapshot: None, pending_projection: None,
            projection_motion: None, active_target: None, active_motion: None, follow_motion: None, row_hovers: Vec::new(),
            panel_drag: None, menu: None, section_drag: None, auto_scroll: None, suppress_click: false, drag_generation: 0, _activation: activation }
    }

    pub(super) fn floating_width(&self, area_width: f32, settings: &Settings) -> f32 {
        let preferred = match self.panel_drag {
            Some(PanelDrag::Resize { width, .. }) => width,
            _ => settings.outline_panel_width.map_or_else(
                || (area_width * 0.25).clamp(220.0, 320.0),
                |width| width.clamp(OUTLINE_MIN_WIDTH, OUTLINE_MAX_WIDTH),
            ),
        };
        preferred.min((area_width - 2.0 * OUTLINE_EDGE_GAP).max(0.0))
    }

    /// 左栏宽度：拖动中的值优先，其次保存值；窄窗口最多占四成。
    fn column_width(&self, viewport_width: f32, settings: &Settings) -> f32 {
        let preferred = match self.panel_drag {
            Some(PanelDrag::Resize { width, .. }) => width,
            _ => settings.outline_panel_width.map_or(OUTLINE_COLUMN_WIDTH, |width| width.clamp(OUTLINE_MIN_WIDTH, OUTLINE_MAX_WIDTH)),
        };
        preferred.min((viewport_width * 0.4).max(OUTLINE_MIN_WIDTH))
    }

    pub(super) fn clear_document(&mut self) {
        self.document_id = None; self.showing = false; self.visibility.reset();
        self.exit_snapshot = None; self.pending_projection = None; self.projection_motion = None;
        self.active_target = None; self.active_motion = None; self.follow_motion = None; self.row_hovers.clear();
        self.panel_drag = None; self.section_drag = None; self.auto_scroll = None; self.menu = None;
    }

    pub(super) fn suspend_for_mini(&mut self) {
        // 同一文档返回时保留选中项和列表位置，只释放已隐藏面板的交互与动效。
        self.panel_bounds.set(None);
        self.visibility = ScalarMotion::settled(self.showing);
        self.exit_snapshot = None; self.pending_projection = None; self.projection_motion = None;
        self.active_motion = None; self.follow_motion = None; self.row_hovers.clear();
        self.panel_drag = None; self.section_drag = None; self.auto_scroll = None; self.menu = None;
        self.suppress_click = false;
        self.drag_generation += 1;
    }

    pub(super) fn suspend_for_navigation(&mut self) {
        self.suspend_for_mini();
        self.showing = false;
        self.visibility.reset();
    }

    pub(super) fn contains_focus(&self, window: &Window, cx: &App) -> bool { self.focus.contains_focused(window, cx) }
    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) { window.focus(&self.focus, cx); }

    pub(super) fn set_reduced_motion(&mut self, reduced: bool) {
        self.visibility.retime(reduced, Duration::from_millis(160));
        for entry in &mut self.row_hovers { entry.motion.retime(reduced, Duration::from_millis(160)); }
        if reduced {
            if let Some(animation) = &mut self.projection_motion { animation.duration = animation.duration.min(Duration::from_millis(90)); }
            if let Some(animation) = &mut self.active_motion { animation.duration = animation.duration.min(Duration::from_millis(90)); }
        }
    }
}

fn number_prefix_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_digit) { return 0; }
    let mut end = 0;
    while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') { end += 1; }
    while end < bytes.len() && bytes[end].is_ascii_whitespace() { end += 1; }
    end
}

fn outline_header_button(id: &'static str, name: IconName, tip: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = theme.hover;
    div().id(id).size(px(26.0)).flex_none().flex().items_center().justify_center().rounded(px(4.0)).cursor_pointer()
        .hover(move |style| style.bg(hover))
        .tooltip(tooltip(tip))
        .child(icon(name, 14.0, theme.muted))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn fading_outline_row(row: &OutlineVisualRow, style: OutlineRowStyle, theme: &Theme) -> AnyElement {
    let color = if row.active { theme.accent_strong } else if style.docked { theme.fg } else { theme.muted };
    let arrow = (row.has_children && style.can_fold(row.level)).then(|| {
        let angle = if row.collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 };
        style.chevron(angle, color, theme)
    });
    style.row(row.level).text_color(color)
        .when(row.active, |el| el.bg(theme.accent.opacity(0.07)).font_weight(FontWeight::SEMIBOLD))
        .when(style.can_fold(row.level), |el| el.child(style.chevron_slot().children(arrow)))
        .children(style.row_icon(row.level, theme))
        .child(style.label(row.text.clone()))
        .into_any_element()
}

impl Workspace {
    pub(super) fn outline_visible(&self, cx: &App) -> bool {
        let settings = cx.global::<Settings>();
        if self.home_visible || (self.mini.active() && self.mini.shell_frame().is_none()) || self.document().is_none() { return false; }
        match settings.document_navigation_layout {
            DocumentNavigationLayout::LeftOutline | DocumentNavigationLayout::RightOutline => settings.right_outline_open,
            DocumentNavigationLayout::LeftTabs => self.explorer.sidebar_visible(settings) && settings.string("documentNavigationTab") == "outline",
            DocumentNavigationLayout::LeftSplit => self.explorer.sidebar_visible(settings) && !settings.bool("documentNavigationOutlineCollapsed"),
        }
    }

    pub(super) fn toggle_outline(&mut self, cx: &mut Context<Self>) {
        self.set_outline_open(!self.outline_visible(cx), cx);
    }

    fn set_outline_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.mini.active() || self.document().is_none() { return; }
        match cx.global::<Settings>().document_navigation_layout {
            DocumentNavigationLayout::LeftTabs => {
                Settings::set(cx, "documentNavigationTab", serde_json::json!(if open { "outline" } else { "files" }));
            }
            DocumentNavigationLayout::LeftSplit => Settings::set(cx, "documentNavigationOutlineCollapsed", serde_json::json!(!open)),
            DocumentNavigationLayout::LeftOutline | DocumentNavigationLayout::RightOutline => {
                Settings::set(cx, "outlineVisible", serde_json::json!(open));
                cx.notify();
                return;
            }
        }
        if open {
            Settings::set(cx, "sidebarHidden", serde_json::json!(false));
        }
        cx.notify();
    }

    fn begin_outline_projection_change(&mut self, cx: &mut Context<Self>) -> Option<Entity<DocumentHost>> {
        if !self.outline_ui.showing { return None; }
        let document = self.document()?;
        let snapshot = document.read(cx).outline_snapshot();
        if snapshot.pending || snapshot.error.is_some() { return None; }
        self.outline_ui.follow_motion = None;
        let scroll = self.outline_scroll.0.borrow().base_handle.clone();
        let style = OutlineRowStyle::current(cx);
        let top = style.first_visible_row(f32::from(scroll.offset().y));
        let count = ((self.outline_ui.list_height / style.height).ceil() as usize + 3).min(MAX_ANIMATED_ROWS);
        let from = top.saturating_sub(1);
        let rows = (from..from.saturating_add(count).min(snapshot.count)).filter_map(|index| snapshot.row(index)).map(|heading| OutlineVisualRow {
            key: heading.key(), position: heading.position, level: heading.level,
            text: heading.text.chars().take(256).collect(), collapsed: heading.collapsed,
            has_children: heading.has_children, active: snapshot.active_byte == Some(heading.byte),
        }).collect();
        self.outline_ui.pending_projection = Some(ProjectionBefore { revision: snapshot.revision, generation: snapshot.view_generation,
            rows: Rc::new(rows), offset_y: f32::from(scroll.offset().y), list_height: self.outline_ui.list_height });
        Some(document)
    }

    fn toggle_outline_heading(&mut self, heading: &Heading, cx: &mut Context<Self>) {
        if !OutlineRowStyle::current(cx).can_fold(heading.level) { return; }
        if let Some(document) = self.begin_outline_projection_change(cx) {
            document.update(cx, |host, cx| host.set_outline_fold(heading, cx));
        }
    }

    fn set_outline_level_animated(&mut self, level: u8, cx: &mut Context<Self>) {
        if let Some(document) = self.begin_outline_projection_change(cx) {
            document.update(cx, |host, cx| host.set_outline_level(level, cx));
        }
    }

    fn collapse_outline_animated(&mut self, cx: &mut Context<Self>) {
        if let Some(document) = self.begin_outline_projection_change(cx) {
            document.update(cx, |host, cx| host.collapse_outline(cx));
        }
    }

    fn set_outline_row_hover(&mut self, key: String, hovered: bool, cx: &mut Context<Self>) {
        let reduced = self.explorer.reduce_motion;
        let duration = Duration::from_millis(160);
        if hovered {
            for entry in &mut self.outline_ui.row_hovers {
                if entry.key != key { entry.motion.set(false, reduced, duration); }
            }
        }
        if let Some(entry) = self.outline_ui.row_hovers.iter_mut().find(|entry| entry.key == key) {
            entry.motion.set(hovered, reduced, duration);
        } else if hovered {
            if self.outline_ui.row_hovers.len() >= 4 { self.outline_ui.row_hovers.remove(0); }
            let mut state = ScalarMotion::default(); state.set(true, reduced, duration);
            self.outline_ui.row_hovers.push(RowHover { key, motion: state });
        }
        cx.notify();
    }

    pub(super) fn render_outline_panel(&mut self, theme: &Theme, mode: EditorMode, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if cx.global::<Settings>().document_navigation_layout != DocumentNavigationLayout::RightOutline { return None; }
        self.render_outline(theme, mode, PanelHost::Floating, window, cx)
    }

    pub(super) fn render_docked_outline(&mut self, theme: &Theme, mode: EditorMode, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.render_outline(theme, mode, PanelHost::Sidebar, window, cx)
    }

    /// 正文左侧的独立大纲栏；隐藏时不占宽度。
    pub(super) fn render_outline_column(&mut self, theme: &Theme, mode: EditorMode, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if cx.global::<Settings>().document_navigation_layout != DocumentNavigationLayout::LeftOutline
            || self.mini.active() || !self.outline_visible(cx) {
            self.outline_ui.column_bounds.set(None);
            return None;
        }
        let mut width = self.outline_ui.column_width(f32::from(window.viewport_size().width), cx.global::<Settings>());
        // 分组后大纲按本组宽度收窄，组太窄时让位给正文。
        if let Some(groups) = &self.groups && let Some(area) = groups.bounds.get() {
            let Some(limit) = group_column_limit(f32::from(area.size.width) * groups.layout.width_share(groups.layout.focused)) else {
                self.outline_ui.column_bounds.set(None);
                return None;
            };
            width = width.min(limit);
        }
        let outline = self.render_outline(theme, mode, PanelHost::Column, window, cx);
        let bounds = self.outline_ui.column_bounds.clone();
        let weak = cx.entity().downgrade();
        // 大纲栏与纸面同属一张卡片，底色一致：描边层会按纸面色补画左上圆角，灰底上会露出白色扇形。
        Some(div().id("outline-column").relative().h_full().w(px(width)).flex_none().overflow_hidden().bg(theme.surface)
            .child(gpui::canvas(move |area, window, _| {
                if bounds.replace(Some(area)) != Some(area) {
                    let weak = weak.clone();
                    window.on_next_frame(move |_, cx| { let _ = weak.update(cx, |_, cx| cx.notify()); });
                }
            }, |_, _, _, _| {}).absolute().size_full())
            .children(outline).into_any_element())
    }

    fn render_outline(&mut self, theme: &Theme, mode: EditorMode, host: PanelHost, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let docked = host == PanelHost::Sidebar;
        let column = host == PanelHost::Column;
        let row_style = OutlineRowStyle::new(docked);
        self.outline_ui.panel_bounds.set(None);
        let document = self.document()?;
        let document_id = document.read(cx).status().document_id.clone();
        let editable = !document.read(cx).editing_locked();
        if self.outline_ui.document_id.as_ref() != Some(&document_id) {
            self.outline_ui.document_id = Some(document_id);
            self.outline_ui.selected = 0;
            self.outline_ui.selected_key = None;
            self.outline_ui.selected_revision = 0;
            self.outline_ui.panel_drag = None;
            self.outline_ui.section_drag = None;
            self.outline_ui.auto_scroll = None;
            self.outline_ui.menu = None;
            self.outline_ui.showing = false;
            self.outline_ui.visibility.reset();
            self.outline_ui.exit_snapshot = None;
            self.outline_ui.pending_projection = None;
            self.outline_ui.projection_motion = None;
            self.outline_ui.active_target = None;
            self.outline_ui.active_motion = None;
            self.outline_ui.follow_motion = None;
            self.outline_ui.row_hovers.clear();
            // 分组后每组保留自己的大纲滚动，不能换成按文档记录的那一份。
            if self.groups.is_none() { self.outline_scroll = self.tab()?.outline_scroll.clone(); }
        }
        let settings = cx.global::<Settings>().clone();
        let area = match host {
            PanelHost::Sidebar => self.outline_ui.sidebar_bounds.get()?,
            PanelHost::Column => self.outline_ui.column_bounds.get()?,
            PanelHost::Floating => self.outline_ui.bounds.get()?,
        };
        let width = f32::from(area.size.width);
        let can_show = width > 0.0;
        let visible = self.outline_visible(cx) && can_show;
        let reduced = self.explorer.reduce_motion;
        if visible != self.outline_ui.showing {
            self.outline_ui.exit_snapshot = if !visible && can_show { Some(document.read(cx).outline_snapshot()) } else { None };
            self.outline_ui.showing = visible;
            if !can_show { self.outline_ui.visibility.reset(); }
            else if docked && settings.document_navigation_layout == DocumentNavigationLayout::LeftTabs {
                // 标签容器负责双向入场，大纲自身只保留分区和浮层的显隐动效。
                self.outline_ui.visibility = ScalarMotion::settled(visible);
            }
            else { self.outline_ui.visibility.set(visible, reduced, Duration::from_millis(160)); }
            if !visible {
                if self.outline_ui.focus.contains_focused(window, cx) && !window.has_active_prompt() {
                    window.focus(&document.focus_handle(cx), cx);
                }
                self.outline_ui.panel_drag = None; self.outline_ui.section_drag = None;
                self.outline_ui.auto_scroll = None; self.outline_ui.menu = None;
                self.outline_ui.pending_projection = None; self.outline_ui.projection_motion = None; self.outline_ui.active_motion = None;
                self.outline_ui.follow_motion = None;
                self.outline_ui.row_hovers.clear();
            }
        }
        if !can_show { self.outline_ui.visibility.reset(); self.outline_ui.exit_snapshot = None; }
        // 小窗过渡只绘制已有分页；结束后才恢复查询，避免把目录或大纲重载放进动画热路径。
        if !self.mini.active() {
            document.update(cx, |host, cx| {
                host.set_outline_enabled(visible, settings.outline_level, cx);
                if visible { host.follow_outline(cx); }
            });
        }
        if !visible && !self.outline_ui.visibility.running() {
            self.outline_ui.exit_snapshot = None;
            return None;
        }
        let snapshot = if visible { document.read(cx).outline_snapshot() } else { self.outline_ui.exit_snapshot.clone()? };
        if let Some(before) = self.outline_ui.pending_projection.take() {
            if snapshot.pending && before.revision == snapshot.revision {
                self.outline_ui.pending_projection = Some(before);
            } else if before.revision == snapshot.revision && before.generation != snapshot.view_generation && snapshot.error.is_none() {
                self.outline_ui.projection_motion = Some(ProjectionMotion { before, started: Instant::now(),
                    duration: Duration::from_millis(if reduced { 90 } else { 180 }) });
            }
        }
        if self.outline_ui.projection_motion.as_ref().is_some_and(|animation| !animation.running() || animation.before.revision != snapshot.revision) {
            self.outline_ui.projection_motion = None;
        }
        if visible && self.outline_ui.active_target != snapshot.active_byte {
            self.outline_ui.active_motion = Some(ActiveMotion::new(self.outline_ui.active_target, snapshot.active_byte,
                self.outline_ui.active_motion.as_ref(), reduced));
            self.outline_ui.active_target = snapshot.active_byte;
        }
        if self.outline_ui.active_motion.as_ref().is_some_and(|animation| !animation.running()) { self.outline_ui.active_motion = None; }
        self.outline_ui.row_hovers.retain(|entry| entry.motion.running() || entry.motion.value() > 0.001);
        if self.outline_ui.visibility.running() || self.outline_ui.projection_motion.is_some() || self.outline_ui.active_motion.is_some()
            || self.outline_ui.row_hovers.iter().any(|entry| entry.motion.running()) {
            window.request_animation_frame();
        }
        if self.outline_ui.selected_revision != snapshot.revision {
            if let Some(index) = self.outline_ui.selected_key.as_ref().and_then(|key| snapshot.position(key)) {
                self.outline_ui.selected = index;
            }
            self.outline_ui.selected_revision = snapshot.revision;
        }
        self.outline_ui.selected = self.outline_ui.selected.min(snapshot.count.saturating_sub(1));
        if let Some(row) = snapshot.row(self.outline_ui.selected) { self.outline_ui.selected_key = Some(row.key()); }
        let scroll = self.outline_scroll.0.borrow().base_handle.clone();
        let count = snapshot.count + usize::from(!snapshot.complete && snapshot.count > 0);
        let area_height = f32::from(area.size.height);
        let notice_height = if snapshot.error.is_some() || snapshot.incomplete { 40.0 } else { 0.0 };
        let header_height = if docked { 0.0 } else if column { 44.0 } else { 54.0 };
        let top_padding = if count == 0 { row_style.list_top_padding() } else { 0.0 };
        let bottom_padding = if docked { 6.0 } else if count == 0 { OUTLINE_PADDING } else { OUTLINE_PADDING - 8.0 };
        let border_height = if docked || column { 0.0 } else { 2.0 };
        let chrome_height = header_height + top_padding + bottom_padding + notice_height + border_height;
        let floating = (host == PanelHost::Floating).then(|| {
            let saved = SavedOutlinePosition::load(area, window, cx);
            let drag = match self.outline_ui.panel_drag {
                Some(PanelDrag::Move { current, moved: true, .. }) => Some(current),
                _ => None,
            };
            let default_right = if mode == EditorMode::Split { (width * 0.035).clamp(32.0, 160.0) } else { OutlineLayout::RIGHT_INSET };
            let width = self.outline_ui.floating_width(width, &settings);
            let (inset, requested_top) = panel_position(area, saved.as_ref(), drag, default_right, width);
            let min_rows_height = (count.min(2) as f32 * row_style.height).max(24.0);
            self.outline_ui.min_panel_height = chrome_height + min_rows_height;
            let (top, max_height) = panel_vertical_space(
                area, self.status_ui.controls_bounds(), inset, width, requested_top, self.outline_ui.min_panel_height,
            );
            FloatingPanel { inset, top, width, max_height }
        });
        if floating.is_some_and(|panel| panel.max_height <= border_height) { return None; }
        let max_list_height = (floating.map_or(area_height, |panel| panel.max_height) - chrome_height).max(0.0);
        let min_list_height = max_list_height.min(24.0);
        let target_list_height = if floating.is_none() { max_list_height } else { (count as f32 * row_style.height).clamp(min_list_height, max_list_height) };
        let animation = self.outline_ui.projection_motion.clone();
        let progress = animation.as_ref().map_or(1.0, ProjectionMotion::progress);
        let list_height = if floating.is_none() { target_list_height } else { animation.as_ref().map_or(target_list_height, |animation|
            (animation.before.list_height + (target_list_height - animation.before.list_height) * progress).clamp(min_list_height, max_list_height))
        };
        self.outline_ui.list_height = list_height;
        let trailing_rows = if snapshot.complete { row_style.trailing_rows(count, list_height) } else { 0 };
        let scroll_count = count.saturating_add(trailing_rows);
        if visible {
            let (restore, follow) = document.update(cx, |host, _| (host.take_outline_scroll(), host.take_outline_follow_scroll()));
            let can_animate = !reduced && window.is_window_active() && !self.mini.active() && animation.is_none()
                && self.outline_ui.panel_drag.is_none() && self.outline_ui.section_drag.is_none();
            let mut follow_motion = self.outline_ui.follow_motion.take().filter(|motion| {
                motion.revision == snapshot.revision && motion.generation == snapshot.view_generation && motion.row < count
            });
            if let Some(index) = restore {
                follow_motion = None;
                self.outline_scroll.scroll_to_item_strict(index, ScrollStrategy::Top);
            }
            // 按住标题时列表不跟随滚动：激活另一组会更新当前章节，行若移开这次点击就会落空。
            if let Some(index) = follow.filter(|_| self.outline_ui.section_drag.is_none()) {
                let interrupted = follow_motion.is_some_and(|motion| motion.row != index);
                if interrupted { follow_motion = None; }
                let scroll_y = f32::from(scroll.offset().y);
                if follow_motion.is_none() && (restore.is_some() || row_style.follow_needs_center(index, scroll_y, list_height)) {
                    // 沿用搜索的居中规则，对已缓存的区域用短时滚动过渡。
                    follow_motion = (can_animate && restore.is_none()).then(|| {
                        FollowScrollMotion::new(index, scroll_y, row_style, scroll_count, list_height, &snapshot)
                    }).flatten();
                    if follow_motion.is_none() { self.outline_scroll.scroll_to_item_strict(index, ScrollStrategy::Center); }
                }
            }
            if let Some(motion) = follow_motion {
                let target = row_style.center_offset(motion.row, scroll_count, list_height);
                if !can_animate || (target - motion.to).abs() > 0.5 {
                    self.outline_scroll.scroll_to_item_strict(motion.row, ScrollStrategy::Center);
                } else {
                    let elapsed = motion.started.elapsed();
                    scroll.set_offset(gpui::point(scroll.offset().x, px(motion.offset_at(elapsed))));
                    if elapsed < FOLLOW_SCROLL_DURATION {
                        self.outline_ui.follow_motion = Some(motion);
                        window.request_animation_frame();
                    }
                }
            }
        }
        let scroll_y = f32::from(scroll.offset().y);
        let top_index = row_style.first_visible_row(scroll_y);
        let load_pages = visible && !self.mini.active() && snapshot.count > 0;
        if load_pages {
            let visible_rows = (list_height / row_style.height).ceil() as usize + 2;
            document.update(cx, |host, cx| host.request_outline_page(top_index, visible_rows, cx));
        }
        let visibility = self.outline_ui.visibility.value() * self.mini.shell_frame().map_or(1.0, |frame| frame.visibility);
        let active = snapshot.active_byte;
        let active_motion = self.outline_ui.active_motion.clone();
        let revision = snapshot.revision;
        let focused = self.outline_ui.focus.is_focused(window);
        if !focused { self.outline_ui.keyboard_focus_visible = true; }
        let selected = (!docked && focused && self.outline_ui.keyboard_focus_visible).then_some(self.outline_ui.selected);
        let drag_visual = self.outline_ui.section_drag.as_ref().filter(|d|d.moving).map(|d| (d.source.position,d.target.as_ref().map(|h|h.position),d.placement,d.valid));
        let row_hovers = Rc::new(self.outline_ui.row_hovers.iter().map(|entry| (entry.key.clone(), entry.motion.value())).collect::<Vec<_>>());
        let page = snapshot.clone();
        let theme = theme.clone();
        let rows: AnyElement = if count == 0 {
            let text: String = if snapshot.error.is_some() { ToolbarLocale::current(cx).app_text("outline.unavailable").into() } else if snapshot.pending && !snapshot.complete { ToolbarLocale::current(cx).app_text("outline.loading").into() } else if snapshot.incomplete { ToolbarLocale::current(cx).app_text("outline.incomplete").into() } else { ToolbarLocale::current(cx).app_text("outline.empty").into() };
            div().w_full().h(px(list_height)).px(px(row_style.padding)).text_size(px(13.0)).text_color(theme.muted).child(text).into_any_element()
        } else {
            let ghosts: Vec<AnyElement> = animation.as_ref().map(|animation| {
                let end = top_index.saturating_add(((list_height / row_style.height).ceil() as usize + 3).min(MAX_ANIMATED_ROWS)).min(snapshot.count);
                let start = top_index.saturating_sub(1).min(end);
                if (start..end).any(|index| snapshot.row(index).is_none()) { return Vec::new(); }
                let keys: Vec<String> = (start..end).filter_map(|index| snapshot.row(index)).map(Heading::key).collect();
                animation.before.rows.iter().filter(|row| !keys.contains(&row.key)).filter_map(|row| {
                    let y = row.position as f32 * row_style.height + row_style.list_top_padding()
                        + row_style.row_top() + animation.before.offset_y - 3.0 * progress;
                    (y > -row_style.height && y < list_height).then(|| div().absolute().left_0().right_0().top(px(y))
                        .opacity(1.0 - progress).child(fading_outline_row(row, row_style, &theme)).into_any_element())
                }).collect()
            }).unwrap_or_default();
            let list = uniform_list("outline", scroll_count, {
                let theme = theme.clone();
                let animation = animation.clone();
                let active_motion = active_motion.clone();
                cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                    range.map(|index| {
                        if index >= count { return div().w_full().h(px(row_style.height)).into_any_element(); }
                        let Some(heading) = page.row(index).cloned() else {
                            return div().w_full().h(px(row_style.height)).text_color(theme.muted).child(ToolbarLocale::current(cx).app_text("outline.loadingRow")).into_any_element();
                        };
                        let active = active == Some(heading.byte);
                        let active_weight = active_motion.as_ref().map_or(if active { 1.0 } else { 0.0 }, |animation| animation.weight(heading.byte));
                        let key = heading.key();
                        let old = animation.as_ref().and_then(|animation| animation.before.rows.iter().find(|row| row.key == key));
                        let (offset, opacity) = if let Some(animation) = &animation {
                            if let Some(old) = old {
                                let delta = (old.position as f32 - index as f32) * row_style.height + animation.before.offset_y - scroll_y;
                                (delta.clamp(-list_height, list_height) * (1.0 - progress), 1.0)
                            } else { (-3.0 * (1.0 - progress), progress) }
                        } else { (0.0, 1.0) };
                        let hover = row_hovers.iter().find(|(hovered,_)| hovered == &key).map_or(0.0, |(_, value)| *value);
                        let idle_color = if docked { theme.fg } else { motion::color(theme.muted, theme.accent_strong, hover) };
                        let color = motion::color(idle_color, theme.accent_strong, active_weight);
                        let title = if heading.text.is_empty() { ToolbarLocale::current(cx).app_text("outline.emptyHeading").to_string() } else { heading.text.clone() };
                        let title_hint = ToolbarLocale::current(cx).app_format("outline.headingLine", &[("title", &title), ("line", &heading.line.to_string())]);
                        let fold_heading = heading.clone(); let goto_heading = heading.clone(); let menu_heading = heading.clone();
                        let drag_heading = heading.clone();
                        let hover_key = key.clone();
                        let drop = drag_visual.filter(|(_, target, _, _)| *target == Some(index));
                        let toggle = if !row_style.can_fold(heading.level) {
                            None
                        } else if heading.has_children {
                            let target = if heading.collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 };
                            let angle = old.map_or(target, |old| {
                                let from = if old.collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 };
                                let arrow_progress = animation.as_ref().map_or(1.0, |animation| {
                                    let duration = if animation.duration <= Duration::from_millis(90) { 90.0 } else { 150.0 };
                                    motion::ease((animation.started.elapsed().as_secs_f32() * 1000.0 / duration).min(1.0))
                                });
                                from + (target - from) * arrow_progress
                            });
                            Some(row_style.chevron_slot().id((if heading.collapsed { "outline-fold-collapsed" } else { "outline-fold-expanded" }, index))
                                .cursor_pointer().tooltip(tooltip(if heading.collapsed { ToolbarLocale::current(cx).app_text("outline.expandHeading") } else { ToolbarLocale::current(cx).app_text("outline.collapseHeading") }))
                                .child(row_style.chevron(angle, color, &theme))
                                .on_mouse_down(MouseButton::Left, cx.listener(|workspace, _, _, cx| { workspace.outline_ui.keyboard_focus_visible = false; cx.stop_propagation(); cx.notify(); }))
                                .on_click(cx.listener(move |workspace, _, _, cx| { cx.stop_propagation(); workspace.toggle_outline_heading(&fold_heading, cx); }))
                                .into_any_element())
                        } else { Some(row_style.chevron_slot().into_any_element()) };
                        let row = row_style.row(heading.level).id(("outline-row", index)).relative()
                            .top(px(row_style.row_top() + offset))
                            .when(editable, |row| row.cursor(outline_drag_cursor(false)))
                            .when(!editable, |row| row.cursor_pointer())
                            .text_color(color).opacity(opacity)
                            .when(active_weight > 0.0, |el| el.bg(theme.accent.opacity(0.07 * active_weight)))
                            .when(docked && !active && drop.is_none(), |el| el.hover(|style| style.bg(gpui::rgba(TREE_ROW_HOVER))))
                            .when(active, |el| el.font_weight(FontWeight::SEMIBOLD))
                            .when(selected == Some(index), |el| el.border_1().border_color(theme.accent))
                            .when(drag_visual.is_some_and(|(source,_,_,_)| source == index), |el| el.opacity(0.38))
                            .when(drop.is_some_and(|(_,_,_,valid)| !valid), |el| el.bg(theme.callout_caution.opacity(0.12)).border_1().border_color(theme.callout_caution))
                            .when(drop.is_some_and(|(_,_,place,valid)| valid && matches!(place,crate::text_document::markdown_session::OutlinePlacement::Inside)), |el| el.bg(theme.accent.opacity(0.15)).border_1().border_color(theme.accent))
                            .children(toggle).children(row_style.row_icon(heading.level, &theme))
                            .child(row_style.label(title)
                                .id(("outline-title", index)).tooltip(tooltip(title_hint)))
                            .when(!docked, |el| el.on_hover(cx.listener(move |workspace, hovered: &bool, _, cx| workspace.set_outline_row_hover(hover_key.clone(), *hovered, cx))))
                            .on_click(cx.listener(move |workspace, _, _, cx| {
                                if !workspace.outline_ui.showing { return; }
                                if workspace.outline_ui.suppress_click { workspace.outline_ui.suppress_click=false; return; }
                                workspace.outline_ui.selected = index;
                                if let Some(doc) = workspace.document() { doc.update(cx, |host, cx| host.navigate_outline_entry(&goto_heading, revision, cx)); }
                            }))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |workspace, event: &gpui::MouseDownEvent, window, cx| {
                                if !workspace.outline_ui.showing { return; }
                                workspace.outline_ui.follow_motion = None;
                                workspace.outline_ui.keyboard_focus_visible = false;
                                window.focus(&workspace.outline_ui.focus, cx);
                                if workspace.document().is_none_or(|doc| {
                                    let host = doc.read(cx);
                                    host.editing_locked() || host.status().revision != revision
                                }) { return; }
                                workspace.outline_ui.drag_generation += 1;
                                workspace.outline_ui.section_drag = Some(SectionDrag { start:event.position, pointer:event.position, source:drag_heading.clone(), target:None,
                                    placement:crate::text_document::markdown_session::OutlinePlacement::Before, revision, moving:false, valid:false, generation:workspace.outline_ui.drag_generation });
                            }))
                            .on_mouse_down(MouseButton::Right, cx.listener(move |workspace, event: &gpui::MouseDownEvent, _, cx| {
                                if !workspace.outline_ui.showing { return; }
                                workspace.outline_ui.follow_motion = None;
                                workspace.outline_ui.keyboard_focus_visible = false;
                                cx.stop_propagation(); workspace.outline_ui.menu = Some(OutlineMenu { position: event.position, heading: Some(menu_heading.clone()), revision }); cx.notify();
                            }));
                        let before_line = if docked { 0.0 } else { -5.0 };
                        let after_line = if docked { row_style.height - 2.0 } else { row_style.content_height + 3.0 };
                        div().relative().w_full().h(px(row_style.height)).child(row)
                            .when(drop.is_some_and(|(_,_,place,valid)| valid && matches!(place,crate::text_document::markdown_session::OutlinePlacement::Before)), |el|
                                el.child(div().absolute().left(px(3.0)).right(px(3.0)).top(px(offset + before_line)).h(px(2.0)).rounded_full().bg(theme.accent)))
                            .when(drop.is_some_and(|(_,_,place,valid)| valid && matches!(place,crate::text_document::markdown_session::OutlinePlacement::After)), |el|
                                el.child(div().absolute().left(px(3.0)).right(px(3.0)).top(px(offset + after_line)).h(px(2.0)).rounded_full().bg(theme.accent)))
                            .into_any_element()
                    }).collect()
                })
            }).track_scroll(&self.outline_scroll).w_full().h_full().pt(px(row_style.list_top_padding()))
                .on_scroll_wheel(cx.listener(|workspace, _, _, cx| {
                    workspace.outline_ui.follow_motion = None;
                    cx.notify();
                }));
            let workspace = cx.weak_entity();
            div().w_full().h(px(list_height)).min_h_0().px(px(row_style.padding))
                .when(load_pages, |el| el.on_children_prepainted(move |_, window, _| {
                    // UniformList 在预绘制才应用延迟滚动；下一帧按实际可见位置取页。
                    if row_style.first_visible_row(f32::from(scroll.offset().y)) != top_index {
                        let workspace = workspace.clone();
                        window.on_next_frame(move |_, cx| { let _ = workspace.update(cx, |_, cx| cx.notify()); });
                    }
                }))
                .child(div().relative().size_full().overflow_hidden().child(list).children(ghosts)).into_any_element()
        };
        let header = (!docked).then(|| {
            let locale = ToolbarLocale::current(cx);
            let title = locale.app_text("outline.title");
            let mut actions = div().flex().flex_none().items_center().gap(px(2.0));
            if snapshot.has_expandable {
                actions = actions
                    .child(outline_header_button("outline-expand-all", IconName::ChevronsUpDown, locale.app_text("outline.expandAll"), &theme)
                        .on_click(cx.listener(|workspace, _, _, cx| { cx.stop_propagation(); workspace.set_outline_level_animated(6, cx); })))
                    .child(outline_header_button("outline-collapse-all", IconName::ChevronsDownUp, locale.app_text("outline.collapseAll"), &theme)
                        .on_click(cx.listener(|workspace, _, _, cx| { cx.stop_propagation(); workspace.collapse_outline_animated(cx); })));
            }
            let actions = actions.child(outline_header_button("outline-hide", IconName::Close, locale.app_text("outline.hide"), &theme)
                .on_click(cx.listener(|workspace, _, _, cx| { cx.stop_propagation(); workspace.set_outline_open(false, cx); })));
            div().h(px(header_height)).flex_none().pl(px(14.0)).pr(px(8.0)).flex().items_center().justify_between().gap(px(4.0))
                .when(!column, |el| el.cursor(outline_drag_cursor(false)))
                .child(div().id("outline-document-title").min_w_0().truncate().text_size(px(14.0))
                    .font_weight(FontWeight::EXTRA_BOLD).text_color(theme.heading).tooltip(tooltip(title)).child(title))
                .child(actions)
                .when(!column, |el| el.on_mouse_down(MouseButton::Left, cx.listener(move |workspace, event: &gpui::MouseDownEvent, window, cx| {
                    if !workspace.outline_ui.showing { return; }
                    let (Some(card), Some(area)) = (workspace.outline_ui.panel_bounds.get(), workspace.outline_ui.bounds.get()) else { return; };
                    workspace.outline_ui.keyboard_focus_visible = false;
                    cx.stop_propagation(); window.focus(&workspace.outline_ui.focus, cx);
                    let offset = card.origin - area.origin;
                    let origin = (f32::from(offset.x), f32::from(offset.y));
                    workspace.outline_ui.follow_motion = None;
                    workspace.outline_ui.panel_drag = Some(PanelDrag::Move { start: event.position, origin, current: origin, moved: false });
                    cx.notify();
                })))
        });
        let notice = if let Some(error) = snapshot.error.clone() {
            Some(div().flex_none().px(px(14.0)).pb(px(6.0)).text_size(px(11.0)).text_color(theme.callout_caution)
                .child(error).child(div().id("outline-retry").cursor_pointer().text_color(theme.accent_strong).child(ToolbarLocale::current(cx).app_text("outline.retry"))
                    .on_click(cx.listener(|workspace, _, _, cx| { if let Some(doc) = workspace.document() { doc.update(cx, |host, cx| host.retry_outline(cx)); } }))))
        } else { snapshot.incomplete.then(|| div().flex_none().px(px(14.0)).pb(px(6.0)).text_size(px(11.0)).text_color(theme.muted).child(ToolbarLocale::current(cx).app_text("outline.partial"))) };
        let shadows = vec![
            gpui::BoxShadow { inset: false, color: gpui::rgba(if theme.dark { 0x00000033 } else { 0x16202c0f }).into(),
                offset: gpui::point(px(0.0), px(0.0)), blur_radius: px(24.0), spread_radius: px(0.0) },
            gpui::BoxShadow { inset: false, color: gpui::rgba(if theme.dark { 0x00000029 } else { 0x16202c0d }).into(),
                offset: gpui::point(px(0.0), px(6.0)), blur_radius: px(16.0), spread_radius: px(0.0) },
        ];
        let card = div().id("outline-card").key_context("Outline").relative().w_full()
            .opacity(visibility)
            .when(docked, |el| el.h_full().pt(px(top_padding)).overflow_hidden().bg(theme.rail_bg))
            .when(column, |el| el.h_full().flex().flex_col().overflow_hidden().bg(theme.surface).border_r_1().border_color(theme.border.opacity(0.82)))
            .when_some(floating, |el, panel| el.flex().flex_col().max_h(px(panel.max_height)).overflow_hidden()
                .rounded(px(8.0)).bg(motion::color(theme.surface, theme.app_bg, 0.04)).border_1().border_color(theme.border.opacity(0.82)).shadow(shadows))
            .occlude().track_focus(&self.outline_ui.focus).tab_index(0)
            .on_mouse_move(cx.listener(|workspace, event: &gpui::MouseMoveEvent, _, cx| workspace.outline_mouse_move(event, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(move |workspace, event: &gpui::MouseDownEvent, _, cx| { if !workspace.outline_ui.showing { return; } workspace.outline_ui.follow_motion = None; workspace.outline_ui.keyboard_focus_visible = false; cx.stop_propagation(); workspace.outline_ui.menu = Some(OutlineMenu { position: event.position, heading: None, revision }); cx.notify(); }))
            .on_key_down(cx.listener(|workspace, event: &gpui::KeyDownEvent, _, cx| workspace.outline_key(event, cx)))
            .children(header).children(notice).child(rows).pb(px(bottom_padding));
        let panel_bounds = self.outline_ui.panel_bounds.clone();
        let card = card.when(column && visible, |card| {
            card.child(self.outline_width_handle(PanelInset::Left(0.0), width, &theme, cx))
        });
        let Some(FloatingPanel { inset, top, width: panel_width, .. }) = floating else {
            return Some(div().size_full().on_children_prepainted(move |bounds, _, _| panel_bounds.set(bounds.first().copied()))
                .child(card).into_any_element());
        };
        let top = if reduced { top } else { top - (1.0 - visibility) * 4.0 };
        let panel = div().absolute().top(px(top)).w(px(panel_width))
            .on_children_prepainted(move |bounds, _, _| panel_bounds.set(bounds.first().copied()));
        let panel = match inset { PanelInset::Left(x) => panel.left(px(x)), PanelInset::Right(x) => panel.right(px(x)) };
        let holding = matches!(self.outline_ui.panel_drag, Some(PanelDrag::Move { .. })) || drag_visual.is_some();
        let card = card.when(visible && !self.mini.active() && panel_width > 0.0, |card| {
            card.child(self.outline_width_handle(inset, panel_width, &theme, cx))
        });
        Some(panel.child(card).when(holding, |el| el.child(
            gpui::canvas(|_, _, _| (), |_, _, window, _| window.set_window_cursor_style(outline_drag_cursor(true)))
                .absolute().size_0()
        )).into_any_element())
    }

    fn outline_width_handle(&self, anchor: PanelInset, width: f32, theme: &Theme, cx: &Context<Self>) -> impl IntoElement {
        let resizing = matches!(self.outline_ui.panel_drag, Some(PanelDrag::Resize { .. }));
        let edge = theme.accent.opacity(0.36);
        let grip = if resizing { edge } else { theme.border };
        let handle = div().id("outline-width-resizer").absolute().top(px(4.0)).bottom(px(4.0)).w(px(8.0))
            .cursor_col_resize().flex().items_center().justify_center().group("outline-resizer").occlude()
            .child(div().w(px(2.0)).h(px(24.0)).rounded(px(1.0)).bg(grip)
                .group_hover("outline-resizer", move |style| style.bg(edge)))
            .on_mouse_down(MouseButton::Left, cx.listener(move |workspace, event: &gpui::MouseDownEvent, window, cx| {
                workspace.outline_ui.follow_motion = None;
                workspace.outline_ui.keyboard_focus_visible = false;
                window.focus(&workspace.outline_ui.focus, cx);
                workspace.outline_ui.panel_drag = Some(PanelDrag::Resize {
                    start_x: event.position.x, start_width: width, width, anchor,
                });
                cx.stop_propagation();
                cx.notify();
            }));
        let handle = match anchor { PanelInset::Left(_) => handle.right_0(), PanelInset::Right(_) => handle.left_0() };
        let workspace = cx.entity().downgrade();
        // 在按下前就注册当前帧的捕获监听，拖离卡片或快速松手时仍能交接。
        handle.child(gpui::canvas(|_, _, _| (), move |_, _, window, _| {
            if resizing { window.set_window_cursor_style(gpui::CursorStyle::ResizeLeftRight); }
            let moving = workspace.clone();
            window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _, cx| {
                if phase != gpui::DispatchPhase::Capture { return; }
                if let Some(workspace) = moving.upgrade()
                    && matches!(workspace.read(cx).outline_ui.panel_drag, Some(PanelDrag::Resize { .. }))
                {
                    workspace.update(cx, |workspace, cx| {
                        if event.pressed_button == Some(MouseButton::Left) {
                            if workspace.resize_outline_width(event.position.x) { cx.notify(); }
                        } else {
                            workspace.cancel_outline_drag(cx);
                        }
                    });
                    cx.stop_propagation();
                }
            });
            let released = workspace.clone();
            window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, _, cx| {
                if phase != gpui::DispatchPhase::Capture || event.button != MouseButton::Left { return; }
                if let Some(workspace) = released.upgrade()
                    && matches!(workspace.read(cx).outline_ui.panel_drag, Some(PanelDrag::Resize { .. }))
                {
                    workspace.update(cx, |workspace, cx| {
                        workspace.resize_outline_width(event.position.x);
                        if let Some(PanelDrag::Resize { start_width, width, .. }) = workspace.outline_ui.panel_drag.take()
                            && width != start_width && width >= OUTLINE_MIN_WIDTH
                        {
                            Settings::set(cx, "outlinePanelWidth", serde_json::json!(width));
                        }
                        cx.notify();
                    });
                    cx.stop_propagation();
                }
            });
        }).absolute().size_0())
    }

    fn resize_outline_width(&mut self, x: gpui::Pixels) -> bool {
        let Some(PanelDrag::Resize { start_x, start_width, width, anchor }) = &mut self.outline_ui.panel_drag else { return false; };
        let Some(area) = self.outline_ui.bounds.get() else { return false; };
        let dx = f32::from(x - *start_x);
        let (offset, delta) = match *anchor { PanelInset::Left(left) => (left, dx), PanelInset::Right(right) => (right, -dx) };
        // 左栏与正文此消彼长，上限按两者合计宽度算，避免拖动中上限跟着变化而来回跳。
        let column = self.outline_ui.column_bounds.get().map_or(0.0, |bounds| f32::from(bounds.size.width));
        let max = (f32::from(area.size.width) + column - offset - OUTLINE_EDGE_GAP).clamp(0.0, OUTLINE_MAX_WIDTH);
        let next = (*start_width + delta).clamp(OUTLINE_MIN_WIDTH.min(max), max);
        if next == *width { return false; }
        *width = next;
        true
    }

    fn outline_key(&mut self, event: &gpui::KeyDownEvent, cx: &mut Context<Self>) {
        self.outline_ui.follow_motion = None;
        if event.keystroke.key == "escape" { self.outline_ui.panel_drag = None; self.outline_ui.section_drag = None; self.outline_ui.auto_scroll = None; self.outline_ui.menu = None; cx.notify(); return; }
        if !self.outline_ui.showing { return; }
        let Some(doc) = self.document() else { return; };
        let state = doc.read(cx).outline_snapshot();
        match event.keystroke.key.as_str() {
            "up" => self.outline_ui.selected = self.outline_ui.selected.saturating_sub(1),
            "down" => self.outline_ui.selected = (self.outline_ui.selected + 1).min(state.count.saturating_sub(1)),
            "enter" => { if let Some(row) = state.row(self.outline_ui.selected) { let row=row.clone(); doc.update(cx, |host,cx|host.navigate_outline_entry(&row,state.revision,cx)); } },
            "left" | "right" | "space" => {
                if let Some(row) = state.row(self.outline_ui.selected) {
                    if !OutlineRowStyle::current(cx).can_fold(row.level) { return; }
                    if row.has_children && (event.keystroke.key == "space" || row.collapsed == (event.keystroke.key == "right")) {
                        self.toggle_outline_heading(&row.clone(), cx);
                    }
                }
            }
            _ => return,
        }
        self.outline_ui.keyboard_focus_visible = true;
        self.outline_scroll.scroll_to_item(self.outline_ui.selected, ScrollStrategy::Top);
        cx.stop_propagation(); cx.notify();
    }
    pub(super) fn outline_mouse_move(&mut self, event: &gpui::MouseMoveEvent, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            if self.outline_ui.panel_drag.is_some() || self.outline_ui.section_drag.is_some() {
                self.cancel_outline_drag(cx);
            }
            return;
        }
        if let Some(PanelDrag::Move { start, origin, current, moved }) = &mut self.outline_ui.panel_drag {
            let dx = f32::from(event.position.x - start.x); let dy = f32::from(event.position.y - start.y);
            if !*moved && dx.hypot(dy) < 5.0 { return; }
            *moved = true; *current = (origin.0 + dx, origin.1 + dy); cx.notify(); return;
        }
        let Some(drag) = self.outline_ui.section_drag.as_mut() else { return; };
        let dx=f32::from(event.position.x-drag.start.x); let dy=f32::from(event.position.y-drag.start.y);
        if !drag.moving && dx.hypot(dy)<5.0 { return; }
        drag.moving=true; drag.pointer=event.position;
        let source=drag.source.clone(); let revision=drag.revision; let previous=drag.target.as_ref().map(|h|h.position);
        let scroll=self.outline_scroll.0.borrow().base_handle.clone();
        let bounds=scroll.bounds(); let offset=scroll.offset();
        let row_style = OutlineRowStyle::current(cx);
        let local=f32::from(event.position.y-bounds.origin.y-offset.y);
        let row = (local - row_style.list_top_padding()).max(0.0) / row_style.height;
        let index=if bounds.contains(&event.position) && local>=0.0 { Some(row.floor() as usize) } else {None};
        let target=self.document().and_then(|doc| { let state=doc.read(cx).outline_snapshot(); if state.revision==revision {index.and_then(|i|state.row(i).cloned())} else {None} });
        let fraction=row.fract();
        let placement=if fraction<0.3 {crate::text_document::markdown_session::OutlinePlacement::Before}
            else if fraction>0.7 {crate::text_document::markdown_session::OutlinePlacement::After}
            else {crate::text_document::markdown_session::OutlinePlacement::Inside};
        let valid=target.as_ref().is_some_and(|target| !(source.byte<=target.byte && target.byte<source.to_byte) && !(matches!(placement,crate::text_document::markdown_session::OutlinePlacement::Inside) && target.level==6));
        let target_index=target.as_ref().map(|h|h.position);
        if let Some(drag)=self.outline_ui.section_drag.as_mut() {drag.target=target.clone();drag.placement=placement;drag.valid=valid;}
        if target_index != previous {
            self.outline_ui.drag_generation+=1; let generation=self.outline_ui.drag_generation;
            if let Some(drag)=self.outline_ui.section_drag.as_mut() {drag.generation=generation;}
            if let Some(heading)=target.filter(|h| h.has_children && h.collapsed && OutlineRowStyle::current(cx).can_fold(h.level)) {
                cx.spawn(async move |this,cx| {
                    cx.background_executor().timer(Duration::from_millis(500)).await;
                    let _=this.update(cx,|workspace,cx| {
                        if workspace.outline_ui.section_drag.as_ref().is_some_and(|drag|drag.moving && drag.generation==generation && drag.target.as_ref().is_some_and(|h|h.key()==heading.key())) {
                            workspace.toggle_outline_heading(&heading,cx);
                        }
                    });
                }).detach();
            }
        }
        let edge=36.0; let y=f32::from(event.position.y-bounds.origin.y); let height=f32::from(bounds.size.height);
        if bounds.contains(&event.position) && (y<edge || y>height-edge) && self.outline_ui.auto_scroll.is_none() {
            let task=cx.spawn(async move |this,cx| loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let keep=this.update(cx,|workspace,cx|workspace.outline_scroll_tick(cx)).unwrap_or(false);
                if !keep {let _=this.update(cx,|workspace,_|workspace.outline_ui.auto_scroll=None);break;}
            });
            self.outline_ui.auto_scroll=Some(task);
        }
        cx.notify();
    }
    fn outline_scroll_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(pointer)=self.outline_ui.section_drag.as_ref().filter(|drag|drag.moving).map(|drag|drag.pointer) else {return false;};
        let scroll=self.outline_scroll.0.borrow().base_handle.clone(); let bounds=scroll.bounds();
        if !bounds.contains(&pointer) {return false;}
        let y=f32::from(pointer.y-bounds.origin.y); let height=f32::from(bounds.size.height); let edge=36.0;
        let delta=if y<edge {-(edge-y)/edge*12.0} else if y>height-edge {(y-(height-edge))/edge*12.0} else {return false;};
        let old=scroll.offset(); let max=scroll.max_offset().y.max(px(0.0));
        let next=(old.y-px(delta)).clamp(-max,px(0.0));
        if f32::from(next-old.y).abs()<0.5 {return false;}
        scroll.set_offset(gpui::point(old.x,next));
        self.outline_mouse_move(&gpui::MouseMoveEvent {position:pointer,pressed_button:Some(MouseButton::Left),..Default::default()},cx);
        true
    }
    pub(super) fn outline_mouse_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.outline_ui.auto_scroll=None;
        if let Some(drag)=self.outline_ui.section_drag.take() {
            if drag.moving {
                self.outline_ui.suppress_click=true;
                let weak=cx.entity().downgrade();
                window.on_next_frame(move |_,cx| {let _=weak.update(cx,|workspace,_|workspace.outline_ui.suppress_click=false);});
                if let Some(target)=drag.target {
                    if drag.valid {if let Some(doc)=self.document() {doc.update(cx,|host,cx|host.move_outline_section(&drag.source,&target,drag.placement,drag.revision,cx));}}
                    else if target.byte != drag.source.byte {self.notice=Some(ToolbarLocale::current(cx).app_text("outline.moveBlocked").into());}
                }
                cx.notify();
            }
        }
        // 浮层遮挡工作区时，工作区先收到 mouse_up_out；调宽状态留给手柄保存。
        if let Some(PanelDrag::Move { current, moved, .. }) = self.outline_ui.panel_drag {
            self.outline_ui.panel_drag = None;
            if moved && let Some(area) = self.outline_ui.bounds.get() {
                let width = f32::from(area.size.width);
                let settings = cx.global::<Settings>();
                let panel_width = self.outline_ui.floating_width(width, settings);
                let left = clamp_panel_inset(current.0, width, panel_width);
                let (top, _) = panel_vertical_space(area, self.status_ui.controls_bounds(),
                    PanelInset::Left(left), panel_width, current.1, self.outline_ui.min_panel_height);
                SavedOutlinePosition { left, top, right: None }.save(width, panel_width, cx);
            }
            cx.notify();
        }
    }
    pub(super) fn cancel_outline_drag(&mut self, cx: &mut Context<Self>) {
        self.outline_ui.panel_drag = None;
        self.outline_ui.section_drag = None;
        self.outline_ui.auto_scroll = None;
        self.outline_ui.menu = None;
        cx.notify();
    }
    pub(super) fn outline_mouse_up_out(&mut self, event: &gpui::MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.outline_ui.panel_drag.is_some() {
            let size = window.viewport_size();
            if gpui::bounds(gpui::point(px(0.0), px(0.0)), size).contains(&event.position) {
                self.outline_mouse_up(window, cx);
            } else { self.cancel_outline_drag(cx); }
        } else if self.outline_ui.section_drag.is_some() {
            if self.outline_ui.panel_bounds.get().is_some_and(|card| card.contains(&event.position)) { self.outline_mouse_up(window, cx); }
            else { self.cancel_outline_drag(cx); }
        }
    }
    pub(super) fn reset_outline_position(&mut self, cx: &mut Context<Self>) {
        self.outline_ui.panel_drag = None;
        Settings::set(cx, "outlinePanelPosition", serde_json::json!({"positioned":false}));
    }
    pub(super) fn render_outline_drag_preview(&self, theme: &Theme) -> Option<AnyElement> {
        let drag=self.outline_ui.section_drag.as_ref().filter(|drag|drag.moving)?;
        let point=drag.pointer + gpui::point(px(12.0),px(12.0));
        Some(gpui::deferred(gpui::anchored().position(point).child(div().px(px(8.0)).py(px(4.0)).w(px(180.0))
            .rounded(px(4.0)).bg(theme.surface).border_1().border_color(theme.accent).shadow_lg()
            .overflow_hidden().whitespace_nowrap().text_color(theme.heading).child(drag.source.text.clone()))).with_priority(5).into_any_element())
    }
    pub(super) fn render_outline_menu(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.outline_ui.menu.as_ref()?; let heading = menu.heading.clone(); let revision = menu.revision;
        let mut items = Vec::new();
        if heading.is_some() { items.extend([("jump", ToolbarLocale::current(cx).app_text("outline.jump")), ("copy", ToolbarLocale::current(cx).app_text("outline.copy"))]); }
        if heading.as_ref().is_some_and(|h| h.has_children && OutlineRowStyle::current(cx).can_fold(h.level)) {
            items.push(("fold", ToolbarLocale::current(cx).app_text("outline.toggle")));
        }
        items.extend([("expand", ToolbarLocale::current(cx).app_text("outline.expandAll")), ("collapse", ToolbarLocale::current(cx).app_text("outline.collapseAll")), ("default", ToolbarLocale::current(cx).app_text("outline.defaultLevel"))]);
        let layout = cx.global::<Settings>().document_navigation_layout;
        if layout == DocumentNavigationLayout::RightOutline {
            items.push(("reset", ToolbarLocale::current(cx).app_text("outline.resetPosition")));
        }
        if !layout.outline_in_sidebar() && cx.global::<Settings>().outline_panel_width.is_some() {
            items.push(("reset-width", ToolbarLocale::current(cx).app_text("outline.resetWidth")));
        }
        items.push(("hide", ToolbarLocale::current(cx).app_text("outline.hide")));
        let mut panel = div().id("outline-context-menu").w(px(if ToolbarLocale::current(cx).is_chinese() { 190.0 } else { 280.0 })).py(px(5.0)).flex().flex_col().rounded(px(8.0))
            .bg(theme.surface).border_1().border_color(theme.border).shadow_lg().occlude()
            .on_mouse_down_out(cx.listener(|workspace, _, _, cx| { workspace.outline_ui.menu=None; cx.notify(); }));
        for (index, (action, label)) in items.into_iter().enumerate() {
            let heading=heading.clone();
            panel = panel.child(div().id(("outline-menu-item",index)).h(px(29.0)).px(px(14.0)).flex().flex_none().items_center().cursor_pointer()
                .text_size(px(13.0)).text_color(theme.fg).hover(|style|style.bg(theme.hover)).child(label)
                .on_click(cx.listener(move |workspace, _, _, cx| {
                    workspace.outline_ui.menu=None; cx.stop_propagation();
                    match action {
                        "copy" => if let Some(h)=&heading { cx.write_to_clipboard(gpui::ClipboardItem::new_string(h.text.clone())); },
                        "jump" => if let (Some(doc),Some(h))=(workspace.document(),&heading) { doc.update(cx,|host,cx|host.navigate_outline_entry(h,revision,cx)); },
                        "fold" => if let Some(h)=&heading { if h.has_children { workspace.toggle_outline_heading(h,cx); } },
                        "expand" => workspace.set_outline_level_animated(6, cx),
                        "collapse" => workspace.collapse_outline_animated(cx),
                        "default" => { let level = cx.global::<Settings>().outline_level; workspace.set_outline_level_animated(level,cx); },
                        "reset" => workspace.reset_outline_position(cx),
                        "reset-width" => Settings::set(cx, "outlinePanelWidth", serde_json::json!("auto")),
                        "hide" => workspace.set_outline_open(false, cx),
                        _ => {},
                    }
                    cx.notify();
                })));
        }
        Some(gpui::deferred(popup("outline-menu-enter",
            PopupAnchor::Bounds(gpui::Bounds::new(menu.position, gpui::size(px(0.0), px(0.0)))),
            PopupPlacement::BelowLeft, panel, self.explorer.reduce_motion)).with_priority(3).into_any_element())
    }
}
