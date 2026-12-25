//! 状态栏的格式检查浮层；沿用缩放与统计弹层的原生外观，修复与忽略均走可撤销文档事务。
use super::*;
use crate::text_document::markdown_lint::{Detail, RULES, Report, RuleSet, SkipReason};
use crate::ui::components::{IconName, icon, tooltip};
use std::sync::{Arc, OnceLock};

pub(super) fn text(locale: ToolbarLocale, key: &str) -> &'static str {
    static VALUES: OnceLock<serde_json::Value> = OnceLock::new();
    let values = VALUES.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../../resources/markdown-lint-locales.json"
        ))
        .expect("bundled Markdown lint translations")
    });
    values
        .get(locale.code())
        .and_then(|language| language.get(key))
        .and_then(|value| value.as_str())
        .or_else(|| {
            values
                .get("en-US")
                .and_then(|language| language.get(key))
                .and_then(|value| value.as_str())
        })
        .unwrap_or("Markdown")
}

fn detail_text(locale: ToolbarLocale, detail: &Detail) -> Option<String> {
    match detail {
        Detail::Label("") => None,
        Detail::Label(key) => Some(text(locale, key).to_owned()),
        Detail::Value(key, value) => Some(ToolbarLocale::format_template(
            text(locale, key),
            &[("value", value)],
        )),
        Detail::Counts(key, expected, actual) => Some(ToolbarLocale::format_template(
            text(locale, key),
            &[
                ("expected", &expected.to_string()),
                ("actual", &actual.to_string()),
            ],
        )),
    }
}

