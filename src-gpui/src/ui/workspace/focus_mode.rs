//! 专注模式只临时收起工作区控件。顶栏独立延迟显隐，不改变正文的可用高度。
use super::*;

const HEADER_DWELL: Duration = Duration::from_millis(300);
const HEADER_GRACE: Duration = Duration::from_millis(400);
const HEADER_SLIDE: f32 = 12.0;
const HEADER_FADE_IN: Duration = Duration::from_millis(180);
const HEADER_FADE_OUT: Duration = Duration::from_millis(220);
const LAYOUT_FADE: Duration = Duration::from_millis(220);

#[derive(Default)]
pub(super) struct FocusMode {
    active: Option<bool>,
    layout: ScalarMotion,
    header_hidden: ScalarMotion,
    revealed: bool,
    // 当前画面仍可交互时，移回顶栏无需重新等待。进入专注的布局动画不算悬停。
    header_visible: bool,
    pending: Option<Task<()>>,
    // 从菜单或快捷键进入时，停在顶栏上的指针必须先移动才会唤出控件。
    initial_pointer: Option<gpui::Point<gpui::Pixels>>,
}

#[derive(Clone, Copy)]
pub(super) struct Frame {
    pub active: bool,
    pub progress: f32,
    pub header: f32,
}

impl Frame {
    pub fn overlay(self) -> bool { self.active || self.progress > 0.0 }

    // 让大部分滑动发生在顶栏已清晰可见时。收起或中途反向仍沿同一条曲线。
    pub fn header_offset(self) -> gpui::Pixels {
        px((self.header * self.header - 1.0) * HEADER_SLIDE)
    }

    pub fn rail_height(self, compact: bool) -> f32 {
        if compact { TITLEBAR_HEIGHT } else { TAB_RAIL_HEIGHT * (1.0 - self.progress) }
    }
}

impl FocusMode {
    fn clear_hover(&mut self) {
        self.initial_pointer = None;
        self.pending = None;
        self.revealed = false;
    }

    fn pointer(&mut self, position: Option<gpui::Point<gpui::Pixels>>, compact: bool,
        schedule: impl FnOnce(bool, Duration) -> Task<()>) -> bool {
        if self.initial_pointer.is_some() && self.initial_pointer == position { return false; }
        self.initial_pointer = None;
        // 普通模式第二排标签在等待收起、淡出期间同样可以移回。
        let visible = self.revealed || self.header_visible;
        let bottom = TITLEBAR_HEIGHT + if visible && !compact { TAB_RAIL_HEIGHT } else { 0.0 };
        let inside = position.is_some_and(|point| point.y >= px(0.0) && point.y < px(bottom));
        if inside == self.revealed {
            self.pending = None;
        } else if inside && visible {
            // 已经开始淡出，直接从当前透明度反向恢复。
            self.pending = None;
            self.revealed = true;
            return true;
        } else if self.pending.is_none() {
            // 同一侧连续移动不重启计时，等待期间无需逐帧刷新。
            self.pending = Some(schedule(inside, if inside { HEADER_DWELL } else { HEADER_GRACE }));
        }
        false
    }

    fn finish_delay(&mut self, reveal: bool) -> bool {
        if self.pending.take().is_none() { return false; }
        self.revealed = reveal;
        true
    }

    fn frame(&mut self, active: bool, pinned: bool, snap: bool) -> Frame {
        let hide = active && !self.revealed && !pinned;
        if snap {
            self.layout = ScalarMotion::settled(active);
            self.header_hidden = ScalarMotion::settled(hide);
        } else {
            self.layout.set(active, false, LAYOUT_FADE);
            self.header_hidden.set(hide, false, if hide { HEADER_FADE_OUT } else { HEADER_FADE_IN });
        }
        let frame = Frame { active, progress: self.layout.value(), header: 1.0 - self.header_hidden.value() };
        self.header_visible = active && frame.progress >= 1.0 && frame.header > 0.0;
        frame
    }
}

impl Workspace {
    pub(super) fn leave_focus_mode(cx: &mut Context<Self>) -> bool {
        if !cx.global::<Settings>().focus_mode { return false; }
        Settings::set(cx, "focusMode", serde_json::json!(false));
        true
    }

    fn can_hover_header(&self, window: &Window) -> bool {
        if self.quick_open.is_some() || window.has_active_prompt() { return false; }
        if window.is_window_hovered() { return true; }
        #[cfg(windows)]
        { crate::ui::window_chrome::cursor_over_window(window) }
        #[cfg(not(windows))]
        { false }
    }

