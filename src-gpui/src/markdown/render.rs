//! 块级语义渲染：pulldown-cmark 事件 → 与主题无关的显示列表。
//!
//! 显示列表只含相对块左上角的几何、文本布局和颜色角色，因此可按（块文本、行宽、缩放、断行模式、
//! 图片尺寸）缓存，切换主题不需要重排。文本项附带“渲染文本区间 → 块内源码偏移”的映射，
//! 用于点击定位、选区与搜索高亮。

use super::highlight;
use crate::embeds::{EmbedKind, EmbedState};
use crate::layout::{Caret, ColorRole, InlineAsset, InlineObject, InlineStyle, OBJECT_CHAR, ParaSpec, TextLayout, Wrap, layout_text};
use crate::theme::{Family, Metrics};
use crate::nomo_mark::parse::ParsedWindow;
use crate::nomo_mark::table::{ImplicitCell, cell_content_start};
use crate::nomo_mark::table_widths::{ColumnMeasures, LayoutKey as TableLayoutKey, TableWidths};
use crate::nomo_mark::image_properties::{self, ImageWidth};
use gpui::{Bounds, Pixels, Point, Window, point, px, size};
use pulldown_cmark::{Alignment, BlockQuoteKind, CodeBlockKind, Event, Parser, Tag, TagEnd};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[path = "table_layout.rs"]
mod table_layout;
#[path = "code_layout.rs"]
pub(crate) mod code_layout;

/// 与表格工具条共用的布局留白；始终占位，激活表格不改变正文高度。
pub(crate) const TABLE_TOOLBAR_SPACE: f32 = 42.0;

/// 渲染文本区间到块内源码偏移的映射段；`exact` 为真时逐字节对应，否则整段对应到 `source`。
#[derive(Clone, Debug)]
pub struct MapSeg {
    pub text: Range<usize>,
    pub source: usize,
    pub source_end: usize,
    pub exact: bool,
}
impl MapSeg {
    fn mapping(&self)->crate::nomo_mark::mapping::SourceSegment{
        crate::nomo_mark::mapping::SourceSegment{display:self.text.clone(),source:self.source..self.source_end,exact:self.exact}
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Paint {
    Border,
    SubtleBorder,
    CodeBg,
    CodeSlice { first: bool, last: bool },
    TocCard,
    CodeBorder,
    QuoteBorder,
    TableBorder,
    TableHeader,
    Surface,
    Role(ColorRole),
    CalloutBorder(ColorRole),
}

pub enum DisplayItem {
    CodeBody { x: f32, y: f32, w: f32, h: f32, source: Range<usize>, body: Box<code_layout::CodeViewport> },
    CodeHeader { x: f32, y: f32, w: f32, h: f32, source: usize, text: Rc<str>, expanded: Option<bool>, wrapped: bool },
    /// 代码语言标签的真实命中区域；文字仍由共享显示列表绘制。
    CodeLanguage { x: f32, y: f32, w: f32, h: f32, source: usize },
    BlockControls { x: f32, y: f32, w: f32, h: f32, source: Range<usize>, kind: &'static str },
    TocLink { x: f32, y: f32, w: f32, h: f32, source: usize, target: String },
    CalloutHeader { x: f32, y: f32, size: f32, button_offset: f32, source: usize, kind: BlockQuoteKind, role: ColorRole },
    /// 当前窗口内单元格的真实边界，供控件命中和矩形选区使用；不绘制正文。
    TableCell { x: f32, y: f32, w: f32, h: f32, table: usize, row: usize, column: usize, rowspan: usize, colspan: usize, source: Range<usize> },
    ImplicitTableCell { x: f32, y: f32, w: f32, h: f32, caret: Caret, table: usize, row: usize, cell: ImplicitCell },
    /// 宽表格及无法拆开的段落只在自己的矩形内横向滚动，宿主纵向调度保持原位。
    Horizontal {x:f32,y:f32,w:f32,h:f32,content_width:f32,source:Range<usize>,offset:Rc<std::cell::Cell<f32>>,layout:Box<BlockLayout>},
    Text { x: f32, y: f32, layout: Rc<TextLayout>, map: Vec<MapSeg> },
    Rect { x: f32, y: f32, w: f32, h: f32, paint: Paint, radius: f32, border: Option<Paint> },
    Image { x: f32, y: f32, w: f32, h: f32, path: Option<PathBuf>, source: Range<usize> },
    Checkbox { x: f32, y: f32, size: f32, checked: bool, source: usize },
    /// 代码块右上角的复制按钮；`text` 为代码正文。
    CopyButton { x: f32, y: f32, size: f32, text: Rc<str> },
    Disclosure { x:f32,y:f32,size:f32,source:usize,open:bool },
    /// 已渲染的公式或 Mermaid 图（位图在 `EmbedStore` 中，以 `key` 查找）；`source` 为块内源码偏移。
    Embed { x: f32, y: f32, w: f32, h: f32, key: u64, source: Range<usize> },
}

pub struct BlockLayout {
    pub height: f32,
    pub items: Vec<DisplayItem>,
}

enum PointHit<'a> {
    Text { layout: &'a TextLayout, map: &'a [MapSeg], x: f32, y: f32, next_code_line: Option<usize> },
    Object { caret: usize, source: Range<usize> },
}

impl PointHit<'_> {
    fn caret(self) -> Option<usize> {
        match self {
            Self::Text { layout, map, x, y, .. } => map_to_source(map, layout.offset_at(x, y)),
            Self::Object { caret, .. } => Some(caret),
        }
    }

    fn selection(self, whole_text: bool) -> Option<Range<usize>> {
        match self {
            Self::Text { layout, map, x, y, next_code_line } => {
                let display = if whole_text {
                    0..layout.text.len()
                } else {
                    layout.word_at(x, y)
                };
                let mut range = map_selection_to_source(map, display)?;
                // 代码块内部的换行连同下一行隐藏的容器前缀一起选中，末行保留闭围栏前的换行。
                if whole_text && let Some(next) = next_code_line { range.end = range.end.max(next); }
                Some(range)
            }
            Self::Object { source, .. } => Some(source),
        }
    }
}

impl BlockLayout {
    pub fn math_input_rect(&self) -> Option<(f32, f32, f32, f32)> {
        for item in &self.items {
            match item {
                DisplayItem::Text { x, y, layout, .. } => {
                    for (key, ox, oy, w, h) in layout.object_rects_clipped(f32::NEG_INFINITY..f32::INFINITY) {
                        if matches!(key, InlineAsset::MathInput) { return Some((x + ox, y + oy, w, h)); }
                    }
                }
                DisplayItem::Horizontal { x, y, w, offset, layout, .. } => {
                    if let Some((ix, iy, iw, ih)) = layout.math_input_rect() {
                        let left = (ix - offset.get()).max(0.0); let right = (ix + iw - offset.get()).min(*w);
                        if right > left { return Some((x + left, y + iy, right - left, ih)); }
                    }
                }
                _ => {}
            }
        }
        None
    }
    /// 标签命中区域来自同一份行内排版，包含宽表格的滚动裁切。
    pub fn comment_rects(&self) -> Vec<(Range<usize>, f32, f32, f32, f32, f32, Range<f32>)> {
        let mut rects = Vec::new();
        for item in &self.items {
            match item {
                DisplayItem::Text { x, y, layout, map } => {
                    for (at, key, ox, oy, w, h) in layout.object_rects_with_offsets(f32::NEG_INFINITY..f32::INFINITY) {
                        if let InlineAsset::Comment { font_size, .. } = key {
                            if let Some(segment) = map.iter().find(|segment| segment.text.contains(&at)) {
                                rects.push((segment.source..segment.source_end, x + ox, y + oy, w, h, f32::from_bits(*font_size), x + ox..x + ox + w));
                            }
                        }
                    }
                }
                DisplayItem::Horizontal { x, y, w, offset, layout, .. } => {
                    for (source, ix, iy, iw, ih, em, clip) in layout.comment_rects() {
                        let left = ix - offset.get();
                        let clip = (x + clip.start - offset.get()).max(*x)..(x + clip.end - offset.get()).min(x + w);
                        if clip.start < clip.end { rects.push((source, x + left, y + iy, iw, ih, em, clip)); }
                    }
                }
                _ => {}
            }
        }
        rects
    }
    pub fn selected_cell_rects(&self, ranges: &[Range<usize>]) -> Vec<(f32, f32, f32, f32)> {
        let mut rects = Vec::new();
        for item in &self.items {
            match item {
                DisplayItem::TableCell { x, y, w, h, source, .. } if ranges.iter().any(|r| r.start <= source.start && source.end <= r.end) =>
                    rects.push((*x, *y, *w, *h)),
                DisplayItem::Horizontal { x, y, w, offset, layout, .. } => {
                    for (ix, iy, iw, ih) in layout.selected_cell_rects(ranges) {
                        let left = (ix - offset.get()).max(0.0);
                        let right = (ix + iw - offset.get()).min(*w);
                        if right > left { rects.push((x + left, y + iy, right - left, ih)); }
                    }
                }
                _ => {}
            }
        }
        rects
    }
    pub fn table_cells(&self, table: usize) -> Vec<(usize, usize, usize, usize, f32, f32, f32, f32, Range<usize>)> {
        let mut cells = Vec::new();
        for item in &self.items {
            match item {
                DisplayItem::TableCell { x, y, w, h, table: id, row, column, rowspan, colspan, source } if *id == table =>
                    cells.push((*row, *column, *rowspan, *colspan, *x, *y, *w, *h, source.clone())),
                DisplayItem::ImplicitTableCell { x, y, w, h, table: id, row, cell, .. } if *id == table =>
                    cells.push((*row, cell.column, 1, 1, *x, *y, *w, *h, cell.row_end..cell.row_end)),
                DisplayItem::Horizontal { x, y, w, offset, layout, .. } => {
                    for (r, c, rs, cs, ix, iy, iw, ih, source) in layout.table_cells(table) {
                        let left = (ix - offset.get()).max(0.0);
                        let right = (ix + iw - offset.get()).min(*w);
                        if right > left { cells.push((r, c, rs, cs, x + left, y + iy, right - left, ih, source)); }
                    }
                }
                _ => {}
            }
        }
        cells
    }
    pub(crate) fn implicit_table_cell_at(&self, x: f32, y: f32) -> Option<ImplicitCell> {
        self.items.iter().find_map(|item| match item {
            DisplayItem::ImplicitTableCell { x: left, y: top, w, h, cell, .. }
                if x >= *left && x < left + w && y >= *top && y < top + h => Some(*cell),
            DisplayItem::Horizontal { x: left, y: top, w, h, offset, layout, .. }
                if x >= *left && x < left + w && y >= *top && y < top + h =>
                    layout.implicit_table_cell_at(x - left + offset.get(), y - top),
            _ => None,
        })
    }

    pub(crate) fn implicit_table_caret(&self, target: ImplicitCell) -> Option<Caret> {
        self.items.iter().find_map(|item| match item {
            DisplayItem::ImplicitTableCell { x, y, caret, cell, .. } if *cell == target =>
                Some(caret.translated(*x, *y)),
            DisplayItem::Horizontal { x, y, w, offset, layout, .. } =>
                layout.implicit_table_caret(target).and_then(|caret| {
                    let cx = f32::from(caret.line.left()) - offset.get();
                    (0.0 <= cx && cx < *w).then(|| caret.translated(x - offset.get(), *y))
                }),
            _ => None,
        })
    }
    /// 从本帧可见的位图矩形命中图片，宽表格内沿用自己的滚动裁切。
    pub(crate) fn find_visible_image(
        &self,
        origin: Point<Pixels>,
        clip: Bounds<Pixels>,
        accepts: &mut impl FnMut(&Range<usize>, Bounds<Pixels>) -> bool,
    ) -> Option<(Range<usize>, Bounds<Pixels>)> {
        let clipped = |x, y, w, h| Bounds::new(origin + point(px(x), px(y)), size(px(w), px(h))).intersect(&clip);
        let vertical = f32::from(clip.top() - origin.y)..f32::from(clip.bottom() - origin.y);
        self.items.iter().find_map(|item| match item {
            DisplayItem::Image { x, y, w, h, path: Some(_), source } => {
                let bounds = clipped(*x, *y, *w, *h);
                (!bounds.is_empty() && accepts(source, bounds)).then(|| (source.clone(), bounds))
            }
            DisplayItem::Horizontal { x, y, w, h, offset, layout, .. } => {
                let viewport = clipped(*x, *y, *w, (h - 8.0).max(0.0));
                if viewport.is_empty() { return None; }
                layout.find_visible_image(origin + point(px(x - offset.get()), px(*y)), viewport, accepts)
            }
            DisplayItem::Text { x, y, layout, map }
                if *y < vertical.end && y + layout.height() > vertical.start =>
            {
                layout.object_rects_with_offsets((vertical.start - y)..(vertical.end - y))
                    .find_map(|(at, asset, ox, oy, w, h)| {
                        if !matches!(asset, InlineAsset::Image(_)) { return None; }
                        let segment = map.iter().find(|segment| segment.text.contains(&at))?;
                        let source = segment.source..segment.source_end;
                        let bounds = clipped(x + ox, y + oy, w, h);
                        (!bounds.is_empty() && accepts(&source, bounds)).then_some((source, bounds))
                    })
            }
            _ => None,
        })
    }

    pub fn object_source_at(&self, x: f32, y: f32) -> Option<usize> {
        self.items.iter().find_map(|item| match item {
            DisplayItem::Horizontal { x: ix, y: iy, w, h, offset, layout, .. }
                if x >= *ix && x <= ix + w && y >= *iy && y < iy + h - 8.0 =>
                layout.object_source_at(x - ix + offset.get(), y - iy),
            DisplayItem::Image { x: ix, y: iy, w, h, source, .. }
                if x >= *ix && x <= ix + w && y >= *iy && y <= iy + h => Some(source.start),
            DisplayItem::BlockControls { x: ix, y: iy, w, h, source, .. }
                if x >= *ix && x <= ix + w && y >= *iy && y <= iy + h => Some(source.start),
            DisplayItem::Embed { x: ix, y: iy, w, h, source, .. }
                if x >= *ix && x <= ix + w && y >= *iy && y <= iy + h => Some(source.start),
            DisplayItem::Text { x: ix, y: iy, layout, map } => {
                let at = layout.object_at_point(x - ix, y - iy)?;
                map.iter().find(|segment| segment.text.contains(&at)).map(|segment| segment.source)
            }
            _ => None,
        })
    }

    /// 隐藏语法只能贴靠可见落点；不能把同一光标几何对应的源码前缀当作额外输入位置。
    pub fn nearest_caret(&self, source: usize) -> Option<usize> {
        let mut best = None;
        let mut accept = |next: usize| {
            if best.is_none_or(|old: usize| source.abs_diff(next) < source.abs_diff(old)) { best = Some(next); }
        };
        for item in &self.items {
            match item {
                DisplayItem::CodeBody { body, .. } => { if let Some(next) = body.code.nearest_caret(source) { accept(next); } }
                DisplayItem::Horizontal { layout, .. } => { if let Some(next) = layout.nearest_caret(source) { accept(next); } }
                DisplayItem::Text { map, .. } => {
                    for segment in map {
                        if segment.exact { accept(source.clamp(segment.source, segment.source_end)); }
                        else { accept(segment.source); accept(segment.source_end); }
                    }
                }
                DisplayItem::Image { source, .. } | DisplayItem::Embed { source, .. } | DisplayItem::BlockControls { source, .. } => {
                    accept(source.start); accept(source.end);
                }
                _ => {}
            }
        }
        best
    }

    pub fn horizontal_caret(&self, at: usize, unit: crate::nomo_mark::navigation::CursorUnit, forward: bool) -> Option<usize> {
        let mut best = None;
        let mut accept = |next| {
            if (forward && next > at && best.is_none_or(|old| next < old)) || (!forward && next < at && best.is_none_or(|old| next > old)) { best = Some(next); }
        };
        for item in &self.items {
            match item {
                DisplayItem::CodeBody { body, .. } => { if let Some(next) = body.code.horizontal_caret(at, unit, forward) { accept(next); } }
                DisplayItem::Horizontal { layout, .. } => { if let Some(next) = layout.horizontal_caret(at, unit, forward) { accept(next); } }
                DisplayItem::Image { source, .. } | DisplayItem::Embed { source, .. }
                | DisplayItem::BlockControls { source, kind: "rule", .. } => accept(if forward { if at < source.start { source.start } else { source.end } } else if at > source.end { source.end } else { source.start }),
                DisplayItem::Text { layout, map, .. } => {
                    let Some(first) = map.iter().map(|segment| segment.source).min() else { continue; };
                    let last = map.iter().map(|segment| segment.source_end).max().unwrap_or(first);
                    if at < first { if forward { accept(first); } continue; }
                    if at > last { if !forward { accept(last); } continue; }
                    let crosses_atom = |segment: &MapSeg| !segment.exact && if forward {
                        segment.source <= at && at < segment.source_end
                    } else {
                        segment.source < at && at <= segment.source_end
                    };
                    let Some(segment) = map.iter().min_by_key(|segment| {
                        (at.abs_diff(at.clamp(segment.source, segment.source_end)), !crosses_atom(segment))
                    }) else { continue; };
                    if crosses_atom(segment) {
                        // 图片标签等替代文字共用原子范围，只能跨过整个对象。
                        accept(if forward { segment.source_end } else { segment.source });
                        continue;
                    }
                    let offset = segment.mapping().to_display(at, at > segment.source && !segment.exact);
                    let next = crate::nomo_mark::navigation::boundary(&layout.text, offset, unit, forward);
                    if next != offset { if let Some(next) = map_to_source(map, next) { accept(next); } }
                }
                _ => {}
            }
        }
        best
    }

    pub fn line_boundary(&self, at: usize, end: bool) -> Option<usize> {
        self.line_boundary_with_affinity(at, end, false)
    }
    pub fn line_boundary_with_affinity(&self, at: usize, end: bool, upstream: bool) -> Option<usize> {
        let mut best = None;
        let mut distance = usize::MAX;
        let mut image_boundary = None;
        for item in &self.items {
            match item {
                DisplayItem::CodeBody { source, body, .. } if source.contains(&at) => return body.code.line_boundary_with_affinity(at, end, upstream),
                DisplayItem::Horizontal { source, layout, .. } if source.start <= at && at <= source.end => return layout.line_boundary_with_affinity(at, end, upstream),
                DisplayItem::Image { source, .. } | DisplayItem::Embed { source, .. }
                | DisplayItem::BlockControls { source, kind: "rule", .. } if source.start <= at && at <= source.end => {
                    let boundary = if end { source.end } else { source.start };
                    if at < source.end || upstream { return Some(boundary); }
                    image_boundary = Some(boundary);
                }
                DisplayItem::Text { layout, map, .. } => {
                    for segment in map {
                        let delta = at.abs_diff(at.clamp(segment.source, segment.source_end));
                        if delta >= distance { continue; }
                        let offset = segment.mapping().to_display(at, at > segment.source && !segment.exact);
                        let row = layout.caret_row(offset, upstream);
                        let line = &layout.lines[row];
                        if let Some(next) = map_to_source(map, if end { line.end } else { line.start }) { best = Some(next); distance = delta; }
                    }
                }
                _ => {}
            }
        }
        if distance == 0 { best } else { image_boundary.or(best) }
    }
    pub fn remember_text(&self, reuse: &mut crate::layout::TextLayoutReuse) {
        for item in &self.items {
            match item {
                DisplayItem::CodeBody { body, .. } => { body.code.remember_text(reuse); body.numbers.remember_text(reuse); }
                DisplayItem::Text { layout, .. } => reuse.remember(layout), DisplayItem::Horizontal { layout, .. } => layout.remember_text(reuse), _ => {}
            }
        }
    }
    pub fn estimated_bytes(&self) -> usize {
        self.items
            .iter()
            .map(|item| match item {
                DisplayItem::Text { layout, map, .. } => layout.estimated_bytes() + map.capacity() * std::mem::size_of::<MapSeg>(),
                DisplayItem::CodeBody { body, .. } => body.code.estimated_bytes() + body.numbers.estimated_bytes() + std::mem::size_of_val(&**body),
                DisplayItem::CodeHeader { text, .. } | DisplayItem::CopyButton { text, .. } => text.len() + 64,
                DisplayItem::TocLink { target, .. } => target.capacity() + 64,
                DisplayItem::Embed { .. } => 64,
                DisplayItem::Horizontal{layout,..}=>layout.estimated_bytes(),
                _ => 64,
            })
            .sum::<usize>() + self.items.capacity()*std::mem::size_of::<DisplayItem>()
    }

    pub(crate) fn adjacent_paragraph(&self, x: f32, y: f32, h: f32, edge: usize, down: bool) -> Option<(usize, f32)> {
        let (_, top, height) = self.caret_at_with_affinity(edge, down).unwrap_or((x, y, h));
        let boundary = if down { (top + height).max(y+h) } else { top.min(y) };
        self.adjacent_row(x, boundary, down)
    }

    /// 方向键只考虑当前行之外的落点。段距和卡片留白本身不占一行。
    pub(crate) fn adjacent_row(&self, x: f32, edge: f32, down: bool) -> Option<(usize, f32)> {
        let mut best = None;
        for item in &self.items {
            let (at, center, left, right) = match item {
                DisplayItem::Text { x: left, y, layout, map } => {
                    let h = layout.line_height;
                    let relative = (edge - y) / h - 0.5;
                    let Some(last) = layout.lines.len().checked_sub(1) else { continue; };
                    let last = last as f32;
                    let row = if down { relative.ceil().max(0.0) } else { relative.floor().min(last) };
                    if row < 0.0 || row > last { continue; }
                    let local_y = (row + 0.5) * h;
                    let right = left + layout.max_hit_width();
                    let rank = ((y + local_y - edge).abs(), (left - x).max(x - right).max(0.0));
                    if best.is_some_and(|(prior, _, _)| prior <= rank) { continue; }
                    let offset = layout.offset_at(x - left, local_y);
                    let Some(at) = map_to_source(map, offset) else { continue; };
                    (at, y + local_y, *left, right)
                }
                DisplayItem::Horizontal { x: left, y, w, offset, layout, .. } => {
                    let Some((at, center)) = layout.adjacent_row((x-left).clamp(0.0, *w) + offset.get(), edge-y, down) else { continue; };
                    (at, y + center, *left, left + w)
                }
                DisplayItem::CodeBody { x: left, y, w, h, body, .. } => {
                    let (width, height) = body.viewport(*w, *h);
                    let (sx, sy) = body.offset.get();
                    let local_y = if down { 0.0 } else { (height - 0.5).max(0.0) };
                    let Some(at) = body.code.source_at((x-left-body.gutter).clamp(0.0, width)+sx, local_y+sy) else { continue; };
                    (at, y + local_y, *left, left + w)
                }
                DisplayItem::Image { x: left, y, w, h, source, .. }
                | DisplayItem::Embed { x: left, y, w, h, source, .. }
                | DisplayItem::BlockControls { x: left, y, w, h, source, kind: "rule", .. } => {
                    let at = if x < left + w / 2.0 { source.start } else { source.end };
                    (at, y + h / 2.0, *left, left + w)
                }
                _ => continue,
            };
            let distance = if down { center - edge } else { edge - center };
            if distance < 0.0 { continue; }
            let rank = (distance, (left - x).max(x - right).max(0.0));
            if best.is_none_or(|(prior, _, _)| rank < prior) { best = Some((rank, at, center)); }
        }
        best.map(|(_, at, center)| (at, center))
    }

