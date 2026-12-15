//! 段旁浮卡，以及浮卡和批注列表共用的菜单与外部点击处理。
use super::*;
use gpui::{Bounds, Pixels, point, size};

pub(super) type MenuBounds = Rc<Cell<Option<Bounds<Pixels>>>>;

const CARD_WIDTH: f32 = 278.;
const CARD_MIN_WIDTH: f32 = 184.;
const CARD_PADDING_Y: f32 = 9.;
const BUBBLE_GAP: Pixels = px(10.);

#[derive(Clone, Copy)]
struct ReviewSlot {
    column: Bounds<Pixels>,
    // 同排放不下时，整张卡留在原文行上方或下方。
    stagger: bool,
}

impl ReviewSlot {
    fn max_height(self, anchor: Bounds<Pixels>) -> Pixels {
        if !self.stagger { return self.column.size.height; }
        let first = self.column.top().ceil();
        let end = self.column.bottom().floor();
        let above = (anchor.top() - BUBBLE_GAP).floor() - first;
        let below = end - (anchor.bottom() + BUBBLE_GAP).ceil();
        above.max(below).min(end - first).max(px(0.))
    }
}

/// 先定列宽，保留上下两个方向。批注换行取决于这一宽度，测高后才能判断哪块空白放得下。
fn review_slot(anchor: Bounds<Pixels>, at_bubble: bool, pane: Bounds<Pixels>, body: Bounds<Pixels>,
    outline: Option<Bounds<Pixels>>, controls: Option<Bounds<Pixels>>) -> Option<ReviewSlot> {
    let edge = px(8.);
    let min_width = px(CARD_MIN_WIDTH);
    let width = px(CARD_WIDTH);
    // 大纲和状态栏旁保留完整五行输入空间。
    let full_height = px(5. * 22. + 2. * (CARD_PADDING_Y + 1.));
    let mut area = pane.inset(edge);
    if let Some(bar) = controls.filter(|r| area.intersects(r) && r.top() > area.top() + full_height) {
        area.size.height = bar.top() - edge - area.top();
    }
    if let Some(panel) = outline.filter(|r| area.intersects(r)) {
        let panel = panel.dilate(edge);
        if panel.bottom() <= anchor.top() - edge && area.bottom() - panel.bottom() >= full_height {
            area = Bounds::from_corners(point(area.left(), panel.bottom()), area.bottom_right());
        } else if panel.top() >= anchor.top() + full_height {
            area.size.height = panel.top() - area.top();
        } else if panel.center().x >= body.center().x {
            area.size.width = (panel.left() - area.left()).max(px(0.));
        } else {
            area = Bounds::from_corners(point(panel.right(), area.top()), area.bottom_right());
        }
    }
    if area.is_empty() { return None; }

    // 错开标记和右键新增共用正文间距。空间不足时先缩小间距，尽量把整张卡留在正文外。
    let margin = DocumentHost::review_margin(pane, body.right(), outline);
    let target_gap = DocumentHost::review_body_gap(margin);
    let body_gap = |room: Pixels| (room - min_width).clamp(edge, target_gap);
    let right = (body.right() + body_gap(area.right() - body.right())).max(area.left());
    let left = (body.left() - body_gap(body.left() - area.left())).min(area.right());
    // 行尾气泡右边的空白可能仍在正文栏内。测高时再避让后续行，新增批注仍从栏外展开。
    let beside = (anchor.right() + BUBBLE_GAP).max(if at_bubble { area.left() } else { right });
    let free = area.right() - right;
    let (x, w, stagger) = if area.right() - beside >= min_width {
        (beside, width.min(area.right() - beside), false)
    } else if free < min_width && left - area.left() >= min_width {
        let w = width.min(left - area.left());
        (left - w, w, false)
    } else {
        // 侧边不足时贴栏放置。短文末尾能放下整张浮卡时，沿用正常宽度。
        let after = body.bottom() + px(16.);
        let top = (anchor.bottom() + BUBBLE_GAP).max(area.top());
        if free < min_width && area.bottom() - after.max(top) >= full_height && after - top <= full_height {
            area = Bounds::from_corners(point(area.left(), top.max(after)), area.bottom_right());
            let w = width.min(area.size.width);
            (area.right() - w, w, true)
        } else {
            let w = free.clamp(min_width, width).min(area.size.width);
            let x = if free < min_width && left - area.left() > free + edge * 2. { area.left() } else { area.right() - w };
            (x, w, true)
        }
    };
    let slot = ReviewSlot { column: Bounds::new(point(x, area.top()), size(w, area.size.height)), stagger };
    (slot.max_height(anchor) > px(0.)).then_some(slot)
}

