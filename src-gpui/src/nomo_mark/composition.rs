//! 选区改写与跨窗口输入的临时组字。只保存有界预编辑文字，确认前不删除原选区或写入会话。
use super::*;
use crate::layout::{ParaSpec, TextLayout, Wrap};

const MAX_PREEDIT_BYTES: usize = 64 * 1024;

pub(super) struct ExternalComposition {
    pub selection: DocumentSelection,
    pub text: String,
    pub selected: Range<usize>,
    anchor: u64,
    preview: Option<Rc<TextLayout>>,
    preview_key: Option<(u32, u32, u32, u64)>,
}
impl ExternalComposition {
    pub fn estimated_bytes(&self) -> usize {
        self.text.capacity() + self.preview.as_ref().map_or(0, |layout| layout.estimated_bytes())
    }
}

impl NomoMark {
    #[cfg(all(test, windows))]
    pub(in crate::nomo_mark) fn test_cancel_composition(&mut self, cx: &mut Context<Self>) {
        let before = self.host.selection;
        let at = before.range().start;
        let rect = Bounds::new(point(px(101.),px(45.)), size(px(1.),px(21.)));
        self.foreign_caret = Some((at, rect));
        self.replace_ime(None, "n", Some(1..1), true, cx);
        assert!(self.host.interaction.composing);
        assert_eq!(self.external_caret_bounds(1).unwrap().1, rect);
        self.replace_ime(None, "ni", Some(2..2), true, cx);
        assert_eq!(self.input_text(), "ni");
        self.replace_ime(None, "", None, true, cx);
        assert_eq!(self.host.selection, before);
        assert!(!self.host.interaction.composing);
        assert_eq!(self.host.pending_count(), 0);
        self.foreign_caret = None;
    }

