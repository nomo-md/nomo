//! PDF 与 PNG 共用一次字形定位、换行和表格排版；各自决定页面大小和输出方式。
use super::{Appearance, ExportReport, Format, Job, media::{Placement, PreparedMedia}, model::*, pdf_fonts::Fonts};
use krilla::text::KrillaGlyph;
use pulldown_cmark::Alignment;
use std::collections::BTreeMap;
use unicode_bidi::{BidiInfo, Level};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy)]
pub(super) struct Sheet {
    pub width: f32,
    pub height: f32,
    pub margin: f32,
}
impl Sheet {
    pub fn content_width(self) -> f32 { self.width - 2.0 * self.margin }
    fn content_height(self) -> f32 { self.height - 2.0 * self.margin }
}

#[derive(Clone)]
pub(super) enum ItemKind { Text { text: String, glyphs: Vec<KrillaGlyph>, font: usize, size: f32, style: Style }, Image(usize) }
#[derive(Clone)]
pub(super) struct Item { pub kind: ItemKind, pub width: f32, pub height: f32, level: Level, whitespace: bool, pub source: Option<std::ops::Range<usize>> }
#[derive(Clone, Default)]
struct Line { items: Vec<Item>, width: f32, height: f32 }
pub(super) enum Draw { Item { item: Item, x: f32, y: f32 }, Rect { x: f32, y: f32, w: f32, h: f32, color: [u8; 3] } }
pub(super) struct Pages {
    pub fonts: Fonts,
    pub pages: Vec<Vec<Draw>>,
    pub image_uses: Vec<usize>,
    pub destinations: BTreeMap<String, (usize, f32)>,
    pub headings: Vec<(u8, String, usize, f32)>,
}
struct BlockStart { draw: usize, y: f32 }
struct Layout<'a> {
    sheet: Sheet,
    png_heading: Option<BlockStart>,
    fonts: Fonts, placements: &'a [Placement], image_uses: Vec<usize>, pages: Vec<Vec<Draw>>, y: f32, bytes: usize, glyphs: usize, prepared: usize,
    destinations: BTreeMap<String, (usize, f32)>, headings: Vec<(u8, String, usize, f32)>,
    appearance: &'a Appearance, job: &'a Job<'a>, report: &'a mut ExportReport,
}
pub(super) fn rgb_bytes(value: gpui::Hsla) -> [u8; 3] {
    let c: gpui::Rgba = value.into(); [(c.r * 255.0).round() as u8, (c.g * 255.0).round() as u8, (c.b * 255.0).round() as u8]
}

pub(super) fn paginate(model: &Model, media: &PreparedMedia, appearance: &Appearance, sheet: Sheet,
    job: &Job, report: &mut ExportReport) -> Result<Pages, String>
{
    let mut layout = Layout { sheet, fonts: Fonts::new(appearance), placements: &media.placements, image_uses: vec![0; media.image_count()],
        pages: vec![Vec::new()], y: sheet.margin, png_heading: None, bytes: 0, glyphs: 0, prepared: 0,
        destinations: BTreeMap::new(), headings: Vec::new(), appearance, job, report };
    layout.blocks(&model.blocks)?;
    if !model.footnotes.is_empty() {
        if job.format != Format::Png { layout.report.warn("PDF 脚注集中置于文末并保留跳转"); }
        layout.paragraph(&Paragraph { heading: 2, runs: vec![Run::text("注释")], ..Default::default() })?;
        for (label, blocks) in &model.footnotes {
            let p = Paragraph { id: Some(format!("nomo-footnote-{label}")), runs: vec![Run::text(format!("[{label}]"))], ..Default::default() };
            layout.paragraph(&p)?; layout.blocks(blocks)?;
        }
    }
    let Layout { fonts, pages, destinations, headings, image_uses, .. } = layout;
    Ok(Pages { fonts, pages, destinations, headings, image_uses })
}

