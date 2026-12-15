//! 批注列表浮在编辑区上，按可见范围取行，只有选中的一行挂载输入框。
use super::*;
use super::review_popup::MenuBounds;
use gpui::{Bounds, Pixels, Point, point, size};

const POSITION: &str = "reviewListPosition";
const WIDTH: Pixels = px(262.);
const EDGE: Pixels = px(8.);
const HEADER: Pixels = px(40.);
const ROW: Pixels = px(84.);
const PADDING: Pixels = px(8.);

pub(super) struct ReviewList {
    pub(super) owner: gpui::EntityId,
    filter: Option<Filter>,
    scroll: UniformListScrollHandle,
    drag: Option<Drag>,
}

struct Drag {
    grab: Point<Pixels>,
    position: Point<Pixels>,
}

fn visible(filter: Option<Filter>, item: &Review) -> bool {
    filter.is_none_or(|f| f.matches(item))
}

impl ReviewList {
    fn new(owner: gpui::EntityId, filter: Option<Filter>) -> Self {
        Self { owner, filter, scroll: UniformListScrollHandle::new(), drag: None }
    }

    fn open_for(&self, owner: gpui::EntityId, items: &[Review]) -> bool {
        self.owner == owner && !items.is_empty()
    }

    // 从段旁气泡进入时，如果当前分类没有这条批注，恢复全部，避免把输入焦点交给隐藏行。
    pub(super) fn reveal(&mut self, items: &[Review], id: &str) -> Option<bool> {
        let item = items.iter().find(|r| r.id == id)?;
        if !visible(self.filter, item) { self.filter = None; }
        let row = items.iter().filter(|r| visible(self.filter, r)).position(|r| r.id == id)?;
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        Some(item.range().is_some())
    }
}

fn saved_position(settings: &Settings) -> Option<Point<Pixels>> {
    let values = settings.value(POSITION);
    let x = values["left"].as_f64()? as f32;
    let y = values["top"].as_f64()? as f32;
    (x.is_finite() && y.is_finite()).then(|| point(px(x), px(y)))
}

// 大纲和状态控件使用窗口坐标。列表和保存的位置始终使用编辑区坐标，不改变正文排版。
fn panel_bounds(area: Bounds<Pixels>, count: usize, position: Option<Point<Pixels>>,
    outline: Option<Bounds<Pixels>>, controls: Option<Bounds<Pixels>>) -> Bounds<Pixels> {
    let width = WIDTH.min((area.size.width - EDGE * 2.).max(px(0.)));
    let max_x = (area.size.width - width - EDGE).max(EDGE);
    let height = HEADER + PADDING + ROW * count.min(5) as f32;
    let mut pos = position.unwrap_or_else(|| point((max_x - EDGE).max(EDGE), EDGE * 2.));
    if position.is_none() && let Some(other) = outline
        && other.intersects(&Bounds::new(area.origin + pos, size(width, height))) {
        let left = other.left() - area.left() - width - EDGE;
        let below = other.bottom() - area.top() + EDGE;
        if left >= EDGE { pos.x = left; }
        else if below + height + EDGE <= area.size.height { pos.y = below; }
    }
    pos.x = pos.x.clamp(EDGE, max_x);
    let left = area.left() + pos.x;
    let bottom = controls.filter(|bar| area.intersects(bar) && left < bar.right() && left + width > bar.left())
        .map_or(area.bottom(), |bar| bar.top()) - area.top() - EDGE;
    let height = height.min((bottom - EDGE).max(px(0.)));
    pos.y = pos.y.clamp(EDGE, (bottom - height).max(EDGE));
    Bounds::new(pos, size(width, height))
}

impl Workspace {
    pub(in crate::ui::workspace) fn review_list_open(&self, cx: &App) -> bool {
        self.review_ui.list.as_ref().is_some_and(|list| self.tab().is_some_and(|tab| {
            list.open_for(tab.document.entity_id(), tab.document.read(cx).reviews())
        }))
    }

