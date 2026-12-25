//! 基础组件：在 GPUI 原语（div / svg）之上补齐 Web 版常用的界面元件。
//!
//! 在 GPUI 原语之上统一封装按钮、图标、提示、分段控件的尺寸、圆角、
//! 悬停 / 激活 / 禁用态与主题色，调用方只关心图标、文案与点击行为。组件都是无状态的构建函数，
//! 返回可继续链式设置的元素；颜色在构建时从全局主题读取，主题切换后随整窗重绘生效。

use super::icon_assets;
use crate::theme::Theme;
use gpui::{
    AnyView, App, AssetSource, Context, Div, ElementId, FontWeight, Hsla, IntoElement, ParentElement, Render,
    SharedString, Stateful, Styled, Svg, Window, div, prelude::*, px, svg,
};
use std::borrow::Cow;

/// 内置 Lucide 图标。新增 SVG 后同步维护 icon_assets.rs 的静态资源表。
/// 部分图标为 Roadmap 中即将使用的预留项。
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconName {
    Home,
    Archive,
    Grid,
    More,
    AlertTriangle,
    Download,
    Upload,
    Clock3,
    Lock,
    LockOpen,
    Save,
    Trash2,
    Smile,
    MessageSquare,
    PanelTopClose,
    TableOfContents,
    ChevronUp,
    AlignHorizontalSpaceAround,
    Heading1,
    Heading2,
    Heading3,
    Bold,
    Italic,
    Strikethrough,
    Underline,
    Highlighter,
    RemoveFormatting,
    CodeXml,
    Link,
    Quote,
    List,
    ListOrdered,
    SquareCheck,
    Braces,
    Table,
    Sigma,
    Minus,
    Search,
    BookOpenText,
    Columns,
    ListTree,
    Sun,
    Moon,
    FileText,
    FilePlus,
    Folder,
    Cloud,
    Monitor,
    FolderOpen,
    FolderPlus,
    ChevronsUp,
    ChevronsUpDown,
    ChevronsDownUp,
    RefreshCw,
    ChevronRight,
    ChevronDown,
    Plus,
    Close,
    ArrowUp,
    ArrowDown,
    CaseSensitive,
    Replace,
    ReplaceAll,
    Menu,
    PanelLeft,
    Focus,
    PictureInPicture2,
    Pin,
    PinOff,
    ArrowDownLeft,
    ZoomIn,
    ZoomOut,
    Copy,
    WrapText,
    Check,
    Pilcrow,
    Superscript,
    Subscript,
    Info,
    SquarePen,
    TextQuote,
    History,
    Settings2,
    Palette,
    FileImage,
    ChartColumn,
    SlidersHorizontal,
    Keyboard,
    Settings,
    RotateCcw,
    Github,
    CircleDot,
    ExternalLink,
    Star,
    StarFilled,
}

