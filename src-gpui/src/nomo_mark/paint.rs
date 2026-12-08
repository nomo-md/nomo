//! 与窗口无关的显示列表绘制，资源由宿主已有的共享 Store 提供。
use crate::embeds::EmbedStore;
use crate::images::ImageStore;
use crate::layout::paint_box;
use crate::markdown::render::{BlockLayout, DisplayItem, Paint};
use crate::theme::Theme;
use crate::ui::components::IconName;
use gpui::{
    App, Bounds, Corners, Hsla, Pixels, Point, TransformationMatrix, Window, point, px, size,
};
use std::{borrow::Cow, cmp::Reverse, ops::Range};

struct LinkSpan<'a> { source: Range<usize>, target: Cow<'a, str> }

/// 静态降级仍保留图片尺寸，提示叠在图内，不让资源状态变化挤动正文。
pub(super) fn paint_image_notice(store: &ImageStore, path: &std::path::Path, bounds: Bounds<Pixels>, theme: &Theme, window: &mut Window, cx: &App) {
    let Some(key) = store.notice_key(path) else { return; };
    paint_resource_notice(crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_text(key), bounds, theme, window);
}

fn paint_resource_notice(message: &str, bounds: Bounds<Pixels>, theme: &Theme, window: &mut Window) {
    let width = f32::from(bounds.size.width) - 12.0;
    if width < 24.0 || bounds.size.height < px(18.0) { return; }
    let spec = crate::layout::ParaSpec::plain(message.into(), crate::layout::InlineStyle { color: crate::layout::ColorRole::Muted, ..Default::default() },
        crate::theme::Family::Text, 11.0, 15.0, crate::layout::Wrap::Greedy);
    let label = crate::layout::layout_text(&spec, width, window);
    let height = px(label.height() + 8.0).min(bounds.size.height);
    let badge = Bounds::new(point(bounds.left(), bounds.bottom() - height), size(bounds.size.width, height));
    window.with_content_mask(Some(gpui::ContentMask { bounds: badge }), |window| {
        paint_box(badge, theme.surface.opacity(0.94), 4.0, None, window);
        label.paint(badge.origin + point(px(6.0), px(4.0)), 0.0..f32::from(height), theme, window);
    });
}

fn footnote_target(id: &str) -> String { format!("#fn-{}", id.replace('%', "%25")) }

fn link_spans(parsed: &super::parse::ParsedWindow) -> Vec<LinkSpan<'_>> {
    use super::html_table::InlineAtom;
    use pulldown_cmark::{Event, Tag, TagEnd};
    let mut links = Vec::new();
    let mut table = false;
    for (event, range) in &parsed.events {
        let (source, target) = match event {
            Event::Start(Tag::Table(_)) => { table = true; continue; }
            Event::End(TagEnd::Table) => { table = false; continue; }
            Event::Start(Tag::Link { dest_url, .. }) => (range.clone(), Cow::Borrowed(dest_url.as_ref())),
            Event::FootnoteReference(id) => (range.clone(), Cow::Owned(footnote_target(id))),
            Event::InlineHtml(tag) if table && tag.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("<sup")) => {
                let Some(run) = super::html_table::atom_at(&parsed.source, range.start) else { continue; };
                let Some(InlineAtom::Footnote(id)) = run.atom else { continue; };
                (run.source, Cow::Owned(footnote_target(&id)))
            }
            _ => continue,
        };
        links.push(LinkSpan { source, target });
    }
    for span in parsed.inline.iter().filter(|span| span.format == super::parse::InlineFormat::Link) {
        if let Some(href) = super::nomo_syntax::html_tag(&parsed.source, span.open.start).and_then(|mut tag| tag.attrs.remove("href")) {
            links.push(LinkSpan { source: span.range(), target: Cow::Owned(html_escape::decode_html_entities(&href).into_owned()) });
        }
    }
    for run in parsed.html_cells().flat_map(|cell| &cell.runs) {
        let target = if let Some(url) = &run.link { Cow::Borrowed(url.as_str()) }
            else if let Some(InlineAtom::Footnote(id)) = &run.atom { Cow::Owned(footnote_target(id)) }
            else { continue; };
        links.push(LinkSpan { source: run.source.clone(), target });
    }
    links.sort_by_key(|link| (link.source.start, Reverse(link.source.end)));
    // 外层链接覆盖标签内的对象；相邻链接保留各自的目标。后续按源码区间二分定位。
    let mut end = 0;
    links.retain_mut(|link| {
        if parsed.context.reference_pending(&link.source) { return false; }
        link.source.start = link.source.start.max(end);
        if link.source.is_empty() { return false; }
        end = link.source.end;
        true
    });
    links
}