    pub(in crate::ui::workspace) fn toggle_review_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_review_list(!self.review_list_open(cx), None, window, cx);
    }

    pub(in crate::ui::workspace) fn browse_reviews(&mut self, filter: Filter, window: &mut Window, cx: &mut Context<Self>) {
        self.show_review_list(true, Some(filter), window, cx);
    }

    fn show_review_list(&mut self, show: bool, filter: Option<Filter>, window: &mut Window, cx: &mut Context<Self>) {
        if show && !cx.global::<Settings>().reviews_enabled { return; }
        let Some(doc) = self.document() else { return; };
        let owner = doc.entity_id();
        if self.mini.active() {
            self.notice = Some(ToolbarLocale::current(cx).app_text("review.fullWindow").into());
            cx.notify();
            return;
        }
        if show && !doc.read(cx).reviews().iter().any(|r| visible(filter, r)) {
            self.notice = Some(ToolbarLocale::current(cx).app_text("review.none").into());
            cx.notify();
            return;
        }
        if !self.prepare_document_transition(&doc, false, window, cx, move |w, window, cx| {
            if w.document().is_some_and(|doc| doc.entity_id() == owner) {
                w.show_review_list(show, filter, window, cx);
            }
        }) { return; }
        self.dismiss_review_popup(window, cx);
        self.review_ui.list = show.then(|| ReviewList::new(owner, filter));
        cx.notify();
    }

    pub(in crate::ui::workspace) fn render_review_list(&mut self, outline: Option<Bounds<Pixels>>,
        theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let doc = self.document()?;
        let owner = doc.entity_id();
        let list = self.review_ui.list.as_mut().filter(|list| list.owner == owner)?;
        let items = doc.read(cx).reviews();
        if items.is_empty() {
            self.review_ui.list = None;
            return None;
        }
        // 添加或重新关联时让出正文。结束后原列表继续显示，不叠第二张编辑卡。
        if let Some(p) = &self.review_ui.popup {
            let PopupKind::Listed { id } = &p.kind else { return None; };
            if p.document.upgrade().as_ref() != Some(&doc) { return None; }
            let active = items.iter().find(|r| &r.id == id)?;
            if !visible(list.filter, active) { list.filter = None; }
        }
        let area = self.outline_ui.bounds.get()?;
        let settings = cx.global::<Settings>();
        let controls = self.status_ui.controls_bounds(settings);
        let position = list.drag.as_ref().map(|d| d.position).or_else(|| saved_position(settings));
        let mut indices = list.filter.map(|f| items.iter().enumerate()
            .filter_map(|(i, r)| f.matches(r).then_some(i)).collect::<Vec<_>>());
        if indices.as_ref().is_some_and(Vec::is_empty) {
            list.filter = None;
            indices = None;
        }
        let count = indices.as_ref().map_or(items.len(), Vec::len);
        let bounds = panel_bounds(area, count, position, outline, controls);
        if bounds.size.height <= HEADER + PADDING || bounds.size.width < px(60.) { return None; }
        let filter = list.filter;
        let scroll = list.scroll.clone();
        let dragging = list.drag.is_some();
        let locale = ToolbarLocale::current(cx);
        let grip = div().flex().gap(px(2.)).children((0..2).map(|_| div().flex().flex_col().gap(px(2.))
            .children((0..3).map(|_| div().size(px(2.5)).rounded_full().bg(theme.muted)))));
        let title = div().flex_1().min_w_0().h_full().flex().items_center().gap(px(8.))
            .cursor(if cfg!(windows) { gpui::CursorStyle::PointingHand } else { gpui::CursorStyle::OpenHand })
            .child(grip)
            .child(div().truncate().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(theme.fg)
                .child(locale.app_text(filter.map_or("review.title", Filter::key))))
            .child(div().text_size(px(12.)).text_color(theme.muted).child(count.to_string()))
            .on_mouse_down(MouseButton::Left, cx.listener(move |w, e: &gpui::MouseDownEvent, _, cx| {
                if let Some(list) = w.review_ui.list.as_mut().filter(|list| list.owner == owner) {
                    list.drag = Some(Drag { grab: e.position - bounds.origin, position: bounds.origin });
                    if let Some(p) = &mut w.review_ui.popup { p.more = false; }
                    cx.stop_propagation();
                    cx.notify();
                }
            }));
        let header = div().h(HEADER).flex().flex_none().items_center().pl(px(14.)).pr(px(8.)).gap(px(3.)).child(title)
            .when(filter.is_some(), |el| el.child(small_icon_button("all-reviews", IconName::Close, false, theme)
                .tooltip(tooltip(locale.app_text("review.all")))
                .on_click(cx.listener(|w, _, window, cx| w.show_review_list(true, None, window, cx)))))
            .child(small_icon_button("collapse-reviews", IconName::Minus, false, theme)
                .tooltip(tooltip(locale.app_text("review.collapse")))
                .on_click(cx.listener(|w, _, window, cx| w.show_review_list(false, None, window, cx))));

        let menu = MenuBounds::default();
        let rows = uniform_list("review-rows", count, {
            let theme = theme.clone();
            let menu = menu.clone();
            cx.processor(move |w, range: std::ops::Range<usize>, _, cx| {
                let items = doc.read(cx).reviews();
                range.map(|row| {
                    let index = indices.as_ref().map_or(row, |rows| rows[row]);
                    match items.get(index) {
                        Some(item) => w.review_row(&doc, item, menu.clone(), &theme, cx),
                        None => div().h(ROW).into_any_element(),
                    }
                }).collect()
            })
        }).track_scroll(&scroll).size_full();
        let card = floating_card("review-list-panel", theme).occlude().flex().flex_col()
            .top(bounds.top()).left(bounds.left()).w(bounds.size.width).h(bounds.size.height)
            .child(header)
            .child(div().w_full().px(px(6.)).h(bounds.size.height - HEADER - PADDING).overflow_hidden().child(rows))
            .child(self.review_drag_events(owner, count, dragging, cx));
        Some(self.review_surface(card, owner, menu, cx).into_any_element())
    }

    fn review_row(&self, doc: &Entity<DocumentHost>, item: &Review, menu: MenuBounds,
        theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let owner = doc.entity_id();
        let active = self.review_ui.popup.as_ref().is_some_and(|p| p.kind.id() == Some(&item.id));
        let locale = ToolbarLocale::current(cx);
        let title = if item.detached { locale.app_text(Filter::Detached.key()).to_owned() }
            else { item.quote.replace(['\r', '\n'], " ") };
        let id = item.id.clone();
        let quote = div().id("review-quote").flex_1().min_w_0().truncate().pl(px(7.)).border_l_2()
            .border_color(if active { theme.accent } else { theme.border })
            .text_size(px(12.)).line_height(px(16.)).text_color(if active { theme.accent_strong } else { theme.muted })
            .group_hover("review-row", |s| s.border_color(theme.accent).text_color(theme.accent_strong))
            .child(title)
            .when(active && !item.detached, |el| el.cursor_pointer().tooltip(tooltip(locale.app_text("review.jump")))
                .on_click(cx.listener(move |w, _, _, cx| {
                    if let Some(doc) = w.document().filter(|doc| doc.entity_id() == owner)
                        && let Err(error) = doc.update(cx, |host, cx| host.reveal_review_in_list(&id, cx)) {
                        w.notice = Some(error.into());
                        cx.notify();
                    }
                })));
        let source = div().flex().items_center().flex_none().gap(px(5.)).h(px(22.)).child(quote)
            .when(item.resolved, |el| el.child(div().text_size(px(11.)).text_color(theme.muted).child(locale.app_text(Filter::Resolved.key()))))
            .when(active, |el| el.child(self.review_more(doc, item, menu, theme, cx)));
        let mut row = div().id(SharedString::from(format!("review-row-{}", item.id))).group("review-row").flex().flex_col()
            .h(ROW).px(px(10.)).py(px(8.)).gap(px(2.)).rounded(px(7.)).overflow_hidden().child(source);
        if active {
            row = row.bg(motion::color(theme.surface, theme.sidebar_active, 0.63));
            if let Some(draft) = &self.review_ui.draft {
                row = row.child(div().flex().flex_none().w_full().child(draft.field.clone()));
            } else {
                row = row.child(div().id("review-read-only").overflow_y_scroll().min_h_0()
                    .text_size(px(14.)).line_height(px(22.)).text_color(theme.fg).child(item.body.clone()));
            }
        } else {
            let id = item.id.clone();
            row = row.cursor_pointer().hover(|s| s.bg(theme.hover))
                .child(div().text_size(px(14.)).line_height(px(22.)).line_clamp(2).text_color(theme.fg)
                    .child(item.body.chars().take(180).collect::<String>()))
                .when(item.detached, |el| el.tooltip(tooltip(locale.app_text("review.missing"))))
                .on_click(cx.listener(move |w, _, window, cx| {
                    if w.document().is_some_and(|doc| doc.entity_id() == owner) {
                        w.show_review_popup(PopupKind::Listed { id: id.clone() }, window, cx);
                    }
                }));
        }
        row.into_any_element()
    }

    // 捕获阶段跟踪，快速拖过正文、大纲或列表外部也能在松手时结束。只在松手时保存一次。
    fn review_drag_events(&self, owner: gpui::EntityId, count: usize, dragging: bool, cx: &Context<Self>) -> impl IntoElement + use<> {
        let weak = cx.entity().downgrade();
        gpui::canvas(|_, _, _| (), move |_, _, window, _| {
            if dragging { window.set_window_cursor_style(gpui::CursorStyle::ClosedHand); }
            let handle = move |pointer: Point<Pixels>, release: bool, cancel: bool, cx: &mut App| {
                let Some(w) = weak.upgrade() else { return; };
                if !w.read(cx).review_ui.list.as_ref().is_some_and(|l| l.owner == owner && l.drag.is_some()) { return; }
                w.update(cx, |w, cx| {
                    let Some(list) = &mut w.review_ui.list else { return; };
                    let Some(drag) = &mut list.drag else { return; };
                    if !cancel && let Some(area) = w.outline_ui.bounds.get() {
                        let controls = w.status_ui.controls_bounds(cx.global::<Settings>());
                        let pos = panel_bounds(area, count, Some(pointer - drag.grab), None, controls).origin;
                        drag.position = pos;
                        if release {
                            Settings::set(cx, POSITION, serde_json::json!({"left": f32::from(pos.x), "top": f32::from(pos.y)}));
                        }
                    }
                    if release || cancel { list.drag = None; }
                    cx.notify();
                });
                cx.stop_propagation();
            };
            let moving = handle.clone();
            window.on_mouse_event(move |e: &gpui::MouseMoveEvent, phase, _, cx| {
                if phase == gpui::DispatchPhase::Capture { moving(e.position, false, e.pressed_button != Some(MouseButton::Left), cx); }
            });
            window.on_mouse_event(move |e: &gpui::MouseUpEvent, phase, _, cx| {
                if phase == gpui::DispatchPhase::Capture && e.button == MouseButton::Left { handle(e.position, true, false, cx); }
            });
        }).absolute().size_0()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn review_list_follows_its_document_and_disappears_after_the_last_deletion() {
        let owner = gpui::EntityId::from(1);
        let list = ReviewList::new(owner, None);
        let notes = [Review { resolved: true, detached: true, ..Default::default() }];
        assert!(list.open_for(owner, &notes));
        assert!(!list.open_for(gpui::EntityId::from(2), &notes));
        assert!(!list.open_for(owner, &[]));
        assert!(list.open_for(owner, &notes));
    }

    #[test]
    fn review_list_scrolls_to_the_filtered_row_and_reveals_bubbles_outside_the_filter() {
        let notes = [
            Review { id: "first".into(), from: 1, to: 6, ..Default::default() },
            Review { id: "closed".into(), from: 8, to: 14, resolved: true, ..Default::default() },
            Review { id: "missing".into(), detached: true, ..Default::default() },
        ];
        let mut list = ReviewList::new(1.into(), Some(Filter::Resolved));
        assert_eq!(list.reveal(&notes, "closed"), Some(true));
        assert_eq!(list.scroll.0.borrow().deferred_scroll_to_item.unwrap().item_index, 0);
        assert!(list.filter == Some(Filter::Resolved));
        assert_eq!(list.reveal(&notes, "first"), Some(true));
        assert!(list.filter.is_none());
        assert_eq!(list.reveal(&notes, "missing"), Some(false));
        assert_eq!(list.scroll.0.borrow().deferred_scroll_to_item.unwrap().item_index, 2);
        assert_eq!(list.reveal(&notes, "removed"), None);
    }

    #[test]
    fn review_list_restores_drag_position_and_clamps_after_resizing() {
        let area = rect(210., 98., 980., 620.);
        let saved = point(px(444.), px(190.));
        let card = panel_bounds(area, 3, Some(saved), None, None);
        assert_eq!(card.origin, saved);
        assert_eq!(card.size, size(WIDTH, HEADER + PADDING + ROW * 3.));
        let small = panel_bounds(rect(210., 98., 226., 280.), 512, Some(saved), None, None);
        assert_eq!(small, rect(8., 8., 210., 264.));
        assert_eq!(panel_bounds(area, 3, Some(saved), None, None), card);
        let above = panel_bounds(area, 3, Some(point(px(-70.), px(-90.))), None, None);
        assert_eq!(above.origin, point(EDGE, EDGE));
    }

    #[test]
    fn review_list_uses_free_space_beside_outline_and_above_status_controls() {
        let area = rect(200., 90., 940., 600.);
        let outline = rect(810., 160., 310., 360.);
        let card = panel_bounds(area, 12, None, Some(outline), None);
        assert_eq!(card.right() + area.left(), outline.left() - EDGE);
        assert_eq!(card.size.height, HEADER + PADDING + ROW * 5.);
        let status = rect(820., 650., 300., 32.);
        let dragged = point(px(1000.), px(720.));
        let right = panel_bounds(area, 3, Some(dragged), None, Some(status));
        assert_eq!(right.bottom() + area.top(), status.top() - EDGE);
        let left = panel_bounds(area, 3, Some(point(EDGE, dragged.y)), None, Some(status));
        assert_eq!(left.bottom(), area.size.height - EDGE);
    }
}
