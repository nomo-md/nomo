//! 指针命中在目标片段完成，拖选方向与手势状态始终由起点持有。
use super::*;
use crate::ui::text_drag::travel;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Granularity {
    Character,
    Word,
    Paragraph,
    Gutter,
}

#[derive(Clone, Copy)]
pub(super) struct Unit {
    pub selection: DocumentSelection,
    // 只在窗口截断逻辑行时，松手后用会话补全首尾。
    pub before: bool,
    pub after: bool,
}

impl Unit {
    fn through(self, target: Self) -> Self {
        let initial = self.selection.range();
        let other = target.selection.range();
        if other.start < initial.start {
            Self {
                selection: DocumentSelection { anchor_byte: initial.end, head_byte: other.start },
                before: target.before,
                after: self.after,
            }
        } else if other.end > initial.end {
            Self {
                selection: DocumentSelection { anchor_byte: initial.start, head_byte: other.end },
                before: self.before,
                after: target.after,
            }
        } else {
            self
        }
    }
}

/// 这些控件也是可选择的正文。只有一次完整的点击才执行副作用。
pub(super) enum Press {
    Link { target: String, rect: Bounds<Pixels>, modifier: bool },
    Task { from: u64, checked: bool, rect: Bounds<Pixels> },
    Enter(usize),
    Object(Range<usize>, crate::nomo_mark::widgets::ObjectKind),
}

#[derive(Clone, Copy)]
struct Transfer {
    pressed: usize,
    revision: u64,
    moving: bool,
    target: Option<(u64, Caret)>,
    keep_selection: bool,
}

pub(super) struct Drag {
    transfer: Option<Transfer>,
    pending: Option<Press>,
    whole: bool,
    last: Point<Pixels>,
    threshold: bool,
    kind: Granularity,
    initial: Unit,
    current: Unit,
}

impl Drag {
    pub(super) fn new(position: Point<Pixels>, selection: DocumentSelection) -> Self {
        let initial = Unit { selection, before: false, after: false };
        Self {
            transfer: None,
            pending: None,
            whole: false,
            last: position,
            threshold: false,
            kind: Granularity::Character,
            initial,
            current: initial,
        }
    }

    pub(super) fn set_unit(&mut self, kind: Granularity, initial: Unit) {
        self.kind = kind;
        self.initial = initial;
        self.current = initial;
        self.threshold = true;
    }

    pub(super) fn completion(&self) -> Option<(bool, bool)> {
        (self.current.before || self.current.after).then_some((self.current.before, self.current.after))
    }

    fn extend(&mut self, position: Point<Pixels>, hit: &DragHit, scrolled: bool) -> Option<DocumentSelection> {
        if !scrolled && self.last == position {
            return None;
        }
        if self.threshold {
            let delta = position - self.last;
            if delta.x.abs().max(delta.y.abs()) < px(4.0) {
                return None;
            }
            self.threshold = false;
            self.pending = None;
        }
        self.last = position;
        self.current = if let Some(unit) = hit.unit {
            self.initial.through(unit)
        } else if self.whole {
            self.initial.through(Unit { selection: DocumentSelection::caret(hit.byte), before: false, after: false })
        } else {
            Unit {
                selection: DocumentSelection { anchor_byte: self.initial.selection.anchor_byte, head_byte: hit.byte },
                before: false,
                after: false,
            }
        };
        Some(self.current.selection)
    }
}

pub(crate) struct DragHit {
    pub byte: u64,
    pub line: Option<Range<u64>>,
    unit: Option<Unit>,
    pub upstream: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(start: u64, end: u64) -> Unit {
        Unit { selection: DocumentSelection { anchor_byte: start, head_byte: end }, before: false, after: false }
    }

