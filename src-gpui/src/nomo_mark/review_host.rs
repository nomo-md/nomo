//! 文档批注。正文与浮卡在一个会话内确认，视图仅维护可见窗口的标记。
use super::*;
use super::super::view::{ReviewMarks, ReviewRow};
use crate::reviews::{Change, Review, Target};
use gpui::{App, Bounds, MouseButton, Pixels, point, size};
use std::{ops::Range, rc::Rc, sync::Arc};

fn active_review_index(items: &[Review], id: Option<&str>) -> Option<usize> {
    let id = id?;
    // 已解决的批注只在被选中时标出原文，失联的批注没有可用坐标。
    items.iter().position(|item| item.id == id && item.range().is_some())
}

fn highlight_ranges(items: &[Review], window: Range<u64>) -> Vec<Range<u64>> {
    // 排版器的二分查询要求起止点均单调，重叠批注只画一次下划线。
    let mut ranges: Vec<Range<u64>> = Vec::new();
    for note in items {
        if note.resolved { continue; }
        let Some(range) = note.range() else { continue; };
        if range.start >= window.end { break; }
        if range.end <= window.start { continue; }
        if let Some(last) = ranges.last_mut() && last.end >= range.start {
            last.end = last.end.max(range.end);
        } else {
            ranges.push(range);
        }
    }
    ranges
}

fn usable_pane(mut viewport: Bounds<Pixels>, scrollable: bool) -> Bounds<Pixels> {
    // 分栏留白仅 32px，真正拦截点击的滚动条轨道占最右侧 12px，不随正文缩放。
    if scrollable { viewport.size.width = (viewport.size.width - px(12.0)).max(px(0.0)); }
    viewport
}

fn bubble_width(count: usize, zoom: f32) -> Pixels {
    let digits = count.ilog10() + 1;
    px((23.0 + 7.0 * digits as f32) * zoom)
}

const LINE_END_GAP: Pixels = px(32.);
const RIGHT_EDGE: Pixels = px(12.);

/// 用这一行实际绘制的最右端定位。同行可能还有其他文字片段、图片或表格单元格。
fn line_bubble(row: Bounds<Pixels>, content: &[Bounds<Pixels>], body_right: Pixels, viewport_right: Pixels,
    outline: Option<Bounds<Pixels>>, count: usize, zoom: f32) -> Option<Bounds<Pixels>> {
    let end = content.iter().filter(|r| row.intersects(r)).map(|r| r.right()).max()
        .unwrap_or(body_right).max(row.left());
    let right = outline.filter(|r| row.intersects(r) && r.right() > end).map_or(row.right(), |r| r.left());
    // 行尾空间不足时均分两侧余量，仍给滚动条保留 12px。极窄分栏再收窄气泡。
    let available = right.min(viewport_right - RIGHT_EDGE) - end;
    if available < px(9.) { return None; }
    let min_gap = (available - px(12.)).clamp(px(0.), px(8.));
    let width = bubble_width(count, zoom).min(available - min_gap);
    let gap = ((right - end - width) / 2.).round().clamp(min_gap, LINE_END_GAP).min(available - width);
    Some(Bounds::new(point(end + gap, row.top()), size(width, row.size.height)))
}

/// 表格等布局的源码顺序不一定是视觉行顺序。按几何聚合，组内保持文档顺序。
fn group_rows(rows: &mut Vec<ReviewRow>, index: usize, caret: Bounds<Pixels>, clip: Bounds<Pixels>, zoom: f32) {
    let y = caret.center().y;
    if y < clip.top() || y >= clip.bottom() { return; }
    let height = caret.size.height.min(px(22.0 * zoom));
    if let Some(row) = rows.iter_mut().find(|row| (row.bounds.center().y - y).abs() < height.min(row.bounds.size.height) / 2.0) {
        row.indices.push(index);
        return;
    }
    let bounds = Bounds::new(point(clip.left(), y - height / 2.0), size(clip.size.width, height)).intersect(&clip);
    if bounds.size.height >= px(12.0 * zoom) {
        rows.push(ReviewRow { bounds, indices: vec![index] });
    }
}

