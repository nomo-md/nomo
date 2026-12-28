//! 当前窗口内的标题标识、代码语言与结构块菜单。
use super::*;
use crate::ui::components::{icon, tooltip, IconName};
use gpui::{AnyElement, ClickEvent};
use crate::ui::popup::{self, PopupAnchor, PopupPlacement};

#[derive(Clone, Copy)]
struct HeadingAnchor {
    source: u64,
    level: u8,
    top: f32,
}

/// 仅保留当前角标的几何和短时动效，不持有正文、布局或视图引用。
#[derive(Default)]
pub(super) struct HeadingIndicator {
    anchor: Option<HeadingAnchor>,
    motion: crate::ui::motion::ScalarMotion,
    visible: bool,
    // 左侧选段提示在正文之后绘制，只需避开本帧实际画出的角标。
    painted: std::cell::Cell<Option<Bounds<Pixels>>>,
}

/// 返回角标的左端和宽度。行号外侧过窄时，改用行号右缘和正文之间的空隙。
fn heading_label_span(
    left: Pixels, body: Pixels, gutter: Pixels, width: Pixels, zoom: f32, shift: Pixels,
) -> (Pixels, Pixels) {
    let inner = px(super::super::line_numbers::GAP * zoom);
    let (start, end) = if gutter > px(0.) && body - gutter - left < inner {
        ((body - inner).max(left), body)
    } else {
        (left, body - gutter)
    };
    // 先收紧间距和滑动距离，最窄的小窗再等比缩小角标，两侧各保留最多 3px 安全距离。
    let available = end - start;
    let padding = (available / 6.).min(px(3.));
    let width = width.min(available - padding * 2.);
    let slack = available - width;
    let gap = (slack / 2.).min(px(14. * zoom));
    let right = end - gap - shift.min((slack - gap - padding).max(px(0.)));
    (right - width, width)
}

/// 以本帧的块内位置为锚点；延后绘制避免被文档滚动区域裁切。
pub(super) fn block_popup(
    id: &'static str, x: f32, y: f32, panel: gpui::Stateful<gpui::Div>,
    placement: PopupPlacement, priority: usize, cx: &gpui::App,
) -> AnyElement {
    div().absolute().left(px(x)).top(px(y)).w(px(1.0)).h(px(0.0))
        .child(gpui::deferred(popup::popup(id, PopupAnchor::Parent, placement, panel, popup::reduced_motion(cx)))
            .with_priority(priority))
        .into_any_element()
}

impl NomoMark {
    pub(super) fn prepare_heading_indicator(&mut self, bounds: Bounds<Pixels>, window: &Window, cx: &App) {
        let zoom = cx.global::<Settings>().metrics().zoom;
        if self.effective_mode() != ViewMode::Semantic || self.host.presentation != Presentation::Editable
            || self.auxiliary_input || self.object.is_some()
            || self.layout_key.as_ref().is_none_or(|key| key.0.identity != self.host.parsed.identity)
            || bounds.left() <= window.content_mask().bounds.left()
        {
            self.heading_indicator = Default::default();
            return;
        }
        let parsed = &self.host.parsed;
        let next = self.focus.is_focused(window).then(|| {
            let selection = local_range(&parsed.source, parsed.identity.from_byte, self.host.selection.range()).ok()?;
            let (level, range) = parsed.events.iter().find_map(|(event, range)| {
                let pulldown_cmark::Event::Start(pulldown_cmark::Tag::Heading { level, .. }) = event else { return None; };
                let end = range.start + parsed.source[range.clone()].trim_end_matches(['\r', '\n']).len();
                (range.start <= selection.start && selection.end <= end).then_some((*level as u8, range))
            })?;
            // 隐藏的 # 位于正文映射之外；使用标题自己的首个文本项，不能向最近光标位置回退。
            let (top, line_height) = self.layout.as_ref()?.items.iter().find_map(|item| {
                let DisplayItem::Text { y, layout, map, .. } = item else { return None; };
                map.iter().any(|segment| range.start <= segment.source && segment.source_end <= range.end
                    && (segment.source < range.end || range.end == parsed.source.len()))
                    .then_some((*y, layout.line_height))
            })?;
            Some(HeadingAnchor { source: parsed.identity.from_byte + range.start as u64, level,
                top: top + ((line_height - 18.0 * zoom) / 2.0).max(0.0) })
        }).flatten();
        let indicator = &mut self.heading_indicator;
        indicator.painted.set(None);
        let reduced = popup::reduced_motion(cx);
        if let Some(anchor) = next {
            if !indicator.visible || indicator.anchor.is_none_or(|old| old.source != anchor.source || old.level != anchor.level) {
                indicator.motion.reset();
            }
            indicator.anchor = Some(anchor);
        }
        indicator.visible = next.is_some();
        if reduced {
            indicator.motion = crate::ui::motion::ScalarMotion::settled(indicator.visible);
        } else {
            indicator.motion.set(indicator.visible, false,
                std::time::Duration::from_millis(if indicator.visible { 140 } else { 100 }));
        }
        if !indicator.visible && !indicator.motion.running() { indicator.anchor = None; }
    }