impl IconName {
    pub fn path(self) -> &'static str {
        match self {
            IconName::WrapText => "icons/wrap-text.svg",
            IconName::Download => "icons/download.svg",
            IconName::Upload => "icons/upload.svg",
            IconName::Clock3 => "icons/clock-3.svg",
            IconName::Lock => "icons/lock.svg",
            IconName::LockOpen => "icons/lock-open.svg",
            IconName::Archive => "icons/archive.svg",
            IconName::Grid => "icons/grid.svg",
            IconName::More => "icons/more.svg",
            IconName::Home => "icons/house.svg",
            IconName::AlertTriangle => "icons/alert-triangle.svg",
            IconName::Save => "icons/save.svg",
            IconName::Trash2 => "icons/trash-2.svg",
            IconName::Smile => "icons/smile.svg",
            IconName::Github => "icons/github.svg",
            IconName::CircleDot => "icons/circle-dot.svg",
            IconName::ExternalLink => "icons/external-link.svg",
            IconName::MessageSquare => "icons/message-square.svg",
            IconName::PanelTopClose => "icons/panel-top-close.svg",
            IconName::TableOfContents => "icons/table-of-contents.svg",
            IconName::ChevronUp => "icons/chevron-up.svg",
            IconName::AlignHorizontalSpaceAround => "icons/align-horizontal-space-around.svg",
            IconName::Heading1 => "icons/heading-1.svg",
            IconName::Heading2 => "icons/heading-2.svg",
            IconName::Heading3 => "icons/heading-3.svg",
            IconName::Bold => "icons/bold.svg",
            IconName::Italic => "icons/italic.svg",
            IconName::Strikethrough => "icons/strikethrough.svg",
            IconName::Underline => "icons/underline.svg",
            IconName::Highlighter => "icons/highlighter.svg",
            IconName::RemoveFormatting => "icons/remove-formatting.svg",
            IconName::CodeXml => "icons/code-xml.svg",
            IconName::Link => "icons/link.svg",
            IconName::Quote => "icons/quote.svg",
            IconName::List => "icons/list.svg",
            IconName::ListOrdered => "icons/list-ordered.svg",
            IconName::SquareCheck => "icons/square-check.svg",
            IconName::Braces => "icons/braces.svg",
            IconName::Table => "icons/table-2.svg",
            IconName::Sigma => "icons/sigma.svg",
            IconName::Minus => "icons/minus.svg",
            IconName::Search => "icons/search.svg",
            IconName::BookOpenText => "icons/book-open-text.svg",
            IconName::Columns => "icons/columns-2.svg",
            IconName::ListTree => "icons/list-tree.svg",
            IconName::Sun => "icons/sun.svg",
            IconName::Moon => "icons/moon.svg",
            IconName::FileText => "icons/file-text.svg",
            IconName::FilePlus => "icons/file-plus.svg",
            IconName::Folder => "icons/folder.svg",
            IconName::Cloud => "icons/cloud.svg",
            IconName::Monitor => "icons/monitor.svg",
            IconName::FolderOpen => "icons/folder-open.svg",
            IconName::FolderPlus => "icons/folder-plus.svg",
            IconName::ChevronsUp => "icons/chevrons-up.svg",
            IconName::ChevronsUpDown => "icons/chevrons-up-down.svg",
            IconName::ChevronsDownUp => "icons/chevrons-down-up.svg",
            IconName::RefreshCw => "icons/refresh-cw.svg",
            IconName::ChevronRight => "icons/chevron-right.svg",
            IconName::ChevronDown => "icons/chevron-down.svg",
            IconName::Plus => "icons/plus.svg",
            IconName::Close => "icons/x.svg",
            IconName::ArrowUp => "icons/arrow-up.svg",
            IconName::ArrowDown => "icons/arrow-down.svg",
            IconName::CaseSensitive => "icons/case-sensitive.svg",
            IconName::Replace => "icons/replace.svg",
            IconName::ReplaceAll => "icons/replace-all.svg",
            IconName::Menu => "icons/menu.svg",
            IconName::PanelLeft => "icons/panel-left.svg",
            IconName::Focus => "icons/focus.svg",
            IconName::PictureInPicture2 => "icons/picture-in-picture-2.svg",
            IconName::Pin => "icons/pin.svg",
            IconName::PinOff => "icons/pin-off.svg",
            IconName::ArrowDownLeft => "icons/arrow-down-left.svg",
            IconName::ZoomIn => "icons/zoom-in.svg",
            IconName::ZoomOut => "icons/zoom-out.svg",
            IconName::Copy => "icons/copy.svg",
            IconName::Check => "icons/check.svg",
            IconName::Pilcrow => "icons/pilcrow.svg",
            IconName::Superscript => "icons/superscript.svg",
            IconName::Subscript => "icons/subscript.svg",
            IconName::Info => "icons/info.svg",
            IconName::SquarePen => "icons/square-pen.svg",
            IconName::TextQuote => "icons/text-quote.svg",
            IconName::History => "icons/history.svg",
            IconName::Settings2 => "icons/settings-2.svg",
            IconName::Palette => "icons/palette.svg",
            IconName::FileImage => "icons/file-image.svg",
            IconName::ChartColumn => "icons/chart-column.svg",
            IconName::SlidersHorizontal => "icons/sliders-horizontal.svg",
            IconName::Keyboard => "icons/keyboard.svg",
            IconName::Settings => "icons/settings.svg",
            IconName::RotateCcw => "icons/rotate-ccw.svg",
            IconName::Star => "icons/star.svg",
            IconName::StarFilled => "icons/star-filled.svg",
        }
    }
}