impl Workspace {
    pub(super) fn lint_label(&self, cx: &App) -> String {
        let locale = ToolbarLocale::current(cx);
        let Some(document) = self.document() else {
            return text(locale, "title").into();
        };
        let state = document.read(cx).lint();
        if state.pending {
            text(locale, "checking").into()
        } else if state.error.is_some() {
            text(locale, "failed").into()
        } else if let Some(report) = &state.report {
            if report.skipped.is_some() {
                text(locale, "skipped").into()
            } else if report.total > 0 {
                text(locale, "count").replace("{count}", &report.total.to_string())
            } else {
                text(locale, "partial").into()
            }
        } else {
            text(locale, "pending").into()
        }
    }
    fn select_lint_issue(&mut self, report: Arc<Report>, index: usize, cx: &mut Context<Self>) {
        let selected = self.document().is_some_and(|document| {
            document.update(cx, |host, cx| host.reveal_lint_issue(&report, index, cx))
        });
        if selected {
            self.close_status(cx);
        } else {
            self.status_ui.lint_hint = true;
        }
        cx.notify();
    }
    fn fix_lint_issue(&mut self, report: Arc<Report>, index: usize, cx: &mut Context<Self>) {
        let applied = self.document().is_some_and(|document| {
            document.update(cx, |host, cx| host.apply_lint_fix(&report, index, cx))
        });
        self.status_ui.lint_hint = !applied;
        cx.notify();
    }
    fn fix_all_lint_issues(&mut self, report: Arc<Report>, cx: &mut Context<Self>) {
        let fixable = report.fixable_count();
        let remaining = report.total.saturating_sub(fixable as u64);
        let applied = self.document().is_some_and(|document| {
            document.update(cx, |host, cx| host.apply_all_lint_fixes(&report, cx))
        });
        self.status_ui.lint_hint = !applied;
        if applied && let Some(toast) = &self.toast {
            let locale = ToolbarLocale::current(cx);
            let message = if remaining == 0 {
                text(locale, "fixed_all").replace("{fixed}", &fixable.to_string())
            } else {
                text(locale, "fixed_partial")
                    .replace("{fixed}", &fixable.to_string())
                    .replace("{remaining}", &remaining.to_string())
            };
            toast.update(cx, |toast, cx| {
                toast.show(message.into(), Duration::from_secs(3), cx);
            });
        }
        cx.notify();
    }
    fn ignore_lint_issue(&mut self, report: Arc<Report>, index: usize, cx: &mut Context<Self>) {
        let applied = self.document().is_some_and(|document| {
            document.update(cx, |host, cx| host.ignore_lint_issue_on_line(&report, index, cx))
        });
        self.status_ui.lint_hint = !applied;
        cx.notify();
    }
    pub(super) fn render_lint_popup(
        &mut self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let locale = ToolbarLocale::current(cx);
        let document = self.document()?;
        let (pending, error, report, rules, disabled_mask, editable) = {
            let host = document.read(cx);
            let state = host.lint();
            (
                state.pending,
                state.error.clone(),
                state.report.clone(),
                state.rule_set,
                state.disabled_mask,
                !host.editing_locked(),
            )
        };
        let fixable_count = report
            .as_ref()
            .filter(|r| r.skipped.is_none())
            .map_or(0, |r| r.fixable_count());
        let keyboard_report = report.clone();
        let fix_all_report = report.clone();
        let mono_font = crate::theme::font_for(crate::theme::Family::Mono, false, false).family;

        let mode = text(
            locale,
            if rules == RuleSet::Relaxed {
                "relaxed"
            } else {
                "default"
            },
        );
        let supported = rules.supported_count_with(disabled_mask);
        let rule_total = RULES.iter().filter(|rule| rules.enabled(**rule)).count();
        let meta_summary = format!("{mode} · {supported}/{rule_total}");
        let meta_tooltip = {
            let seconds = report
                .as_ref()
                .map_or(0, |r| r.checked_at.elapsed().unwrap_or_default().as_secs());
            format!(
                "{} · {}",
                text(locale, "checked").replace("{seconds}", &seconds.to_string()),
                text(locale, "fix_note")
            )
        };

        let mut header_actions = div().flex().items_center().gap(px(4.0));
        if editable
            && !pending
            && error.is_none()
            && fixable_count > 0
            && let Some(fix_report) = fix_all_report
        {
            header_actions = header_actions.child(
                div()
                    .id("markdown-lint-fix-all")
                    .role(gpui::Role::Button)
                    .tab_index(0)
                    .h(px(24.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .rounded(px(5.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.accent)
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.accent.opacity(0.10)))
                    .focus_visible(|style| style.bg(theme.accent.opacity(0.12)))
                    .tooltip(tooltip(text(locale, "fix_note")))
                    .child(format!("{} ({fixable_count})", text(locale, "fix_all")))
                    .on_click(cx.listener(move |workspace, _, _, cx| {
                        cx.stop_propagation();
                        workspace.fix_all_lint_issues(fix_report.clone(), cx);
                    })),
            );
        }
        header_actions = header_actions.child(
            div()
                .id("markdown-lint-retry")
                .role(gpui::Role::Button)
                .tab_index(0)
                .size(px(24.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.0))
                .cursor_pointer()
                .hover(|style| style.bg(theme.accent.opacity(0.10)))
                .focus_visible(|style| style.bg(theme.accent.opacity(0.12)))
                .tooltip(tooltip(text(locale, "retry")))
                .child(icon(IconName::RefreshCw, 13.0, theme.muted))
                .on_click(cx.listener(|workspace, _, _, cx| {
                    workspace.status_ui.lint_hint = false;
                    if let Some(document) = workspace.document() {
                        document.update(cx, |host, cx| host.retry_lint(cx));
                    }
                    cx.notify();
                }))
                .on_key_down(cx.listener(|workspace, event: &KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        workspace.status_ui.lint_hint = false;
                        if let Some(document) = workspace.document() {
                            document.update(cx, |host, cx| host.retry_lint(cx));
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }
                })),
        );

        let mut panel = div()
            .id("markdown-lint-popup")
            .track_focus(&self.status_ui.focus)
            .role(gpui::Role::Dialog)
            .aria_label(text(locale, "title"))
            .w(px(340.0))
            .max_h(px(440.0))
            .flex()
            .flex_col()
            .rounded(px(8.0))
            .border_1()
            .border_color(theme.border.opacity(0.82))
            .bg(motion::color(theme.surface, theme.rail_bg, 0.03))
            .text_color(theme.fg)
            .text_size(px(13.0))
            .shadow(vec![shadow(theme, 0.0, true)])
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(
                cx.listener(|workspace, event: &gpui::MouseDownEvent, _, cx| {
                    if !workspace.status_ui.anchors[2]
                        .get()
                        .is_some_and(|bounds| bounds.contains(&event.position))
                    {
                        workspace.close_status(cx);
                        cx.notify();
                    }
                }),
            )
            .on_key_down(
                cx.listener(move |workspace, event: &KeyDownEvent, window, cx| {
                    match event.keystroke.key.as_str() {
                        "escape" => {
                            workspace.close_status(cx);
                            window.focus(&workspace.status_ui.triggers[2], cx);
                        }
                        "up" | "down" => {
                            if let Some(report) = &keyboard_report {
                                let count = report.issues.len();
                                if count > 0 {
                                    workspace.status_ui.selected =
                                        (workspace.status_ui.selected.min(count - 1)
                                            + if event.keystroke.key == "up" {
                                                count - 1
                                            } else {
                                                1
                                            })
                                            % count;
                                    workspace.status_ui.keyboard_selection = true;
                                }
                            }
                        }
                        "enter" if workspace.status_ui.focus.is_focused(window) => {
                            if let Some(report) = &keyboard_report {
                                workspace.select_lint_issue(
                                    report.clone(),
                                    workspace.status_ui.selected,
                                    cx,
                                );
                            }
                        }
                        _ => return,
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .flex_none()
                    .pt(px(11.0))
                    .pb(px(9.0))
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.heading)
                            .child(text(locale, "title")),
                    )
                    .child(header_actions),
            );

        if self.status_ui.lint_hint {
            panel = panel.child(
                div()
                    .flex_none()
                    .px(px(12.0))
                    .py(px(6.0))
                    .text_size(px(12.0))
                    .text_color(theme.accent)
                    .child(text(locale, "stale")),
            );
        }

        if pending {
            panel = panel.child(
                div()
                    .py(px(22.0))
                    .px(px(12.0))
                    .text_color(theme.muted)
                    .child(text(locale, "checking")),
            );
        } else if let Some(error) = error {
            panel = panel.child(
                div()
                    .p(px(12.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(div().font_weight(FontWeight::MEDIUM).text_color(theme.danger).child(text(locale, "failed")))
                    .child(div().text_size(px(12.0)).text_color(theme.muted).child(error)),
            );
        } else if let Some(report) = report {
            if let Some(reason) = report.skipped {
                let key = match reason {
                    SkipReason::SourceBudget => "source_budget",
                    SkipReason::LineBudget => "line_budget",
                    SkipReason::SyntaxBudget => "syntax_budget",
                    SkipReason::InlineConfiguration => "inline_configuration",
                };
                panel = panel.child(
                    div()
                        .p(px(12.0))
                        .text_color(theme.muted)
                        .child(text(locale, key)),
                );
            } else {
                let mut list = div()
                    .id("markdown-lint-list")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .p(px(6.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0));
                if report.total == 0 {
                    list = list.child(
                        div()
                            .py(px(20.0))
                            .px(px(8.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_color(theme.muted)
                            .child(icon(IconName::Check, 14.0, theme.accent))
                            .child(text(locale, "no_supported_issues")),
                    );
                } else {
                    for (issue_index, issue) in report.issues.iter().enumerate() {
                        let rule = issue.rule;
                        let code = format!("MD{rule:03}");
                        let compact_pos = format!("L{}:{}", issue.line, issue.column);
                        let rule_title = text(locale, &code);
                        let selected = self.status_ui.keyboard_selection
                            && self.status_ui.selected == issue_index;
                        let fixable = editable && issue.fix.is_some();
                        let click_report = report.clone();
                        let key_report = report.clone();
                        let fix_report = report.clone();
                        let ignore_report = report.clone();
                        let detail = detail_text(locale, &issue.detail);
                        let subtitle = match detail {
                            Some(detail) => format!("{code} · {detail}"),
                            None => code.clone(),
                        };

                        let mut inline_actions = div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(11.5));
                        if editable {
                            inline_actions = inline_actions.child(
                                div()
                                    .id(("markdown-lint-ignore", issue_index))
                                    .text_color(theme.muted)
                                    .cursor_pointer()
                                    .hover(|s| s.text_color(theme.fg))
                                    .tooltip(tooltip(text(locale, "ignore_line")))
                                    .child(text(locale, "ignore_short"))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |workspace, _, _, cx| {
                                        cx.stop_propagation();
                                        workspace.ignore_lint_issue(
                                            ignore_report.clone(),
                                            issue_index,
                                            cx,
                                        );
                                    })),
                            );
                        }
                        inline_actions = inline_actions.child(
                            div()
                                .id(("markdown-lint-disable", issue_index))
                                .text_color(theme.muted)
                                .cursor_pointer()
                                .hover(|s| s.text_color(theme.fg))
                                .tooltip(tooltip(format!("{} {code}", text(locale, "disable_rule"))))
                                .child(text(locale, "disable_short"))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    Settings::disable_lint_rule(cx, rule);
                                })),
                        );

                        list = list.child(
                            div()
                                .id(("markdown-lint-issue", issue_index))
                                .role(gpui::Role::Button)
                                .tab_index(0)
                                .aria_label(format!("{code} {rule_title}, {compact_pos}"))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .when(selected, |el| el.bg(theme.accent.opacity(0.12)))
                                .when(!selected, |el| el.hover(|style| style.bg(theme.accent.opacity(0.07))))
                                .focus_visible(|style| style.bg(theme.accent.opacity(0.12)))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .min_w(px(0.0))
                                                .flex_1()
                                                .truncate()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.heading)
                                                .child(rule_title),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.0))
                                                .when(fixable, |el| {
                                                    el.child(
                                                        div()
                                                            .id(("markdown-lint-fix", issue_index))
                                                            .px(px(6.0))
                                                            .py(px(1.0))
                                                            .rounded(px(4.0))
                                                            .text_size(px(11.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(theme.accent)
                                                            .cursor_pointer()
                                                            .hover(|s| s.bg(theme.accent.opacity(0.12)))
                                                            .child(text(locale, "fix"))
                                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                                cx.stop_propagation()
                                                            })
                                                            .on_click(cx.listener(
                                                                move |workspace, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    workspace.fix_lint_issue(
                                                                        fix_report.clone(),
                                                                        issue_index,
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .font_family(mono_font.clone())
                                                        .text_size(px(11.5))
                                                        .text_color(theme.muted)
                                                        .child(compact_pos),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.0))
                                        .text_size(px(11.5))
                                        .text_color(theme.muted)
                                        .child(div().min_w(px(0.0)).flex_1().truncate().child(subtitle))
                                        .child(inline_actions),
                                )
                                .on_click(cx.listener(move |workspace, _, _, cx| {
                                    workspace.select_lint_issue(
                                        click_report.clone(),
                                        issue_index,
                                        cx,
                                    )
                                }))
                                .on_key_down(cx.listener(
                                    move |workspace, event: &KeyDownEvent, _, cx| {
                                        if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                        {
                                            workspace.select_lint_issue(
                                                key_report.clone(),
                                                issue_index,
                                                cx,
                                            );
                                            cx.stop_propagation();
                                        }
                                    },
                                )),
                        );
                    }
                }
                let footer_right = if report.total > report.issues.len() as u64 {
                    Some(
                        text(locale, "shown")
                            .replace("{shown}", &report.issues.len().to_string())
                            .replace("{total}", &report.total.to_string()),
                    )
                } else if report.total > 0 && fixable_count == 0 {
                    Some(text(locale, "manual_only").to_owned())
                } else {
                    None
                };
                panel = panel.child(list).child(
                    div()
                        .flex_none()
                        .px(px(12.0))
                        .py(px(7.0))
                        .border_t_1()
                        .border_color(theme.border.opacity(0.65))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .text_size(px(11.5))
                        .text_color(theme.muted)
                        .child(
                            div()
                                .id("markdown-lint-meta")
                                .tooltip(tooltip(meta_tooltip))
                                .child(meta_summary),
                        )
                        .children(footer_right.map(|note| div().child(note))),
                );
            }
        }
        let anchor =
            PopupAnchor::Tracked(self.status_ui.anchors[2].clone(), point(px(16.0), px(14.0)));
        Some(
            gpui::deferred(status_popup(
                ("markdown-lint-open", self.status_ui.generation),
                anchor,
                panel,
                self.explorer.reduce_motion,
            ))
            .with_priority(6)
            .into_any_element(),
        )
    }
}
