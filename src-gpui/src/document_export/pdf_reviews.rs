//! 只在显式导出带批注的 PDF 时使用。位置来自最终分页后的字形，不依赖编辑器视口。
use super::{Annotation, Draw, ExportReport, Item, ItemKind, Job, LinkAction, LinkAnnotation,
    MARGIN, PAGE_H, PAGE_W, Point, Rect, Target};
use crate::reviews::Review;
use krilla::geom::Quadrilateral;
use std::ops::Range;

const UNPLACED: &str = "部分批注没有对应的可见内容，已跳过。";
const LIMIT: &str = "跨页或重叠的批注超过 PDF 导出预算，已有输出文件未改动。";
const INVALID: &str = "PDF 批注结构校验失败，已有输出文件未改动。";

struct Anchor<'a> {
    range: Range<usize>,
    max_end: usize,
    review: &'a Review,
    placed: bool,
    rows: Vec<Rect>,
}

pub(super) struct ReviewLayout<'a> {
    anchors: Vec<Anchor<'a>>,
    count: usize,
    bytes: usize,
    visits: usize,
}

impl<'a> ReviewLayout<'a> {
    pub(super) fn new(items: &'a [Review], report: &mut ExportReport) -> Self {
        let mut anchors = Vec::new();
        for review in items.iter().filter(|r| !r.resolved) {
            let Some(range) = review.range().filter(|r| !r.is_empty()) else {
                report.warn(UNPLACED);
                continue;
            };
            anchors.push(Anchor {
                range: range.start as usize..range.end as usize,
                max_end: 0,
                review,
                placed: false,
                rows: Vec::new(),
            });
        }
        anchors.sort_by_key(|a| a.range.start);
        // 支持重叠选区和双向文字。仅检查可能覆盖当前字形的区间。
        let mut max_end = 0;
        for anchor in &mut anchors {
            max_end = max_end.max(anchor.range.end);
            anchor.max_end = max_end;
        }
        Self { anchors, count: 0, bytes: 0, visits: 0 }
    }

    pub(super) fn record(&mut self, draw: &Draw) -> Result<(), String> {
        if self.anchors.is_empty() { return Ok(()); }
        let Draw::Item { item, x, y } = draw else { return Ok(()) };
        let Some(span) = &item.source else { return Ok(()) };
        let first = self.anchors.partition_point(|a| a.max_end <= span.start);
        for anchor in self.anchors[first..].iter_mut().take_while(|a| a.range.start < span.end) {
            self.visits += 1;
            if self.visits > 8_000_000 { return Err(LIMIT.into()); }
            if anchor.range.end <= span.start || (anchor.review.paragraph && anchor.placed) {
                continue;
            }
            let Some(rect) = area(item, span, *x, *y, &anchor.range) else { continue };
            anchor.placed = true;
            if let Some(prev) = anchor.rows.last_mut()
                && (rect.left() - prev.right()).abs() <= 0.2
                && (rect.top() - prev.top()).abs() <= 0.2
                && (rect.bottom() - prev.bottom()).abs() <= 0.2
            {
                *prev = Rect::from_ltrb(prev.left(), prev.top(), rect.right(), prev.bottom()).ok_or(INVALID)?;
            } else {
                self.bytes += 160;
                if self.bytes > 16 * 1024 * 1024 { return Err(LIMIT.into()); }
                anchor.rows.push(rect);
            }
        }
        Ok(())
    }

