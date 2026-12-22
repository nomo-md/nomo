//! 源码、换行与键盘移动保持逻辑字节序。折行后按 Unicode 双向算法为包含
//! 右向左文字的行建立视觉顺序。绘制、点击、光标和高亮共用同一组字素矩形。
use super::{Glyph, TextLayout, TextRun, VisualLine};
use std::ops::Range;
use unicode_bidi::{BidiClass::*, BidiInfo, Level, bidi_class};
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn resolve(text: &str) -> Option<BidiInfo<'_>> {
    // 普通英文、中文、Emoji 段落无需分配方向表。
    (!text.is_ascii()
        && text.chars().any(|c| c >= '\u{590}' && matches!(bidi_class(c), R | AL | AN | RLE | RLI | RLO | FSI)))
    .then(|| BidiInfo::new(text, Some(Level::ltr())))
}

// DirectWrite 的 GPUI 适配器按前进方向转换 UTF-16 下标。先按方向层次
// 切分，避免嵌入的数字和另一方向的文字被合并到同一个源位置。
pub(super) fn shaping_runs(
    start: usize,
    text: &str,
    runs: &[TextRun],
    info: Option<&BidiInfo>,
    mut shape: impl FnMut(usize, &str, &[TextRun]),
) {
    let Some(info) = info else {
        shape(start, text, runs);
        return;
    };
    let mut part = Vec::new();
    let mut run_from = 0;
    let mut runs = runs;
    let mut from = 0;
    for to in text.grapheme_indices(true).map(|(at, _)| at).skip(1).chain([text.len()]) {
        if to < text.len() && info.levels[start + from] == info.levels[start + to] {
            continue;
        }
        if from == 0 && to == text.len() {
            shape(start, text, runs);
            return;
        }
        part.clear();
        while let Some((run, rest)) = runs.split_first() {
            let end = run_from + run.len;
            let len = to.min(end).saturating_sub(from.max(run_from));
            if len > 0 {
                part.push(TextRun { len, ..run.clone() });
            }
            if end > to {
                break;
            }
            run_from = end;
            runs = rest;
            if end == to {
                break;
            }
        }
        shape(start + from, &text[from..to], &part);
        from = to;
    }
}

/// 部分平台已经按视觉顺序返回字形。断行前恢复逻辑次序，保留每个簇内部的墨迹偏移。
pub(super) fn normalize(glyphs: &mut [Glyph], left: f32, right: f32) {
    if glyphs.is_sorted_by_key(|g| g.index) {
        return;
    }
    let mut spans = Vec::new();
    let mut i = 0;
    while i < glyphs.len() {
        let from = i;
        let index = glyphs[i].index;
        let origin = glyphs[i].x;
        i += 1;
        while i < glyphs.len() && glyphs[i].index == index {
            i += 1;
        }
        let width = glyphs.get(i).map_or(right, |g| g.x) - origin;
        spans.push((index, origin, width, i - from));
    }
    spans.sort_by_key(|s| s.0);
    glyphs.sort_by_key(|g| g.index);
    let mut x = left;
    let mut i = 0;
    for (_, origin, width, count) in spans {
        for g in &mut glyphs[i..i + count] {
            g.x += x - origin;
        }
        x += width;
        i += count;
    }
}

struct Cluster {
    bytes: Range<usize>,
    left: f32,
    right: f32,
    level: Level,
}

impl Cluster {
    fn start(&self) -> f32 {
        if self.level.is_rtl() { self.right } else { self.left }
    }
    fn end(&self) -> f32 {
        if self.level.is_rtl() { self.left } else { self.right }
    }
}

pub(super) struct Line {
    logical: Box<[Cluster]>,
    visual: Box<[usize]>,
}

