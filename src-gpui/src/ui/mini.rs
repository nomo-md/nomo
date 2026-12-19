//! Markdown Mini 的悬浮标题栏和文档下拉列表；正文和原生窗口状态仍由 Workspace 持有。
use super::{components::{icon, tooltip, IconName}, motion::{MotionPreference, ScalarMotion}};
use crate::theme::Theme;
use gpui::{prelude::*, div, point, px, App, BoxShadow, Context, EventEmitter, FocusHandle,
    Focusable, IntoElement, MouseButton, Render, SharedString, Subscription, Window};
use gpui::{Bounds, Pixels, Point};
use std::{cell::Cell, rc::Rc, time::Duration};

mod native;
mod tabs;
mod folder;
use tabs::TabMenu;
pub(crate) use tabs::MiniTab;
#[cfg(windows)]
mod bounds_motion;
pub(crate) use native::{MiniFrame, MiniGeometry, MiniPin, MiniTarget, MiniWindow, unavailable_reason, unavailable_reason_key};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MiniEvent { Pin, Return, Files, Tabs, DismissMenu, Select(u64) }

// 列表高度和文件名宽度随内容变化，按实际绘制范围判断外部点击。
#[derive(Clone, Default)]
pub(crate) struct MenuRegion(Rc<Cell<Option<Bounds<Pixels>>>>);

impl MenuRegion {
    pub(crate) fn measure(&self) -> impl IntoElement + use<> {
        let bounds = self.0.clone();
        gpui::canvas(|_, _, _| (), move |rect, _, _, _| bounds.set(Some(rect))).absolute().inset_0()
    }

    fn contains(&self, position: Point<Pixels>) -> bool {
        self.0.get().is_some_and(|bounds| bounds.contains(&position))
    }
}

#[derive(Default)]
struct MenuAreas {
    panel: MenuRegion,
    other_button: MenuRegion,
}

impl MenuAreas {
    // 当前入口自身由 GPUI 的 on_mouse_down_out 排除。另一个入口等 click 时直接换列表，
    // 避免按下时先收起、松开时再展开，短暂把键盘焦点交回正文。
    fn dismiss_on_press(&self, point: Point<Pixels>, both_buttons: bool) -> bool {
        !self.panel.contains(point) && !(both_buttons && self.other_button.contains(point))
    }
}