    /// 先匹配纵向最近的文本项，再比较横向距离，避免点击短行右侧时跳到其他段落。
    pub fn source_at(&self, x: f32, y: f32) -> Option<usize> {
        self.hit_at_point(x, y, false, false)?.caret()
    }

    pub(crate) fn pointer_source_at(&self, x: f32, y: f32) -> Option<usize> {
        self.hit_at_point(x, y, true, false)?.caret()
    }

    pub(crate) fn pointer_selection_at(&self, x: f32, y: f32, whole_text: bool) -> Option<Range<usize>> {
        self.hit_at_point(x, y, true, false)?.selection(whole_text)
    }

    fn hit_at_point(&self, x: f32, y: f32, pointer: bool, in_code: bool) -> Option<PointHit<'_>> {
        let mut cell: Option<&Range<usize>> = None;
        let mut best: Option<((f32, f32), PointHit<'_>)> = None;
        for (index, item) in self.items.iter().enumerate() {
            // 两种表格均先发出单元格边界，再发出该格的段落。鼠标落在格内后，
            // 只让该格的文字参与最近位置比较；键盘纵向移动仍按原视觉行查找。
            if pointer && let DisplayItem::TableCell { x: left, y: top, w, h, source, .. } = item
                && (*left..left + w).contains(&x) && (*top..top + h).contains(&y)
            {
                cell = Some(source);
                best = None;
                continue;
            }
            if let Some(cell) = cell {
                let DisplayItem::Text { map, .. } = item else { continue; };
                if !map.first().is_some_and(|seg| cell.start <= seg.source && seg.source_end <= cell.end) { continue; }
            }
            if let DisplayItem::CodeBody { x: ix, y: iy, w, h, body, .. } = item {
                let vertical = if y < *iy { iy-y } else if y > iy+h { y-iy-h } else { 0.0 };
                let horizontal = if x < *ix { ix-x } else if x > ix+w { x-ix-w } else { 0.0 };
                let distance = (vertical, horizontal);
                let (width, height) = body.viewport(*w, *h);
                let (sx, sy) = body.offset.get();
                if !best.as_ref().is_some_and(|(current, _)| *current <= distance)
                    && let Some(hit) = body.code.hit_at_point(
                        (x - ix - body.gutter).clamp(0.0, width) + sx,
                        (y - iy).clamp(0.0, height) + sy, false, true,
                    ) {
                    best = Some((distance, hit));
                }
                continue;
            }
            if let DisplayItem::Horizontal { x: ix, y: iy, w, h, offset, layout, .. } = item {
                let vertical = (iy - y).max(y - iy - h).max(0.0);
                let horizontal = (ix - x).max(x - ix - w).max(0.0);
                let distance = (vertical, horizontal);
                if !best.as_ref().is_some_and(|(current, _)| *current <= distance)
                    && let Some(hit) = layout.hit_at_point(
                        (x - ix).clamp(0.0, *w) + offset.get(), (y - iy).clamp(0.0, *h),
                        pointer && distance == (0.0, 0.0), in_code,
                    ) {
                    best = Some((distance, hit));
                }
                continue;
            }
            if let DisplayItem::Image { x: ix, y: iy, w, h, source, .. }
                | DisplayItem::Embed { x: ix, y: iy, w, h, source, .. }
                | DisplayItem::BlockControls { x: ix, y: iy, w, h, source, kind: "rule", .. } = item {
                if y >= *iy && y <= iy + h {
                    let distance = (0.0, (ix - x).max(x - (ix + w)).max(0.0));
                    if best.as_ref().is_none_or(|(current, _)| distance < *current) {
                        let edge = if x < ix + w / 2.0 { source.start } else { source.end };
                        best = Some((distance, PointHit::Object { caret: edge, source: source.clone() }));
                    }
                }
                continue;
            }
            let DisplayItem::Text { x: ix, y: iy, layout, map } = item else { continue };
            if map.is_empty() { continue; }
            let height = layout.height();
            let vertical = if y < *iy { iy - y } else if y > iy + height { y - iy - height } else { 0.0 };
            let right = ix + layout.max_hit_width();
            let horizontal = if x < *ix { ix-x } else if x > right { x-right } else { 0.0 };
            let distance = (vertical, horizontal);
            if best.as_ref().is_some_and(|(current, _)| *current <= distance) {
                continue;
            }
            let next_code_line = if in_code && let Some(DisplayItem::Text { map, .. }) = self.items.get(index + 1) {
                map.first().map(|seg| seg.source)
            } else { None };
            best = Some((distance, PointHit::Text { layout, map, x: x - ix, y: y - iy, next_code_line }));
        }
        best.map(|(_, hit)| hit).or_else(|| cell.map(|range| PointHit::Object {
            caret: range.start, source: range.start..range.start,
        }))
    }

    /// 块内源码区间在各文本项上的覆盖矩形（块坐标）。
    pub fn source_rects_clipped(&self, range: Range<usize>, clip: Range<f32>) -> Vec<(f32, f32, f32, f32)> {
        if range.is_empty() { return Vec::new(); }
        self.source_ranges_rects(&[range.start as u64..range.end as u64], 0, clip)
    }

    pub(crate) fn selection_rects(&self, range: Range<usize>, clip: Range<f32>, source: &str) -> Vec<(f32,f32,f32,f32)> {
        if range.is_empty() { return Vec::new(); }
        self.mapped_rects(&[range.start as u64..range.end as u64], 0, clip, Some(source.as_bytes()))
    }

    /// 按可见显示项遍历一次，用源码有序区间定位覆盖它的搜索结果。
    pub(crate) fn source_ranges_rects(&self, ranges: &[Range<u64>], base: u64, clip: Range<f32>) -> Vec<(f32, f32, f32, f32)> {
        self.mapped_rects(ranges, base, clip, None)
    }

    fn mapped_rects(&self, ranges: &[Range<u64>], base: u64, clip: Range<f32>, newlines: Option<&[u8]>) -> Vec<(f32, f32, f32, f32)> {
        let mut rects = Vec::new();
        if ranges.is_empty() { return rects; }
        let overlaps = |start: usize, end: usize| {
            let start = base + start as u64;
            let end = base + end as u64;
            let first = ranges.partition_point(|r| r.end <= start);
            let last = first + ranges[first..].partition_point(|r| r.start < end);
            &ranges[first..last]
        };
        for item in &self.items {
            if let DisplayItem::CodeBody { x, y, w, h, body, .. } = item {
                let (width, height) = body.viewport(*w, *h);
                if y + height < clip.start || *y > clip.end { continue; }
                let (dx, dy) = body.offset.get();
                for (sx, sy, sw, sh) in body.code.mapped_rects(ranges, base, (clip.start-y+dy).max(dy)..(clip.end-y+dy).min(dy+height), newlines) {
                    let left = (sx-dx).max(0.0); let right = (sx+sw-dx).min(width);
                    let top = (sy-dy).max(0.0); let bottom = (sy+sh-dy).min(height);
                    if right > left && bottom > top { rects.push((x+body.gutter+left, y+top, right-left, bottom-top)); }
                }
                continue;
            }
            if let DisplayItem::Horizontal{x,y,w,h,offset,layout,..}=item{
                if y + h < clip.start || *y > clip.end { continue; }
                for (sx,sy,sw,sh) in layout.mapped_rects(ranges,base,(clip.start-y)..(clip.end-y),newlines) {let left=(sx-offset.get()).max(0.0);let right=(sx+sw-offset.get()).min(*w);if right>left{rects.push((x+left,y+sy,right-left,sh));}}
                continue;
            }
            if let DisplayItem::Image{x,y,w,h,source,..} | DisplayItem::Embed{x,y,w,h,source,..}=item{
                if y + h < clip.start || *y > clip.end { continue; }
                if !overlaps(source.start,source.end).is_empty(){rects.push((*x,*y,*w,*h));}continue;
            }
            if let DisplayItem::BlockControls { x, y, w, h, source, kind: "rule", .. } = item {
                if y + h >= clip.start && *y <= clip.end && !overlaps(source.start,source.end).is_empty() {
                    rects.push((*x, *y, *w, *h));
                }
                continue;
            }
            let DisplayItem::Text { x, y, layout, map } = item else { continue };
            if y + layout.height() < clip.start || *y > clip.end { continue; }
            let rows = (((clip.start-y)/layout.line_height).floor().max(0.0) as usize)..(((clip.end-y)/layout.line_height).ceil().max(0.0) as usize).saturating_add(1);
            let first = rows.start.min(layout.lines.len());
            let last = rows.end.min(layout.lines.len());
            if first >= last { continue; }
            let before = rects.len();
            for seg in map {
                let mut source = seg.source..seg.source_end;
                if seg.exact {
                    source.start += layout.lines[first].start.saturating_sub(seg.text.start).min(seg.text.len());
                    // 保留可见行末换行符的选区宽度。
                    source.end = source.end.min(seg.source + layout.lines[last - 1].end.saturating_add(1).saturating_sub(seg.text.start));
                }
                if source.start >= source.end { continue; }
                for r in overlaps(source.start, source.end) {
                    let from = r.start.saturating_sub(base) as usize;
                    let to = r.end.saturating_sub(base) as usize;
                    let text = if seg.exact {
                        seg.text.start + (from.max(seg.source) - seg.source)..seg.text.start + (to.min(seg.source_end) - seg.source)
                    } else { seg.text.clone() };
                    for (line, x0, x1) in layout.range_rects_in(text, rows.clone()) {
                        rects.push((x + x0, y + line as f32 * layout.line_height, x1 - x0, layout.line_height));
                    }
                }
            }
            if let Some(source) = newlines {
                // 空行只有一个零宽锚点。仅在确实选中行尾时画出换行格，折行和单元格边界不添格子。
                if last == layout.lines.len() && let Some(seg) = map.last()
                    && let Some(b'\r' | b'\n') = source.get(seg.source_end)
                    && !overlaps(seg.source_end, seg.source_end + 1).is_empty() {
                    let width = layout.line_width(&layout.lines[last-1]);
                    rects.push((x + width, y + (last-1) as f32 * layout.line_height, layout.line_height * 0.22, layout.line_height));
                }
                // 一个视觉行可能被粗体、链接等映射切成多个片段。保留双向文字之间真实的空隙。
                let row = &mut rects[before..];
                if row.len() > 1 {
                    row.sort_unstable_by(|a,b| a.1.total_cmp(&b.1).then_with(|| a.0.total_cmp(&b.0)));
                    let mut keep = 0;
                    for i in 1..row.len() {
                        let (x,y,w,h) = row[i];
                        let prev = &mut row[keep];
                        if prev.1 == y && prev.3 == h && x <= prev.0 + prev.2 + 0.01 {
                            prev.2 = prev.2.max(x + w - prev.0);
                        } else {
                            keep += 1;
                            row[keep] = (x,y,w,h);
                        }
                    }
                    rects.truncate(before + keep + 1);
                }
            }
        }
        rects
    }

    /// 源码位置对应的精确光标几何；隐藏标记贴靠最近的可见边界。
    pub fn caret_at(&self, source: usize) -> Option<(f32,f32,f32)> {
        self.caret_at_with_affinity(source, false)
    }
    pub fn caret_at_with_affinity(&self, source: usize, upstream: bool) -> Option<(f32,f32,f32)> {
        self.locate_caret(source, upstream).map(Caret::geometry)
    }
    pub(crate) fn locate_caret(&self, source: usize, upstream: bool) -> Option<Caret> {
        let mut best = None;
        let mut distance = usize::MAX;
        let mut image_end = None;
        for item in &self.items {
            if let DisplayItem::CodeBody { x, y, source: range, body, .. } = item {
                if range.contains(&source) {
                    if let Some(caret) = body.code.locate_caret(source, upstream) {
                        let (dx, dy) = body.offset.get();
                        return Some(caret.translated(x + body.gutter - dx, y - dy));
                    }
                }
                continue;
            }
            if let DisplayItem::Horizontal{x,y,w,source:range,offset,layout,..}=item{
                if range.start<=source&&source<=range.end {
                    if let Some(mut caret) = layout.locate_caret(source, upstream) {
                        let sx = f32::from(caret.line.left()) - offset.get();
                        if sx < 0.0 || sx > *w { return None; }
                        // 手动滚动后屏外光标不穿出容器；IME 与可见光标使用同一落点。
                        caret.line.origin.x = px(sx.min((w - crate::layout::CARET_WIDTH).max(0.0)));
                        return Some(caret.translated(*x, *y));
                    }
                }
                continue;
            }
            if let DisplayItem::Image { x, y, w, h, source: range, .. }
                | DisplayItem::Embed { x, y, w, h, source: range, .. }
                | DisplayItem::BlockControls { x, y, w, h, source: range, kind: "rule", .. } = item {
                if range.start <= source && source <= range.end {
                    let caret_x = if source == range.start { *x } else { x + w };
                    let caret = Caret::new(caret_x, *y, *h);
                    if source < range.end || upstream { return Some(caret); }
                    // 文末虚拟续写行可能与图片右缘共用同一字节。
                    image_end = Some(caret);
                }
                continue;
            }
            let DisplayItem::Text { x,y,layout,map } = item else { continue };
            for segment in map {
                let at = source.clamp(segment.source,segment.source_end);
                let delta = source.abs_diff(at);
                if delta >= distance { continue; }
                let byte = segment.mapping().to_display(at,at>segment.source&&!segment.exact);
                best = Some((x, y, layout, byte));
                distance = delta;
            }
        }
        if distance != 0 && image_end.is_some() { return image_end; }
        let (x, y, layout, byte) = best?;
        let row = layout.caret_row(byte, upstream);
        let cx = layout.x_in_line(&layout.lines[row], byte);
        Some(layout.caret_box(x + cx, y + row as f32 * layout.line_height, row, byte))
    }
}

fn map_to_source(map: &[MapSeg], offset: usize) -> Option<usize> {
    let seg = map
        .iter()
        .find(|seg| offset >= seg.text.start && offset <= seg.text.end)
        .or_else(|| map.iter().rev().find(|seg| seg.text.end <= offset))
        .or(map.first())?;
    Some(seg.mapping().to_source(offset,false))
}

fn map_selection_to_source(map: &[MapSeg], display: Range<usize>) -> Option<Range<usize>> {
    // 共用的显示边界可能夹着隐藏的 Markdown 标记，两端都从选中的片段向内取值。
    let mut selected = map.iter().filter(|seg| seg.text.start < display.end && display.start < seg.text.end);
    if !display.is_empty() && let Some(first) = selected.next() {
        let last = selected.next_back().unwrap_or(first);
        return Some(first.mapping().to_source(display.start, false)..last.mapping().to_source(display.end, true));
    }
    let at = map_to_source(map, display.start)?;
    Some(at..at)
}

/// 渲染所需的外部环境：图片尺寸查询（未就绪返回 None 并由调用方排队解码）。
pub struct RenderEnv<'a> {
    pub metrics: Metrics,
    pub wrap: Wrap,
    pub base_dir: Option<&'a Path>,
    pub image_size: &'a dyn Fn(&Path) -> Option<(u32, u32)>,
    pub image_failure: &'a dyn Fn(&Path) -> Option<&'static str>,
    pub text_layouts: Option<&'a std::cell::RefCell<crate::layout::TextLayoutReuse>>,
    pub(crate) table_widths: &'a std::cell::RefCell<TableWidths>,
    /// 与表格源码映射相同的窗口内字节范围。
    pub(crate) table_composition: Option<Range<usize>>,
    pub(crate) table_spaces: Option<Range<usize>>,
    pub(crate) table_measure_revision: u64,
    /// 宽内容（表格）可用的最大宽度：从正文左缘到编辑区右缘，允许超出正文宽度。
    pub wide_width: f32,
    /// 设置“代码块行号”。
    pub code_line_numbers: bool,
    pub code_preview_lines: u32,
    pub slice_can_expand: bool,
    pub horizontal_code_fragment: bool,
    /// 设置“渲染行内代码”：关闭时行内代码按源码（含反引号）显示。
    pub inline_code: bool,
    pub block_open: Option<&'a std::collections::BTreeMap<u64, bool>>,
    pub code_wrapped: &'a std::collections::BTreeSet<u64>,
    pub source_base: u64,
    pub active_code: Option<usize>,
    pub comment_edit: Option<(Range<usize>, &'a str)>,
    pub math_edit: Option<(Range<usize>, &'a str)>,
    pub object_edit: Option<(Range<usize>, f32)>,
    pub(crate) locale: crate::ui::toolbar_i18n::ToolbarLocale,
    /// 查询公式或图表的渲染状态（返回缓存键与状态）；未请求过的条目由调用方登记后台渲染，此处视为渲染中。
    pub embed: &'a dyn Fn(EmbedKind, &str) -> (u64, EmbedState),
}

impl RenderEnv<'_> {
    fn layout(&self, spec: &ParaSpec, width: f32, window: &Window) -> Rc<TextLayout> {
        let resolved=spec.objects.iter().any(|object|object.width_percent.is_some() || (object.width > width && matches!(object.key, InlineAsset::Comment { .. }))).then(||{
            let mut resolved=spec.clone();
            for object in &mut resolved.objects {if let Some(percent)=object.width_percent.take(){
                let next=width*percent/100.0;let ratio=next/object.width.max(f32::EPSILON);
                object.width=next;object.ascent*=ratio;object.descent*=ratio;
            } else if object.width > width { crate::nomo_mark::comments::fit(object, width, window); }}
            resolved
        });
        let spec=resolved.as_ref().unwrap_or(spec);
        self.text_layouts.map_or_else(|| Rc::new(layout_text(spec, width, window)), |reuse| reuse.borrow_mut().layout(spec, width, window))
    }
}

struct ParaBuilder {
    text: String,
    spans: Vec<(Range<usize>, InlineStyle)>,
    map: Vec<MapSeg>,
    objects: Vec<InlineObject>,
    table_images: Vec<table_layout::ImageMetric>,
}

impl ParaBuilder {
    fn new() -> Self {
        Self { text: String::new(), spans: Vec::new(), map: Vec::new(), objects: Vec::new(), table_images: Vec::new() }
    }

    /// 追加一个行内对象（占位字符），整体映射到 `source`。
    fn push_object(&mut self, object: InlineObject, mut style: InlineStyle, source: usize) {
        // 图片链接通过对象的源码范围命中，位图省去文字下划线。
        if matches!(&object.key, InlineAsset::Image(_)) {
            style.underline = false;
        }
        let at = self.text.len();
        self.push(&OBJECT_CHAR.to_string(), style, Some((source, false)));
        self.objects.push(InlineObject { at, ..object });
    }

    fn is_empty(&self) -> bool {
        self.text.is_empty() && self.map.is_empty()
    }

    fn push(&mut self, text: &str, style: InlineStyle, source: Option<(usize, bool)>) {
        if text.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(text);
        let end = self.text.len();
        match self.spans.last_mut() {
            Some((range, last)) if *last == style && range.end == start => range.end = end,
            _ => self.spans.push((start..end, style)),
        }
        if let Some((source, exact)) = source {
            self.map.push(MapSeg { text: start..end, source, source_end: source + if exact { text.len() } else { 1 }, exact });
        }
    }

    /// 精细排版沿用中英文连接规则，折叠后的空格仍对应完整源码换行。
    fn push_joined_soft_break(&mut self, source: &str, range: Range<usize>, style: InlineStyle) {
        let left = self.text.chars().last();
        let right = source[range.end..].chars().find(|ch| !ch.is_whitespace());
        if !left.is_some_and(is_cjk) && !right.is_some_and(is_cjk) {
            self.push(" ", style, Some((range.start, false)));
            // 一个可见空格对应整个软换行，不能把 CRLF 右端映射到两个字节之间。
            if let Some(map) = self.map.last_mut() { map.source_end = range.end; }
        }
    }

    /// 延后输出源码空白，遇到下一段内容才在同一视觉行内插入一个空格。
    fn push_html_literal(&mut self, text: &str, source: usize, style: InlineStyle,
        space: &mut Option<(Range<usize>, InlineStyle)>) {
        let bytes = text.as_bytes();
        let mut cursor = 0;
        let mut literal_start = 0;
        while let Some(offset) = bytes[cursor..].iter().position(u8::is_ascii_whitespace) {
            let start = cursor + offset;
            let end = start + bytes[start..].iter().take_while(|byte| byte.is_ascii_whitespace()).count();
            cursor = end;
            // 节点内的普通单空格仍属于原样映射的文本片段。
            if start > 0 && end < bytes.len() && bytes[start..end] == [b' '] {
                continue;
            }
            if literal_start < start {
                self.flush_html_space(space);
                self.push(&text[literal_start..start], style.clone(), Some((source + literal_start, true)));
            }
            if !self.text.is_empty() && space.is_none() {
                *space = Some((source + start..source + end, style.clone()));
            }
            literal_start = end;
        }
        if literal_start < text.len() {
            self.flush_html_space(space);
            self.push(&text[literal_start..], style, Some((source + literal_start, true)));
        }
    }

    fn flush_html_space(&mut self, space: &mut Option<(Range<usize>, InlineStyle)>) {
        if let Some((source, style)) = space.take() {
            self.push(" ", style, Some((source.start, false)));
            // 只映射一段真实空白，跨行内标签的合并不会把标签包含进空格选区。
            self.map.last_mut().unwrap().source_end = source.end;
        }
    }
}

#[derive(Clone, Default)]
struct InlineState {
    bold: u8,
    italic: u8,
    strike: u8,
    link: u8,
    sup: u8,
    sub: u8,
    /// 只保留当前窗口最多 64 层的行内 HTML 样式，随段落释放。
    html: Vec<(String, HtmlStyle)>,
    html_overflow: usize,
    language: HyphenationLanguage,
}

impl InlineState {
    fn style(&self, base: &InlineStyle) -> InlineStyle {
        let mut style = base.clone();
        style.bold |= self.bold > 0;
        style.italic |= self.italic > 0;
        style.strike |= self.strike > 0;
        style.no_hyphenation |= self.link > 0 || self.language.excluded();
        if self.sup > 0 { style.shift = 1; }
        else if self.sub > 0 { style.shift = -1; }
        if self.link > 0 {
            style.color = ColorRole::Link;
            style.underline = true;
        }
        for (_, html) in &self.html { html.apply_to(&mut style); }
        style
    }