impl Line {
    pub(super) fn bytes(&self) -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of_val(&*self.logical) + std::mem::size_of_val(&*self.visual)
    }

    fn new(info: &BidiInfo, layout: &TextLayout, line: &VisualLine) -> Option<(Box<Self>, Vec<f32>)> {
        if !info.levels[line.start..line.end].iter().any(Level::is_rtl) {
            return None;
        }
        let mut levels = Vec::new();
        let mut logical = Vec::new();
        let mut x = Vec::new();
        let mut trailing = None;
        // L1 按实际折行重置尾部空白。只读本行方向，避免每行复制整段 levels。
        for (i, g) in layout.text[line.start..line.end].grapheme_indices(true) {
            let start = line.start + i;
            let mut level = info.levels[start];
            match info.original_classes[start] {
                S | B => {
                    if let Some(from) = trailing.take() {
                        levels[from..].fill(Level::ltr());
                    }
                    level = Level::ltr();
                }
                WS | LRI | RLI | FSI | PDI => {
                    trailing.get_or_insert(levels.len());
                }
                RLE | LRE | RLO | LRO | PDF | BN => {
                    trailing.get_or_insert(levels.len());
                    level = levels.last().copied().unwrap_or(Level::ltr());
                }
                _ => trailing = None,
            }
            levels.push(level);
            x.push(layout.logical_x(line, start));
            logical.push(Cluster { bytes: start..start + g.len(), left: 0., right: 0., level });
        }
        if let Some(from) = trailing {
            levels[from..].fill(Level::ltr());
        }
        if !levels.iter().any(Level::is_rtl) {
            return None;
        }
        x.push(layout.logical_x(line, line.end));
        // 一个连字可覆盖多个独立字素。只在缺少单独字形时均分其 advance；
        // 组合附标与 emoji 序列已经由 grapheme_indices 保持为一个单元。
        let mut i = 0;
        let mut glyph = layout.glyphs.partition_point(|g| g.index < line.start);
        while i < logical.len() {
            let start = i;
            i += 1;
            while i < logical.len() {
                while glyph < layout.glyphs.len() && layout.glyphs[glyph].index < logical[i].bytes.start {
                    glyph += 1;
                }
                if layout.glyphs.get(glyph).is_some_and(|g| g.index < logical[i].bytes.end) {
                    break;
                }
                i += 1;
            }
            for j in start + 1..i {
                x[j] = x[start] + (x[i] - x[start]) * (j - start) as f32 / (i - start) as f32;
            }
        }
        let visual = BidiInfo::reorder_visual(&levels);
        let mut left = x[0];
        for &i in &visual {
            let cluster = &mut logical[i];
            cluster.level = levels[i];
            cluster.left = left;
            left += (x[i + 1] - x[i]).max(0.);
            cluster.right = left;
        }
        Some((Box::new(Self { logical: logical.into_boxed_slice(), visual: visual.into_boxed_slice() }), x))
    }

    pub(super) fn caret(&self, byte: usize) -> f32 {
        let i = self.logical.partition_point(|c| c.bytes.start < byte);
        let Some(prev) = i.checked_sub(1).map(|i| &self.logical[i]) else {
            return self.logical[0].start();
        };
        let Some(next) = self.logical.get(i) else {
            return prev.end();
        };
        if byte < prev.bytes.end {
            return prev.start();
        }
        // 方向交界处的同一字节有两种视觉位置，沿用外层文字的一侧。
        if prev.level.number() <= next.level.number() { prev.end() } else { next.start() }
    }

    pub(super) fn left(&self, byte: usize) -> f32 {
        let i = self.logical.partition_point(|c| c.bytes.end <= byte);
        self.logical.get(i).map_or_else(|| self.caret(byte), |c| c.left)
    }

    pub(super) fn hit(&self, x: f32, word: bool) -> usize {
        let i = self.visual.partition_point(|&i| self.logical[i].right <= x);
        let c = &self.logical[self.visual[i.min(self.visual.len() - 1)]];
        if word || (x < (c.left + c.right) * 0.5) != c.level.is_rtl() { c.bytes.start } else { c.bytes.end }
    }

    pub(super) fn spans(&self, range: Range<usize>, mut emit: impl FnMut(f32, f32)) {
        let mut run = None;
        for &i in &self.visual {
            let c = &self.logical[i];
            if range.start < c.bytes.end && c.bytes.start < range.end {
                let r = run.get_or_insert((c.left, c.right));
                r.1 = c.right;
            } else if let Some((a, b)) = run.take() {
                emit(a, b);
            }
        }
        if let Some((a, b)) = run {
            emit(a, b);
        }
    }
}

