//! 主窗口、设置和搜索共用的标题栏控件与平台窗口操作。

use gpui::Window;

pub(super) const TITLEBAR_BUTTON_HEIGHT: f32 = 32.0;
pub(super) const TITLEBAR_BUTTON_RADIUS: f32 = 4.0;
pub(super) const TITLEBAR_HOVER: u32 = 0x80808026;

/// GPUI 0.2.2 的 Windows `zoom_window` 只会最大化，不会还原。
pub(crate) fn toggle_maximize(window: &Window) {
    #[cfg(target_os = "windows")]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindowAsync, SW_MAXIMIZE, SW_RESTORE};

        let handle = match HasWindowHandle::window_handle(window) {
            Ok(handle) => handle,
            Err(error) => {
                eprintln!("读取窗口句柄失败：{error}");
                return;
            }
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            eprintln!("读取窗口句柄失败：不是 Windows 窗口");
            return;
        };
        let command = if window.is_maximized() { SW_RESTORE } else { SW_MAXIMIZE };
        // SAFETY: 句柄来自当前借用的 GPUI 窗口，异步请求由 Windows 在窗口线程执行。
        if unsafe { ShowWindowAsync(handle.hwnd.get() as _, command) } == 0 {
            eprintln!("切换窗口最大化状态失败");
        }
    }
    #[cfg(not(target_os = "windows"))]
    window.zoom_window();
}

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub(crate) use windows::{cursor_over_window, disable_maximize, drag_surface, top_resize_guard};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::{titlebar_drag, resize_edges};