    #[test]
    fn multi_click_drag_retains_the_starting_unit_and_reverses_across_fragments() {
        for kind in [Granularity::Word, Granularity::Paragraph] {
            let start = unit(120, 130);
            let mut drag = Drag::new(point(px(20.), px(20.)), start.selection);
            drag.set_unit(kind, start);
            let mut extend = |x: f32, unit: Unit| {
                let hit = DragHit { byte: unit.selection.anchor_byte, unit: Some(unit), line: None, upstream: false };
                drag.extend(point(px(x), px(20.)), &hit, false)
            };
            assert_eq!(extend(22., unit(130, 132)), None);
            assert_eq!(extend(35., unit(135, 144)), Some(unit(120, 144).selection));
            assert_eq!(extend(5., unit(6, 9)), Some(unit(130, 6).selection));
            assert_eq!(extend(20., start), Some(start.selection));
            assert_eq!(extend(55., unit(1 << 35, (1 << 35) + 10)), Some(unit(120, (1 << 35) + 10).selection));
        }
    }

    #[test]
    fn dragging_from_a_link_cancels_activation_even_when_returning_to_origin() {
        let start = unit(10, 22);
        let at = point(px(30.), px(15.));
        let mut drag = Drag::new(at, start.selection);
        drag.set_unit(Granularity::Character, start);
        drag.whole = true;
        drag.pending = Some(Press::Link { target: String::from("#title"), rect: Bounds::default(), modifier: true });
        let hit = |byte| DragHit { byte, unit: None, line: None, upstream: false };
        assert_eq!(drag.extend(point(px(31.), px(14.)), &hit(15), false), None);
        assert!(drag.pending.is_some());
        assert_eq!(drag.extend(point(px(5.), px(14.)), &hit(3), false), Some(unit(22, 3).selection));
        assert_eq!(drag.extend(at, &hit(13), false), Some(start.selection));
        assert!(drag.pending.is_none());
    }

    #[test]
    fn paragraph_completion_keeps_only_outer_continuations() {
        let start = Unit { before: true, ..unit(100, 120) };
        let end = Unit { after: true, ..unit(180, 200) };
        let reverse = end.through(start);
        assert_eq!(reverse.selection, unit(200, 100).selection);
        assert!(reverse.before && reverse.after);
        let middle = unit(125, 150);
        assert!(!middle.through(end).before);
        assert!(!middle.through(start).after);
    }
}

impl NomoMark {
    pub(super) fn try_press_selection(&mut self, event: &MouseDownEvent) -> bool {
        if !self.windowed_navigation
            || event.click_count != 1
            || event.modifiers.shift
            || self.cell_selection.is_some()
            || self.host.editing_locked()
            || self.host.pending_count() != 0
            || self.host.interaction.composing
        {
            return false;
        }
        let id = &self.host.parsed.identity;
        let Some(range) = self.host.selection.highlight_in(id) else {
            return false;
        };
        let (Some(bounds), Some(layout)) = (self.content_bounds(), &self.layout) else {
            return false;
        };
        let position = event.position;
        let x = f32::from(position.x - bounds.left());
        let y = f32::from(position.y - bounds.top());
        // 行尾空白可能命中选区的末字节，只有按在真实高亮上才允许搬移。
        if layout.object_source_at(x, y).is_some()
            || !layout
                .selection_rects(range, y..y + 1., &self.host.parsed.source)
                .iter()
                .any(|&(l, t, w, h)| l <= x && x < l + w && t <= y && y < t + h)
        {
            return false;
        }
        let Some(pressed) = self.hit(position) else {
            return false;
        };
        let mut drag = Drag::new(position, self.host.selection);
        drag.transfer = Some(Transfer { pressed, revision: id.revision, moving: false, target: None, keep_selection: false });
        self.begin_selection_drag(position, None);
        self.selection_drag = Some(drag);
        true
    }