pub(super) fn install(layout: &mut TextLayout, info: &BidiInfo) {
    for i in 0..layout.lines.len() {
        let line = &layout.lines[i];
        let Some((data, x)) = Line::new(info, layout, line) else {
            continue;
        };
        let mut glyph = layout.glyphs.partition_point(|g| g.index < line.start);
        for (j, c) in data.logical.iter().enumerate() {
            let mut shift = c.left - x[j];
            // RTL 连字的首个字形覆盖整个连字的宽度。
            if c.level.is_rtl() && layout.glyphs.get(glyph).is_some_and(|g| g.index < c.bytes.end) {
                let next = layout.glyphs[glyph..].iter().find(|g| g.index >= c.bytes.end).map_or(line.end, |g| g.index);
                let mut k = j;
                while k + 1 < data.logical.len()
                    && data.logical[k + 1].bytes.start < next
                    && data.logical[k + 1].level == c.level
                {
                    k += 1;
                }
                shift = data.logical[k].left - x[j];
            }
            while glyph < layout.glyphs.len() && layout.glyphs[glyph].index < c.bytes.end {
                layout.glyphs[glyph].ink_offset += shift;
                glyph += 1;
            }
        }
        layout.lines[i].bidi = Some(data);
    }
}

#[cfg(test)]
mod tests {
    use super::super::pointer_hit_tests::text_fixture;
    use super::*;
    use crate::markdown::render::{DisplayItem, MapSeg};
    fn layout(text: &str, rows: &[Range<usize>]) -> std::rc::Rc<TextLayout> {
        let block = text_fixture(
            text,
            rows,
            vec![MapSeg { text: 0..text.len(), source: 0, source_end: text.len(), exact: true }],
        );
        let DisplayItem::Text { layout, .. } = &block.items[0] else { panic!() };
        layout.clone()
    }

    #[test]
    fn mixed_runs_have_one_logical_range_and_three_visual_spans() {
        let text = "abc אבג 123 عربي";
        let l = layout(text, &[0..text.len()]);
        assert_eq!(l.caret(4), (0, 40.));
        assert_eq!(l.caret(6), (0, 150.));
        assert_eq!(l.offset_at(151., 5.), 6);
        assert_eq!(l.offset_at(158., 5.), 4);
        assert_eq!(l.word_at(159., 5.), 4..10);
        assert_eq!(l.word_at(132., 5.), 4..10);
        assert_eq!(l.range_rects(0..text.find('3').unwrap()), vec![(0, 0., 40.), (0, 90., 110.), (0, 120., 160.)]);
        assert_eq!(l.range_rects(0..text.len()), vec![(0, 0., 160.)]);
        let mut painted =
            l.glyphs.iter().map(|g| (g.x + g.ink_offset, text[g.index..].chars().next().unwrap())).collect::<Vec<_>>();
        painted.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(painted.iter().map(|p| p.1).collect::<String>(), "abc يبرع 123 גבא");
        assert!(l.estimated_bytes() > std::mem::size_of_val(&*l));
    }

    #[test]
    fn wrapped_rtl_resets_trailing_space_and_never_detaches_a_mark() {
        let text = "אב ג\u{05b7}ד";
        let l = layout(text, &[0..5, 5..text.len()]);
        assert_eq!(l.range_rects(0..4), vec![(0, 0., 20.)]);
        assert_eq!(l.range_rects(4..5), vec![(0, 20., 30.)]);
        assert_eq!(l.offset_at(12., 22.), 9);
        assert_eq!(l.offset_at(26., 22.), 5);
        assert_eq!(l.range_rects(5..9), vec![(1, 10., 30.)]);
        assert_eq!(l.line_width(&l.lines[1]), 30.);
        assert_eq!(l.caret(text.len()), (1, 0.));
        assert!(resolve("abc 你好 e\u{301} 👨‍👩‍👧‍👦").is_none());
    }

    #[test]
    fn normalize_preserves_advances_returned_in_visual_order() {
        let mut g = layout("abc", &[0..3]).glyphs.clone();
        g[0].index = 2;
        g[2].index = 0;
        g[1].x = 6.;
        normalize(&mut g, 0., 30.);
        assert_eq!(g.iter().map(|g| (g.index, g.x)).collect::<Vec<_>>(), [(0, 0.), (1, 10.), (2, 24.)]);
    }
}
