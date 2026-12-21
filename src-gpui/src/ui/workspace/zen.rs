//! 沉浸写作禅模式状态与顶部悬浮控制条；离开时自动恢复先前的全屏、专注与打字机状态并释放视图。
use super::*;
use crate::ui::motion::{MotionPreference, ScalarMotion};
use gpui::{BoxShadow, EventEmitter, Render, point};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ZenBarEvent {
    ToggleFocus,
    ToggleTypewriter,
    Exit,
}

#[derive(Clone, PartialEq, Eq)]
struct ZenBarState {
    focus_mode: bool,
    typewriter_mode: bool,
}

pub(super) struct ZenBar {
    state: ZenBarState,
    hovered: bool,
    reveal: ScalarMotion,
}

impl EventEmitter<ZenBarEvent> for ZenBar {}

impl ZenBar {
    fn new(state: ZenBarState) -> Self {
        Self { state, hovered: false, reveal: ScalarMotion::default() }
    }

    fn sync(&mut self, state: ZenBarState, cx: &mut Context<Self>) {
        if self.state != state {
            self.state = state;
            cx.notify();
        }
    }
}

impl Render for ZenBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = ToolbarLocale::current(cx);
        let theme = Theme::ui(cx);
        let reduced = cx.global::<MotionPreference>().reduced;
        self.reveal.set(self.hovered, reduced, Duration::from_millis(140));
        let reveal = self.reveal.value();
        if self.reveal.running() || Theme::ui_transition_active(cx) {
            window.request_animation_frame();
        }
        let toggle = |id: &'static str, label: &'static str, active: bool, event: ZenBarEvent| {
            div()
                .id(id)
                .h(px(24.0))
                .px(px(8.0))
                .rounded(px(5.0))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(5.0))
                .text_size(px(12.0))
                .cursor_pointer()
                .text_color(if active { theme.fg } else { theme.muted })
                .hover(|style| style.bg(theme.hover).text_color(theme.fg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(event);
                }))
                .child(
                    div()
                        .size(px(5.0))
                        .rounded_full()
                        .bg(if active { theme.accent } else { theme.border }),
                )
                .child(label)
        };
        let exit_shortcut = crate::ui::shortcuts::current("toggle-zen-mode", cx);
        let exit_tip = if exit_shortcut.is_empty() {
            locale.app_text("chrome.exitZen").to_owned()
        } else {
            format!("{} ({exit_shortcut})", locale.app_text("chrome.exitZen"))
        };
        let exit_btn = div()
            .id("zen-bar-exit")
            .size(px(24.0))
            .rounded(px(5.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_color(theme.muted)
            .hover(|style| style.bg(theme.hover).text_color(theme.fg))
            .tooltip(tooltip(exit_tip))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(ZenBarEvent::Exit);
            }))
            .child(icon(IconName::ArrowDownLeft, 14.0, theme.muted));

        // 沿用 MiniBar 的克制材质与无饱和色块语言，停靠在右上角，不打扰正文正上方视线。
        let bar = div()
            .h(px(30.0))
            .px(px(4.0))
            .flex()
            .items_center()
            .gap(px(2.0))
            .rounded(px(7.0))
            .bg(theme.rail_bg)
            .border_1()
            .border_color(theme.border.opacity(0.75))
            .shadow(vec![BoxShadow {
                inset: false,
                color: theme.workspace_shadow_near,
                offset: point(px(0.0), px(2.0)),
                blur_radius: px(10.0),
                spread_radius: px(0.0),
            }])
            .occlude()
            .child(toggle("zen-bar-focus", locale.app_text("menu.focusMode"), self.state.focus_mode, ZenBarEvent::ToggleFocus))
            .child(toggle("zen-bar-typewriter", locale.app_text("menu.typewriterMode"), self.state.typewriter_mode, ZenBarEvent::ToggleTypewriter))
            .child(div().w(px(1.0)).h(px(12.0)).mx(px(2.0)).bg(theme.border.opacity(0.7)))
            .child(exit_btn);

        let bar_view = cx.entity().downgrade();
        // 仅在鼠标进出顶部触发带时通知这个小视图，正文编辑区全程零重绘。
        let strip_height = if self.hovered || reveal > 0.05 { 48.0 } else { 14.0 };
        let sensor = gpui::canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let move_view = bar_view.clone();
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Capture { return; }
                    let hovered = bounds.contains(&event.position) && !window.has_active_prompt();
                    let _ = move_view.update(cx, |bar, cx| {
                        if bar.hovered != hovered {
                            bar.hovered = hovered;
                            cx.notify();
                        }
                    });
                });
                let exit_view = bar_view.clone();
                window.on_mouse_event(move |_: &gpui::MouseExitEvent, phase, _, cx| {
                    if phase != gpui::DispatchPhase::Capture { return; }
                    let _ = exit_view.update(cx, |bar, cx| {
                        if bar.hovered {
                            bar.hovered = false;
                            cx.notify();
                        }
                    });
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(px(strip_height));

        let mut layer = div().id("zen-bar-layer").absolute().top_0().left_0().right_0().h(px(strip_height)).child(sensor);
        if reveal > 0.01 {
            layer = layer.child(
                div()
                    .w_full()
                    .pt(px(if reduced { 8.0 } else { 8.0 - 5.0 * (1.0 - reveal) }))
                    .pr(px(12.0))
                    .flex()
                    .justify_end()
                    .opacity(reveal)
                    .child(bar),
            );
        }
        layer
    }
}

