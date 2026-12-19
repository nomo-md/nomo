use super::*;

const SEARCH_HEIGHT: f32 = 38.0;
const NOTICE_HEIGHT: f32 = 26.0;

#[derive(Clone, Copy)]
struct Page {
    width: f32,
    height: f32,
}

impl Page {
    fn new(width: f32, height: f32, count: usize, notice: bool) -> Self {
        // 顶栏和间距、底部留白、卡片内边距和边框。只在结果不完整时为提示留一行。
        let available = height - 48.0 - 10.0 - 12.0 - SEARCH_HEIGHT
            - if notice { NOTICE_HEIGHT } else { 0.0 };
        let rows = (available / ROW).floor().clamp(1.0, 7.0);
        Self {
            width: (width - 16.0).clamp(0.0, 320.0),
            height: (count.max(1) as f32).min(rows) * ROW,
        }
    }
}

impl MiniFiles {
    fn render_row(&self, index: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.row(index) else { return div().h(px(ROW)).into_any_element(); };
        let e = &row.entry;
        let focused = self.selected == index;
        let current = self.current.as_ref() == Some(&e.path);
        let fg = if current { theme.accent } else { theme.fg };
        let indent = 8.0 + row.depth.saturating_sub(1).min(5) as f32 * 20.0;
        let name = if e.is_dir { e.name.as_str() } else { Path::new(&e.name).file_stem().and_then(|n| n.to_str()).unwrap_or(&e.name) };
        let detail = if self.results.is_some() {
            e.path.parent().and_then(|p| p.strip_prefix(&self.tree.root).ok())
                .filter(|p| !p.as_os_str().is_empty()).map(|p| p.to_string_lossy().into_owned())
        } else { None };
        div().w_full().h(px(ROW)).pl(px(5.0)).pr(px(12.0)).child(
            div().id(("mini-project-row",index)).size_full().rounded(px(6.0)).pl(px(indent)).pr(px(8.0))
                .flex().items_center().gap(px(6.0)).cursor_pointer().text_size(px(13.0)).text_color(fg)
                .when(focused, |el| el.bg(theme.accent.opacity(0.10)))
                .when(!focused, |el| el.hover(|s| s.bg(theme.hover)))
                .when(e.is_dir, |el| el.child(icon(
                    if row.expanded { IconName::FolderOpen } else { IconName::Folder }, 14.0, theme.muted,
                )))
                .child(div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden().text_ellipsis().child(name.to_string()))
                .when(row.loading, |el| el.child("…"))
                .when_some(detail, |el,text| el.child(div().max_w(px(90.0)).whitespace_nowrap().overflow_hidden()
                    .text_ellipsis().text_size(px(11.0)).text_color(theme.muted).child(text)))
                .when(name.chars().count() > 10 || self.results.is_some(), |el| {
                    let path = e.path.strip_prefix(&self.tree.root).unwrap_or(&e.path);
                    el.tooltip(tooltip(path.to_string_lossy().into_owned()))
                })
                .on_click(cx.listener(move |files,_,_,cx| files.choose(index,cx)))
        ).into_any_element()
    }

    fn move_scroll(&self, pointer: gpui::Pixels, cx: &mut Context<Self>) {
        let Some(grab) = self.drag else { return; };
        let handle = self.handle().0.borrow().base_handle.clone();
        let h = f32::from(handle.bounds().size.height);
        let total = self.count() as f32 * ROW;
        if h <= 0.0 || h >= total { return; }
        let length = (h*h/total).max(20.0);
        let fraction = ((f32::from(pointer - handle.bounds().top()) - grab)/(h-length).max(1.0)).clamp(0.0, 1.0);
        handle.set_offset(gpui::point(px(0.0), px(-fraction * (total-h))));
        cx.notify();
    }