/// 应用内嵌资源：界面图标与应用标志，全部编译进二进制。
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if path == "app/128x128.png" {
            return Ok(Some(Cow::Borrowed(include_bytes!("../../assets/app/128x128.png"))));
        }
        Ok(icon_assets::icon_bytes(path).map(Cow::Borrowed))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(icon_assets::ICON_PATHS.iter().copied().chain(std::iter::once("app/128x128.png"))
            .filter(|candidate| candidate.starts_with(path)).map(SharedString::from).collect())
    }
}

/// 单色图标，颜色取当前文字颜色语义（调用方传入）。
pub fn icon(name: IconName, size: f32, color: Hsla) -> Svg {
    svg().path(name.path()).size(px(size)).flex_none().text_color(color)
}

pub(crate) fn pane_divider(
    id: &'static str,
    focus: &gpui::FocusHandle,
    dragging: bool,
    theme: &Theme,
    window: &Window,
) -> Stateful<Div> {
    let active = dragging || (focus.is_focused(window) && window.last_input_was_keyboard());
    let grip = div().absolute().w(px(2.)).h(px(24.)).rounded(px(1.))
        .when(active, |grip| grip.bg(theme.accent))
        .when(!active, |grip| grip.group_hover(id, |style| style.bg(theme.muted)));
    div().id(id).group(id).track_focus(focus).cursor_col_resize()
        .relative().w(px(8.)).h_full().flex_none().flex().items_center().justify_center()
        .bg(theme.surface)
        .child(div().w(px(1.)).h_full().bg(theme.border))
        .child(grip)
}

/// 仅绘制下载中的箭头；两份相同的 SVG 在固定裁剪区首尾相接，数字和点击区域不移动。
/// 帧通知归属图标子视图，不为每帧进度装配整页设置；离开下载状态即释放。
#[derive(IntoElement)]
pub(super) struct DownloadingArrow;

impl gpui::RenderOnce for DownloadingArrow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let color = window.text_style().color;
        if super::popup::reduced_motion(cx) || !window.is_window_active() {
            return icon(IconName::ArrowDown, 15.0, color).into_any_element();
        }
        window.with_global_id("download-arrow".into(), |id, window| {
            window.with_element_state(id, |view: Option<gpui::Entity<ArrowLoop>>, _| {
                let view = view.unwrap_or_else(|| cx.new(|_| ArrowLoop(std::time::Instant::now())));
                (view.clone().into_any_element(), view)
            })
        })
    }
}

struct ArrowLoop(std::time::Instant);

impl Render for ArrowLoop {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let start = self.0;
        gpui::canvas(|_, _, _| (), move |bounds, _, window, cx| {
            if !bounds.intersects(&window.content_mask().bounds) { return; }
            let color = window.text_style().color;
            let offset = if window.is_window_active() && !super::popup::reduced_motion(cx) {
                window.request_animation_frame();
                let t = (start.elapsed().as_secs_f32() / 1.15).fract();
                t * t * (3.0 - 2.0 * t)
            } else { 0.0 };
            window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                for phase in [offset, offset - 1.0] {
                    if phase <= -1.0 { continue; }
                    let mut frame = bounds;
                    frame.origin.y += frame.size.height * phase;
                    let _ = window.paint_svg(frame, IconName::ArrowDown.path().into(), None, Default::default(), color, cx);
                }
            });
        }).size(px(15.0)).flex_none()
    }
}

pub(super) const SIDEBAR_ROW_HEIGHT: f32 = 30.0;
pub(super) const SIDEBAR_ROW_CONTENT_HEIGHT: f32 = 28.0;
pub(super) const SIDEBAR_ROW_GAP: f32 = 6.0;
pub(super) const SIDEBAR_ROW_ICON_SIZE: f32 = 13.0;
pub(super) const SIDEBAR_ROW_HOVER: u32 = 0x80808014;

pub(super) fn sidebar_row() -> Div {
    div().w_full().h(px(SIDEBAR_ROW_CONTENT_HEIGHT)).flex().items_center()
        .gap(px(SIDEBAR_ROW_GAP)).rounded(px(4.0)).text_size(px(14.0))
}

