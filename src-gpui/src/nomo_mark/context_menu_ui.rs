//! 可搜索编辑区右键菜单与实时预览卡；保持 Nomo 统一视觉令牌与零残留释放。
use super::*;
use super::context_menu::{Item, MenuAction, Target, filter_context_items};
use crate::theme::{Family, font_for};
use crate::ui::components::{IconName, icon};
use crate::ui::toolbar_i18n::ToolbarLocale;
use gpui::{Animation, AnimationExt, AnyElement, AvailableSpace, Div, FontWeight, ScrollHandle, SharedString, Stateful};
use std::time::Duration;

const PREVIEW_WIDTH: f32 = 236.0;

pub(super) fn panel(theme: &Theme, id: &'static str) -> Stateful<Div> {
    div().id(id).p(px(4.0)).flex().flex_col()
        .rounded(px(8.0)).border_1().border_color(theme.border).bg(theme.surface).text_color(theme.fg)
        .text_size(px(13.0)).line_height(px(20.0)).font_family(crate::theme::ui_font_family())
        .shadow(vec![gpui::BoxShadow { inset: false, color: gpui::rgba(if theme.dark { 0x00000052 } else { 0x16202c14 }).into(),
            offset: point(px(0.0), px(if theme.dark { 16.0 } else { 14.0 })), blur_radius: px(if theme.dark { 44.0 } else { 34.0 }), spread_radius: px(0.0) }])
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

/// 右键菜单直接锚定鼠标坐标，子菜单与实际选中行相隔 4px；两者均按实测大小避让。
pub(super) fn positioned(
    id: &'static str, position: Point<Pixels>, row: Option<Rc<std::cell::Cell<Option<Bounds<Pixels>>>>>,
    panel: Stateful<Div>, reduced: bool,
) -> AnyElement {
    positioned_recorded(id, position, row, None, panel, reduced)
}

fn positioned_recorded(
    id: &'static str,
    position: Point<Pixels>,
    row: Option<Rc<std::cell::Cell<Option<Bounds<Pixels>>>>>,
    record_bounds: Option<Rc<std::cell::Cell<Option<Bounds<Pixels>>>>>,
    panel: Stateful<Div>,
    reduced: bool,
) -> AnyElement {
    let nested = row.is_some();
    gpui::deferred(gpui::canvas(move |_, window, cx| {
        let viewport = window.viewport_size();
        let margin = px(8.0) + window.client_inset().unwrap_or(px(0.0));
        let max_height = (viewport.height - margin * 2.0).max(px(1.0));
        let available_width = (viewport.width - margin * 2.0).max(px(1.0));
        let panel = panel.min_w(px(228.0).min(available_width)).max_w(px(420.0).min(available_width));
        let panel = panel.max_h(if nested { max_height.min(px(520.0)) } else { max_height }).overflow_y_scroll();
        let mut panel = if reduced { panel.into_any_element() } else {
            panel.with_animation(id, Animation::new(Duration::from_millis(120)).with_easing(|t| 1.0 - (1.0 - t).powi(3)),
                |panel, t| panel.relative().top(px(-4.0 * (1.0 - t))).opacity(t)).into_any_element()
        };
        let measured = panel.layout_as_root(size(AvailableSpace::MaxContent, AvailableSpace::MaxContent), window, cx);
        let origin = if let Some(bounds) = row.and_then(|r| r.get()) {
            point(if bounds.right() + px(4.0) + measured.width > viewport.width - margin { bounds.left() - px(4.0) - measured.width }
                else { bounds.right() + px(4.0) }, bounds.top() - px(4.0))
        } else { position };
        let origin = point(origin.x.clamp(margin, (viewport.width - margin - measured.width).max(margin)).round(),
            origin.y.clamp(margin, (viewport.height - margin - measured.height).max(margin)).round());
        if let Some(cell) = &record_bounds {
            cell.set(Some(Bounds::new(origin, measured)));
        }
        panel.prepaint_at(origin, window, cx); panel
    }, |_, mut panel: AnyElement, window, cx| window.with_content_mask(None, |window| panel.paint(window, cx)))
        .absolute().inset_0()).with_priority(if nested { 9 } else { 8 }).into_any_element()
}

fn positioned_preview(
    anchor: Bounds<Pixels>,
    card: Stateful<Div>,
    reduced: bool,
) -> AnyElement {
    gpui::deferred(gpui::canvas(move |_, window, cx| {
        let viewport = window.viewport_size();
        let margin = px(8.0) + window.client_inset().unwrap_or(px(0.0));
        let card = card.w(px(PREVIEW_WIDTH)).max_h((viewport.height - margin * 2.0).max(px(1.0)));
        let mut card = if reduced { card.into_any_element() } else {
            card.with_animation("editor-context-preview-enter", Animation::new(Duration::from_millis(100)).with_easing(|t| 1.0 - (1.0 - t).powi(3)),
                |card, t| card.opacity(0.65 + 0.35 * t)).into_any_element()
        };
        let measured = card.layout_as_root(size(AvailableSpace::MaxContent, AvailableSpace::MaxContent), window, cx);
        let gap = px(6.0);
        let x = if anchor.right() + gap + measured.width <= viewport.width - margin {
            anchor.right() + gap
        } else if anchor.left() - gap - measured.width >= margin {
            anchor.left() - gap - measured.width
        } else {
            (viewport.width - margin - measured.width).max(margin)
        };
        let y = anchor.top().clamp(margin, (viewport.height - margin - measured.height).max(margin));
        card.prepaint_at(point(x.round(), y.round()), window, cx);
        card
    }, |_, mut card: AnyElement, window, cx| window.with_content_mask(None, |window| card.paint(window, cx)))
        .absolute().inset_0()).with_priority(10).into_any_element()
}

struct LivePreview {
    stage: AnyElement,
    syntax: Option<SharedString>,
}

fn mini_table_grid(theme: &Theme, highlight_row: Option<usize>, highlight_col: Option<usize>, align: Option<&str>, danger: bool, header: bool) -> AnyElement {
    let accent = if danger { theme.danger } else { theme.accent };
    let mut table = div().w_full().rounded(px(4.0)).border_1().border_color(theme.table_border).overflow_hidden().flex().flex_col();
    for r in 0..3 {
        let mut row = div().flex().w_full().h(px(18.0))
            .when(r > 0, |el| el.border_t_1().border_color(theme.table_border))
            .when(r == 0 && header, |el| el.bg(theme.table_header_bg));
        for c in 0..3 {
            let lit = highlight_row == Some(r) || highlight_col == Some(c);
            let bar_align = match align {
                Some("center") if highlight_col == Some(c) => div().w(px(18.0)).mx_auto(),
                Some("right") if highlight_col == Some(c) => div().w(px(18.0)).ml_auto(),
                _ => div().w(px(18.0)),
            };
            row = row.child(
                div().flex_1().h_full().px(px(5.0)).flex().items_center()
                    .when(c > 0, |el| el.border_l_1().border_color(theme.table_border))
                    .when(lit, |el| el.bg(accent.opacity(0.16)))
                    .child(bar_align.h(px(3.5)).rounded_full().bg(if lit { accent } else if r == 0 && header { theme.fg.opacity(0.45) } else { theme.muted.opacity(0.35) }))
            );
        }
        table = table.child(row);
    }
    table.into_any_element()
}

fn build_live_preview(item: &Item, target: &Target, sample: &str, detail: &str, theme: &Theme, locale: ToolbarLocale, cx: &App) -> Option<LivePreview> {
    if !item.children.is_empty() || item.separator {
        return None;
    }
    let mono = font_for(Family::Mono, false, false).family;
    let text_sample = if sample.is_empty() { locale.context_text("previewSampleText") } else { sample };
    let heading_sample = if sample.is_empty() { locale.context_text("previewSampleHeading") } else { sample };

    let heading_preview = |level: u8| -> LivePreview {
        if level == 0 {
            return LivePreview {
                stage: div().text_size(px(13.0)).text_color(theme.fg).child(heading_sample.to_owned()).into_any_element(),
                syntax: Some(heading_sample.to_owned().into()),
            };
        }
        let size = match level { 1 => 20.0, 2 => 17.5, 3 => 15.5, 4 => 14.0, 5 => 13.0, _ => 12.0 };
        let hashes = "#".repeat(level as usize);
        LivePreview {
            stage: div().flex().items_baseline().gap(px(7.0))
                .child(div().px(px(5.0)).py(px(1.0)).rounded(px(4.0)).bg(theme.accent.opacity(0.14))
                    .text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(theme.accent_strong)
                    .font_family(mono.clone()).child(format!("H{level}")))
                .child(div().flex_1().min_w_0().truncate().text_size(px(size)).font_weight(FontWeight::BOLD)
                    .text_color(theme.heading).child(heading_sample.to_owned()))
                .into_any_element(),
            syntax: Some(format!("{hashes} {heading_sample}").into()),
        }
    };

    match &item.action {
        MenuAction::Edit(EditIntent::ToggleInline(format)) => {
            use crate::nomo_mark::parse::InlineFormat as F;
            let (stage, syntax) = match format {
                F::Strong => (
                    div().text_size(px(14.0)).font_weight(FontWeight::BOLD).text_color(theme.heading).child(text_sample.to_owned()).into_any_element(),
                    format!("**{text_sample}**"),
                ),
                F::Emphasis => (
                    div().text_size(px(14.0)).italic().text_color(theme.fg).child(text_sample.to_owned()).into_any_element(),
                    format!("*{text_sample}*"),
                ),
                F::Underline => (
                    div().text_size(px(14.0)).underline().text_color(theme.fg).child(text_sample.to_owned()).into_any_element(),
                    format!("<u>{text_sample}</u>"),
                ),
                F::Strike => (
                    div().text_size(px(14.0)).line_through().text_color(theme.muted).child(text_sample.to_owned()).into_any_element(),
                    format!("~~{text_sample}~~"),
                ),
                F::Code => (
                    div().flex().items_center().child(
                        div().px(px(6.0)).py(px(2.0)).rounded(px(4.0)).bg(theme.inline_code_bg)
                            .text_size(px(12.5)).font_family(mono).text_color(theme.inline_code_fg)
                            .child(text_sample.to_owned())
                    ).into_any_element(),
                    format!("`{text_sample}`"),
                ),
                F::Highlight => (
                    div().flex().items_center().child(
                        div().px(px(5.0)).py(px(1.5)).rounded(px(3.0)).bg(theme.mark_bg)
                            .text_size(px(13.5)).text_color(theme.fg).child(text_sample.to_owned())
                    ).into_any_element(),
                    format!("<mark>{text_sample}</mark>"),
                ),
                _ => return None,
            };
            Some(LivePreview { stage, syntax: Some(syntax.into()) })
        }
        MenuAction::Edit(EditIntent::ClearFormatting) => Some(LivePreview {
            stage: div().flex().flex_col().gap(px(4.0))
                .child(div().text_size(px(12.0)).line_through().text_color(theme.muted).child(format!("**{text_sample}**")))
                .child(div().text_size(px(13.5)).text_color(theme.fg).child(text_sample.to_owned()))
                .into_any_element(),
            syntax: Some(text_sample.to_owned().into()),
        }),
        MenuAction::Edit(EditIntent::Heading(level)) => Some(heading_preview(*level)),
        MenuAction::Edit(EditIntent::AdjustHeading { increase }) => {
            let current = if let Target::Heading(level) = target { *level } else { 2 };
            let next = if *increase { current.saturating_sub(1).max(1) } else { (current + 1).min(6) };
            Some(heading_preview(next))
        }
        MenuAction::Edit(EditIntent::LinePrefix(prefix)) => {
            match prefix.as_str() {
                "> " => Some(LivePreview {
                    stage: div().pl(px(10.0)).py(px(3.0)).border_l(px(3.0)).border_color(theme.quote_border)
                        .text_size(px(12.5)).text_color(theme.quote_fg)
                        .child(locale.context_text("previewQuote")).into_any_element(),
                    syntax: Some(format!("> {}", locale.context_text("previewQuote")).into()),
                }),
                "- " => Some(LivePreview {
                    stage: div().flex().flex_col().gap(px(4.0)).text_size(px(12.5)).text_color(theme.fg)
                        .child(div().flex().items_center().gap(px(6.0))
                            .child(div().size(px(5.0)).rounded_full().bg(theme.accent))
                            .child(locale.context_text("previewListItem1")))
                        .child(div().flex().items_center().gap(px(6.0))
                            .child(div().size(px(5.0)).rounded_full().bg(theme.muted))
                            .child(locale.context_text("previewListItem2")))
                        .into_any_element(),
                    syntax: Some("- item".into()),
                }),
                "1. " => Some(LivePreview {
                    stage: div().flex().flex_col().gap(px(4.0)).text_size(px(12.5)).text_color(theme.fg)
                        .child(div().flex().items_center().gap(px(6.0))
                            .child(div().text_color(theme.accent_strong).font_family(mono.clone()).child("1."))
                            .child(locale.context_text("previewListItem1")))
                        .child(div().flex().items_center().gap(px(6.0))
                            .child(div().text_color(theme.muted).font_family(mono).child("2."))
                            .child(locale.context_text("previewListItem2")))
                        .into_any_element(),
                    syntax: Some("1. item".into()),
                }),
                "- [ ] " => Some(LivePreview {
                    stage: div().flex().flex_col().gap(px(5.0)).text_size(px(12.5)).text_color(theme.fg)
                        .child(div().flex().items_center().gap(px(7.0))
                            .child(div().size(px(13.0)).rounded(px(3.0)).bg(theme.accent).flex().items_center().justify_center()
                                .child(icon(IconName::Check, 10.0, theme.on_accent)))
                            .child(locale.context_text("previewListItem1")))
                        .child(div().flex().items_center().gap(px(7.0))
                            .child(div().size(px(13.0)).rounded(px(3.0)).border_1().border_color(theme.muted).bg(theme.surface))
                            .child(locale.context_text("previewListItem2")))
                        .into_any_element(),
                    syntax: Some("- [ ] task".into()),
                }),
                _ => None,
            }
        }
        MenuAction::Edit(EditIntent::InsertBlockAt { block, .. }) if block.starts_with("> [!NOTE]") => Some(LivePreview {
            stage: div().w_full().pl(px(9.0)).pr(px(8.0)).py(px(6.0)).rounded(px(4.0))
                .border_l(px(3.0)).border_color(theme.callout_note).bg(theme.callout_note.opacity(0.08))
                .flex().flex_col().gap(px(3.0))
                .child(div().flex().items_center().gap(px(5.0)).text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(theme.callout_note_fg)
                    .child(icon(IconName::Info, 12.0, theme.callout_note)).child("NOTE"))
                .child(div().text_size(px(12.0)).text_color(theme.fg).child(locale.context_text("previewCallout")))
                .into_any_element(),
            syntax: Some("> [!NOTE]".into()),
        }),
        MenuAction::Edit(EditIntent::InsertBlockAt { block, .. }) if block.starts_with('|') => Some(LivePreview {
            stage: mini_table_grid(theme, None, None, None, false, true),
            syntax: Some("| Col 1 | Col 2 | Col 3 |".into()),
        }),
        MenuAction::Edit(EditIntent::InsertDetails) | MenuAction::DetailsDefault | MenuAction::DetailsUnwrap => Some(LivePreview {
            stage: div().w_full().p(px(7.0)).rounded(px(5.0)).border_1().border_color(theme.border).bg(theme.surface)
                .flex().flex_col().gap(px(4.0))
                .child(div().flex().items_center().gap(px(5.0)).text_size(px(12.0)).font_weight(FontWeight::MEDIUM).text_color(theme.heading)
                    .child(icon(IconName::ChevronDown, 12.0, theme.muted))
                    .child(locale.context_text("previewDetailsTitle")))
                .child(div().pl(px(17.0)).text_size(px(11.5)).text_color(theme.muted).child(locale.context_text("previewDetailsBody")))
                .into_any_element(),
            syntax: Some("<details><summary>…</summary></details>".into()),
        }),
        MenuAction::Edit(EditIntent::InsertCodeBlock(lang)) => {
            let label = if lang.is_empty() { "ts" } else { lang.as_str() };
            Some(LivePreview {
                stage: div().w_full().p(px(8.0)).rounded(px(6.0)).bg(theme.code_bg).border_1().border_color(theme.code_border)
                    .flex().flex_col().gap(px(4.0)).font_family(mono).text_size(px(11.5))
                    .child(div().flex().justify_between().items_center()
                        .child(div().text_size(px(10.0)).text_color(theme.muted).child(label.to_owned()))
                        .child(icon(IconName::Copy, 11.0, theme.muted)))
                    .child(div().flex().gap(px(5.0))
                        .child(div().text_color(theme.code_keyword).child("fn"))
                        .child(div().text_color(theme.code_function).child("hello"))
                        .child(div().text_color(theme.code_punct).child("() {")))
                    .child(div().pl(px(10.0)).text_color(theme.code_string).child("\"Nomo\""))
                    .into_any_element(),
                syntax: Some(format!("```{label}").into()),
            })
        }
        MenuAction::Edit(EditIntent::InsertBlock(_)) | MenuAction::InlineMath => {
            let inline = matches!(item.action, MenuAction::InlineMath);
            Some(LivePreview {
                stage: div().w_full().py(px(6.0)).flex().items_center().justify_center()
                    .text_size(px(if inline { 14.0 } else { 17.0 })).italic().text_color(theme.heading)
                    .child(if inline { "a² + b² = c²" } else { "E = mc²" }).into_any_element(),
                syntax: Some(if inline { "$a^2 + b^2 = c^2$".into() } else { "$$ E = mc^2 $$".into() }),
            })
        }
        MenuAction::Edit(EditIntent::InsertDiagram(_)) => {
            let kind = cx.global::<Settings>().string("defaultDiagramType");
            let node = |text: &'static str, accent: bool| {
                div().px(px(8.0)).py(px(3.0)).rounded(px(4.0)).border_1()
                    .border_color(if accent { theme.accent } else { theme.border })
                    .bg(if accent { theme.accent.opacity(0.12) } else { theme.surface })
                    .text_size(px(11.0)).text_color(if accent { theme.accent_strong } else { theme.fg })
                    .child(text)
            };
            Some(LivePreview {
                stage: div().w_full().py(px(6.0)).flex().items_center().justify_center().gap(px(5.0))
                    .child(node("A", true))
                    .child(div().text_size(px(11.0)).text_color(theme.muted).child("→"))
                    .child(node("B", false))
                    .child(div().text_size(px(11.0)).text_color(theme.muted).child("→"))
                    .child(node("C", false))
                    .into_any_element(),
                syntax: Some(format!("```mermaid ({kind})").into()),
            })
        }
        MenuAction::Edit(EditIntent::ToggleRule) => Some(LivePreview {
            stage: div().w_full().py(px(10.0)).flex().items_center()
                .child(div().w_full().h(px(1.5)).rounded_full().bg(theme.border)).into_any_element(),
            syntax: Some("---".into()),
        }),
        MenuAction::Table(intent) => {
            use crate::nomo_mark::table::{Alignment, TableIntent};
            let (stage, hint) = match intent {
                TableIntent::InsertRowBefore { .. } => (mini_table_grid(theme, Some(0), None, None, false, true), "+ Row ↑"),
                TableIntent::InsertRow { .. } => (mini_table_grid(theme, Some(2), None, None, false, true), "+ Row ↓"),
                TableIntent::InsertColumn { at } => (mini_table_grid(theme, None, Some(if *at == 0 { 0 } else { 2 }), None, false, true), "+ Column"),
                TableIntent::Align { alignment, .. } => match alignment {
                    Alignment::Left => (mini_table_grid(theme, None, Some(1), Some("left"), false, true), ":---"),
                    Alignment::Center => (mini_table_grid(theme, None, Some(1), Some("center"), false, true), ":---:"),
                    Alignment::Right => (mini_table_grid(theme, None, Some(1), Some("right"), false, true), "---:"),
                    _ => return None,
                },
                TableIntent::Header { enabled } => (mini_table_grid(theme, Some(0), None, None, false, *enabled), if *enabled { "<thead>" } else { "<tbody>" }),
                TableIntent::DeleteRow { .. } => (mini_table_grid(theme, Some(1), None, None, true, true), "− Row"),
                TableIntent::DeleteColumn { .. } => (mini_table_grid(theme, None, Some(1), None, true, true), "− Column"),
                _ => return None,
            };
            Some(LivePreview { stage, syntax: Some(hint.into()) })
        }
        MenuAction::FitTableWidths => Some(LivePreview {
            stage: mini_table_grid(theme, None, None, None, false, true),
            syntax: Some("auto-fit columns".into()),
        }),
        MenuAction::LinkEdit | MenuAction::LinkOpen | MenuAction::LinkCopy | MenuAction::LinkRemove => {
            let href = if detail.is_empty() { "https://example.com" } else { detail };
            let danger = matches!(item.action, MenuAction::LinkRemove);
            Some(LivePreview {
                stage: div().flex().flex_col().gap(px(4.0))
                    .child(div().text_size(px(13.0))
                        .when(!danger, |el| el.underline().text_color(theme.link))
                        .when(danger, |el| el.text_color(theme.fg))
                        .child(text_sample.to_owned()))
                    .when(!danger, |el| el.child(div().text_size(px(11.0)).text_color(theme.muted).truncate().child(href.to_owned())))
                    .into_any_element(),
                syntax: Some(if danger { text_sample.to_owned().into() } else { format!("[{text_sample}]({href})").into() }),
            })
        }
        MenuAction::ImageAlign(align) => {
            let box_el = div().w(px(58.0)).h(px(30.0)).rounded(px(4.0)).bg(theme.accent.opacity(0.18))
                .border_1().border_color(theme.accent).flex().items_center().justify_center()
                .child(icon(IconName::FileImage, 14.0, theme.accent_strong));
            let row = match *align {
                "center" => div().w_full().flex().justify_center().child(box_el),
                "right" => div().w_full().flex().justify_end().child(box_el),
                _ => div().w_full().flex().justify_start().child(box_el),
            };
            Some(LivePreview { stage: row.into_any_element(), syntax: Some(format!("{{align={align}}}").into()) })
        }
        MenuAction::ImageOriginal | MenuAction::ImageSize | MenuAction::ChooseImage => Some(LivePreview {
            stage: div().w_full().h(px(38.0)).rounded(px(5.0)).bg(theme.code_bg).border_1().border_color(theme.border)
                .flex().items_center().justify_center().gap(px(6.0))
                .child(icon(IconName::FileImage, 15.0, theme.accent))
                .child(div().max_w(px(150.0)).truncate().text_size(px(11.5)).text_color(theme.muted)
                    .child(if !sample.is_empty() { sample.to_owned() } else { "image.png".into() }))
                .into_any_element(),
            syntax: Some("![alt](image.png)".into()),
        }),
        MenuAction::AddReview => Some(LivePreview {
            stage: div().flex().flex_col().gap(px(5.0))
                .child(div().pb(px(2.0)).border_b_2().border_color(theme.accent.opacity(0.75))
                    .text_size(px(13.0)).text_color(theme.fg).child(text_sample.to_owned()))
                .child(div().flex().items_center().gap(px(5.0)).text_size(px(11.0)).text_color(theme.muted)
                    .child(icon(IconName::MessageSquare, 12.0, theme.accent))
                    .child(locale.app_text("review.title")))
                .into_any_element(),
            syntax: None,
        }),
        MenuAction::InlineComment => Some(LivePreview {
            stage: div().flex().items_center().child(
                div().px(px(7.0)).py(px(2.0)).rounded(px(4.0)).bg(theme.accent.opacity(0.12))
                    .border_1().border_color(theme.accent.opacity(0.45))
                    .text_size(px(12.0)).text_color(theme.accent_strong).child(text_sample.to_owned())
            ).into_any_element(),
            syntax: Some(format!("<!-- {text_sample} -->").into()),
        }),
        MenuAction::CopyMarkdown => Some(LivePreview {
            stage: div().text_size(px(12.0)).font_family(mono).text_color(theme.fg).truncate()
                .child(text_sample.to_owned()).into_any_element(),
            syntax: Some("Markdown".into()),
        }),
        _ => None,
    }
}