    pub(super) fn paint_heading_indicator(&self, bounds: Bounds<Pixels>, theme: &Theme, window: &mut Window, cx: &App) {
        let indicator = &self.heading_indicator;
        let Some(anchor) = indicator.anchor else { return; };
        let zoom = cx.global::<Settings>().metrics().zoom;
        let height = px(18.0 * zoom);
        let top = bounds.top() + px(anchor.top);
        let clip = window.content_mask().bounds;
        if top + height <= clip.top() || top >= clip.bottom() { return; }
        if indicator.motion.running() { window.request_animation_frame(); }
        let opacity = indicator.motion.value();
        let shift = if popup::reduced_motion(cx) { 0.0 } else {
            (if indicator.visible { 6.0 } else { 4.0 }) * (1.0 - opacity) * zoom
        };
        let label = ["H1", "H2", "H3", "H4", "H5", "H6"][usize::from(anchor.level - 1)];
        let font_size = px(10.0 * zoom);
        let color = theme.accent.opacity(opacity);
        let run = gpui::TextRun { len: label.len(), font: crate::theme::font_for(Family::Mono, true, false),
            color, background_color: None, underline: None, strikethrough: None };
        let line = window.text_system().layout_line(label, font_size, &[run], None);
        let tracking = px(0.5 * zoom);
        let width = line.width + tracking * 2.0;
        let (left, fitted) = heading_label_span(clip.left(), bounds.left(), px(self.line_origin.gutter), width, zoom, px(shift));
        let scale = fitted / width;
        indicator.painted.set(Some(Bounds::new(point(left, top), size(fitted, height))));
        let origin = point(left, top + (height + (line.ascent - line.descent) * scale) / 2.0);
        // 两个 ASCII 字符按旧版 0.05em 字距绘制；不注册命中区域，也不参与正文选区。
        for run in &line.runs {
            for glyph in &run.glyphs {
                let at = origin + (glyph.position + point(tracking * glyph.index as f32, px(0.0))) * scale;
                let _ = window.paint_glyph(at, run.font_id, glyph.id, font_size * scale, color);
            }
        }
    }

    pub(in crate::nomo_mark) fn gutter_hover_marker(&self, mut marker: Bounds<Pixels>) -> Bounds<Pixels> {
        if let Some(label) = self.heading_indicator.painted.get()
            && label.intersects(&marker) && let Some(body) = self.bounds
        {
            let gap = body.left() - label.right();
            marker.size.width = marker.size.width.min(gap / 2.);
            marker.origin.x = label.right() + (gap - marker.size.width) / 2.;
        }
        marker
    }