    /// 同一段 HTML 的结构标记先提供默认格式，随后行内 CSS 可明确取消链接下划线等。
    fn run_style(&self, base: &InlineStyle, formats: &[crate::nomo_mark::parse::InlineFormat]) -> InlineStyle {
        use crate::nomo_mark::parse::InlineFormat;
        if formats.is_empty() { return self.style(base); }
        let mut style = base.clone();
        for format in formats {
            match format {
                InlineFormat::Strong => style.bold = true, InlineFormat::Emphasis => style.italic = true,
                InlineFormat::Strike => style.strike = true, InlineFormat::Underline => style.underline = true,
                InlineFormat::Highlight => style.bg = 1, InlineFormat::Superscript => style.shift = 1,
                InlineFormat::Subscript => style.shift = -1,
                InlineFormat::Code => { style.mono = true; style.code_bg = true; style.no_hyphenation = true; style.color = ColorRole::InlineCode; }
                InlineFormat::Link => { style.underline = true; style.no_hyphenation = true; style.color = ColorRole::Link; }
            }
        }
        self.style(&style)
    }

    /// 容器和 HTML 表格复用同一套样式；只顺序扫描当前片段，不构建第二棵 HTML 树。
    fn advance(&mut self, source: &str, cursor: &mut usize, to: usize) {
        while *cursor < to {
            let Some(relative) = source[*cursor..to].find('<') else { *cursor = to; break; };
            let at = *cursor + relative;
            if source[at..to].starts_with("<!--") {
                *cursor = source[at..to].find("-->").map_or(to, |end| at + end + 3);
            } else if let Some(tag) = crate::nomo_mark::nomo_syntax::html_tag(&source[..to], at) {
                *cursor = tag.end;
                self.apply_tag(tag, true);
            } else { *cursor = at + 1; }
        }
    }

    fn end_html(&mut self) {
        // 不完整的样式不能泄露到下一段。保留当前窗口栈的容量供下个段落复用。
        if !self.html.is_empty() {
            self.html.clear();
            self.html_overflow = 0;
        }
        if !self.language.scopes.is_empty() {
            self.language.scopes.clear();
            self.language.overflow = 0;
        }
    }

    fn apply_html(&mut self, html: &str) -> Option<bool> {
        let html = html.trim();
        let tag = crate::nomo_mark::nomo_syntax::html_tag(html, 0)?;
        if tag.end != html.len() { return None; }
        self.apply_tag(tag, false)
    }

    fn apply_tag(&mut self, tag: crate::nomo_mark::nomo_syntax::HtmlTag, in_container: bool) -> Option<bool> {
        self.language.tag(&tag);
        match tag.name.as_str() {
            "br" => return Some(false),
            "wbr" => return Some(true),
            "a" | "code" | "kbd" | "b" | "strong" | "i" | "em" | "s" | "del" | "strike"
            | "u" | "ins" | "mark" | "sup" | "sub" | "small" | "big" | "span" | "font" => {}
            "p" | "div" | "center" | "section" | "summary" | "article" | "header" | "footer"
            | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "figure" | "figcaption" | "blockquote"
            | "ul" | "ol" | "li" | "dl" | "dd" | "dt" | "pre" | "table" | "thead" | "tbody"
            | "tfoot" | "tr" | "th" | "td" if in_container => {}
            _ => return None,
        }
        if tag.self_closing { return Some(true); }
        if tag.closing {
            if self.html_overflow > 0 { self.html_overflow -= 1; }
            else if let Some(index) = self.html.iter().rposition(|(name, _)| name == &tag.name) {
                self.html.truncate(index);
            }
        } else if self.html.len() >= 64 {
            self.html_overflow += 1;
        } else {
            let style = HtmlStyle::parse(&tag);
            self.html.push((tag.name, style));
        }
        Some(true)
    }
}


/// 原版按最近的 p/li/td/th/span/a[lang] 决定英文断词；只保留最多 64 层的小型语言状态。
#[derive(Clone, Default)]
struct HyphenationLanguage {
    scopes: Vec<(String, bool)>,
    overflow: usize,
}
impl HyphenationLanguage {
    fn excluded(&self) -> bool {
        self.overflow > 0 || self.scopes.last().is_some_and(|(_, excluded)| *excluded)
    }
    fn tag(&mut self, tag: &crate::nomo_mark::nomo_syntax::HtmlTag) {
        if !matches!(tag.name.as_str(), "p" | "li" | "td" | "th" | "span" | "a") || tag.self_closing { return; }
        if tag.closing {
            if self.overflow > 0 { self.overflow -= 1; }
            else if let Some(index) = self.scopes.iter().rposition(|(name, _)| name == &tag.name) { self.scopes.truncate(index); }
            return;
        }
        let language = tag.attrs.get("lang");
        if self.scopes.is_empty() && self.overflow == 0 && language.is_none() { return; }
        if self.scopes.len() >= 64 || self.overflow > 0 { self.overflow = self.overflow.saturating_add(1); return; }
        let excluded = language.map_or_else(|| self.excluded(), |language| {
            !(language.is_empty() || language.eq_ignore_ascii_case("en")
                || language.get(..3).is_some_and(|prefix| prefix.eq_ignore_ascii_case("en-")))
        });
        self.scopes.push((tag.name.clone(), excluded));
    }

}

/// 属性解析与结构模型共用同一套带边界、引号及实体处理的规则。
fn html_attr(html: &str, name: &str) -> Option<String> {
    let start = html.len() - html.trim_start().len();
    let tag = crate::nomo_mark::nomo_syntax::html_tag(html, start)?;
    tag.attrs.get(name).map(|value| html_escape::decode_html_entities(value).into_owned())
}

use crate::nomo_mark::html_style::HtmlStyle;

fn strip_tags(html: &str) -> String {
    let mut output = String::with_capacity(html.len());
    let mut inside = false;
    for ch in html.chars() {
        match ch {
            '<' => inside = true,
            '>' => inside = false,
            _ if !inside => output.push(ch),
            _ => {}
        }
    }
    output
}

enum Container {
    List { next: Option<u64>, depth: usize },
    Item { marker_pending: bool, number: Option<u64>, depth: usize, task: Option<(bool, usize)> },
    Quote { start_y: f32, x: f32, width: f32, role: Option<ColorRole> },
    Footnote { indent: f32, min_bottom: f32 },
}

fn paragraph_end_gap(containers: &[Container], paragraph_gap: f32) -> f32 {
    // 松列表会给原有首段补上 Paragraph 事件，不能因此拉大所有列表行。
    // 同一项的后续段落仍由 begin_paragraph 保留段距。
    if matches!(containers.last(), Some(Container::Item { .. })) { 0.0 } else { paragraph_gap }
}

struct Builder<'a> {
    env: &'a RenderEnv<'a>,
    window: &'a Window,
    width: f32,
    source: &'a str,
    items: Vec<DisplayItem>,
    y: f32,
    indent: f32,
    containers: Vec<Container>,
    para: ParaBuilder,
    inline: InlineState,
    base: InlineStyle,
    font_size: f32,
    line_height: f32,
    pending_gap: f32,
    heading: Option<u8>,
    /// 本行已经输出块图，换行时不再为光标锚点单独排出空行。
    block_images: bool,
    in_html_block: bool,
    /// `<p align="...">` 包裹图片时的对齐方式。
    html_align: Option<String>,
    controlled: bool,
    code_slice: Option<(u64, u64, bool)>,
    code_slice_mid_line: bool,
    code_slice_empty: bool,
    html_page: Option<&'a crate::nomo_mark::protocol::ParseContext>,
    details:Vec<usize>,
    details_frames: Vec<(usize, f32)>,
    closed_details:std::collections::HashSet<usize>,
}