impl NomoMark {
    pub(super) fn context_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let raw_items = self.context_items(cx);
        let query = self.context_menu.as_ref().map(|m| m.query.clone()).unwrap_or_default();
        let searching = !query.trim().is_empty();
        let items = if searching { filter_context_items(raw_items, &query) } else { raw_items };
        let Some(menu) = &mut self.context_menu else { return; };
        menu.keyboard = true;
        let nested = !searching && menu.submenu.is_some() && menu.subselected.is_some();
        let entries = if nested { &items[menu.submenu.unwrap()].children } else { &items };
        let indexes: Vec<_> = entries.iter().enumerate().filter(|(_, i)| i.enabled && !i.separator).map(|(i, _)| i).collect();
        let selected = if nested { menu.subselected } else { menu.selected.or_else(|| indexes.first().copied()) };
        let next = match key {
            "down" | "up" if !indexes.is_empty() => {
                let current = selected.and_then(|s| indexes.iter().position(|i| *i == s));
                Some(indexes[match current {
                    Some(i) if key == "down" => (i + 1) % indexes.len(),
                    Some(i) => (i + indexes.len() - 1) % indexes.len(),
                    None if key == "down" => 0,
                    None => indexes.len() - 1,
                }])
            },
            "home" => indexes.first().copied(),
            "end" => indexes.last().copied(),
            "escape" => { self.context_escape(window, cx); return; },
            "left" if !searching && menu.submenu.is_some() => { menu.submenu = None; menu.subselected = None; cx.notify(); return; },
            "tab" => { self.dismiss_context_menu(window, cx); return; },
            "enter" | "right" => {
                if let Some(index) = selected.or_else(|| indexes.first().copied()) {
                    if key != "right" || (!searching && !entries[index].children.is_empty()) {
                        self.run_context_item(index, nested, window, cx);
                    }
                }
                return;
            },
            _ => None,
        };
        if let Some(index) = next {
            if nested {
                menu.subselected = Some(index);
                menu.subscroll.scroll_to_item(index);
            } else {
                menu.selected = Some(index);
                menu.submenu = None;
                menu.subselected = None;
                menu.scroll.scroll_to_item(index);
            }
        }
        cx.notify();
    }

    fn context_panel(&self, items: &[Item], nested: bool, searching: bool, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let menu = self.context_menu.as_ref().unwrap();
        let theme = Theme::ui(cx);
        let locale = ToolbarLocale::current(cx);
        let selected = if nested {
            menu.subselected
        } else {
            menu.selected.or_else(|| if searching { items.iter().position(|i| i.enabled && !i.separator) } else { None })
        };
        let scroll: &ScrollHandle = if nested { &menu.subscroll } else { &menu.scroll };
        let mut panel = panel(&theme, if nested { "editor-context-submenu" } else { "editor-context-menu" });

        if !nested {
            let has_query = !menu.query.is_empty();
            let search_bar = div()
                .id("editor-context-search")
                .flex_none()
                .mx(px(2.0))
                .mb(px(4.0))
                .px(px(8.0))
                .h(px(30.0))
                .rounded(px(6.0))
                .bg(theme.rail_bg)
                .border_1()
                .border_color(if menu.search_field.focus_handle(cx).is_focused(window) { theme.accent.opacity(0.65) } else { theme.border.opacity(0.75) })
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(icon(IconName::Search, 13.5, theme.muted))
                .child(div().flex_1().min_w_0().child(menu.search_field.clone()))
                .when(has_query, |el| el.child(
                    div().id("editor-context-search-clear").size(px(18.0)).rounded(px(4.0)).flex_none()
                        .flex().items_center().justify_center().cursor_pointer()
                        .hover(|style| style.bg(theme.hover))
                        .child(icon(IconName::Close, 12.0, theme.muted))
                        .on_click(cx.listener(|view, _, window, cx| {
                            cx.stop_propagation();
                            if let Some(menu) = &mut view.context_menu {
                                menu.query.clear();
                                menu.selected = None;
                                let field = menu.search_field.clone();
                                field.update(cx, |field, cx| field.set_text("", cx));
                                window.focus(&field.focus_handle(cx), cx);
                                cx.notify();
                            }
                        }))
                ));
            panel = panel
                .capture_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                    let Some(menu) = &view.context_menu else { return; };
                    if menu.search_field.read(cx).is_composing() { return; }
                    let key = event.keystroke.key.as_str();
                    let empty_query = menu.query.is_empty();
                    let nav = matches!(key, "up" | "down" | "tab")
                        || (empty_query && matches!(key, "left" | "right" | "home" | "end"));
                    if nav {
                        view.context_key(key, window, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(search_bar)
                .child(div().h(px(1.0)).mx(px(4.0)).mb(px(3.0)).flex_none().bg(theme.border.opacity(0.6)));
        }

        let mut list = div()
            .id(if nested { "editor-context-sublist" } else { "editor-context-list" })
            .flex().flex_col().flex_1().min_h_0().overflow_y_scroll().track_scroll(scroll);

        if items.is_empty() && searching {
            list = list.child(
                div().py(px(18.0)).px(px(12.0)).flex().items_center().justify_center()
                    .text_size(px(12.5)).text_color(theme.muted)
                    .child(locale.context_text("searchEmpty"))
            );
        }

        for (index, item) in items.iter().enumerate() {
            if item.separator {
                list = list.child(div().h(px(1.0)).my(px(4.0)).mx(px(7.0)).flex_none().bg(theme.border));
                continue;
            }
            let active = selected == Some(index);
            let color = if item.danger { theme.danger } else { theme.fg };
            let background = if item.danger { theme.danger.opacity(0.09) } else { theme.hover };
            let opens = !searching && !item.children.is_empty() && item.enabled;
            let mut row = div().id((if nested { "editor-context-child" } else { "editor-context-root" }, index))
                .relative().min_h(px(30.0)).px(px(9.0)).py(px(4.5)).flex().flex_none().items_center().gap(px(8.0))
                .rounded(px(5.0)).text_color(color).whitespace_nowrap()
                .when(item.enabled, |el| el.cursor_pointer())
                .when(!item.enabled, |el| el.opacity(0.46).cursor(CursorStyle::Arrow))
                .when(item.checked || active, |el| el.bg(background))
                .when(active && menu.keyboard && item.enabled, |el| el.border_1().border_color(theme.accent.opacity(0.68)).px(px(8.0)).py(px(3.5)))
                .on_mouse_move(cx.listener(move |view, event: &gpui::MouseMoveEvent, _, cx| {
                    if let Some(menu) = &mut view.context_menu {
                        // 布局/键盘重绘也会重新命中鼠标；静止指针不能抢回键盘焦点或重开子菜单。
                        if menu.pointer == event.position { return; }
                        menu.pointer = event.position;
                        menu.keyboard = false;
                        if nested { menu.subselected = Some(index); }
                        else {
                            menu.selected = Some(index); menu.subselected = None;
                            let submenu = opens.then_some(index);
                            if menu.submenu != submenu {
                                menu.submenu = submenu;
                                menu.subpanel_bounds.set(None);
                                menu.subscroll.set_offset(point(px(0.0), px(0.0)));
                            }
                        }
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |view, _, window, cx| { cx.stop_propagation(); view.run_context_item(index, nested, window, cx); }));
            let glyph = if item.checked { "check" } else { item.icon };
            row = row.child(div().w(px(16.0)).h(px(16.0)).flex_none().flex().items_center().justify_center()
                .when(!glyph.is_empty(), |el| el.child(gpui::svg().path(format!("icons/{glyph}.svg")).size(px(15.0)).text_color(color))))
                .child(div().flex_grow(1.0).min_w_0().whitespace_normal().child(item.label.clone()));
            if let Some(group) = &item.group {
                row = row.child(div().px(px(5.0)).py(px(1.0)).rounded(px(4.0)).bg(theme.rail_bg)
                    .text_size(px(10.5)).text_color(theme.muted).flex_none().child(group.clone()));
            }
            if !item.shortcut.is_empty() {
                row = row.child(div().pl(px(14.0)).flex_none().text_size(px(11.5)).text_color(theme.muted).child(item.shortcut.clone()));
            }
            if !searching && !item.children.is_empty() {
                row = row.child(icon(IconName::ChevronRight, 14.0, theme.muted));
            }
            if !nested && !searching && menu.submenu == Some(index) {
                let bounds = menu.row_bounds.clone();
                row = row.child(gpui::canvas(move |rect, _, _| bounds.set(Some(rect)), |_, _, _, _| ()).absolute().inset_0());
            }
            list = list.child(row);
        }
        panel.child(list)
    }

    fn context_preview_card(&self, item: &Item, anchor: Bounds<Pixels>, cx: &App) -> Option<AnyElement> {
        let menu = self.context_menu.as_ref()?;
        let theme = Theme::ui(cx);
        let locale = ToolbarLocale::current(cx);
        let preview = build_live_preview(item, &menu.target, &menu.sample, &menu.target_detail, &theme, locale, cx)?;
        let mono = font_for(Family::Mono, false, false).family;

        let mut card = panel(&theme, "editor-context-preview").p(px(10.0)).gap(px(8.0));
        card = card.child(
            div().flex().items_center().justify_between().gap(px(6.0))
                .child(div().text_size(px(11.0)).font_weight(FontWeight::MEDIUM).text_color(theme.muted)
                    .child(locale.context_text("previewTitle")))
                .when(!item.shortcut.is_empty(), |el| el.child(
                    div().px(px(5.0)).py(px(1.0)).rounded(px(4.0)).bg(theme.rail_bg)
                        .font_family(mono.clone()).text_size(px(10.5)).text_color(theme.muted)
                        .child(item.shortcut.clone())
                ))
        );
        card = card.child(
            div().w_full().p(px(10.0)).rounded(px(6.0)).bg(theme.app_bg)
                .border_1().border_color(theme.border.opacity(0.75))
                .child(preview.stage)
        );
        if let Some(syntax) = preview.syntax {
            card = card.child(
                div().w_full().px(px(7.0)).py(px(4.0)).rounded(px(4.0)).bg(theme.rail_bg)
                    .font_family(mono).text_size(px(11.0)).text_color(theme.muted).truncate()
                    .child(syntax)
            );
        }
        Some(positioned_preview(anchor, card, crate::ui::popup::reduced_motion(cx)))
    }

    pub(super) fn context_menu_overlay(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.context_menu.as_ref()?;
        if menu.identity != self.host.parsed.identity || menu.selection != self.host.selection { return None; }
        let viewport = window.viewport_size();
        let raw_items = self.context_items(cx);
        let searching = !menu.query.trim().is_empty();
        let items = if searching { filter_context_items(raw_items, &menu.query) } else { raw_items };
        let reduced = crate::ui::popup::reduced_motion(cx);
        let root = positioned_recorded(
            "editor-context-enter",
            menu.position,
            None,
            Some(menu.panel_bounds.clone()),
            self.context_panel(&items, false, searching, window, cx),
            reduced,
        );
        let nested_item = (!searching)
            .then(|| menu.submenu.and_then(|i| items.get(i)).filter(|item| !item.children.is_empty()))
            .flatten();
        let nested = nested_item.map(|item| {
            positioned_recorded(
                "editor-context-sub-enter",
                menu.position,
                Some(menu.row_bounds.clone()),
                Some(menu.subpanel_bounds.clone()),
                self.context_panel(&item.children, true, false, window, cx),
                reduced,
            )
        });

        let active_preview = if let Some(parent) = nested_item {
            menu.subselected
                .and_then(|idx| parent.children.get(idx))
                .zip(menu.subpanel_bounds.get())
        } else {
            let idx = menu.selected.or_else(|| if searching { items.iter().position(|i| i.enabled && !i.separator) } else { None });
            idx.and_then(|i| items.get(i)).zip(menu.panel_bounds.get())
        };
        let preview = active_preview.and_then(|(item, anchor)| self.context_preview_card(item, anchor, cx));

        let shield = gpui::deferred(gpui::anchored().position(point(px(0.0), px(0.0))).child(
            div().id("editor-context-shield").w(viewport.width).h(viewport.height).cursor(CursorStyle::Arrow)
                // 外部点击仍交给命中的正文窗口；跨窗口右键可一次关闭旧菜单并打开新菜单。
                .on_mouse_down(MouseButton::Left, cx.listener(|v, _, w, cx| v.dismiss_context_menu(w, cx)))
                .on_mouse_down(MouseButton::Right, cx.listener(|v, _, w, cx| v.dismiss_context_menu(w, cx)))
                .on_scroll(cx.listener(|v, _, w, cx| v.dismiss_context_menu(w, cx)))
        )).with_priority(7);
        // 焦点属于稳定的覆盖层。测量画布中的面板会被移到正文布局之外，不能由它持有键盘分发节点。
        Some(div().id("editor-context-overlay").absolute().inset_0().track_focus(&menu.focus).key_context("EditorContextMenu")
            .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                view.context_key(&event.keystroke.key, window, cx); cx.stop_propagation();
            }))
            .on_action(cx.listener(|v, _: &editor::MoveUp, w, cx| v.context_key("up", w, cx)))
            .on_action(cx.listener(|v, _: &editor::MoveDown, w, cx| v.context_key("down", w, cx)))
            .on_action(cx.listener(|v, _: &editor::MoveLeft, w, cx| v.context_key("left", w, cx)))
            .on_action(cx.listener(|v, _: &editor::MoveRight, w, cx| v.context_key("right", w, cx)))
            .on_action(cx.listener(|v, _: &editor::MoveLineStart, w, cx| v.context_key("home", w, cx)))
            .on_action(cx.listener(|v, _: &editor::MoveLineEnd, w, cx| v.context_key("end", w, cx)))
            .on_action(cx.listener(|v, _: &editor::Newline, w, cx| v.context_key("enter", w, cx)))
            .on_action(cx.listener(|v, _: &Dismiss, w, cx| v.context_key("escape", w, cx)))
            .on_action(cx.listener(|v, _: &editor::Indent, w, cx| v.context_key("tab", w, cx)))
            .child(shield).child(root).children(nested).children(preview).into_any_element())
    }
}