    pub(super) fn replace_external_composition(
        &mut self, range: Option<Range<usize>>, text: &str,
        selected: Option<Range<usize>>, mark: bool, cx: &mut Context<Self>,
    ) {
        let first = self.external_composition.is_none();
        if first && !mark {
            let range = self.host.selection.range();
            let after = DocumentSelection::caret(range.start + text.len() as u64);
            self.history_serial += 1;
            let group = format!("{}:input:{}", self.host.parsed.identity.window_id, self.history_serial);
            match self.host.queue_rewindow(vec![SourceEdit {
                from_byte: range.start, to_byte: range.end, inserted_text: text.into(),
            }], after, &group, None) {
                Ok(()) => { self.submit(cx); cx.notify(); }
                Err(error) => self.error(error, cx),
            }
            return;
        }
        if text.len() > MAX_PREEDIT_BYTES {
            self.finish_external_composition(false, cx);
            self.error(ControlError::NeedsContext("预编辑文字超过 64 KiB 预算，原选区已保留".into()), cx);
            return;
        }
        if first {
            if self.host.presentation != Presentation::Editable || self.host.failure().is_some() {
                self.error(ControlError::ReadOnly, cx);
                return;
            }
            if mark && text.is_empty() { return; }
            let selection = self.host.selection;
            let identity = &self.host.parsed.identity;
            let mut anchor = selection.range().start.clamp(identity.from_byte, identity.to_byte);
            if let Some(visible) = self.visible_bounds {
                let in_view = self.document_caret_bounds(anchor).is_some_and(|(_, caret)| visible.contains(&caret.origin));
                if !in_view {
                    // 全局选区的替换起点可能未加载；临时组字留在当前可见区域，确认后再定位真实起点。
                    if let Some(local) = self.hit(visible.origin + point(px(1.0), px(1.0))) {
                        anchor = identity.from_byte + local as u64;
                    }
                }
            }
            #[cfg(target_os = "macos")]
            {
                self.ime_geometry.caret = self.replacement_start()
                    .or_else(|| self.document_caret_bounds(anchor).map(|(_, bounds)| bounds));
            }
            self.external_composition = Some(ExternalComposition {
                selection, text: String::new(), selected: 0..0, anchor,
                preview: None, preview_key: None,
            });
            self.host.interaction.begin_composition((anchor - identity.from_byte) as usize);
            self.history_serial += 1;
            cx.emit(ControlEvent::CompositionChanged { identity: identity.clone(), active: true });
        }
        let composition = self.external_composition.as_mut().unwrap();
        // 首次回调仍针对原文全局选区；后续回调使用这个独立预编辑缓冲的 UTF-16 坐标。
        let range = if first { 0..0 } else {
            range.map(|range| utf16_to_utf8(&composition.text, range.start)..utf16_to_utf8(&composition.text, range.end))
                .unwrap_or(0..composition.text.len())
        };
        if range.start > range.end || composition.text.len() - range.len() + text.len() > MAX_PREEDIT_BYTES {
            self.finish_external_composition(false, cx);
            self.error(ControlError::NeedsContext("预编辑文字超过 64 KiB 预算，原选区已保留".into()), cx);
            return;
        }
        let start = range.start;
        composition.text.replace_range(range, text);
        composition.selected = selected.map(|range| {
            start + utf16_to_utf8(text, range.start)..start + utf16_to_utf8(text, range.end)
        }).unwrap_or(start + text.len()..start + text.len());
        composition.preview = None;
        composition.preview_key = None;
        if composition.text.is_empty() {
            self.finish_external_composition(false, cx);
        } else if !mark {
            self.finish_external_composition(true, cx);
        }
        cx.notify();
    }
    pub(super) fn finish_external_composition(&mut self, commit: bool, cx: &mut Context<Self>) -> bool {
        match self.try_finish_external_composition(commit, cx) {
            Ok(finished) => finished,
            Err(error) => { self.error(error, cx); true }
        }
    }
    pub(super) fn try_finish_external_composition(&mut self, commit: bool, cx: &mut Context<Self>) -> Result<bool, ControlError> {
        let Some(composition) = self.external_composition.as_ref() else { return Ok(false); };
        if commit {
            let selection = composition.selection;
            let range = selection.range();
            let local = local_range(&self.host.parsed.source, self.host.parsed.identity.from_byte, range.clone()).is_ok();
            let result = if let Some(cell) = self.active_implicit_cell() {
                cell.replace(&self.host.parsed, &composition.text)
            }
            else if let Some(result) = self.selected_cells_edit(&EditIntent::Replace(composition.text.clone())) { result }
            else if local {
                let intent = EditIntent::Replace(composition.text.clone());
                if self.effective_mode() == ViewMode::Semantic {
                    commands::apply_semantic(&self.host.parsed, selection, intent)
                } else {
                    commands::apply(&self.host.parsed, selection, intent)
                }
            } else {
                Ok(commands::EditResult {
                    selection: DocumentSelection::caret(range.start + composition.text.len() as u64),
                    edits: vec![SourceEdit { from_byte: range.start, to_byte: range.end, inserted_text: composition.text.clone() }],
                    template_update: None,
                })
            };
            let group = format!("{}:composition:{}", self.host.parsed.identity.window_id, self.history_serial);
            let queued = result.and_then(|result| {
                if !self.auxiliary_input && (!local || self.host.projected_window_bytes(&result.edits)? > crate::text_document::MAX_EXTENDED_BYTES) {
                    self.host.queue_rewindow(result.edits, result.selection, &group, result.template_update)
                } else {
                    self.host.queue_template_edit(result.edits, result.selection, &group, result.template_update)
                }
            });
            queued?;
            self.cell_selection = None;
            self.implicit_cell = None;
        }
        self.blink.reset();
        self.external_composition = None;
        self.composition_templates.clear();
        self.host.interaction.end_composition();
        #[cfg(target_os = "macos")]
        self.clear_ime_geometry();
        self.history_serial += 1;
        cx.emit(ControlEvent::CompositionChanged { identity: self.host.parsed.identity.clone(), active: false });
        if commit { self.invalidate(); self.submit(cx); }
        cx.notify();
        Ok(true)
    }
    pub(super) fn layout_external_composition(&mut self, width: f32, window: &Window, cx: &mut Context<Self>) {
        let Some(composition) = self.external_composition.as_mut() else { return; };
        let metrics = cx.global::<Settings>().metrics();
        let key = (width.to_bits(), metrics.body_size().to_bits(), metrics.body_line_height().to_bits(), crate::layout::generation());
        if composition.preview_key == Some(key) { return; }
        let spec = ParaSpec::plain(composition.text.clone(), Default::default(), Family::Text,
            metrics.body_size(), metrics.body_line_height(), Wrap::Greedy);
        composition.preview = Some(Rc::new(layout_text(&spec, width.max(1.0), window)));
        composition.preview_key = Some(key);
        #[cfg(target_os = "macos")]
        {
            self.ime_geometry.needs_update = true;
        }
        cx.emit(ControlEvent::ResourceUsage {
            identity: self.host.parsed.identity.clone(), parsed_bytes: self.host.parsed.estimated_bytes(),
            layout_bytes: self.layout.as_ref().map_or(0, |layout| layout.estimated_bytes())
                + composition.estimated_bytes(),
            pending_bytes: self.host.pending_bytes(),
        });
    }
    /// 正向跨片段选择时，替换位置可能在上一个仍可见的片段内。
    /// 只从宿主借用本帧的几何，不在输入控件中保存相邻视图。
    pub(super) fn replacement_start(&self) -> Option<Bounds<Pixels>> {
        let start = self.host.selection.range().start;
        self.foreign_caret.filter(|(at, _)| *at == start).map(|(_, rect)| rect)
    }