/// 小号图标按钮（搜索面板、标签关闭等）。
pub fn small_icon_button(id: impl Into<ElementId>, name: IconName, active: bool, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(22.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .when(active, |el| el.bg(theme.sidebar_active))
        .hover(|style| style.bg(theme.hover))
        .cursor_pointer()
        .child(icon(name, 14.0, if active { theme.accent_strong } else { theme.muted }))
}

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
    Secondary,
    Ghost,
    Danger,
    /// 保留次级按钮外观，不注册悬停样式。
    Disabled,
}

/// 文字按钮，可带前置图标。
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, leading: Option<IconName>, kind: ButtonKind, theme: &Theme) -> Stateful<Div> {
    let foreground = button_foreground(kind, theme);
    button_shell(id, kind, theme)
        .when_some(leading, |el, name| el.child(icon(name, 14.0, foreground)))
        .child(label.into())
}

fn button_foreground(kind: ButtonKind, theme: &Theme) -> Hsla {
    match kind {
        ButtonKind::Primary => theme.on_accent,
        ButtonKind::Danger => theme.danger,
        _ => theme.fg,
    }
}

pub(super) fn button_shell(id: impl Into<ElementId>, kind: ButtonKind, theme: &Theme) -> Stateful<Div> {
    let (background, border) = match kind {
        ButtonKind::Primary => (theme.accent_fill, None),
        ButtonKind::Secondary | ButtonKind::Disabled => (theme.surface, Some(theme.border)),
        ButtonKind::Ghost => (gpui::transparent_black(), None),
        ButtonKind::Danger => (theme.danger.opacity(0.08), Some(theme.danger.opacity(0.32))),
    };
    let hover = match kind {
        ButtonKind::Primary => super::motion::color(theme.accent_fill, theme.fg, 0.12),
        ButtonKind::Danger => theme.danger.opacity(0.15),
        _ => theme.hover,
    };
    let hover_border = match kind {
        ButtonKind::Danger => Some(theme.danger.opacity(0.55)),
        ButtonKind::Secondary => Some(super::motion::color(theme.border, theme.fg, 0.18)),
        _ => None,
    };
    let raised = matches!(kind, ButtonKind::Primary | ButtonKind::Secondary);
    div()
        .id(id)
        .h(px(30.0))
        .px(px(11.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .rounded(px(6.0))
        .bg(background)
        .text_color(button_foreground(kind, theme))
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .when_some(border, |el, color| el.border_1().border_color(color))
        .when(raised, |el| el.shadow(vec![theme.raised_shadow.clone()]))
        .when(kind != ButtonKind::Disabled, |el| {
            el.hover(move |style| {
                let style = style.bg(hover);
                if let Some(color) = hover_border { style.border_color(color) } else { style }
            })
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .cursor_pointer()
        })
        .when(kind == ButtonKind::Disabled, |el| el.opacity(0.5).cursor(gpui::CursorStyle::OperationNotAllowed))
}

/// 浮层卡片（大纲、搜索面板等）：表面色、细边框、圆角与阴影。
pub fn floating_card(id: impl Into<ElementId>, theme: &Theme) -> Stateful<Div> {
    div().id(id).absolute().rounded(px(10.0)).bg(theme.surface).border_1().border_color(theme.border).shadow(vec![theme.floating_shadow.clone()])
}

/// 悬停提示：调用方用 `.tooltip(tooltip("文字"))` 挂到任意可交互元素上。
pub fn tooltip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_, cx| cx.new(|_| Tooltip { text: text.clone() }).into()
}

pub struct Tooltip {
    text: SharedString,
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        tooltip_body(cx).child(self.text.clone())
    }
}

pub(super) const TOOLTIP_HORIZONTAL_PADDING: gpui::Pixels = px(8.0);
pub(super) const TOOLTIP_FONT_SIZE: gpui::Pixels = px(12.0);

pub(super) fn tooltip_body(cx: &App) -> Div {
    let animate_theme = Theme::ui_transition_active(cx);
    let theme = Theme::ui(cx);
    div()
        .relative().children(animate_theme.then(crate::ui::motion::theme_frame))
        .px(TOOLTIP_HORIZONTAL_PADDING)
        .py(px(4.0))
        .rounded(px(6.0))
        .bg(theme.heading)
        .text_color(theme.surface)
        .text_size(TOOLTIP_FONT_SIZE)
}