// 同一行聚合多条批注时，悬停预览和点击都指向组内正在编辑的条目，否则指向首条。
fn bubble_target(row: &ReviewRow, active: Option<usize>) -> (usize, bool) {
    let current = active.filter(|index| row.indices.contains(index));
    (current.unwrap_or(row.indices[0]), current.is_some())
}

fn paint_bubble(rect: Bounds<Pixels>, count: usize, highlighted: bool, theme: &Theme, zoom: f32, window: &mut Window, cx: &mut App) {
    let color = if highlighted { theme.accent_strong } else { theme.muted };
    if highlighted { crate::layout::paint_box(rect, theme.sidebar_active, 5.0 * zoom, None, window); }
    let label: gpui::SharedString = count.to_string().into();
    let zoom = zoom.min(f32::from(rect.size.width) / (7.0 * label.len() as f32));
    let run = gpui::TextRun { len: label.len(), font: gpui::font(crate::theme::ui_font_family()),
        color, background_color: None, underline: None, strikethrough: None };
    let line = window.text_system().shape_line(label, px(11.0 * zoom), &[run], None);
    let gap = px(2.0 * zoom);
    let icon = px(17.0 * zoom).min(rect.size.height).min(rect.size.width);
    let fits = icon + gap + line.width <= rect.size.width;
    if fits || count == 1 {
        let x = if fits { rect.center().x - (icon + gap + line.width) / 2.0 } else { rect.center().x - icon / 2.0 };
        let _ = window.paint_svg(Bounds::new(point(x, rect.center().y - icon / 2.0), size(icon, icon)),
            crate::ui::components::IconName::MessageSquare.path().into(), None, gpui::TransformationMatrix::unit(), color, cx);
    }
    if fits || count > 1 {
        let x = if fits { rect.center().x + (icon + gap - line.width) / 2.0 } else {
            // 窄栏优先保留条数，不把数字盖在正文或气泡上。
            if !highlighted { crate::layout::paint_box(rect, color.opacity(0.10), 5.0 * zoom, None, window); }
            rect.center().x - line.width / 2.0
        };
        let _ = line.paint(point(x, rect.top()), rect.size.height, gpui::TextAlign::Left, None, window, cx);
    }
}

/// 气泡与浮卡共用可见行的实际几何，横向滚动块以视口为准。
fn collect_review_content(layout: &crate::markdown::render::BlockLayout, origin: gpui::Point<Pixels>,
    clip: Bounds<Pixels>, result: &mut Vec<Bounds<Pixels>>) {
    use crate::markdown::render::DisplayItem::*;
    let mut add = |x, y, w, h| {
        let rect = Bounds::new(origin + point(px(x), px(y)), gpui::size(px(w), px(h))).intersect(&clip);
        if !rect.is_empty() { result.push(rect); }
    };
    for item in &layout.items {
        match item {
            Text { x, y, layout, .. } => {
                let start = origin + point(px(*x), px(*y));
                let bounds = Bounds::new(start, gpui::size(px(layout.max_hit_width()), px(layout.height()))).intersect(&clip);
                if bounds.is_empty() { continue; }
                let h = layout.line_height;
                let first = (f32::from(bounds.top() - start.y) / h).floor() as usize;
                let end = (f32::from(bounds.bottom() - start.y) / h).ceil() as usize;
                for i in first..end.min(layout.lines.len()) {
                    let line = &layout.lines[i];
                    let left = layout.x_in_line(line, line.start);
                    add(x + left, y + i as f32 * h, layout.x_in_line(line, line.end) - left, h);
                }
            }
            Rect { x, y, w, h, .. } | Horizontal { x, y, w, h, .. } | Image { x, y, w, h, .. }
            | Embed { x, y, w, h, .. } | CodeBody { x, y, w, h, .. } | CodeHeader { x, y, w, h, .. }
            | CodeLanguage { x, y, w, h, .. } | BlockControls { x, y, w, h, .. } | TocLink { x, y, w, h, .. }
            | TableCell { x, y, w, h, .. } | ImplicitTableCell { x, y, w, h, .. } => add(*x, *y, *w, *h),
            Checkbox { x, y, size, .. } | Disclosure { x, y, size, .. } | CopyButton { x, y, size, .. }
            | CalloutHeader { x, y, size, .. } => add(*x, *y, *size, *size),
        }
    }
}

