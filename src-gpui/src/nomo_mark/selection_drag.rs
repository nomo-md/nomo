//! 指针命中在目标片段完成，拖选方向与手势状态始终由起点持有。
use super::*;
use crate::ui::text_drag::travel;

pub(crate) struct DragHit {
    pub byte: u64,
    pub line: Option<Range<u64>>,
    pub upstream: bool,
}

impl NomoMark {
    #[cfg(all(test, windows))]
    pub(in crate::nomo_mark) fn test_drag_to(&mut self, target: u64, cx: &mut Context<Self>) {
        self.begin_selection_drag(point(px(0.), px(0.)), None);
        let hit = DragHit { byte: target, line: None, upstream: false };
        self.extend_drag_at(point(px(0.), px(30.)), hit, false, cx);
        self.end_drag();
    }
    pub(in crate::nomo_mark) fn dragging_selection(&self) -> bool {
        self.host.interaction.dragging && self.horizontal_drag.is_none() && self.code_scroll_drag.is_none()
    }
    pub(in crate::nomo_mark) fn pane_dragging(&self) -> bool {
        self.windowed_navigation && self.dragging_selection()
    }
    pub(in crate::nomo_mark) fn dragging_lines(&self) -> bool { self.gutter_drag.is_some() }

    pub(in crate::nomo_mark) fn drag_hit(&self, position: Point<Pixels>, lines: bool) -> Option<DragHit> {
        let mut at = self.hit(position)?;
        let layout = self.layout.as_ref()?;
        if self.effective_mode() == ViewMode::Semantic {
            at = self.host.parsed.styles.nearest_caret(at, |p| layout.nearest_caret(p)).unwrap_or(at);
        }
        let y = f32::from(position.y - self.bounds?.top());
        let upstream = layout.caret_at(at).is_some_and(|(_, top, _)| y < top);
        let base = self.host.parsed.identity.from_byte;
        let line = if lines {
            self.gutter_line(position.y).map(|r| base + r.start as u64..base + r.end as u64)
        } else { None };
        Some(DragHit { byte: base + at as u64, line, upstream })
    }

    pub(super) fn extend_drag_selection(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.dragging_selection() && let Some(hit) = self.drag_hit(position, self.dragging_lines()) {
            self.extend_drag_at(position, hit, false, cx);
        }
    }

    pub(in crate::nomo_mark) fn extend_drag_at(
        &mut self, position: Point<Pixels>, hit: DragHit, scrolled: bool, cx: &mut Context<Self>,
    ) {
        if !self.dragging_selection() || (!scrolled && self.last_drag_position == Some(position)) { return; }
        if self.multi_click_drag_pending && let Some(origin) = self.last_drag_position {
            let delta = position - origin;
            if delta.x.abs().max(delta.y.abs()) < px(4.0) { return; }
            self.multi_click_drag_pending = false;
        }
        self.last_drag_position = Some(position);
        if self.gutter_drag.is_some() {
            self.extend_gutter_selection(position, &hit, cx);
            return;
        }
        let implicit = self.active_implicit_cell();
        if implicit.is_some() && implicit == self.implicit_cell_at(position) { return; }
        let selection = DocumentSelection { anchor_byte: self.host.selection.anchor_byte, head_byte: hit.byte };
        if selection == self.host.selection && implicit.is_none() { return; }
        if let Some(table_at) = self.table_drag_anchor.map(|(table, ..)| table)
            .or_else(|| implicit.map(|cell| cell.anchor(&self.host.parsed.source))) {
            self.host.interaction.begin_table_drag(&self.host.parsed, table_at);
        }
        self.select_with_reveal(selection, false, None, cx);
        self.upstream_caret = hit.upstream.then_some(hit.byte);
        let id = &self.host.parsed.identity;
        if let Some((table, row, column)) = self.table_drag_anchor
            && (id.from_byte..=id.to_byte).contains(&hit.byte)
            && let Some((target, r, c)) = self.table_cell_at((hit.byte - id.from_byte) as usize)
            && table == target && (row, column) != (r, c) {
            self.cell_selection = Some(table_clipboard::CellSelection {
                identity: id.clone(), table, anchor: (row, column), head: (r, c),
            });
        }
    }

    pub(in crate::nomo_mark) fn scroll_drag_item(
        &mut self, position: Point<Pixels>, dt: f32, cx: &mut Context<Self>,
    ) -> bool {
        let (Some(bounds), Some(layout)) = (self.content_bounds(), &self.layout) else { return false; };
        let x = f32::from(position.x - bounds.left());
        let y = f32::from(position.y - bounds.top());
        let base = self.host.parsed.identity.from_byte;
        for item in &layout.items {
            match item {
                DisplayItem::Horizontal { x: left, y: top, w, h, content_width, offset, source, .. }
                    if y >= *top && y < top+h => {
                    let next = (offset.get() + travel(x, *left, left+w, dt)).clamp(0., (content_width-w).max(0.));
                    if next == offset.get() { continue; }
                    offset.set(next);
                    self.host.interaction.horizontal_offsets.insert(base+source.start as u64, next);
                }
                DisplayItem::CodeBody { x: left, y: top, w, h, source, body }
                    if self.host.parsed.context.code_slice.is_none() && y >= top-12. && y < top+h+12. => {
                    let old = body.offset.get();
                    let dx = if y >= *top && y < top+h { travel(x, *left, left+w, dt) } else { 0. };
                    let dy = if x >= *left && x < left+w { travel(y, *top, top+h, dt) } else { 0. };
                    let next = body.clamp_offset(*w, *h, (old.0+dx, old.1+dy));
                    if next == old { continue; }
                    body.offset.set(next);
                    self.host.interaction.code_offsets.insert(base+source.start as u64, next);
                }
                _ => continue,
            }
            cx.notify();
            return true;
        }
        false
    }
}
