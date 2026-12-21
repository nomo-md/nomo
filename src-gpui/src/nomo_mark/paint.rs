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
            if super::html_table::safe_target(&href, false) {
                links.push(LinkSpan { source: span.range(), target: Cow::Owned(href) });
            }
        }
    }
    for run in parsed.html_cells().flat_map(|cell| &cell.runs) {
        let target = if let Some(url) = &run.link { Cow::Borrowed(url.as_ref()) }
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

pub(super) fn visit_inline_html_image_links(
    parsed: &super::parse::ParsedWindow, layout: &BlockLayout, origin: Point<Pixels>, clip: Bounds<Pixels>,
    mut visit: impl FnMut(Bounds<Pixels>, &str),
) {
    let links = link_spans(parsed);
    if links.is_empty() { return; }

    // 直接点击仅使用已绘制的图片矩形，文字和加载占位仍走既有链接交互。
    let _ = layout.find_visible_image(origin, clip, &mut |source, bounds| {
        if parsed.source.get(source.clone()).and_then(|raw| raw.get(..4)).is_some_and(|tag| tag.eq_ignore_ascii_case("<img"))
            && let Some(link) = links.get(links.partition_point(|link| link.source.end <= source.start))
                .filter(|link| link.source.start <= source.start && source.end <= link.source.end)
        {
            visit(bounds, &link.target);
        }
        false
    });
}

#[cfg(test)]
mod link_tests {
    use super::*;
    use crate::{layout::{InlineAsset, InlineObject, TextLayout}, markdown::render::MapSeg};

    #[test]
    fn readme_atomgit_badge_hit_opens_the_outer_link() {
        let badge = super::super::html_table::README_ATOMGIT_BADGE;
        check_badge_link(badge, "https://atomgit.com/nomo-md/nomo/star/new_badge.svg", 125.0 * 32.0 / 54.0, 32.0);
    }

    #[test]
    fn readme_atomgit_badge_inside_html_paragraph_opens_the_outer_link() {
        // README.md@53e8d84 的首屏徽章使用 HTML 段落。
        let badge = r#"<p align="center">
  <a href="https://github.com/nomo-md/nomo/releases"><img src="https://img.shields.io/github/v/release/nomo-md/nomo?style=flat-square&amp;label=release&amp;color=ea7233" alt="已发布版本"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-68707a?style=flat-square" alt="Windows、macOS 与 Linux">
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--or--later-2f7d6f?style=flat-square" alt="AGPL-3.0-or-later 许可证"></a>
  <a href="https://nomo-md.pages.dev/community/#qq"><img src="https://img.shields.io/badge/QQ%20%E7%BE%A4-144095237-1685d1?style=flat-square" alt="加入 QQ 群 144095237"></a>
  <a href="https://nomo-md.pages.dev/community/#discord"><img src="https://img.shields.io/badge/Discord-5865F2?style=flat-square" alt="加入 Discord"></a>
  <a href="https://atomgit.com/nomo-md/nomo"><img src="https://atomgit.com/nomo-md/nomo/star/badge.svg" alt="在 AtomGit 上为 Nomo 加星"></a>
</p>"#;
        let url = "https://atomgit.com/nomo-md/nomo/star/badge.svg";
        let parsed = super::super::parse::fixture(badge);
        assert!(parsed.html_cells().flat_map(|cell| &cell.runs).any(|run| {
            matches!(&run.atom, Some(super::super::html_table::InlineAtom::Image { src, .. }) if src == url)
        }));
        check_badge_link(badge, url, 68.0, 20.0);
    }

    fn check_badge_link(source: &str, image_url: &str, width: f32, height: f32) {
        let parsed = super::super::parse::fixture(source);
        let url_start = source.find(image_url).unwrap();
        let start = source[..url_start].rfind("<img ").unwrap();
        let end = url_start + source[url_start..].find("</a>").unwrap();
        let text = TextLayout::inline_object_fixture(InlineObject {
            at: 0, width, width_percent: None, ascent: height, descent: 0.0,
            key: InlineAsset::Image(image_url.into()),
        });
        let layout = BlockLayout { height: text.height(), items: vec![DisplayItem::Text {
            x: 0.0, y: 0.0,
            map: vec![MapSeg { text: 0..text.text.len(), source: start, source_end: end, exact: false }],
            layout: std::rc::Rc::new(text),
        }] };
        let origin = point(px(10.0), px(20.0));
        let clip = Bounds::new(origin, size(px(200.0), px(100.0)));
        let mut hits = Vec::new();
        visit_inline_html_image_links(&parsed, &layout, origin, clip, |bounds, url| hits.push((bounds, url.to_owned())));
        let [(bounds, url)] = hits.as_slice() else { panic!("expected one clickable badge") };
        assert!(bounds.contains(&(origin + point(px(width / 2.0), px(height / 2.0)))));
        assert!(!bounds.contains(&(origin + point(px(width / 2.0), px(height + 1.0)))));
        assert!(!bounds.contains(&(origin + point(px(width + 1.0), px(height / 2.0)))));
        let target = super::super::link_target::resolve(url, None).unwrap();
        assert!(matches!(target, super::super::link_target::LinkTarget::External(url) if url == "https://atomgit.com/nomo-md/nomo"));
    }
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

/// 普通范围已合并且有序。活动与悬停可能互相覆盖，也可能只覆盖一条普通线的中间。
/// 每段只画一次，避免两套虚线的间隙互相填平。已解决的批注被选中时也可单独强调。
fn review_strokes<'a>(ranges: &'a [Range<u64>], mut strong: Vec<Range<u64>>)
    -> (Cow<'a, [Range<u64>]>, Vec<Range<u64>>)
{
    if strong.is_empty() { return (Cow::Borrowed(ranges), strong); }
    strong.sort_unstable_by_key(|r| r.start);
    strong.dedup_by(|next, prev| {
        if next.start > prev.end { return false; }
        prev.end = prev.end.max(next.end);
        true
    });
    let mut normal = Vec::with_capacity(ranges.len() + strong.len());
    for r in ranges {
        let mut start = r.start;
        for s in &strong {
            if s.start >= r.end { break; }
            if s.end <= start { continue; }
            if start < s.start { normal.push(start..s.start); }
            start = s.end;
        }
        if start < r.end { normal.push(start..r.end); }
    }
    (Cow::Owned(normal), strong)
}

fn review_weights(zoom: f32, scale: f32) -> (Pixels, Pixels) {
    // 按物理像素对齐，避免 1× 屏上两种线宽被舍入成同一粗细。
    let strong = (2.0 * zoom * scale).round().max(2.0);
    let normal = (1.5 * zoom * scale).round().clamp(1.0, strong - 1.0);
    (px(normal / scale), px(strong / scale))
}

#[cfg(test)]
mod review_tests {
    use super::*;

    #[test]
    fn review_strokes_leave_idle_ranges_borrowed() {
        let ranges = [2..6, 12..22];
        let (normal, strong) = review_strokes(&ranges, Vec::new());
        assert!(matches!(normal, Cow::Borrowed(_)));
        assert_eq!(normal.as_ref(), ranges);
        assert!(strong.is_empty());
    }

    #[test]
    fn review_strokes_cover_overlap_only_once_and_keep_resolved_focus() {
        let ranges = [2..12, 16..21];
        let (normal, strong) = review_strokes(&ranges, vec![8..18, 4..10]);
        assert_eq!(normal.as_ref(), [2..4, 18..21]);
        assert_eq!(strong, vec![4..18]);
        let (normal, strong) = review_strokes(&ranges, vec![26..30, 5..8]);
        assert_eq!(normal.as_ref(), [2..5, 8..12, 16..21]);
        assert_eq!(strong, vec![5..8, 26..30]);
    }

    #[test]
    fn review_dashes_stay_visible_and_distinct_at_screen_scales() {
        for scale in [1., 1.25, 1.5, 2.] {
            for zoom in [0.5, 0.9, 1., 1.5, 2.] {
                let (thin, thick) = review_weights(zoom, scale);
                assert!(thin * scale >= px(1.));
                assert!(thick * scale >= thin * scale + px(1.));
            }
        }
        assert_eq!(review_weights(1., 2.), (px(1.5), px(2.)));
    }
}

#[derive(Clone, Debug)]
pub(super) enum FocusHighlight {
    None,
    DimAll,
    Block { source: Range<usize>, y: Option<Range<f32>> },
}

fn fade_toward(base: Hsla, ink: Hsla, amount: f32) -> Hsla {
    crate::ui::motion::color(base, ink, amount)
}

fn dimmed_theme(theme: &Theme) -> Theme {
    let mut dimmed = theme.clone();
    let surface = theme.surface;
    let text_factor = if theme.dark { 0.30 } else { 0.28 };
    let border_factor = if theme.dark { 0.42 } else { 0.38 };
    dimmed.fg = fade_toward(surface, theme.fg, text_factor);
    dimmed.heading = fade_toward(surface, theme.heading, text_factor);
    dimmed.muted = fade_toward(surface, theme.muted, text_factor);
    dimmed.quote_fg = fade_toward(surface, theme.quote_fg, text_factor);
    dimmed.link = fade_toward(surface, theme.link, text_factor);
    dimmed.accent = fade_toward(surface, theme.accent, text_factor);
    dimmed.accent_strong = fade_toward(surface, theme.accent_strong, text_factor);
    dimmed.code_fg = fade_toward(surface, theme.code_fg, text_factor);
    dimmed.code_keyword = fade_toward(surface, theme.code_keyword, text_factor);
    dimmed.code_string = fade_toward(surface, theme.code_string, text_factor);
    dimmed.code_number = fade_toward(surface, theme.code_number, text_factor);
    dimmed.code_comment = fade_toward(surface, theme.code_comment, text_factor);
    dimmed.code_punct = fade_toward(surface, theme.code_punct, text_factor);
    dimmed.code_function = fade_toward(surface, theme.code_function, text_factor);
    dimmed.code_tag = fade_toward(surface, theme.code_tag, text_factor);
    dimmed.code_parameter = fade_toward(surface, theme.code_parameter, text_factor);
    dimmed.code_inserted = fade_toward(surface, theme.code_inserted, text_factor);
    dimmed.code_deleted = fade_toward(surface, theme.code_deleted, text_factor);
    dimmed.inline_code_fg = fade_toward(surface, theme.inline_code_fg, text_factor);
    dimmed.inline_code_bg = fade_toward(surface, theme.inline_code_bg, border_factor);
    dimmed.code_bg = fade_toward(surface, theme.code_bg, border_factor);
    dimmed.code_border = fade_toward(surface, theme.code_border, border_factor);
    dimmed.border = fade_toward(surface, theme.border, border_factor);
    dimmed.quote_border = fade_toward(surface, theme.quote_border, border_factor);
    dimmed.table_border = fade_toward(surface, theme.table_border, border_factor);
    dimmed.table_header_bg = fade_toward(surface, theme.table_header_bg, border_factor);
    dimmed.marker = fade_toward(surface, theme.marker, text_factor);
    dimmed.mark_bg = fade_toward(surface, theme.mark_bg, border_factor);
    dimmed.callout_note = fade_toward(surface, theme.callout_note, border_factor);
    dimmed.callout_tip = fade_toward(surface, theme.callout_tip, border_factor);
    dimmed.callout_important = fade_toward(surface, theme.callout_important, border_factor);
    dimmed.callout_warning = fade_toward(surface, theme.callout_warning, border_factor);
    dimmed.callout_caution = fade_toward(surface, theme.callout_caution, border_factor);
    dimmed.callout_note_fg = fade_toward(surface, theme.callout_note_fg, text_factor);
    dimmed.callout_tip_fg = fade_toward(surface, theme.callout_tip_fg, text_factor);
    dimmed.callout_important_fg = fade_toward(surface, theme.callout_important_fg, text_factor);
    dimmed.callout_warning_fg = fade_toward(surface, theme.callout_warning_fg, text_factor);
    dimmed.callout_caution_fg = fade_toward(surface, theme.callout_caution_fg, text_factor);
    for color in &mut dimmed.palette_fg { *color = fade_toward(surface, *color, text_factor); }
    for color in &mut dimmed.palette_bg { *color = fade_toward(surface, *color, border_factor); }
    dimmed
}

fn ranges_touch(a: &Range<usize>, b: &Range<usize>) -> bool {
    if a.is_empty() && b.is_empty() { return a.start == b.start; }
    if a.is_empty() { return b.start <= a.start && a.start <= b.end; }
    if b.is_empty() { return a.start <= b.start && b.start <= a.end; }
    a.start < b.end && b.start < a.end
}

fn focus_vertical_bounds(layout: &BlockLayout, active: &Range<usize>) -> Option<Range<f32>> {
    let mut top = f32::INFINITY;
    let mut bottom = f32::NEG_INFINITY;
    let mut include = |y: f32, h: f32| {
        top = top.min(y);
        bottom = bottom.max(y + h);
    };
    for item in &layout.items {
        match item {
            DisplayItem::Text { y, layout: text, map, .. } if !map.is_empty() => {
                let start = map.first().unwrap().source;
                let end = map.last().unwrap().source_end;
                if ranges_touch(&(start..end), active) { include(*y, text.height()); }
            }
            DisplayItem::CodeBody { y, h, source, .. }
            | DisplayItem::Horizontal { y, h, source, .. }
            | DisplayItem::Image { y, h, source, .. }
            | DisplayItem::BlockControls { y, h, source, .. }
            | DisplayItem::TableCell { y, h, source, .. } => {
                if ranges_touch(source, active) { include(*y, *h); }
            }
            DisplayItem::Checkbox { y, size, source, .. }
            | DisplayItem::Disclosure { y, size, source, .. }
            | DisplayItem::CalloutHeader { y, size, source, .. } => {
                if active.start <= *source && *source <= active.end { include(*y, *size); }
            }
            DisplayItem::Embed { y, h, source, .. } => {
                if active.start <= *source && *source <= active.end { include(*y, *h); }
            }
            _ => {}
        }
    }
    (top < bottom).then_some((top - 12.0)..(bottom + 12.0))
}

fn item_is_focused(item: &DisplayItem, focus: &FocusHighlight) -> bool {
    match focus {
        FocusHighlight::None => true,
        FocusHighlight::DimAll => false,
        FocusHighlight::Block { source: active, y: active_y } => match item {
            DisplayItem::Text { map, y, layout, .. } => {
                if let (Some(first), Some(last)) = (map.first(), map.last()) {
                    ranges_touch(&(first.source..last.source_end), active)
                } else {
                    active_y.as_ref().is_some_and(|band| *y < band.end && *y + layout.height() > band.start)
                }
            }
            DisplayItem::CodeBody { source, .. }
            | DisplayItem::Horizontal { source, .. }
            | DisplayItem::Image { source, .. } => ranges_touch(source, active),
            DisplayItem::Checkbox { source, .. }
            | DisplayItem::Disclosure { source, .. }
            | DisplayItem::CalloutHeader { source, .. }
            | DisplayItem::Embed { source, .. } => active.start <= *source && *source <= active.end,
            DisplayItem::Rect { y, h, .. } => active_y.as_ref().is_some_and(|band| *y < band.end && *y + *h > band.start),
            DisplayItem::CopyButton { y, size, .. } => active_y.as_ref().is_some_and(|band| *y < band.end && *y + *size > band.start),
            _ => true,
        },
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
    reviews: Option<&super::view::ReviewMarks>,
    focus: FocusHighlight,
    base: u64,
    theme: &Theme,
    store: &ImageStore,
    window: &mut Window,
    cx: &App,
) {
    let focus = match focus {
        FocusHighlight::Block { source, y: None } => {
            let y = focus_vertical_bounds(layout, &source);
            FocusHighlight::Block { source, y }
        }
        other => other,
    };
    let dimmed = (!matches!(focus, FocusHighlight::None)).then(|| dimmed_theme(theme));
    let origin = bounds.origin;
    // 选区叠在块与行内底色上，字形随后绘制。
    paint_layer(layout, origin, clip.clone(), true, &focus, theme, dimmed.as_ref(), store, window, cx);
    let hit_rects = hit.map_or_else(Vec::new, |range| layout.source_ranges_rects(&[range], base, clip.clone()));
    // 行内格式可将同一视觉行的命中拆成多个矩形；底色只画一次。
    let mut previous_row = None;
    for &(_, y, _, h) in &hit_rects {
        if previous_row != Some((y, h)) {
            paint_box(Bounds::new(origin + point(px(0.), px(y)), size(bounds.size.width, px(h))), theme.accent.opacity(0.09), 0.0, None, window);
            previous_row = Some((y, h));
        }
    }
    if let Some(marks) = reviews.filter(|marks| marks.active.is_some() || !marks.ranges.is_empty()) {
        let zoom = cx.global::<crate::settings::Settings>().zoom;
        // 悬停预览不切换正在编辑的批注。指针移出、浮层遮挡或标记滚出时立即失效。
        let hover = marks.hover.get().filter(|(hit, _)| window.is_window_hovered() && hit.is_hovered(window))
            .map(|(_, i)| i).filter(|&i| Some(i) != marks.active);
        let strong = [marks.active, hover].into_iter().flatten()
            .filter_map(|i| marks.book.items.get(i)?.range())
            .filter(|r| r.end > marks.identity.from_byte && r.start < marks.identity.to_byte).collect();
        let (normal, strong) = review_strokes(&marks.ranges, strong);
        let (thin, thick) = review_weights(zoom, window.scale_factor());
        for (ranges, weight, color) in [(normal.as_ref(), thin, theme.accent.opacity(0.72)), (strong.as_slice(), thick, theme.accent)] {
            for (x, y, w, h) in layout.source_ranges_rects(ranges, base, clip.clone()) {
                // GPUI 按边宽的 2:1 绘制虚线。两种状态共用同一节距，只裁掉普通线的上沿。
                let height = weight.min(px(h));
                let bottom = origin.y + px(y) + px(h - zoom).max(height);
                let left = origin.x + px(x);
                let bounds = Bounds::new(point(left, bottom - height), size(px(w), height));
                if bounds.is_empty() { continue; }
                let strip = Bounds::new(point(left, bottom - thick * 2.0), size(px(w), thick * 2.0));
                window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                    window.paint_quad(gpui::quad(strip, px(0.), gpui::transparent_black(),
                        gpui::Edges { bottom: thick, ..Default::default() }, color, gpui::BorderStyle::Dashed));
                });
            }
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
    paint_layer(layout, origin, clip, false, &focus, theme, dimmed.as_ref(), store, window, cx);
}

fn paint_layer(
    layout: &BlockLayout,
    origin: Point<Pixels>,
    clip: Range<f32>,
    background: bool,
    focus: &FocusHighlight,
    base_theme: &Theme,
    dimmed: Option<&Theme>,
    store: &ImageStore,
    window: &mut Window,
    cx: &App,
) {
    let embeds = cx.global::<EmbedStore>();
    let resolve = |theme: &Theme, paint: Paint| -> Hsla {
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
        let focused = item_is_focused(item, focus);
        let theme = if focused { base_theme } else { dimmed.unwrap_or(base_theme) };
        let sub_focus = if focused { &FocusHighlight::None } else { &FocusHighlight::DimAll };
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
                        paint_layer(&body.numbers, left-point(px(0.0), px(dy)), local_clip.clone(), background, sub_focus, base_theme, dimmed, store, window, cx);
                    });
                }
                let content = left + point(px(body.gutter), px(0.0));
                window.with_content_mask(Some(gpui::ContentMask { bounds: Bounds::new(content, size(px(width), px(height))) }), |window| {
                    paint_layer(&body.code, content-point(px(dx), px(dy)), local_clip, background, sub_focus, base_theme, dimmed, store, window, cx);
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
                        sub_focus,
                        base_theme,
                        dimmed,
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
                    resolve(theme, *paint),
                    *radius,
                    border.map(|border| (resolve(theme, border), 1.0)),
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
                        if let crate::layout::InlineAsset::Image(path) = key {
                            store.paint_frame(path, image, bounds, Corners::default(), window, cx);
                            paint_image_notice(store, path, bounds, theme, window, cx);
                        } else {
                            let _ = window.paint_image(bounds, bounds, Corners::default(), image, 0, false);
                        }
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
                match embeds.visible_raster(*key, cx) {
                    Some(raster) => {
                        raster.paint(bounds, window);
                        if !focused { paint_box(bounds, base_theme.surface.opacity(0.66), 4.0, None, window); }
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
                        store.paint_frame(path, image, bounds, Corners::all(px(6.0)), window, cx);
                        paint_image_notice(store, path, bounds, theme, window, cx);
                        if !focused { paint_box(bounds, base_theme.surface.opacity(0.66), 6.0, None, window); }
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