fn settings_raised_shadow(theme: &Theme) -> Vec<gpui::BoxShadow> {
    vec![theme.raised_shadow.clone()]
}

/// 设置开关：36×20 精致胶囊。进度由视图的短时动效提供，不持有状态或定时器。
pub fn switch(id: impl Into<ElementId>, progress: f32, theme: &Theme) -> Stateful<Div> {
    let progress = progress.clamp(0.0, 1.0);
    let off_track = if theme.dark {
        super::motion::color(theme.surface, theme.fg, 0.16)
    } else {
        super::motion::color(theme.app_bg, theme.fg, 0.14)
    };
    let track = super::motion::color(off_track, theme.accent_fill, progress);
    let border = super::motion::color(theme.border, theme.accent_fill, progress);
    div()
        .id(id)
        .relative()
        .w(px(36.0))
        .h(px(20.0))
        .flex_none()
        .rounded_full()
        .border_1()
        .border_color(border)
        .cursor_pointer()
        .bg(track)
        .child(
            div()
                .absolute()
                .top(px(2.0))
                .left(px(2.0 + progress * 16.0))
                .size(px(14.0))
                .rounded_full()
                .bg(gpui::rgb(0xffffff))
                .shadow(settings_raised_shadow(theme)),
        )
}

/// 分段选项：凹槽容器内的浮起胶囊（macOS / Linear 风格）。
pub fn text_segment(id: impl Into<ElementId>, label: impl Into<SharedString>, active: bool, enabled: bool, theme: &Theme) -> Stateful<Div> {
    let active_bg = if theme.dark {
        super::motion::color(theme.surface, theme.fg, 0.1)
    } else {
        theme.surface
    };
    let active_border = theme.border.opacity(if theme.dark { 0.85 } else { 0.65 });
    div()
        .id(id)
        .h(px(26.0))
        .min_w(px(0.0))
        .flex_1()
        .px(px(10.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .text_size(px(12.5))
        .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
        .whitespace_nowrap()
        .when(enabled, |el| el.cursor_pointer())
        .when(!enabled, |el| el.cursor(gpui::CursorStyle::OperationNotAllowed))
        .text_color(if active { theme.heading } else { theme.muted })
        .when(active, |el| {
            el.bg(active_bg)
                .border_1()
                .border_color(active_border)
                .shadow(settings_raised_shadow(theme))
        })
        .when(!active && enabled, |el| {
            el.hover(|style| style.text_color(theme.fg).bg(theme.hover.opacity(0.6)))
        })
        .child(label.into())
}

/// 滑杆值变化回调：参数为 0–1 的位置，以及拖动是否仍在进行。
pub type SliderChange = std::rc::Rc<dyn Fn(f32, bool, &mut Window, &mut App)>;

/// 滑杆：轨道、已选区间与圆形把手由 canvas 自绘；按下时开始拖动，
/// 拖动期间在窗口级监听移动与松开，因此指针移出轨道仍可继续调整。
/// `dragging` 由调用方保存（同一时刻只有一个滑杆处于拖动）。
pub fn slider(id: impl Into<ElementId>, fraction: f32, dragging: bool, width: f32, theme: &Theme, on_change: SliderChange) -> Stateful<Div> {
    slider_with_thumb(id.into(), fraction, dragging, width, theme, on_change, SliderThumb::Hollow)
}

/// 设置页沿用旧版实心把手；工具栏继续使用紧凑的空心把手。
pub fn settings_slider(id: impl Into<ElementId>, fraction: f32, dragging: bool, width: f32, theme: &Theme, on_change: SliderChange) -> Stateful<Div> {
    slider_with_thumb(id.into(), fraction, dragging, width, theme, on_change, SliderThumb::Solid)
}

pub fn status_slider(id: impl Into<ElementId>, fraction: f32, dragging: bool, width: f32, theme: &Theme, on_change: SliderChange, hover: f32) -> Stateful<Div> {
    slider_with_thumb(id.into(), fraction, dragging, width, theme, on_change, SliderThumb::Status(hover.clamp(0.0, 1.0)))
}

pub(super) const STATUS_SLIDER_THUMB_RADIUS: f32 = 7.0;

#[derive(Clone, Copy)]
enum SliderThumb { Hollow, Solid, Status(f32) }

fn slider_with_thumb(id: ElementId, fraction: f32, dragging: bool, width: f32, theme: &Theme, on_change: SliderChange, thumb: SliderThumb) -> Stateful<Div> {
    let fraction = fraction.clamp(0.0, 1.0);
    let solid = matches!(thumb, SliderThumb::Solid);
    let status = matches!(thumb, SliderThumb::Status(_));
    let hover = match thumb { SliderThumb::Status(hover) => hover, _ => 0.0 };
    let track = if solid && theme.dark { theme.fg.opacity(0.16) } else { theme.border };
    let fill_color = if status { theme.border } else { theme.accent_fill };
    let knob = if solid {
        if theme.dark { gpui::rgb(0xf4f6f8).into() } else { theme.surface }
    } else {
        theme.surface
    };
    let border = if solid {
        super::motion::color(theme.border, theme.accent, if dragging { 1.0 } else { 0.6 })
    } else {
        theme.accent
    };
    let halo_color = theme.accent;
    let radius = if status { STATUS_SLIDER_THUMB_RADIUS } else if solid { 7.0 } else { 8.0 };
    let track_height = 4.0;
    let border_width = if solid { 1.5 } else { 2.0 };
    div().id(id).w(px(width)).h(px(if solid { 24.0 } else { 20.0 })).flex_none().cursor_pointer().child(
        gpui::canvas(
            |bounds, _, _| bounds,
            move |bounds, _, window, _| {
                let left = f32::from(bounds.origin.x) + radius;
                let span = (f32::from(bounds.size.width) - radius * 2.0).max(1.0);
                let middle = f32::from(bounds.origin.y) + f32::from(bounds.size.height) / 2.0;
                let position = move |x: gpui::Pixels| ((f32::from(x) - left) / span).clamp(0.0, 1.0);
                let quad = |x: f32, y: f32, w: f32, h: f32, color: Hsla, radius: f32| {
                    gpui::fill(gpui::Bounds::new(gpui::point(px(x), px(y)), gpui::size(px(w), px(h))), color).corner_radii(px(radius))
                };
                window.paint_quad(quad(left, middle - track_height / 2.0, span, track_height, track, track_height / 2.0));
                window.paint_quad(quad(left, middle - track_height / 2.0, span * fraction, track_height, fill_color, track_height / 2.0));
                let visual_radius = radius * (1.0 + 0.15 * hover + if solid && dragging { 0.08 } else { 0.0 });
                let knob_center = left + span * fraction;
                if hover > 0.0 {
                    let ring = visual_radius + 3.0;
                    window.paint_quad(quad(knob_center - ring, middle - ring, ring * 2.0, ring * 2.0, halo_color.opacity(0.2 * hover), ring));
                } else if solid && dragging {
                    let ring = visual_radius + 4.0;
                    window.paint_quad(quad(knob_center - ring, middle - ring, ring * 2.0, ring * 2.0, halo_color.opacity(0.18), ring));
                }
                let knob_x = knob_center - visual_radius;
                window.paint_quad(quad(knob_x, middle - visual_radius, visual_radius * 2.0, visual_radius * 2.0, knob, visual_radius)
                    .border_color(border).border_widths(px(border_width)));
                // 按下与松开可能发生在同一帧；捕获状态不能等下一帧传入 dragging 才生效。
                let active = std::rc::Rc::new(std::cell::Cell::new(dragging));
                let on_down = on_change.clone();
                let down_active = active.clone();
                window.on_mouse_event(move |event: &gpui::MouseDownEvent, phase, window, cx| {
                    if phase == gpui::DispatchPhase::Bubble && event.button == gpui::MouseButton::Left && bounds.contains(&event.position) {
                        down_active.set(true);
                        on_down(position(event.position.x), true, window, cx);
                    }
                });
                let on_move = on_change.clone();
                let move_active = active.clone();
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, window, cx| {
                    if phase == gpui::DispatchPhase::Bubble && move_active.get()
                        && event.pressed_button == Some(gpui::MouseButton::Left)
                    {
                        on_move(position(event.position.x), true, window, cx);
                    }
                });
                let on_up = on_change.clone();
                window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, window, cx| {
                    if phase == gpui::DispatchPhase::Bubble && event.button == gpui::MouseButton::Left
                        && active.replace(false)
                    {
                        on_up(position(event.position.x), false, window, cx);
                    }
                });
            },
        )
        .size_full(),
    )
}