struct ZenSession {
    was_fullscreen: bool,
    prev_focus_mode: bool,
    prev_typewriter_mode: bool,
    bar: Entity<ZenBar>,
    _subscription: Subscription,
}

#[derive(Default)]
pub(super) struct ZenState {
    session: Option<ZenSession>,
}

impl ZenState {
    pub(super) fn active(&self) -> bool {
        self.session.is_some()
    }
}

impl Workspace {
    pub(super) fn toggle_compact_mode(&mut self, cx: &mut Context<Self>) {
        Settings::toggle(cx, "compactMode");
        cx.notify();
    }

    pub(super) fn toggle_focus_mode(&mut self, cx: &mut Context<Self>) {
        Settings::toggle(cx, "focusMode");
        cx.notify();
    }

    pub(super) fn toggle_typewriter_mode(&mut self, cx: &mut Context<Self>) {
        let next = !cx.global::<Settings>().typewriter_mode;
        Settings::set(cx, "typewriterMode", serde_json::json!(next));
        if next {
            if let Some(doc) = self.document() {
                doc.update(cx, |host, cx| host.reveal_active_caret(cx));
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_zen_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.zen.active() {
            self.exit_zen_mode(window, cx);
        } else {
            self.enter_zen_mode(window, cx);
        }
    }

    pub(super) fn enter_zen_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.zen.active() { return; }
        if self.mini.active() && !self.leave_mini(window, cx) {
            return;
        }
        let settings = cx.global::<Settings>().clone();
        let was_fullscreen = window.is_fullscreen();
        let prev_focus_mode = settings.focus_mode;
        let prev_typewriter_mode = settings.typewriter_mode;

        if settings.zen_auto_focus && !prev_focus_mode {
            Settings::set_with(cx, "focusMode", serde_json::json!(true), false);
        }
        if settings.zen_auto_typewriter && !prev_typewriter_mode {
            Settings::set_with(cx, "typewriterMode", serde_json::json!(true), false);
        }
        if settings.zen_fullscreen && !was_fullscreen {
            window.toggle_fullscreen();
        }
        if cx.global::<Settings>().typewriter_mode {
            if let Some(doc) = self.document() {
                doc.update(cx, |host, cx| host.reveal_active_caret(cx));
            }
        }

        let bar_state = self.zen_bar_state(cx);
        let bar = cx.new(|_| ZenBar::new(bar_state));
        let subscription = cx.subscribe_in(&bar, window, |workspace, _, event: &ZenBarEvent, window, cx| match event {
            ZenBarEvent::ToggleFocus => {
                let next = !cx.global::<Settings>().focus_mode;
                Settings::set_with(cx, "focusMode", serde_json::json!(next), false);
                cx.notify();
            }
            ZenBarEvent::ToggleTypewriter => {
                let next = !cx.global::<Settings>().typewriter_mode;
                Settings::set_with(cx, "typewriterMode", serde_json::json!(next), false);
                if next {
                    if let Some(doc) = workspace.document() {
                        doc.update(cx, |host, cx| host.reveal_active_caret(cx));
                    }
                }
                cx.notify();
            }
            ZenBarEvent::Exit => workspace.exit_zen_mode(window, cx),
        });
        self.zen.session = Some(ZenSession {
            was_fullscreen,
            prev_focus_mode,
            prev_typewriter_mode,
            bar,
            _subscription: subscription,
        });
        self.popover = None;
        self.toolbar_popup = None;
        self.close_status(cx);
        cx.notify();
    }

    pub(super) fn exit_zen_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.zen.session.take() else { return; };
        Settings::set_with(cx, "focusMode", serde_json::json!(session.prev_focus_mode), false);
        Settings::set_with(cx, "typewriterMode", serde_json::json!(session.prev_typewriter_mode), false);
        if !session.was_fullscreen && window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        cx.notify();
    }

    fn zen_bar_state(&self, cx: &App) -> ZenBarState {
        let settings = cx.global::<Settings>();
        ZenBarState {
            focus_mode: settings.focus_mode,
            typewriter_mode: settings.typewriter_mode,
        }
    }

    pub(super) fn render_zen_bar(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let show = self.zen.active() && cx.global::<Settings>().zen_hide_chrome;
        if !show { return None; }
        let state = self.zen_bar_state(cx);
        let bar = self.zen.session.as_ref()?.bar.clone();
        bar.update(cx, |bar, cx| bar.sync(state, cx));
        Some(gpui::deferred(bar).with_priority(6).into_any_element())
    }

    pub(super) fn active_document_title(&self, cx: &App) -> Option<(SharedString, bool)> {
        let tab = self.tab()?;
        let title = tab.document.read(cx).title();
        Some((title.into(), tab.dirty))
    }
}
