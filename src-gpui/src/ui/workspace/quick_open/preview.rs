//! 快速入口悬停卡。只保留一个延迟任务和一次有界读取，不持有文档或工作区实体。
use super::*;
use super::preview_content::Content;
use gpui::{AvailableSpace, Bounds, Pixels, Point, point, size};

#[derive(Default)]
pub(super) struct Preview {
    hover: Option<Hover>,
    last_shown: Option<Instant>,
}

struct Hover {
    index: usize,
    scroll: Pixels,
    content: Option<Content>,
    _task: Task<()>,
}

impl Preview {
    pub(super) fn clear(&mut self) -> bool {
        let shown = self.hover.take().is_some_and(|hover| hover.content.is_some());
        if shown { self.last_shown = Some(Instant::now()); }
        shown
    }

    pub(super) fn leave(&mut self, index: usize) -> bool {
        self.hover.as_ref().is_some_and(|h| h.index == index) && self.clear()
    }
}

impl Picker {
    fn preview_offset(&self) -> Pixels {
        self.scroll.0.borrow().base_handle.offset().y
    }

    pub(super) fn request_preview(&mut self, index: usize, cx: &mut Context<Self>) {
        let scroll = self.preview_offset();
        if self.menu.is_some() || self.preview.hover.as_ref().is_some_and(|h| h.index == index && h.scroll == scroll) {
            return;
        }
        if self.preview.clear() { cx.notify(); }
        let Some(item) = self.rows.get(index).and_then(|&i| self.items.get(i)) else { return };
        let path = item.path.clone();
        let folder = matches!(item.target, Target::Folder(_) | Target::FavoriteFolder(_));
        let tab = match item.target { Target::Tab(key) => Some(key), _ => None };
        let dirty = item.dirty;
        let workspace = self.workspace.clone();
        let recent = self.preview.last_shown.is_some_and(|time| time.elapsed() < Duration::from_millis(140));
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(if recent { 90 } else { 300 })).await;
            // 预览未保存内容时读取相同版本的页首，绝不把磁盘上的旧正文当作草稿。
            let live = workspace.read_with(cx, |workspace, cx| {
                let doc = workspace.tabs.iter().find(|doc| {
                    if let Some(key) = tab { return doc.key == key; }
                    !folder && doc.document.read(cx).path().as_ref() == Some(&path)
                });
                match doc {
                    Some(doc) => Some(Some(doc.document.read(cx).preview_head(preview_content::LIMIT, cx)?)),
                    None if dirty => None,
                    None => Some(None),
                }
            });
            let Ok(Some(live)) = live else { return };
            let content = cx.background_executor().spawn(async move {
                let text = match live { Some(read) => Some(read()?), None => None };
                preview_content::load(&path, folder, text.as_deref())
            }).await;
            let _ = this.update(cx, |picker, cx| {
                if picker.preview_offset() == scroll && let Some(hover) = &mut picker.preview.hover
                    && hover.index == index && content.is_some() {
                    hover.content = content;
                    cx.notify();
                }
            });
        });
        self.preview.hover = Some(Hover { index, scroll, content: None, _task: task });
    }

    pub(super) fn preview_card(&self, index: usize, theme: &Theme, locale: ToolbarLocale) -> Option<AnyElement> {
        let hover = self.preview.hover.as_ref().filter(|hover| hover.index == index)?;
        let content = hover.content.as_ref()?;
        if self.menu.is_some() || hover.scroll != self.preview_offset() { return None; }
        let item = self.items.get(*self.rows.get(index)?)?;
        let area = preview_area(self.scroll.0.borrow().base_handle.bounds());
        let height = f32::from(area.size.height).min(250.);
        // 搜索结果很少时，优先保留标题和摘要，不为预览撑开列表。
        const LINE: f32 = 19.;
        const GAP: f32 = 7.;
        const PADDING: f32 = 14.;
        const ENTRY: f32 = LINE + GAP;
        let available = height - (PADDING + 1.) * 2. - LINE;
        if available < ENTRY { return None; }
        let path_height = 15. + 2. * GAP;
        let show_path = available >= path_height + ENTRY * 2.;
        let body = available - if show_path { path_height } else { 0. };
        let mut card = floating_card("quick-preview", theme).relative().w(area.size.width)
            .max_h(px(height)).p(px(PADDING)).overflow_hidden()
            .flex().flex_col().gap(px(GAP)).text_size(px(13.)).line_height(px(LINE)).text_color(theme.fg)
            .child(div().w_full().truncate().flex_none().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.heading).child(item.label.clone()));
        match content {
            Content::File { excerpt, modified, size } => {
                let text = excerpt.strip_prefix(&item.label).and_then(|s| s.strip_prefix('\n')).unwrap_or(excerpt).trim();
                let text = if text.is_empty() { locale.app_text("preview.empty") } else { text };
                let meta_height = 15. + GAP;
                let show_meta = body >= meta_height + GAP + LINE * 2. && (modified.is_some() || size.is_some());
                let lines = ((body - GAP - if show_meta { meta_height } else { 0. }) / LINE).clamp(1., 6.) as usize;
                card = card.child(div().w_full().line_clamp(lines).text_ellipsis().text_color(theme.fg.opacity(0.88))
                    .child(text.to_owned()));
                if show_meta {
                    card = card.child(div().w_full().flex_none().flex().justify_between().gap(px(6.))
                        .text_size(px(11.)).line_height(px(15.)).text_color(theme.muted)
                        .child(div().min_w_0().truncate().children(modified.map(|t| preview_content::format_time(t, locale))))
                        .children(size.map(preview_content::format_size)));
                }
            }
            Content::Folder { entries, more } => {
                if entries.is_empty() && !more {
                    card = card.child(div().text_color(theme.muted).child(locale.app_text("home.emptyFolder")));
                }
                let more_height = 10. + GAP;
                let more = (*more || entries.len() > (body / ENTRY) as usize) && body >= ENTRY + more_height;
                let count = ((body - if more { more_height } else { 0. }) / ENTRY) as usize;
                for (name, directory) in entries.iter().take(count) {
                    let icon_name = if *directory { IconName::Folder } else { IconName::FileText };
                    card = card.child(div().w_full().flex().items_center().gap(px(7.))
                        .child(icon(icon_name, 14., if *directory { theme.accent_strong } else { theme.muted }))
                        .child(div().min_w_0().truncate().child(name.clone())));
                }
                if more { card = card.child(div().text_color(theme.muted).line_height(px(10.)).child("…")); }
            }
        }
        if show_path {
            card = card.child(div().w_full().flex_none().border_t_1().border_color(theme.border).pt(px(6.))
                .whitespace_nowrap().overflow_hidden().text_ellipsis_start().text_color(theme.muted)
                .text_size(px(11.)).line_height(px(15.)).child(display_path(&item.path)));
        }
        // 挂在真实可见行上，延后绘制到列表上层。卡片不拦截下面的行点击和滚轮。
        Some(gpui::deferred(gpui::canvas(move |row, window, cx| {
            if !window.is_window_active() || !row.contains(&window.mouse_position()) { return None; }
            let mut card = card.into_any_element();
            let measured = card.layout_as_root(
                size(AvailableSpace::Definite(area.size.width), AvailableSpace::MaxContent), window, cx,
            );
            card.prepaint_at(preview_origin(area, row, measured.height), window, cx);
            Some(card)
        }, |_, card: Option<AnyElement>, window, cx| {
            if let Some(mut card) = card { card.paint(window, cx); }
        }).absolute().inset_0()).into_any_element())
    }
}