impl DocumentHost {
    pub(crate) fn set_review_outline(&mut self, outline: Option<Bounds<Pixels>>, cx: &mut Context<Self>) {
        if self.metadata.review_outline != outline {
            self.metadata.review_outline = outline;
            if cx.global::<crate::settings::Settings>().reviews_enabled && !self.reviews().is_empty() { cx.notify(); }
        }
    }

    // 浮卡退回栏外时才按整栏计算留白，扣除浮动大纲。
    pub(crate) fn review_margin(pane: Bounds<Pixels>, body_right: Pixels, outline: Option<Bounds<Pixels>>) -> Pixels {
        let outside = outline.filter(|r| r.left() >= body_right && pane.intersects(r))
            .map_or(pane.right(), |r| r.left());
        (outside - body_right).max(px(0.))
    }

    pub(crate) fn review_body_gap(room: Pixels) -> Pixels {
        (room * 0.08).round().clamp(px(20.), px(32.))
    }

    pub(super) fn refresh_reviews(&mut self, cx: &mut Context<Self>) {
        if !self.status().has_reviews {
            if !self.metadata.reviews.items.is_empty() { self.metadata.reviews = Default::default(); }
            return;
        }
        match self.port.manager.review_book(&self.port.owner, &self.port.document_id, self.status().revision) {
            Ok(book) => self.metadata.reviews = book,
            Err(e) => {
                self.metadata.reviews = Default::default();
                self.report(ControlError::HostFailure(e.to_string()), cx);
            }
        }
    }

    pub(crate) fn reviews(&self) -> &[Review] { &self.metadata.reviews.items }

    pub(crate) fn review_target(&self, cx: &App) -> Result<Target, String> {
        let target = self.edit_target(cx).map_err(|e| e.to_string())?;
        let mut range = target.selection.range();
        let paragraph = range.is_empty();
        if paragraph {
            let parsed = &self.control.read(cx).host.parsed;
            let at = range.start.saturating_sub(parsed.identity.from_byte) as usize;
            // 对有明确段落边界的软换行一并批注。未加载完整段落时由会话按当前行取值。
            if let Some(node) = parsed.nodes.iter()
                .filter(|n| matches!(n.kind, "paragraph" | "heading") && n.source.start <= at && at <= n.source.end)
                .min_by_key(|n| n.source.len())
                && let Some(text) = parsed.source.get(node.source.clone()) {
                let start = parsed.identity.from_byte + node.source.start as u64;
                range = start..start + text.trim_end_matches(['\r','\n']).len() as u64;
            }
        }
        Ok(Target { document: target.identity.document_id, revision: target.identity.revision, range, paragraph })
    }

    pub(crate) fn change_review(&mut self, change: Change, cx: &mut Context<Self>) -> Result<(), String> {
        self.ready(cx).map_err(|e| e.to_string())?;
        if self.editing_locked() { return Err(ControlError::ReadOnly.to_string()); }
        let old = self.status().revision;
        let selected = self.selection(cx);
        let status = self.port.manager.change_review(&self.port.owner, &self.port.document_id, old, change,
            crate::text_document::MarkdownSelection { anchor_byte: selected.anchor_byte, head_byte: selected.head_byte })
            .map_err(|e| e.to_string())?;
        if old == status.revision { return Ok(()); }
        self.refresh_status(cx);
        // 元数据事务未改正文。沿用几何和滚动位置，旧片段仍按现有刷新路径重取。
        for pane in 0..self.panes.len() {
            let control = self.panes[pane].control.clone();
            if control.read(cx).host.parsed.identity.revision != old ||
                control.update(cx, |v, cx| v.advance_review(status.revision, cx)).is_err() {
                self.panes[pane].stale = true;
                self.refresh_stale_pane(pane, cx);
            } else {
                self.pane_edited(pane, &[], cx);
            }
        }
        self.refresh_edit_queries(cx);
        self.schedule_toc(300, false, cx);
        cx.emit(DocumentEvent::Changed);
        cx.notify();
        Ok(())
    }

