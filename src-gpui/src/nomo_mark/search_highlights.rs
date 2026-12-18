//! 仅已挂载且可见的正文请求命中区间，扫描复用同一搜索快照的稀疏检查点。
use super::*;

pub(crate) struct VisibleMatches {
    pub(super) revision: u64,
    pub(crate) task_id: String,
    requested: Range<u64>,
    pub(crate) ranges: Vec<Range<u64>>,
    generation: u64,
    job: Option<gpui::Task<()>>,
    hint: RefCell<Option<(std::rc::Weak<BlockLayout>, Range<usize>, Option<&'static str>)>>,
}

impl VisibleMatches {
    pub(crate) fn new(task_id: String, revision: u64) -> Self {
        Self { task_id, revision, requested: 0..0, ranges: Vec::new(), generation: 0, job: None, hint: Default::default() }
    }
}

// 内层代码块和宽表格使用未裁切的匹配矩形，外层正文再处理面板遮挡。
pub(super) fn match_bounds(layout: &BlockLayout, hit: DocumentSelection, base: u64) -> Option<(f32, f32, f32, f32)> {
    layout.source_ranges_rects(&[hit.range()], base, 0.0..layout.height).into_iter()
        .map(|(x, y, w, h)| (x, y, x + w, y + h))
        .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
}

pub(super) fn centered_offset(offset: f32, extent: f32, start: f32, end: f32) -> f32 {
    if start >= offset && end <= offset + extent { offset } else { (start + end - extent) * 0.5 }
}

impl NomoMark {
    pub(crate) fn select_navigation_target(&mut self, selection: DocumentSelection, cx: &mut Context<Self>) {
        self.cell_selection = None;
        self.table_drag_anchor = None;
        self.host.interaction.table_drag = None;
        self.search_hit = (!selection.range().is_empty()).then_some(selection);
        self.restore_session_selection(selection, cx);
    }

    pub(crate) fn search_hit_rects(&self, selection: DocumentSelection) -> Vec<Bounds<Pixels>> {
        let Some(bounds) = self.bounds else { return Vec::new() };
        let Some(layout) = &self.layout else { return Vec::new() };
        let id = &self.host.parsed.identity;
        if self.layout_key.as_ref().is_none_or(|key| key.0.identity != *id) { return Vec::new(); }
        layout.source_ranges_rects(&[selection.range()], id.from_byte, 0.0..layout.height)
            .into_iter().map(|(x, y, w, h)| Bounds::new(bounds.origin + point(px(x), px(y)), size(px(w), px(h)))).collect()
    }

    pub(crate) fn hidden_search_hit(&self, range: Range<u64>) -> Option<&'static str> {
        if self.effective_mode() != ViewMode::Semantic { return None; }
        let parsed = &self.host.parsed;
        let local = local_range(&parsed.source, parsed.identity.from_byte, range).ok()?;
        let layout = self.layout.as_ref()?;
        let marks = self.find_marks.as_ref()?;
        let key = Rc::downgrade(layout);
        if let Some((last, found, hint)) = &*marks.hint.borrow() {
            if last.ptr_eq(&key) && *found == local { return *hint; }
        }
        let code_text = || layout.items.iter().any(|item| matches!(item, DisplayItem::CodeBody { body, .. }
            if !body.code.source_rects_clipped(local.clone(), 0.0..body.code.height).is_empty()));
        let hint = if layout.source_rects_clipped(local.clone(), 0.0..layout.height).is_empty() && !code_text() {
            let link = parsed.events.iter().any(|(event, r)| matches!(event, pulldown_cmark::Event::Start(pulldown_cmark::Tag::Link { .. }))
                && r.start <= local.start && local.end <= r.end);
            Some(if link { "search_hidden_link" } else { "search_hidden" })
        } else { None };
        *marks.hint.borrow_mut() = Some((key, local, hint));
        hint
    }

    pub(super) fn update_visible_matches(&mut self, cx: &mut Context<Self>) {
        let Some(marks) = self.find_marks.as_mut() else { return };
        let id = &self.host.parsed.identity;
        if id.revision != marks.revision || self.host.pending_count() != 0 { return; }
        let (Some(visible), Some(bounds), Some(layout)) = (self.visible_bounds, self.bounds, &self.layout) else { return };
        if visible.is_empty() {
            if !marks.requested.is_empty() {
                marks.generation += 1;
                marks.requested = 0..0;
                marks.ranges = Vec::new();
                marks.job = None;
            }
            return;
        }
        // 可见行两侧留一个屏的上下文，滚动时在边缘按需替换这一份结果。
        let top = f32::from(visible.top() - bounds.top());
        let bottom = f32::from(visible.bottom() - bounds.top());
        let h = (bottom - top).max(1.);
        let source_at = |x, y, fallback| id.from_byte + layout.source_at(x, y).unwrap_or(fallback) as u64;
        let from = source_at(0., top, 0);
        let to = source_at(f32::from(bounds.size.width), bottom, self.host.parsed.source.len());
        let visible = from.min(to)..from.max(to).saturating_add(1).min(id.to_byte);
        if marks.requested.start <= visible.start && visible.end <= marks.requested.end { return; }
        let start = if top <= h { id.from_byte } else { source_at(0., top-h, 0).min(visible.start) };
        let end = if bottom + h >= layout.height { id.to_byte }
            else { source_at(f32::from(bounds.size.width), bottom+h, self.host.parsed.source.len()).max(visible.end) };
        // 长源码行或隐藏标记可能跨过很大的字节区间，预取两端各至多 2 KiB。
        let start = start.max(visible.start.saturating_sub(2048));
        let end = end.min(visible.end.saturating_add(2048));
        let Some(port) = self.code_view_port.clone() else { return };
        marks.requested = start..end;
        marks.generation += 1;
        let generation = marks.generation;
        let task_id = marks.task_id.clone();
        let expected = task_id.clone();
        let task = cx.background_executor().spawn(async move {
            port.manager.search_region(&port.owner, &task_id, start, end)
        });
        marks.job = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                let Some(marks) = &mut view.find_marks else { return };
                if marks.task_id != expected || marks.generation != generation { return; }
                match result {
                    Ok((_, ranges)) => { marks.ranges = ranges; cx.notify(); }
                    Err(e) => {
                        marks.ranges.clear();
                        if !matches!(e.code, "search-expired" | "task-cancelled" | "revision-conflict" | "document-closed") {
                            cx.emit(ControlEvent::Failure(e.to_string()));
                        }
                        cx.notify();
                    }
                }
            });
        }));
    }
}