    pub(super) fn active_code(&self) -> Option<usize> {
        let at = self.local_cursor();
        if let Some(code) = super::super::code_blocks::FencedCode::at(&self.host.parsed, at) {
            if code.body.start <= at && at <= code.body.end { return Some(code.source); }
        }
        self.host.parsed.nodes.iter().find(|n| n.kind == "code" && n.source.contains(&at)
            && self.host.parsed.source[n.source.start..at].contains('\n')).map(|n| n.source.start)
    }
    fn replace_node(&mut self, identity: &WindowIdentity, range: Range<usize>, text: String, cx: &mut Context<Self>) {
        if &self.host.parsed.identity != identity { self.error(ControlError::Stale, cx); return; }
        let base = identity.from_byte;
        let edits = vec![SourceEdit { from_byte: base + range.start as u64, to_byte: base + range.end as u64, inserted_text: text }];
        let result = commands::EditResult { selection: commands::map_selection(self.host.selection, &edits), edits, template_update: None };
        self.history_serial += 1;
        let group = format!("{}:node:{}", identity.window_id, self.history_serial);
        if let Err(error) = self.queue_result(result, &group, cx) { self.error(error, cx); }
    }
    pub(super) fn node_controls(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.effective_mode() != ViewMode::Semantic || self.auxiliary_input || self.object.is_some() { return None; }
        let layout = self.layout.as_ref()?;
        let parsed = &self.host.parsed;
        let at = self.local_cursor();
        let locale = crate::ui::toolbar_i18n::ToolbarLocale::current(cx);
        let theme = cx.global::<Theme>().clone();
        let mut overlay = div().absolute().top_0().left_0().w_full().h(px(0.0));
        for item in &layout.items {
            let DisplayItem::TocLink { x, y, w, h, target, source } = item else { continue; };
            let target = target.clone();
            overlay = overlay.child(div().id(("node-link", *source)).absolute().left(px(*x)).top(px(*y)).w(px(*w)).h(px(*h))
                .rounded(px(4.0)).cursor_pointer().hover(|style| style.bg(theme.hover.opacity(0.4)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(ControlEvent::OpenLink(target.clone())))));
        }
        let references = parsed.events.iter().filter_map(|(event, range)| {
            if let pulldown_cmark::Event::FootnoteReference(label) = event { Some((range, label.as_ref())) } else { None }
        }).chain(parsed.html_cells().flat_map(|cell| &cell.runs).filter_map(|run| {
            if let Some(super::super::html_table::InlineAtom::Footnote(label)) = &run.atom { Some((&run.source, label.as_str())) } else { None }
        }));
        for (range, label) in references {
                    let preview = parsed.events.iter().find_map(|(event, range)| {
                        matches!(event, pulldown_cmark::Event::Start(pulldown_cmark::Tag::FootnoteDefinition(id)) if id.as_ref() == label)
                            .then(|| parsed.source[range.clone()].split_once("]:").map_or("", |(_, text)| text).trim().chars().take(360).collect::<String>())
                    }).unwrap_or_default();
                    for (i, (x, y, w, h)) in layout.source_rects_clipped(range.clone(), 0.0..layout.height).into_iter().enumerate() {
                        let target = format!("#fn-{}", label.replace('%', "%25"));
                        let owner = cx.entity().downgrade();
                        let identity = parsed.identity.clone();
                        let label = label.to_string();
                        let preview = preview.clone();
                        overlay = overlay.child(div().id(format!("footnote-{}-{i}", range.start)).absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h))
                            .cursor_pointer().tooltip(move |_, cx| {
                                let tooltip = cx.new(|_| crate::nomo_mark::footnote_preview::FootnotePreview { label: label.clone(), text: preview.clone(), request: Default::default() });
                                let _ = owner.update(cx, |_, cx| cx.emit(ControlEvent::FootnotePreview {
                                    identity: identity.clone(), label: label.clone(), tooltip: tooltip.downgrade(),
                                }));
                                tooltip.into()
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(ControlEvent::OpenLink(target.clone())))));
                    }
        }
        if self.host.presentation != Presentation::Editable || self.host.interaction.protected() { return Some(overlay.into_any_element()); }
        let zoom = cx.global::<Settings>().metrics().zoom;
        for item in &layout.items {
            let DisplayItem::BlockControls { x, y, w, source, kind: "diagram-toolbar", .. } = item else { continue; };
            let Some(node) = parsed.nodes.iter().find(|n| n.kind == "code" && n.source.contains(&source.start)) else { continue; };
            let range = node.source.clone();
            overlay = overlay.child(div().id(("diagram-toolbar", range.start)).absolute().left(px(*x)).top(px(*y)).w(px(*w))
                .h(px(32.0 * zoom)).flex().justify_end()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(div().id(("diagram-fullscreen", range.start)).size(px(32.0 * zoom)).flex_shrink_0()
                    .flex().items_center().justify_center().rounded(px(3.0 * zoom))
                    .hover(|s| s.bg(theme.hover)).cursor_pointer().tooltip(tooltip(locale.app_text("preview.enlarge")))
                    .child(gpui::svg().path("icons/maximize.svg").size(px(16.0 * zoom)).text_color(theme.muted))
                    .on_click(cx.listener(move |view, _, window, cx| view.open_diagram_viewer(range.clone(), window, cx)))));
        }
        for item in &layout.items {
            let DisplayItem::BlockControls { x, y, w, source, kind, .. } = item else { continue; };
            if matches!(*kind, "rule" | "diagram-toolbar") { continue; }
            let mut buttons = div().absolute().left(px(x + w - 62.0)).top(px(y + 8.0)).flex().gap(px(4.0));
            if *kind == "comment" && !source.contains(&at) {
                buttons = buttons.opacity(0.45).hover(|s| s.opacity(1.0));
            }
            for (action, label, glyph) in [(0, locale.app_text("editor.editBlock"), IconName::SquarePen), (1, locale.app_text("tree.delete"), IconName::Trash2)] {
                if *kind == "toc" && action == 0 { continue; }
                let identity = parsed.identity.clone(); let source = source.clone();
                let front_matter = *kind == "front-matter" && action == 1;
                let delete_key = (identity.revision, identity.view_generation);
                let confirming = front_matter && self.front_matter_delete == Some(delete_key);
                buttons = buttons.child(div().id(format!("block-{kind}-{action}-{}", source.start)).size(px(24.0))
                    .flex().items_center().justify_center().cursor_pointer().rounded(px(4.0)).hover(|s| s.bg(theme.hover))
                    .tooltip(tooltip(if confirming { locale.app_text("editor.confirmMetadataDelete") } else { label }))
                    .when(confirming, |button| button.bg(theme.selection))
                    .child(icon(glyph, 14.0, if confirming { theme.accent } else { theme.muted }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |v, _, window, cx| {
                        if v.host.parsed.identity != identity { v.error(ControlError::Stale, cx); return; }
                        if front_matter && v.front_matter_delete != Some(delete_key) { v.front_matter_delete = Some(delete_key); cx.notify(); return; }
                        v.front_matter_delete = None;
                        if action == 0 { v.begin_object(source.clone(), super::super::widgets::ObjectKind::Html, window, cx); }
                        else { v.replace_node(&identity, source.clone(), String::new(), cx); window.focus(&v.focus, cx); }
                    })));
            }
            overlay = overlay.child(buttons);
        }
        for item in &layout.items {
            let DisplayItem::CalloutHeader { x, y, size, button_offset, source, role, kind } = item else { continue; };
            let start = *source;
            let zoom = size / 16.0;
            let Some(quote) = parsed.nodes.iter().find(|n| n.kind == "quote" && n.source.start == start) else { continue; };
            let active = quote.source.start <= at && at <= quote.source.end;
            let open = self.block_menu_open && active;
            let body = layout.items.iter().find_map(|item| {
                let DisplayItem::Text { map, .. } = item else { return None; };
                map.iter().find(|segment| start < segment.source && segment.source <= quote.source.end).map(|segment| segment.source)
            }).unwrap_or(start);
            let color = role.resolve(&theme);
            overlay = overlay.child(div().id(("callout-type", start)).absolute().left(px(x + button_offset)).top(px(y - 4.0 * zoom))
                .size(px(24.0 * zoom)).flex().items_center().justify_center().rounded(px(4.0 * zoom))
                .text_size(px(12.0 * zoom)).text_color(color).opacity(if open { 1.0 } else { 0.6 })
                .when(open, |s| s.bg(color.opacity(0.12)))
                .cursor_pointer().hover(move |s| s.opacity(1.0).bg(color.opacity(0.1))).child("▾")
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |v, _, _, cx| { if !active { v.move_to(body, false, cx); } v.block_menu_open = !open; cx.notify(); })));
            if open {
                let line_end = parsed.source[start..].find('\n').map_or(parsed.source.len(), |n| start + n);
                if let Some(open) = parsed.source[start..line_end].find("[!") {
                    let from = start + open + 2;
                    if let Some(end) = parsed.source[from..line_end].find(']') {
                        let mut menu = div().id("callout-types").w(px(156.0 * zoom)).text_size(px(13.0 * zoom)).text_color(theme.fg)
                            .p(px(4.0 * zoom)).bg(theme.surface).border_1().border_color(theme.border).rounded(px(8.0 * zoom));
                        for (name, label, path, value) in [
                            ("NOTE", locale.text("callout_note"), IconName::Info.path(), pulldown_cmark::BlockQuoteKind::Note),
                            ("TIP", locale.text("callout_tip"), "icons/callout-tip.svg", pulldown_cmark::BlockQuoteKind::Tip),
                            ("IMPORTANT", locale.text("callout_important"), "icons/callout-important.svg", pulldown_cmark::BlockQuoteKind::Important),
                            ("WARNING", locale.text("callout_warning"), IconName::AlertTriangle.path(), pulldown_cmark::BlockQuoteKind::Warning),
                            ("CAUTION", locale.text("callout_caution"), "icons/callout-caution.svg", pulldown_cmark::BlockQuoteKind::Caution),
                        ] {
                            let identity = parsed.identity.clone();
                            menu = menu.child(div().id(name).flex().items_center().gap(px(8.0 * zoom)).px(px(10.0 * zoom)).py(px(6.0 * zoom)).rounded(px(4.0 * zoom))
                                .when(*kind == value, |s| s.bg(theme.accent.opacity(0.15)).font_weight(gpui::FontWeight::SEMIBOLD))
                                .cursor_pointer().hover(|s| s.bg(theme.selection)).child(gpui::svg().path(path).size(px(16.0 * zoom)).text_color(theme.fg)).child(label)
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |v, _, window, cx| { v.block_menu_open = false; v.replace_node(&identity, from..from + end, name.into(), cx); window.focus(&v.focus, cx); })));
                        }
                        overlay = overlay.child(block_popup("callout-types-open", x + 22.0 * zoom, y + 26.0 * zoom, menu, PopupPlacement::BelowLeft, 4, cx));
                    }
                }
            }
        }
        if let Some(block) = parsed.details.iter().filter(|b| b.source.start <= at && at < b.source.end).min_by_key(|b| b.source.len()) {
            let zoom = cx.global::<crate::settings::Settings>().metrics().zoom;
            if let Some((x, y, _)) = layout.caret_at(block.title(&parsed.source).start) {
                let right = layout.items.iter().filter_map(|item| match item {
                    DisplayItem::Rect { x: left, y: top, w, h, border: Some(_), .. } if *left <= x && x < left + w && *top <= y && y < top + h => Some(left + w),
                    _ => None,
                }).min_by(f32::total_cmp).unwrap_or_else(|| self.bounds.map_or(x + 28.0 * zoom, |bounds| f32::from(bounds.size.width)));
                let menu_x = (right - 28.0 * zoom).max(x);
                overlay = overlay.child(div().id("details-menu-button").absolute().left(px(menu_x)).top(px(y))
                    .size(px(22.0 * zoom)).flex().items_center().justify_center().text_color(theme.muted)
                    .cursor_pointer().tooltip(tooltip(locale.app_text("editor.detailsOptions"))).child("⋯")
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|v, _, _, cx| { v.block_menu_open = !v.block_menu_open; cx.notify(); })));
                if self.block_menu_open {
                    let mut menu = div().id("details-menu").w(px(170.0)).p(px(5.0)).bg(theme.surface).border_1().border_color(theme.border).rounded(px(5.0));
                    let opening_end = parsed.source[block.source.clone()].find('>').map(|p| block.source.start + p + 1)?;
                    for (i, (label, range, text)) in [
                        (if block.default_open { locale.app_text("editor.collapseDefault") } else { locale.context_text("detailsDefaultOpen") }, block.source.start..opening_end, if block.default_open { "<details>" } else { "<details open>" }.to_string()),
                        (locale.context_text("unwrapDetails"), block.source.clone(), block.unwrapped(&parsed.source)),
                        (locale.app_text("editor.deleteDetails"), block.source.clone(), String::new()),
                    ].into_iter().enumerate() {
                        let identity = parsed.identity.clone();
                        menu = menu.child(div().id(("details-option", i)).px(px(8.0)).py(px(5.0)).cursor_pointer().hover(|s| s.bg(theme.hover)).child(label)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |v, _: &ClickEvent, window, cx| { v.block_menu_open = false; v.replace_node(&identity, range.clone(), text.clone(), cx); window.focus(&v.focus, cx); })));
                    }
                    overlay = overlay.child(block_popup("details-menu-open", x, y + 20.0, menu, PopupPlacement::BelowLeft, 4, cx));
                }
            }
        }
        Some(overlay.into_any_element())
    }
}