    pub(super) fn try_press_image_transfer(
        &mut self,
        position: Point<Pixels>,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.windowed_navigation
            || self.cell_selection.is_some()
            || self.host.editing_locked()
            || self.host.pending_count() != 0
            || self.host.interaction.composing
            || self.host.parsed.context.reference_pending(&range)
        {
            return false;
        }
        let range = crate::nomo_mark::image_properties::alignment_wrapper(&self.host.parsed, &range).unwrap_or(range);
        let id = &self.host.parsed.identity;
        let revision = id.revision;
        let base = id.from_byte;
        let selection = DocumentSelection {
            anchor_byte: base + range.start as u64,
            head_byte: base + range.end as u64,
        };
        self.select_with_reveal(selection, false, None, cx);
        let mut drag = Drag::new(position, self.host.selection);
        drag.transfer = Some(Transfer {
            pressed: range.start,
            revision,
            moving: false,
            target: None,
            keep_selection: true,
        });
        self.begin_selection_drag(position, Some(range.start));
        self.selection_drag = Some(drag);
        self.preferred_x = None;
        true
    }

    pub(in crate::nomo_mark) fn transferring(&self) -> bool {
        self.selection_drag.as_ref().is_some_and(|d| d.transfer.is_some())
    }

    pub(in crate::nomo_mark) fn update_transfer(
        &mut self,
        position: Point<Pixels>,
        hit: Option<(u64, Caret)>,
    ) {
        if let Some(drag) = &mut self.selection_drag
            && let Some(transfer) = &mut drag.transfer
        {
            let delta = position - drag.last;
            transfer.moving |= delta.x.abs().max(delta.y.abs()) >= px(4.);
            let source = drag.initial.selection.range();
            transfer.target = hit.filter(|(at, _)| transfer.moving && (*at < source.start || *at > source.end));
        }
    }

    pub(in crate::nomo_mark) fn transfer_caret(&self) -> Option<Caret> {
        Some(self.selection_drag.as_ref()?.transfer?.target?.1)
    }

    pub(in crate::nomo_mark) fn finish_transfer(&mut self, cx: &mut Context<Self>) -> Option<(u64, Bounds<Pixels>)> {
        let drag = self.selection_drag.as_ref()?;
        let transfer = drag.transfer?;
        let valid = self.host.selection == drag.initial.selection
            && transfer.revision == self.host.parsed.identity.revision
            && !self.host.editing_locked()
            && self.host.pending_count() == 0;
        let position = drag.last;
        self.end_drag();
        cx.notify();
        if !valid {
            return None;
        }
        if !transfer.moving
            && !transfer.keep_selection
            && let Some(bounds) = self.bounds
        {
            self.move_to_row(transfer.pressed, f32::from(position.y - bounds.top()), false, cx);
            self.preferred_x = None;
        }
        transfer.target.map(|(at, caret)| (at, caret.line))
    }

    pub(super) fn begin_node_press(
        &mut self,
        position: Point<Pixels>,
        range: Range<usize>,
        pending: Option<Press>,
        cx: &mut Context<Self>,
    ) {
        let base = self.host.parsed.identity.from_byte;
        let selection =
            DocumentSelection { anchor_byte: base + range.start as u64, head_byte: base + range.end as u64 };
        if pending.is_none() {
            self.select_with_reveal(selection, false, None, cx);
        }
        self.begin_selection_drag(position, Some(range.start));
        if let Some(drag) = &mut self.selection_drag {
            drag.set_unit(Granularity::Character, Unit { selection, before: false, after: false });
            drag.whole = !range.is_empty();
            drag.pending = pending;
        }
        self.preferred_x = None;
    }

    pub(super) fn finish_node_press(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(drag) = self.selection_drag.as_mut() else {
            return false;
        };
        let Some(press) = drag.pending.take() else {
            return false;
        };
        let delta = event.position - drag.last;
        self.end_drag();
        cx.notify();
        if delta.x.abs().max(delta.y.abs()) >= px(4.) || event.modifiers.shift {
            return true;
        }
        match press {
            Press::Link { target, rect, modifier } => {
                let same = if modifier {
                    event.modifiers.control || event.modifiers.platform
                } else {
                    !event.modifiers.modified()
                };
                if same && rect.contains(&event.position) {
                    cx.emit(ControlEvent::OpenLink(target));
                }
            }
            _ if self.host.editing_locked() => {}
            Press::Task { from, checked, rect } if rect.contains(&event.position) => {
                let text = if checked { " " } else { "x" }.to_owned();
                let edit = SourceEdit { from_byte: from, to_byte: from + 1, inserted_text: text };
                match self.host.queue_edit(vec![edit], self.host.selection, "task-toggle") {
                    Ok(()) => {
                        self.invalidate();
                        self.submit(cx);
                    }
                    Err(error) => self.error(error, cx),
                }
            }
            Press::Task { .. } => {}
            Press::Enter(at) => {
                self.enter_block_at(at, false, window, cx);
            }
            Press::Object(range, kind) => self.begin_object(range, kind, window, cx),
        }
        true
    }