    pub(crate) fn reveal_review_in_list(&mut self, id: &str, cx: &mut Context<Self>) -> Result<(), String> {
        self.ready(cx).map_err(|e| e.to_string())?;
        let index = active_review_index(self.reviews(), Some(id))
            .ok_or("请先为此批注重新选择原文")?;
        self.navigate_review_anchor(id, self.reviews()[index].from, cx);
        Ok(())
    }

    pub(crate) fn set_active_review(&mut self, id: Option<&str>, cx: &mut Context<Self>) {
        if self.metadata.active_review.as_deref() == id { return; }
        self.metadata.active_review = id.map(str::to_owned);
        self.sync_review_marks(cx);
    }

    fn with_review_row<T>(&self, pane: usize, cx: &App, mut read: impl FnMut(&ReviewRow) -> Option<T>) -> Option<T> {
        if self.hidden || self.closed { return None; }
        let pane = self.panes.get(pane)?;
        let viewport = pane.scroll.bounds();
        for view in std::iter::once(&pane.control).chain(pane.viewport.mounts.iter().map(|m| &m.view).filter(|v| *v != &pane.control)) {
            let control = view.read(cx);
            let Some(marks) = &control.review_marks else { continue; };
            if marks.identity != control.host.parsed.identity || marks.identity.revision != self.status().revision
                || !Arc::ptr_eq(&marks.book, &self.metadata.reviews) || control.host.pending_count() != 0 { continue; }
            if let Some(hit) = marks.rows.borrow().iter()
                .filter(|row| viewport.contains(&row.bounds.center())).find_map(&mut read) {
                return Some(hit);
            }
        }
        None
    }

    // 浮卡测高后只读活动栏本帧排版，包含还没有任何批注的首次添加。
    pub(crate) fn review_content_bounds(&self, column: Bounds<Pixels>, cx: &App) -> Vec<Bounds<Pixels>> {
        let mut occupied = Vec::new();
        let Some(pane) = self.panes.get(self.active_pane) else { return occupied; };
        for view in std::iter::once(&pane.control).chain(pane.viewport.mounts.iter().map(|m| &m.view).filter(|v| *v != &pane.control)) {
            let view = view.read(cx);
            if view.host.parsed.identity.revision != self.status().revision || view.host.pending_count() != 0 { continue; }
            let Some((layout, origin, visible)) = view.visible_review_layout() else { continue; };
            let clip = column.intersect(&visible);
            if !clip.is_empty() { collect_review_content(layout, origin, clip, &mut occupied); }
        }
        occupied
    }

    pub(crate) fn review_bubble_bounds(&self, cx: &App) -> Vec<Bounds<Pixels>> {
        let mut bounds = Vec::new();
        self.with_review_row(self.active_pane, cx, |row| {
            bounds.push(row.bounds);
            None::<()>
        });
        bounds
    }

    // 浮卡在捕获阶段让出真实的段旁点击，由气泡在冒泡阶段完成切换及草稿确认。
    pub(crate) fn review_gutter_contains(&self, position: gpui::Point<Pixels>, cx: &App) -> bool {
        self.panes.iter().enumerate().any(|(i, pane)| pane.scroll.bounds().contains(&position)
            && self.with_review_row(i, cx, |row| row.bounds.contains(&position).then_some(())).is_some())
    }