/// 下拉选择：触发按钮显示当前项；`open` 时在其下方以浮层列出选项。
/// 浮层之下铺一层覆盖整个窗口的透明遮罩，点击遮罩（包括再次点击触发按钮）调用 `on_dismiss`，
/// 避免“点击外部关闭”与触发按钮的点击先后触发、把菜单又打开。选项的点击行为由调用方挂接，
/// 并应调用 `cx.stop_propagation()`，以免冒泡到触发按钮。
#[allow(clippy::too_many_arguments)]
pub fn select(
    id: impl Into<ElementId>,
    current: impl Into<SharedString>,
    open: bool,
    width: f32,
    viewport: gpui::Size<gpui::Pixels>,
    reduced: bool,
    theme: &Theme,
    options: Vec<gpui::AnyElement>,
    on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
) -> Div {
    let hover_border = super::motion::color(theme.border, theme.fg, 0.22);
    let hover_bg = super::motion::color(theme.surface, theme.hover, 0.45);
    let trigger = div()
        .id(id)
        .w(px(width))
        .h(px(32.0))
        .px(px(10.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(if open { theme.accent } else { theme.border })
        .bg(theme.surface)
        .text_size(px(13.0))
        .text_color(theme.fg)
        .when(open, |el| {
            el.shadow(vec![gpui::BoxShadow {
                inset: false,
                color: theme.accent.opacity(0.18),
                offset: gpui::point(px(0.0), px(0.0)),
                blur_radius: px(0.0),
                spread_radius: px(2.0),
            }])
        })
        .when(!open, |el| el.shadow(vec![theme.raised_shadow.clone()]))
        .cursor_pointer()
        .when(!open, |el| el.hover(move |style| style.bg(hover_bg).border_color(hover_border)))
        .child(div().min_w(px(0.0)).flex_1().truncate().child(current.into()))
        .child(icon(IconName::ChevronDown, 13.0, if open { theme.accent } else { theme.muted }));
    let overlay = open.then(|| {
        gpui::deferred(
            gpui::anchored().position(gpui::point(px(0.0), px(0.0))).child(
                div()
                    .id("select-overlay")
                    .w(viewport.width)
                    .h(viewport.height)
                    .occlude()
                    .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        on_dismiss(window, cx);
                    }),
            ),
        )
        .with_priority(1)
    });
    let menu = open.then(|| {
        gpui::deferred(super::popup::popup(
            "select-enter", super::popup::PopupAnchor::Parent,
            super::popup::PopupPlacement::BelowLeft,
            div()
                .id("select-menu")
                .w(px(width))
                .max_h(px(280.0))
                .overflow_y_scroll()
                .p(px(4.0))
                .flex()
                .flex_col()
                .gap(px(1.0))
                .rounded(px(8.0))
                .bg(theme.dropdown_bg)
                .border_1()
                .border_color(theme.dropdown_border)
                .shadow(vec![theme.floating_shadow.clone()])
                .occlude()
                .children(options),
            reduced,
        ))
        .with_priority(2)
    });
    div().relative().flex().flex_col().flex_none().child(trigger).children(overlay).children(menu)
}

/// 下拉选择中的一个选项行。
pub fn select_option(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(30.0))
        .flex_none()
        .px(px(8.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .rounded(px(5.0))
        .text_size(px(13.0))
        .cursor_pointer()
        .text_color(if selected { theme.accent_strong } else { theme.fg })
        .font_weight(if selected { FontWeight::MEDIUM } else { FontWeight::NORMAL })
        .when(selected, |el| el.bg(theme.sidebar_active))
        .hover(|style| style.bg(theme.hover))
        .child(div().min_w(px(0.0)).flex_1().truncate().child(label.into()))
        .when(selected, |el| el.child(icon(IconName::Check, 13.0, theme.accent)))
}