// 在浮卡这一列沿高度累计占用面积。只用视口内的像素行，避免为每个候选位置重新遍历长段落和表格。
fn coverage(column: Bounds<Pixels>, blocks: &[Bounds<Pixels>]) -> Vec<i64> {
    let first = column.top().ceil();
    let rows = f32::from(column.bottom().floor() - first) as usize;
    let mut area = vec![0; rows + 1];
    for block in blocks {
        let rect = column.intersect(block);
        if rect.is_empty() { continue; }
        let from = (f32::from(rect.top().floor() - first) as usize).min(rows);
        let to = (f32::from(rect.bottom().ceil() - first) as usize).min(rows);
        let width = f32::from(rect.size.width.ceil()) as i64;
        area[from] += width;
        area[to] -= width;
    }
    let (mut width, mut total) = (0, 0);
    for row in &mut area {
        width += *row;
        *row = total;
        total += width;
    }
    area
}

fn review_top(anchor: Bounds<Pixels>, column: Bounds<Pixels>, height: Pixels, stagger: bool,
    bubbles: &[Bounds<Pixels>], content: &[Bounds<Pixels>]) -> Pixels {
    let first = column.top().ceil();
    let last = (column.bottom().floor() - height.ceil()).max(first);
    let aligned = (anchor.top() - px(CARD_PADDING_Y)).round().clamp(first, last);
    let above = (anchor.top() - BUBBLE_GAP).floor() - height.ceil();
    let below = (anchor.bottom() + BUBBLE_GAP).ceil();
    // 能在气泡右侧同排展开时，通常无需再找空白。
    let beside = Bounds::new(point(column.left(), aligned), size(column.size.width, height));
    if !stagger && !bubbles.iter().chain(content).any(|r| beside.intersects(r)) { return aligned; }

    let markers = coverage(column, bubbles);
    let text = coverage(column, content);
    let rows = text.len() - 1;
    let h = (f32::from(height.ceil()) as usize).min(rows);
    // 无法完全避开时，先保留其他气泡的点击区，再减少遮住的正文。间隙恰好够高时允许贴边。
    (0..=rows - h).filter_map(|i| {
        let y = first + px(i as f32);
        if stagger && y > above && y < below { return None; }
        let j = i + h;
        let distance = if stagger { (y - above).abs().min((y - below).abs()) } else { (y - aligned).abs() };
        let clear = |area: &[i64]| area[(j + 4).min(rows)] == area[i.saturating_sub(4)];
        let score = (markers[j] - markers[i], text[j] - text[i], !(clear(&markers) && clear(&text)), distance, y < below);
        Some((score, y))
    }).min_by_key(|(score, _)| *score).map_or_else(|| {
        // 拖动窗口时锚点可能在测量后移动，临时贴到空间更大的一端。
        if anchor.center().y < column.center().y { last } else { first }
    }, |(_, y)| y)
}

pub(super) struct ReviewPopup {
    pub(super) document: gpui::WeakEntity<DocumentHost>,
    pub(super) kind: PopupKind,
    fallback: Bounds<Pixels>,
    at_margin: bool,
    pub(super) more: bool,
}

impl Draft {
    fn keep_open(&self, cx: &App) -> bool {
        let field = self.field.read(cx);
        field.is_composing() || self.target.modified(&field.content)
    }

    fn needs_target(&self, revision: u64) -> bool {
        matches!(&self.target, DraftTarget::Add(target) if target.revision != revision)
    }
}

// 只给多条批注显示一个循环切换入口。
fn next_note<'a>(ids: impl IntoIterator<Item = &'a str>, current: &str) -> Option<(usize, usize, &'a str)> {
    let mut ids = ids.into_iter().peekable();
    let first = *ids.peek()?;
    let position = ids.position(|id| id == current)? + 1;
    let next = ids.peek().copied().unwrap_or(first);
    let total = position + ids.count();
    (total > 1).then_some((position, total, next))
}