/// 只处理同一语义窗口内由独立 HTML 块包围的 Markdown。遇到其它 HTML 块即放弃
/// 当前候选，完整 HTML 片段仍交给 HtmlFragment。只在布局遇到候选标签后才推进迭代器。
fn markdown_alignments(parsed: &ParsedWindow) -> impl Iterator<Item = (usize, usize, &'static str)> + '_ {
    let mut depth = 0usize;
    let mut opening: Option<(usize, String, &'static str)> = None;
    parsed.events.iter().filter_map(move |(event, range)| {
        match event {
            Event::Start(tag) => {
                depth += 1;
                if !matches!(tag, Tag::HtmlBlock) { return None; }
            }
            Event::End(_) => { depth = depth.saturating_sub(1); return None; }
            _ => return None,
        }
        let previous = opening.take();
        if depth != 1 { return None; }
        let raw = parsed.source[range.clone()].trim();
        if !alignment_marker(raw) || raw.contains(['\n', '\r']) { return None; }
        let tag = crate::nomo_mark::nomo_syntax::html_tag(raw, 0)?;
        if tag.end != raw.len() || tag.self_closing || !matches!(tag.name.as_str(), "div" | "center") {
            return None;
        }
        if tag.closing {
            let (start, name, align) = previous?;
            return (name == tag.name && tag.attrs.is_empty()).then_some((start, range.start, align));
        }
        let align = tag.attrs.get("style").and_then(|css| css.split(';').rev().find_map(|entry| {
            let (name, value) = entry.split_once(':')?;
            name.trim().eq_ignore_ascii_case("text-align").then_some(value.trim())
        })).or_else(|| tag.attrs.get("align").map(|value| value.trim()))
            .or_else(|| (tag.name == "center").then_some("center"))?;
        let align = ["left", "center", "right"].into_iter().find(|key| key.eq_ignore_ascii_case(align))?;
        opening = Some((range.start, tag.name, align));
        None
    })
}

fn alignment_marker(raw: &str) -> bool {
    let Some(name) = raw.strip_prefix('<') else { return false; };
    let name = name.strip_prefix('/').unwrap_or(name);
    name.get(..3).is_some_and(|head| head.eq_ignore_ascii_case("div"))
        || name.get(..6).is_some_and(|head| head.eq_ignore_ascii_case("center"))
}


/// 控件入口：解析已在适配层完成，此处不创建解析器或读取正文。
pub fn layout_parsed(parsed: &ParsedWindow, revealed: &[Range<usize>], details_open:&std::collections::BTreeMap<u64,bool>,width: f32, env: &RenderEnv, window: &Window) -> BlockLayout {
    let closed:Vec<_>=parsed.details.iter().filter(|block|!details_open.get(&(parsed.identity.from_byte+block.source.start as u64)).copied().unwrap_or(block.default_open)).collect();
    let starts:Vec<_>=closed.iter().map(|block|block.source.start).collect();
    let mut events = parsed.with_blank_paragraphs(parsed.display_events(revealed));
    if !closed.is_empty() {
        events.retain(|(_, range)| !closed.iter().any(|block| block.body.start <= range.start && range.end <= block.body.end));
    }
    layout_events(parsed, width, env, window, events.into_iter(), revealed, Some(&parsed.context), &starts)
}

/// 看当前行的显示事件。图片的替代文字、宽度属性和外层链接都不算正文。
/// 只在行首图片或精细排版的软换行处查看，遇到实际文字就停。
fn image_line(parsed: &ParsedWindow, events: &[(Event<'_>, Range<usize>)], first_end: Option<usize>) -> bool {
    let source = &parsed.source;
    let mut image_end = first_end.unwrap_or(0);
    for (event, span) in events {
        if matches!(event, Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::BlockQuote(_))) {
            break;
        }
        if span.end <= image_end { continue; }
        match event {
            Event::Start(Tag::Image { .. }) if !parsed.context.reference_target_pending(span) => {
                let attrs = image_properties::markdown_attributes(&source[span.end..]);
                image_end = span.end + attrs.map_or(0, |(len, ..)| len);
            }
            Event::Start(Tag::Link { .. } | Tag::Emphasis | Tag::Strong | Tag::Strikethrough)
            | Event::End(TagEnd::Link | TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough) => {}
            Event::Text(_) if source[span.start.max(image_end)..span.end].trim().is_empty() => {}
            Event::SoftBreak | Event::HardBreak | Event::Start(Tag::List(_)) => break,
            _ => return false,
        }
    }
    image_end > 0
}

fn layout_events<'a>(parsed: &ParsedWindow, width: f32, env: &RenderEnv, window: &Window,
    mut events: std::vec::IntoIter<(Event<'a>, Range<usize>)>, revealed: &[Range<usize>],context:Option<&crate::nomo_mark::protocol::ParseContext>,closed_details:&[usize]) -> BlockLayout {
    let source = parsed.source.as_ref();
    let html_tables = parsed.html_tables.as_slice();
    let html_fragments = parsed.html_fragments.as_slice();
    let mut alignments = markdown_alignments(parsed).peekable();
    let metrics = env.metrics;
    let mut builder = Builder {
        html_page: context.filter(|ctx| ctx.table_slice.as_ref().is_some_and(|s| s.html)),
        code_slice_mid_line: context.and_then(|ctx| ctx.code_slice.as_ref()).is_some_and(|s| s.starts_mid_line),
        code_slice_empty: context.and_then(|ctx| ctx.code_slice.as_ref()).is_some_and(|s| s.body_end == s.body_start),
        code_slice: context.and_then(|ctx| ctx.code_slice.as_ref()).map(|slice| (slice.line_offset, slice.preceding_bytes, slice.continues)),
        env,
        window,
        width,
        source,
        items: Vec::new(),
        y: 0.0,
        indent: 0.0,
        containers: Vec::new(),
        para: ParaBuilder::new(),
        inline: InlineState::default(),
        base: InlineStyle::default(),
        font_size: metrics.body_size(),
        line_height: metrics.body_line_height(),
        pending_gap: 0.0,
        heading: None,
        block_images: false,
        in_html_block: false,
        html_align: None,
        controlled: context.is_some(),
        details:Vec::new(),details_frames:Vec::new(),closed_details:closed_details.iter().copied().collect(),
    };
    if let Some(context)=context{
        use crate::nomo_mark::protocol::AncestorContainer;
        for ancestor in &context.ancestors{match ancestor{
            AncestorContainer::Quote=>builder.begin_quote(None, 0),
            AncestorContainer::ListItem{number}=>{
                builder.indent+=metrics.list_indent();builder.containers.push(Container::Item{marker_pending:false,number:*number,depth:0,task:None});
            },
            AncestorContainer::Details{..}=>builder.indent+=16.0*metrics.zoom,
        }}
    }
    if let Some(kind) = context.and_then(|ctx| ctx.paged_object.as_deref()) {
        match kind {
            "front_matter" => builder.front_matter(0..source.len()),
            "fence" | "math_display" | "unclosed_math_display" | "unclosed_front_matter" => {
                let message = match kind {
                    "unclosed_math_display" => env.locale.app_text("editor.mathUnclosed").to_owned(),
                    "unclosed_front_matter" => env.locale.app_text("editor.metadataUnclosed").to_owned(),
                    _ => env.locale.app_format("editor.embedTooLarge", &[
                        ("kind", if kind == "fence" { env.locale.app_text("preview.diagram") } else { env.locale.text("formula") }),
                        ("size", &(crate::embeds::MAX_SPEC_BYTES / 1024 / 1024).to_string()),
                    ]),
                };
                let note = builder.note_layout(&message, ColorRole::Caution, width);
                let height = note.height();
                builder.items.push(DisplayItem::Text { x: builder.indent, y: builder.y, layout: note.into(), map: vec![] });
                builder.y += height;
            }
            _ => {}
        }
        if matches!(kind, "front_matter" | "fence" | "math_display" | "unclosed_math_display" | "unclosed_front_matter") { return builder.finish(true); }
    }
    if context.is_none()&&source.starts_with("---") && (source.ends_with("---") || source.ends_with("...")) && source.lines().count() >= 2 {
        builder.front_matter(0..source.len());
        return builder.finish(context.is_some_and(|context| context.has_following_block));
    }
    use crate::nomo_mark::table_inline;
    let mut image_attributes = None;
    while let Some((event, range)) = events.next() {
        let Some((event, range)) = table_inline::after_atom(source, event, range, &image_attributes) else { continue; };
        if let Some((edited, height)) = env.object_edit.as_ref().filter(|(edited, _)| range.start == edited.start && range.end >= edited.end) {
            builder.flush_paragraph(); builder.apply_gap();
            builder.items.push(DisplayItem::BlockControls { x: builder.indent, y: builder.y, w: builder.width - builder.indent,
                h: *height, source: edited.clone(), kind: "object-edit" });
            builder.y += height; builder.gap(metrics.paragraph_gap());
            while events.as_slice().first().is_some_and(|(_, span)| span.start < edited.end) { events.next(); }
            continue;
        }
        if builder.controlled && matches!(&event, Event::Html(html) if html.trim_start().starts_with("<!-- toc -->")) {
            if let Some(end) = source[range.start..].find("<!-- /toc -->") {
                let end = range.start + end + "<!-- /toc -->".len();
                builder.toc(range.start..end);
                while events.as_slice().first().is_some_and(|(_, range)| range.start < end) { events.next(); }
                builder.in_html_block = false;
                continue;
            }
        }
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    builder.begin_heading(level as u8);
                    if builder.controlled && source[range.clone()].trim_matches(['#',' ','\t','\r','\n']).is_empty() {
                        let at=range.start+source[range.clone()].trim_end_matches(['\r','\n']).len();
                        builder.empty_anchor(at);
                    }
                }
                Tag::Paragraph => { builder.begin_paragraph(); if builder.controlled && range.is_empty() { builder.empty_anchor(range.start); } },
                Tag::BlockQuote(kind) => builder.begin_quote(kind, range.start),
                Tag::CodeBlock(kind) => {
                    let lang = match &kind {
                        CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or("").to_lowercase(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    let mut text = String::new();
                    let mut text_start = None;
                    let mut text_map=Vec::new();
                    while let Some((event, inner)) = events.next() {
                        match event {
                            Event::Text(chunk) => {
                                // 解析器可能把 CRLF 的 LF 单独发为文本事件，空代码行的落点应在 CR 前。
                                let start = if chunk.starts_with('\n') && source[..inner.start].ends_with('\r') {
                                    inner.start - 1
                                } else { inner.start };
                                text_start.get_or_insert(start);
                                for segment in crate::nomo_mark::mapping::text_segments(&chunk, &source[start..inner.end], start) {
                                    text_map.push(MapSeg{text:text.len()+segment.display.start..text.len()+segment.display.end,source:segment.source.start,source_end:segment.source.end,exact:segment.exact});
                                }
                                text.push_str(&chunk);
                            }
                            Event::End(TagEnd::CodeBlock) => break,
                            _ => {}
                        }
                    }
                    let mut empty_start = source[range.clone()].find('\n').map_or(range.end, |end| range.start + end + 1);
                    if text.is_empty() {
                        let tail = &source[empty_start..range.end];
                        empty_start += tail.len() - tail.trim_start_matches([' ', '\t', '>']).len();
                    }
                    // 未闭合围栏末尾的真实换行属于正文，删除末行文字后仍须保留该行的光标落点。
                    let open_tail = !builder.code_slice.is_some_and(|(_,_,more)| more) && matches!(kind, CodeBlockKind::Fenced(_))
                        && text_map.last().is_some_and(|seg| seg.source_end == range.end)
                        && source[..range.end].ends_with('\n');
                    let body = if open_tail { text.as_str() } else { text.strip_suffix('\n').unwrap_or(&text) };
                    builder.code_block(&lang, body, text_start.unwrap_or(empty_start), &text_map, range.clone());
                }
                Tag::List(start) => {
                    builder.flush_paragraph();
                    let depth = builder.containers.iter().filter(|container| matches!(container, Container::List { .. })).count();
                    builder.containers.push(Container::List { next: start, depth });
                    if depth == 0 {
                        builder.gap(0.0);
                    }
                }
                Tag::Item => {
                    builder.flush_paragraph();
                    let (number, depth) = match builder.containers.iter_mut().rev().find(|container| matches!(container, Container::List { .. })) {
                        Some(Container::List { next, depth }) => {
                            let number = *next;
                            if let Some(value) = next {
                                *value += 1;
                            }
                            (number, *depth)
                        }
                        _ => (None, 0),
                    };
                    let empty_item = events.as_slice().first().is_some_and(|(event, _)| matches!(event, Event::End(TagEnd::Item)));
                    // 空项的解析范围可能包含后续空行及其缩进。标记和光标都只取首行。
                    let raw = &source[range.clone()];
                    let raw = if empty_item { raw.split(['\r', '\n']).next().unwrap_or_default() }
                        else { raw.trim_end_matches(['\r', '\n']) };
                    // 行尾也能结束 Markdown 列表标记。输入分隔空格前直接排原文，保留每个字符的光标位置。
                    if builder.controlled && empty_item && raw.ends_with(['-', '+', '*', '.', ')']) {
                        events.next(); // 与当前空项配对的 End(Item)
                        builder.begin_paragraph();
                        builder.para.push(raw, builder.base.clone(), Some((range.start, true)));
                        builder.end_paragraph();
                        continue;
                    }
                    builder.indent += metrics.list_indent();
                    builder.containers.push(Container::Item { marker_pending: true, number, depth, task: None });
                    if builder.controlled && (empty_item || crate::nomo_mark::commands::structural_prefix_len(raw)==Some(raw.len())) {
                        builder.empty_anchor(range.start+raw.len());
                    }
                }
                Tag::FootnoteDefinition(label) => {
                    builder.flush_paragraph();
                    builder.gap(metrics.paragraph_gap() * 0.5);
                    builder.apply_gap();
                    let zoom = metrics.zoom;
                    builder.items.push(DisplayItem::Rect { x: builder.indent, y: builder.y, w: builder.width - builder.indent, h: 1.0,
                        paint: Paint::Border, radius: 0.0, border: None });
                    builder.y += 10.0 * zoom;
                    let spec = ParaSpec::plain(label.to_string(), InlineStyle { color: ColorRole::Link, bold: true, ..Default::default() },
                        Family::Text, metrics.body_size() * 0.75, metrics.body_line_height() * 0.9, Wrap::Greedy);
                    let badge = env.layout(&spec, (builder.width * 0.2).max(24.0 * zoom), window);
                    let w = (badge.max_line_width() + 8.0 * zoom).max(24.0 * zoom); let h = badge.height();
                    builder.items.push(DisplayItem::Rect { x: builder.indent, y: builder.y, w, h, paint: Paint::Surface, radius: 4.0 * zoom, border: Some(Paint::Border) });
                    builder.items.push(DisplayItem::Text { x: builder.indent + 4.0 * zoom, y: builder.y, layout: badge,
                        map: vec![MapSeg { text: 0..label.len(), source: range.start, source_end: range.start, exact: false }] });
                    builder.items.push(DisplayItem::TocLink { x: builder.indent, y: builder.y, w, h, source: range.start, target: format!("#fnref-{}", label.replace('%', "%25")) });
                    builder.containers.push(Container::Footnote { indent: w + 10.0 * zoom, min_bottom: builder.y + h });
                    builder.indent += w + 10.0 * zoom;
                    builder.font_size = metrics.body_size() * 0.9;
                    builder.line_height = metrics.body_line_height() * 0.9;
                }
                Tag::Table(alignments) => {
                    builder.flush_paragraph();
                    let table = collect_table(&mut events, alignments, source,range,env,context,revealed,window);
                    builder.table(table, revealed, context);
                }
                Tag::Emphasis => builder.inline.italic += 1,
                Tag::Strong => builder.inline.bold += 1,
                Tag::Strikethrough => builder.inline.strike += 1,
                Tag::Superscript => builder.inline.sup += 1,
                Tag::Subscript => builder.inline.sub += 1,
                Tag::Link { .. } => builder.inline.link += 1,
                Tag::Image { dest_url, title, .. } => {
                    let pending = context.is_some_and(|context| context.reference_target_pending(&range));
                    let (image, image_source) = table_inline::image(source, &mut events, &dest_url, &title, range.clone());
                    image_attributes = (range.end < image_source.end).then_some(range.end..image_source.end);

                    let style = InlineStyle { color: ColorRole::Link, ..Default::default() };
                    if pending {
                        let label = if image.alt.is_empty() { &image.src } else { &image.alt };
                        builder.para.push(&env.locale.app_format("editor.imageLabel", &[("label", label)]), style, Some((image_source.start, false)));
                        if let Some(map) = builder.para.map.last_mut() { map.source_end = image_source.end; }
                        continue;
                    }
                    let width = ImageWidth::parse(&image.width);
                    // 只在第一张图判断一次，避免每张图都扫描同一行或重复请求尺寸。
                    if builder.block_images || (builder.para.text.trim_start().is_empty()
                        && (env.base_dir.is_some() || embedded_display(&image.src))
                        && image_line(parsed, events.as_slice(), Some(image_source.end))) {
                        let align = (!image.align.is_empty()).then_some(image.align).or_else(|| builder.html_align.clone());
                        builder.apply_gap();
                        builder.draw_marker();
                        builder.image_with(&image.src, &image.alt, width, align.as_deref(), image_source);
                        builder.block_images = true;
                        continue;
                    }
                    let atom = crate::nomo_mark::html_table::InlineAtom::Image {
                        src: image.src, alt: image.alt, width, height: None, align: None,
                    };
                    let index = builder.para.objects.len();
                    push_table_atom(&mut builder.para, &atom, image_source, style, env, builder.window);
                    if width.is_none() && let Some(object) = builder.para.objects.get_mut(index) {
                        fit_inline_image(object, builder.line_height);
                    }
                }
                Tag::HtmlBlock => {
                    let raw = &source[range.clone()];
                    if crate::nomo_mark::html_table::raw_block(raw) {
                        builder.flush_paragraph();
                        for (event, line) in events.by_ref() {
                            match event {
                                Event::End(TagEnd::HtmlBlock) => break,
                                Event::Html(_) => {
                                    let text = source[line.clone()].trim_end_matches(['\r', '\n']);
                                    let style = InlineStyle { mono: true, color: ColorRole::Muted, ..Default::default() };
                                    builder.para.push(text, style, Some((line.start, true)));
                                    builder.flush_paragraph_continued();
                                }
                                _ => {}
                            }
                        }
                        continue;
                    }
                    if alignment_marker(raw.trim_start()) {
                        while alignments.peek().is_some_and(|&(_, end, _)| end < range.start) { alignments.next(); }
                        if let Some(&(start, end, align)) = alignments.peek()
                            && (start == range.start || end == range.start) {
                            builder.flush_paragraph();
                            if start == range.start { builder.html_align = Some(align.to_owned()); }
                            else { builder.html_align = None; alignments.next(); }
                            while let Some((event, _)) = events.next() {
                                if matches!(event, Event::End(TagEnd::HtmlBlock)) { break; }
                            }
                            continue;
                        }
                    }

                    if builder.controlled && ((range.start == 0 && env.source_base == 0 && crate::nomo_mark::nomo_syntax::front_matter_end(raw).is_some())
                        || (raw.trim().starts_with("<!--") && raw.trim().ends_with("-->") && raw.contains('\n') && !raw.trim_start().starts_with("<!-- toc -->"))) {
                        builder.html_line(raw, range.clone(), None);
                        while let Some((event, _)) = events.next() { if matches!(event, Event::End(TagEnd::HtmlBlock)) { break; } }
                        continue;
                    }
                    let first = html_fragments.partition_point(|f| f.source.start < range.start);
                    let tail = &html_fragments[first..];
                    let fragments = &tail[..tail.partition_point(|f| f.source.end <= range.end)];
                    let mut previous = range.start;
                    let complete = !fragments.is_empty() && fragments.iter().all(|fragment| {
                        let adjacent = previous <= fragment.source.start && source[previous..fragment.source.start].trim().is_empty();
                        previous = fragment.source.end; adjacent
                    }) && source[previous..range.end].trim().is_empty();
                    if complete {
                        for fragment in fragments { builder.html_fragment(fragment, html_tables, revealed); }
                        while let Some((event, _)) = events.next() { if matches!(event, Event::End(TagEnd::HtmlBlock)) { break; } }
                        continue;
                    }
                    if let Some(table)=html_tables.iter().find(|table|range.start<=table.source.start&&table.source.end<=range.end&&source[range.start..table.source.start].trim().is_empty()) {
                        builder.html_table(table,revealed);
                        while let Some((event,_))=events.next(){if matches!(event,Event::End(TagEnd::HtmlBlock)){break;}}
                        continue;
                    }
                    builder.begin_paragraph();
                    builder.in_html_block = true;
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Heading(level) => { builder.end_heading(level as u8); builder.inline.end_html(); },
                TagEnd::Paragraph => { builder.end_paragraph(); builder.inline.end_html(); },
                TagEnd::BlockQuote(_) => builder.end_quote(),
                TagEnd::List(_) => {
                    builder.flush_paragraph();
                    builder.containers.pop();
                    if !builder.containers.iter().any(|container| matches!(container, Container::Item { .. })) {
                        builder.gap(metrics.paragraph_gap());
                    }
                }
                TagEnd::Item => {
                    // 紧凑列表没有段落分隔，块图后沿用列表项自己的间距。
                    if builder.block_images { builder.pending_gap = 0.0; }
                    builder.flush_paragraph();
                    builder.inline.end_html();
                    builder.containers.pop();
                    builder.indent -= metrics.list_indent();
                    builder.y += 4.0 * metrics.zoom;
                }
                TagEnd::FootnoteDefinition => {
                    builder.flush_paragraph();
                    if let Some(Container::Footnote { indent, min_bottom }) = builder.containers.pop() { builder.indent -= indent; builder.y = builder.y.max(min_bottom); }
                    builder.font_size = metrics.body_size();
                    builder.line_height = metrics.body_line_height();
                }
                TagEnd::Emphasis => builder.inline.italic = builder.inline.italic.saturating_sub(1),
                TagEnd::Strong => builder.inline.bold = builder.inline.bold.saturating_sub(1),
                TagEnd::Strikethrough => builder.inline.strike = builder.inline.strike.saturating_sub(1),
                TagEnd::Superscript => builder.inline.sup = builder.inline.sup.saturating_sub(1),
                TagEnd::Subscript => builder.inline.sub = builder.inline.sub.saturating_sub(1),
                TagEnd::Link => builder.inline.link = builder.inline.link.saturating_sub(1),
                TagEnd::HtmlBlock => {
                    builder.flush_paragraph();
                    builder.in_html_block = false;
                    builder.gap(metrics.paragraph_gap());
                }
                _ => {}
            },
            Event::Text(text) => {
                if builder.controlled && text.is_empty() && range.is_empty() { builder.empty_anchor(range.start); }
                let exact = text.len() == range.len() && source.get(range.clone()) == Some(text.as_ref());
                let mut style = builder.inline.style(&builder.base);
                if is_revealed(revealed, range.clone()) { style.color = ColorRole::Muted; }
                builder.para.push(&text, style, Some((range.start, exact)));
                if let Some(map) = builder.para.map.last_mut() { map.source_end = range.end; }
            }
            Event::Code(_) if !env.inline_code => {
                let raw = &source[range.clone()];
                let style = builder.inline.style(&builder.base);
                builder.para.push(raw, style, Some((range.start, true)));
            }
            Event::Code(code) => {
                let slice = &source[range.clone()];
                let inner = slice.find(code.as_ref()).map_or(range.start, |at| range.start + at);
                let style = InlineStyle { mono: true, code_bg: true, color: ColorRole::InlineCode, ..builder.inline.style(&builder.base) };
                builder.para.push(&code, style, Some((inner, slice.contains(code.as_ref()))));
            }
            Event::InlineMath(tex) => {
                if !push_math_input(&mut builder.para, &range, builder.font_size, builder.width - builder.indent, env) {
                    // 行内公式整体占一个位置，前后光标都应落在分隔符外。
                    builder.inline_math(&tex, range.start);
                    if let Some(map) = builder.para.map.last_mut() { map.source_end = range.end; }
                }
            }
            Event::DisplayMath(tex) => builder.display_math(&tex, range.clone()),
            Event::InlineHtml(html) if crate::nomo_mark::comments::is_lint_directive(&html) => {},
            Event::InlineHtml(html) if builder.controlled && crate::nomo_mark::comments::content(&html).is_some() => {
                let content = crate::nomo_mark::comments::content(&html).unwrap();
                push_comment(&mut builder.para, &content, range, builder.font_size, env, window);
            }
            Event::InlineHtml(html) => {
                if let Some(run) = builder.controlled.then(|| crate::nomo_mark::comments::span_at(source, range.start)).flatten() {
                    if let Some(crate::nomo_mark::html_table::InlineAtom::Comment(content)) = run.atom {
                        push_comment(&mut builder.para, &content, run.source.clone(), builder.font_size, env, window);
                        while events.as_slice().first().is_some_and(|(event, range)| !matches!(event, Event::Start(_) | Event::End(_))
                            && run.source.start <= range.start && range.end <= run.source.end) { events.next(); }
                        continue;
                    }
                }
                if html.get(..4).is_some_and(|tag| tag.eq_ignore_ascii_case("<img"))
                    && let Some(run) = crate::nomo_mark::html_table::atom_at(source, range.start)
                    && run.source == range
                    && let Some(atom @ crate::nomo_mark::html_table::InlineAtom::Image { .. }) = run.atom
                {
                    let style = builder.inline.style(&builder.base);
                    push_table_atom(&mut builder.para, &atom, range, style, env, window);
                    continue;
                }
                match builder.inline.apply_html(&html) {
                Some(true) => {}
                Some(false) => builder.line_break(range),
                None => {
                    let style = InlineStyle { mono: true, color: ColorRole::Muted, ..Default::default() };
                    builder.para.push(&html, style, Some((range.start, html.len() == range.len())));
                }
                }
            },
            Event::Html(html) => {
                let start = range.end - source[range.clone()].trim_start().len();
                let fragment = html_fragments.binary_search_by_key(&start, |fragment| fragment.source.start)
                    .ok().map(|index| &html_fragments[index]);
                if let Some(fragment) = fragment.filter(|fragment| !fragment.label.starts_with("<summary>")
                    && fragment.source.end <= range.end && source[fragment.source.end..range.end].trim().is_empty()) {
                    builder.html_fragment(fragment, html_tables, revealed);
                } else {
                    builder.html_line(&html, range, fragment);
                }
            }
            Event::FootnoteReference(label) => {
                let style = InlineStyle { color: ColorRole::Link, shift: 1, footnote: true, ..builder.base.clone() };
                builder.para.push(&label, style, Some((range.start, false)));
                if let Some(map) = builder.para.map.last_mut() { map.source_end = range.end; }
            }
            Event::SoftBreak => {
                if env.wrap != Wrap::KnuthPlass || builder.block_images || image_line(parsed, events.as_slice(), None) {
                    builder.line_break(range);
                    continue;
                }
                builder.para.push_joined_soft_break(source, range, builder.inline.style(&builder.base));
            }
            Event::HardBreak => builder.line_break(range),
            Event::Rule => builder.rule(range),
            Event::TaskListMarker(checked) => {
                // 换行也能触发任务解析，文末却不能。空任务在真正输入分隔符前仍可逐字编辑。
                if builder.controlled && matches!(source.as_bytes().get(range.end), Some(b'\r' | b'\n'))
                    && matches!(events.as_slice().first(), Some((Event::End(TagEnd::Item), _)))
                {
                    builder.para.push(&source[range.clone()], builder.base.clone(), Some((range.start, true)));
                    continue;
                }
                if let Some(Container::Item { task, .. }) = builder.containers.last_mut() {
                    let at = source[range.clone()].find('[').map_or(range.start, |offset| range.start + offset);
                    *task = Some((checked, at));
                }
            }
        }
    }
    builder.flush_paragraph();
    if let Some(context)=context{
        use crate::nomo_mark::protocol::AncestorContainer;
        for ancestor in context.ancestors.iter().rev(){match ancestor{
            AncestorContainer::Quote=>builder.end_quote(),
            AncestorContainer::ListItem{..}=>{builder.containers.pop();builder.indent-=metrics.list_indent();},
            AncestorContainer::Details{..}=>builder.indent-=16.0*metrics.zoom,
        }}
    }
    builder.finish(context.is_some_and(|context| context.has_following_block))
}

fn is_cjk(ch: char) -> bool {
    matches!(ch as u32, 0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x2FA1F)
}

struct TableData {
    source:Range<usize>,
    alignments: Vec<Alignment>,
    rows: Vec<(bool, usize, Vec<ParaBuilder>)>,
}

impl TableData {
    fn cell_at_source(&self, at: usize) -> Option<(bool, usize, &ParaBuilder)> {
        let row = self.rows.partition_point(|(_, end, _)| *end <= at);
        let (header, _, cells) = self.rows.get(row)?;
        let column = cells.iter().position(|cell| cell.map.iter().any(|m| m.source <= at && at < m.source_end))?;
        Some((*header, column, &cells[column]))
    }
}

fn push_comment(para: &mut ParaBuilder, content: &str, range: Range<usize>, font_size: f32, env: &RenderEnv, window: &Window) {
    let edit = env.comment_edit.as_ref().filter(|(target, _)| *target == range);
    let content = edit.map_or(content, |(_, text)| *text);
    let object = crate::nomo_mark::comments::object(content, env.locale.text("empty_comment"), edit.is_some(), font_size, env.metrics.zoom, window);
    para.push_object(object, InlineStyle::default(), range.start);
    if let Some(map) = para.map.last_mut() { map.source_end = range.end; }
}

fn push_math_input(para: &mut ParaBuilder, range: &Range<usize>, em: f32, available: f32, env: &RenderEnv) -> bool {
    let Some((_, text)) = env.math_edit.as_ref().filter(|(target, _)| target == range) else { return false; };
    let width = (text.chars().take(64).count() as f32 * em * 0.65 + 20.0 * env.metrics.zoom)
        .max(72.0 * env.metrics.zoom).min(available.max(32.0)).min(480.0 * env.metrics.zoom);
    para.push_object(InlineObject { at: 0, width, width_percent: None, ascent: em * 1.2, descent: em * 0.35, key: InlineAsset::MathInput }, InlineStyle::default(), range.start);
    if let Some(map) = para.map.last_mut() { map.source_end = range.end; }
    true
}

fn embedded_display(url: &str) -> bool {
    crate::embedded_images::is_data(url) || crate::embedded_images::is_key(std::path::Path::new(url))
}

fn display_image_path(url: &str, base: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    let key = std::path::Path::new(url);
    if crate::embedded_images::is_key(key) {
        return crate::embedded_images::lookup(key).map(|_| key.to_owned());
    }
    crate::images::resolve_source(url, base)
}

fn push_table_atom(para: &mut ParaBuilder, atom: &crate::nomo_mark::html_table::InlineAtom, range: Range<usize>, mut style: InlineStyle, env: &RenderEnv, window: &Window) {
    use crate::nomo_mark::html_table::InlineAtom;
    if matches!(atom, InlineAtom::Math(_)) && push_math_input(para, &range, 14.0 * env.metrics.zoom, 320.0 * env.metrics.zoom, env) { return; }
    if let InlineAtom::Comment(content) = atom {
        push_comment(para, content, range, 14.0 * env.metrics.zoom, env, window);
        return;
    }
    let start = para.text.len();
    let mut fallback = match atom {
        InlineAtom::Image { src, alt, .. } => {
            let label = if alt.is_empty() && !embedded_display(src) && !src.contains("://") { src } else { alt };
            env.locale.app_format("editor.imageLabel", &[("label", label)])
        }
        _ => atom.display_text(),
    };
    let object = match atom {
        InlineAtom::Math(tex) => {
            let (key, state) = (env.embed)(EmbedKind::Math { display: false }, tex);
            if let EmbedState::Ready(info) = state {
                let scale = (14.0 * 1.55 * env.metrics.zoom * 1.3 / info.height).min(1.0);
                Some(InlineObject { at: 0, width: info.width * scale, width_percent:None, ascent: (info.height - info.depth) * scale, descent: info.depth * scale, key: InlineAsset::Embed(key) })
            } else { style.color = ColorRole::Accent; None }
        }
        InlineAtom::Image { src, width, height, align, .. } => {
            let path = display_image_path(src, env.base_dir);
            path.and_then(|path| {
                let size = (env.image_size)(&path);
                if let Some(reason) = (env.image_failure)(&path) {
                    let detail = if crate::images::is_http_image(&path) || crate::embedded_images::is_key(&path) { &fallback } else { src };
                    fallback = env.locale.app_format("editor.imageStatus", &[("status", reason), ("detail", detail)]);
                }
                size.map(|(w, h)| (path, w, h))
            }).filter(|(_, w, h)| *w > 0 && *h > 0).map(|(path, w, h)| {
                // 百分比在最终单元格宽度确定后解析；先保留非零的固有比例。
                let (display_w, display_h, width_percent) = inline_image_dimensions(w, h, *width, *height, env.metrics.zoom);
                // 对齐进入测量几何，绘制、命中和光标共用同一基线。
                let em = env.metrics.body_size();
                let descent = match align.as_deref() {
                    Some("middle" | "absmiddle") => (display_h * 0.5 - em * 0.3).max(0.0),
                    Some("top" | "texttop") => (display_h - em).max(0.0),
                    Some("bottom") => (em * 0.2).min(display_h),
                    _ => 0.0,
                };
                InlineObject { at: 0, width: display_w, width_percent, ascent: display_h - descent, descent, key: InlineAsset::Image(path) }
            })
        }
        InlineAtom::Comment(_) => { style.color = ColorRole::Muted; style.bg = 1; None }
        InlineAtom::Footnote(id) => { style.color = ColorRole::Link; style.shift = 1; style.footnote = true; fallback = id.clone(); None }
    };
    if let Some(object) = object { para.push_object(object, style, range.start); }
    else { para.push(&fallback, style, Some((range.start, false))); }
    if let InlineAtom::Image { width, align, .. } = atom {
        let intrinsic = para.objects.last().filter(|object| object.at == start && matches!(object.key, InlineAsset::Image(_))).map(|o| o.width);
        para.table_images.push(table_layout::ImageMetric {
            text: start..para.text.len(),
            width: match width { Some(ImageWidth::Pixels(value)) => Some(value * env.metrics.zoom), _ => intrinsic },
            align: match align.as_deref() { Some("center") => Some(Alignment::Center), Some("right") => Some(Alignment::Right), Some("left") => Some(Alignment::Left), _ => None },
        });
    }
    if let Some(map) = para.map.last_mut() { map.source_end = range.end; }
}

/// 同一段的所有折行共用行高。未指定宽度的行内图最多占一行，避免大图撑高相邻文字行。
fn fit_inline_image(image: &mut InlineObject, line_height: f32) {
    let height = image.ascent + image.descent;
    if height > line_height {
        let scale = line_height / height;
        image.width *= scale;
        image.ascent *= scale;
        image.descent *= scale;
    }
}

fn inline_image_dimensions(w: u32, h: u32, width: Option<ImageWidth>, height: Option<f32>, zoom: f32) -> (f32, f32, Option<f32>) {
    let ratio = w as f32 / h as f32;
    let (width, height, percent) = match (width, height) {
        (Some(ImageWidth::Pixels(width)), height) => (width, height.unwrap_or(width / ratio), None),
        (Some(ImageWidth::Percent(percent)), _) => (w as f32, h as f32, Some(percent)),
        (None, Some(height)) => (height * ratio, height, None),
        (None, None) => (w as f32, h as f32, None),
    };
    (width * zoom, height * zoom, percent)
}

fn is_revealed(markers: &[Range<usize>], part: Range<usize>) -> bool {
    markers.iter().any(|marker| marker.start <= part.start && part.end <= marker.end)
}

fn collect_table<'a>(events: &mut impl Iterator<Item = (Event<'a>, Range<usize>)>, alignments: Vec<Alignment>, source:&str,range:Range<usize>,env:&RenderEnv,context:Option<&crate::nomo_mark::protocol::ParseContext>,revealed:&[Range<usize>],window:&Window) -> TableData {
    use crate::nomo_mark::{html_table::{self, InlineAtom}, table_inline};
    let mut table = TableData { source:range,alignments, rows: Vec::new() };
    let mut in_head = false;
    let mut inline = InlineState::default();
    let mut skip = None;
    let mut cell_range: Option<Range<usize>> = None;
    while let Some((event, range)) = events.next() {
        let Some((event, range)) = table_inline::after_atom(source, event, range, &skip) else { continue; };
        match event {
            Event::Start(Tag::TableHead) => {
                in_head = true;
                table.rows.push((true, range.end, Vec::new()));
            }
            Event::End(TagEnd::TableHead) => in_head = false,
            Event::Start(Tag::TableRow) => table.rows.push((in_head, range.end, Vec::new())),
            Event::Start(Tag::TableCell) => {
                inline = InlineState::default();
                cell_range = Some(range.clone());
                if let Some((header, row_end, cells)) = table.rows.last_mut() {
                    let mut cell = ParaBuilder::new();
                    if *header || !ImplicitCell::matches(&range, *row_end) {
                        let start = cell_content_start(source, &range);
                        cell.map.push(MapSeg { text: 0..0, source: start, source_end: start, exact: true });
                    }
                    cells.push(cell);
                }
            }
            Event::End(TagEnd::TableCell) => {
                // GFM 省略格尾空白，只补回光标或选区需要的部分。
                if let Some(span) = cell_range.take()
                    && let Some(spaces) = &env.table_spaces
                    && span.start < spaces.start && spaces.end <= span.end
                    && let Some(cell) = table.rows.last_mut().and_then(|(_, _, cells)| cells.last_mut())
                {
                    cell.push(&source[spaces.clone()], InlineStyle::default(), Some((spaces.start, true)));
                }
            }
            Event::Start(Tag::Strong) => inline.bold += 1,
            Event::End(TagEnd::Strong) => inline.bold = inline.bold.saturating_sub(1),
            Event::Start(Tag::Emphasis) => inline.italic += 1,
            Event::End(TagEnd::Emphasis) => inline.italic = inline.italic.saturating_sub(1),
            Event::Start(Tag::Strikethrough) => inline.strike += 1,
            Event::End(TagEnd::Strikethrough) => inline.strike = inline.strike.saturating_sub(1),
            Event::Start(Tag::Superscript) => inline.sup += 1,
            Event::End(TagEnd::Superscript) => inline.sup=inline.sup.saturating_sub(1),
            Event::Start(Tag::Subscript) => inline.sub += 1,
            Event::End(TagEnd::Subscript) => inline.sub=inline.sub.saturating_sub(1),
            Event::InlineHtml(html) => {
                if let Some(run) = html_table::atom_at(source, range.start).filter(|run| cell_range.as_ref().is_some_and(|cell| run.source.end <= cell.end)) {
                    if let Some(cell) = table.rows.last_mut().and_then(|(_, _, cells)| cells.last_mut()) {
                        push_table_atom(cell, run.atom.as_ref().unwrap(), run.source.clone(), inline.style(&InlineStyle::default()), env, window);
                    }
                    skip = Some(run.source);
                } else {
                    match inline.apply_html(&html) {
                        Some(true) => {}
                        Some(false) => {
                            if let Some(cell) = table.rows.last_mut().and_then(|(_, _, cells)| cells.last_mut()) { cell.push("\n", inline.style(&InlineStyle::default()), Some((range.start, false))); if let Some(map)=cell.map.last_mut(){map.source_end=range.end;} }
                        }
                        None => {
                            if let Some(cell) = table.rows.last_mut().and_then(|(_, _, cells)| cells.last_mut()) { cell.push(&html, InlineStyle { mono: true, color: ColorRole::Muted, ..inline.style(&InlineStyle::default()) }, Some((range.start, true))); }
                        }
                    }
                }
            },
            Event::Start(Tag::Link { .. }) => inline.link += 1,
            Event::End(TagEnd::Link) => inline.link = inline.link.saturating_sub(1),
            Event::Start(Tag::Image { dest_url, title, .. }) => {
                let pending = context.is_some_and(|context| context.reference_target_pending(&range));
                let (image, range) = table_inline::image(source, events, &dest_url, &title, range);
                let atom = InlineAtom::Image { src: image.src, alt: image.alt, width: ImageWidth::parse(&image.width), height: None, align: Some(image.align) };
                if let Some(cell) = table.rows.last_mut().and_then(|(_, _, cells)| cells.last_mut()) {
                    if pending {
                        cell.push(&atom.display_text(), inline.style(&InlineStyle::default()), Some((range.start, false)));
                        if let Some(map) = cell.map.last_mut() { map.source_end = range.end; }
                    } else {
                        push_table_atom(cell, &atom, range.clone(), inline.style(&InlineStyle::default()), env, window);
                    }
                }
                skip = Some(range);
            }
            Event::Text(text) => {
                if let Some(cell) = table.rows.last_mut().and_then(|(_, _, cells)| cells.last_mut()) {
                    let exact = source.get(range.clone())==Some(text.as_ref());
                    let mut style = inline.style(&InlineStyle::default());
                    if is_revealed(revealed, range.clone()) { style.color = ColorRole::Muted; }
                    cell.push(&text, style, Some((range.start, exact)));
                    if let Some(map)=cell.map.last_mut(){map.source_end=range.end;}
                }
            }
            Event::Code(code) => {
                if let Some(cell) = table.rows.last_mut().and_then(|(_, _, cells)| cells.last_mut()) {
                    let style = InlineStyle { mono: true, code_bg: true, color: ColorRole::InlineCode, ..inline.style(&InlineStyle::default()) };
                    let raw = &source[range.clone()];
                    let ticks = raw.bytes().take_while(|&b| b == b'`').count();
                    if let Some(content) = raw.get(ticks..raw.len() - ticks)
                        && let Some(segments) = crate::nomo_mark::mapping::table_code_segments(&code, content, range.start + ticks)
                    {
                        let start = cell.text.len();
                        cell.push(&code, style, None);
                        cell.map.extend(segments.into_iter().map(|segment| MapSeg {
                            text: start + segment.display.start..start + segment.display.end,
                            source: segment.source.start, source_end: segment.source.end, exact: segment.exact,
                        }));
                        continue;
                    }
                    let inner = raw.find(code.as_ref()).map(|offset| range.start + offset);
                    cell.push(&code, style, Some((inner.unwrap_or(range.start), inner.is_some())));
                    if inner.is_none(){if let Some(map)=cell.map.last_mut(){map.source_end=range.end;}}
                }
            }
            Event::InlineMath(tex) | Event::DisplayMath(tex) => {
                if let Some(cell) = table.rows.last_mut().and_then(|(_, _, cells)| cells.last_mut()) {
                    push_table_atom(cell, &InlineAtom::Math(tex.to_string()), range, inline.style(&InlineStyle::default()), env, window);
                }
            }
            Event::FootnoteReference(id) => {
                if let Some(cell) = table.rows.last_mut().and_then(|(_, _, cells)| cells.last_mut()) { push_table_atom(cell, &InlineAtom::Footnote(id.to_string()), range, inline.style(&InlineStyle::default()), env, window); }
            }
            Event::End(TagEnd::Table) => break,
            _ => {}
        }
    }
    table
}

impl Builder<'_> {
    fn base_for_container(&self) -> InlineStyle {
        for container in self.containers.iter().rev() {
            if let Container::Quote { role, .. } = container {
                return InlineStyle { color: role.unwrap_or(ColorRole::QuoteFg), ..Default::default() };
            }
        }
        InlineStyle::default()
    }

    fn gap(&mut self, amount: f32) {
        self.pending_gap = self.pending_gap.max(amount);
    }

    fn apply_gap(&mut self) {
        if !self.items.is_empty() {
            self.y += self.pending_gap;
        }
        self.pending_gap = 0.0;
    }

    fn apply_table_gap(&mut self) {
        if self.controlled {
            // 窗口首块也要保留工具条空间，不能依赖前一段落或另一窗口的段距。
            self.y += self.pending_gap.max(TABLE_TOOLBAR_SPACE * self.env.metrics.zoom);
            self.pending_gap = 0.0;
        } else {
            self.apply_gap();
        }
    }

    fn begin_paragraph(&mut self) {
        self.flush_paragraph();
        let in_item = matches!(self.containers.last(), Some(Container::Item { marker_pending: false, .. }));
        if in_item {
            self.gap(self.env.metrics.paragraph_gap() * 0.5);
        } else if matches!(self.containers.last(), Some(Container::List { .. })) {
            // 列表项之间的空段在首次组字前就占用与拆成两组后相同的段距。
            self.gap(self.env.metrics.paragraph_gap());
        }
        self.base = if self.heading.is_some() { self.base.clone() } else { self.base_for_container() };
    }

    fn begin_heading(&mut self, level: u8) {
        let (size, top, _) = self.env.metrics.heading(level);
        if self.controlled && !self.items.is_empty() { self.gap(top); }
        self.heading = Some(level);
        self.font_size = size;
        self.line_height = size * 1.35;
        self.base = InlineStyle { bold: true, color: ColorRole::Heading, ..self.base_for_container() };
    }

    fn end_heading(&mut self, level: u8) {
        self.flush_paragraph();
        if self.controlled { self.gap(self.env.metrics.heading(level).2); }
        self.heading = None;
        self.font_size = self.env.metrics.body_size();
        self.line_height = self.env.metrics.body_line_height();
        self.base = self.base_for_container();
    }

    fn end_paragraph(&mut self) {
        self.flush_paragraph();
        self.gap(paragraph_end_gap(&self.containers, self.env.metrics.paragraph_gap()));
    }

    fn spec(&self, para: ParaBuilder) -> (ParaSpec, Vec<MapSeg>) {
        let spec = ParaSpec {
            text: para.text,
            spans: para.spans,
            base: self.base.clone(),
            family: Family::Text,
            font_size: self.font_size,
            line_height: self.line_height,
            wrap: if self.heading.is_some() { Wrap::Greedy } else { self.env.wrap },
            objects: para.objects,
        };
        (spec, para.map)
    }

    fn empty_anchor(&mut self, at:usize) {
        self.para.map.push(MapSeg{text:self.para.text.len()..self.para.text.len(),source:at,source_end:at,exact:true});
    }
    fn flush_paragraph(&mut self) {
        if std::mem::take(&mut self.block_images) && self.para.text.trim().is_empty() {
            self.para = ParaBuilder::new();
            return;
        }
        if self.para.is_empty() {
            return;
        }
        self.apply_gap();
        let para = std::mem::replace(&mut self.para, ParaBuilder::new());
        let (spec, map) = self.spec(para);
        // 缩进耗尽宽度时仍把滚动入口留在控件内，不再虚构 40px 可用空间。
        let x = self.indent.min((self.width - 1.0).max(0.0));
        let available = (self.width - x).max(1.0);
        let width = (available - spec.hanging_gutter(self.window.scale_factor())).max(1.0);
        let layout = table_layout::layout_with_image_width(&spec, width, available, self.env, self.window);
        self.draw_marker();
        let height = layout.height();
        let content_width = layout.max_hit_width();
        if content_width > available + 0.001 {
            // 保留禁则组、行内代码和图片的完整尺寸，复用已有滚动、选区和光标显露逻辑。
            let source = map.iter().map(|seg| seg.source).min().unwrap_or(0)
                ..map.iter().map(|seg| seg.source_end).max().unwrap_or(0);
            self.items.push(DisplayItem::Horizontal {
                x, y: self.y, w: available, h: height + 8.0,
                content_width: content_width + crate::layout::CARET_WIDTH + 1.0 / self.window.scale_factor(),
                source, offset: Rc::default(),
                layout: Box::new(BlockLayout { height, items: vec![DisplayItem::Text { x: 0.0, y: 0.0, layout, map }] }),
            });
            self.y += height + 8.0;
            return;
        }
        let free = (width - layout.max_line_width()).max(0.0);
        let offset = match self.html_align.as_deref() { Some("center") => free / 2.0, Some("right") => free, _ => 0.0 };
        self.items.push(DisplayItem::Text { x: x + offset, y: self.y, layout, map });
        self.y += height;
    }

    /// 硬换行：结束当前视觉段，下一段紧贴（无段距），保持同一缩进与样式。
    fn line_break(&mut self, source: Range<usize>) {
        if self.controlled {
            self.empty_anchor(source.start);
        }
        self.flush_paragraph_continued();
        if self.controlled {
            // 即使尚未输入文字，也保留下一行的高度、命中和光标位置。
            self.empty_anchor(source.end);
        }
    }

    fn flush_paragraph_continued(&mut self) {
        let gap = self.pending_gap;
        self.flush_paragraph();
        self.pending_gap = gap.min(0.0);
    }

    /// 在列表项第一段的首行左侧画项目符号、序号或任务复选框。
    fn draw_marker(&mut self) {
        let metrics = self.env.metrics;
        let indent = self.indent;
        let y = self.y;
        let line_height = self.line_height;
        let Some(Container::Item { marker_pending, number, depth, task }) = self.containers.iter_mut().rev().find(|container| matches!(container, Container::Item { .. })) else {
            return;
        };
        if !*marker_pending {
            return;
        }
        *marker_pending = false;
        if let Some((checked, source)) = *task {
            let size = 15.0 * metrics.zoom;
            let x = indent - size - 7.0 * metrics.zoom;
            let top = y + (line_height - size) / 2.0;
            self.items.push(DisplayItem::Checkbox { x, y: top, size, checked, source });
            if checked {
                let spec = ParaSpec::plain("✓".into(), InlineStyle { bold: true, color: ColorRole::OnAccent, ..Default::default() }, Family::Text, size * 0.8, size, Wrap::Greedy);
                let layout = self.env.layout(&spec, 100.0, self.window);
                let width = layout.max_line_width();
                self.items.push(DisplayItem::Text { x: x + (size - width) / 2.0, y: top, layout, map: Vec::new() });
            }
            return;
        }
        let text = match number {
            Some(number) => format!("{number}."),
            None => ["•", "◦", "▪"][*depth % 3].to_string(),
        };
        let spec = ParaSpec::plain(text, InlineStyle { color: ColorRole::Muted, ..Default::default() }, Family::Text, metrics.body_size(), line_height, Wrap::Greedy);
        let layout = self.env.layout(&spec, 200.0, self.window);
        let width = layout.max_line_width();
        let x = indent - width - 8.0 * metrics.zoom;
        self.items.push(DisplayItem::Text { x, y, layout, map: Vec::new() });
    }

    fn begin_quote(&mut self, kind: Option<BlockQuoteKind>, source: usize) {
        self.flush_paragraph();
        let zoom = self.env.metrics.zoom;
        self.gap(18.0 * zoom);
        self.apply_gap();
        let role = kind.map(|kind| match kind {
            BlockQuoteKind::Note => ColorRole::Note,
            BlockQuoteKind::Tip => ColorRole::Tip,
            BlockQuoteKind::Important => ColorRole::Important,
            BlockQuoteKind::Warning => ColorRole::Warning,
            BlockQuoteKind::Caution => ColorRole::Caution,
        });
        let x = self.indent;
        self.containers.push(Container::Quote { start_y: self.y, x, width: self.width, role });
        self.indent += if kind.is_some() { 12.0 * zoom } else { 16.0 * zoom };
        self.y += 8.0 * zoom;
        if let (Some(kind), Some(role)) = (kind, role) {
            let title = match kind {
                BlockQuoteKind::Note => self.env.locale.text("callout_note"),
                BlockQuoteKind::Tip => self.env.locale.text("callout_tip"),
                BlockQuoteKind::Important => self.env.locale.text("callout_important"),
                BlockQuoteKind::Warning => self.env.locale.text("callout_warning"),
                BlockQuoteKind::Caution => self.env.locale.text("callout_caution"),
            };
            let header_height = (14.0 * self.env.metrics.line_height).max(24.0) * zoom;
            let spec = ParaSpec::plain(title.into(), InlineStyle { bold: true, color: role, ..Default::default() }, Family::Text, 14.0 * zoom, header_height, Wrap::Greedy);
            let layout = self.env.layout(&spec, self.width, self.window);
            let height = layout.height();
            let button_offset = 28.0 * zoom + layout.max_line_width();
            self.items.push(DisplayItem::CalloutHeader { x: self.indent, y: self.y + (height - 16.0 * zoom) / 2.0, size: 16.0 * zoom, button_offset, source, kind, role });
            self.items.push(DisplayItem::Text { x: self.indent + 22.0 * zoom, y: self.y, layout, map: Vec::new() });
            // 原版 header 下内边距 7px，正文上内边距 11px，正文右侧保留 16px。
            self.y += height + 18.0 * zoom;
            self.width -= 16.0 * zoom;
        }
        self.pending_gap = 0.0;
    }

    fn end_quote(&mut self) {
        self.flush_paragraph();
        self.pending_gap = 0.0;
        if let Some(Container::Quote { start_y, x, width, role }) = self.containers.pop() {
            self.y += if role.is_some() { 13.0 * self.env.metrics.zoom } else { 8.0 * self.env.metrics.zoom };
            let paint = role.map_or(Paint::QuoteBorder, Paint::CalloutBorder);
            let inset = 8.0 * self.env.metrics.zoom;
            self.items.push(DisplayItem::Rect { x, y: start_y + inset, w: 4.0 * self.env.metrics.zoom, h: (self.y - start_y - inset * 2.0).max(0.0), paint, radius: 2.0 * self.env.metrics.zoom, border: None });
            self.indent = x;
            self.width = width;
        }
        self.base = self.base_for_container();
        self.gap(18.0 * self.env.metrics.zoom);
    }

    fn code_block(&mut self, lang: &str, text: &str, text_start: usize, text_map:&[MapSeg], span: Range<usize>) {
        let block_start = span.start;
        self.flush_paragraph();
        if self.controlled && self.code_slice.is_none_or(|(_, bytes, _)| bytes == 0) { self.gap(18.0 * self.env.metrics.zoom); }
        self.apply_gap();
        let mut failure = None;
        if lang == "mermaid" && !text.trim().is_empty() {
            match self.mermaid(text, span) {
                Ok(()) => {
                    self.gap(self.env.metrics.paragraph_gap());
                    return;
                }
                Err(message) => failure = Some(message),
            }
        }
        if self.controlled {
            self.code_card(lang, text, text_start, text_map, block_start, failure.as_deref());
            return;
        }
        let metrics = self.env.metrics;
        let x = self.indent;
        let width = self.width - self.indent;
        let pad = 14.0 * metrics.zoom;
        let top = self.y;
        let header = 26.0 * metrics.zoom;
        let label = match lang {
            "" => "code".to_string(),
            "mermaid" => failure.as_ref().map_or_else(|| "Mermaid".into(), |reason| format!("Mermaid · {reason}")),
            other => crate::nomo_mark::code_blocks::language_label(other).to_string(),
        };
        let label_spec = ParaSpec::plain(label, InlineStyle { bold: true, color: ColorRole::Muted, ..Default::default() }, Family::Text, 12.0 * metrics.zoom, header, Wrap::Greedy);
        let label_layout = self.env.layout(&label_spec, width, self.window);
        let label_width = label_layout.max_line_width();
        let mut y = top + header;
        let mut lines = Vec::new();
        let mut offset = 0;
        let body = text;
        // 行号槽：宽度按最大行号位数估算，行号右对齐、弱化显示。
        let line_count = body.split('\n').count();
        let expanded = self.env.active_code == Some(block_start)
            || self.env.block_open.and_then(|open| open.get(&(self.env.source_base + block_start as u64))).copied().unwrap_or(false);
        let gutter = if self.env.code_line_numbers { (line_count.to_string().len() as f32 * 0.62 + 1.2) * metrics.code_size() } else { 0.0 };
        let highlighted = highlight::code_block(body, lang);
        for (number, line) in body.split('\n').enumerate() {
            if number >= 24 && !expanded && self.env.block_open.is_some() { break; }
            if gutter > 0.0 {
                let label = ParaSpec::plain((number + 1).to_string(), InlineStyle { color: ColorRole::Marker, ..Default::default() }, Family::Mono, metrics.code_size(), metrics.code_line_height(), Wrap::Greedy);
                let label = self.env.layout(&label, gutter, self.window);
                let label_width = label.max_line_width();
                lines.push(DisplayItem::Text { x: x + pad + gutter - label_width - 0.8 * metrics.code_size(), y, layout: label, map: Vec::new() });
            }
            let spec = ParaSpec {
                text: line.to_string(),
                spans: highlighted[number].clone(),
                base: InlineStyle { color: ColorRole::CodeFg, ..Default::default() },
                family: Family::Mono,
                font_size: metrics.code_size(),
                line_height: metrics.code_line_height(),
                wrap: Wrap::Greedy,
                objects: Vec::new(),
            };
            let layout = self.env.layout(&spec, (width - pad * 2.0 - gutter).max(40.0), self.window);
            let height = layout.height();
            let map = code_layout::line_map(text_map, text_start, offset, line.len());
            lines.push(DisplayItem::Text { x: x + pad + gutter, y, layout, map });
            y += height;
            offset += line.len() + 1;
        }
        if line_count > 24 && self.env.block_open.is_some() {
            self.items.push(DisplayItem::Disclosure { x: x + pad, y, size: 16.0 * metrics.zoom, source: block_start, open: expanded });
            let label = if expanded { self.env.locale.text("code_collapse").to_owned() } else { self.env.locale.app_format("editor.expandLines", &[("count", &(line_count - 24).to_string())]) };
            let spec = ParaSpec::plain(label, InlineStyle { color: ColorRole::Muted, ..Default::default() }, Family::Text, 12.0 * metrics.zoom, 22.0 * metrics.zoom, Wrap::Greedy);
            let label = self.env.layout(&spec, width - pad * 3.0, self.window);
            self.items.push(DisplayItem::Text { x: x + pad + 20.0 * metrics.zoom, y, layout: label, map: Vec::new() });
            y += 24.0 * metrics.zoom;
        }
        y += pad * 0.8;
        self.items.push(DisplayItem::Rect { x, y: top, w: width, h: y - top, paint: Paint::CodeBg, radius: 8.0, border: Some(Paint::CodeBorder) });
        self.items.push(DisplayItem::Text { x: x + pad, y: top, layout: label_layout, map: Vec::new() });
        if lang != "mermaid" {
            self.items.push(DisplayItem::CodeLanguage { x: x + pad - 4.0 * metrics.zoom, y: top,
                w: (label_width + 22.0 * metrics.zoom).min((width - pad * 2.0 - 28.0 * metrics.zoom).max(16.0)),
                h: header, source: block_start });
        }
        let button = 22.0 * metrics.zoom;
        self.items.push(DisplayItem::CopyButton { x: x + width - button - 6.0 * metrics.zoom, y: top + 3.0 * metrics.zoom, size: button, text: Rc::from(body) });
        self.items.extend(lines);
        self.y = y;
        self.gap(metrics.paragraph_gap());
    }

    /// 行内公式：渲染就绪时以占位字符嵌入正文并按基线对齐；高于 1.3 倍行高时等比缩小，
    /// 避免撑开行距。未就绪或失败时显示 TeX 源码（失败时用警示色）。
    fn inline_math(&mut self, tex: &str, source: usize) {
        let (key, state) = (self.env.embed)(EmbedKind::Math { display: false }, tex);
        match state {
            EmbedState::Ready(info) => {
                let limit = self.line_height * 1.3;
                let scale = if info.height > limit { limit / info.height } else { 1.0 };
                let object = InlineObject { at: 0, width: info.width * scale, width_percent:None, ascent: (info.height - info.depth) * scale, descent: info.depth * scale, key: InlineAsset::Embed(key) };
                let style = self.inline.style(&self.base);
                self.para.push_object(object, style, source);
            }
            state => {
                let (label, color) = match &state {
                    EmbedState::Failed(reason) => (reason.as_ref(), ColorRole::Caution),
                    _ => (self.env.locale.app_text("editor.mathRendering"), ColorRole::Muted),
                };
                let style = InlineStyle { italic: true, color, ..self.base.clone() };
                self.para.push(label, style, Some((source, false)));
            }
        }
    }

    /// 块级公式：就绪时居中显示位图（过宽时等比缩小到可用宽度）；渲染中或失败时显示源码框，失败另附原因。
    fn display_math(&mut self, tex: &str, span: Range<usize>) {
        self.flush_paragraph();
        self.apply_gap();
        let metrics = self.env.metrics;
        let width = self.width - self.indent;
        if tex.trim().is_empty() {
            // 空公式保留可点击的输入落点，不向排版引擎请求空位图。
            let placeholder = self.env.locale.app_text("editor.mathInput");
            let note = Rc::new(self.note_layout(placeholder, ColorRole::Muted, width));
            let h = note.height();
            self.items.push(DisplayItem::Text { x: self.indent + (width - note.max_line_width()) / 2.0,
                y: self.y + 8.0 * metrics.zoom, layout: note,
                map: vec![MapSeg { text: 0..placeholder.len(), source: span.start, source_end: span.end, exact: false }] });
            self.y += h + 16.0 * metrics.zoom;
            self.gap(metrics.paragraph_gap());
            return;
        }
        let (key, state) = (self.env.embed)(EmbedKind::Math { display: true }, tex);
        if let EmbedState::Ready(info) = &state {
            let pad = 8.0 * metrics.zoom;
            let top = self.y;
            let first = self.items.len();
            let (x, w, h) = self.fit_wide(info.width, info.height);
            self.items.push(DisplayItem::Embed { x, y: self.y + pad, w, h, key, source: span.clone() });
            self.y += h + pad * 2.0;
            self.wrap_horizontal(first, span, top, width, w);
            self.gap(metrics.paragraph_gap());
            return;
        }
        let label = if matches!(state, EmbedState::Failed(_)) { self.env.locale.app_text("editor.mathFailed") } else { self.env.locale.app_text("editor.mathRendering") };
        let spec = ParaSpec::plain(label.to_owned(), InlineStyle { italic: true, color: ColorRole::Muted, ..Default::default() }, Family::Text, metrics.body_size() * 1.05, metrics.body_line_height(), Wrap::Greedy);
        let layout = self.env.layout(&spec, width - 32.0, self.window);
        let text_width = layout.max_line_width();
        let note = match &state {
            EmbedState::Failed(message) => Some(Rc::new(self.note_layout(message, ColorRole::Caution, width - 32.0))),
            _ => None,
        };
        let note_height = note.as_ref().map_or(0.0, |note| note.height());
        let height = layout.height() + note_height + 20.0 * metrics.zoom;
        self.items.push(DisplayItem::Rect { x: self.indent, y: self.y, w: width, h: height, paint: Paint::CodeBg, radius: 8.0, border: None });
        let map = vec![MapSeg { text: 0..spec.text.len(), source: span.start, source_end: span.end, exact: false }];
        self.items.push(DisplayItem::Text { x: self.indent + (width - text_width) / 2.0, y: self.y + 10.0 * metrics.zoom, layout: layout.clone(), map });
        if let Some(note) = note {
            self.items.push(DisplayItem::Text { x: self.indent + 16.0, y: self.y + 10.0 * metrics.zoom + layout.height(), layout: note, map: Vec::new() });
        }
        self.y += height;
        self.gap(metrics.paragraph_gap());
    }

    /// 宽内容保持可读尺寸；超出正文的部分由同一节点的横向滚动容器承载。
    /// 返回 (x, 宽, 高)。
    fn fit_wide(&self, width: f32, height: f32) -> (f32, f32, f32) {
        let available = self.width - self.indent;
        if width <= available {
            return (self.indent + (available - width) / 2.0, width, height);
        }
        (self.indent, width, height)
    }

    /// 小号提示文字（渲染失败原因等）。
    fn note_layout(&self, text: &str, color: ColorRole, width: f32) -> TextLayout {
        let metrics = self.env.metrics;
        let spec = ParaSpec::plain(text.to_string(), InlineStyle { color, ..Default::default() }, Family::Text, metrics.body_size() * 0.8, metrics.body_line_height() * 0.8, Wrap::Greedy);
        layout_text(&spec, width.max(40.0), self.window)
    }

    /// Mermaid 代码块：就绪时居中显示，过宽时在本节点内滚动；渲染中显示占位框。
    /// 返回 Ok 表示已按图表处理；Err 携带失败原因，调用方退回代码块并在标签中显示原因。
    fn mermaid(&mut self, text: &str, span: Range<usize>) -> Result<(), String> {
        let metrics = self.env.metrics;
        let width = self.width - self.indent;
        let (key, state) = (self.env.embed)(EmbedKind::Mermaid, text);
        if self.controlled {
            // 工具栏属于节点容器，不随位图居中或横向滚动移动，也不遮住图表内容。
            let height = 32.0 * metrics.zoom;
            self.items.push(DisplayItem::BlockControls { x: self.indent, y: self.y, w: width, h: height,
                source: span.clone(), kind: "diagram-toolbar" });
            self.y += height;
        }
        match state {
            EmbedState::Ready(info) => {
                let pad = 8.0 * metrics.zoom;
                let top = self.y;
                let first = self.items.len();
                let (x, w, h) = self.fit_wide(info.width, info.height);
                self.items.push(DisplayItem::Embed { x, y: self.y + pad, w, h, key, source: span.clone() });
                self.y += h + pad * 2.0;
                self.wrap_horizontal(first, span, top, width, w);
                Ok(())
            }
            EmbedState::Pending | EmbedState::Failed(_) if self.controlled || matches!(&state, EmbedState::Pending) => {
                let (label, color) = match &state {
                    EmbedState::Failed(reason) => (reason.as_ref(), ColorRole::Caution),
                    _ => (self.env.locale.app_text("editor.diagramRendering"), ColorRole::Muted),
                };
                let h = 120.0 * metrics.zoom;
                self.items.push(DisplayItem::Rect { x: self.indent, y: self.y, w: width, h, paint: Paint::CodeBg, radius: 8.0, border: Some(Paint::CodeBorder) });
                let note = Rc::new(self.note_layout(label, color, width - 32.0));
                let note_width = note.max_line_width();
                self.items.push(DisplayItem::Text { x: self.indent + (width - note_width) / 2.0, y: self.y + (h - note.height()) / 2.0,
                    map: vec![MapSeg { text: 0..note.text.len(), source: span.start, source_end: span.end, exact: false }], layout: note });
                self.y += h;
                Ok(())
            }
            EmbedState::Failed(message) => Err(message.to_string()),
            EmbedState::Pending => unreachable!(),
        }
    }

    fn rule(&mut self, source: Range<usize>) {
        self.flush_paragraph();
        self.apply_gap();
        let zoom = self.env.metrics.zoom;
        self.items.push(DisplayItem::Rect { x: self.indent, y: self.y + 12.0 * zoom, w: self.width - self.indent, h: 1.0, paint: Paint::Border, radius: 0.0, border: None });
        self.items.push(DisplayItem::BlockControls { x: self.indent, y: self.y, w: self.width - self.indent, h: 25.0 * zoom, source, kind: "rule" });
        self.y += 25.0 * zoom;
        self.gap(self.env.metrics.paragraph_gap());
    }

    /// HTML 块的一行：折叠块标签只保留标题行，`<img>` 渲染为图片，其余按原样弱化显示。
    fn html_line(&mut self, html: &str, source_range: Range<usize>, fragment: Option<&crate::nomo_mark::html_table::HtmlFragment>) {
        let source = source_range.start;
        let line = html.trim_end_matches('\n');
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if crate::nomo_mark::comments::is_lint_directive(trimmed) { return; }
        if self.controlled&&source==0&&crate::nomo_mark::nomo_syntax::front_matter_end(html).is_some(){
            self.front_matter(source..source+html.len());self.gap(self.env.metrics.paragraph_gap());return;
        }
        if lower == "<details>" || lower.starts_with("<details ") || lower == "</details>" {
            self.flush_paragraph();
            if self.controlled{
                let em = self.env.metrics.body_size();
                if lower.starts_with("</") {
                    if self.details.pop().is_some() {
                        self.indent -= em * 0.8 + 18.0 * self.env.metrics.zoom;
                        self.width += em * 0.8;
                        self.y += em * 0.5;
                        if let Some((item, top)) = self.details_frames.pop() {
                            if let DisplayItem::Rect { h, .. } = &mut self.items[item] { *h = self.y - top; }
                        }
                        self.gap(em);
                    }
                } else {
                    self.apply_gap();
                    let top = self.y;
                    self.details_frames.push((self.items.len(), top));
                    self.items.push(DisplayItem::Rect { x: self.indent, y: top, w: self.width - self.indent, h: 0.0,
                        paint: Paint::Surface, radius: 6.0 * self.env.metrics.zoom, border: Some(Paint::SubtleBorder) });
                    self.details.push(source);
                    self.indent += em * 0.8 + 18.0 * self.env.metrics.zoom;
                    self.width -= em * 0.8;
                    self.y += em * 0.5;
                }
            }
            return;
        }
        // 目录标记由 Web 版维护，语义视图只显示其间的链接列表。
        if lower == "<!-- toc -->" || lower == "<!-- /toc -->" {
            return;
        }
        if self.controlled && trimmed.starts_with("<!--") && trimmed.ends_with("-->") {
            if !trimmed.contains('\n') {
                if let Some(content) = crate::nomo_mark::comments::content(trimmed) {
                    let start = source + html.len() - html.trim_start().len();
                    push_comment(&mut self.para, &content, start..start + trimmed.len(), self.font_size, self.env, self.window);
                    return;
                }
            }
            let content = trimmed.trim_start_matches("<!--").trim_end_matches("-->").trim();
            self.block_comment(content, source..source + html.len());
            return;
        }
        if lower.starts_with("<p") && lower.contains("align=") && !lower.contains("<img") {
            self.flush_paragraph();
            self.html_align = html_attr(trimmed, "align");
            self.html_inline(html, source, self.base_for_container());
            self.flush_paragraph();
            if lower.contains("</p>") { self.html_align = None; }
            return;
        }
        if lower == "</p>" {
            self.html_align = None;
            return;
        }
        if lower.starts_with("<summary") {
            self.flush_paragraph();
            let summary_start = self.items.len();
            let style = InlineStyle { bold: true, color: ColorRole::Heading, ..self.base_for_container() };
            if self.controlled {
                self.apply_gap();
                if let Some(opening)=self.details.last().copied(){self.items.push(DisplayItem::Disclosure{x:self.indent-18.0*self.env.metrics.zoom,y:self.y,size:16.0*self.env.metrics.zoom,source:opening,open:!self.closed_details.contains(&opening)});}
                if let Some(fragment) = fragment {
                    let base = self.base.clone();
                    self.base = style;
                    self.html_fragment(fragment, &[], &[]);
                    self.base = base;
                } else {
                    self.html_inline(html,source,style);
                    if self.para.is_empty() {
                        if let Some(tag) = crate::nomo_mark::nomo_syntax::html_tag(html, 0) { self.empty_anchor(source + tag.end); }
                    }
                }
            }else{
                let title = strip_tags(trimmed);
                self.para.push(&format!("▾ {}", title.trim()), style, Some((source, false)));
            }
            self.flush_paragraph();
            if let Some((DisplayItem::Disclosure { y, size, .. }, title_items)) = self.items[summary_start..].split_first_mut() {
                // 箭头跟随标题首行的实际行高，换行标题不按整个段落高度居中。
                if let Some((line_y, line_height)) = title_items.iter().find_map(|item| match item {
                    DisplayItem::Text { y, layout, .. } => Some((*y, layout.line_height)),
                    _ => None,
                }) {
                    *y = line_y + (line_height - *size) * 0.5;
                }
            }
            self.gap(self.env.metrics.paragraph_gap() * 0.5);
            return;
        }
        if let Some((image, tag)) = image_properties::html_image_tag(self.source, source_range) {
            self.flush_paragraph();
            let attr = |name: &str| tag.attrs.get(name).map(String::as_str);
            let src = attr("src").unwrap_or_default();
            if !crate::nomo_mark::html_table::safe_target(&src, true) { return; }
            let alt = attr("alt").unwrap_or_default();
            let width = attr("width").and_then(|value| ImageWidth::parse(&value));
            let align = html_attr(trimmed, "align").or_else(|| self.html_align.clone());
            self.image_with(&src, &alt, width, align.as_deref(), image);
            return;
        }
        if trimmed.is_empty() {
            return;
        }
        let style = InlineStyle { mono: true, color: ColorRole::Muted, ..Default::default() };
        self.para.push(line, style, Some((source, true)));
        self.flush_paragraph_continued();
    }

    /// 块级图片：`max_width` 来自 width 属性（CSS 像素），`align` 为 left / center / right。
    fn image_with(&mut self, url: &str, alt: &str, max_width: Option<ImageWidth>, align: Option<&str>, source:Range<usize>) {
        self.apply_gap();
        let metrics = self.env.metrics;
        let available = max_width.map_or(self.width - self.indent, |width| width.resolve(self.width-self.indent,metrics.zoom).min(self.width - self.indent));
        let path = display_image_path(url, self.env.base_dir);
        let size = path.as_deref().and_then(|path| (self.env.image_size)(path));
        match (path, size) {
            (Some(path), Some((w, h))) if w > 0 && h > 0 => {
                // Store 返回原始像素；缩略图解码倍率不改变文档中的 CSS 尺寸。
                let natural = w as f32 * metrics.zoom;
                let display_w = if max_width.is_some() { available } else { natural.min(available) };
                let display_h = display_w * h as f32 / w as f32;
                let free = (self.width - self.indent - display_w).max(0.0);
                let offset = match align {
                    Some("center") => free / 2.0,
                    Some("right") => free,
                    _ => 0.0,
                };
                self.items.push(DisplayItem::Image { x: self.indent + offset, y: self.y, w: display_w, h: display_h, path: Some(path), source });
                self.y += display_h;
            }
            (path, _) => {
                let note = match path {
                    Some(path) => {
                        let failure = (self.env.image_failure)(&path);
                        self.env.locale.app_format("editor.imageStatus", &[
                            ("status", failure.unwrap_or_else(|| self.env.locale.app_text("editor.imagePending"))),
                            ("detail", if failure.is_some() && !crate::images::is_http_image(&path) && !crate::embedded_images::is_key(&path) { url } else { alt }),
                        ])
                    }
                    None => self.env.locale.app_format("editor.remoteImage", &[("url", url)]),
                };
                let h = 64.0 * metrics.zoom;
                self.items.push(DisplayItem::Image { x: self.indent, y: self.y, w: available, h, path: None, source });
                let spec = ParaSpec::plain(note, InlineStyle { color: ColorRole::Muted, ..Default::default() }, Family::Text, metrics.body_size() * 0.85, h, Wrap::Greedy);
                let layout = self.env.layout(&spec, available - 24.0, self.window);
                self.items.push(DisplayItem::Text { x: self.indent + 12.0, y: self.y, layout, map: Vec::new() });
                self.y += h;
            }
        }
        self.gap(metrics.paragraph_gap());
    }

    fn html_inline(&mut self,html:&str,source:usize,base:InlineStyle){
        let mut at=0;let mut inline=InlineState::default();
        while at<html.len(){
            if let Some(tag)=crate::nomo_mark::nomo_syntax::html_tag(html,at){
                let end = tag.end;
                if inline.apply_tag(tag, true) == Some(false) { self.line_break(source + at..source + end); }
                at=end;continue;
            }
            let end=html[at..].find('<').filter(|p|*p>0).map_or_else(||html.len(),|p|at+p);
            let text=html_escape::decode_html_entities(&html[at..end]);
            self.para.push(&text,inline.style(&base),Some((source+at,text.as_ref()==&html[at..end])));
            if let Some(map)=self.para.map.last_mut(){map.source_end=source+end;}
            at=end;
        }
    }

    fn html_fragment(&mut self, fragment: &crate::nomo_mark::html_table::HtmlFragment,
        tables: &[crate::nomo_mark::html_table::HtmlTable], revealed: &[Range<usize>]) {
        let mut inline = InlineState::default();
        let mut inline_cursor = fragment.source.start;
        self.flush_paragraph();
        self.apply_gap();
        let top = self.y;
        let index = self.items.len();
        let pad = 12.0 * self.env.metrics.zoom;
        if fragment.card {
            self.items.push(DisplayItem::Rect { x: self.indent, y: top, w: self.width - self.indent, h: 0.0,
                paint: Paint::Surface, radius: 6.0 * self.env.metrics.zoom, border: Some(Paint::SubtleBorder) });
            self.indent += pad; self.width -= pad; self.y += pad;
            let label = self.note_layout(&fragment.label, ColorRole::Muted, self.width - self.indent);
            let h = label.height();
            self.items.push(DisplayItem::Text { x: self.indent, y: self.y, layout: Rc::new(label), map: Vec::new() });
            self.y += h + pad;
        }
        let mut tables = tables.iter().filter(|table| fragment.source.start <= table.source.start
            && table.source.end <= fragment.source.end).peekable();
        for (cell, block) in fragment.cells.iter().zip(&fragment.blocks) {
            while tables.peek().is_some_and(|table| table.source.start < cell.source.start) {
                self.html_table(tables.next().unwrap(), revealed);
            }
            if block.rule { self.rule(cell.source.clone()); continue; }
            if block.quote { self.begin_quote(None, cell.source.start); }
            if let Some(level) = block.heading { self.begin_heading(level); }
            let indent = self.indent;
            self.indent += (block.depth as f32 * self.env.metrics.list_indent()).min((self.width - indent).max(0.0) * 0.6);
            if let Some(number) = block.list {
                self.containers.push(Container::Item { marker_pending: true, number, depth: block.depth.saturating_sub(1), task: None });
            }
            self.html_align = cell.align.clone();
            if cell.runs.iter().filter(|run| !run.text.trim().is_empty()).count() == 1 {
                if let Some(crate::nomo_mark::html_table::InlineAtom::Image { align: Some(align), .. }) = cell.runs.iter().find_map(|run| run.atom.as_ref()) {
                    self.html_align = Some(align.clone());
                }
            }
            let mut space = None;
            for run in &cell.runs {
                let exact = self.source.get(run.source.clone()) == Some(run.text.as_str());
                if !exact && run.text == "\n" && run.atom.is_none() {
                    space = None;
                    self.line_break(run.source.clone());
                    continue;
                }
                inline.advance(self.source, &mut inline_cursor, run.source.start);
                inline_cursor = run.source.end;
                let mut style = inline.run_style(&self.base, &run.formats);
                style.no_hyphenation |= run.link.is_some();
                style.bold |= block.definition;
                if block.pre && exact {
                    style.mono = true;
                    let mut at = run.source.start;
                    for line in run.text.split_inclusive('\n') {
                        let body = line.trim_end_matches(['\r', '\n']);
                        self.para.push(body, style.clone(), Some((at, true)));
                        if line.len() != body.len() { self.line_break(at+body.len()..at+line.len()); }
                        at += line.len();
                    }
                    continue;
                }
                if let Some(atom) = &run.atom {
                    self.para.flush_html_space(&mut space);
                    push_table_atom(&mut self.para, atom, run.source.clone(), style, self.env, self.window);
                } else if exact && !style.code_bg {
                    self.para.push_html_literal(&run.text, run.source.start, style, &mut space);
                } else {
                    self.para.flush_html_space(&mut space);
                    self.para.push(&run.text, style, Some((run.source.start, exact)));
                    if let Some(map) = self.para.map.last_mut() { map.source_end = run.source.end; }
                }
            }
            if self.para.is_empty() { self.empty_anchor(cell.content.start); }
            if let Some(level) = block.heading {
                self.end_heading(level);
            } else {
                self.flush_paragraph();
                self.gap(self.env.metrics.paragraph_gap());
            }
            self.html_align = None;
            if block.list.is_some() { self.containers.pop(); }
            self.indent = indent;
            if block.quote { self.end_quote(); }
        }
        for table in tables { self.html_table(table, revealed); }
        if fragment.card {
            self.indent -= pad; self.width += pad; self.y += pad;
            if let DisplayItem::Rect { h, .. } = &mut self.items[index] { *h = self.y - top; }
        }
    }
    fn front_matter(&mut self,range:Range<usize>) {
        if self.controlled {
            let data = crate::nomo_mark::front_matter::read(&self.source[range.clone()]);
            let title = if data.title.is_empty() { self.env.locale.app_text("menu.editFrontMatter") } else { &data.title };
            let mut rows = Vec::new();
            if !data.created.is_empty() { rows.push(self.env.locale.app_format("editor.metadataCreated", &[("date", &data.created)])); }
            if !data.updated.is_empty() { rows.push(self.env.locale.app_format("editor.metadataUpdated", &[("date", &data.updated)])); }
            if data.extra > 0 { rows.push(self.env.locale.app_format("editor.metadataExtra", &[("count", &data.extra.to_string())])); }
            self.metadata_card(title, &data.status, &rows.join("  ·  "), &data.tags, data.warning, range);
            return;
        }
        let metrics = self.env.metrics;
        let pad = 12.0 * metrics.zoom;
        let width = self.width;
        let top = self.y;
        let mut y = top + pad;
        let mut offset = range.start;
        let mut texts = Vec::new();
        for raw in self.source[range].trim_end_matches(['\r','\n']).split('\n') {
            let line=raw.strip_suffix('\r').unwrap_or(raw);
            let spec = ParaSpec::plain(line.to_string(), InlineStyle { color: if line.starts_with("---") || line.starts_with("...") { ColorRole::Marker } else { ColorRole::Muted }, ..Default::default() }, Family::Mono, metrics.code_size(), metrics.code_line_height(), Wrap::Greedy);
            let layout = self.env.layout(&spec, width - pad * 2.0, self.window);
            let height = layout.height();
            texts.push(DisplayItem::Text { x: pad, y, layout, map: vec![MapSeg { text: 0..line.len(), source: offset, source_end: offset + line.len(), exact: true }] });
            y += height;
            offset += raw.len() + 1;
        }
        y += pad;
        self.items.push(DisplayItem::Rect { x: 0.0, y: top, w: width, h: y - top, paint: Paint::CodeBg, radius: 8.0, border: Some(Paint::CodeBorder) });
        self.items.extend(texts);
        self.y = y;
    }

    fn block_comment(&mut self, content: &str, range: Range<usize>) {
        self.flush_paragraph(); self.apply_gap();
        let zoom = self.env.metrics.zoom;
        let top = self.y; let pad = 10.0 * zoom;
        let width = self.width - self.indent;
        let text = if content.is_empty() { self.env.locale.app_text("editor.commentPlaceholder") } else { content };
        let label = Rc::new(self.note_layout(self.env.locale.text("comment"), ColorRole::Success, (width * 0.4).max(48.0 * zoom)));
        let label_width = (label.max_line_width() + pad).max(48.0 * zoom);
        let spec = ParaSpec::plain(text.to_owned(), InlineStyle { color: ColorRole::Muted, ..Default::default() },
            Family::Text, self.font_size * 0.9, self.line_height, Wrap::Greedy);
        let layout = self.env.layout(&spec, (width - label_width - pad * 2.0 - 60.0 * zoom).max(32.0), self.window);
        let height = layout.height().max(label.height()) + pad * 2.0;
        self.items.push(DisplayItem::Rect { x: self.indent, y: top, w: width, h: height, paint: Paint::CodeBg, radius: 6.0 * zoom, border: None });
        self.items.push(DisplayItem::Text { x: self.indent + pad, y: top + pad, layout: label, map: Vec::new() });
        self.items.push(DisplayItem::Text { x: self.indent + pad + label_width, y: top + pad, layout,
            map: vec![MapSeg { text: 0..text.len(), source: range.start, source_end: range.end, exact: false }] });
        self.items.push(DisplayItem::BlockControls { x: self.indent, y: top, w: width, h: height, source: range, kind: "comment" });
        self.y += height; self.gap(self.env.metrics.paragraph_gap());
    }

    fn metadata_card(&mut self, title: &str, status: &str, metadata: &str, tags: &[String], warning: bool, range: Range<usize>) {
        self.flush_paragraph(); self.apply_gap();
        let top = self.y; let first = self.items.len(); let zoom = self.env.metrics.zoom;
        let pad = 14.0 * zoom; let width = self.width - self.indent;
        self.items.push(DisplayItem::Rect { x: self.indent, y: top, w: width, h: 0.0, paint: Paint::CodeBg, radius: 8.0 * zoom, border: Some(Paint::Border) });
        let status_layout = (!status.is_empty()).then(|| Rc::new(self.note_layout(status, ColorRole::Accent, (width * 0.25).max(20.0))));
        let status_w = status_layout.as_ref().map_or(0.0, |layout| layout.max_line_width() + pad);
        let spec = ParaSpec::plain(format!("▤  {title}"), InlineStyle { bold: true, color: ColorRole::Heading, ..Default::default() },
            Family::Text, self.font_size, self.line_height, Wrap::Greedy);
        let heading = self.env.layout(&spec, (width - pad * 2.0 - status_w - 64.0 * zoom).max(32.0), self.window);
        let row_h = heading.height().max(status_layout.as_ref().map_or(0.0, |layout| layout.height()));
        self.items.push(DisplayItem::Text { x: self.indent + pad, y: top + pad, layout: heading, map: Vec::new() });
        if let Some(layout) = status_layout {
            let x = self.indent + width - pad - 64.0 * zoom - status_w;
            self.items.push(DisplayItem::Rect { x, y: top + pad, w: status_w, h: layout.height(), paint: Paint::Surface, radius: 4.0 * zoom, border: None });
            self.items.push(DisplayItem::Text { x: x + pad * 0.5, y: top + pad, layout, map: Vec::new() });
        }
        self.y += pad + row_h;
        if !metadata.is_empty() {
            let layout = Rc::new(self.note_layout(metadata, ColorRole::Muted, (width - pad * 2.0).max(32.0)));
            self.items.push(DisplayItem::Text { x: self.indent + pad, y: self.y + pad * 0.5, layout: layout.clone(), map: Vec::new() });
            self.y += pad * 0.5 + layout.height();
        }
        if !tags.is_empty() {
            self.y += pad * 0.5;
            let mut x = self.indent + pad; let mut row = 0.0f32;
            for tag in tags {
                let layout = Rc::new(self.note_layout(tag, ColorRole::Muted, (width - pad * 3.0).max(20.0)));
                let w = layout.max_line_width() + pad; let h = layout.height() + 4.0 * zoom;
                if x > self.indent + pad && x + w > self.width - pad { self.y += row + 6.0 * zoom; x = self.indent + pad; row = 0.0; }
                self.items.push(DisplayItem::Rect { x, y: self.y, w, h, paint: Paint::Surface, radius: 4.0 * zoom, border: None });
                self.items.push(DisplayItem::Text { x: x + pad * 0.5, y: self.y + 2.0 * zoom, layout, map: Vec::new() });
                x += w + 6.0 * zoom; row = row.max(h);
            }
            self.y += row;
        }
        if warning {
            let layout = Rc::new(self.note_layout(self.env.locale.app_text("editor.metadataComplex"), ColorRole::Warning, (width - pad * 2.0).max(32.0)));
            self.items.push(DisplayItem::Text { x: self.indent + pad, y: self.y + 6.0 * zoom, layout: layout.clone(), map: Vec::new() });
            self.y += layout.height() + 6.0 * zoom;
        }
        self.y += pad;
        if let DisplayItem::Rect { h, .. } = &mut self.items[first] { *h = self.y - top; }
        self.items.push(DisplayItem::BlockControls { x: self.indent, y: top, w: width, h: self.y - top, source: range, kind: "front-matter" });
        self.gap(self.env.metrics.paragraph_gap());
    }

    fn toc(&mut self, range: Range<usize>) {
        let zoom = self.env.metrics.zoom;
        self.flush_paragraph(); self.gap(20.0 * zoom); self.apply_gap();
        let top = self.y;
        let pad = 18.0 * zoom;
        let top_pad = 14.0 * zoom;
        let width = self.width - self.indent;
        let mut content = Vec::new();
        let title = ParaSpec::plain(self.env.locale.app_text("chrome.toc").into(), InlineStyle { bold: true, color: ColorRole::Heading, ..Default::default() },
            Family::Text, 17.0 * zoom, 24.0 * zoom, Wrap::Greedy);
        let title = self.env.layout(&title, width, self.window);
        content.push(DisplayItem::Text { x: self.indent + pad, y: top + top_pad, layout: title.clone(), map: Vec::new() });
        self.y = top + top_pad + title.height() + 8.0 * zoom;
        let mut entries = Parser::new(&self.source[range.clone()]).into_offset_iter();
        let mut number = 0;
        while let Some((event, span)) = entries.next() {
            let Event::Start(Tag::Link { dest_url, .. }) = event else { continue; };
            let mut label = String::new();
            for (event, _) in entries.by_ref() {
                match event { Event::End(TagEnd::Link) => break, Event::Text(text) | Event::Code(text) => label.push_str(&text), _ => {} }
            }
            number += 1;
            let source = range.start + span.start;
            let line = crate::nomo_mark::commands::line_start(self.source, source);
            let indent = self.source[line..source].bytes().take_while(|b| *b == b' ').count() as f32 * 8.0 * zoom;
            let x = self.indent + pad + indent.min((width - 100.0).max(0.0));
            let spec = ParaSpec::plain(if indent > 0.0 { format!("• {label}") } else { label }, InlineStyle { color: ColorRole::Link, ..Default::default() },
                Family::Text, 17.0 * zoom, 17.0 * 1.45 * zoom, Wrap::Greedy);
            let label = self.env.layout(&spec, (self.width - x - 54.0).max(20.0), self.window);
            let y = self.y;
            let h = label.height().max(26.0 * zoom);
            content.push(DisplayItem::Text { x, y, layout: label, map: vec![MapSeg { text: 0..spec.text.len(), source, source_end: range.start + span.end, exact: false }] });
            let number_spec = ParaSpec::plain(number.to_string(), InlineStyle { color: ColorRole::Muted, ..Default::default() },
                Family::Text, 13.0 * zoom, 17.0 * 1.45 * zoom, Wrap::Greedy);
            let number_layout = self.env.layout(&number_spec, 36.0 * zoom, self.window);
            content.push(DisplayItem::Text { x: self.width - pad - number_layout.max_line_width(), y, layout: number_layout, map: Vec::new() });
            content.push(DisplayItem::TocLink { x, y, w: self.width - x - pad, h, source, target: dest_url.to_string() });
            self.y += h + 4.0 * zoom;
        }
        if number == 0 {
            // 新建目录时标题索引可能仍在后台更新，空容器无法判断全文是否有标题。
            let spec = ParaSpec::plain(self.env.locale.app_text("toc.placeholder").into(), InlineStyle { color: ColorRole::Muted, ..Default::default() },
                Family::Text, self.env.metrics.body_size() * 0.9, self.line_height, Wrap::Greedy);
            let label = self.env.layout(&spec, width - pad * 2.0, self.window);
            let y = self.y;
            self.y += label.height();
            content.push(DisplayItem::Text { x: self.indent + pad, y, layout: label, map: Vec::new() });
        }
        self.y += 16.0 * zoom;
        self.items.push(DisplayItem::Rect { x: self.indent, y: top, w: width, h: self.y - top, paint: Paint::TocCard, radius: 8.0 * zoom, border: Some(Paint::Border) });
        self.items.extend(content);
        self.items.push(DisplayItem::BlockControls { x: self.indent, y: top, w: width, h: 30.0, source: range, kind: "toc" });
        self.gap(20.0 * zoom);
    }

    fn table_layout_key(&self, columns: usize, available: f32, html_grid: Option<u64>) -> TableLayoutKey {
        TableLayoutKey { columns, available, html_grid, zoom: self.env.metrics.zoom, font_size: self.env.metrics.font_size,
            font_generation: crate::layout::generation(), scale: self.window.scale_factor() }
    }

    fn html_table(&mut self,table:&crate::nomo_mark::html_table::HtmlTable,revealed:&[Range<usize>]) {
        use std::hash::{Hash, Hasher};
        self.flush_paragraph();
        if self.html_page.is_none_or(|ctx| ctx.table_slice.as_ref().unwrap().preceding_bytes == 0) { self.apply_table_gap(); }
        if let Some(caption) = &table.caption {
            self.html_inline(&self.source[caption.clone()], caption.start, self.base_for_container());
            self.flush_paragraph();
        }
        let first_item=self.items.len();let top=self.y;
        let zoom=self.env.metrics.zoom;let em=self.env.metrics.source_size();let line_height=em*1.55;let pad_x=11.0*zoom;let pad_y=9.0*zoom;
        let border = zoom;
        let viewport_width = (self.width - self.indent).max(1.0);
        let mut grid = std::collections::hash_map::DefaultHasher::new();
        for cell in &table.cells {
            if cell.colspan > 1 || cell.rowspan > 1 || !cell.widths.is_empty() {
                (cell.row, cell.column, cell.colspan, cell.rowspan, &cell.widths).hash(&mut grid);
            }
        }
        let key = self.table_layout_key(table.columns, (viewport_width - border).max(0.0), Some(grid.finish()));
        let anchor = self.env.source_base + table.source.start as u64;
        let mut tables = self.env.table_widths.borrow_mut();
        let source = anchor..self.env.source_base + table.source.end as u64;
        let marked = self.env.table_composition.as_ref().filter(|r| table.source.contains(&r.start));
        let held = tables.cached(anchor, key, self.env.table_measure_revision, &source, marked.is_some());
        // 分片表格各页必须沿用同一列宽样本。普通表格只重测正在组字的段落。
        let marked = marked.filter(|_| self.html_page.is_none());
        let mut preedit = None;
        let mut prepared=Vec::new();
        let mut measures = ColumnMeasures::new(if held.is_none() { table.columns } else { 0 });
        let mut inline=InlineState::default();let mut inline_cursor=table.source.start;
        for cell in &table.cells {
            let measure_cell = held.is_none() && self.html_page.is_none();
            let base=table_layout::header_style(InlineStyle::default(), cell.header);
            let font_size = if cell.header { em * (13.0 / 14.0) } else { em };
            let mut pieces: Vec<_> = cell.runs.iter().map(|run| (
                run.source.clone(), pulldown_cmark::CowStr::from(run.text.as_str()), run.formats.as_slice(), run.atom.as_ref(),
            )).collect();
            for marker in cell.spans.iter().flat_map(|span| [&span.open, &span.close]).filter(|marker| revealed.contains(marker)) {
                pieces.extend(crate::nomo_mark::link_display::marker_parts(self.source, marker.clone())
                    .map(|(range, text)| (range, text, &[][..], None)));
            }
            pieces.sort_by_key(|(range,_,_,_)|range.start);
            let mut paragraphs=Vec::new();let mut para=ParaBuilder::new();
            let mut empty_anchor=cell.content.start;
            for (range,text,formats,atom) in pieces {
                if text.as_ref()=="\n" {
                    if para.map.is_empty(){para.map.push(MapSeg{text:0..0,source:range.start,source_end:range.start,exact:true});}
                    paragraphs.push(para);para=ParaBuilder::new();
                    // 只为空行保留锚点，后续正文仍使用自身格式和源码映射。
                    empty_anchor=range.end;
                    continue;
                }
                inline.advance(self.source, &mut inline_cursor, range.start);
                if !is_revealed(revealed, range.clone()) { inline_cursor = range.end; }
                let mut style=inline.run_style(&base, formats);
                if is_revealed(revealed, range.clone()) { style.color = ColorRole::Muted; }
                if let Some(atom) = atom {
                    push_table_atom(&mut para, atom, range, style, self.env, self.window);
                    continue;
                }
                if text.is_empty(){para.map.push(MapSeg{text:para.text.len()..para.text.len(),source:range.start,source_end:range.end,exact:true});}
                else{let exact=self.source.get(range.clone())==Some(text.as_ref());para.push(&text,style,Some((range.start,exact)));if let Some(map)=para.map.last_mut(){map.source_end=range.end;}}
            }
            if para.map.is_empty(){para.map.push(MapSeg{text:0..0,source:empty_anchor,source_end:empty_anchor,exact:true});}paragraphs.push(para);
            let mut natural=0.0f32;let mut specs=Vec::new();
            for para in paragraphs {
                let spec = ParaSpec { text:para.text, spans:para.spans, base:base.clone(), family:Family::Text,
                    font_size, line_height:font_size*1.55, wrap:Wrap::TableCell, objects:para.objects };
                let composing = marked.filter(|r| cell.colspan == 1 && cell.content.contains(&r.start)
                    && para.map.iter().any(|m| m.source <= r.start && r.start < m.source_end));
                if measure_cell {
                    let width = table_layout::measure(&spec, &para.map, revealed, composing, &para.table_images, self.env, self.window, &mut tables);
                    natural = natural.max(width);
                }
                if composing.is_some() {
                    let width = table_layout::measure(&spec, &para.map, revealed, None, &para.table_images, self.env, self.window, &mut tables);
                    preedit = Some((cell.column, width));
                }
                specs.push((spec, para.map));
            }
            if measure_cell {
                measures.cell(cell.column, cell.colspan, natural, cell.widths.iter().map(|width| *width as f32 * zoom));
            }
            prepared.push(specs);
        }
        if let Some(page) = self.html_page {
            for column in 0..table.columns {
                let width = page.table_sample_widths.get(column).copied().unwrap_or(0) as f32 * em * 0.55;
                let fixed = page.table_fixed_widths.get(column).copied().filter(|&w| w > 0).map(|w| w as f32 * zoom);
                measures.cell(column, 1, width, fixed.into_iter());
            }
        }
        let widths = held.unwrap_or_else(|| tables.record(anchor, key, self.env.table_measure_revision, source, measures.allocate(key.available, em, pad_x * 2.0 + border)));
        let widths = if let Some((column, width)) = preedit
            // 定宽可来自表头或其他行中跨过当前列的单元格。
            && !table.cells.iter().any(|cell| {
                column.checked_sub(cell.column).and_then(|i| cell.widths.get(i)).is_some_and(|&w| w > 0)
            })
        {
            tables.for_preedit(widths, column, width + pad_x * 2.0 + border, key.available, em)
        } else { widths };
        drop(tables);
        let mut xs=vec![self.indent+border];for width in widths.iter(){xs.push(xs.last().unwrap()+width);}
        let mut row_heights=vec![line_height+pad_y*2.0;table.rows];let mut laid=Vec::new();
        for (cell,paragraphs) in table.cells.iter().zip(prepared){
            let width=widths[cell.column..cell.column+cell.colspan].iter().sum::<f32>();let mut height=0.0;let mut content=Vec::new();
            let content_width = (width - pad_x * 2.0 - border).max(1.0);
            for (spec, map) in paragraphs {
                let layout = table_layout::layout(&spec, content_width, self.env, self.window);
                let image_align = (spec.text.trim() == OBJECT_CHAR.to_string()).then(|| cell.runs.iter().find_map(|run| {
                    let crate::nomo_mark::html_table::InlineAtom::Image { align, .. } = run.atom.as_ref()? else { return None; };
                    map.iter().any(|segment| segment.source == run.source.start).then(|| align.as_deref()).flatten()
                })).flatten();
                let free = (content_width - layout.max_line_width()).max(0.0);
                let offset = match image_align.or(cell.align.as_deref()) { Some("center") => free / 2.0, Some("right") => free, _ => 0.0 };
                height += layout.height();
                content.push((height - layout.height(), offset, layout, map));
            }
            if cell.rowspan==1{row_heights[cell.row]=row_heights[cell.row].max(height+pad_y*2.0);}laid.push((height,content));
        }
        for (cell,(height,_)) in table.cells.iter().zip(&laid){let available=row_heights[cell.row..cell.row+cell.rowspan].iter().sum::<f32>();if available<height+pad_y*2.0{row_heights[cell.row+cell.rowspan-1]+=height+pad_y*2.0-available;}}
        let mut ys = vec![self.y];
        for height in row_heights {
            let height = table_layout::row_height(line_height + pad_y * 2.0, height, self.window.scale_factor());
            ys.push(ys.last().unwrap() + height);
        }
        let table_width = xs.last().unwrap() - self.indent;
        self.items.push(DisplayItem::Rect { x:self.indent, y:top, w:table_width, h:ys.last().unwrap()-top,
            paint:Paint::Surface, radius:0.0, border:Some(Paint::TableBorder) });
        let mut texts=Vec::new();
        for (cell,(used,content)) in table.cells.iter().zip(laid){
            let x=xs[cell.column];let y=ys[cell.row];let width=xs[cell.column+cell.colspan]-x;let height=ys[cell.row+cell.rowspan]-y;
            self.items.push(DisplayItem::Rect{x,y,w:width,h:height,paint:if cell.header{Paint::TableHeader}else{Paint::Surface},radius:0.0,border:Some(Paint::TableBorder)});
            self.items.push(DisplayItem::TableCell { x, y, w: width, h: height, table: table.source.start,
                row: cell.row, column: cell.column, rowspan: cell.rowspan, colspan: cell.colspan, source: cell.content.clone() });
            let free = (height - used - 2.0 * pad_y).max(0.0);
            let dy0 = match cell.valign { 1 => free * 0.5, 2 => free, _ => 0.0 };
            for (dy,dx,layout,map) in content{texts.push(DisplayItem::Text{x:x+pad_x+dx,y:y+pad_y+dy+dy0,layout,map});}
        }
        self.items.extend(texts);self.y=*ys.last().unwrap();
        self.wrap_horizontal(first_item,table.source.clone(),top,viewport_width,table_width);
        if self.html_page.is_none_or(|ctx| !ctx.table_slice.as_ref().unwrap().continues) { self.gap(20.0 * zoom); }
    }
    fn table(&mut self, table: TableData, revealed: &[Range<usize>], context: Option<&crate::nomo_mark::protocol::ParseContext>) {
        let slice = context.and_then(|context| context.table_slice.as_ref());
        if slice.is_none_or(|slice| slice.preceding_bytes == 0) { self.apply_table_gap(); }
        let first_item=self.items.len();
        let metrics = self.env.metrics;
        let columns = table.rows.iter().map(|(_, _, cells)| cells.len()).max().unwrap_or(0).max(table.alignments.len());
        if columns == 0 {
            return;
        }
        // 与旧版滚动壳一致：扣除所在容器的内缩和表格外边框后分配列宽。
        let border = if self.controlled { metrics.zoom } else { 0.0 };
        let viewport_width = (self.width - self.indent).max(1.0);
        let available = if self.controlled { (viewport_width - border).max(0.0) }
            else { (self.env.wide_width - self.indent).max(viewport_width) };
        let pad_x = 11.0 * metrics.zoom;
        let pad_y = if self.controlled {9.0} else {8.0} * metrics.zoom;
        let font_size = if self.controlled { metrics.source_size() } else { 14.0 * metrics.zoom };
        let header_size = font_size * (13.0 / 14.0);
        let line_height = font_size * 1.55;
        let spec_for = |cell: &ParaBuilder, header: bool| ParaSpec {
            text: cell.text.clone(),
            spans: cell.spans.iter().map(|(range, style)| (range.clone(),
                if self.controlled { table_layout::header_style(style.clone(), header) } else { style.clone() })).collect(),
            base: if self.controlled { table_layout::header_style(InlineStyle::default(), header) }
                else { InlineStyle { bold: header, color: if header { ColorRole::Heading } else { ColorRole::Fg }, ..Default::default() } },
            family: Family::Text,
            font_size: if self.controlled && header { header_size } else { font_size },
            line_height: if self.controlled && header { header_size * 1.55 } else { line_height },
            wrap: Wrap::TableCell,
            objects: cell.objects.clone(),
        };
        // NomoMark 使用共享语义约束；旧 Buffer 渲染入口保留原有分配方式。
        let widths: std::sync::Arc<[f32]> = if let Some(context) = context.filter(|ctx| ctx.table_slice.is_some()) {
            let mut measures = ColumnMeasures::new(columns);
            for (column, &width) in context.table_sample_widths.iter().take(columns).enumerate() {
                measures.cell(column, 1, f32::from(width) * font_size * 0.55, std::iter::empty());
            }
            measures.allocate(available, font_size, pad_x * 2.0 + border).into()
        } else if self.controlled {
            // 解析器的表头结束位置位于分隔行起点，不受表头文字或换行符长度影响。
            let separator = table.rows.first().map_or(table.source.start, |row| row.1);
            let anchor = self.env.source_base + separator as u64;
            let key = self.table_layout_key(columns, available, None);
            let mut tables = self.env.table_widths.borrow_mut();
            let source = self.env.source_base + table.source.start as u64..self.env.source_base + table.source.end as u64;
            let marked = self.env.table_composition.as_ref().filter(|r| table.source.contains(&r.start));
            let widths = if let Some(held) = tables.cached(anchor, key, self.env.table_measure_revision, &source, marked.is_some()) {
                held
            } else {
                let mut measures = ColumnMeasures::new(columns);
                for (header, _, cells) in &table.rows {
                    for (column, cell) in cells.iter().enumerate() {
                        let natural = table_layout::measure(&spec_for(cell, *header), &cell.map, revealed, marked,
                            &cell.table_images, self.env, self.window, &mut tables);
                        measures.cell(column, 1, natural, std::iter::empty());
                    }
                }
                let widths = measures.allocate(available, font_size, pad_x * 2.0 + border);
                tables.record(anchor, key, self.env.table_measure_revision, source, widths)
            };
            if let Some((header, column, cell)) = marked.and_then(|r| table.cell_at_source(r.start)) {
                let natural = table_layout::measure(&spec_for(cell, header), &cell.map, revealed, None,
                    &cell.table_images, self.env, self.window, &mut tables);
                tables.for_preedit(widths, column, natural + pad_x * 2.0 + border, available, font_size)
            } else { widths }
        } else {
            let mut natural = vec![40.0f32; columns];
            for (header, _, cells) in &table.rows {
                for (column, cell) in cells.iter().enumerate() {
                    let layout = self.env.layout(&spec_for(cell, *header), 10_000.0, self.window);
                    natural[column] = natural[column].max(layout.max_line_width() + pad_x * 2.0 + 2.0);
                }
            }
            let total: f32 = natural.iter().sum();
            if total <= available { natural.into() } else {
                let floors: Vec<f32> = natural.iter().map(|width| width.min(120.0 * metrics.zoom)).collect();
                let floor_total: f32 = floors.iter().sum();
                let scale = (available - floor_total).max(0.0) / (total - floor_total).max(1.0);
                natural.iter().zip(&floors).map(|(width, floor)| floor + (width - floor) * scale).collect()
            }
        };
        let table_width: f32 = widths.iter().sum::<f32>() + border;
        let top = self.y;
        let mut y = top;
        let mut cells_out = Vec::new();
        let mut row_bounds = Vec::new();
        for (row, (header, row_end, cells)) in table.rows.iter().enumerate() {
            let single_line = if self.controlled && *header { header_size * 1.55 } else { line_height };
            let mut row_height = single_line;
            let mut laid = Vec::new();
            let mut x = self.indent + border;
            for column in 0..columns {
                let width = widths[column];
                if let Some(cell) = cells.get(column) {
                    let content_width = (width - pad_x * 2.0 - border).max(1.0);
                    let layout = if self.controlled { table_layout::layout(&spec_for(cell, *header), content_width, self.env, self.window) }
                        else { self.env.layout(&spec_for(cell, *header), content_width.max(20.0), self.window) };
                    row_height = row_height.max(layout.height());
                    let text_width = layout.max_line_width();
                    let image_align = (cell.text.trim() == OBJECT_CHAR.to_string()).then(|| cell.table_images.first().and_then(|image| image.align)).flatten();
                    let offset = match image_align.as_ref().or_else(|| table.alignments.get(column)) {
                        Some(Alignment::Center) => (content_width - text_width).max(0.0) / 2.0,
                        Some(Alignment::Right) => (content_width - text_width).max(0.0),
                        _ => 0.0,
                    };
                    laid.push((x + pad_x + offset, layout, cell.map.clone()));
                }
                x += width;
            }
            if self.controlled {
                row_height = table_layout::row_height(single_line, row_height, self.window.scale_factor());
            }
            let height = row_height + pad_y * 2.0;
            row_bounds.push((*header, y, height));
            if self.controlled {
                let mut x = self.indent + border;
                for (column, cell) in cells.iter().enumerate() {
                    if let (Some(start), Some(end)) = (cell.map.iter().map(|m| m.source).min(), cell.map.iter().map(|m| m.source_end).max()) {
                        cells_out.push(DisplayItem::TableCell { x, y, w: widths[column], h: height, table: table.source.start,
                            row, column, rowspan: 1, colspan: 1, source: start..end });
                    } else {
                        let (text_x, layout, _) = &laid[column];
                        cells_out.push(DisplayItem::ImplicitTableCell {
                            x, y, w: widths[column], h: height, caret: layout.caret_box(*text_x - x, pad_y, 0, 0),
                            table: table.source.start, row, cell: ImplicitCell { row_end: *row_end, column },
                        });
                    }
                    x += widths[column];
                }
            }
            for (x, layout, map) in laid {
                if !map.is_empty() {
                    cells_out.push(DisplayItem::Text { x, y: y + pad_y, layout, map });
                }
            }
            y += height;
        }
        // 绘制顺序即压入顺序：外框底色 → 表头底色 → 分隔线 → 单元格文字。
        self.items.push(DisplayItem::Rect { x: self.indent, y: top, w: table_width, h: y - top, paint: Paint::Surface, radius: 6.0, border: Some(Paint::TableBorder) });
        for (header, row_y, height) in &row_bounds {
            if *header {
                self.items.push(DisplayItem::Rect { x: self.indent + 1.0, y: row_y + 1.0, w: table_width - 2.0, h: height - 1.0, paint: Paint::TableHeader, radius: 5.0, border: None });
            }
            if row_y + height < y - 0.5 {
                self.items.push(DisplayItem::Rect { x: self.indent, y: row_y + height - 1.0, w: table_width, h: 1.0, paint: Paint::TableBorder, radius: 0.0, border: None });
            }
        }
        let mut x = self.indent + border;
        for width in &widths[..columns - 1] {
            x += width;
            self.items.push(DisplayItem::Rect { x, y: top, w: 1.0, h: y - top, paint: Paint::TableBorder, radius: 0.0, border: None });
        }
        self.items.extend(cells_out);
        self.y = y;
        if self.controlled {self.wrap_horizontal(first_item,table.source,top,viewport_width,table_width);}
        if slice.is_none_or(|slice| !slice.continues) {
            self.gap(if self.controlled { 20.0 * metrics.zoom } else { metrics.paragraph_gap() });
        }
    }

    fn finish(mut self, has_following_block: bool) -> BlockLayout {
        self.flush_paragraph();
        // 跨窗口仍保留最后一个块的段距，但不把分隔行渲染成额外空段落。
        if has_following_block { self.apply_gap(); }
        BlockLayout { height: self.y.max(1.0), items: self.items }
    }
    fn wrap_horizontal(&mut self,first:usize,source:Range<usize>,top:f32,width:f32,content_width:f32){
        if content_width<=width+0.5{return;}
        let mut items=self.items.split_off(first);
        for item in &mut items{match item{
            DisplayItem::CodeBody{x,y,..}|DisplayItem::CodeHeader{x,y,..}|DisplayItem::CodeLanguage{x,y,..}|DisplayItem::Text{x,y,..}|DisplayItem::Rect{x,y,..}|DisplayItem::Image{x,y,..}|DisplayItem::Checkbox{x,y,..}|DisplayItem::CopyButton{x,y,..}|DisplayItem::Disclosure{x,y,..}|DisplayItem::Embed{x,y,..}|DisplayItem::Horizontal{x,y,..}|DisplayItem::TableCell{x,y,..}|DisplayItem::ImplicitTableCell{x,y,..}|DisplayItem::CalloutHeader{x,y,..}|DisplayItem::BlockControls{x,y,..}|DisplayItem::TocLink{x,y,..}=>{*x-=self.indent;*y-=top;}
        }}
        let height=self.y-top;self.y+=8.0;
        self.items.push(DisplayItem::Horizontal{x:self.indent,y:top,w:width,h:height+8.0,content_width,source,offset:Rc::default(),layout:Box::new(BlockLayout{height,items})});
    }
}