impl Layout<'_> {
    fn add(&mut self, draw: Draw) -> Result<(), String> {
        self.job.check()?;
        self.bytes += 128;
        if let Draw::Item { item: Item { kind: ItemKind::Text { text, glyphs, style, .. }, .. }, .. } = &draw {
            self.glyphs += glyphs.len(); self.bytes += text.len() + glyphs.len() * std::mem::size_of::<KrillaGlyph>() + style.link.as_ref().map_or(0, String::len);
        } else if let Draw::Item { item: Item { kind: ItemKind::Image(id), .. }, .. } = &draw {
            self.image_uses[*id] += 1;
        }
        if self.glyphs > 750_000 || self.bytes > 64 * 1024 * 1024 { return Err("导出排版超过 75 万字形／64 MiB 预算，已有输出文件未改动。".into()); }
        self.pages.last_mut().unwrap().push(draw); Ok(())
    }
    // 返回本块（含紧邻的 PNG 标题）的起点，连续标题共用同一起点。
    fn ensure(&mut self, height: f32) -> Result<BlockStart, String> {
        self.job.check()?;
        let heading = self.png_heading.take();
        if self.y + height > self.sheet.height - self.sheet.margin && self.y > self.sheet.margin {
            if self.pages.len() >= 1000 { return Err("导出超过 1000 页预算。".into()); }
            let mut page = Vec::new();
            let mut top = self.sheet.margin;
            // 首段排好后才知道准确高度。换图时直接平移已排好的标题，不重复塑形或计入字形预算。
            if let Some(start) = heading.filter(|s| s.draw > 0 && self.y - s.y + height <= self.sheet.content_height()) {
                page = self.pages.last_mut().unwrap().split_off(start.draw);
                for draw in &mut page {
                    let (Draw::Item { y, .. } | Draw::Rect { y, .. }) = draw;
                    *y = top + (*y - start.y);
                }
                top += self.y - start.y;
            }
            self.pages.push(page);
            self.y = top;
            return Ok(BlockStart { draw: 0, y: self.sheet.margin });
        }
        Ok(heading.unwrap_or_else(|| BlockStart { draw: self.pages.last().unwrap().len(), y: self.y }))
    }
    fn blocks(&mut self, blocks: &[Block]) -> Result<(), String> {
        for block in blocks { self.job.check()?; match block {
            Block::Paragraph(p) => self.paragraph(p)?, Block::Table(t) => self.table(t)?,
            Block::Rule => { self.ensure(18.0)?; self.add(Draw::Rect { x: self.sheet.margin, y: self.y + 6.0, w: self.sheet.content_width(), h: 0.7, color: rgb_bytes(self.appearance.theme.border) })?; self.y += 18.0; },
            Block::Code { text, language, offsets } => {
                let spans = (text.len() <= 256 * 1024).then(|| crate::markdown::highlight::code_block_uncached(text, language));
                for (index, line) in text.lines().enumerate() {
                    let at = line.as_ptr() as usize - text.as_ptr() as usize;
                    let origin = |part: std::ops::Range<usize>| {
                        let start = at + part.start;
                        let index = offsets.partition_point(|&(from, _)| from <= start).checked_sub(1)?;
                        let (from, source) = offsets[index];
                        Some(source + (start - from)..source + (at + part.end - from))
                    };
                    let mut runs = Vec::new();
                    if self.appearance.line_numbers { runs.push(Run { content: Content::Text(format!("{:>4}  ", index + 1)), source: None, style: Style { mono: true, ..Default::default() } }); }
                    let mut cursor = 0;
                    if let Some(spans) = spans.as_ref().and_then(|s| s.get(index)) { for (range, s) in spans {
                        if range.start > cursor { runs.push(Run { content: Content::Text(line[cursor..range.start].into()), source: origin(cursor..range.start), style: Style { mono: true, ..Default::default() } }); }
                        if let Some(value) = line.get(range.clone()) { runs.push(Run { content: Content::Text(value.into()), source: origin(range.clone()), style: Style { mono: true, bold: s.bold, italic: s.italic, color: Some(rgb_bytes(s.color.resolve(&self.appearance.theme))), ..Default::default() } }); cursor = range.end; }
                    } }
                    if cursor < line.len() || runs.is_empty() { runs.push(Run { content: Content::Text(line[cursor..].into()), source: origin(cursor..line.len()), style: Style { mono: true, ..Default::default() } }); }
                    let width = self.sheet.content_width();
                    let image = self.job.format == Format::Png;
                    if image {
                        for run in &mut runs {
                            run.style.code_block = true;
                            run.style.color.get_or_insert_with(|| rgb_bytes(self.appearance.theme.code_fg));
                        }
                        if self.appearance.line_numbers {
                            runs[0].style.color = Some(rgb_bytes(self.appearance.theme.muted));
                        }
                    }
                    let lines = self.lines(&runs, width - 12.0, (self.appearance.size * 0.7).clamp(7.0, 24.0))?;
                    for line in lines {
                        let h = line.height;
                        self.ensure(h)?;
                        if image {
                            self.add(Draw::Rect { x: self.sheet.margin, y: self.y, w: width, h,
                                color: rgb_bytes(self.appearance.theme.code_bg) })?;
                        }
                        self.draw_line(line, self.sheet.margin + 6.0, self.y, width - 12.0, Alignment::Left)?;
                        self.y += h;
                    }
                }
                self.y += 8.0;
            }
        } }
        Ok(())
    }
    fn lines(&mut self, runs: &[Run], available: f32, size: f32) -> Result<Vec<Line>, String> {
        let mut logical = String::new();
        for run in runs { match &run.content { Content::Raster(_) => logical.push('\u{fffc}'), _ => logical.push_str(run.label()) } }
        if logical.len() > 512 * 1024 { return Err("导出单段落超过 512 KiB 排版预算。".into()); }
        let bidi = BidiInfo::new(&logical, None);
        let mut offset = 0; let mut lines = Vec::new(); let mut line = Line { height: size * self.appearance.line_height.clamp(1.0,2.5), ..Default::default() };
        let mut count = 0usize;
        for run in runs {
            self.job.check()?;
            let level = bidi.levels.get(offset).copied().unwrap_or(Level::ltr());
            match &run.content {
                Content::Break => { lines.push(std::mem::take(&mut line)); line.height = size * 1.5; offset += 1; },
                Content::Raster(id) => {
                    let asset = &self.placements[*id];
                    let scale = (available / asset.width).min((self.sheet.content_height() - 10.0) / asset.height).min(1.0);
                    if asset.block && !line.items.is_empty() { lines.push(std::mem::take(&mut line)); }
                    let item = Item { kind: ItemKind::Image(asset.image), width: asset.width*scale, height: asset.height*scale, level, whitespace: false, source: run.source.clone() };
                    append(item, &mut line, &mut lines, available);
                    if asset.block { lines.push(std::mem::take(&mut line)); }
                    offset += '\u{fffc}'.len_utf8();
                },
                _ => {
                    let mut style = run.style.clone();
                    let text = match &run.content { Content::Footnote(label) => { style.shift = 1; style.link = Some(format!("#nomo-footnote-{label}")); label.as_str() }, _ => run.label() };
                    let run_size = size * style.scale() * if style.shift != 0 { 0.75 } else { 1.0 };
                    let run_start = offset;
                    for word in text.split_word_bounds() {
                        if word.contains(['\n','\r']) { for ch in word.chars() { if ch == '\n' { lines.push(std::mem::take(&mut line)); line.height = size*1.5; } offset += ch.len_utf8(); } continue; }
                        let original_length = word.len(); let start = offset;
                        let word = word.replace('\t', "    ");
                        for (font, part) in self.fonts.segments(&word, &style, self.job)? {
                            let level = bidi.levels.get(offset).copied().unwrap_or(level);
                            let (glyphs, width) = self.fonts.shape(font, &part, run_size, level.is_rtl())?;
                            let chunks: Vec<&str> = if width > available { part.graphemes(true).collect() } else { vec![&part] };
                            let mut local = offset - run_start;
                            for (i, chunk) in chunks.iter().enumerate() {
                                count += 1;
                                if count > 100_000 { return Err("单段落排版超过预算。".into()); }
                                let (shaped, width) = if chunks.len() == 1 && i == 0 { (glyphs.clone(), width) } else { self.fonts.shape(font, chunk, run_size, level.is_rtl())? };
                                self.prepared += shaped.len() * std::mem::size_of::<KrillaGlyph>() + chunk.len() + 256;
                                if self.prepared > 64 * 1024 * 1024 { return Err("导出待分页字形超过 64 MiB 预算。".into()); }
                                let source = run.source.as_ref().map(|span| {
                                    if span.len() != text.len() { span.clone() }
                                    else if word.len() != original_length {
                                        let from = span.start + start - run_start;
                                        from..from + original_length
                                    } else { span.start + local..span.start + local + chunk.len() }
                                });
                                local += chunk.len();
                                let item = Item { source, kind: ItemKind::Text { text: chunk.to_string(), glyphs: shaped, font, size: run_size, style: style.clone() }, width,
                                    height: size * style.scale() * self.appearance.line_height.clamp(1.0,2.5), level, whitespace: !style.mono && chunk.chars().all(char::is_whitespace) };
                                append(item, &mut line, &mut lines, available);
                            }
                            offset += part.len();
                        }
                        offset = start + original_length;
                    }
                }
            }
        }
        if !line.items.is_empty() || lines.is_empty() { line.height = line.height.max(size * 1.4); lines.push(line); }
        Ok(lines)
    }
    fn draw_line(&mut self, line: Line, x: f32, y: f32, available: f32, align: Alignment) -> Result<(), String> {
        let mut x = x + match align { Alignment::Center => ((available-line.width)*0.5).max(0.0), Alignment::Right => (available-line.width).max(0.0), _ => 0.0 };
        let levels = line.items.iter().map(|item| item.level).collect::<Vec<_>>();
        let order = BidiInfo::reorder_visual(&levels);
        let mut items: Vec<Option<Item>> = line.items.into_iter().map(Some).collect();
        for i in order { let item = items[i].take().unwrap(); let width = item.width; let offset = (line.height-item.height).max(0.0) * if matches!(&item.kind, ItemKind::Text { .. }) { 0.78 } else { 1.0 };
            self.add(Draw::Item { item, x, y: y + offset })?; x += width;
        }
        Ok(())
    }
    fn paragraph(&mut self, p: &Paragraph) -> Result<(), String> {
        let base = (self.appearance.size * 0.75).clamp(8.0, 30.0);
        let size = if p.heading > 0 { base * [2.0,1.6,1.35,1.15,1.0,1.0][usize::from(p.heading-1).min(5)] } else { base };
        let indent = p.indent as f32 * 18.0 + if p.quote { 12.0 } else { 0.0 };
        let mut runs = p.runs.clone();
        if p.heading > 0 { for run in &mut runs { run.style.bold = true; run.style.color = Some(rgb_bytes(self.appearance.theme.heading)); } }
        if let Some(list) = p.list { runs.insert(0, Run::text(list.number.map_or("• ".into(), |n| format!("{n}. ")))); }
        let lines = self.lines(&runs, self.sheet.content_width()-indent, size)?;
        let first = lines.first().map_or(0.0, |l| l.height);
        let png = self.job.format == Format::Png;
        let keep = if png {
            // 标题与首段合计超过整张图时，尽量保住首行，其余逐行分图。
            let heading = self.png_heading.as_ref().map_or(0.0, |s| self.y - s.y);
            let total = lines.iter().map(|line| line.height).sum::<f32>();
            let limit = self.sheet.content_height();
            if total > limit || (heading + total > limit && heading + first <= limit) { first } else { total }
        } else {
            first + if p.heading > 0 { base*2.0 } else { 0.0 }
        };
        let start = self.ensure(keep)?;
        let page = self.pages.len();
        if !png {
            if let Some(id) = &p.id { self.destinations.insert(id.clone(), (self.pages.len()-1, self.y)); }
            if p.heading > 0 { self.headings.push((p.heading, p.runs.iter().map(Run::label).collect(), self.pages.len()-1, self.y)); }
        }
        for line in lines {
            self.ensure(line.height)?; let h = line.height;
            if p.quote { self.add(Draw::Rect { x: self.sheet.margin, y: self.y, w: 2.0, h, color: rgb_bytes(if self.job.format == Format::Png { self.appearance.theme.quote_border } else { self.appearance.theme.border }) })?; }
            let align = if p.runs.len() == 1 { if let Content::Raster(id) = p.runs[0].content {
                match self.placements[id].align.as_str() { "center" => Alignment::Center, "right" => Alignment::Right, _ => p.align }
            } else { p.align } } else { p.align };
            self.draw_line(line, self.sheet.margin+indent, self.y, self.sheet.content_width()-indent, align)?; self.y += h;
        }
        self.y += if p.heading > 0 { base*0.65 } else { base*0.4 };
        if png && p.heading > 0 && page == self.pages.len() {
            self.png_heading = Some(start);
        }
        Ok(())
    }
    fn table(&mut self, table: &Table) -> Result<(), String> {
        if table.columns == 0 { return Ok(()); }
        let mut widths: Vec<f32> = (0..table.columns).map(|i| table.widths.get(i).copied().unwrap_or(0.0).max(48.0)).collect();
        let total: f32 = widths.iter().sum(); for w in &mut widths { *w = *w / total * self.sheet.content_width(); }
        if widths.iter().any(|w| *w < 20.0) {
            self.report.warn("过宽表格按单元格顺序展开，完整保留内容");
            for cell in &table.cells {
                self.paragraph(&Paragraph { runs: vec![Run::text(format!("[第 {} 行，第 {} 列]", cell.row+1, cell.column+1))], ..Default::default() })?;
                self.paragraph(&Paragraph { runs: cell.runs.clone(), ..Default::default() })?;
            }
            return Ok(());
        }
        let mut rows = vec![20.0f32; table.rows]; let mut content = Vec::new();
        for cell in &table.cells {
            self.job.check()?;
            let width: f32 = widths[cell.column..cell.column+cell.colspan].iter().sum();
            let mut runs = cell.runs.clone(); if cell.header { for run in &mut runs { run.style.bold = true; } }
            let lines = self.lines(&runs, (width-8.0).max(1.0), (self.appearance.size*0.7).clamp(7.0,20.0))?;
            let height = lines.iter().map(|l| l.height).sum::<f32>() + 8.0;
            let current: f32 = rows[cell.row..cell.row+cell.rowspan].iter().sum();
            if height > current { rows[cell.row+cell.rowspan-1] += height-current; }
            content.push(lines);
        }
        let header_end = if table.cells.iter().filter(|c| c.row == 0).all(|c| c.header && c.rowspan == 1) { 1 } else { 0 };
        let mut row = 0;
        while row < table.rows {
            let mut end = row+1;
            loop { let next = table.cells.iter().filter(|c| c.row >= row && c.row < end).map(|c| c.row+c.rowspan).max().unwrap_or(end); if next <= end { break; } end = next; }
            let height: f32 = rows[row..end].iter().sum();
            if height > self.sheet.content_height() - if row > 0 && header_end == 1 { rows[0] } else { 0.0 } {
                self.report.warn("超高表格行按单元格顺序展开，完整保留内容");
                for cell in table.cells.iter().filter(|c| c.row >= row && c.row < end) {
                    self.paragraph(&Paragraph { runs: vec![Run::text(format!("[第 {} 行，第 {} 列]", cell.row+1, cell.column+1))], ..Default::default() })?;
                    self.paragraph(&Paragraph { runs: cell.runs.clone(), ..Default::default() })?;
                }
                row = end; continue;
            }
            let page = self.pages.len(); self.ensure(height)?;
            if self.pages.len() != page && row > 0 && header_end == 1 && rows[0] + height <= self.sheet.content_height() { self.draw_rows(table, &widths, &rows, &content, 0, 1)?; }
            self.draw_rows(table, &widths, &rows, &content, row, end)?; row = end;
        }
        self.y += 8.0; Ok(())
    }
    fn draw_rows(&mut self, table: &Table, widths: &[f32], heights: &[f32], content: &[Vec<Line>], from: usize, to: usize) -> Result<(), String> {
        for (index, cell) in table.cells.iter().enumerate().filter(|(_, c)| c.row >= from && c.row < to) {
            let x = self.sheet.margin + widths[..cell.column].iter().sum::<f32>(); let y = self.y + heights[from..cell.row].iter().sum::<f32>();
            let w = widths[cell.column..cell.column+cell.colspan].iter().sum::<f32>(); let h = heights[cell.row..cell.row+cell.rowspan].iter().sum::<f32>();
            if cell.header { self.add(Draw::Rect { x,y,w,h,color: rgb_bytes(if self.job.format == Format::Png { self.appearance.theme.table_header_bg } else { self.appearance.theme.surface }) })?; }
            let color = rgb_bytes(self.appearance.theme.border);
            for (x,y,w,h) in [(x,y,w,0.5),(x,y+h-0.5,w,0.5),(x,y,0.5,h),(x+w-0.5,y,0.5,h)] { self.add(Draw::Rect { x,y,w,h,color })?; }
            let mut top = y+4.0;
            for line in &content[index] { self.draw_line(line.clone(), x+4.0, top, (w-8.0).max(1.0), cell.align)?; top += line.height; }
        }
        self.y += heights[from..to].iter().sum::<f32>(); Ok(())
    }
}
fn append(item: Item, line: &mut Line, lines: &mut Vec<Line>, available: f32) {
    if !line.items.is_empty() && line.width + item.width > available { lines.push(std::mem::take(line)); }
    if line.items.is_empty() && item.whitespace { return; }
    line.width += item.width; line.height = line.height.max(item.height); line.items.push(item);
}