    fn track_header(&mut self, position: Option<gpui::Point<gpui::Pixels>>, compact: bool,
        window: &mut Window, cx: &mut Context<Self>) {
        let changed = self.focus_mode.pointer(position, compact, |reveal, delay| {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update_in(cx, |workspace, window, cx| {
                    if reveal && !workspace.can_hover_header(window) {
                        workspace.focus_mode.clear_hover();
                    } else if workspace.focus_mode.finish_delay(reveal) {
                        cx.notify();
                    }
                });
            })
        });
        if changed { cx.notify(); }
    }

    pub(super) fn focus_frame(&mut self, settings: &Settings, window: &mut Window, cx: &mut Context<Self>) -> Frame {
        let editing = self.startup == Startup::Ready && !self.rendered_home_visible && !self.mini.active();
        let active = editing && settings.focus_mode;
        // 从主页或 Mini 回来直接使用当前设置，保留新文档正在恢复的阅读位置。
        let previous = if editing { self.focus_mode.active.replace(active) } else { self.focus_mode.active.take() };
        if previous != Some(active) {
            self.focus_mode.clear_hover();
            self.focus_mode.initial_pointer = active.then(|| window.mouse_position());
            if active {
                self.chrome.update(cx, |chrome, cx| chrome.dismiss_if_open(window, cx));
                self.tab_menu_open = false;
                let status_focused = self.status_ui.suspend_for_focus(window, cx);
                if (status_focused || self.toolbar_popup_focus.contains_focused(window, cx)) && !window.has_active_prompt() {
                    let focus = self.document().map(|doc| doc.focus_handle(cx)).unwrap_or_else(|| self.focus.clone());
                    window.focus(&focus, cx);
                }
                self.toolbar_popup = None;
                if std::mem::take(&mut self.width_dragging) {
                    // 收起工具栏后滑杆接不到松手事件，在这里结束本次拖动。
                    Settings::set(cx, "contentWidthPercent", settings.value("contentWidthPercent"));
                }
                self.close_status(cx);
            }
            if editing && previous.is_some() {
                // 只在切换前记录一次可见位置，不在每一帧重新测量正文。
                if let Some(pair) = self.active_pair() {
                    for key in [pair.left, pair.right] {
                        if let Some(doc) = self.host_for(key) {
                            doc.update(cx, |host, cx| host.prepare_paper_reflow(cx));
                        }
                    }
                } else if let Some(doc) = self.document() {
                    doc.update(cx, |host, cx| host.prepare_paper_reflow(cx));
                }
            }
        }
        if active && (self.focus_mode.pending.is_some() || self.focus_mode.revealed) {
            if self.quick_open.is_some() || window.has_active_prompt() {
                self.focus_mode.clear_hover();
            } else if !self.can_hover_header(window) {
                // Windows 移出窗口时可能只刷新悬停状态，与移回正文共用收起延迟。
                self.track_header(None, settings.compact_mode, window, cx);
            }
        }
        let pinned = active && (self.tab_menu_open || !self.tab_tooltips_enabled()
            || self.chrome.focus_handle(cx).contains_focused(window, cx));
        let frame = self.focus_mode.frame(active, pinned, previous.is_none() || !editing || self.explorer.reduce_motion);
        if self.focus_mode.layout.running() || self.focus_mode.header_hidden.running() {
            window.request_animation_frame();
        }
        frame
    }

    pub(super) fn focus_sensor(&self, compact: bool, cx: &Context<Self>) -> impl IntoElement {
        let workspace = cx.entity().downgrade();
        gpui::canvas(|_, _, _| (), move |_, _, window, _| {
            let moving = workspace.clone();
            window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, window, cx| {
                if phase != gpui::DispatchPhase::Capture { return; }
                let _ = moving.update(cx, |workspace, cx| {
                    let position = (event.pressed_button.is_none() && workspace.quick_open.is_none()
                        && !window.has_active_prompt()).then_some(event.position);
                    workspace.track_header(position, compact, window, cx);
                });
            });
            window.on_mouse_event(move |_: &gpui::MouseExitEvent, phase, window, cx| {
                if phase != gpui::DispatchPhase::Capture { return; }
                let _ = workspace.update(cx, |workspace, cx| {
                    workspace.track_header(None, compact, window, cx);
                });
            });
        }).absolute().size_0()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: f32) -> Option<gpui::Point<gpui::Pixels>> {
        Some(gpui::point(px(50.0), px(y)))
    }

    fn no_timer(_: bool, _: Duration) -> Task<()> { panic!("unexpected hover timer") }

    fn expect_reveal(reveal: bool, delay: Duration) -> Task<()> {
        assert!(reveal);
        assert_eq!(delay, Duration::from_millis(300));
        Task::ready(())
    }

    fn expect_hide(reveal: bool, delay: Duration) -> Task<()> {
        assert!(!reveal);
        assert_eq!(delay, Duration::from_millis(400));
        Task::ready(())
    }

    #[test]
    fn focus_header_requires_movement_and_keeps_the_second_row_reachable() {
        for compact in [true, false] {
            let mut mode = FocusMode { initial_pointer: at(10.0), ..Default::default() };
            assert!(!mode.pointer(at(10.0), compact, no_timer));
            assert!(!mode.pointer(at(45.0), compact, no_timer));
            assert!(!mode.pointer(at(15.0), compact, expect_reveal));
            assert_eq!(mode.frame(true, false, true).header, 0.0);
            assert!(!mode.pointer(at(20.0), compact, no_timer));
            assert!(mode.finish_delay(true));
            assert_eq!(mode.frame(true, false, true).header, 1.0);
            assert!(!mode.pointer(at(45.0), compact, expect_hide));
            assert_eq!(mode.pending.is_some(), compact);
            assert!(!mode.pointer(None, compact, expect_hide));
            assert_eq!(mode.frame(true, false, true).header, 1.0);
            assert!(mode.finish_delay(false));
            assert_eq!(mode.frame(true, false, true).header, 0.0);
        }
    }

    #[test]
    fn passing_over_the_top_does_not_reveal_the_header() {
        for compact in [true, false] {
            let mut mode = FocusMode::default();
            for outside in [at(45.0), at(-1.0), None] {
                assert!(!mode.pointer(at(15.0), compact, expect_reveal));
                assert!(mode.pending.is_some());
                assert!(!mode.pointer(outside, compact, no_timer));
                assert!(!mode.finish_delay(true));
                assert_eq!(mode.frame(true, false, true).header, 0.0);
            }
        }
    }

    #[test]
    fn moving_back_cancels_hide_without_restarting_either_timer() {
        for compact in [true, false] {
            let mut mode = FocusMode { revealed: true, ..Default::default() };
            let back = if compact { at(25.0) } else { at(58.0) };
            mode.frame(true, false, true);
            for outside in [at(85.0), None] {
                assert!(!mode.pointer(outside, compact, expect_hide));
                assert!(mode.pending.is_some());
                assert!(!mode.pointer(at(135.0), compact, no_timer));
                assert!(!mode.pointer(back, compact, no_timer));
                assert!(!mode.finish_delay(false));
                assert_eq!(mode.frame(true, false, false).header, 1.0);
                assert!(!mode.header_hidden.running());
            }
        }
    }

    #[test]
    fn returning_during_fade_reverses_it_but_fully_hidden_requires_dwell() {
        for compact in [true, false] {
            let mut mode = FocusMode { revealed: true, ..Default::default() };
            let shown = mode.frame(true, false, true);
            assert!(!mode.pointer(at(100.0), compact, expect_hide));
            assert!(mode.finish_delay(false));
            let fading = mode.frame(true, false, false);
            assert!(mode.header_hidden.running());
            assert_eq!(shown.rail_height(compact), fading.rail_height(compact));
            assert!(mode.pointer(if compact { at(25.0) } else { at(58.0) }, compact, no_timer));
            assert_eq!(mode.frame(true, false, true).header, 1.0);
            assert!(!mode.pointer(None, compact, expect_hide));
            assert!(mode.finish_delay(false));
            assert_eq!(mode.frame(true, false, true).header, 0.0);
            assert!(!mode.pointer(at(10.0), compact, expect_reveal));
            assert!(mode.pending.is_some());
            mode.clear_hover();
            assert!(!mode.finish_delay(true));
        }
    }

    #[test]
    fn header_slides_with_opacity_without_resizing_the_document() {
        let shown = Frame { active: true, progress: 1.0, header: 1.0 };
        for (header, offset) in [(0.0, -12.0), (0.5, -9.0), (1.0, 0.0), (0.5, -9.0), (0.0, -12.0)] {
            let frame = Frame { header, ..shown };
            assert_eq!(frame.header_offset(), px(offset));
            for compact in [true, false] {
                assert_eq!(frame.rail_height(compact), shown.rail_height(compact));
            }
        }
    }

    #[test]
    fn revealing_or_pinning_a_menu_never_reflows_the_document() {
        let mut mode = FocusMode::default();
        let hidden = mode.frame(true, false, true);
        assert_eq!(hidden.header, 0.0);
        let menu = mode.frame(true, true, true);
        assert_eq!(menu.header, 1.0);
        for compact in [true, false] {
            assert_eq!(hidden.rail_height(compact), menu.rail_height(compact));
        }
        assert!(!mode.frame(false, false, true).overlay());
    }
}
