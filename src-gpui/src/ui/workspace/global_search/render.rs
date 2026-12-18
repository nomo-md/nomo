use super::*;

impl SearchWindow {
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    fn titlebar(&self, theme: &Theme, window: &Window) -> gpui::Div {
        let bar = div().relative().h(px(42.)).w_full().flex_none().flex().items_center()
            .gap(px(8.)).pl(px(14.)).bg(theme.titlebar_bg).text_color(theme.titlebar_fg)
            .border_b_1().border_color(theme.titlebar_border)
            .when(cfg!(target_os = "macos") && !window.is_fullscreen(), |el| el.pl(px(88.)))
            .child(gpui::img("app/128x128.png").size(px(20.)).flex_none())
            .child(div().flex_1().min_w_0().truncate().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD)
                .child(self.locale.app_text("globalSearch.title")));
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        {
            use crate::ui::window_chrome::{self, CaptionAction};
            #[cfg(target_os = "windows")]
            let bar = bar.child(window_chrome::drag_surface("global-search-drag"));
            #[cfg(target_os = "linux")]
            let bar = window_chrome::titlebar_drag(bar, &self.caption_focus, true);
            let bar = bar.child(window_chrome::caption_controls(theme, window, &self.caption_focus, 42., |action, window, _| {
                    match action {
                        CaptionAction::Minimize => window.minimize_window(),
                        CaptionAction::Maximize => window_chrome::toggle_maximize(window),
                        CaptionAction::Close => window.remove_window(),
                    }
                }));
            #[cfg(target_os = "windows")]
            let bar = bar.when(!window.is_maximized() && !window.is_fullscreen(), |bar| bar.child(window_chrome::top_resize_guard(window)));
            bar
        }
        #[cfg(target_os = "macos")]
        {
            bar.on_mouse_down(MouseButton::Left, |event, window, _| {
                if event.click_count == 2 { window.titlebar_double_click(); } else { window.start_window_move(); }
            })
        }
    }

    fn key(&mut self, e: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.field.read(cx).is_composing() || e.keystroke.modifiers.modified() {
            return;
        }
        let forward = match e.keystroke.key.as_str() {
            "down" => true,
            "up" => false,
            "escape" => {
                window.remove_window();
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        let count = self.rows.len();
        if count == 0 {
            return;
        }
        let at = self
            .selected
            .and_then(|selected| self.rows.iter().position(|row| *row == selected))
            .unwrap_or(if forward { count - 1 } else { 0 });
        for step in 1..=count {
            let index = if forward {
                (at + step) % count
            } else {
                (at + count - step) % count
            };
            let row = self.rows[index];
            if self.selectable(row) {
                self.selected = Some(row);
                self.selection_manual = true;
                self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
                cx.notify();
                break;
            }
        }
        cx.stop_propagation();
    }

    fn row(&self, index: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (g, h) = self.rows[index];
        let group = &self.groups[g];
        let query_id = self.cancel.clone();
        let target = group.target.clone();
        let row = div()
            .id(("global-result", index))
            .h(px(29.))
            .w_full()
            .flex()
            .items_center()
            .gap(px(7.))
            .px(px(10.))
            .overflow_hidden()
            .cursor_pointer()
            .hover(|s| s.bg(theme.hover));
        if let Some(h) = h {
            let hit = &group.found.hits[h];
            let expected = hit.range.clone();
            let text = gpui::StyledText::new(hit.excerpt.clone()).with_highlights([(
                hit.highlight.clone(),
                gpui::HighlightStyle {
                    background_color: Some(theme.accent.opacity(0.24)),
                    font_weight: Some(FontWeight::SEMIBOLD),
                    ..Default::default()
                },
            )]);
            return row
                .when(self.selected == Some((g, Some(h))), |r| r.bg(theme.sidebar_active))
                .child(
                    div()
                        .flex_none()
                        .min_w(px(41.))
                        .text_right()
                        .text_size(px(12.))
                        .text_color(theme.muted)
                        .child(hit.line.to_string()),
                )
                .child(div().flex_1().min_w_0().truncate().child(text))
                .on_click(cx.listener(move |s, _, w, cx| {
                    if !Arc::ptr_eq(&query_id, &s.cancel)
                        || !s.groups.get(g).is_some_and(|group| {
                            group.target == target && group.found.hits.get(h).is_some_and(|hit| hit.range == expected)
                        })
                    {
                        return;
                    }
                    s.selected = Some((g, Some(h)));
                    s.selection_manual = true;
                    w.focus(&s.field.focus_handle(cx), cx);
                    s.open_selected(cx);
                    cx.notify();
                }))
                .into_any_element();
        }
        let parent = group
            .target
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(|p| {
                self.root
                    .as_ref()
                    .and_then(|r| p.strip_prefix(r).ok())
                    .unwrap_or(p)
                    .display()
                    .to_string()
            })
            .unwrap_or_default();
        let title_matched = !group.title_matches.is_empty();
        let title = gpui::StyledText::new(group.title.clone()).with_highlights(group.title_matches.iter().cloned().map(|range| (
            range,
            gpui::HighlightStyle {
                color: Some(theme.accent_strong),
                ..Default::default()
            },
        )));
        let disclosure = icon(
            if group.folded {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            },
            14.,
            theme.muted,
        );
        let toggle_target = target.clone();
        let toggle_query = query_id.clone();
        let has_body = !group.found.hits.is_empty()
            && (group.folded || self.rows.get(index + 1).is_some_and(|row| row.0 == g));
        row.when(self.selection_manual && self.selected == Some((g, None)), |r| r.bg(theme.sidebar_active))
        .child(div().id(("global-disclosure", g)).size(px(14.)).flex_none()
            .when(has_body, |el| el.child(disclosure)
                .on_click(cx.listener(move |s, _, w, cx| {
                    cx.stop_propagation();
                    if !Arc::ptr_eq(&toggle_query, &s.cancel) || !s.groups.get(g).is_some_and(|group| group.target == toggle_target) { return; }
                    s.groups[g].folded = !s.groups[g].folded;
                    s.rebuild_rows();
                    w.focus(&s.field.focus_handle(cx), cx);
                    cx.notify();
                })))
            .when(!has_body && title_matched, |el| el.child(icon(IconName::FileText, 14., theme.muted))))
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.))
                .text_color(theme.muted)
                .child(parent),
        )
        .child(
            div()
                .flex_none()
                .text_color(theme.muted)
                .child(group.match_count().to_string()),
        )
        .on_click(cx.listener(move |s, _, w, cx| {
            if !Arc::ptr_eq(&query_id, &s.cancel) || !s.groups.get(g).is_some_and(|group| group.target == target) {
                return;
            }
            if title_matched {
                s.selected = Some((g, None));
                s.selection_manual = true;
                s.open_selected(cx);
            } else {
                s.groups[g].folded = !s.groups[g].folded;
                s.rebuild_rows();
            }
            w.focus(&s.field.focus_handle(cx), cx);
            cx.notify();
        }))
        .into_any_element()
    }
}