    fn render_list(&self, page: Page, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let count = self.count();
        let h = page.height;
        let total = count as f32 * ROW;
        let scrollbar = (total > h).then(|| {
            let length = (h*h/total).max(20.0);
            let offset = -f32::from(self.handle().0.borrow().base_handle.offset().y);
            let top = (offset/(total-h)).clamp(0.0, 1.0)*(h-length);
            div().id("mini-files-scroll").absolute().right_0().top_0().bottom_0().w(px(12.0))
                .block_mouse_except_scroll()
                .cursor(gpui::CursorStyle::OpenHand)
                .child(div().absolute().left(px(4.0)).w(px(3.0)).top(px(top)).h(px(length)).rounded_full().bg(theme.scrollbar))
                .on_mouse_down(MouseButton::Left, cx.listener(move |files, event: &gpui::MouseDownEvent, _, cx| {
                    let y = f32::from(event.position.y - files.handle().0.borrow().base_handle.bounds().top());
                    files.drag = Some(if (top..=top+length).contains(&y) { y-top } else { length/2.0 });
                    files.move_scroll(event.position.y, cx);
                    cx.stop_propagation();
                }))
        });
        let list = uniform_list("mini-project-files",count, {
            let theme = theme.clone();
            cx.processor(move |files, range: std::ops::Range<usize>, _, cx| {
                range.map(|index| files.render_row(index,&theme,cx)).collect()
            })
        }).size_full().track_scroll(self.handle());
        // 子行和浮层会遮挡外层 hitbox；仅在拖动期间跟踪窗口事件，移出轨道也能继续拖。
        let tracking = self.drag.map(|_| {
            let view = cx.weak_entity();
            gpui::canvas(|_,_,_| (), move |_,_,window,_| {
                let moving = view.clone();
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _, cx| {
                    if phase != gpui::DispatchPhase::Capture { return; }
                    let _ = moving.update(cx, |files, cx| {
                        if event.pressed_button == Some(MouseButton::Left) {
                            files.move_scroll(event.position.y, cx);
                        } else { files.drag = None; cx.notify(); }
                    });
                });
                let released = view.clone();
                window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, _, cx| {
                    if phase != gpui::DispatchPhase::Capture || event.button != MouseButton::Left { return; }
                    let _ = released.update(cx, |files, cx| {
                        files.move_scroll(event.position.y, cx);
                        files.drag = None;
                        cx.notify();
                    });
                });
            }).absolute().inset_0()
        });
        div().relative().h(px(h)).w_full().flex_none().child(list).children(scrollbar).children(tracking).into_any_element()
    }

    fn message(&self, locale: ToolbarLocale) -> Option<SharedString> {
        if self.search.is_some() { return Some(locale.app_text("globalSearch.searching").into()); }
        if let Some(result) = &self.results {
            if result.limited { return Some(locale.app_text("globalSearch.limited").into()); }
            if result.failed > 0 {
                return Some(locale.app_format("globalSearch.failed", &[("count", &result.failed.to_string())]).into());
            }
            return result.rows.is_empty().then(|| locale.app_text("globalSearch.noMatches").into());
        }
        if self.error.is_some() { return self.error.clone(); }
        (self.count() == 0).then(|| if self.scan.is_some() { "…".into() } else { locale.app_text("home.emptyFolder").into() })
    }
}

impl Render for MiniFiles {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::ui(cx);
        let locale = ToolbarLocale::current(cx);
        let viewport = window.viewport_size();
        let count = self.count();
        let message = self.message(locale);
        let page = Page::new(viewport.width.into(), viewport.height.into(), count, count > 0 && message.is_some());
        let search = div().w_full().h(px(SEARCH_HEIGHT)).flex_none().flex().items_center().gap(px(6.0)).px(px(12.0))
            .bg(theme.rail_bg).border_b_1().border_color(theme.border)
            .on_mouse_down(MouseButton::Left, cx.listener(|files, _, window, cx| {
                window.focus(&files.search_focus(cx), cx);
                cx.stop_propagation();
            }))
            .child(icon(IconName::Search, 14.0, theme.muted)).child(self.field.clone())
            .when(!self.field.read(cx).content.is_empty(), |el| el.child(div().id("mini-clear-filter").size(px(20.0))
                .rounded(px(5.0)).flex().items_center().justify_center().cursor_pointer().hover(|s| s.bg(theme.hover))
                .child(icon(IconName::Close, 13.0, theme.muted)).on_click(cx.listener(|files,_,window,cx| {
                    files.field.update(cx, |field,cx| field.set_text("",cx));
                    window.focus(&files.field.focus_handle(cx), cx);
                }))));
        let rows = (count > 0).then(|| self.render_list(page, &theme, cx));
        let notice = message.map(|text| {
            div().w_full().h(px(if count == 0 { ROW } else { NOTICE_HEIGHT }))
                .flex().items_center().justify_center().px(px(10.0))
                .child(div().id("mini-files-message").min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap()
                    .tooltip(tooltip(text.clone())).child(text))
        });
        floating_card("mini-project", &theme).top(px(48.0)).left(px(8.0)).w(px(page.width))
            .flex().flex_col().text_size(px(12.0)).text_color(theme.muted).overflow_hidden().occlude()
            .capture_key_down(cx.listener(Self::key))
            .on_mouse_down(MouseButton::Left, |_,_,cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(self.region.measure())
            .child(search).child(div().py(px(5.0)).children(rows).children(notice))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mini_files_fit_windows_minimum_and_default_sizes() {
        let small = Page::new(320.0,240.0,500,false);
        assert_eq!((small.width,small.height), (304.0,4.0*ROW));
        let normal = Page::new(460.0,560.0,500,false);
        assert_eq!((normal.width,normal.height), (320.0,7.0*ROW));
        assert_eq!(Page::new(460.0,560.0,1,false).height,ROW);
        assert_eq!(Page::new(320.0,240.0,500,true).height,3.0*ROW);
        assert_eq!(Page::new(460.0,334.0,500,false).height,7.0*ROW);
    }
}