/// 绘制手形和 Ctrl 点击共用同一批可见矩形。行尾空白只参与文字光标定位。
pub(super) fn visit_links(
    parsed: &super::parse::ParsedWindow, layout: &BlockLayout, origin: Point<Pixels>, clip: Bounds<Pixels>,
    mut visit: impl FnMut(Bounds<Pixels>, &str),
) {
    let links = link_spans(parsed);
    if !links.is_empty() { visit_link_rects(layout, origin, clip, &links, &mut visit); }
}

fn visit_link_rects(
    layout: &BlockLayout, origin: Point<Pixels>, clip: Bounds<Pixels>, links: &[LinkSpan<'_>],
    visit: &mut impl FnMut(Bounds<Pixels>, &str),
) {
    for item in &layout.items {
        match item {
            DisplayItem::Horizontal { x, y, w, h, offset, layout, .. } => {
                let viewport = Bounds::new(origin + point(px(*x), px(*y)), size(px(*w), px((*h - 8.0).max(0.0)))).intersect(&clip);
                if !viewport.is_empty() { visit_link_rects(layout, origin + point(px(*x - offset.get()), px(*y)), viewport, links, visit); }
            }
            DisplayItem::Image { x, y, w, h, source, .. } => {
                if let Some(link) = links.get(links.partition_point(|link| link.source.end <= source.start)).filter(|link| link.source.start < source.end) {
                    let rect = Bounds::new(origin + point(px(*x), px(*y)), size(px(*w), px(*h))).intersect(&clip);
                    if !rect.is_empty() { visit(rect, &link.target); }
                }
            }
            DisplayItem::Text { x, y, layout, map } if !map.is_empty() => {
                let text_origin = origin + point(px(*x), px(*y));
                let bounds = Bounds::new(text_origin, size(px(layout.max_hit_width()), px(layout.height()))).intersect(&clip);
                if bounds.is_empty() { continue; }
                let rows = ((f32::from(bounds.top() - text_origin.y) / layout.line_height).floor() as usize)
                    ..((f32::from(bounds.bottom() - text_origin.y) / layout.line_height).ceil() as usize);
                for seg in map {
                    if seg.text.is_empty() { continue; }
                    let start = links.partition_point(|link| link.source.end <= seg.source);
                    for link in links[start..].iter().take_while(|link| link.source.start < seg.source_end) {
                        let display = if seg.exact {
                            seg.text.start + link.source.start.saturating_sub(seg.source)..seg.text.start + (link.source.end.min(seg.source_end) - seg.source)
                        } else { seg.text.clone() };
                        for (row, left, right) in layout.range_rects_in(display, rows.clone()) {
                            let rect = Bounds::new(text_origin + point(px(left), px(row as f32 * layout.line_height)),
                                size(px(right - left), px(layout.line_height))).intersect(&bounds);
                            if !rect.is_empty() { visit(rect, &link.target); }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// 指针命中与正文共用同一帧几何；只注册可见区域，不触发鼠标移动时的重排。
pub(super) fn prepaint_cursors(
    layout: &BlockLayout, origin: Point<Pixels>, clip: Bounds<Pixels>, window: &mut Window,
    cursors: &mut Vec<(gpui::Hitbox, gpui::CursorStyle)>, scrollbar_cursor: gpui::CursorStyle,
) {
    use gpui::CursorStyle::{Arrow, IBeam, PointingHand};
    for item in &layout.items {
        let (x, y, w, h, cursor) = match item {
            DisplayItem::Text { x, y, layout, map } if !map.is_empty() =>
                (*x, *y, layout.max_hit_width().max(4.0), layout.height(), IBeam),
            DisplayItem::TableCell { x, y, w, h, .. } | DisplayItem::ImplicitTableCell { x, y, w, h, .. } => (*x, *y, *w, *h, IBeam),
            DisplayItem::Checkbox { x, y, size, .. } | DisplayItem::Disclosure { x, y, size, .. }
                | DisplayItem::CopyButton { x, y, size, .. } => (*x, *y, *size, *size, PointingHand),
            DisplayItem::TocLink { x, y, w, h, .. } => (*x, *y, *w, *h, PointingHand),
            DisplayItem::BlockControls { x, y, w, h, kind, .. } =>
                (*x, *y, *w, *h, if matches!(*kind, "rule" | "toc" | "diagram-toolbar") { Arrow } else { PointingHand }),
            DisplayItem::CodeBody { x, y, w, h, body, .. } => {
                let (width, height) = body.viewport(*w, *h);
                for (sx, sy, sw, sh) in [
                    (*x + body.gutter + width, *y, *w - body.gutter - width, *h),
                    (*x + body.gutter, *y + height, width, *h - height),
                ] {
                    let track = Bounds::new(origin + point(px(sx), px(sy)), size(px(sw), px(sh))).intersect(&clip);
                    if !track.is_empty() { cursors.push((window.insert_hitbox(track, gpui::HitboxBehavior::Normal), scrollbar_cursor)); }
                }
                (*x + body.gutter, *y, width, height, IBeam)
            }
            DisplayItem::Horizontal { x, y, w, h, offset, layout, .. } => {
                let viewport = Bounds::new(origin + point(px(*x), px(*y)), size(px(*w), px((*h - 8.0).max(0.0)))).intersect(&clip);
                if viewport.size.width > px(0.0) && viewport.size.height > px(0.0) {
                    prepaint_cursors(layout, origin + point(px(*x - offset.get()), px(*y)), viewport, window, cursors, scrollbar_cursor);
                }
                let track = Bounds::new(origin + point(px(*x), px(*y + h - 8.0)), size(px(*w), px(8.0))).intersect(&clip);
                if !track.is_empty() { cursors.push((window.insert_hitbox(track, gpui::HitboxBehavior::Normal), scrollbar_cursor)); }
                continue;
            }
            _ => continue,
        };
        let bounds = Bounds::new(origin + point(px(x), px(y)), size(px(w), px(h))).intersect(&clip);
        if bounds.size.width > px(0.0) && bounds.size.height > px(0.0) {
            cursors.push((window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal), cursor));
        }
    }
}

pub(super) fn paint_block(
    layout: &BlockLayout,
    bounds: Bounds<Pixels>,
    clip: Range<f32>,
    selection: Option<Range<usize>>,
    cell_selections: &[Range<usize>],
    hit: Option<Range<u64>>,
    search: Option<&super::view::search_highlights::VisibleMatches>,
    base: u64,
    theme: &Theme,
    store: &ImageStore,
    window: &mut Window,
    cx: &App,
) {
    let origin = bounds.origin;
    // 选区叠在块与行内底色上，字形随后绘制。
    paint_layer(layout, origin, clip.clone(), true, theme, store, window, cx);
    let hit_rects = hit.map_or_else(Vec::new, |range| layout.source_ranges_rects(&[range], base, clip.clone()));
    // 行内格式可将同一视觉行的命中拆成多个矩形；底色只画一次。
    let mut previous_row = None;
    for &(_, y, _, h) in &hit_rects {
        if previous_row != Some((y, h)) {
            paint_box(Bounds::new(origin + point(px(0.), px(y)), size(bounds.size.width, px(h))), theme.accent.opacity(0.09), 0.0, None, window);
            previous_row = Some((y, h));
        }
    }
    if let Some(marks) = search {
        for (x, y, w, h) in layout.source_ranges_rects(&marks.ranges, base, clip.clone()) {
            paint_box(Bounds::new(origin + point(px(x), px(y)), size(px(w), px(h))), theme.callout_warning.opacity(0.28), 2.0, None, window);
        }
    }
    if let Some(selection) = selection {
        for (x, y, w, h) in layout.source_rects_clipped(selection, clip.clone()) {
            paint_box(Bounds::new(origin + point(px(x), px(y)), size(px(w), px(h))), theme.selection, 0.0, None, window);
        }
    }
    for (x, y, w, h) in layout.selected_cell_rects(cell_selections) {
        if y + h < clip.start || y > clip.end { continue; }
        paint_box(Bounds::new(origin + point(px(x), px(y)), size(px(w), px(h))), theme.selection, 0.0, None, window);
    }
    for (x, y, w, h) in hit_rects {
        paint_box(Bounds::new(origin + point(px(x), px(y)), size(px(w), px(h))), theme.accent.opacity(0.20), 2.0, Some((theme.accent_strong, 1.0)), window);
    }
    paint_layer(layout, origin, clip, false, theme, store, window, cx);
}

fn paint_layer(
    layout: &BlockLayout,
    origin: Point<Pixels>,
    clip: Range<f32>,
    background: bool,
    theme: &Theme,
    store: &ImageStore,
    window: &mut Window,
    cx: &App,
) {
    let embeds = cx.global::<EmbedStore>();
    let resolve = |paint: Paint| -> Hsla {
        match paint {
            Paint::Border => theme.border,
            Paint::SubtleBorder => theme.border.opacity(0.55),
            Paint::CodeBg | Paint::CodeSlice { .. } => theme.code_bg,
            Paint::TocCard => theme.surface,
            Paint::CodeBorder => theme.code_border,
            Paint::QuoteBorder => theme.quote_border,
            Paint::TableBorder => theme.table_border,
            Paint::TableHeader => theme.table_header_bg,
            Paint::Surface => theme.surface,
            Paint::Role(role) => role.resolve(theme),
            Paint::CalloutBorder(role) => match role {
                crate::layout::ColorRole::Note => theme.callout_note,
                crate::layout::ColorRole::Tip => theme.callout_tip,
                crate::layout::ColorRole::Important => theme.callout_important,
                crate::layout::ColorRole::Warning => theme.callout_warning,
                crate::layout::ColorRole::Caution => theme.callout_caution,
                _ => role.resolve(theme),
            },
        }
    };
    for item in &layout.items {
        if !matches!(item, DisplayItem::Text { .. } | DisplayItem::Horizontal { .. } | DisplayItem::CodeBody { .. })
            && matches!(item, DisplayItem::Rect { .. } | DisplayItem::Image { path: None, .. }) != background { continue; }
        match item {
            DisplayItem::CalloutHeader { x, y, size: side, kind, role, .. } => {
                let path = match kind {
                    pulldown_cmark::BlockQuoteKind::Note => IconName::Info.path(),
                    pulldown_cmark::BlockQuoteKind::Tip => "icons/callout-tip.svg",
                    pulldown_cmark::BlockQuoteKind::Important => "icons/callout-important.svg",
                    pulldown_cmark::BlockQuoteKind::Warning => IconName::AlertTriangle.path(),
                    pulldown_cmark::BlockQuoteKind::Caution => "icons/callout-caution.svg",
                };
                let _ = window.paint_svg(Bounds::new(origin + point(px(*x), px(*y)), size(px(*side), px(*side))),
                    path.into(), None, TransformationMatrix::unit(), role.resolve(theme), cx);
            }
            DisplayItem::CodeHeader { .. } | DisplayItem::CodeLanguage { .. } | DisplayItem::TableCell { .. } | DisplayItem::ImplicitTableCell { .. } | DisplayItem::BlockControls { .. } | DisplayItem::TocLink { .. } => {}
            DisplayItem::CodeBody { x, y, w, h, body, .. } => {
                if y+h < clip.start || *y > clip.end { continue; }
                let (width, height) = body.viewport(*w, *h);
                let (dx, dy) = body.offset.get();
                let local_clip = (clip.start-y+dy).max(dy)..(clip.end-y+dy).min(dy+height);
                let left = origin + point(px(*x), px(*y));
                if body.gutter > 0.0 {
                    window.with_content_mask(Some(gpui::ContentMask { bounds: Bounds::new(left, size(px(body.gutter), px(height))) }), |window| {
                        paint_layer(&body.numbers, left-point(px(0.0), px(dy)), local_clip.clone(), background, theme, store, window, cx);
                    });
                }
                let content = left + point(px(body.gutter), px(0.0));
                window.with_content_mask(Some(gpui::ContentMask { bounds: Bounds::new(content, size(px(width), px(height))) }), |window| {
                    paint_layer(&body.code, content-point(px(dx), px(dy)), local_clip, background, theme, store, window, cx);
                });
                if background {
                    let inset = body.scrollbar*0.25;
                    if body.horizontal_track && body.content_width > width {
                        let ratio = width/body.content_width;
                        paint_box(Bounds::new(content+point(px(dx*ratio+inset), px(height+inset)), size(px((width*ratio-2.0*inset).max(2.0)), px(body.scrollbar-2.0*inset))), theme.scrollbar, inset, None, window);
                    }
                    if body.vertical_track && body.code.height > height {
                        let ratio = height/body.code.height;
                        paint_box(Bounds::new(content+point(px(width+inset), px(dy*ratio+inset)), size(px(body.scrollbar-2.0*inset), px((height*ratio-2.0*inset).max(2.0)))), theme.scrollbar, inset, None, window);
                    }
                }
            }
            DisplayItem::Horizontal {
                x,
                y,
                w,
                h,
                content_width,
                offset,
                layout,
                ..
            } => {
                if y + h < clip.start || *y > clip.end {
                    continue;
                }
                let viewport =
                    Bounds::new(origin + point(px(*x), px(*y)), size(px(*w), px(*h - 8.0)));
                window.with_content_mask(Some(gpui::ContentMask { bounds: viewport }), |window| {
                    paint_layer(
                        layout,
                        origin + point(px(x - offset.get()), px(*y)),
                        (clip.start - y)..(clip.end - y).min(*h - 8.0),
                        background,
                        theme,
                        store,
                        window,
                        cx,
                    )
                });
                if !background { continue; }
                let bar = Bounds::new(
                    origin + point(px(*x), px(y + h - 6.0)),
                    size(px(*w), px(5.0)),
                );
                paint_box(bar, theme.code_bg, 2.0, None, window);
                let ratio = w / content_width;
                paint_box(
                    Bounds::new(
                        bar.origin + point(px(offset.get() * ratio), px(0.0)),
                        size(px(w * ratio), px(5.0)),
                    ),
                    theme.border,
                    2.0,
                    None,
                    window,
                );
            }
            DisplayItem::Disclosure {
                x,
                y,
                size: side,
                open,
                ..
            } => {
                let bounds =
                    Bounds::new(origin + point(px(*x), px(*y)), size(px(*side), px(*side)));
                let icon = if *open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                };
                let _ = window.paint_svg(
                    bounds,
                    icon.path().into(),
                    None,
                    TransformationMatrix::unit(),
                    theme.muted,
                    cx,
                );
            }
            DisplayItem::Rect {
                x,
                y,
                w,
                h,
                paint,
                radius,
                border,
            } => {
                if y + h < clip.start || *y > clip.end {
                    continue;
                }
                let bounds = Bounds::new(origin + point(px(*x), px(*y)), size(px(*w), px(*h)));
                if let Paint::CodeSlice { first, last } = *paint {
                    let top = px(if first { *radius } else { 0.0 });
                    let bottom = px(if last { *radius } else { 0.0 });
                    window.paint_quad(gpui::fill(bounds, theme.code_bg)
                        .corner_radii(Corners { top_left: top, top_right: top, bottom_left: bottom, bottom_right: bottom })
                        .border_color(theme.code_border)
                        .border_widths(gpui::Edges { top: px(if first { 1.0 } else { 0.0 }), bottom: px(if last { 1.0 } else { 0.0 }), left: px(1.0), right: px(1.0) }));
                    continue;
                }
                if *paint == Paint::TocCard {
                    window.paint_drop_shadows(bounds, Corners::all(px(*radius)), &[gpui::BoxShadow {
                        inset: false, color: theme.workspace_shadow_near, offset: point(px(0.0), px(2.0)),
                        blur_radius: px(8.0), spread_radius: px(0.0),
                    }]);
                }
                paint_box(
                    bounds,
                    resolve(*paint),
                    *radius,
                    border.map(|border| (resolve(border), 1.0)),
                    window,
                );
            }
            DisplayItem::Text { x, y, layout, .. } => {
                if y + layout.height() < clip.start || *y > clip.end {
                    continue;
                }
                let text_origin = origin + point(px(*x), px(*y));
                let text_clip = (clip.start - y)..(clip.end - y);
                if background {
                    layout.paint_backgrounds(text_origin, text_clip, theme, window);
                    continue;
                }
                layout.paint_foreground(text_origin, text_clip.clone(), theme, window);
                // 行内公式位图按基线贴到占位位置。
                for (key, ox, oy, w, h) in layout.object_rects_clipped(text_clip) {
                    let image = match key {
                        crate::layout::InlineAsset::MathInput => {
                            let bounds = Bounds::new(origin + point(px(x + ox), px(y + oy)), size(px(w), px(h)));
                            paint_box(bounds, theme.surface, 4.0, Some((theme.accent, 1.0)), window);
                            None
                        }
                        crate::layout::InlineAsset::Embed(key) => {
                            let bounds = Bounds::new(origin + point(px(x + ox), px(y + oy)), size(px(w), px(h)));
                            if bounds.intersect(&window.content_mask().bounds).is_empty() { continue; }
                            let image = embeds.visible_image(*key, cx);
                            if image.is_none() {
                                paint_box(bounds, theme.code_bg, 4.0, None, window);
                                paint_resource_notice(crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_text(embeds.notice_key(*key)), bounds, theme, window);
                            }
                            image
                        },
                        crate::layout::InlineAsset::Image(path) => store.image(path),
                        crate::layout::InlineAsset::Comment { .. } => {
                            let bounds = Bounds::new(origin + point(px(x + ox), px(y + oy)), size(px(w), px(h)));
                            crate::nomo_mark::comments::paint(key, bounds, theme, window);
                            None
                        }
                    };
                    if let Some(image) = image {
                        let bounds =
                            Bounds::new(origin + point(px(x + ox), px(y + oy)), size(px(w), px(h)));
                        let mask = window.content_mask().bounds;
                        if bounds.right() <= mask.left() || bounds.left() >= mask.right() { continue; }
                        let image = if let crate::layout::InlineAsset::Image(path) = key { store.frame_image(path, window, cx).unwrap_or(image) } else { image };
                        let _ = window.paint_image(bounds, bounds, Corners::default(), image, 0, false);
                        if let crate::layout::InlineAsset::Image(path) = key { paint_image_notice(store, path, bounds, theme, window, cx); }
                    }
                }
            }
            DisplayItem::Embed {
                x, y, w, h, key, ..
            } => {
                if y + h < clip.start || *y > clip.end {
                    continue;
                }
                let bounds = Bounds::new(origin + point(px(*x), px(*y)), size(px(*w), px(*h)));
                if bounds.intersect(&window.content_mask().bounds).is_empty() { continue; }
                match embeds.visible_image(*key, cx) {
                    Some(image) => {
                        let _ = window.paint_image(bounds, bounds, Corners::default(), image, 0, false);
                    }
                    None => {
                        paint_box(bounds, theme.code_bg, 6.0, None, window);
                        let visible = bounds.intersect(&window.content_mask().bounds);
                        if !visible.is_empty() { paint_resource_notice(crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_text(embeds.notice_key(*key)), visible, theme, window); }
                    },
                }
            }
            DisplayItem::Image {
                x, y, w, h, path, ..
            } => {
                if y + h < clip.start || *y > clip.end {
                    continue;
                }
                let bounds = Bounds::new(origin + point(px(*x), px(*y)), size(px(*w), px(*h)));
                let Some(path) = path else {
                    paint_box(bounds, theme.code_bg, 8.0, Some((theme.code_border, 1.0)), window);
                    continue;
                };
                match store.image(path) {
                    Some(image) => {
                        let mask = window.content_mask().bounds;
                        if bounds.right() <= mask.left() || bounds.left() >= mask.right() { continue; }
                        let image = store.frame_image(path, window, cx).unwrap_or(image);
                        let _ = window.paint_image(bounds, bounds, Corners::all(px(6.0)), image, 0, false);
                        paint_image_notice(store, path, bounds, theme, window, cx);
                    }
                    None => paint_box(bounds, theme.code_bg, 6.0, None, window),
                }
            }
            DisplayItem::CopyButton {
                x, y, size: side, ..
            } => {
                if y + side < clip.start || *y > clip.end {
                    continue;
                }
                let inset = side * 0.2;
                let bounds = Bounds::new(
                    origin + point(px(x + inset), px(y + inset)),
                    size(px(side - inset * 2.0), px(side - inset * 2.0)),
                );
                let _ = window.paint_svg(
                    bounds,
                    IconName::Copy.path().into(),
                    None,
                    TransformationMatrix::unit(),
                    theme.muted,
                    cx,
                );
            }
            DisplayItem::Checkbox {
                x,
                y,
                size: side,
                checked,
                ..
            } => {
                let bounds =
                    Bounds::new(origin + point(px(*x), px(*y)), size(px(*side), px(*side)));
                if *checked {
                    // 勾号由块布局中紧随其后的文字项绘制。
                    paint_box(bounds, theme.accent, 4.0, None, window);
                } else {
                    paint_box(bounds, theme.surface, 4.0, Some((theme.muted, 1.4)), window);
                }
            }
        }
    }
}