impl Render for SearchWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::ui(cx);
        let locale = ToolbarLocale::current(cx);
        if self.locale != locale {
            self.locale = locale;
            window.set_window_title(locale.app_text("globalSearch.title"));
            let placeholder = query_placeholder(locale, self.root.as_deref());
            self.field.update(cx, |field, cx| field.set_placeholder(placeholder, cx));
        }
        let pending = self.groups.last().filter(|_| self.preview_group);
        let files = self.file_count + usize::from(pending.is_some());
        let matches = self.match_count + pending.map_or(0, Group::match_count);
        let has_query = !self.field.read(cx).content.is_empty();
        let no_matches = has_query && matches == 0 && !self.running && self.unreadable == 0 && self.notice.is_none();
        let mut status = Vec::new();
        if matches > 0 {
            status.push(locale.app_format(
                "globalSearch.count",
                &[("files", &files.to_string()), ("count", &matches.to_string())],
            ));
        }
        if self.running {
            status.push(locale.app_text("globalSearch.searching").into());
        }
        let status = status.join(" · ");
        let toggle = |id, active| {
            div().id(id).h(px(28.)).min_w(px(28.)).px(px(6.)).rounded(px(5.)).flex_none()
                .flex().items_center().justify_center().cursor_pointer().text_size(px(12.))
                .font_weight(FontWeight::MEDIUM).text_color(if active { theme.accent_strong } else { theme.muted })
                .when(active, |el| el.bg(theme.sidebar_active))
                .when(!active, |el| el.hover(|style| style.bg(theme.hover)))
        };
        let options = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .child(
                toggle("global-case", self.case)
                    .child(icon(IconName::CaseSensitive, 16., if self.case { theme.accent_strong } else { theme.muted }))
                    .tooltip(tooltip(locale.text("match_case")))
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.case = !s.case;
                        w.focus(&s.field.focus_handle(cx), cx);
                        s.restart(cx);
                    })),
            )
            .child(
                toggle("global-word", self.whole)
                    .child(locale.text("whole_word"))
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.whole = !s.whole;
                        w.focus(&s.field.focus_handle(cx), cx);
                        s.restart(cx);
                    })),
            );
        let list = uniform_list(
            "global-results",
            self.rows.len(),
            cx.processor({
                let theme = theme.clone();
                move |s, range: std::ops::Range<usize>, _, cx| range.map(|i| s.row(i, &theme, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1()
        .min_h_0();
        let font = cx.global::<Settings>().string("uiFontFamily");
        let root = div()
            .size_full()
            .flex()
            .flex_col()
            .children(Theme::ui_transition_active(cx).then(motion::theme_frame))
            .bg(theme.surface)
            .text_color(theme.fg)
            .text_size(px(14.))
            .font_family(if font.trim().is_empty() { crate::theme::ui_font_family() } else { font })
            .key_context("Workspace")
            .on_key_down(cx.listener(Self::key))
            .on_action(cx.listener(|s, _: &GlobalFind, w, cx| s.focus(None, w, cx)));
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let root = root.child(self.titlebar(&theme, window));
        #[cfg(target_os = "linux")]
        let root = root.when(crate::ui::window_chrome::uses_caption_controls(window), |bar| bar.child(self.titlebar(&theme, window)));
        let root = root
            .child(
                div().flex_none().bg(theme.rail_bg).flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(16.))
                    .pt(px(12.))
                    .child(div().flex_1().min_w_0().child(self.field.clone()))
                    .child(options),
            )
            .child(
                div().flex_none().bg(theme.rail_bg).flex()
                    .items_center()
                    .justify_end()
                    .px(px(16.))
                    .py(px(8.))
                    .border_b_1().border_color(theme.workspace_edge)
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .when(!status.is_empty(), |row| row.child(
                        div().id("global-status").min_w_0().truncate().text_right()
                            .child(status.clone()).tooltip(tooltip(status)),
                    )),
            )
            .children([
                self.notice.map(|key| locale.app_text(key).to_owned()),
                (self.unreadable > 0).then(|| locale.app_format("globalSearch.failed", &[("count", &self.unreadable.to_string())])),
                (matches > MAX_HITS as u64).then(|| locale.app_text("globalSearch.limited").to_owned()),
            ].into_iter().flatten().map(|note| div().flex_none().px(px(16.)).pt(px(4.)).text_size(px(12.)).text_color(theme.muted).child(note)))
            .when(no_matches, |el| {
                el.child(div().flex_1().flex().items_center().justify_center().text_size(px(13.)).text_color(theme.muted)
                    .child(locale.app_text("globalSearch.noMatches")))
            })
            .when(!self.rows.is_empty(), |el| el.child(list));
        #[cfg(target_os = "linux")]
        let root = root.children(crate::ui::window_chrome::resize_edges(window));
        root
    }
}