pub(crate) fn percent_decode(url: &str) -> String {
    let bytes = url.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(value) = u8::from_str_radix(&url[index + 1..index + 3], 16) {
                output.push(value);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(output).unwrap_or_else(|_| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::{Container, ParaBuilder, map_to_source, paragraph_end_gap};
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

    #[test]
    fn selection_covers_both_edges_of_block_objects() {
        use super::{BlockLayout, DisplayItem};
        use crate::nomo_mark::navigation::CursorUnit::Grapheme;
        for item in [
            DisplayItem::Embed { x: 4., y: 0., w: 60., h: 25., key: 1, source: 12..32 },
            DisplayItem::BlockControls { x: 4., y: 0., w: 60., h: 25., source: 12..32, kind: "rule" },
            DisplayItem::Image { x: 4., y: 0., w: 60., h: 25., source: 12..32, path: None },
        ] {
            let layout = BlockLayout { height: 25., items: vec![item] };
            assert_eq!(layout.pointer_source_at(5., 4.), Some(12));
            assert_eq!(layout.pointer_source_at(63., 4.), Some(32));
            assert_eq!(layout.pointer_selection_at(55., 4., false), Some(12..32));
            assert_eq!(layout.horizontal_caret(12, Grapheme, true), Some(32));
            assert_eq!(layout.horizontal_caret(32, Grapheme, false), Some(12));
            assert_eq!(layout.caret_at(32), Some((64.,0.,25.)));
            assert_eq!(layout.source_rects_clipped(8..32, 0.0..30.), vec![(4.,0.,60.,25.)]);
            assert!(layout.source_rects_clipped(32..36, 0.0..30.).is_empty());
        }
    }

    #[test]
    fn html_alignment_requires_complete_markdown_wrapper_in_window() {
        use crate::nomo_mark::parse::fixture;
        for eol in ["\n", "\r\n"] {
            let input = ["<DIV align='CENTER'>", "", "**text**", "", "</div>", "",
                "<center style='text-align:right'>", "", "next", "", "</center>", ""].join(eol);
            let parsed = fixture(&input);
            assert_eq!(super::markdown_alignments(&parsed).collect::<Vec<_>>(), [
                (0, input.find("</div>").unwrap(), "center"),
                (input.find("<center").unwrap(), input.find("</center>").unwrap(), "right"),
            ]);
        }
        for input in ["<div align=center>text</div>", "<div align=center>\n\ntext",
            "<div align=center>\n\ntext\n\n</center>", "<div align=center>\n\n```\n</div>\n```",
            "    <center>\n\ntext\n\n</center>"] {
            assert_eq!(super::markdown_alignments(&fixture(input)).next(), None, "{input}");
        }
    }


    #[test]
    fn html_inline_styles_apply_to_links_containers_and_table_runs() {
        use crate::nomo_mark::parse::InlineFormat;
        use crate::layout::{ColorRole, InlineStyle};
        let source = r#"<p style="color:blue"><a href="link" style="text-decoration:none;color:red"><kbd>key</kbd>link</a>after</p>"#;
        let mut inline = super::InlineState::default();
        let mut cursor = 0;
        let base = InlineStyle::default();
        inline.advance(source, &mut cursor, source.find("key").unwrap());
        let key = inline.run_style(&base, &[InlineFormat::Link, InlineFormat::Code]);
        assert!(key.code_bg && key.mono && !key.underline);
        inline.advance(source, &mut cursor, source.find("link</a>").unwrap());
        let link = inline.run_style(&base, &[InlineFormat::Link]);
        assert_eq!(link.color, ColorRole::Rgba(0xff0000ff));
        assert!(!link.mono && !link.underline);
        inline.advance(source, &mut cursor, source.find("after").unwrap());
        assert_eq!(inline.style(&base).color, ColorRole::Rgba(0x0000ffff));
        inline.advance(source, &mut cursor, source.len());
        assert_eq!(inline.style(&base), base);
    }

    #[test]
    fn html_inline_styles_bound_nesting_and_restore_parent() {
        let mut inline = super::InlineState::default();
        let base = crate::layout::InlineStyle::default();
        for _ in 0..80 { assert_eq!(inline.apply_html("<BIG>"), Some(true)); }
        assert_eq!(inline.html.len(), 64);
        assert_eq!(inline.style(&base).font_scale, 3000);
        for _ in 0..80 { inline.apply_html("</big>"); }
        assert_eq!(inline.style(&base), base);
        assert_eq!(inline.apply_html("<wbr>"), Some(true));
        assert_eq!(inline.apply_html("<br />"), Some(false));
        assert_eq!(inline.apply_html("<script>"), None);
        inline.apply_html(r#"<span lang="de" style="font-weight:bold">"#);
        inline.end_html();
        assert_eq!(inline.style(&base), base);
    }


    #[test]
    fn issue_215_empty_paragraph_is_available_in_mixed_html_block() {
        use crate::nomo_mark::parse;
        for eol in ["\n", "\r\n"] {
            let source = ["<p></p>", r#"<p align="center">简体中文 | <a href="README-EN.md" style="text-decoration:none;">English</a></p>"#,
                "<!-- markdownlint-enable MD033 -->", ""].join(eol);
            let parsed = parse::fixture(&source);
            let (_, range) = parsed.events.iter().find(|(event, _)| matches!(event, Event::Html(html) if html.trim() == "<p></p>")).unwrap();
            let fragment = parsed.html_fragments.iter().find(|fragment| fragment.source.start == range.start).unwrap();
            assert_eq!(&source[fragment.source.clone()], "<p></p>");
            assert_eq!(fragment.cells[0].content, 3..3);
            assert!(fragment.cells[0].runs.is_empty());
        }
    }

    #[test]
    fn issue_215_only_lint_directives_are_hidden() {
        use crate::nomo_mark::{comments, html_table::HtmlFragment};
        assert!(comments::is_lint_directive("<!-- markdownlint-disable MD033 -->\r\n"));
        assert!(comments::is_lint_directive("<!-- MARKDOWNLINT-enable MD033 -->"));
        assert!(comments::is_lint_directive("<!-- markdownlint-configure-file\r\n{\"MD033\":false}\r\n-->"));
        assert!(!comments::is_lint_directive("<!-- ordinary comment -->"));
        assert!(!comments::is_lint_directive("<!-- markdownlint-unknown -->"));
        assert!(!comments::is_lint_directive("<!-- markdownlint-disable MD033 -->\n<!-- ordinary comment -->"));
        let source = "<p>before<!-- markdownlint-disable MD033 --><!-- ordinary comment -->after</p>";
        let fragment = HtmlFragment::parse(source, 0..source.len()).unwrap();
        let comments: Vec<_> = fragment.cells[0].runs.iter().filter_map(|run| match &run.atom {
            Some(crate::nomo_mark::html_table::InlineAtom::Comment(text)) => Some(text.as_str()), _ => None,
        }).collect();
        assert_eq!(comments, ["ordinary comment"]);
    }

    #[test]
    fn markdown_image_line_keeps_caption_separate_without_blank_line() {
        use crate::nomo_mark::{parse, table_inline};
        let figure = "![图2-6 视网膜组织示意图](images/fig2-6.jpg)";
        let caption = "*图2-6 视网膜组织示意图（PDF 54）*";
        for newline in ["\n", "\r\n", "  \n", "\\\r\n"] {
            let source = format!("{figure}{newline}{caption}");
            let parsed = parse::fixture(&source);
            let mut events = parsed.with_blank_paragraphs(parsed.display_events(&[])).into_iter();
            assert!(matches!(events.next(), Some((Event::Start(Tag::Paragraph), _))));
            let Some((Event::Start(Tag::Image { dest_url, title, .. }), span)) = events.next() else { panic!("missing image") };
            let (image, range) = table_inline::image(&source, &mut events, &dest_url, &title, span);
            assert_eq!(image.src, "images/fig2-6.jpg");
            assert_eq!(image.alt, "图2-6 视网膜组织示意图");
            assert_eq!(&source[range.clone()], figure);
            assert!(super::image_line(&parsed, events.as_slice(), Some(range.end)));
            assert!(matches!(events.next(), Some((Event::SoftBreak | Event::HardBreak, _))));
            assert!(!super::image_line(&parsed, events.as_slice(), None));
            assert!(matches!(events.next(), Some((Event::Start(Tag::Emphasis), _))));
        }
    }

    #[test]
    fn markdown_image_line_fits_large_inline_photo_without_enlarging_icons() {
        let mut image = super::InlineObject {
            at: 0, width: 640.0, width_percent: None, ascent: 315.0, descent: 45.0,
            key: super::InlineAsset::Image("images/fig2-6.jpg".into()),
        };
        super::fit_inline_image(&mut image, 36.0);
        assert_eq!((image.width, image.ascent, image.descent), (64.0, 31.5, 4.5));
        super::fit_inline_image(&mut image, 48.0);
        assert_eq!((image.width, image.ascent, image.descent), (64.0, 31.5, 4.5));
    }

    #[test]
    fn markdown_image_line_distinguishes_wrapped_images_and_inline_text() {
        use crate::nomo_mark::parse;
        for (line, block) in [
            ("![图](images/a.jpg)", true),
            ("[![图](images/a.jpg)](doc.md)", true),
            ("![图](images/a.jpg){width=75% align=right}", true),
            ("![图](a.jpg) ![图二](b.jpg)", true),
            ("![图标](a.png) 后文", false),
            ("![图标](a.png){width=32}后文", false),
            ("前文 ![图标](a.png)", false),
            ("[![图标](a.png) 链接文字](doc.md)", false),
            ("*普通斜体*", false),
        ] {
            let parsed = parse::fixture(&format!("说明\n{line}\n*图注*"));
            let mut events = parsed.with_blank_paragraphs(parsed.display_events(&[])).into_iter();
            events.find(|(e, _)| matches!(e, Event::SoftBreak)).unwrap();
            assert_eq!(super::image_line(&parsed, events.as_slice(), None), block, "{line}");
        }
        let parsed = parse::fixture("- ![图](a.png)\n  - ![图二](b.png)\n- 下一条");
        let mut events = parsed.with_blank_paragraphs(parsed.display_events(&[])).into_iter();
        for _ in 0..2 {
            events.find(|(e, _)| matches!(e, Event::Start(Tag::Item))).unwrap();
            assert!(super::image_line(&parsed, events.as_slice(), None));
        }
    }

    #[test]
    fn readme_atomgit_badge_uses_its_html_image_size() {
        use crate::nomo_mark::{html_table::{InlineAtom, README_ATOMGIT_BADGE, atom_at}, parse};
        let parsed = parse::fixture(README_ATOMGIT_BADGE);
        let (_, range) = parsed.events.iter().find(|(event, _)| {
            matches!(event, Event::InlineHtml(tag) if tag.starts_with("<img "))
        }).unwrap();
        let image = atom_at(&parsed.source, range.start).unwrap();
        assert_eq!(&image.source, range);
        let Some(InlineAtom::Image { src, alt, width, height, .. }) = image.atom else { panic!("expected an inline image") };
        assert_eq!(src, "https://atomgit.com/nomo-md/nomo/star/new_badge.svg");
        assert_eq!(alt, "在 AtomGit 上为 Nomo 加星");
        let path = super::display_image_path(&src, None).unwrap();
        assert!(crate::images::is_http_image(&path));
        let (w, h, percent) = super::inline_image_dimensions(125, 54, width, height, 1.0);
        assert!((w - 125.0 * 32.0 / 54.0).abs() < 0.001);
        assert_eq!((h, percent), (32.0, None));
    }

    #[test]
    fn enter_after_crlf_soft_break_space_preserves_source_boundaries() {
        use crate::nomo_mark::{commands::{apply_semantic, EditIntent}, host::WindowHostAdapter, protocol::*};

        let first = r"C:\资料\first.txt";
        let second = r"D:\资料\second.txt";
        // LF 是对照；非零窗口起点及中文路径同时检查局部、全文与 UTF-8 字节坐标。
        for eol in ["\r\n", "\n"] {
            let source = format!("{first}{eol}{second}{eol}");
            let base = 100;
            let mut host = WindowHostAdapter::new(DocumentWindow {
                document_id: "soft-break".into(), revision: 1, from_byte: base,
                to_byte: base + source.len() as u64, text: source.clone(), inline_templates: Vec::new(),
            }, "view", 0, WindowContext::Complete).unwrap();
            let mut para = ParaBuilder::new();
            for (event, range) in host.parsed.with_blank_paragraphs(host.parsed.display_events(&[])) {
                match event {
                    Event::Text(text) => {
                        assert_eq!(source.get(range.clone()), Some(text.as_ref()));
                        para.push(&text, Default::default(), Some((range.start, true)));
                    }
                    Event::SoftBreak => para.push_joined_soft_break(&source, range, Default::default()),
                    Event::Start(Tag::Paragraph) | Event::End(TagEnd::Paragraph) => {}
                    other => panic!("unexpected path event: {other:?}"),
                }
            }
            assert_eq!(para.text, format!("{first} {second}"));
            let at = map_to_source(&para.map, first.len() + 1).unwrap();
            assert_eq!(at, source.find(second).unwrap(), "right edge of the soft-break space, eol={eol:?}");
            let selection = DocumentSelection::caret(base + at as u64);
            host.selection = selection;
            host.mark_layout_ready(LayoutStamp {
                identity: host.parsed.identity.clone(), width: 600.0, font_generation: 0,
                resource_generation: 0, zoom: 1.0,
            }, 24.0).unwrap();

            // 与语义编辑区的 Enter 相同，使用命中结果生成并校验事务。
            let result = apply_semantic(&host.parsed, selection, EditIntent::ParagraphBreak).unwrap();
            let after = DocumentSelection::caret(base + (at + 2 * eol.len()) as u64);
            assert_eq!(result.selection, after);
            assert_eq!(result.edits, vec![SourceEdit {
                from_byte: selection.head_byte, to_byte: selection.head_byte,
                inserted_text: eol.repeat(2),
            }]);
            host.queue_edit(result.edits, result.selection, "enter").unwrap();
            assert_eq!(&*host.parsed.source, format!("{first}{eol}{eol}{eol}{second}{eol}"));
            let ControlEvent::Submit(transaction) = host.next_submission().unwrap() else {
                panic!("Enter must produce a submit-ready transaction");
            };
            assert_eq!(transaction.selection_before, selection);
            assert_eq!(transaction.selection_after, after);
        }
    }

    #[test]
    fn adding_a_loose_or_empty_list_item_does_not_add_paragraph_gaps_to_its_peers() {
        for source in [
            "- A\n- B", "- A\n\n- B", "- A\n- B\n\n- ",
            "1. A\n2. B", "1. A\n\n2. B", "1. A\n2. B\n\n3. ",
            "- A\n\n  - Child\n\n- B", "- [x] A\n\n- [ ] B\n\n- [ ] ",
        ] {
            let parsed = crate::nomo_mark::parse::fixture(source);
            let mut containers = Vec::new();
            let mut gaps = Vec::new();
            for (event, _) in &parsed.events {
                match event {
                    Event::Start(Tag::List(number)) => containers.push(Container::List { next: *number, depth: 0 }),
                    Event::Start(Tag::Item) => {
                        gaps.push(0.0);
                        containers.push(Container::Item { marker_pending: true, number: None, depth: 0, task: None });
                    }
                    Event::End(TagEnd::Paragraph) => *gaps.last_mut().unwrap() += paragraph_end_gap(&containers, 16.0),
                    Event::End(TagEnd::List(_) | TagEnd::Item) => { containers.pop(); }
                    _ => {}
                }
            }
            assert!(gaps.len() >= 2, "{source:?}");
            assert!(gaps.iter().all(|&gap| gap == 0.0), "{source:?}: {gaps:?}");
        }
        assert_eq!(paragraph_end_gap(&[], 16.0), 16.0);
        assert_eq!(paragraph_end_gap(&[Container::Quote { start_y: 0.0, x: 0.0, width: 600.0, role: None }], 16.0), 16.0);
    }

    fn tags(source: &str) -> Vec<String> {
        let options = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_GFM | Options::ENABLE_SUPERSCRIPT | Options::ENABLE_SUBSCRIPT | Options::ENABLE_MATH;
        Parser::new_ext(source, options)
            .filter_map(|event| match event {
                Event::Start(tag) => Some(format!("{tag:?}")),
                _ => None,
            })
            .collect()
    }

    /// 中文标点紧邻强调标记时仍按 CommonMark 规则识别。
    /// pulldown-cmark 0.13.5 对紧贴字母的 `H~2~O`、`x^2^` 不产生上下标事件，这里不作断言。
    #[test]
    fn cjk_emphasis_is_parsed() {
        let found = tags("普通文字，**粗体**，*斜体*，~~删除线~~，H~2~O，x^2^。");
        assert!(found.iter().any(|tag| tag.starts_with("Strong")), "{found:?}");
        assert!(found.iter().any(|tag| tag.starts_with("Strikethrough")), "{found:?}");
        assert!(found.first().is_some_and(|tag| tag == &format!("{:?}", Tag::Paragraph)));
    }
}