fn menu_click(action: MiniEvent, open: bool) -> MiniEvent {
    if open { MiniEvent::DismissMenu } else { action }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum MiniReturn { Restore, Dock, Expand }

#[derive(Clone, PartialEq)]
pub(crate) struct MiniTitle {
    pub name: SharedString,
    pub dirty: bool,
    pub external: bool,
    pub has_project: bool,
    pub files_open: bool,
    pub tabs: bool,
    pub return_action: MiniReturn,
    pub pin: MiniPin,
}

pub(crate) struct MiniBar {
    title: MiniTitle,
    focus: FocusHandle,
    buttons: [FocusHandle; 4],
    tab_button: FocusHandle,
    menu: Option<TabMenu>,
    areas: MenuAreas,
    hovered: bool,
    reveal: ScalarMotion,
    _focus: [Subscription; 3],
}

impl EventEmitter<MiniEvent> for MiniBar {}
impl Focusable for MiniBar {
    fn focus_handle(&self, _: &App) -> FocusHandle { self.focus.clone() }
}

impl MiniBar {
    pub(crate) fn new(title: MiniTitle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let tab_button = cx.focus_handle().tab_index(0).tab_stop(true);
        let subscriptions = [
            cx.on_focus_in(&focus, window, |_, _, cx| cx.notify()),
            cx.on_focus_out(&focus, window, |_, _, _, cx| cx.notify()),
            cx.on_blur(&tab_button, window, |bar, window, cx| {
                if !bar.tab_button.is_focused(window) { bar.dismiss_tabs(window, cx); }
            }),
        ];
        Self { title, focus, buttons: std::array::from_fn(|_| cx.focus_handle().tab_index(0).tab_stop(true)),
            tab_button, menu: None, areas: MenuAreas::default(),
            hovered: false, reveal: ScalarMotion::default(), _focus: subscriptions }
    }

    pub(crate) fn showing_tabs(&self) -> bool { self.menu.is_some() }

    pub(crate) fn menu_region(&self) -> MenuRegion { self.areas.panel.clone() }

    // 入口自身交给 click 切换。外部按下只收起，不拦截正文定位、窗口拖动或另一个入口的点击。
    fn menu_button(&self, button: gpui::Stateful<gpui::Div>, action: MiniEvent, open: bool,
        cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let both_buttons = self.title.has_project && self.title.tabs;
        button.when(!open && (self.title.files_open || self.showing_tabs()), |el| el.child(self.areas.other_button.measure()))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(cx.listener(move |_, _, _, cx| {
            cx.stop_propagation();
            cx.emit(menu_click(action, open));
        }))
        .when(open, |el| el.on_mouse_down_out(cx.listener(move |bar, event: &gpui::MouseDownEvent, _, cx| {
            if bar.areas.dismiss_on_press(event.position, both_buttons) { cx.emit(MiniEvent::DismissMenu); }
        })))
    }

    pub(crate) fn set_title(&mut self, title: MiniTitle, key: u64, tabs: Option<Vec<MiniTab>>, cx: &mut Context<Self>) {
        if title.files_open || !title.tabs {
            self.menu = None;
        } else if let (Some(menu), Some(tabs)) = (&mut self.menu, tabs) && menu.update(key, tabs) {
            cx.notify();
        }
        if self.title != title { self.title = title; cx.notify(); }
    }
}

impl Render for MiniBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = super::toolbar_i18n::ToolbarLocale::current(cx);
        let theme = Theme::ui(cx);
        let reduced = cx.global::<MotionPreference>().reduced;
        self.reveal.set(self.hovered || self.title.files_open || self.showing_tabs() || self.focus.contains_focused(window, cx), reduced, Duration::from_millis(140));
        let reveal = self.reveal.value();
        // 只重绘这个小视图；动画结束后不再请求帧，也不通知文档宿主。
        if self.reveal.running() || Theme::ui_transition_active(cx) { window.request_animation_frame(); }
        let pinned = self.title.pin.pinned();
        let pin = if pinned { IconName::Pin } else { IconName::PinOff };
        let pin_label = match self.title.pin {
            MiniPin::Ready(true) => locale.app_text("mini.unpin"),
            MiniPin::Ready(false) => locale.app_text("mini.pin"),
            MiniPin::Pending(_) => locale.app_text("mini.pinPending"),
            MiniPin::Unavailable(reason) => locale.app_text(reason),
        };
        let return_label = locale.app_text(match self.title.return_action {
            MiniReturn::Restore => "mini.return",
            MiniReturn::Dock => "mini.dock",
            MiniReturn::Expand => "mini.expand",
        });
        let button = |id, index: usize, glyph, label: SharedString, action| {
            let enabled = index != 0 || matches!(self.title.pin, MiniPin::Ready(_));
            div().id(id).relative().flex_none().w(px(if index == 0 { 26.0 } else { 34.0 })).h(px(26.0))
                .rounded(px(5.0)).flex().items_center().justify_center().occlude()
                .when(enabled, |el| el.cursor_pointer()).when(!enabled, |el| el.opacity(0.45))
                .track_focus(&self.buttons[index]).tab_index(0)
                .when(index == 0 && pinned, |el| el.bg(theme.hover))
                .when(self.buttons[index].is_focused(window), |el| el.border_1().border_color(theme.accent))
                .hover(|style| style.bg(theme.hover)).active(|style| style.bg(theme.border))
                .tooltip(tooltip(label)).child(icon(glyph, if index == 0 { 14.0 } else { 15.0 }, if index == 0 { theme.muted } else { theme.accent }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |_, _, _, cx| { cx.stop_propagation(); if enabled { cx.emit(action); } }))
        };
        let identity = self.document_title(&theme, window, cx);
        let mut row = div().relative().size_full().flex().items_center().pl(px(if self.title.has_project {5.0} else {11.0})).pr(px(5.0)).gap(px(6.0))
            .border_1().border_color(theme.border.opacity(0.78)).rounded(px(9.0)).bg(theme.rail_bg)
            .text_size(px(12.0)).text_color(theme.muted)
            .shadow(vec![BoxShadow { inset: false, color: theme.workspace_shadow_near, offset: point(px(0.0), px(3.0)),
                blur_radius: px(12.0), spread_radius: px(0.0) }]);
        #[cfg(windows)]
        { row = row.child(super::window_chrome::drag_surface("mini-drag")); }
        #[cfg(not(windows))]
        { row = row.on_mouse_down(MouseButton::Left, |_, window, cx| { cx.stop_propagation(); window.start_window_move(); }); }
        if self.title.has_project {
            row = row.child(self.folder_button(&theme, window, cx));
        }
        // 留出空白拖动窗口，长文件名只压缩按钮自身。
        row = row.child(div().flex_1().min_w_0().pr(px(18.0)).flex().items_center().child(identity))
            .child(div().relative().flex_none().flex().items_center().gap(px(2.0))
            .child(button("mini-pin", 0, pin, pin_label.into(), MiniEvent::Pin))
            .child(button("mini-return", 1, IconName::ArrowDownLeft, return_label.into(), MiniEvent::Return))
            .when(self.title.return_action != MiniReturn::Restore, |controls| controls
                .child(button("mini-close", 2, IconName::Close, return_label.into(), MiniEvent::Return))));
        let hover_view = cx.entity().downgrade();
        // 原生拖动区与按钮会遮挡父 hitbox，不能依靠父层 on_hover。
        // 捕获鼠标经过的几何边界；只有进出时通知控制条，正文不会随鼠标移动重绘。
        let hover = gpui::canvas(|_, _, _| (), move |bounds, _, window, _| {
            let view = hover_view.clone();
            window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, window, cx| {
                if phase != gpui::DispatchPhase::Capture { return; }
                let hovered = bounds.contains(&event.position) && !window.has_active_prompt();
                let _ = view.update(cx, |bar, cx| {
                    if bar.hovered != hovered { bar.hovered = hovered; cx.notify(); }
                });
            });
            let exit = hover_view.clone();
            window.on_mouse_event(move |_: &gpui::MouseExitEvent, phase, _, cx| {
                if phase != gpui::DispatchPhase::Capture { return; }
                let _ = exit.update(cx, |bar, cx| {
                    if bar.hovered { bar.hovered = false; cx.notify(); }
                });
            });
        }).absolute().top_0().left_0().size_full();
        let bar = div().id("markdown-mini-titlebar").absolute().top(px(8.0)).left(px(8.0)).right(px(8.0)).h(px(34.0))
            .track_focus(&self.focus).tab_group().tab_index(0)
            .child(hover)
            .child(div().relative().size_full().top(px(if reduced { 0.0 } else { -5.0 * (1.0 - reveal) })).opacity(reveal).child(row));
        let layer = div().absolute().inset_0().child(bar).children(self.render_tabs(&theme, window, cx));
        #[cfg(target_os = "linux")]
        let layer = layer.children(super::window_chrome::resize_edges(window));
        layer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_mini_buttons_toggle_on_click() {
        for action in [MiniEvent::Files, MiniEvent::Tabs] {
            assert_eq!(menu_click(action, false), action);
            assert_eq!(menu_click(action, true), MiniEvent::DismissMenu);
        }
    }

    #[test]
    fn outside_press_dismisses_on_title_and_text_but_leaves_the_other_button_for_click() {
        let areas = MenuAreas::default();
        let at = |x, y| point(px(x), px(y));
        let rect = |x, y, w, h| Some(Bounds::new(at(x, y), gpui::size(px(w), px(h))));
        // 文件夹展开，点击搜索、目录行或文件名按钮时不提前收起。
        areas.panel.0.set(rect(8., 48., 320., 276.));
        areas.other_button.0.set(rect(46., 12., 128., 26.));
        assert!(!areas.dismiss_on_press(at(65., 67.), true));
        assert!(!areas.dismiss_on_press(at(104., 253.), true));
        assert!(!areas.dismiss_on_press(at(82., 24.), true));
        assert!(areas.dismiss_on_press(at(82., 24.), false)); // 单文档时文件名也是普通顶栏
        assert!(areas.dismiss_on_press(at(215., 24.), true));
        assert!(areas.dismiss_on_press(at(355., 180.), true));
        assert!(areas.dismiss_on_press(at(65., 340.), true));
        // 搜索结果缩短后，先前的列表区域已是正文。
        areas.panel.0.set(rect(8., 48., 320., 82.));
        assert!(areas.dismiss_on_press(at(104., 253.), true));
        // 切到文档列表，文件夹按钮留给 click，列表左边的正文可以直接点。
        areas.panel.0.set(rect(42., 48., 276., 214.));
        areas.other_button.0.set(rect(14., 12., 26., 26.));
        assert!(!areas.dismiss_on_press(at(27., 24.), true));
        assert!(areas.dismiss_on_press(at(27., 84.), true));
        assert!(!areas.dismiss_on_press(at(76., 84.), true));
    }
}
