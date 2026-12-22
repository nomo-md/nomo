//! 普通输入框的窗口级拖选。单击以插入点为锚，双击和三击保留原词或原段。
use super::*;
use crate::{layout::TextLayout, ui::text_drag::travel};
use gpui::{DispatchPhase, MouseMoveEvent, MouseUpEvent};
use std::time::Instant;

pub(super) struct FieldDrag {
    initial: Range<usize>,
    clicks: usize,
    position: Point<Pixels>,
    last: Option<Instant>,
    moved: bool,
}

impl TextField {
    fn hit_layout(&self, position: Point<Pixels>) -> Option<(&TextLayout, f32, f32)> {
        let delta = position - self.last_bounds?.origin;
        if let Some(rows) = &self.multiline {
            Some((rows.current(&self.content)?, delta.x.into(), f32::from(delta.y) + rows.scroll))
        } else {
            let line = self.last_layout.as_ref().filter(|line| line.matches(self))?;
            Some((&line.layout, (delta.x + self.scroll_x).into(), 0.))
        }
    }

    pub(super) fn mouse_offset(&self, position: Point<Pixels>) -> Option<(usize, bool)> {
        if self.content.is_empty() {
            return Some((0, false));
        }
        let (layout, x, y) = self.hit_layout(position)?;
        let at = layout.offset_at(x, y);
        let upstream = layout.line_for_offset(at) > (y / layout.line_height).floor().max(0.) as usize;
        Some((self.content_offset(at), upstream))
    }

    fn unit(&self, position: Point<Pixels>, clicks: usize) -> Option<Range<usize>> {
        if self.content.is_empty() || self.password {
            return Some(0..self.content.len());
        }
        let (layout, x, y) = self.hit_layout(position)?;
        if clicks == 2 {
            return Some(layout.word_at(x, y));
        }
        if self.multiline.is_none() {
            return Some(0..self.content.len());
        }
        let at = layout.offset_at(x, y);
        let start = self.content[..at].rfind('\n').map_or(0, |i| i + 1);
        let end = self.content[at..].find('\n').map_or(self.content.len(), |i| at + i + 1);
        Some(start..end)
    }

    pub(super) fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if self.is_composing() {
            return;
        }
        let position = event.position;
        let clicks = if event.modifiers.shift { 1 } else { event.click_count };
        let initial = if clicks >= 2 {
            let Some(unit) = self.unit(position, clicks) else {
                return;
            };
            self.activity();
            self.selected = unit.clone();
            self.reversed = false;
            cx.notify();
            unit
        } else {
            let (at, upstream) = self.mouse_offset(position).unwrap_or((self.content.len(), false));
            let anchor = if !event.modifiers.shift {
                at
            } else if self.reversed {
                self.selected.end
            } else {
                self.selected.start
            };
            self.go(at, event.modifiers.shift, cx);
            self.upstream = upstream;
            anchor..anchor
        };
        self.drag = Some(FieldDrag { initial, clicks, position, last: None, moved: false });
    }

    fn update_drag(&mut self, position: Point<Pixels>, scroll: bool, cx: &mut Context<Self>) {
        let Some(d) = self.drag.as_ref() else {
            return;
        };
        if !scroll && position == d.position {
            return;
        }
        let initial = d.initial.clone();
        let (range, reversed, upstream) = if d.clicks >= 2 {
            let Some(target) = self.unit(position, d.clicks) else {
                return;
            };
            let (range, rev) = through(initial, target);
            (range, rev, false)
        } else {
            let Some((at, upstream)) = self.mouse_offset(position) else {
                return;
            };
            let anchor = initial.start;
            (at.min(anchor)..at.max(anchor), at < anchor, upstream)
        };
        if !scroll && let Some(d) = &mut self.drag {
            d.position = position;
            d.moved = true;
        }
        if self.selected == range && self.reversed == reversed && self.upstream == upstream {
            return;
        }
        self.activity();
        self.selected = range;
        self.reversed = reversed;
        self.upstream = upstream;
        cx.notify();
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            self.blink.reset();
            cx.notify();
        }
    }

    pub(super) fn panning(&self) -> bool {
        self.drag.as_ref().is_some_and(|d| d.last.is_some())
    }
    fn advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) || !window.is_window_active() || !window.is_visible() {
            self.end_drag(cx);
            return;
        }
        let (Some(d), Some(b)) = (&mut self.drag, self.last_bounds) else {
            return;
        };
        if !d.moved {
            return;
        }
        let multi = self.multiline.is_some();
        let now = Instant::now();
        let dt = d.last.map_or(1. / 60., |old| now.duration_since(old).as_secs_f32());
        let mut point = d.position;
        let (pos, start, end) = if multi { (point.y, b.top(), b.bottom()) } else { (point.x, b.left(), b.right()) };
        let step = travel(pos.into(), start.into(), end.into(), dt);
        if step == 0. {
            d.last = None;
            return;
        }
        d.last = Some(now);
        let (old, max) = if let Some(rows) = &self.multiline {
            let Some(l) = rows.current(&self.content) else {
                return;
            };
            (rows.scroll, (l.height() - f32::from(b.size.height)).max(0.))
        } else {
            let Some(l) = &self.last_layout else {
                return;
            };
            (self.scroll_x.into(), (l.layout.max_hit_width() - f32::from(b.size.width) + 2.).max(0.))
        };
        let next = (old + step).clamp(0., max);
        if (next - old).abs() < 0.001 {
            return;
        }
        if let Some(rows) = &mut self.multiline {
            rows.scroll = next;
            point.y = pos.clamp(start, (end - px(0.01)).max(start));
        } else {
            self.scroll_x = px(next);
            point.x = pos.clamp(start, (end - px(0.01)).max(start));
        }
        self.update_drag(point, true, cx);
        window.request_animation_frame();
    }
}

fn through(initial: Range<usize>, target: Range<usize>) -> (Range<usize>, bool) {
    if target.start < initial.start {
        (target.start..initial.end, true)
    } else {
        (initial.start..initial.end.max(target.end), false)
    }
}

pub(super) fn capture(field: &Entity<TextField>, window: &mut Window, cx: &mut App) {
    if field.read(cx).drag.is_some() {
        field.update(cx, |v, cx| v.advance(window, cx));
    }
    let weak = field.downgrade();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture {
            return;
        }
        let Some(field) = weak.upgrade().filter(|v| v.read(cx).drag.is_some()) else {
            return;
        };
        field.update(cx, |v, cx| {
            if event.pressed_button != Some(MouseButton::Left)
                || !v.focus.is_focused(window)
                || !window.is_window_active()
            {
                v.end_drag(cx);
            } else {
                v.update_drag(event.position, false, cx);
                if v.last_bounds.is_some_and(|b| !b.contains(&event.position)) {
                    cx.notify();
                }
            }
        });
    });
    let weak = field.downgrade();
    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
            return;
        }
        let Some(field) = weak.upgrade().filter(|v| v.read(cx).drag.is_some()) else {
            return;
        };
        field.update(cx, |v, cx| {
            if window.is_window_active() && v.focus.is_focused(window) {
                v.update_drag(event.position, false, cx);
            }
            v.end_drag(cx);
        });
    });
}

#[test]
fn field_double_click_drag_can_reverse_and_shrink() {
    assert_eq!(through(6..12, 4..6), (4..12, true));
    assert_eq!(through(6..12, 6..12), (6..12, false));
    assert_eq!(through(6..12, 13..20), (6..20, false));
}
