use super::CaptionFocus;
use gpui::{InteractiveElement, MouseButton, Window, div, prelude::*, px};

/// 等指针实际移动后才把手势交给合成器，使两次原地点击仍能最大化或还原。
pub(crate) fn titlebar_drag<E: InteractiveElement>(bar: E, focus: &CaptionFocus, allow_maximize: bool) -> E {
    let down = focus.drag_origin.clone();
    let moved = down.clone();
    let up = down.clone();
    let up_out = down.clone();
    bar.on_mouse_down(MouseButton::Left, move |event, window, _| {
        if event.click_count == 2 && allow_maximize && window.window_controls().maximize {
            down.set(None);
            window.zoom_window();
        } else {
            down.set(Some(event.position));
        }
    })
    .on_mouse_move(move |event, window, _| {
        if event.pressed_button != Some(MouseButton::Left) {
            moved.set(None);
        } else if moved.get().is_some_and(|start| (event.position - start).magnitude() > 2.0) {
            moved.set(None);
            window.start_window_move();
        }
    })
    .on_mouse_up(MouseButton::Left, move |_, _, _| up.set(None))
    .on_mouse_up_out(MouseButton::Left, move |_, _, _| up_out.set(None))
}

pub(crate) fn resize_edges(window: &Window) -> Vec<gpui::AnyElement> {
    use gpui::{CursorStyle as Cursor, Decorations, ResizeEdge as Edge};
    let Decorations::Client { tiling } = window.window_decorations() else { return Vec::new(); };
    if window.is_maximized() || window.is_fullscreen() { return Vec::new(); }
    // 仅拦截可调整的边缘；平铺侧与最大化窗口交给合成器。
    [
        (Edge::Top, !tiling.top, Cursor::ResizeUpDown),
        (Edge::Bottom, !tiling.bottom, Cursor::ResizeUpDown),
        (Edge::Left, !tiling.left, Cursor::ResizeLeftRight),
        (Edge::Right, !tiling.right, Cursor::ResizeLeftRight),
        (Edge::TopLeft, !tiling.top && !tiling.left, Cursor::ResizeUpLeftDownRight),
        (Edge::BottomRight, !tiling.bottom && !tiling.right, Cursor::ResizeUpLeftDownRight),
        (Edge::TopRight, !tiling.top && !tiling.right, Cursor::ResizeUpRightDownLeft),
        (Edge::BottomLeft, !tiling.bottom && !tiling.left, Cursor::ResizeUpRightDownLeft),
    ].into_iter().enumerate().filter(|(_, (_, enabled, _))| *enabled).map(|(index, (edge, _, cursor))| {
        let region = div().id(("window-resize", index)).absolute().cursor(cursor).occlude();
        let region = match edge {
            Edge::Top => region.top_0().left(px(6.0)).right(px(6.0)).h(px(5.0)),
            Edge::Bottom => region.bottom_0().left(px(6.0)).right(px(6.0)).h(px(5.0)),
            Edge::Left => region.left_0().top(px(6.0)).bottom(px(6.0)).w(px(5.0)),
            Edge::Right => region.right_0().top(px(6.0)).bottom(px(6.0)).w(px(5.0)),
            Edge::TopLeft => region.top_0().left_0().size(px(6.0)),
            Edge::TopRight => region.top_0().right_0().size(px(6.0)),
            Edge::BottomLeft => region.bottom_0().left_0().size(px(6.0)),
            Edge::BottomRight => region.bottom_0().right_0().size(px(6.0)),
        };
        region.on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation(); window.start_window_resize(edge);
        }).into_any_element()
    }).collect()
}
