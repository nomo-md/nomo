use super::*;

impl SearchWindow {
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
            .and_then(|(g, h)| self.rows.iter().position(|row| *row == (g, Some(h))))
            .unwrap_or(if forward { count - 1 } else { 0 });
        for step in 1..=count {
            let index = if forward {
                (at + step) % count
            } else {
                (at + count - step) % count
            };
            if let (g, Some(h)) = self.rows[index] {
                self.selected = Some((g, h));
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
                .when(self.selected == Some((g, h)), |r| r.bg(theme.sidebar_active))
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
                    s.selected = Some((g, h));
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
        row.child(icon(
            if group.folded {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            },
            14.,
            theme.muted,
        ))
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(group.title.clone()),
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
                .child(group.found.total.to_string()),
        )
        .on_click(cx.listener(move |s, _, w, cx| {
            if !Arc::ptr_eq(&query_id, &s.cancel) || !s.groups.get(g).is_some_and(|group| group.target == target) {
                return;
            }
            s.groups[g].folded = !s.groups[g].folded;
            s.rebuild_rows();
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
            self.field
                .update(cx, |field, cx| field.set_placeholder(locale.text("find"), cx));
        }
        let scope = self
            .root
            .as_ref()
            .map(|p| p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned())
            .unwrap_or_else(|| locale.app_text("globalSearch.openTabs").into());
        let pending = self.groups.last().filter(|_| self.preview_group);
        let files = self.file_count + usize::from(pending.is_some());
        let matches = self.match_count + pending.map_or(0, |g| g.found.total);
        let mut status = if self.field.read(cx).content.is_empty() {
            String::new()
        } else {
            locale.app_format(
                "globalSearch.count",
                &[("files", &files.to_string()), ("count", &matches.to_string())],
            )
        };
        if self.match_count > MAX_HITS as u64 {
            status.push_str(" · ");
            status.push_str(locale.app_text("globalSearch.limited"));
        }
        if self.unreadable > 0 {
            status.push_str(" · ");
            status.push_str(&locale.app_format("globalSearch.failed", &[("count", &self.unreadable.to_string())]));
        }
        if self.running {
            status.push_str(" …");
        }
        let options = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                small_icon_button("global-case", IconName::CaseSensitive, self.case, &theme)
                    .tooltip(tooltip(locale.text("match_case")))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.case = !s.case;
                        s.restart(cx);
                    })),
            )
            .child(
                button(
                    "global-word",
                    locale.text("whole_word"),
                    None,
                    if self.whole {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Ghost
                    },
                    &theme,
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    s.whole = !s.whole;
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
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.surface)
            .text_color(theme.fg)
            .text_size(px(14.))
            .key_context("Workspace")
            .on_key_down(cx.listener(Self::key))
            .on_action(cx.listener(|s, _: &GlobalFind, w, cx| s.focus(None, w, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .pt(px(10.))
                    .child(div().flex_1().min_w_0().child(self.field.clone()))
                    .child(options),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(12.))
                    .py(px(6.))
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .child(div().min_w_0().flex_1().truncate().child(scope))
                    .child(status),
            )
            .when_some(self.notice, |el, key| {
                el.child(div().px(px(12.)).text_size(px(12.)).child(locale.app_text(key)))
            })
            .child(list)
    }
}