impl Workspace {
    pub(super) fn dismiss_review_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popup) = self.review_ui.popup.take() else { return; };
        let draft = self.review_ui.draft.take();
        if let Some(doc) = popup.document.upgrade() {
            if popup.kind.id().is_some() {
                doc.update(cx, |host, cx| host.set_active_review(None, cx));
            }
            // 仅在输入框仍持有焦点时还给原文，避免抢走其他控件的焦点。
            if draft.is_some_and(|d| d.field.focus_handle(cx).is_focused(window))
                && self.document().as_ref() == Some(&doc) && !window.has_active_prompt() {
                window.focus(&doc.focus_handle(cx), cx);
            }
        }
        cx.notify();
    }

    fn review_corner(&self, window: &Window) -> Bounds<Pixels> {
        let origin = self.outline_ui.bounds.get().filter(|area| !area.is_empty())
            .map(|area| point(area.right() - px(24.), area.top() + px(6.)))
            .unwrap_or_else(|| point(window.viewport_size().width - px(24.), px(80.)));
        Bounds::new(origin, size(px(0.), px(0.)))
    }

    pub(super) fn position_review_popup(&mut self, document: &Entity<DocumentHost>, kind: PopupKind,
        margin: Option<Bounds<Pixels>>, window: &Window, cx: &mut Context<Self>) {
        let fallback = margin.or_else(|| document.read(cx).selection_anchor(cx).filter(|bounds| {
            let viewport = window.viewport_size();
            bounds.top() >= px(0.) && bounds.bottom() <= viewport.height && bounds.left() <= viewport.width && bounds.left() >= px(0.)
        })).unwrap_or_else(|| Bounds::new(window.mouse_position(), size(px(0.), px(0.))));
        document.update(cx, |host, cx| host.set_active_review(kind.id(), cx));
        self.review_ui.popup = Some(ReviewPopup {
            document: document.downgrade(), kind, fallback, at_margin: false, more: false,
        });
        cx.notify();
    }

    pub(in crate::ui::workspace) fn render_review_popup(&mut self, outline: Option<Bounds<Pixels>>,
        theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.review_ui.popup.as_ref()?;
        let Some(document) = state.document.upgrade().filter(|doc| self.document().as_ref() == Some(doc) && !self.mini.active()) else {
            if self.review_ui.draft.is_none() { self.dismiss_review_popup(window, cx); }
            return None;
        };
        let host = document.read(cx);
        let owner = document.entity_id();
        let draft = self.review_ui.draft.as_ref().filter(|d| d.document.upgrade().as_ref() == Some(&document));
        // 正常情况由列表行承载输入框。撤销或重载移除了原条目时，保留有改动的草稿供复制。
        if let PopupKind::Listed { id } = &state.kind {
            if host.reviews().iter().any(|item| &item.id == id) { return None; }
            if !draft.is_some_and(|d| d.keep_open(cx)) {
                self.dismiss_review_popup(window, cx);
                return None;
            }
        }
        let locale = ToolbarLocale::current(cx);
        let mut anchor = if state.kind.at_corner() { self.review_corner(window) } else { state.fallback };
        let mut panel = floating_card("review-popup", theme).relative().rounded(px(11.)).occlude()
            .flex().flex_col().gap(px(6.)).w(px(CARD_WIDTH)).py(px(CARD_PADDING_Y)).pl(px(14.)).pr(px(8.));
        let mut row = div().flex().flex_none().w_full().items_start().gap(px(6.));
        let menu_bounds = MenuBounds::default();
        if let Some(draft) = draft {
            row = row.child(div().flex_1().min_w_0().flex().flex_col()
                .child(div().w_full().flex().flex_none().child(draft.field.clone())));
        }
        match &state.kind {
            PopupKind::Add => {
                let draft = draft?;
                if draft.needs_target(host.status().revision) {
                    panel = panel.child(div().flex().items_center().gap(px(4.)).text_size(px(12.)).text_color(theme.callout_caution)
                        .child(div().flex_1().child(locale.app_text("review.newTarget")))
                        .child(small_icon_button("review-reattach-draft", IconName::Link, true, theme)
                            .tooltip(tooltip(locale.app_text("review.reattach")))
                            .on_click(cx.listener(|w, _, window, cx| w.update_review_target(window, cx)))));
                }
                row = row.pr(px(6.));
            }
            PopupKind::Reattach { id } => {
                if host.editing_locked() || !host.reviews().iter().any(|r| r.id == *id) {
                    self.dismiss_review_popup(window, cx);
                    return None;
                }
                let id = id.clone();
                row = row.items_center().text_size(px(13.)).text_color(theme.fg)
                    .child(div().flex_1().child(locale.app_text("review.chooseTarget")))
                    .child(small_icon_button("review-attach", IconName::Check, true, theme)
                        .tooltip(tooltip(locale.app_text("review.reattach")))
                        .on_click(cx.listener(move |w, _, window, cx| w.review_action(owner, &id, Action::Reattach, window, cx))))
                    .child(small_icon_button("review-stop-attach", IconName::Close, false, theme)
                        .tooltip(tooltip(locale.app_text("shortcuts.cancel")))
                        .on_click(cx.listener(|w, _, window, cx| w.dismiss_review_popup(window, cx))));
            }
            PopupKind::Listed { .. } => {
                panel = panel.child(div().text_size(px(12.)).text_color(theme.callout_caution)
                    .child(locale.app_text("review.changed")));
            }
            PopupKind::Note { id } => {
                let item = host.reviews().iter().find(|item| &item.id == id);
                let margin = host.review_anchor(id, cx);
                if let Some(rect) = margin { anchor = rect; }
                // 新修订第一帧可能还没有段旁坐标。确实滚出视口时，仍保留已经修改的草稿。
                if (item.is_none() || (state.at_margin && margin.is_none())) && !draft.is_some_and(|d| d.keep_open(cx)) {
                    self.dismiss_review_popup(window, cx);
                    return None;
                }
                if let Some(item) = item {
                    if draft.is_none() {
                        row = row.child(div().id(SharedString::from(format!("review-popup-body-{id}"))).flex_1().min_w_0()
                            .max_h(px(110.)).overflow_y_scroll().text_color(theme.fg)
                            .text_size(px(14.)).line_height(px(22.)).child(item.body.clone()));
                    }
                    row = row.child(self.review_controls(&document, item, menu_bounds.clone(), theme, cx));
                } else {
                    panel = panel.child(div().text_size(px(12.)).text_color(theme.callout_caution)
                        .child(locale.app_text("review.changed")));
                }
                if margin.is_some() && let Some(p) = &mut self.review_ui.popup {
                    p.at_margin = true;
                    p.fallback = anchor;
                }
            }
        }
        let state = self.review_ui.popup.as_ref()?;
        let kind = state.kind.clone();
        let place = if !kind.at_corner() && let Some((pane, body)) = host.review_popup_area()
            && let Some(slot) = review_slot(anchor, state.at_margin, pane, body, outline, self.status_ui.controls_bounds(cx.global::<Settings>())) {
            panel = panel.max_h(slot.max_height(anchor));
            let doc = document.downgrade();
            let note = kind.id().map(str::to_owned);
            PopupPlacement::Within { area: slot.column, top: Box::new(move |column, measured, cx| {
                let Some(doc) = doc.upgrade() else { return anchor.top(); };
                let host = doc.read(cx);
                let anchor = note.as_deref().and_then(|id| host.review_anchor(id, cx)).unwrap_or(anchor);
                let bubbles = host.review_bubble_bounds(cx);
                let content = if column.intersects(&body) { host.review_content_bounds(column, cx) } else { Vec::new() };
                review_top(anchor, column, measured.height, slot.stagger, &bubbles, &content)
            }) }
        } else if matches!(kind, PopupKind::Add) {
            PopupPlacement::BelowLeft
        } else {
            PopupPlacement::BelowRight
        };
        panel = panel.child(row);
        if draft.is_some_and(|d| d.field.read(cx).content.len() > crate::reviews::MAX_BODY_BYTES) {
            panel = panel.child(div().text_size(px(12.)).text_color(theme.callout_caution).child(locale.app_text("review.tooLong")));
        }
        let panel = self.review_surface(panel, owner, menu_bounds, cx);
        Some(gpui::deferred(popup("review-popup-motion", PopupAnchor::Bounds(anchor), place, panel,
            self.explorer.reduce_motion)).with_priority(4).into_any_element())
    }

    pub(super) fn review_surface(&self, panel: gpui::Stateful<gpui::Div>, owner: gpui::EntityId,
        menu_bounds: MenuBounds, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let panel = panel.on_mouse_down(MouseButton::Left, cx.listener(|w, _, _, cx| {
                cx.stop_propagation();
                if let Some(p) = &mut w.review_ui.popup && p.more { p.more = false; cx.notify(); }
            }))
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
        let Some(state) = &self.review_ui.popup else { return panel; };
        let kind = state.kind.clone();
        let field = self.review_ui.draft.as_ref().map(|d| d.field.entity_id());
        panel.on_mouse_down_out(cx.listener(move |w, event: &gpui::MouseDownEvent, window, cx| {
                if menu_bounds.get().is_some_and(|b| b.contains(&event.position)) { return; }
                let Some(doc) = w.document().filter(|doc| doc.entity_id() == owner) else { return; };
                if w.review_ui.popup.as_ref().is_none_or(|p| p.kind != kind || p.document.upgrade().as_ref() != Some(&doc))
                    || w.review_ui.draft.as_ref().map(|d| d.field.entity_id()) != field { return; }
                // 关联时允许选取原文。点击气泡交给气泡自身，否则提前提交会让旧帧的命中修订失效。
                if event.button == MouseButton::Left && (doc.read(cx).review_gutter_contains(event.position, cx)
                    || w.review_ui.choosing_target() && w.outline_ui.bounds.get().is_some_and(|r| r.contains(&event.position))) { return; }
                if let Some(draft) = &w.review_ui.draft {
                    if draft.needs_target(doc.read(cx).status().revision) && !draft.field.read(cx).is_composing()
                        && draft.keep_open(cx) { return; }
                    if !w.finish_review_draft(&doc, window, cx) {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                } else {
                    w.dismiss_review_popup(window, cx);
                }
            }))
    }

    pub(super) fn review_more(&self, document: &Entity<DocumentHost>, item: &Review,
        bounds: MenuBounds, theme: &Theme, cx: &Context<Self>) -> gpui::Div {
        let locale = ToolbarLocale::current(cx);
        let more = self.review_ui.popup.as_ref().is_some_and(|p| p.more);
        let mut trigger = div().relative().flex_none().size(px(22.)).child(
            div().id("review-more").size_full().rounded(px(5.)).flex().items_center().justify_center()
                .text_size(px(15.)).text_color(theme.muted).cursor_pointer().hover(|s| s.bg(theme.hover).text_color(theme.fg))
                .when(more, |el| el.bg(theme.sidebar_active)).child("···")
                .tooltip(tooltip(locale.app_text("shortcuts.more")))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|w, _, _, cx| {
                    if let Some(p) = &mut w.review_ui.popup { p.more = !p.more; cx.notify(); }
                })));
        if more {
            let menu = self.review_menu(document, item, bounds, theme, cx);
            trigger = trigger.child(gpui::deferred(popup("review-actions-motion", PopupAnchor::Parent,
                PopupPlacement::BelowRight, menu, self.explorer.reduce_motion)).with_priority(5));
        }
        trigger
    }

    fn review_controls(&self, document: &Entity<DocumentHost>, item: &Review,
        bounds: MenuBounds, theme: &Theme, cx: &Context<Self>) -> gpui::Div {
        let locale = ToolbarLocale::current(cx);
        let owner = document.entity_id();
        let trigger = self.review_more(document, item, bounds, theme, cx);
        let mut tools = div().flex().flex_col().flex_none().items_center().gap(px(2.)).child(trigger);
        let next = next_note(document.read(cx).review_group(&item.id, cx), &item.id);
        if let Some((position, total, next)) = next {
            let id = next.to_owned();
            tools = tools.child(div().id("review-next").px(px(3.)).h(px(19.)).rounded(px(4.))
                .flex().items_center().text_size(px(11.)).text_color(theme.muted).cursor_pointer()
                .hover(|s| s.bg(theme.hover).text_color(theme.fg))
                .tooltip(tooltip(locale.app_text("review.next"))).child(format!("{position}/{total}"))
                .on_click(cx.listener(move |w, _, window, cx| {
                    if w.document().is_some_and(|doc| doc.entity_id() == owner) {
                        w.show_review_popup(PopupKind::Note { id: id.clone() }, window, cx);
                    }
                })));
        }
        tools
    }

    fn review_menu(&self, document: &Entity<DocumentHost>, item: &Review, bounds: MenuBounds,
        theme: &Theme, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let locale = ToolbarLocale::current(cx);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
        let menu = floating_card("review-actions", theme).relative().flex().flex_col().p(px(4.)).occlude()
            .min_w(px(146.)).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(gpui::canvas(move |rect, _, _| bounds.set(Some(rect)), |_, _, _, _| {})
                .absolute().top_0().left_0().size_full())
            .child(div().flex_none().px(px(9.)).py(px(5.)).text_size(px(12.)).text_color(theme.muted)
                .child(elapsed_label(item.created, now, locale)));
        if document.read(cx).editing_locked() { return menu; }
        let owner = document.entity_id();
        let row = |key: &'static str, glyph, color| div().id(key).flex().flex_none().items_center()
            .h(px(29.)).gap(px(8.)).px(px(9.)).rounded(px(5.)).cursor_pointer().hover(|s| s.bg(theme.hover))
            .text_size(px(13.)).text_color(color).child(icon(glyph, 14., color)).child(locale.app_text(key));
        let (glyph, key) = if item.resolved { (IconName::RotateCcw, "review.reopen") } else { (IconName::Check, "review.resolve") };
        let resolve = item.id.clone();
        let resolved = item.resolved;
        let link = item.id.clone();
        let delete = item.id.clone();
        menu.child(row(key, glyph, theme.fg)
                .on_click(cx.listener(move |w, _, window, cx| w.review_action(owner, &resolve, Action::Resolve(!resolved), window, cx))))
            .child(row("review.link", IconName::Link, theme.fg)
                .on_click(cx.listener(move |w, _, window, cx| {
                    if w.document().is_some_and(|doc| doc.entity_id() == owner) {
                        w.show_review_popup(PopupKind::Reattach { id: link.clone() }, window, cx);
                    }
                })))
            .child(row("review.delete", IconName::Trash2, theme.danger)
                .on_click(cx.listener(move |w, _, window, cx| w.delete_review(owner, &delete, window, cx))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    fn placed(slot: ReviewSlot, anchor: Bounds<Pixels>, h: f32, bubbles: &[Bounds<Pixels>], content: &[Bounds<Pixels>]) -> Bounds<Pixels> {
        let height = px(h).min(slot.max_height(anchor));
        let top = review_top(anchor, slot.column, height, slot.stagger, bubbles, content);
        Bounds::new(point(slot.column.left(), top), size(slot.column.size.width, height))
    }

    fn full_card(anchor: Bounds<Pixels>, pane: Bounds<Pixels>, body: Bounds<Pixels>,
        outline: Option<Bounds<Pixels>>, controls: Option<Bounds<Pixels>>) -> Option<Bounds<Pixels>> {
        let slot = review_slot(anchor, true, pane, body, outline, controls)?;
        Some(placed(slot, anchor, 130., &[anchor], &[]))
    }

    #[test]
    fn review_slot_opens_next_to_a_short_line_and_avoids_later_text_or_bubbles() {
        // 正文 90% 时，第一行在 x=736 结束，气泡在 x=768，正文栏一直延伸到 x=1083。
        let pane = rect(104., 50., 1030., 690.);
        let body = rect(155., 60., 928., 1100.);
        let anchor = rect(768., 209., 30., 22.);
        let slot = review_slot(anchor, true, pane, body, None, None).unwrap();
        let short = rect(155., 252., 517., 24.);
        let card = placed(slot, anchor, 64., &[anchor], &[short]);
        assert_eq!(card.left(), anchor.right() + BUBBLE_GAP);
        assert_eq!(card.top(), anchor.top() - px(CARD_PADDING_Y));
        assert_eq!(card.size.width, px(CARD_WIDTH));
        assert!(card.intersects(&body) && !card.intersects(&short));

        let long = rect(155., 252., 890., 24.);
        let next = rect(865., 253., 30., 22.);
        for (obstacle, moved) in [
            (long, placed(slot, anchor, 64., &[anchor], &[long])),
            (next, placed(slot, anchor, 64., &[anchor, next], &[short])),
        ] {
            assert_eq!(moved.left(), card.left());
            assert!(moved.bottom() <= obstacle.top() && moved.bottom() >= anchor.bottom());
        }
    }

    #[test]
    fn review_slot_avoids_the_next_bubble_and_wrapped_lines_at_each_editor_width() {
        let pane = rect(250., 115., 1030., 706.);
        for (margin, gap) in [(283., 23.), (206., 20.), (129., 20.), (51., 9.)] {
            let body = rect(250. + margin, 117., 1030. - 2. * margin, 1200.);
            let x = f32::from(body.right()) + gap;
            let anchor = rect(x, 279., 30., 22.);
            let next = rect(x, 323., 30., 22.);
            let slot = review_slot(anchor, true, pane, body, None, None).unwrap();
            let lines = [rect(250. + margin, 305., 1020. - 2. * margin, 24.),
                rect(250. + margin, 329., 1010. - 2. * margin, 24.)];
            for height in [42., 64., 86., 130.] {
                let card = placed(slot, anchor, height, &[anchor, next], &lines);
                assert_eq!(card.intersect(&pane), card);
                assert!(!card.intersects(&anchor) && !card.intersects(&next));
                assert!(lines.iter().all(|r| !card.intersects(r)));
                if margin == 283. {
                    assert_eq!(card.left(), anchor.right() + BUBBLE_GAP);
                    assert_eq!(card.top(), anchor.top() - px(CARD_PADDING_Y));
                } else {
                    assert_eq!(card.bottom(), anchor.top() - BUBBLE_GAP);
                }
            }
        }
    }

    #[test]
    fn review_slot_uses_real_card_height_and_checks_the_first_note_without_markers() {
        let pane = rect(0., 0., 900., 600.);
        let body = rect(45., 20., 810., 1200.);
        let caret = rect(650., 132., 1., 22.);
        let slot = review_slot(caret, false, pane, body, None, None).unwrap();
        let lines = [rect(45., 155., 807., 24.), rect(45., 179., 780., 24.)];
        let short = placed(slot, caret, 64., &[], &lines);
        assert_eq!(short.bottom(), caret.top() - BUBBLE_GAP);
        let long = placed(slot, caret, 130., &[], &lines);
        assert!(long.top() >= lines[1].bottom());
        assert!(!long.intersects(&caret));
        // 同样的段落高度，短行右侧仍然可以放下卡片。
        let short_lines = [rect(45., 155., 400., 48.)];
        assert_eq!(placed(slot, caret, 64., &[], &short_lines).top(), caret.bottom() + BUBBLE_GAP);
    }

    #[test]
    fn review_slot_finds_a_gap_beyond_the_next_bubble_and_preserves_clicks_on_dense_pages() {
        let pane = rect(0., 0., 900., 600.);
        let body = rect(45., 20., 810., 1200.);
        let anchor = rect(863., 52., 25., 22.);
        let next = rect(863., 96., 25., 22.);
        let slot = review_slot(anchor, true, pane, body, None, None).unwrap();
        for content in [&[][..], &[body][..]] {
            let card = placed(slot, anchor, 86., &[anchor, next], content);
            assert!(card.top() >= next.bottom());
            assert!(!card.intersects(&anchor) && !card.intersects(&next));
            assert_eq!(card.intersect(&pane), card);
        }
    }

    #[test]
    fn review_slot_respects_fractional_edges_and_finds_an_exact_height_gap() {
        let anchor = rect(180., 85.5, 16., 22.);
        let slot = ReviewSlot { column: rect(10., 8., 190., 184.), stagger: true };
        assert_eq!(slot.max_height(anchor), px(74.));
        let card = placed(slot, anchor, 130., &[anchor], &[]);
        assert_eq!(card.top(), px(118.));
        assert!(!card.intersects(&anchor));
        let blocks = [rect(10., 8., 160., 120.), rect(10., 192., 160., 100.)];
        let taller = ReviewSlot { column: rect(10., 8., 190., 284.), stagger: true };
        let card = placed(taller, anchor, 64., &[anchor], &blocks);
        assert_eq!(card.top(), px(128.));
        assert!(blocks.iter().all(|r| !card.intersects(r)));
    }

    #[test]
    fn review_slot_uses_the_space_to_the_right_before_covering_the_next_line() {
        // 同一截图尺寸下，252px 留白对应 20px 间距，按钮右侧仍能同排放下整张卡。
        let body = rect(32., 32., 314., 950.);
        let button = rect(366., 37., 30., 22.);
        let next_line = rect(32., 109., 304., 22.);
        let slot = full_card(button, rect(0., 0., 598., 450.), body, None, None).unwrap();
        assert_eq!(button.left() - body.right(), px(20.));
        assert_eq!(slot.left() - button.right(), px(10.));
        assert_eq!(slot.size.width, px(184.));
        assert!(!slot.intersects(&next_line) && !slot.intersects(&button));
        let wide_button = rect(378., 37., 30., 22.);
        let wide = full_card(wide_button, rect(0., 0., 850., 450.), body, None, None).unwrap();
        assert_eq!(wide.left() - wide_button.right(), px(10.));
        assert_eq!(wide.size.width, px(CARD_WIDTH));
    }

    #[test]
    fn review_slot_uses_the_column_edge_for_a_new_note_and_stays_above_controls() {
        let pane = rect(200., 85., 1200., 800.);
        let body = rect(440., -500., 720., 1400.);
        let controls = rect(1080., 823., 296., 42.);
        let caret = rect(518., 770., 1., 22.);
        let slot = placed(review_slot(caret, false, pane, body, None, Some(controls)).unwrap(), caret, 130., &[], &[]);
        assert_eq!(slot.left() - body.right(), px(20.));
        assert!(slot.bottom() < controls.top() && slot.right() < pane.right());
    }

    #[test]
    fn review_slot_uses_left_margin_when_outline_occupies_the_right() {
        let pane = rect(150., 100., 1300., 700.);
        let body = rect(382., 132., 780., 1400.);
        let outline = rect(1204., 110., 230., 650.);
        let slot = full_card(rect(1178., 325., 30., 22.), pane, body, Some(outline), None).unwrap();
        assert!(slot.left() > pane.left());
        assert_eq!(body.left() - slot.right(), px(20.));
        assert!(!slot.intersects(&outline) && slot.size.width >= px(CARD_MIN_WIDTH));
    }

    #[test]
    fn review_slot_steps_below_the_marker_when_only_the_full_margin_fits() {
        let pane = rect(0., 0., 1100., 700.);
        let body = rect(220., 32., 660., 1000.);
        let button = rect(900., 110., 30., 22.);
        let slot = full_card(button, pane, body, None, None).unwrap();
        assert_eq!(slot.top() - button.bottom(), px(10.));
        assert_eq!(slot.left() - body.right(), px(20.));
        assert!(slot.right() < pane.right() && slot.size.width >= px(CARD_MIN_WIDTH));
    }

    #[test]
    fn review_slot_reduces_spacing_before_covering_the_body_in_a_tight_margin() {
        let pane = rect(0., 0., 1084., 700.);
        let body = rect(220., 32., 660., 1000.);
        let button = rect(896., 610., 30., 22.);
        let slot = full_card(button, pane, body, None, None).unwrap();
        assert_eq!(slot.left() - body.right(), px(12.));
        assert_eq!(slot.size.width, px(CARD_MIN_WIDTH));
        assert_eq!(button.top() - slot.bottom(), px(10.));
        assert!(!slot.intersects(&body) && !slot.intersects(&button));
    }

    #[test]
    fn review_slot_on_narrow_split_keeps_the_source_row_clear_and_stays_in_pane() {
        let pane = rect(604., 90., 430., 600.);
        let body = rect(636., 122., 366., 1024.);
        for y in [126., 349., 625.] {
            let button = rect(1005., y, 17., 22.);
            let slot = full_card(button, pane, body, None, None).unwrap();
            assert_eq!(slot.intersect(&pane), slot);
            assert_eq!(slot.right(), pane.right() - px(8.));
            assert!(!slot.intersects(&rect(636., y, 366., 22.)));
            assert!(slot.size.height >= px(130.));
        }
        let short = rect(636., 122., 366., 98.);
        let slot = full_card(rect(1005., 132., 17., 22.), pane, short, None, None).unwrap();
        assert!(slot.top() > short.bottom());
        assert_eq!(slot.size.width, px(CARD_WIDTH));
    }

    #[test]
    fn review_counter_cycles_within_the_group_and_hides_for_one() {
        assert_eq!(next_note(["a"], "a"), None);
        assert_eq!(next_note(["a", "b"], "gone"), None);
        let ids = ["a", "b", "c"];
        assert_eq!(next_note(ids, "a"), Some((1, 3, "b")));
        assert_eq!(next_note(ids, "b"), Some((2, 3, "c")));
        assert_eq!(next_note(ids, "c"), Some((3, 3, "a")));
    }
}
