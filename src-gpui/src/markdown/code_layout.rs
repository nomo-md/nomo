//! 代码卡片的局部布局。只拥有当前窗口内的行布局，滚动不重新解析正文。
use super::*;
use std::cell::Cell;

pub(crate) fn line_map(text_map: &[MapSeg], text_start: usize, offset: usize, len: usize) -> Vec<MapSeg> {
    // 映射按显示字节依次追加。跳过前一行及换行，保留本行容器前缀之后的起点。
    let first = text_map.partition_point(|seg| seg.text.end <= offset);
    let mut map = Vec::new();
    for segment in &text_map[first..] {
        if segment.text.start >= offset + len { break; }
        let from = segment.text.start.max(offset);
        let to = segment.text.end.min(offset + len);
        if from >= to { continue; }
        let mapping = segment.mapping();
        map.push(MapSeg {
            text: from - offset..to - offset,
            source: mapping.to_source(from, false),
            source_end: mapping.to_source(to, true),
            exact: segment.exact,
        });
    }
    if map.is_empty() {
        // 空行只锚定换行前的一点。映射整个 CRLF 会让下一行行首也命中本行。
        let at = text_map.get(first).or_else(|| text_map.last())
            .map_or(text_start, |seg| seg.mapping().to_source(offset, false));
        map.push(MapSeg { text: 0..0, source: at, source_end: at, exact: true });
    }
    map
}

pub struct CodeViewport {
    pub code: BlockLayout,
    pub numbers: BlockLayout,
    pub gutter: f32,
    pub content_width: f32,
    pub scrollbar: f32,
    pub horizontal_track: bool,
    pub vertical_track: bool,
    pub bottom_inset: f32,
    pub offset: Cell<(f32, f32)>,
}

impl CodeViewport {
    pub fn viewport(&self, width: f32, height: f32) -> (f32, f32) {
        let mut w = (width - self.gutter).max(1.0);
        let mut h = height;
        // 一个方向的滚动条可能使另一个方向也溢出。
        for _ in 0..2 {
            h = (height - self.bottom_inset - if self.horizontal_track && self.content_width > w { self.scrollbar } else { 0.0 }).max(1.0);
            w = (width - self.gutter - if self.vertical_track && self.code.height > h { self.scrollbar } else { 0.0 }).max(1.0);
        }
        (w, h)
    }

    pub fn clamp_offset(&self, width: f32, height: f32, offset: (f32, f32)) -> (f32, f32) {
        let (w, h) = self.viewport(width, height);
        (offset.0.clamp(0.0, (self.content_width-w).max(0.0)), offset.1.clamp(0.0, (self.code.height-h).max(0.0)))
    }

    pub fn reveal(&self, source: usize, width: f32, height: f32, upstream: bool) {
        let Some((x, y, line)) = self.code.caret_at_with_affinity(source, upstream) else { return; };
        let (w, h) = self.viewport(width, height);
        let (dx, dy) = self.offset.get();
        let dx = if x < dx+4.0 { x-4.0 } else if x > dx+w-6.0 { x-w+6.0 } else { dx };
        let dy = if y < dy { y } else if y+line > dy+h { y+line-h } else { dy };
        self.offset.set(self.clamp_offset(width, height, (dx, dy)));
    }