    #[cfg(all(test, windows))]
    pub(in crate::nomo_mark) fn test_shift_click(&mut self, byte: u64, cx: &mut Context<Self>) {
        let at = byte.checked_sub(self.host.parsed.identity.from_byte).unwrap() as usize;
        assert!(self.host.parsed.source.is_char_boundary(at));
        self.move_to_row(at, 0., true, cx);
    }

    #[cfg(all(test, windows))]
    pub(in crate::nomo_mark) fn test_drag_to(&mut self, target: u64, cx: &mut Context<Self>) {
        self.begin_selection_drag(point(px(0.), px(0.)), None);
        let hit = DragHit { byte: target, line: None, unit: None, upstream: false };
        self.extend_drag_at(point(px(0.), px(30.)), hit, false, cx);
        self.end_drag();
    }
    pub(in crate::nomo_mark) fn dragging_selection(&self) -> bool {
        self.host.interaction.dragging && self.horizontal_drag.is_none() && self.code_scroll_drag.is_none()
    }
    pub(in crate::nomo_mark) fn pane_dragging(&self) -> bool {
        self.windowed_navigation && self.dragging_selection()
    }
    pub(in crate::nomo_mark) fn drag_kind(&self) -> Granularity {
        if self.gutter_drag.is_some() {
            Granularity::Gutter
        } else {
            self.selection_drag.as_ref().map_or(Granularity::Character, |d| d.kind)
        }
    }

    pub(super) fn pointer_unit(&self, position: Point<Pixels>, kind: Granularity, at: usize) -> Unit {
        let paragraph = kind == Granularity::Paragraph;
        let selected = self
            .content_bounds()
            .and_then(|bounds| {
                let local = position - bounds.origin;
                self.layout.as_ref()?.pointer_selection_at(f32::from(local.x), f32::from(local.y), paragraph)
            })
            .unwrap_or(at..at);
        let selected = self.snap_edit_boundary(selected.start)..self.snap_edit_boundary(selected.end);
        let source_mode = self.effective_mode() == ViewMode::Source;
        let selected = if paragraph {
            crate::nomo_mark::editing_rules::triple_selection(&self.host.parsed, selected, source_mode)
        } else {
            selected
        };
        let (before, after) = if paragraph && self.windowed_navigation {
            crate::nomo_mark::editing_rules::logical_line_continuations(&self.host.parsed, &selected, source_mode)
        } else {
            (false, false)
        };
        let base = self.host.parsed.identity.from_byte;
        Unit {
            selection: DocumentSelection {
                anchor_byte: base + self.snap_edit_boundary(selected.start) as u64,
                head_byte: base + self.snap_edit_boundary(selected.end) as u64,
            },
            before,
            after,
        }
    }

    pub(in crate::nomo_mark) fn drag_hit(&self, position: Point<Pixels>, kind: Granularity) -> Option<DragHit> {
        let mut at = self.hit(position)?;
        let layout = self.layout.as_ref()?;
        if self.effective_mode() == ViewMode::Semantic {
            at = self.host.parsed.styles.nearest_caret(at, |p| layout.nearest_caret(p)).unwrap_or(at);
        }
        let y = f32::from(position.y - self.bounds?.top());
        let upstream = layout.caret_at(at).is_some_and(|(_, top, _)| y < top);
        let base = self.host.parsed.identity.from_byte;
        let line = if kind == Granularity::Gutter {
            self.gutter_line(position.y).map(|r| base + r.start as u64..base + r.end as u64)
        } else {
            None
        };
        let unit =
            matches!(kind, Granularity::Word | Granularity::Paragraph).then(|| self.pointer_unit(position, kind, at));
        Some(DragHit { byte: base + at as u64, line, unit, upstream })
    }

