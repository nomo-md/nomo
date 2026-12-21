//! 普通拖选只保留起点的输入控件。命中取自当前帧已经排好版的片段，
//! 不为跨过的正文申请窗口，也不根据预估高度猜字节地址。
use super::*;
use crate::ui::text_drag::travel;
use gpui::{
    App, DispatchPhase, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, WeakEntity, point,
};
use std::time::Instant;

pub(super) struct Motion {
    position: Point<Pixels>,
    last_frame: Option<Instant>,
    offset: Pixels,
    rehit: bool,
}

impl DocumentHost {
    fn capturing(&self, pane: usize, id: u64, cx: &App) -> bool {
        self.active_pane == pane
            && !self.hidden
            && !self.closed
            && self.panes.get(pane).is_some_and(|p| p.id == id)
            && self.control.read(cx).pane_dragging()
    }

    pub(super) fn install_selection_listeners(host: &WeakEntity<Self>, pane: usize, id: u64, window: &mut Window) {
        let owner = host.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture
                && event.button == MouseButton::Left
                && let Some(host) = owner.upgrade()
                && host.read(cx).active_pane == pane
                && host.read(cx).selection_motion.is_some()
            {
                host.update(cx, |host, cx| host.cancel_selection_drag(cx));
            }
        });
        let owner = host.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let Some(host) = owner.upgrade().filter(|h| h.read(cx).capturing(pane, id, cx)) else {
                return;
            };
            host.update(cx, |host, cx| {
                if event.pressed_button != Some(MouseButton::Left) || !window.is_window_active() {
                    host.cancel_selection_drag(cx);
                    return;
                }
                if host.selection_motion.as_ref().is_some_and(|m| m.position == event.position) {
                    return;
                }
                let mut motion = host.selection_motion.take().unwrap_or(Motion {
                    position: event.position,
                    last_frame: None,
                    offset: host.panes[pane].scroll.offset().y,
                    rehit: false,
                });
                motion.position = event.position;
                host.update_drag_hit(pane, &mut motion, false, cx);
                // 即使这一点仍在同一个字上，也必须启动越界滚动。
                host.selection_motion = Some(motion);
                cx.notify();
            });
        });
        let owner = host.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                return;
            }
            let Some(host) = owner.upgrade().filter(|h| h.read(cx).capturing(pane, id, cx)) else {
                return;
            };
            host.update(cx, |host, cx| {
                let mut motion = host.selection_motion.take().unwrap_or(Motion {
                    position: event.position,
                    last_frame: None,
                    offset: host.panes[pane].scroll.offset().y,
                    rehit: false,
                });
                motion.position = event.position;
                if !window.is_window_active() || !host.control.focus_handle(cx).is_focused(window) {
                    host.cancel_selection_drag(cx);
                    return;
                }
                let target = host.update_drag_hit(pane, &mut motion, false, cx);
                if host.control.read(cx).transferring() {
                    let drop = host.control.update(cx, |v, cx| v.finish_transfer(cx));
                    if let (Some((at, rect)), Some(target)) = (drop, target) {
                        let copy =
                            if cfg!(target_os = "macos") { event.modifiers.alt } else { event.modifiers.control };
                        let viewport = host.panes[pane].scroll.bounds();
                        let fraction = f32::from(rect.top() - viewport.top()) / f32::from(viewport.size.height);
                        let start = target.read(cx).host.parsed.identity.from_byte;
                        host.transfer_selection(at, copy, start, fraction.clamp(0., 1.), cx);
                    }
                    cx.notify();
                    return;
                }
                if host.control.update(cx, |v, cx| v.finish_selection_drag(event, window, cx)) {
                    return;
                }
                if let Some(target) = target
                    && target != host.control
                {
                    let head = host.selection(cx).head_byte;
                    let id = &target.read(cx).host.parsed.identity;
                    if (id.from_byte..=id.to_byte).contains(&head) && host.promote(&target, cx) {
                        window.focus(&target.focus_handle(cx), cx);
                        host.selection_changed(false, cx);
                        cx.notify();
                    }
                }
            });
        });
    }

    fn cancel_selection_drag(&mut self, cx: &mut Context<Self>) {
        self.selection_motion = None;
        self.control.update(cx, |v, cx| {
            v.end_drag();
            cx.notify();
        });
        cx.notify();
    }

    fn drag_target(&self, pane: usize, position: Point<Pixels>, cx: &App) -> Option<(Entity<NomoMark>, Point<Pixels>)> {
        let state = &self.panes[pane];
        let viewport = &state.viewport;
        let clip = state.scroll.bounds();
        if clip.is_empty() {
            return None;
        }
        let y = position.y.clamp(clip.top(), (clip.bottom() - px(0.5)).max(clip.top()));
        let revision = self.status().revision;
        let end = self.control.read(cx).host.projected_document_length(self.total_bytes);
        let mut best = None;
        for mount in &viewport.mounts {
            let view = mount.view.read(cx);
            let id = &view.host.parsed.identity;
            let active = mount.view == self.control;
            if !active && (id.revision != revision || viewport.dirty || state.stale) {
                continue;
            }
            if !viewport.groups.is_empty()
                && !active
                && !viewport
                    .groups
                    .binary_search_by_key(&id.from_byte, |g| g.from)
                    .is_ok_and(|i| viewport.groups[i].matches_mount(id, false))
            {
                continue;
            }
            let Some(bounds) = view.content_bounds() else {
                continue;
            };
            if (y < bounds.top() && id.from_byte != 0) || (y >= bounds.bottom() && id.to_byte != end) {
                continue;
            }
            let mut distance = px(0.);
            if view.host.parsed.context.code_slice.is_some() {
                let Some((_, _, visible)) = view.visible_review_layout() else {
                    continue;
                };
                if y < visible.top() || y >= visible.bottom() {
                    continue;
                }
                distance = (position.x - position.x.clamp(visible.left(), visible.right())).abs();
            }
            if best.as_ref().is_none_or(|(d, _)| distance < *d) {
                best = Some((distance, mount.view.clone()));
            }
        }
        best.map(|(_, v)| (v, point(position.x, y)))
    }

    fn update_drag_hit(
        &mut self,
        pane: usize,
        motion: &mut Motion,
        force: bool,
        cx: &mut Context<Self>,
    ) -> Option<Entity<NomoMark>> {
        let scrolled = force || motion.rehit || motion.offset != self.panes[pane].scroll.offset().y;
        motion.offset = self.panes[pane].scroll.offset().y;
        motion.rehit = true;
        let transfer = self.control.read(cx).transferring();
        if transfer {
            self.control.update(cx, |v, _| v.update_transfer(motion.position, None));
        }
        let Some((target, point)) = self.drag_target(pane, motion.position, cx) else {
            self.schedule_pane(pane, 16, cx);
            return None;
        };
        let hit = target.read(cx).drag_hit(point, self.control.read(cx).drag_kind())?;
        motion.rehit = false;
        if transfer {
            let drop = self.panes[pane]
                .scroll
                .bounds()
                .contains(&motion.position)
                .then(|| target.read(cx).caret_bounds(hit.byte))
                .flatten()
                .map(|(_, rect)| (hit.byte, rect));
            self.control.update(cx, |v, _| v.update_transfer(motion.position, drop));
        } else {
            self.control.update(cx, |v, cx| v.extend_drag_at(motion.position, hit, scrolled, cx));
        }
        Some(target)
    }

    pub(super) fn advance_selection_drag(&mut self, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        if pane != self.active_pane {
            return;
        }
        if !self.control.read(cx).pane_dragging() {
            self.selection_motion = None;
            return;
        }
        if self.hidden
            || self.closed
            || !window.is_window_active()
            || !window.is_visible()
            || !self.control.focus_handle(cx).is_focused(window)
        {
            self.cancel_selection_drag(cx);
            return;
        }
        let Some(mut motion) = self.selection_motion.take() else {
            return;
        };
        let scroll = self.panes[pane].scroll.clone();
        if motion.rehit || motion.offset != scroll.offset().y {
            self.update_drag_hit(pane, &mut motion, true, cx);
        }
        let now = Instant::now();
        let dt = motion.last_frame.map_or(1.0 / 60.0, |last| now.duration_since(last).as_secs_f32());
        let pos = motion.position;
        let mut moved = false;
        if let Some((target, _)) = self.drag_target(pane, pos, cx) {
            let view = target.read(cx);
            if view.host.parsed.context.code_slice.is_some() {
                let at = view.host.parsed.identity.from_byte;
                if let Some(bounds) = view.content_bounds() {
                    let dx = travel(pos.x.into(), bounds.left().into(), bounds.right().into(), dt);
                    if dx != 0. {
                        moved = self.move_code(pane, at, dx, 0., cx);
                    }
                }
            } else {
                moved = target.update(cx, |v, cx| v.scroll_drag_item(pos, dt, cx));
            }
            if moved {
                motion.rehit = true;
            }
        }
        let bounds = scroll.bounds();
        let delta = travel(pos.y.into(), bounds.top().into(), bounds.bottom().into(), dt);
        if !moved && delta != 0. {
            let old = scroll.offset();
            let y = (old.y - px(delta)).clamp(-scroll.max_offset().y.max(px(0.)), px(0.));
            if y != old.y {
                scroll.set_offset(point(old.x, y));
                self.panes[pane].reveal_selection = false;
                self.request_pane_sync(pane);
                self.schedule_pane(pane, 16, cx);
                moved = true;
            }
        }
        motion.last_frame = moved.then_some(now);
        self.selection_motion = Some(motion);
        if moved {
            window.request_animation_frame();
        }
    }
}