    pub fn caret_visible(&self, source: usize, width: f32, height: f32, upstream: bool) -> bool {
        let Some((x, y, line)) = self.code.caret_at_with_affinity(source, upstream) else { return false; };
        let (w, h) = self.viewport(width, height);
        let (dx, dy) = self.offset.get();
        x >= dx && x < dx+w && y >= dy && y+line <= dy+h+0.5
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct CodeCardMetrics {
    pub zoom: f32,
    pub text_scale: f32,
}

impl From<Metrics> for CodeCardMetrics {
    fn from(metrics: Metrics) -> Self {
        Self { zoom: metrics.zoom, text_scale: metrics.scale() }
    }
}

impl CodeCardMetrics {
    pub fn font_size(self) -> f32 {
        13.0 * self.text_scale
    }

    pub fn line_height(self) -> f32 {
        18.0 * self.text_scale
    }

    pub fn padded_height(self, lines: u64) -> f32 {
        lines as f32 * self.line_height() + 24.0 * self.zoom
    }

    pub fn preview_height(self, lines: u32, window_height: f32) -> f32 {
        self.padded_height(u64::from(lines)).min(window_height * 0.6).max(self.padded_height(3))
    }
}

impl Builder<'_> {
    pub(super) fn code_card(&mut self, lang: &str, body: &str, text_start: usize, text_map: &[MapSeg], block_start: usize, failure: Option<&str>) {
        crate::theme::prepare_code_font(self.window);
        let metrics = CodeCardMetrics::from(self.env.metrics);
        let zoom = metrics.zoom;
        let (x, top, width) = (self.indent, self.y, (self.width-self.indent).max(1.0));
        let border = zoom;
        let (line_offset, previous_bytes, continues) = self.code_slice.unwrap_or((0, 0, false));
        let first = previous_bytes == 0;
        let header = if first { 38.0 * zoom } else { 0.0 };
        let font_size = metrics.font_size();
        let line_height = metrics.line_height();
        let pad = 12.0 * zoom;
        let count = body.split('\n').count();
        let expanded = self.env.block_open.and_then(|open| open.get(&(self.env.source_base + block_start as u64 - previous_bytes))).copied().unwrap_or(false);
        let uncapped = expanded || self.env.code_preview_lines == 0 || self.code_slice.is_some();
        let wrapped = self.env.code_wrapped.contains(&(self.env.source_base + block_start as u64 - previous_bytes));
        let number_spec = |label: String| ParaSpec::plain(label, InlineStyle { color: ColorRole::CodeLineNumber, ..Default::default() }, Family::Code, font_size, line_height, Wrap::None);
        let gutter = if self.env.code_line_numbers && !self.env.horizontal_code_fragment {
            self.env.layout(&number_spec((line_offset + count as u64).to_string()), 1_000_000.0, self.window).max_line_width()+14.0*zoom+border
        } else { 0.0 };
        let body_width = (width-2.0*border).max(1.0);
        // 收起时预留纵向滚动条，避免折行高度与滚动条宽度互相触发二次全块布局。
        let wrap_width = (body_width-gutter-pad-16.0*zoom-if uncapped { 0.0 } else { 13.0*zoom }).max(1.0);
        let mut code = Vec::new();
        let mut numbers = Vec::new();
        let mut offset = 0;
        let fragment = self.env.horizontal_code_fragment;
        let left_pad = if fragment { 0.0 } else { pad };
        let top_pad = if first { pad } else { 0.0 };
        let mut y = top_pad;
        let mut content_width = 0.0f32;
        let highlighted = highlight::code_block(body, lang);
        for (number, line) in body.split('\n').enumerate() {
            if self.code_slice_empty && body.is_empty() { break; }
            let spec = ParaSpec {
                text: line.to_string(), spans: highlighted[number].clone(),
                base: InlineStyle { color: ColorRole::CodeFg, ..Default::default() },
                family: Family::Code, font_size, line_height, wrap: if wrapped { Wrap::Code } else { Wrap::None }, objects: Vec::new(),
            };
            let layout = self.env.layout(&spec, if wrapped { wrap_width } else { 1_000_000.0 }, self.window);
            let height = layout.height();
            if gutter > 0.0 && !(number == 0 && self.code_slice_mid_line) {
                let label = self.env.layout(&number_spec((line_offset + number as u64 + 1).to_string()), gutter, self.window);
                numbers.push(DisplayItem::Text { x: gutter-border-8.0*zoom-label.max_line_width(), y, layout: label, map: Vec::new() });
            }
            let map = line_map(text_map, text_start, offset, line.len());
            content_width = content_width.max(left_pad+layout.max_line_width()+if fragment { 0.0 } else { 16.0*zoom });
            code.push(DisplayItem::Text { x: left_pad, y, layout, map });
            y += height;
            offset += line.len()+1;
        }
        let content_height = y + if continues { 0.0 } else { pad };
        let limit = metrics.preview_height(self.env.code_preview_lines, self.window.viewport_size().height.into());
        // 按实际限高提供入口；展开后保留收起按钮，避免窗口变大或删行后无法复位。
        let can_toggle = self.env.code_preview_lines != 0 && (expanded || if self.code_slice.is_some() { self.env.slice_can_expand } else { content_height > limit + 0.01 });
        let body_height = if uncapped { content_height } else { content_height.min(limit) };
        let viewport = CodeViewport {
            code: BlockLayout { height: content_height, items: code },
            numbers: BlockLayout { height: content_height, items: numbers },
            gutter, content_width, bottom_inset: if !uncapped && content_height > limit { pad } else { 0.0 }, horizontal_track: self.code_slice.is_none(), vertical_track: self.code_slice.is_none(), scrollbar: 13.0*zoom, offset: Cell::new((0.0, 0.0)),
        };
        // 展开时只取消纵向限制，横向滚动条仍占自己的空间。
        let body_height = body_height + if viewport.horizontal_track && content_width > body_width-gutter { viewport.scrollbar } else { 0.0 };
        let top_border = if first { border } else { 0.0 };
        let bottom_border = if continues { 0.0 } else { border };
        if !fragment { self.items.push(DisplayItem::Rect { x, y: top, w: width, h: header+body_height+top_border+bottom_border, paint: if self.code_slice.is_some() { Paint::CodeSlice { first, last: !continues } } else { Paint::CodeBg }, radius: 8.0*zoom, border: Some(Paint::CodeBorder) }); }
        let source_end = text_map.iter().map(|seg| seg.source_end).max().unwrap_or(text_start).max(text_start);
        self.items.push(DisplayItem::CodeBody { x: if fragment { x } else { x+border }, y: top+header+top_border, w: body_width, h: body_height, source: block_start..source_end.saturating_add(1), body: Box::new(viewport) });
        self.y = top+header+body_height+top_border+bottom_border;
        if !continues { self.gap(18.0*zoom); }
        if !first { return; }
        let label = if lang == "mermaid" { failure.map_or_else(|| "Mermaid".into(), |reason| format!("Mermaid · {reason}")) }
            else { crate::nomo_mark::code_blocks::language_label(lang).to_string() };
        let limit = (width-14.0*zoom-10.0*zoom-if can_toggle { 114.0*zoom } else { 76.0*zoom }).max(1.0);
        let mut label: String = label.chars().take(64).collect();
        let label_layout = loop {
            let spec = ParaSpec::plain(label.clone(), InlineStyle { bold: true, color: ColorRole::CodeLabel, ..Default::default() }, Family::Code, 12.0*zoom, header-border, Wrap::None);
            let layout = self.env.layout(&spec, limit, self.window);
            if layout.max_line_width() <= limit || label.chars().count() <= 1 { break layout; }
            label.pop(); label.pop(); label.push('…');
        };
        let label_width = label_layout.max_line_width();
        self.items.push(DisplayItem::Text { x: x+border+14.0*zoom, y: top+border, layout: label_layout, map: Vec::new() });
        if lang != "mermaid" { self.items.push(DisplayItem::CodeLanguage { x: x+border+14.0*zoom, y: top+border, w: label_width.max(12.0*zoom), h: header-border, source: block_start }); }
        self.items.push(DisplayItem::CodeHeader { x: x+width-border-10.0*zoom-32.0*zoom, y: top+border+(header-border-28.0*zoom)/2.0, w: 32.0*zoom, h: 28.0*zoom, source: block_start, text: Rc::from(body), expanded: can_toggle.then_some(expanded), wrapped });

    }
}
