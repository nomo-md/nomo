//! 正文行号只投影当前窗口的显示项。行偏移随布局缓存，绝对行号由宿主的结构组提供。
use crate::{
    markdown::render::{BlockLayout, DisplayItem},
    theme::{Family, Theme, font_for},
};
use gpui::{App, Bounds, Pixels, TextRun, Window, point, px};
use super::{native_port::NativeWindowPort, protocol::ControlError, session_window::WindowRequest, viewport_model::Group};
use std::ops::Range;

const GAP: f32 = 19.0;
const SIZE: f32 = 12.0;

pub(super) fn width(last: u64, zoom: f32) -> f32 {
    let digits = (last.max(1).ilog10() + 1).max(3);
    (GAP + 5.0 + digits as f32 * 8.0) * zoom
}

/// 优先用原有左边距，只有放不下时才占用额外的纸面宽度。
pub(super) fn inset(gutter: f32, left: f32, available: f32) -> f32 {
    (gutter - left).clamp(0.0, (available - 1.0).max(0.0))
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Origin {
    pub first: u64,
    pub continuation: bool,
    pub last_window: bool,
    pub gutter: f32,
}

/// 相邻挂载沿用未刷新索引的行号。把活动窗口的换行增减叠加一次，直到新索引接管。
pub(super) fn shifted(first: u64, old_end: u64, new_end: u64) -> u64 {
    if first == 0 || old_end == 0 { return first; }
    first.saturating_sub(old_end) + new_end
}

/// 仅超大对象内部的任意字节切点缺少行号。沿用最近的已知页边界，
/// 后台逐页累计到所需位置，只回填组上的两个整数，不保留正文或额外索引。
pub(super) struct PageCount {
    start: usize,
    known: u64,
    reverse: bool,
    pages: Vec<Range<u64>>,
}

impl PageCount {
    pub fn plan(groups: &[Group], target: usize) -> Option<Self> {
        let group = groups.get(target)?;
        if group.is_pending() || group.lines.start != 0 && group.lines.end != 0 { return None; }
        // 从离目标更近的一端计数，跳到对象末尾时无需从头读取。
        let (mut start, mut end) = (target, target + 1);
        let (known, reverse) = loop {
            let left = groups[start].lines.start.max(if start > 0 { groups[start - 1].lines.end } else { 0 });
            if left != 0 { break (left, false); }
            let right = groups[end - 1].lines.end.max(groups.get(end).map_or(0, |g| g.lines.start));
            if right != 0 { break (right, true); }
            if start == 0 && end == groups.len() { return None; }
            start = start.saturating_sub(1);
            end = (end + 1).min(groups.len());
        };
        // 一次只调度一批边界，后续任务从已完成的边界继续。
        if reverse { start = target.max(end.saturating_sub(128)); }
        else { end = (target + 1).min(start + 128); }
        let pages = groups[start..end].iter().map(|g| g.from..g.to).collect();
        Some(Self { start, known, reverse, pages })
    }

    pub fn count(mut self, port: &NativeWindowPort, revision: u64, request: &WindowRequest)
        -> Result<(usize, Vec<Range<u64>>), ControlError>
    {
        let mut known = self.known;
        if self.reverse { self.pages.reverse(); }
        for range in &mut self.pages {
            request.check()?;
            let input = port.read_window(revision, range.clone())?;
            if input.from_byte != range.start || input.to_byte != range.end { return Err(ControlError::Stale); }
            let breaks = crate::text_document::line_count(&input.text);
            if self.reverse {
                if known <= breaks { return Err(ControlError::Stale); }
                *range = known - breaks..known;
                known -= breaks;
            } else {
                *range = known..known + breaks;
                known += breaks;
            }
        }
        if self.reverse { self.pages.reverse(); }
        Ok((self.start, self.pages))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    offset: u32,
    start: u32,
    center: f32,
}

pub(super) struct Numbers {
    rows: Vec<Row>,
    pub breaks: u64,
    ends_with_break: bool,
}

impl Numbers {
    pub fn estimated_bytes(&self) -> usize {
        self.rows.capacity() * std::mem::size_of::<Row>()
    }

    pub fn new(source: &str, layout: &BlockLayout, body_height: f32) -> Self {
        let mut anchors = Vec::new();
        collect(layout, 0.0, body_height, &mut anchors);
        Self::from_anchors(source, anchors)
    }

    fn from_anchors(source: &str, mut anchors: Vec<(usize, f32)>) -> Self {
        // 表格文字和块控件的绘制层次可能与源码顺序不同。只顺序走一次窗口内的换行符。
        anchors.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        let mut rows = Vec::<Row>::with_capacity(anchors.len());
        let mut breaks = 0;
        let mut previous = 0;
        for (byte, center) in anchors {
            let Some(span) = source.get(previous..byte) else { continue; };
            if span.ends_with('\r') && source.as_bytes().get(byte) == Some(&b'\n') { continue; }
            breaks += crate::text_document::line_count(span);
            previous = byte;
            let offset = breaks as u32;
            if rows.last().is_some_and(|row| row.offset == offset || center - row.center < 1.0) { continue; }
            // 标题标记、列表符号可能藏在第一个可见字之前，光标落在这些位置仍属于同一行。
            let start = source[..byte].rfind(['\r', '\n']).map_or(0, |i| i + 1) as u32;
            rows.push(Row { offset, start, center });
        }
        breaks += crate::text_document::line_count(&source[previous..]);
        Self { rows, breaks, ends_with_break: source.ends_with(['\r', '\n']) }
    }

    fn visible(&self, origin: Origin, clip: Range<f32>) -> impl Iterator<Item = (u64, f32)> + '_ {
        let start = self.rows.partition_point(|row| row.center < clip.start);
        self.rows[start..].iter().take_while(move |row| row.center < clip.end).filter_map(move |row| {
            // 续片首行属于上一窗口。中间窗口末尾换行之后的空位置由下一窗口负责。
            let offset = u64::from(row.offset);
            if origin.first == 0 || origin.continuation && offset == 0
                || !origin.last_window && self.ends_with_break && offset == self.breaks { return None; }
            Some((origin.first + offset, row.center))
        })
    }

    pub fn has_label(&self, origin: Origin, center: f32) -> bool {
        self.visible(origin, center - 0.5..center + 0.5).next().is_some()
    }

    fn active(&self, caret: usize) -> Option<u64> {
        let index = self.rows.partition_point(|row| row.start as usize <= caret);
        Some(u64::from(self.rows.get(index.checked_sub(1)?)?.offset))
    }

    pub fn paint(&self, origin: Origin, bounds: Bounds<Pixels>, caret: Option<usize>, theme: &Theme,
        window: &mut Window, cx: &App) {
        if origin.first == 0 { return; }
        let zoom = cx.global::<crate::settings::Settings>().zoom;
        let clip = window.content_mask().bounds;
        let right = bounds.left() - px(GAP * zoom);
        if clip.left() >= right || clip.top() >= bounds.bottom() || clip.bottom() <= bounds.top() { return; }
        let half = px(SIZE * zoom * 0.65);
        let visible = f32::from(clip.top() - bounds.top() - half)..f32::from(clip.bottom() - bounds.top() + half);
        let active = caret.and_then(|at| self.active(at)).map(|offset| origin.first + offset);
        let mouse = window.mouse_position();
        let in_gutter = window.is_window_hovered() && window.is_window_active()
            && (bounds.left() - px(origin.gutter)..bounds.left() - px(4.0 * zoom)).contains(&mouse.x);
        for (number, center) in self.visible(origin, visible) {
            let center = bounds.top() + px(center);
            let highlighted = active == Some(number) || in_gutter && (mouse.y - center).abs() < px(10.0 * zoom);
            paint_label(number, right, center, zoom, theme, highlighted, window);
        }
    }
}

pub(super) fn paint_fence(first: u64, bounds: Bounds<Pixels>, window: &mut Window, cx: &App) {
    if first == 0 || bounds.intersect(&window.content_mask().bounds).is_empty() { return; }
    let zoom = cx.global::<crate::settings::Settings>().zoom;
    paint_label(first, bounds.left() - px(GAP * zoom), bounds.center().y, zoom, &Theme::ui(cx), false, window);
}

fn collect(layout: &BlockLayout, top: f32, body_height: f32, out: &mut Vec<(usize, f32)>) {
    for item in &layout.items {
        let (byte, center) = match item {
            // 每段排版只有一个起点，自动折出来的视觉行不另行编号。
            DisplayItem::Text { y, layout, map, .. } => {
                let Some(first) = map.first() else { continue; };
                (first.source, y + layout.line_height / 2.0)
            }
            DisplayItem::Horizontal { y, layout, .. } => {
                collect(layout, top + y, body_height, out);
                continue;
            }
            // 代码块只标围栏首行。内部的独立编号不进入正文行号列。
            DisplayItem::CodeHeader { y, h, source, .. } => (*source, y + h / 2.0),
            DisplayItem::CalloutHeader { y, size, source, .. } => (*source, y + size / 2.0),
            DisplayItem::Image { y, h, source, .. } | DisplayItem::BlockControls { y, h, source, .. } =>
                (source.start, y + h.min(body_height) / 2.0),
            DisplayItem::Embed { y, h, source, .. } => (*source, y + h.min(body_height) / 2.0),
            _ => continue,
        };
        out.push((byte, top + center));
    }
}

fn paint_label(number: u64, right: Pixels, center: Pixels, zoom: f32, theme: &Theme, highlighted: bool, window: &mut Window) {
    let label = number.to_string();
    let color = if highlighted { theme.accent } else { theme.muted.opacity(0.82) };
    let run = TextRun {
        len: label.len(), font: font_for(Family::Mono, highlighted, false), color,
        background_color: None, underline: None, strikethrough: None,
    };
    let size = px(SIZE * zoom);
    let line = window.text_system().layout_line(&label, size, &[run], None);
    let origin = point(right - line.width, center + (line.ascent - line.descent) / 2.0);
    for run in &line.runs {
        for glyph in &run.glyphs {
            let _ = window.paint_glyph(origin + glyph.position, run.font_id, glyph.id, size, color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nomo_mark::{parse, protocol::{DocumentSelection, DocumentTransaction, SourceEdit}, source_view};

    fn origin(first: u64) -> Origin {
        Origin { first, last_window: true, ..Default::default() }
    }

    fn labels(numbers: &Numbers, origin: Origin) -> Vec<u64> {
        numbers.visible(origin, 0.0..f32::MAX).map(|(n, _)| n).collect()
    }

    #[test]
    fn both_panes_share_markdown_numbers_including_blanks_and_hidden_fence_lines() {
        use crate::markdown::render::MapSeg;
        use pulldown_cmark::{Event, Tag};
        let text = concat!("# 海边录音手记\r\n\r\n海边的风很大 🌊\r\n\r\n## 两个收音点\r\n\r\n",
            "- 南堤\n- 老码头\n\n~~~yaml\nwind: 4\nsample: 48\ntime: 8\n~~~\n\n收工");
        let parsed = parse::fixture(text);
        let rows = source_view::lines(&parsed);
        let mut layout = crate::layout::TextLayout::default();
        layout.line_height = 28.0;
        let layout = std::rc::Rc::new(layout);
        let item = |range: &Range<usize>, y| DisplayItem::Text {
            x: 0.0, y, layout: layout.clone(), map: vec![MapSeg {
                text: 0..range.len(), source: range.start, source_end: range.end, exact: true,
            }],
        };
        let items = rows.iter().enumerate().map(|(i, row)| item(&row.range, i as f32 * 28.0)).collect();
        let source = Numbers::new(text, &BlockLayout { height: 448.0, items }, 28.0);
        assert_eq!(labels(&source, origin(1)), (1..=16).collect::<Vec<_>>());
        assert_eq!(source.active(rows[11].range.start), Some(11));
        assert_eq!(source.visible(origin(1), 42.0..98.0).collect::<Vec<_>>(), [(2, 42.0), (3, 70.0)]);
        // 复用解析器返回的真实字节区间，模拟折行和横向滚动的嵌套显示项。
        let fence = parsed.events.iter().find_map(|(event, range)|
            matches!(event, Event::Start(Tag::CodeBlock(_))).then_some(range)).unwrap();
        let mut items: Vec<_> = parsed.events.iter().filter_map(|(event, range)| {
            if !matches!(event, Event::Text(_)) || fence.contains(&range.start) { return None; }
            let i = rows.iter().position(|row| row.range.contains(&range.start)).unwrap();
            Some(item(range, i as f32 * 28.0))
        }).collect();
        items.push(item(&(rows[2].range.start + 3..rows[2].range.end), 84.0));
        let header = DisplayItem::CodeHeader { x: 0.0, y: 0.0, w: 100.0, h: 28.0,
            source: fence.start, text: "yaml".into(), expanded: None, wrapped: true };
        items.push(DisplayItem::Horizontal {
            x: 0.0, y: 252.0, w: 100.0, h: 28.0, content_width: 200.0, source: fence.clone(),
            offset: Default::default(), layout: Box::new(BlockLayout { height: 28.0, items: vec![header] })
        });
        let formatted = Numbers::new(text, &BlockLayout { height: 448.0, items }, 28.0);
        assert_eq!(labels(&formatted, origin(1)), [1, 3, 5, 7, 8, 10, 16]);
        assert_eq!(formatted.active(0), Some(0));
        assert_eq!(formatted.active(rows[11].range.start), Some(9));
        assert!(formatted.has_label(origin(1), 266.0));
        assert!(!formatted.has_label(origin(1), 294.0));
        assert_eq!(formatted.visible(origin(1), 252.0..280.0).next(), Some((10, 266.0)));
    }

    #[test]
    fn split_long_line_and_intermediate_trailing_empty_row_have_one_owner() {
        let numbers = Numbers::from_anchors("续\r\n文\n", vec![(0, 10.0), (5, 30.0), (9, 50.0)]);
        let middle = Origin { continuation: true, last_window: false, ..origin(83) };
        assert_eq!(labels(&numbers, middle), [84]);
        assert_eq!(labels(&numbers, Origin { last_window: true, ..middle }), [84, 85]);
        assert_eq!(labels(&numbers, origin(83)), [83, 84, 85]);
        assert!(labels(&numbers, origin(0)).is_empty());
        assert!(!numbers.has_label(middle, 10.0));
        assert!(numbers.has_label(middle, 30.0));
        assert_eq!(labels(&Numbers::from_anchors("", vec![(0, 12.0)]), origin(1)), [1]);
    }

    #[test]
    fn reserve_only_the_missing_margin_and_scale_both_columns() {
        let gutter = width(999, 1.0);
        assert_eq!(width(1, 1.0), gutter);
        assert!(width(1000, 1.0) > gutter);
        assert_eq!(width(999, 1.5), gutter * 1.5);
        assert_eq!(inset(gutter, 80.0, 500.0), 0.0);
        assert_eq!(inset(gutter, 16.0, 500.0), gutter - 16.0);
        assert_eq!(inset(gutter, 0.0, 0.0), 0.0);
    }

    #[test]
    fn indexed_windows_follow_newlines_after_edit_and_undo() {
        let section = format!("## 海边\r\n\r\n{}\r\n", "风和浪 🌊\r\n".repeat(48));
        check_edit(format!("{}尾段", section.repeat(100)), 5101);
        check_edit(format!("{}尾段", "## 海边\r\n\r\n风和浪 🌊\r\n\r\n".repeat(1250)), 5001);
    }

    fn check_edit(original: String, expected: u64) {
        let dir = tempfile::tempdir().unwrap();
        let port = NativeWindowPort::open(dir.path().join("sessions"), "numbers".into(), None, Some(original.clone())).unwrap();
        let request = WindowRequest::default();
        let check = |revision, text: &str| {
            // 同编辑器一样，以已发布的正文范围为准，行号无须等待其他索引任务结束。
            let groups = port.published_groups(revision, 0, text.len() as u64, &[], &request).unwrap().groups;
            assert!(groups.len() > 1);
            assert_eq!(groups.first().unwrap().from, 0);
            assert!(groups.windows(2).all(|pair| pair[0].to == pair[1].from));
            assert_eq!(groups.last().unwrap().to, text.len() as u64);
            let mut first = 1;
            for group in &groups {
                let input = &text[group.from as usize..group.to as usize];
                let next = first + input.matches('\n').count() as u64;
                assert_eq!(group.lines, first..next);
                first = next;
            }
            first
        };
        let last = check(0, &original);
        assert_eq!(last, expected);
        let extra = "开头\r\n\n";
        let revision = port.submit(DocumentTransaction {
            base_revision: 0, operation_id: "insert".into(), history_group_id: "insert".into(),
            edits: vec![SourceEdit { from_byte: 0, to_byte: 0, inserted_text: extra.into() }],
            selection_before: DocumentSelection::caret(0), selection_after: DocumentSelection::caret(extra.len() as u64),
            template_update: None,
        }).unwrap();
        let new_last = check(revision, &format!("{extra}{original}"));
        assert_eq!(new_last, last + 2);
        assert_eq!(shifted(last, 12, 14), new_last);
        assert_eq!(shifted(new_last, 14, 12), last);
        assert_eq!(shifted(0, 14, 12), 0);
        let (undone, _) = port.history(revision, false).unwrap();
        assert_eq!(check(undone, &original), last);
        port.close(true).unwrap();
    }

    #[test]
    fn uneven_object_pages_count_actual_breaks_and_allow_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let text = format!("---\r\nlong: {}\r\n{}---\r\n\r\n尾段", "海🌊".repeat(160_000), "key: 4\r\n".repeat(1400));
        let port = NativeWindowPort::open(dir.path().join("sessions"), "pages".into(), None, Some(text.clone())).unwrap();
        let request = WindowRequest::default();
        let groups = port.window_groups(0, &[], &request).unwrap();
        let target = groups.iter().rposition(|g| g.lines.start == 0).expect("oversized front matter pages");
        let cancelled = WindowRequest::default();
        cancelled.cancel();
        assert!(matches!(PageCount::plan(&groups, target).unwrap().count(&port, 0, &cancelled), Err(ControlError::Stale)));
        let (start, lines) = PageCount::plan(&groups, 1).unwrap().count(&port, 0, &request).unwrap();
        assert_eq!(start, 0);
        assert_eq!(lines, [1..2, 2..2]);
        let mid = &groups[1];
        let (_, continuation) = port.read_window_with_origin(0, mid.from..mid.to).unwrap();
        assert!(continuation);
        assert!(!port.read_window_with_origin(0, 5..10).unwrap().1);
        let last = &groups[target];
        let line = |byte| 1 + text[..byte as usize].matches('\n').count() as u64;
        let (start, lines) = PageCount::plan(&groups, target).unwrap().count(&port, 0, &request).unwrap();
        assert_eq!(start, target);
        assert_eq!(lines, [line(last.from)..line(last.to)]);
        port.close(true).unwrap();
    }
}