#[test]
fn heading_indicator_preserves_wide_spacing_and_limits_motion_to_the_margin() {
    use crate::nomo_mark::line_numbers;
    let left = px(420.);
    for zoom in [0.8, 1., 1.6] {
        let gap = px(line_numbers::GAP * zoom);
        for gutter in [px(0.), px(line_numbers::width(10000, zoom))] {
            for shift in [0., 4., 6.] {
                let slide = px(shift * zoom);
                let width = px(12. * zoom);
                let body = left + gutter + px(100.);
                let (x, w) = heading_label_span(left, body, gutter, width, zoom, slide);
                assert_eq!(w, width);
                assert!((body - gutter - x - w - slide - px(14. * zoom)).abs() < px(0.001));
                for margin in [18., 24., 30., 32., 40.] {
                    let body = left + px(margin).max(gutter);
                    let (x, w) = heading_label_span(left, body, gutter, width, zoom, slide);
                    assert!(w >= px(9.) && w <= width);
                    assert!(x > left && x + w < body);
                    if gutter > px(0.) { assert!(x > body - gap); }
                }
            }
        }
    }
}

#[test]
fn heading_indicator_fits_narrow_panes_without_reflow() {
    struct Paper { view: Entity<NomoMark>, margin: f32 }
    impl Render for Paper {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(360.)).h_full().overflow_hidden().pl(px(self.margin)).child(self.view.clone())
        }
    }

    let mut app = gpui::TestAppContext::single();
    let text = "# hallo\n\n## A longer heading that wraps in a small window\n\nBody";
    let view = app.update(|cx| {
        cx.set_global(Settings::default());
        cx.set_global(Theme::light());
        cx.set_global(ImageStore::default());
        cx.set_global(EmbedStore::default());
        cx.set_global(crate::ui::motion::MotionPreference { reduced: true });
        let host = WindowHostAdapter::new(DocumentWindow {
            document_id: "heading".into(), revision: 0, from_byte: 0, to_byte: text.len() as u64,
            text: text.into(), inline_templates: vec![],
        }, "test", 0, WindowContext::Complete).unwrap();
        cx.new(|cx| NomoMark::new(host, cx))
    });
    let (paper, cx) = app.add_window_view(|window, cx| {
        window.focus(&view.focus_handle(cx), cx);
        Paper { view: view.clone(), margin: 32. }
    });
    for (margin, zoom, numbered) in [(32., 1., false), (18., 1.6, false), (32., 1., true), (18., 1.6, true)] {
        paper.update(cx, |paper, cx| {
            cx.global_mut::<Settings>().zoom = zoom;
            let gutter = if numbered { crate::nomo_mark::line_numbers::width(100, zoom) } else { 0. };
            paper.margin = f32::max(margin, gutter);
            view.update(cx, |v, cx| {
                v.line_origin.gutter = gutter;
                v.line_origin.first = u64::from(numbered);
                cx.notify();
            });
            cx.notify();
        });
        let mut body = None;
        for (at, level) in [(text.len(), None), (2, Some(1)), (text.find("longer").unwrap(), Some(2))] {
            view.update(cx, |v, cx| {
                v.host.selection = DocumentSelection::caret(at as u64);
                cx.notify();
            });
            cx.run_until_parked();
            cx.update(|_, cx| {
                let v = view.read(cx);
                let bounds = v.content_bounds().unwrap();
                assert_eq!(v.heading_indicator.anchor.map(|a| a.level), level, "margin={margin}, zoom={zoom}, numbered={numbered}");
                let lines = v.layout.as_ref().unwrap().items.iter().filter_map(|item| match item {
                    DisplayItem::Text { x, y, layout, .. } => Some((*x, *y, layout.lines.iter().map(|l| l.end).collect::<Vec<_>>())),
                    _ => None,
                }).collect::<Vec<_>>();
                assert!(!lines.is_empty());
                let geometry = (bounds, lines);
                assert_eq!(body.get_or_insert_with(|| geometry.clone()), &geometry);
                let painted = v.heading_indicator.painted.get();
                assert_eq!(painted.is_some(), level.is_some());
                if let Some(label) = painted {
                    assert!(label.left() > px(0.) && label.right() < bounds.left());
                    if numbered { assert!(label.left() > bounds.left() - px(crate::nomo_mark::line_numbers::GAP * zoom)); }
                    let hover = Bounds::new(point(bounds.left() - px(8. * zoom), label.top()), size(px(2. * zoom), px(16. * zoom)));
                    let marker = v.gutter_hover_marker(hover);
                    assert!(!marker.intersects(&label) && marker.right() < bounds.left());
                }
            });
        }
    }
}