// 以列表可视区为基准，避开搜索框和分类栏。纵向按实际卡高对齐悬停行中心。
fn preview_area(list: Bounds<Pixels>) -> Bounds<Pixels> {
    let width = (list.size.width * 0.42).min(px(260.)).round();
    Bounds::new(point(list.right() - px(24.) - width, list.top() + px(8.)),
        size(width, (list.size.height - px(16.)).max(px(0.))))
}

fn preview_origin(area: Bounds<Pixels>, row: Bounds<Pixels>, height: Pixels) -> Point<Pixels> {
    let y = (row.center().y - height * 0.5).clamp(area.top(), (area.bottom() - height).max(area.top()));
    point(area.left().round(), y.round())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn preview_stays_inside_the_results_and_centres_on_the_row() {
        let list = rect(274., 177., 734., 350.);
        let area = preview_area(list);
        assert_eq!(area.right(), list.right() - px(24.));
        assert_eq!(area.size.width, px(260.));
        let middle = rect(283., 318., 716., 33.);
        for height in [px(105.), px(215.)] {
            let origin = preview_origin(area, middle, height);
            assert_eq!(origin.y + height * 0.5, middle.center().y);
        }
        assert_eq!(preview_origin(area, rect(283., 178., 716., 33.), px(190.)).y, list.top() + px(8.));
        assert_eq!(preview_origin(area, rect(283., 493., 716., 33.), px(190.)).y + px(190.), list.bottom() - px(8.));
    }

    #[test]
    fn preview_uses_the_visible_list_after_scroll_or_resize() {
        let list = rect(17., 140., 600., 156.);
        let area = preview_area(list);
        assert_eq!(area.size.width, px(252.));
        assert_eq!(area.right(), px(593.));
        assert_eq!(preview_origin(area, rect(26., 123., 582., 33.), px(110.)).y, px(148.));
        assert_eq!(preview_origin(area, rect(26., 290., 582., 33.), px(110.)).y, px(178.));
    }
}