    /// 取活动栏实际排版后的可用区与正文列，包含分栏、缩放及大纲避让产生的偏移。
    pub(crate) fn review_popup_area(&self) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
        let scroll = &self.panes.get(self.active_pane)?.scroll;
        let viewport = scroll.bounds();
        let usable = usable_pane(viewport, scroll.max_offset().y > px(0.));
        let mut body = scroll.bounds_for_item(0)?;
        body.origin += scroll.offset();
        (!usable.is_empty() && body.size.width > px(0.)).then_some((usable, body))
    }

    pub(crate) fn review_anchor(&self, id: &str, cx: &App) -> Option<Bounds<Pixels>> {
        let index = self.reviews().iter().position(|item| item.id == id)?;
        self.with_review_row(self.active_pane, cx, |row| row.indices.contains(&index).then_some(row.bounds))
    }

    pub(crate) fn review_group(&self, id: &str, cx: &App) -> Vec<&str> {
        let items = self.reviews();
        let Some(index) = items.iter().position(|item| item.id == id && !item.resolved && item.range().is_some()) else { return Vec::new(); };
        self.with_review_row(self.active_pane, cx, |row| row.indices.contains(&index).then(||
            row.indices.iter().map(|&i| items[i].id.as_str()).collect())).unwrap_or_default()
    }

    pub(super) fn sync_review_marks(&self, cx: &mut Context<Self>) {
        let book = &self.metadata.reviews;
        // 关闭时仍要走一遍已挂载窗口，清掉上次绘制的虚线和气泡命中区域。
        let visible = cx.global::<crate::settings::Settings>().reviews_enabled && !book.items.is_empty();
        let active = active_review_index(&book.items, self.metadata.active_review.as_deref());
        for pane in &self.panes {
            pane.review_hover.set(None);
            for view in std::iter::once(&pane.control).chain(pane.viewport.mounts.iter().map(|m| &m.view).filter(|v| *v != &pane.control)) {
                let control = view.read(cx);
                let id = &control.host.parsed.identity;
                let show = visible && self.status().revision == id.revision;
                if !show && control.review_marks.is_none() { continue; }
                let active = active.filter(|&i| book.items[i].from < id.to_byte && book.items[i].to > id.from_byte);
                if show && let Some(marks) = &control.review_marks && marks.identity == *id
                    && Arc::ptr_eq(&marks.book, book) && Rc::ptr_eq(&marks.hover, &pane.review_hover) {
                    if marks.active != active {
                        view.update(cx, |v, cx| {
                            if let Some(marks) = v.review_marks.as_mut() { marks.active = active; }
                            cx.notify();
                        });
                    }
                    continue;
                }
                let marks = show.then(|| ReviewMarks {
                    identity: id.clone(), book: book.clone(), ranges: highlight_ranges(&book.items, id.from_byte..id.to_byte),
                    active, hover: pane.review_hover.clone(), rows: Default::default(),
                });
                view.update(cx, |v, cx| { v.review_marks = marks; cx.notify(); });
            }
        }
    }

    pub(super) fn review_gutter(&self, pane: usize, view: &Entity<NomoMark>, cx: &Context<Self>) -> impl IntoElement {
        let scroll = self.panes[pane].scroll.clone();
        let owner = cx.entity().downgrade();
        let view = view.downgrade();
        let clicked = view.clone();
        let zoom = cx.global::<crate::settings::Settings>().zoom;
        let outline = self.metadata.review_outline;
        let revision = self.status().revision;
        gpui::canvas(
            move |bounds, window, cx| {
                let mut hits = Vec::new();
                let Some(view) = view.upgrade() else { return hits; };
                let v = view.read(cx);
                let Some(marks) = &v.review_marks else { return hits; };
                let id = &marks.identity;
                let mut rows = marks.rows.borrow_mut();
                rows.clear();
                let viewport = scroll.bounds();
                let clip = Bounds::new(point(viewport.left(), bounds.top()), size(viewport.size.width, bounds.size.height))
                    .intersect(&viewport).intersect(&window.content_mask().bounds);
                if clip.is_empty() || clip.size.width < px(9.0) || v.host.pending_count() != 0
                    || *id != v.host.parsed.identity || id.revision != revision { return hits; }
                for (index, note) in marks.book.items.iter().enumerate() {
                    if note.resolved || note.detached || note.from < id.from_byte || note.from >= id.to_byte { continue; }
                    let Some((_, caret)) = v.caret_bounds(note.from) else { continue; };
                    group_rows(&mut rows, index, caret, clip, zoom);
                }
                if rows.is_empty() { return hits; }
                // 只遍历一次有批注的可见片段，复用本帧排版，不重新测量文字。
                let mut content = Vec::new();
                if let Some((layout, origin, visible)) = v.visible_review_layout() {
                    collect_review_content(layout, origin, visible.intersect(&clip), &mut content);
                }
                rows.retain_mut(|row| {
                    let Some(rect) = line_bubble(row.bounds, &content, bounds.right(), viewport.right(),
                        outline, row.indices.len(), zoom) else { return false; };
                    row.bounds = rect;
                    true
                });
                for row in rows.iter() {
                    let count = row.indices.len();
                    let hit = window.insert_hitbox(row.bounds, gpui::HitboxBehavior::BlockMouseExceptScroll);
                    let (index, active) = bubble_target(row, marks.active);
                    if row.bounds.contains(&window.mouse_position()) {
                        marks.hover.set(Some((hit.id, index)));
                    }
                    hits.push((marks.book.items[index].id.clone(), row.bounds, hit, count, active));
                }
                hits
            },
            move |_, hits, window, cx| {
                if hits.is_empty() { return; }
                let theme = Theme::ui(cx);
                let mut hovered = None;
                for (_, rect, hit, count, active) in &hits {
                    let over = window.is_window_hovered() && hit.is_hovered(window);
                    if over { hovered = Some(hit.id); }
                    window.set_cursor_style(gpui::CursorStyle::PointingHand, hit);
                    paint_bubble(*rect, *count, *active || over, &theme, zoom, window, cx);
                }
                // 普通画布命中区不会自行刷新。仅进入、换行或离开气泡时请求重绘。
                let repaint = window.current_view();
                let hits = Rc::new(hits);
                let hover_hits = hits.clone();
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Capture { return; }
                    let over = hover_hits.iter().rev().find(|(_, rect, hit, ..)|
                        rect.contains(&event.position) && window.is_window_hovered() && hit.is_hovered(window));
                    if over.map(|(_, _, hit, ..)| hit.id) != hovered { cx.notify(repaint); }
                });
                window.on_mouse_event(move |event: &gpui::MouseDownEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Bubble || event.button != MouseButton::Left { return; }
                    let Some((id, ..)) = hits.iter().find(|(_, bounds, hit, ..)| bounds.contains(&event.position) && hit.is_hovered(window)) else { return; };
                    let Some(view) = clicked.upgrade() else { return; };
                    let _ = owner.update(cx, |host, cx| {
                        if host.hidden || host.closed || host.status().revision != revision { return; }
                        if !host.promote(&view, cx) { return; }
                        cx.emit(DocumentEvent::Review(Some(id.clone())));
                        cx.stop_propagation();
                    });
                });
            },
        ).absolute().top_0().left_0().size_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn review_content_uses_window_coordinates_and_clips_scrolled_blocks_to_the_card_column() {
        use crate::markdown::render::{BlockLayout, DisplayItem};
        let layout = BlockLayout { height: 500., items: vec![
            DisplayItem::Image { x: 0., y: 55., w: 300., h: 80., path: None, source: 0..10 },
            DisplayItem::Embed { x: 0., y: 165., w: 150., h: 24., key: 7, source: 10..15 },
            DisplayItem::Image { x: 0., y: 400., w: 300., h: 36., path: None, source: 11..22 },
        ] };
        let clip = Bounds::new(point(px(615.), px(80.)), size(px(100.), px(150.)));
        let mut blocks = Vec::new();
        collect_review_content(&layout, point(px(350.), px(-20.)), clip, &mut blocks);
        assert_eq!(blocks, [Bounds::new(clip.origin, size(px(35.), px(35.)))]);
    }

    #[test]
    fn review_list_highlights_resolved_only_while_active_and_skips_detached() {
        let items = [
            Review { id: "done".into(), from: 0, to: 7, resolved: true, ..Default::default() },
            Review { id: "lost".into(), from: 8, to: 12, detached: true, ..Default::default() },
        ];
        assert!(highlight_ranges(&items, 0..12).is_empty());
        assert_eq!(active_review_index(&items, Some("done")), Some(0));
        assert_eq!(active_review_index(&items, Some("lost")), None);
        assert_eq!(active_review_index(&items, None), None);
    }

    #[test]
    fn review_highlights_merge_overlaps_and_skip_resolved_or_detached() {
        let notes = [(0,10,false,false), (2,4,false,false), (9,15,false,false), (15,22,true,false),
            (23,30,false,false), (33,44,false,true)].map(|(from,to,resolved,detached)| Review { from, to, resolved, detached, ..Default::default() });
        assert_eq!(highlight_ranges(&notes, 3..40), vec![0..15, 23..30]);
        assert_eq!(highlight_ranges(&notes, 15..23), Vec::<Range<u64>>::new());
    }

    #[test]
    fn review_bubbles_leave_room_for_split_pane_scrollbar() {
        let viewport = Bounds::new(point(px(0.0), px(0.0)), size(px(300.0), px(200.0)));
        let strip = Bounds::new(point(px(271.0), px(0.0)), size(px(44.0), px(250.0)));
        assert_eq!(strip.intersect(&usable_pane(viewport, true)).size.width, px(17.0));
        assert_eq!(strip.intersect(&usable_pane(viewport, false)).size.width, px(29.0));
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn review_bubbles_follow_the_rendered_line_at_90_and_45_percent() {
        // 两张截图：正文栏右边界相差几百像素，文字末尾只差 8px。
        for (pane, body_right, line, wrapped, expected) in [
            (rect(104., 209., 1030., 22.), 1083., rect(155., 208., 581., 24.), rect(155., 252., 517., 24.), 768.),
            (rect(0., 214., 996., 22.), 731., rect(268., 213., 460., 24.), rect(268., 241., 117., 24.), 760.),
        ] {
            let bubble = line_bubble(pane, &[line, wrapped], px(body_right), pane.right(), None, 1, 1.).unwrap();
            assert_eq!(bubble.left(), px(expected));
            assert_eq!(bubble.left() - line.right(), px(32.));
            assert_eq!(bubble.center().y, pane.center().y);
            assert!(pane.right() - bubble.right() >= px(32.));
        }
    }

    #[test]
    fn review_bubbles_ignore_column_width_and_follow_different_row_ends() {
        let row = rect(200., 100., 1200., 22.);
        let first = rect(230., 100., 175., 22.);
        let tail = rect(409., 100., 181., 22.);
        let next = rect(230., 122., 74., 22.);
        for (room, popup_gap) in [(150., 20.), (250., 20.), (284., 23.), (350., 28.), (400., 32.), (600., 32.)] {
            // 百分比仅保留给按栏定位的浮卡。行尾气泡与栏宽无关。
            assert_eq!(DocumentHost::review_body_gap(px(room)), px(popup_gap));
            let place = |top| line_bubble(rect(200., top, 1200., 22.), &[tail, next, first],
                row.right() - px(room), row.right(), None, 1, 1.).unwrap();
            assert_eq!(place(100.).left(), tail.right() + px(32.));
            assert_eq!(place(122.).left(), next.right() + px(32.));
        }
    }

    #[test]
    fn review_bubbles_clear_the_outline_only_where_it_overlaps_the_row() {
        let row = rect(120., 100., 1000., 22.);
        let text = rect(250., 100., 408., 22.);
        let place = |outline| line_bubble(row, &[text], px(860.), row.right(), outline, 1, 1.);
        assert_eq!(place(None).unwrap().left(), px(690.));
        assert_eq!(place(Some(rect(670., 360., 185., 250.))).unwrap().left(), px(690.));
        assert_eq!(place(Some(rect(180., 95., 185., 250.))).unwrap().left(), px(690.));
        let outline = rect(670., 95., 185., 250.);
        let narrow = place(Some(outline)).unwrap();
        assert_eq!(narrow.size.width, px(12.));
        assert_eq!(narrow.right(), outline.left());
        assert!(place(Some(rect(663., 95., 185., 250.))).is_none());
    }

    #[test]
    fn review_bubbles_leave_room_for_counts_at_each_zoom() {
        let row = rect(0., 90., 1050., 22.);
        let text = rect(160., 90., 290., 22.);
        for zoom in [0.75, 1., 1.5, 2.] {
            let bubble = line_bubble(row, &[text], px(790.), row.right(), None, crate::reviews::MAX_REVIEWS, zoom).unwrap();
            assert_eq!(bubble.left() - text.right(), px(32.));
            assert_eq!(bubble.size.width, bubble_width(crate::reviews::MAX_REVIEWS, zoom));
            assert!(bubble.size.width >= bubble_width(100, zoom));
        }
    }

    #[test]
    fn review_bubbles_keep_a_narrow_margin_clear_of_text_and_scrollbar() {
        let row = rect(0., 0., 500., 22.);
        let place = |end| line_bubble(row, &[], px(end), row.right(), None, 1, 1.).unwrap();
        let narrow = place(475.);
        assert_eq!(narrow.left(), px(476.));
        assert_eq!(narrow.right(), px(488.));
        assert_eq!(narrow.size.width, px(12.));
        let split = place(468.);
        assert_eq!(split.left() - px(468.), px(8.));
        assert_eq!(split.right(), px(488.));
        assert_eq!(split.size.width, px(12.));
    }

    #[test]
    fn review_bubbles_share_remaining_space_on_full_lines_without_hitting_the_window_edge() {
        let row = rect(250., 120., 1030., 22.);
        for (room, gap, outside) in [(51., 9., 12.), (61., 16., 15.), (62., 16., 16.), (80., 25., 25.), (94., 32., 32.)] {
            let text = rect(250., 120., 1030. - room, 22.);
            let bubble = line_bubble(row, &[text], text.right(), row.right(), None, 1, 1.).unwrap();
            assert_eq!(bubble.left() - text.right(), px(gap));
            assert_eq!(bubble.size.width, bubble_width(1, 1.));
            assert_eq!(row.right() - bubble.right(), px(outside));
            assert!(!bubble.intersects(&text));
        }
    }

    #[test]
    fn review_bubbles_group_by_visual_row_and_preserve_document_order() {
        let clip = Bounds::new(point(px(100.0), px(20.0)), size(px(32.0), px(80.0)));
        let mut rows = Vec::new();
        for (index, (y, height)) in [(40.0, 20.0), (60.0, 20.0), (42.0, 16.0), (6.0, 20.0), (96.0, 20.0)].into_iter().enumerate() {
            let caret = Bounds::new(point(px(0.0), px(y)), size(px(1.0), px(height)));
            group_rows(&mut rows, index, caret, clip, 1.0);
        }
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].indices, vec![0, 2]);
        assert_eq!(rows[1].indices, vec![1]);
        assert_eq!(bubble_target(&rows[0], None), (0, false));
        assert_eq!(bubble_target(&rows[0], Some(2)), (2, true));
        assert_eq!(bubble_target(&rows[1], Some(2)), (1, false));
        assert_eq!(rows[0].bounds.left(), clip.left());
        assert!(rows[0].bounds.bottom() <= rows[1].bounds.top());
    }

    #[test]
    fn review_bubbles_clip_hitboxes_without_displacing_the_source_row() {
        let clip = Bounds::new(point(px(64.0), px(8.0)), size(px(40.0), px(36.0)));
        let mut rows = Vec::new();
        let caret = Bounds::new(point(px(0.0), px(0.0)), size(px(1.0), px(24.0)));
        group_rows(&mut rows, 0, caret, clip, 1.0);
        assert_eq!(rows[0].bounds.top(), clip.top());
        assert_eq!(rows[0].bounds.bottom(), px(23.0));
        group_rows(&mut rows, 1, caret, clip, 1.0);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].indices, vec![0, 1]);
    }
}