    pub(super) fn finish_page(&mut self, output: &mut Vec<Annotation>) -> Result<(), String> {
        position_notes(&mut self.anchors)?;
        for anchor in self.anchors.iter_mut().filter(|a| !a.rows.is_empty()) {
            self.bytes += 512 + anchor.review.body.len() * 4;
            if self.bytes > 16 * 1024 * 1024 { return Err(LIMIT.into()); }
            let rows = std::mem::take(&mut anchor.rows);
            let link = if anchor.review.paragraph {
                LinkAnnotation::new(rows[0], marker("text"))
            } else {
                // 高亮按阅读器常用的 Z 顺序给出四角，krilla 负责从左上原点转换到 PDF 坐标。
                let quads = rows.iter().map(|r| Quadrilateral([
                    Point::from_xy(r.left(), r.top()), Point::from_xy(r.right(), r.top()),
                    Point::from_xy(r.left(), r.bottom()), Point::from_xy(r.right(), r.bottom()),
                ])).collect();
                LinkAnnotation::new_with_quad_points(quads, marker("highlight"))
            };
            output.push(Annotation::new_link(link, Some(anchor.review.body.clone())));
            self.count += 1;
        }
        Ok(())
    }

    pub(super) fn finish(self, pdf: &mut [u8], job: &Job, report: &mut ExportReport) -> Result<(), String> {
        if self.anchors.iter().any(|a| !a.placed) { report.warn(UNPLACED); }
        if self.count > 0 { write_subtypes(pdf, self.count, job)?; }
        // 同一条批注跨页时有多个 PDF 对象，导出提示按原文批注计数。
        report.pdf_reviews = self.anchors.iter().filter(|a| a.placed).count();
        Ok(())
    }
}