#[cfg(any(target_os = "windows", target_os = "linux"))]
pub(crate) fn uses_caption_controls(window: &Window) -> bool {
    cfg!(target_os = "windows") || matches!(window.window_decorations(), gpui::Decorations::Client { .. })
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
mod caption {
    use super::{TITLEBAR_BUTTON_HEIGHT, TITLEBAR_BUTTON_RADIUS, TITLEBAR_HOVER};
    use super::super::components::tooltip;
    use crate::theme::Theme;
    use gpui::{
        AnyElement, App, ClickEvent, Div, FocusHandle, InteractiveElement, IntoElement, MouseButton,
        ParentElement, StatefulInteractiveElement, Styled, Window, WindowControlArea,
        div, point, prelude::*, px, rgba,
    };
    use std::rc::Rc;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum CaptionAction { Minimize, Maximize, Close }

    pub(crate) struct CaptionFocus {
        minimize: FocusHandle,
        maximize: Option<FocusHandle>,
        close: FocusHandle,
        #[cfg(target_os = "linux")]
        pub(super) drag_origin: Rc<std::cell::Cell<Option<gpui::Point<gpui::Pixels>>>>,
    }

    impl CaptionFocus {
        pub(crate) fn new(cx: &mut App, allow_maximize: bool) -> Self {
            Self {
                minimize: cx.focus_handle().tab_index(0).tab_stop(true),
                maximize: allow_maximize.then(|| cx.focus_handle().tab_index(0).tab_stop(true)),
                close: cx.focus_handle().tab_index(0).tab_stop(true),
                #[cfg(target_os = "linux")]
                drag_origin: Rc::default(),
            }
        }
    }

    #[derive(Clone, Copy)]
    enum WindowGlyph { Minimize, Maximize, Restore, Close }

    /// 使用旧版 20×20 路径，按 16px 绘制并继承按钮文字颜色。
    fn window_glyph(glyph: WindowGlyph) -> AnyElement {
        gpui::canvas(|_, _, _| (), move |bounds, _, window, _| {
            let color = window.text_style().color;
            let at = |x: f32, y: f32| bounds.origin + point(px(x * 0.8), px(y * 0.8));
            let mut path = gpui::PathBuilder::stroke(px(1.0));
            let mut line = |points: &[(f32, f32)], closed: bool| {
                if let Some((x, y)) = points.first() { path.move_to(at(*x, *y)); }
                for (x, y) in points.iter().skip(1) { path.line_to(at(*x, *y)); }
                if closed { path.close(); }
            };
            match glyph {
                WindowGlyph::Minimize => line(&[(4.5, 10.5), (15.5, 10.5)], false),
                WindowGlyph::Maximize => line(&[(5.0, 5.0), (15.0, 5.0), (15.0, 15.0), (5.0, 15.0)], true),
                WindowGlyph::Restore => {
                    line(&[(6.5, 5.5), (14.5, 5.5), (14.5, 13.5), (6.5, 13.5)], true);
                    line(&[(5.0, 12.0), (5.0, 4.0), (13.0, 4.0)], false);
                }
                WindowGlyph::Close => {
                    line(&[(5.0, 5.0), (15.0, 15.0)], false);
                    line(&[(15.0, 5.0), (5.0, 15.0)], false);
                }
            }
            if let Ok(path) = path.build() { window.paint_path(path, color); }
        }).size(px(16.0)).flex_none().into_any_element()
    }

    pub(crate) fn caption_controls(
        theme: &Theme,
        window: &Window,
        focus: &CaptionFocus,
        button_width: f32,
        on_action: impl Fn(CaptionAction, &mut Window, &mut App) + 'static,
    ) -> Div {
        caption_controls_with_inset(theme, window, focus, button_width, 0.0, on_action)
    }

    pub(crate) fn caption_controls_with_inset(
        theme: &Theme,
        window: &Window,
        focus: &CaptionFocus,
        button_width: f32,
        close_inset: f32,
        on_action: impl Fn(CaptionAction, &mut Window, &mut App) + 'static,
    ) -> Div {
        let on_action = Rc::new(on_action);
        let button = |id: &'static str, action, glyph, area, label, focus: &FocusHandle| {
            let on_action = on_action.clone();
            let inset = if action == CaptionAction::Close { close_inset } else { 0.0 };
            div().id(id).group(id).relative().w(px(button_width + inset)).h_full().flex_none()
                .flex().items_center().text_color(theme.fg).occlude().track_focus(focus).tab_index(0)
                .child(div().id("caption-button-surface").w(px(button_width)).h(px(TITLEBAR_BUTTON_HEIGHT)).flex_none()
                    .flex().items_center().justify_center().rounded(px(TITLEBAR_BUTTON_RADIUS))
                    .when(focus.is_focused(window), |el| el.border_2().border_color(theme.accent))
                    .group_hover(id, |style| style.bg(rgba(TITLEBAR_HOVER)))
                    .group_active(id, |style| style.bg(rgba(0x80808033)))
                    .child(window_glyph(glyph)))
                // 保留 Windows 对最大化按钮的命中信息；动作仍只由下方点击处理一次。
                .when(cfg!(target_os = "windows"), |el| el.child(div().absolute().inset_0().window_control_area(area)))
                .tooltip(move |window, cx| tooltip(crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_text(label))(window, cx))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_click(move |event: &ClickEvent, window, cx| {
                    if action == CaptionAction::Maximize
                        && matches!(event, ClickEvent::Mouse(click) if click.down.click_count > 1)
                    { return; }
                    on_action(action, window, cx);
                })
        };
        let available = window.window_controls();
        div().flex().h_full().flex_none().tab_group()
            .when(available.minimize, |el| el.child(button("window-minimize", CaptionAction::Minimize, WindowGlyph::Minimize, WindowControlArea::Min, "window.minimize", &focus.minimize)))
            .when_some(focus.maximize.as_ref().filter(|_| available.maximize), |el, focus| {
                let maximized = window.is_maximized();
                el.child(button("window-maximize", CaptionAction::Maximize,
                    if maximized { WindowGlyph::Restore } else { WindowGlyph::Maximize },
                    WindowControlArea::Max, if maximized { "window.restore" } else { "window.maximize" }, focus))
            })
            .child(button("window-close", CaptionAction::Close, WindowGlyph::Close, WindowControlArea::Close, "window.close", &focus.close))
    }
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
pub(crate) use caption::{CaptionAction, CaptionFocus, caption_controls, caption_controls_with_inset};