    pub(super) fn extend_drag_selection(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.dragging_selection()
            && let Some(hit) = self.drag_hit(position, self.drag_kind())
        {
            self.extend_drag_at(position, hit, false, cx);
        }
    }

    pub(in crate::nomo_mark) fn extend_drag_at(
        &mut self,
        position: Point<Pixels>,
        hit: DragHit,
        scrolled: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.dragging_selection() {
            return;
        }
        let Some(selection) = self.selection_drag.as_mut().and_then(|d| d.extend(position, &hit, scrolled)) else {
            return;
        };
        if self.gutter_drag.is_some() {
            self.extend_gutter_selection(position, &hit, cx);
            return;
        }
        let implicit = self.active_implicit_cell();
        if implicit.is_some() && implicit == self.implicit_cell_at(position) {
            return;
        }
        if selection == self.host.selection && implicit.is_none() {
            return;
        }
        if let Some(table_at) = self
            .table_drag_anchor
            .map(|(table, ..)| table)
            .or_else(|| implicit.map(|cell| cell.anchor(&self.host.parsed.source)))
        {
            self.host.interaction.begin_table_drag(&self.host.parsed, table_at);
        }
        self.select_with_reveal(selection, false, None, cx);
        self.upstream_caret = (hit.upstream && hit.byte == selection.head_byte).then_some(hit.byte);
        let id = &self.host.parsed.identity;
        if let Some((table, row, column)) = self.table_drag_anchor
            && (id.from_byte..=id.to_byte).contains(&hit.byte)
            && let Some((target, r, c)) = self.table_cell_at((hit.byte - id.from_byte) as usize)
            && table == target
            && (row, column) != (r, c)
        {
            self.cell_selection = Some(table_clipboard::CellSelection {
                identity: id.clone(),
                table,
                axis: None,
                anchor: (row, column),
                head: (r, c),
            });
        }
    }

    pub(in crate::nomo_mark) fn scroll_drag_item(
        &mut self,
        position: Point<Pixels>,
        dt: f32,
        cx: &mut Context<Self>,
    ) -> bool {
        let (Some(bounds), Some(layout)) = (self.content_bounds(), &self.layout) else {
            return false;
        };
        let x = f32::from(position.x - bounds.left());
        let y = f32::from(position.y - bounds.top());
        let base = self.host.parsed.identity.from_byte;
        for item in &layout.items {
            match item {
                DisplayItem::Horizontal { x: left, y: top, w, h, content_width, offset, source, .. }
                    if y >= *top && y < top + h =>
                {
                    let next = (offset.get() + travel(x, *left, left + w, dt)).clamp(0., (content_width - w).max(0.));
                    if next == offset.get() {
                        continue;
                    }
                    offset.set(next);
                    self.host.interaction.horizontal_offsets.insert(base + source.start as u64, next);
                }
                DisplayItem::CodeBody { x: left, y: top, w, h, source, body }
                    if self.host.parsed.context.code_slice.is_none() && y >= top - 12. && y < top + h + 12. =>
                {
                    let old = body.offset.get();
                    let dx = if y >= *top && y < top + h { travel(x, *left, left + w, dt) } else { 0. };
                    let dy = if x >= *left && x < left + w { travel(y, *top, top + h, dt) } else { 0. };
                    let next = body.clamp_offset(*w, *h, (old.0 + dx, old.1 + dy));
                    if next == old {
                        continue;
                    }
                    body.offset.set(next);
                    self.host.interaction.code_offsets.insert(base + source.start as u64, next);
                }
                _ => continue,
            }
            cx.notify();
            return true;
        }
        false
    }
}
