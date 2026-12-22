//! Mounts bounded code windows inside one logical card in a semantic pane.
use super::*;
use crate::nomo_mark::code_projection::{Config, Run};
use gpui::{Bounds, DispatchPhase, HitboxBehavior, MouseButton, Pixels, ScrollEvent, canvas, point, size};
use std::collections::BTreeMap;

impl DocumentHost {
    pub(super) fn sync_code_projection(&mut self, window: &Window, cx: &mut Context<Self>) {
        let settings = cx.global::<crate::settings::Settings>();
        let metrics = settings.metrics().into();
        let (lines, line_numbers) = (settings.code_preview_lines, settings.code_line_numbers);
        let window_height = f32::from(window.viewport_size().height);
        let revision = self.status().revision;
        for pane in &mut self.panes {
            let width = f32::from(pane.scroll.bounds().size.width).max(1.0);
            let config = Config {
                lines,
                metrics,
                window_height,
                width,
                revision,
                line_numbers,
                semantic: pane.mode == ViewMode::Semantic,
            };
            let vp = &mut pane.viewport;
            if vp.code.dirty || vp.code.config != Some(config) {
                let starts: Vec<_> = vp
                    .groups
                    .iter()
                    .filter_map(|g| g.code_part.filter(|s| s.preceding_bytes == 0).map(|_| g.from))
                    .collect();
                let states = if starts.is_empty() || !config.semantic {
                    Default::default()
                } else {
                    match self.port.code_view_states_at(revision, &starts) {
                        Ok(states) => states,
                        Err(ControlError::Stale) => continue,
                        Err(error) => {
                            pane.load_error = Some(error.to_string());
                            continue;
                        }
                    }
                };
                vp.code.rebuild(&vp.groups, &mut vp.heights, config, &states);
            }
            for mount in &vp.mounts {
                let view = mount.view.read(cx);
                if view.host.parsed.context.code_slice.is_none() {
                    continue;
                }
                let from = view.host.parsed.identity.from_byte;
                let clip = vp
                    .groups
                    .binary_search_by_key(&from, |g| g.from)
                    .ok()
                    .map(|i| vp.code.clip(&vp.groups[i], i))
                    .unwrap_or_default();
                if view.slice_can_expand != clip.toggle
                    || view.slice_body_skip != clip.body_skip
                    || view.horizontal_code_fragment != clip.horizontal_fragment
                    || view.slice_x != clip.x
                {
                    mount.view.update(cx, |view, cx| view.set_code_slice_clip(clip, cx));
                }
            }
        }
    }

    pub(super) fn move_code(&mut self, pane: usize, start: u64, dx: f32, dy: f32, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.panes.get_mut(pane) else {
            return false;
        };
        let vp = &mut state.viewport;
        let Ok(i) = vp.groups.binary_search_by_key(&start, |g| g.from) else {
            return false;
        };
        let Some(run) = vp.code.run_mut(&vp.groups[i]) else {
            return false;
        };
        if !run.scroll(dx, dy, &mut vp.heights) {
            return false;
        }
        state.reveal_selection = false;
        self.schedule_pane(pane, 0, cx);
        cx.notify();
        true
    }

    pub(super) fn reveal_code_slice(&mut self, pane: usize, cx: &mut Context<Self>) -> bool {
        let state = &mut self.panes[pane];
        let view = state.control.read(cx);
        if view.host.parsed.context.code_slice.is_none() {
            return false;
        }
        let vp = &mut state.viewport;
        let Ok(i) = vp.groups.binary_search_by_key(&view.host.parsed.identity.from_byte, |g| g.from) else {
            return false;
        };
        let search = self.queries.search.hit == Some((view.host.parsed.identity.revision, view.host.selection));
        let Some(bounds) = view.code_reveal_bounds(search) else {
            return false;
        };
        let Some(run) = vp.code.run_mut(&vp.groups[i]) else {
            return false;
        };
        if !run.reveal(i, bounds, search, &mut vp.heights) {
            return false;
        }
        self.schedule_pane(pane, 0, cx);
        cx.notify();
        true
    }