    /// 预编辑只遮住本栏内正在替换的可见内容。撤销组字时不必重建任何片段。
    pub(in crate::nomo_mark) fn paint_pane_composition<'a>(
        &self, total: u64, viewport: Bounds<Pixels>, others: impl Iterator<Item = &'a NomoMark>,
        theme: &Theme, window: &mut Window,
    ) {
        let Some((origin, preview)) = self.external_preview() else { return; };
        let selection = self.host.selection;
        if self.cell_selection.is_none() && total > 0 && selection.range() == (0..total) {
            let rect = Bounds::new(origin, size(px(preview.max_line_width().max(2.)), px(preview.height())));
            if !viewport.intersect(&rect).is_empty() {
                paint_box(viewport, theme.surface, 0., None, window);
                self.paint_preedit(origin, preview, theme, window);
            }
            return;
        }
        if self.cell_selection.is_none() && !selection.range().is_empty() {
            let id = &self.host.parsed.identity;
            for other in others {
                let other_id = &other.host.parsed.identity;
                if other_id.revision == id.revision && other_id.document_id == id.document_id {
                    other.mask_replacement(selection, theme, window);
                }
            }
        }
        self.paint_external_composition(theme, window);
    }

    fn mask_replacement(&self, selection: DocumentSelection, theme: &Theme, window: &mut Window) {
        let (Some(layout), Some(bounds), Some(visible)) = (&self.layout, self.bounds, self.visible_bounds) else { return; };
        let Some(range) = selection.highlight_in(&self.host.parsed.identity) else { return; };
        let clip = f32::from(visible.top() - bounds.top())..f32::from(visible.bottom() - bounds.top());
        for (x, y, w, h) in layout.selection_rects(range, clip, &self.host.parsed.source) {
            let rect = Bounds::new(bounds.origin + point(px(x), px(y)), size(px(w), px(h))).intersect(&visible);
            if !rect.is_empty() { paint_box(rect, theme.surface, 0., None, window); }
        }
    }

    fn external_preview(&self) -> Option<(Point<Pixels>, &TextLayout)> {
        let composition = self.external_composition.as_ref()?;
        let layout = composition.preview.as_ref()?;
        let caret = self.replacement_start().or_else(|| self.document_caret_bounds(composition.anchor).map(|(_, b)| b))?;
        let bounds = self.bounds?;
        let x = caret.origin.x.min(bounds.origin.x + (bounds.size.width - px(layout.max_line_width())).max(px(0.0)));
        Some((point(x, caret.origin.y), layout))
    }
    pub(super) fn external_caret_bounds(&self, at: usize) -> Option<(WindowIdentity, Bounds<Pixels>)> {
        let Some((origin, layout)) = self.external_preview() else {
            // 首个预编辑回调可能早于下一帧的排版。
            let anchor = self.external_composition.as_ref()?.anchor;
            let caret = self.replacement_start().or_else(|| self.document_caret_bounds(anchor).map(|(_, b)| b))?;
            return Some((self.host.parsed.identity.clone(), caret));
        };
        Some((self.host.parsed.identity.clone(), Self::preedit_caret(origin, layout, at).line))
    }

    fn preedit_caret(origin: Point<Pixels>, layout: &TextLayout, at: usize) -> Caret {
        let at = at.min(layout.text.len());
        let (row, x) = layout.caret(at);
        layout.caret_box(x, row as f32 * layout.line_height, row, at).translated(origin.x.into(), origin.y.into())
    }
    // 预编辑仍在独立缓冲中。用本行已有的字形重绘后缀，避免选中 alpha 输入 X 时看到 Xpha。
    // 跨行、对象和双向行只能覆盖原选区，不把一段文字移入相邻的视觉行。
    fn paint_replacement_row(&self, origin: Point<Pixels>, preview: &TextLayout, theme: &Theme, window: &mut Window) {
        let (Some(block), Some(bounds)) = (&self.layout, self.bounds) else { return; };
        let Some(selection) = self.host.selection.highlight_in(&self.host.parsed.identity) else { return; };
        if self.cell_selection.is_some() { return; }
        if self.replacement_start().is_some() {
            self.mask_replacement(self.host.selection, theme, window);
            return;
        }
        let top: f32 = (origin.y - bounds.top()).into();
        let width = preview.max_line_width();
        if preview.lines.len() == 1 {
            for item in &block.items {
                let DisplayItem::Text { x, y, layout, map } = item else { continue; };
                if top < y - 0.5 || top >= y + layout.height() { continue; }
                let Some(seg) = map.iter().find(|seg| seg.exact && seg.source <= selection.start && selection.end <= seg.source_end) else { continue; };
                let range = seg.text.start + (selection.start - seg.source)..seg.text.start + (selection.end - seg.source);
                let Some((row, left, right, end)) = layout.inline_replacement(range) else { break; };
                let offset = row as f32 * layout.line_height;
                let start = bounds.origin + point(px(x + left), px(y + offset));
                let delta = width - (right - left);
                if (start.x - origin.x).abs() > px(0.5) || (start.y - origin.y).abs() > px(0.5)
                    || px(x + end + delta) > bounds.size.width { break; }
                let height = px(layout.line_height);
                let tail = (end - right).max(0.);
                paint_box(Bounds::new(start, size(px((end - left).max(width + tail)), height)), theme.surface, 0., None, window);
                if tail > 0. {
                    let clip = Bounds::new(start + point(px(width), px(0.)), size(px(tail), height));
                    window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                        layout.paint(bounds.origin + point(px(x + delta), px(*y)), offset..offset + layout.line_height, theme, window);
                    });
                }
                return;
            }
        }
        self.mask_replacement(self.host.selection, theme, window);
    }

    pub(super) fn paint_external_composition(&self, theme: &Theme, window: &mut Window) {
        let Some((origin, layout)) = self.external_preview() else { return; };
        self.paint_replacement_row(origin, layout, theme, window);
        self.paint_preedit(origin, layout, theme, window);
    }

    fn paint_preedit(&self, origin: Point<Pixels>, layout: &TextLayout, theme: &Theme, window: &mut Window) {
        let Some(composition) = self.external_composition.as_ref() else { return; };
        paint_box(Bounds::new(origin, size(px(layout.max_line_width().max(2.0)), px(layout.height()))), theme.surface, 0.0, None, window);
        for (line, x, width) in layout.range_rects(composition.selected.clone()) {
            paint_box(Bounds::new(origin + point(px(x), px(line as f32 * layout.line_height)), size(px(width), px(layout.line_height))),
                theme.selection, 0.0, None, window);
        }
        layout.paint(origin, 0.0..layout.height(), theme, window);
        for (line, x, width) in layout.range_rects(0..composition.text.len()) {
            paint_box(Bounds::new(origin + point(px(x), px((line + 1) as f32 * layout.line_height - 1.0)), size(px(width), px(1.0))),
                theme.caret, 0.0, None, window);
        }
        if self.focus.is_focused(window) && window.is_window_active() {
            let caret = Self::preedit_caret(origin, layout, composition.selected.end);
            paint_box(crate::ui::caret::snapped(caret, window), theme.caret, 0.0, None, window);
        }
    }
}