/// 阅读器可能把 Text 便签按固定的 22pt 图标显示。先占用段旁空位，冲突时用
/// 右页边距的第二列。每列预留后续便签的位置，避免页末多条便签挤在同一坐标。
fn position_notes(anchors: &mut [Anchor<'_>]) -> Result<(), String> {
    const ICON: f32 = 22.0;
    const STEP: f32 = ICON + 2.0;
    const INSET: f32 = 4.0;
    const LAST: f32 = PAGE_H - INSET - ICON;
    let mut notes: Vec<_> = anchors.iter_mut().filter(|a| a.review.paragraph)
        .filter_map(|a| a.rows.first_mut()).collect();
    notes.sort_by(|a, b| a.top().total_cmp(&b.top()));
    let mut columns = [Vec::new(), Vec::new()];
    let mut next = [INSET; 2];
    for rect in notes {
        let col = usize::from(next[0] > rect.top() && next[1] < next[0]);
        next[col] = next[col].max(rect.top()) + STEP;
        columns[col].push(rect);
    }
    for (col, rows) in columns.into_iter().enumerate() {
        if rows.is_empty() { continue; }
        let x = PAGE_W - MARGIN + 6.0 + col as f32 * STEP;
        let last = rows.len() - 1;
        let step = STEP.min((LAST - INSET) / last.max(1) as f32);
        let mut top = INSET;
        for (i, rect) in rows.into_iter().enumerate() {
            let y = top.max(rect.top()).min(LAST - (last - i) as f32 * step);
            *rect = Rect::from_xywh(x, y, ICON, ICON).ok_or(INVALID)?;
            top = y + step;
        }
    }
    Ok(())
}

/// 对文本按整形后的字形簇取交集。图片、实体和公式等不可拆分对象按整体定位。
fn area(item: &Item, span: &Range<usize>, x: f32, y: f32, selected: &Range<usize>) -> Option<Rect> {
    if let ItemKind::Text { glyphs, size, text, .. } = &item.kind
        && span.len() == text.len()
        && (selected.start > span.start || selected.end < span.end)
    {
        let mut pos = x;
        let mut left = f32::INFINITY;
        let mut right = f32::NEG_INFINITY;
        for glyph in glyphs {
            let next = pos + glyph.x_advance * size;
            if span.start + glyph.text_range.start < selected.end && span.start + glyph.text_range.end > selected.start {
                left = left.min(pos.min(next));
                right = right.max(pos.max(next));
            }
            pos = next;
        }
        return Rect::from_ltrb(left, y, right, y + item.height);
    }
    Rect::from_xywh(x, y, item.width, item.height)
}

// krilla 0.8.2 仅公开 Link。但已支持注解的 Rect、QuadPoints、Contents 及页引用。
// 让它按常规封装，再对本次生成的专用注解等长替换类型及动作。用户链接经 media::link
// 白名单校验，不允许此内部协议。原有链接、文本、字体和图像流不做查找或替换。
fn marker(kind: &str) -> Target {
    Target::Action(LinkAction::new(format!("nomo-review:{kind}")).into())
}

fn number(bytes: &[u8]) -> Result<usize, String> {
    std::str::from_utf8(bytes).ok().and_then(|s| s.parse().ok()).ok_or_else(|| INVALID.into())
}

/// 限定为当前 pdf-writer 的单段、未压缩交叉引用表。结构变化或计数不符时中止原子发布。
fn write_subtypes(pdf: &mut [u8], expected: usize, job: &Job) -> Result<(), String> {
    let mut tail = pdf.rsplitn(4, |&b| b == b'\n');
    if tail.next() != Some(b"%%EOF".as_slice()) { return Err(INVALID.into()); }
    let xref = number(tail.next().ok_or(INVALID)?)?;
    if tail.next() != Some(b"startxref".as_slice()) || xref >= pdf.len() { return Err(INVALID.into()); }
    let (objects, table) = pdf.split_at_mut(xref);
    let header = table.strip_prefix(b"xref\n0 ").ok_or(INVALID)?;
    let end = header.iter().position(|&b| b == b'\n').ok_or(INVALID)?;
    let total = number(&header[..end])?;
    let table = &header[end + 1..];
    if !table.get(total.checked_mul(20).ok_or(INVALID)?..).is_some_and(|t| t.starts_with(b"trailer\n")) {
        return Err(INVALID.into());
    }
    // 必须在 xref 指向的对象起始处匹配固定字典字段。批注正文在匹配范围外，不能伪造标记。
    let pattern = regex::bytes::Regex::new(concat!(
        r"\A([0-9]+) 0 obj\s*<<\s*/Type\s*/Annot\s*/Subtype\s*",
        r"(/Link)(\s*/Rect\s*\[[0-9.\s-]+\]\s*/Border\s*\[[0-9.\s-]+\]",
        r"(\s*/QuadPoints\s*\[[0-9.\s-]+\])?)",
        r"\s*/A\s*<<\s*/Type\s*/Action\s*/S\s*/URI\s*/URI\s*\(nomo-review:(text|highlight)\)\s*>>",
        r"\s*/F\s*4\s*/Contents"
    )).map_err(|_| INVALID)?;
    let mut written = 0;
    for (id, entry) in table[..total * 20].chunks_exact(20).enumerate() {
        if id % 256 == 0 { job.check()?; }
        if entry[17] == b'f' { continue; }
        if &entry[10..] != b" 00000 n\r\n" { return Err(INVALID.into()); }
        let offset = number(&entry[..10])?;
        let object = objects.get_mut(offset..).ok_or(INVALID)?;
        let Some(fields) = pattern.captures(object) else { continue };
        if number(&fields[1])? != id { return Err(INVALID.into()); }
        let highlight = &fields[5] == b"highlight";
        if highlight != fields.get(4).is_some() { return Err(INVALID.into()); }
        let begin = fields.get(2).ok_or(INVALID)?.start();
        let end = fields.get(0).ok_or(INVALID)?.end();
        let subtype: &[u8] = if highlight { b"/Highlight" } else { b"/Text" };
        let color: &[u8] = if highlight { b"/C [1 0.87 0.2] /CA 0.45" } else { b"/C [1 0.78 0.2] /Name /Comment" };
        let prefix = [subtype, &fields[3], color, b" /F 4 /Contents"].concat();
        if prefix.len() > end - begin { return Err(INVALID.into()); }
        object[begin..end].fill(b' ');
        object[begin..begin + prefix.len()].copy_from_slice(&prefix);
        written += 1;
    }
    if written != expected { return Err(INVALID.into()); }
    Ok(())
}