    pub(super) fn code_mounts(
        &self,
        pane: usize,
        ready: Vec<(usize, bool, gpui::AnyElement)>,
        cx: &Context<Self>,
    ) -> Vec<(usize, usize, gpui::AnyElement)> {
        let vp = &self.panes[pane].viewport;
        let mut cards = BTreeMap::<usize, Vec<(usize, bool, gpui::AnyElement)>>::new();
        let mut mounts = Vec::new();
        for (index, active, element) in ready {
            if let Some(run) = vp.code.run(&vp.groups[index]).filter(|run| (run.first..run.end).contains(&index)) {
                cards.entry(run.first).or_default().push((index, active, element));
            } else {
                mounts.push((index, index + 1, element));
            }
        }
        for (first, views) in cards {
            let run = vp.code.run(&vp.groups[first]).unwrap();
            let start = vp.groups[first].from;
            let top = vp.heights.top(first);
            let total = vp.heights.top(run.end) - top;
            let theme = cx.global::<Theme>();
            let config = vp.code.config.unwrap();
            let zoom = config.metrics.zoom;
            let mut card = div().relative().w_full().min_w_0().flex_shrink_0().h(px(total));
            let mut line_backgrounds = std::collections::BTreeSet::new();
            for (index, active, mount) in views {
                let fragment = run.fragment(index);
                let row = fragment.map_or(index, |(row, _, _)| row);
                let clip = run.clip(row);
                let footer = if row == run.last_visible() { run.footer() } else { 0.0 };
                let height = (vp.heights.height(row) - footer).max(0.0);
                if height == 0.0 && !active {
                    continue;
                }
                if fragment.is_some() && line_backgrounds.insert(row) {
                    card = card.child(
                        div()
                            .absolute()
                            .w_full()
                            .h(px(height))
                            .top(px(vp.heights.top(row) - top))
                            .bg(theme.code_bg)
                            .border_x_1()
                            .border_color(theme.code_border),
                    );
                    if config.line_numbers {
                        let number = vp.groups[row].code_part.unwrap().line_offset + 1;
                        card = card.child(
                            div()
                                .absolute()
                                .left_0()
                                .top(px(vp.heights.top(row) - top - clip.top))
                                .w(px((run.line_gutter(row) - 20.0 * zoom).max(1.0)))
                                .text_right()
                                .line_height(px(config.metrics.line_height()))
                                .text_size(px(config.metrics.font_size()))
                                .font_family(
                                    crate::theme::font_for(crate::theme::Family::Code, false, false).family,
                                )
                                .text_color(crate::layout::ColorRole::CodeLineNumber.resolve(theme))
                                .child(number.to_string()),
                        );
                    }
                }
                let child = div().absolute().w_full().top(px(-clip.top)).child(mount);
                let area = div()
                    .absolute()
                    .left_0()
                    .w_full()
                    .top(px(vp.heights.top(row) - top))
                    .h(px(height))
                    .overflow_hidden();
                // Overlapping visible parts of a long physical line must hit only their own text.
                if let Some((_, left, width)) = fragment {
                    let leading = left.max(0.0);
                    let gutter = run.line_gutter(row);
                    let piece_width = (left + width - leading).min(run.width() - gutter - leading).max(0.0);
                    card =
                        card.child(area.left(px(leading + gutter)).w(px(piece_width + 2.0 * zoom)).child(child));
                } else {
                    card = card.child(area.child(child));
                }
            }
            let gap = run.paragraph_gap();
            if run.folded() {
                card = card.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(px(gap))
                        .h(px(run.footer() - gap))
                        .rounded_b(px(8.0 * zoom))
                        .bg(theme.code_bg)
                        .border_x_1()
                        .border_b_1()
                        .border_color(theme.code_border),
                );
            }
            if run.x_range() > 0.5 {
                card = card.child(
                    self.code_track(pane, start, false, run, cx)
                        .absolute()
                        .left(px(6.0 * zoom))
                        .right(px(6.0 * zoom))
                        .bottom(px(gap + zoom))
                        .h(px(11.0 * zoom)),
                );
            }
            if run.y_range() > 0.5 {
                card = card.child(
                    self.code_track(pane, start, true, run, cx)
                        .absolute()
                        .right(px(zoom))
                        .top(px(run.header()))
                        .h(px(run.body_height()))
                        .w(px(11.0 * zoom)),
                );
            }
            let mut element = card
                .overflow_hidden()
                .on_scroll(cx.listener(move |host, event: &ScrollEvent, _, cx| {
                    if event.modifiers.control || event.modifiers.platform {
                        return;
                    }
                    let delta = event.delta.pixel_delta(px(20.0));
                    let dx = if event.modifiers.shift && delta.x.abs() < px(0.01) { delta.y } else { delta.x };
                    let dy = if event.modifiers.shift { px(0.0) } else { delta.y };
                    if host.move_code(pane, start, -f32::from(dx), -f32::from(dy), cx) {
                        cx.stop_propagation();
                    }
                }))
                .into_any_element();
            // 卡片及各个分片都会裁切自身。围栏行号必须在卡片外绘制一次。
            if self.number_gutter > 0.0 {
                let first_line = vp.mounts.iter().find_map(|m| {
                    let view = m.view.read(cx);
                    (view.host.parsed.identity.from_byte == start).then_some(view.line_origin.first)
                }).unwrap_or_else(|| vp.body_index.as_ref().map_or(vp.groups[first].lines.start, |body| body.first(first)));
                let label = canvas(|_, _, _| (), move |bounds, _, window, cx| {
                    crate::nomo_mark::line_numbers::paint_fence(first_line, bounds, window, cx);
                }).absolute().top_0().left_0().w_full().h(px(run.header()));
                element = div().relative().w_full().min_w_0().flex_shrink_0().h(px(total))
                    .child(element).child(label).into_any_element();
            }
            mounts.push((first, run.end, element));
        }
        mounts
    }

    fn code_track(
        &self,
        pane: usize,
        start: u64,
        vertical: bool,
        run: &Run,
        cx: &Context<Self>,
    ) -> impl gpui::Styled + IntoElement + use<> {
        let owner = cx.entity().downgrade();
        let range = if vertical { run.y_range() } else { run.x_range() };
        let offset = if vertical { run.y } else { run.x };
        let color = cx.global::<Theme>().scrollbar;
        canvas(
            move |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::BlockMouseExceptScroll),
            move |bounds, hitbox, window, _| {
                let coordinate = move |p: gpui::Point<Pixels>| {
                    f32::from(if vertical { p.y - bounds.top() } else { p.x - bounds.left() })
                };
                let length = f32::from(if vertical { bounds.size.height } else { bounds.size.width });
                if length < 1.0 {
                    return;
                }
                let thumb = (length * length / (length + range)).clamp(length.min(8.0), length);
                let track = (length - thumb).max(1.0);
                let position = offset / range * track;
                let rect = if vertical {
                    Bounds::new(
                        bounds.origin + point(px(2.0), px(position)),
                        size((bounds.size.width - px(4.0)).max(px(1.0)), px(thumb)),
                    )
                } else {
                    Bounds::new(
                        bounds.origin + point(px(position), px(2.0)),
                        size(px(thumb), (bounds.size.height - px(4.0)).max(px(1.0))),
                    )
                };
                crate::layout::paint_box(rect, color, 3.0, None, window);
                window.set_cursor_style(gpui::CursorStyle::OpenHand, &hitbox);
                let pressed = owner.clone();
                window.on_mouse_event(move |event: &gpui::MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble
                        || event.button != MouseButton::Left
                        || !hitbox.is_hovered(window)
                    {
                        return;
                    }
                    let _ = pressed.update(cx, |host, cx| {
                        let Some(state) = host.panes.get_mut(pane) else {
                            return;
                        };
                        let pos = coordinate(event.position);
                        let grab = if (position..=position + thumb).contains(&pos) {
                            pos - position
                        } else {
                            thumb / 2.0
                        };
                        state.viewport.code_drag = Some((start, vertical, grab));
                        let delta = ((pos - grab) / track).clamp(0.0, 1.0) * range - offset;
                        host.move_code(
                            pane,
                            start,
                            if vertical { 0.0 } else { delta },
                            if vertical { delta } else { 0.0 },
                            cx,
                        );
                        cx.stop_propagation();
                    });
                });
                let moved = owner.clone();
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let _ = moved.update(cx, |host, cx| {
                        let Some(state) = host.panes.get_mut(pane) else {
                            return;
                        };
                        let Some((key, axis, grab)) = state.viewport.code_drag else {
                            return;
                        };
                        if key != start || axis != vertical {
                            return;
                        }
                        if event.pressed_button != Some(MouseButton::Left) {
                            state.viewport.code_drag = None;
                            return;
                        }
                        let delta = ((coordinate(event.position) - grab) / track).clamp(0.0, 1.0) * range - offset;
                        host.move_code(
                            pane,
                            start,
                            if vertical { 0.0 } else { delta },
                            if vertical { delta } else { 0.0 },
                            cx,
                        );
                        cx.stop_propagation();
                    });
                });
                let released = owner.clone();
                window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                        let _ = released.update(cx, |host, _| {
                            if let Some(state) = host.panes.get_mut(pane) {
                                state.viewport.code_drag = None;
                            }
                        });
                    }
                });
            },
        )
    }
}
