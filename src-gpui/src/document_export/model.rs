//! PDF、Word、PNG 共用的临时语义模型；只在固定快照的后台导出任务中存在。
use super::{Job, ExportReport};
use crate::nomo_mark::clipboard_content::HiddenHtml;
use crate::{markdown_templates::InlineFormat, nomo_mark::{html_table::{self, InlineAtom, HtmlTable, HtmlFragment}, image_properties::ImageProperties, nomo_syntax}};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::{collections::{BTreeMap, BTreeSet}, ops::Range, sync::Arc};

#[derive(Clone, Default, PartialEq)]
pub(super) struct Style {
    pub bold: bool, pub italic: bool, pub mono: bool, pub strike: bool,
    pub underline: bool, pub highlight: bool, pub shift: i8,
    pub code_block: bool,
    pub color: Option<[u8; 3]>, pub link: Option<String>,
    pub foreground: Option<crate::layout::ColorRole>, pub background: Option<crate::layout::ColorRole>,
    pub font_family: Option<gpui::SharedString>, pub font_scale: u16,
}
impl Style {
    pub fn scale(&self) -> f32 { if self.font_scale == 0 { 1.0 } else { f32::from(self.font_scale) / 1000.0 } }
    fn html(&mut self, html: crate::nomo_mark::html_style::HtmlStyle) {
        self.foreground = html.foreground.or(self.foreground);
        self.background = html.background.or(self.background);
        self.font_scale = html.resolved_scale(self.font_scale);
        if html.font_family.is_some() { self.font_family = html.font_family; }
        self.bold = html.bold.unwrap_or(self.bold);
        self.italic = html.italic.unwrap_or(self.italic);
        self.underline = html.underline.unwrap_or(self.underline);
        self.strike = html.strike.unwrap_or(self.strike);
        self.shift = html.shift.unwrap_or(self.shift);
        self.mono |= html.mono;
    }
    pub fn background_rgb(&self, theme: &crate::theme::Theme) -> Option<[u8; 3]> {
        self.background.map(|color| composite(match color {
            crate::layout::ColorRole::Palette(index) => theme.palette_bg[usize::from(index).min(6)],
            _ => color.resolve(theme),
        }, super::layout::rgb_bytes(theme.document_bg)))
    }
    pub fn foreground_rgb(&self, theme: &crate::theme::Theme) -> Option<[u8; 3]> {
        self.foreground.map(|color| composite(color.resolve(theme), self.background_rgb(theme).unwrap_or_else(|| super::layout::rgb_bytes(theme.document_bg))))
    }

    fn format(&mut self, format: InlineFormat) {
        match format {
            InlineFormat::Strong => self.bold = true, InlineFormat::Emphasis => self.italic = true,
            InlineFormat::Code => self.mono = true, InlineFormat::Strike => self.strike = true,
            InlineFormat::Underline => self.underline = true, InlineFormat::Highlight => self.highlight = true,
            InlineFormat::Superscript => self.shift = 1, InlineFormat::Subscript => self.shift = -1,
            InlineFormat::Link => {},
        }
    }
}
#[derive(Clone)]
pub(super) enum Content {
    Text(String), Break, Image(ImageProperties), Math(String, bool), Footnote(String), Raster(usize),
}
#[derive(Clone)]
pub(super) struct Run {
    pub content: Content, pub style: Style,
    /// 正文快照中的 UTF-8 字节区间。自动生成的项目符号、页眉等无对应源码。
    pub source: Option<Range<usize>>,
}
impl Run {
    pub fn text(text: impl Into<String>) -> Self { Self { content: Content::Text(text.into()), style: Style::default(), source: None } }
    pub fn label(&self) -> &str {
        match &self.content { Content::Text(s) | Content::Math(s, _) | Content::Footnote(s) => s, Content::Image(p) => &p.alt, Content::Break => "\n", Content::Raster(_) => "" }
    }
}
#[derive(Clone)]
pub(super) struct Paragraph {
    pub runs: Vec<Run>, pub heading: u8, pub id: Option<String>, pub indent: usize,
    pub quote: bool, pub align: Alignment, pub list: Option<ListItem>,
}
impl Default for Paragraph {
    fn default() -> Self { Self { runs: Vec::new(), heading: 0, id: None, indent: 0, quote: false, align: Alignment::None, list: None } }
}
#[derive(Clone, Copy)]
pub(super) struct ListItem { pub id: usize, pub level: usize, pub number: Option<u64> }
#[derive(Clone)]
pub(super) struct Cell {
    pub row: usize, pub column: usize, pub rowspan: usize, pub colspan: usize,
    pub header: bool, pub align: Alignment, pub runs: Vec<Run>,
}
pub(super) struct Table { pub rows: usize, pub columns: usize, pub cells: Vec<Cell>, pub widths: Vec<f32> }
pub(super) enum Block { Paragraph(Paragraph), Code { text: String, language: String, offsets: Vec<(usize, usize)> }, Table(Table), Rule }
#[derive(Default)]
pub(super) struct Model {
    pub blocks: Vec<Block>, pub footnotes: BTreeMap<String, Vec<Block>>,
    pub lists: Vec<Option<u64>>,
}
fn alignment(value: Option<&str>) -> Alignment {
    match value { Some("center") => Alignment::Center, Some("right") => Alignment::Right, Some("left") => Alignment::Left, _ => Alignment::None }
}
fn options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_MATH | Options::ENABLE_GFM | Options::ENABLE_SUPERSCRIPT | Options::ENABLE_SUBSCRIPT
}
pub(super) fn parse(source: &str, job: &Job, report: &mut ExportReport) -> Result<Model, String> {
    let base = nomo_syntax::front_matter_end(source).unwrap_or(0);
    let source = &source[base..];
    let mut builder = Builder { model: Model::default(), paragraph: Paragraph::default(), styles: Vec::new(),
        lists: Vec::new(), quote: 0, pending: None, note: None, slugs: BTreeSet::new(), suffixes: BTreeMap::new(),
        references: Arc::new(BTreeMap::new()), hidden: HiddenHtml::default(), nodes: 0, bytes: 0, events: 0, job, report };
    let projected = nomo_syntax::project_comment_paragraphs(source, options());
    let parser = Parser::new_ext(&projected, options());
    let mut reference_bytes = 0;
    for (label, target) in parser.reference_definitions().iter() {
        let bytes = label.len() + target.dest.len() + target.title.as_ref().map_or(0, |v| v.len());
        reference_bytes += bytes;
        if builder.references.len() >= 16_384 || reference_bytes > 2 * 1024 * 1024 { return Err("链接定义超过导出预算。".into()); }
        builder.budget(bytes)?;
        Arc::get_mut(&mut builder.references).unwrap().insert(crate::text_document::normalize_reference_label(label),
            (target.dest.to_string(), target.title.as_ref().map(ToString::to_string).unwrap_or_default()));
    }
    drop(parser);
    drop(projected);
    builder.markdown(source, 0, base)?;
    builder.flush()?;
    Ok(builder.model)
}
struct Builder<'a> {
    model: Model, paragraph: Paragraph, styles: Vec<(String, Style)>, lists: Vec<ListItem>,
    quote: usize, pending: Option<ListItem>, note: Option<String>, slugs: BTreeSet<String>,
    suffixes: BTreeMap<String, usize>, references: Arc<BTreeMap<String, (String, String)>>,
    hidden: HiddenHtml,
    nodes: usize, bytes: usize, events: usize, job: &'a Job<'a>, report: &'a mut ExportReport,
}
impl Builder<'_> {
    fn budget(&mut self, bytes: usize) -> Result<(), String> {
        self.nodes += 1; self.bytes += bytes + 256;
        if self.nodes > 100_000 || self.bytes > 48 * 1024 * 1024 { return Err("导出结构超过预算（10 万节点／48 MiB），原文未改动。".into()); }
        self.job.check()
    }
    fn tick(&mut self) -> Result<(), String> {
        self.events += 1;
        if self.events > 500_000 { return Err("导出解析事件超过预算。".into()); }
        self.job.check()
    }
    fn style(&self) -> Style { self.styles.last().map(|s| s.1.clone()).unwrap_or_default() }
    fn run(&mut self, content: Content, source: Range<usize>) -> Result<(), String> {
        self.push_run(Run { content, style: self.style(), source: Some(source) })
    }
    fn push_run(&mut self, run: Run) -> Result<(), String> {
        let bytes = match &run.content { Content::Image(p) => p.src.len() + p.alt.len() + p.title.len(), _ => run.label().len() };
        self.budget(bytes + run.style.link.as_ref().map_or(0, String::len) + run.style.font_family.as_ref().map_or(0, |name| name.len()))?;
        if self.paragraph.runs.is_empty() {
            self.paragraph.indent = self.lists.len().saturating_sub(1).min(8);
            self.paragraph.quote = self.quote > 0;
            self.paragraph.list = self.pending.take();
        }
        self.paragraph.runs.push(run); Ok(())
    }
    fn block(&mut self, block: Block) -> Result<(), String> {
        self.budget(0)?;
        if let Some(label) = &self.note { self.model.footnotes.entry(label.clone()).or_default().push(block); }
        else { self.model.blocks.push(block); }
        Ok(())
    }
    fn flush(&mut self) -> Result<(), String> {
        if self.paragraph.runs.is_empty() && self.paragraph.heading == 0 { return Ok(()); }
        let mut p = std::mem::take(&mut self.paragraph);
        if p.heading > 0 {
            let title: String = p.runs.iter().map(Run::label).collect();
            let filtered: String = title.to_lowercase().chars().filter(|c| c.is_alphanumeric() || c.is_whitespace() || *c == '-').take(8192).collect();
            let slug = filtered.split_whitespace().collect::<Vec<_>>().join("-");
            let base = if slug.is_empty() { format!("heading-{}", self.slugs.len() + 1) } else { slug };
            let mut id = base.clone();
            let suffix = self.suffixes.entry(base.clone()).or_insert(2);
            while self.slugs.contains(&id) { id = format!("{base}-{suffix}"); *suffix += 1; }
            self.slugs.insert(id.clone()); p.id = Some(id);
        }
        self.block(Block::Paragraph(p))
    }
    fn start_style(&mut self, name: &str, format: Option<InlineFormat>, link: Option<String>) -> Result<(), String> {
        if self.styles.len() >= 64 { return Err("行内样式嵌套超过导出预算。".into()); }
        let mut style = self.style();
        if let Some(format) = format { style.format(format); }
        if let Some(link) = link { style.link = Some(link); }
        self.styles.push((name.into(), style)); Ok(())
    }
    fn end_style(&mut self, name: &str) {
        if let Some(at) = self.styles.iter().rposition(|s| s.0 == name) { self.styles.truncate(at); }
    }
    fn markdown(&mut self, source: &str, depth: usize, base: usize) -> Result<(), String> {
        if depth > 16 { return Err("Details 嵌套超过导出预算。".into()); }
        // 引用表按文档保存；Details 递归仅借用这份有界索引。
        let references = self.references.clone();
        let mut resolve = |link: pulldown_cmark::BrokenLink<'_>| references.get(&crate::text_document::normalize_reference_label(&link.reference))
            .map(|(url, title)| (url.clone().into(), title.clone().into()));
        let projected = nomo_syntax::project_comment_paragraphs(source, options());
        let mut events = Parser::new_with_broken_link_callback(&projected, options(), Some(&mut resolve))
            .into_offset_iter().map(|(event, range)| (nomo_syntax::restore_inline_comment(source, event, &range), range)).peekable();
        let mut skip = 0..0;
        let mut table: Option<Table> = None;
        let mut alignments = Vec::new();
        let (mut row, mut column, mut header) = (0, 0, false);
        while let Some((mut event, mut range)) = events.next() {
            self.tick()?;
            // End 的区间包含整个容器；保留消费区间外已打开的父容器闭合事件。
            if range.start < skip.end && !(matches!(event, Event::End(_)) && range.start <= skip.start) {
                if range.end <= skip.end { continue; }
                if matches!(event, Event::Text(_)) { range.start = skip.end; event = Event::Text(source[range.clone()].into()); } else { continue; }
            }
            let origin = base + range.start..base + range.end;
            if self.hidden.active() {
                if let Event::Html(value) | Event::InlineHtml(value) = event { self.raw_html(&value, base + range.start)?; }
                continue;
            }
            match event {
                Event::Start(Tag::Paragraph) => { if table.is_none() { self.flush()?; } },
                Event::End(TagEnd::Paragraph) => { if table.is_none() { self.flush()?; } },
                Event::Start(Tag::Heading { level, .. }) => { self.flush()?; self.paragraph.heading = level as u8; },
                Event::End(TagEnd::Heading(_)) => self.flush()?,
                Event::Start(Tag::BlockQuote(kind)) => {
                    self.flush()?; self.quote += 1;
                    if let Some(kind) = kind { let mut run = Run::text(format!("{kind:?}")); run.style.bold = true; self.push_run(run)?; self.flush()?; }
                },
                Event::End(TagEnd::BlockQuote(_)) => { self.flush()?; self.quote = self.quote.saturating_sub(1); },
                Event::Start(Tag::List(start)) => {
                    self.flush()?;
                    if self.lists.len() >= 9 { return Err("列表嵌套超过 9 层。".into()); }
                    self.model.lists.push(start);
                    self.lists.push(ListItem { id: self.model.lists.len(), level: self.lists.len(), number: start });
                },
                Event::End(TagEnd::List(_)) => { self.flush()?; self.lists.pop(); },
                Event::Start(Tag::Item) => { self.flush()?; self.pending = self.lists.last().copied(); },
                Event::End(TagEnd::Item) => {
                    self.flush()?; self.pending = None;
                    if let Some(item) = self.lists.last_mut() { item.number = item.number.map(|n| n.saturating_add(1)); }
                },
                Event::Start(Tag::CodeBlock(kind)) => {
                    self.flush()?;
                    let language = match kind { CodeBlockKind::Fenced(lang) => lang.split_whitespace().next().unwrap_or("").to_owned(), _ => String::new() };
                    let mut text = String::new();
                    // 引用缩进和 CRLF 会让源码字节与代码正文错位。只记录不连续的片段。
                    let mut offsets = Vec::new();
                    for (event, part) in events.by_ref() { self.tick()?; match event {
                        Event::End(TagEnd::CodeBlock) => break,
                        Event::Text(t) => {
                            let start = base + part.start;
                            if offsets.last().is_none_or(|&(at, pos)| pos + (text.len() - at) != start) {
                                offsets.push((text.len(), start));
                            }
                            text.push_str(&t);
                        }
                        _ => {}
                    } }
                    self.budget(text.len() + offsets.len() * 16)?; self.block(Block::Code { text, language, offsets })?;
                },
                Event::Start(Tag::Image { dest_url, title, .. }) => {
                    let mut alt = String::new(); let mut end = range.end;
                    for (event, part) in events.by_ref() { self.tick()?; match event {
                        Event::End(TagEnd::Image) => { end = part.end; break; },
                        Event::Text(s) | Event::Code(s) => alt.push_str(&s), Event::SoftBreak | Event::HardBreak => alt.push(' '), _ => {}
                    } }
                    let mut props = ImageProperties { src: dest_url.into_string(), alt, title: title.into_string(), width: String::new(), align: String::new() };
                    if let Some(n) = source[end..].strip_prefix('{').and_then(|s| s.find('}').map(|n| n + 2)).filter(|n| *n <= 512) {
                        if let Some(p) = ImageProperties::read(&source[range.start..end+n]) { props.width = p.width; props.align = p.align; skip = end..end+n; }
                    }
                    self.run(Content::Image(props), origin)?;
                },
                Event::Start(Tag::Emphasis) => self.start_style("em", Some(InlineFormat::Emphasis), None)?,
                Event::Start(Tag::Strong) => self.start_style("strong", Some(InlineFormat::Strong), None)?,
                Event::Start(Tag::Strikethrough) => self.start_style("del", Some(InlineFormat::Strike), None)?,
                Event::Start(Tag::Superscript) => self.start_style("sup", Some(InlineFormat::Superscript), None)?,
                Event::Start(Tag::Subscript) => self.start_style("sub", Some(InlineFormat::Subscript), None)?,
                Event::Start(Tag::Link { dest_url, link_type, .. }) => self.start_style("a", None, Some(if link_type == pulldown_cmark::LinkType::Email { format!("mailto:{dest_url}") } else { dest_url.into_string() }))?,
                Event::End(TagEnd::Emphasis) => self.end_style("em"), Event::End(TagEnd::Strong) => self.end_style("strong"),
                Event::End(TagEnd::Strikethrough) => self.end_style("del"), Event::End(TagEnd::Superscript) => self.end_style("sup"),
                Event::End(TagEnd::Subscript) => self.end_style("sub"), Event::End(TagEnd::Link) => self.end_style("a"),
                Event::Text(t) => {
                    if source.get(range.clone()) == Some(t.as_ref()) {
                        let mut range = range;
                        while let Some((Event::Text(next), part)) = events.peek() {
                            if part.start != range.end || source.get(part.clone()) != Some(next.as_ref()) { break; }
                            range.end = part.end; events.next(); self.tick()?;
                        }
                        if range.len() > 512 * 1024 || source[range.clone()].bytes().filter(|b| matches!(b, b'^' | b'~')).count() > 16_384 {
                            return Err("单段连续文本超过导出解析预算。".into());
                        }
                        let mut expanded = Vec::new();
                        crate::nomo_mark::parse::expand_script_text(source, range, &mut expanded);
                        for (event, part) in expanded { self.tick()?; match event {
                            Event::Text(t) => self.run(Content::Text(t.into_string()), base + part.start..base + part.end)?,
                            Event::Start(Tag::Subscript) => self.start_style("sub", Some(InlineFormat::Subscript), None)?,
                            Event::Start(Tag::Superscript) => self.start_style("sup", Some(InlineFormat::Superscript), None)?,
                            Event::End(TagEnd::Subscript) => self.end_style("sub"), Event::End(TagEnd::Superscript) => self.end_style("sup"), _ => {}
                        } }
                    } else { self.run(Content::Text(t.into_string()), origin)?; }
                },
                Event::Code(t) => {
                    let mut style = self.style(); style.mono = true;
                    let span = source[range].find(t.as_ref()).map(|at| origin.start + at..origin.start + at + t.len()).unwrap_or(origin);
                    self.push_run(Run { content: Content::Text(t.into_string()), style, source: Some(span) })?;
                },
                Event::InlineMath(t) => self.run(Content::Math(t.into_string(), false), origin)?,
                Event::DisplayMath(t) => { self.flush()?; self.run(Content::Math(t.into_string(), true), origin)?; self.flush()?; },
                Event::SoftBreak | Event::HardBreak => self.run(Content::Break, origin)?,
                Event::Rule => { self.flush()?; self.block(Block::Rule)?; },
                Event::TaskListMarker(done) => self.run(Content::Text(if done { "☑ " } else { "☐ " }.into()), origin)?,
                Event::FootnoteReference(label) => self.run(Content::Footnote(label.into_string()), origin)?,
                Event::Start(Tag::FootnoteDefinition(label)) => { self.flush()?; self.note = Some(label.into_string()); },
                Event::End(TagEnd::FootnoteDefinition) => { self.flush()?; self.note = None; },
                Event::Start(Tag::Table(align)) => {
                    self.flush()?; alignments = align;
                    if alignments.len() > 64 { return Err("表格超过 64 列。".into()); }
                    table = Some(Table { rows: 0, columns: alignments.len(), cells: Vec::new(), widths: Vec::new() }); row = 0;
                },
                Event::Start(Tag::TableHead) => { header = true; column = 0; },
                Event::End(TagEnd::TableHead) => { header = false; row += 1; },
                Event::Start(Tag::TableRow) => { column = 0; },
                Event::End(TagEnd::TableRow) => { row += 1; if row > 2048 { return Err("表格超过 2048 行。".into()); } },
                Event::Start(Tag::TableCell) => {},
                Event::End(TagEnd::TableCell) => {
                    if let Some(t) = table.as_mut() {
                        let p = std::mem::take(&mut self.paragraph);
                        t.cells.push(Cell { row, column, rowspan: 1, colspan: 1, header, align: alignments.get(column).copied().unwrap_or(Alignment::None), runs: p.runs }); column += 1;
                    }
                },
                Event::End(TagEnd::Table) => { if let Some(mut t) = table.take() { t.rows = row; self.block(Block::Table(t))?; } },
                Event::Start(Tag::HtmlBlock) => {
                    // HTML 事件可能逐行给出；先以完整块范围解析跨行的 Nomo 合并表格。
                    if nomo_syntax::html_tag(source, range.start).is_some_and(|t| t.name == "table" && !t.closing) {
                        if range.len() > 512 * 1024 { return Err("单个 HTML 表格超过 512 KiB 导出预算。".into()); }
                        if let Some(table) = HtmlTable::parse(source, range.clone()) {
                            self.flush()?; let mut cursor = table.source.start; self.html_table(source, table, &mut cursor, base)?; skip = range.clone();
                        }
                    } else if range.len() <= 512 * 1024 {
                        if let Some(fragments) = HtmlFragment::parse_all(source, range.clone()) {
                            self.flush()?;
                            for fragment in fragments { self.html_fragment(source, fragment, base)?; }
                            skip = range.clone();
                        }
                    }
                },
                Event::Html(value) | Event::InlineHtml(value) => {
                    if value.len() > 512 * 1024 { return Err("单个 HTML 结构超过 512 KiB 导出预算。".into()); }
                    if let Some(run) = html_table::atom_at(source, range.start).filter(|r| r.atom.is_some()) {
                        skip = run.source.clone(); self.html_run(run, base)?;
                        if skip.end < range.end { self.raw_html(&source[skip.end..range.end], base + skip.end)?; }
                    } else if let Some(details) = nomo_syntax::details(source, range.start) {
                        self.flush()?; self.raw_html(&source[range.start..details.body_from], base + range.start)?; self.flush()?;
                        self.markdown(&source[details.body_from..details.body_to], depth + 1, base + details.body_from)?; self.flush()?; skip = range.start..details.end;
                    } else if let Some(t) = HtmlTable::parse(source, range.clone()) {
                        self.flush()?; let mut cursor = t.source.start; self.html_table(source, t, &mut cursor, base)?;
                    } else if let Some(fragments) = HtmlFragment::parse_all(source, range.clone()) {
                        self.flush()?;
                        for fragment in fragments { self.html_fragment(source, fragment, base)?; }
                    } else { self.raw_html(&value, base + range.start)?; }
                },
                Event::End(TagEnd::HtmlBlock) => {},
                _ => self.report.warn("部分扩展结构按文本保留"),
            }
        }
        Ok(())
    }
    fn html_fragment(&mut self, source: &str, fragment: HtmlFragment, base: usize) -> Result<(), String> {
        let mut cursor = fragment.source.start;
        let end = fragment.source.end;
        let mut tables = fragment.tables.into_iter().peekable();
        let mut lists: [Option<ListItem>; 9] = [None; 9];
        for (cell, block) in fragment.cells.into_iter().zip(fragment.blocks) {
            while tables.peek().is_some_and(|table| table.source.start < cell.source.start) {
                self.html_table(source, tables.next().unwrap(), &mut cursor, base)?;
            }
            if block.rule { self.block(Block::Rule)?; continue; }
            for run in cell.runs { self.html_styles_until(source, &mut cursor, run.source.start)?; self.html_run(run, base)?; }
            if !self.paragraph.runs.is_empty() {
                self.paragraph.heading = block.heading.unwrap_or(0);
                self.paragraph.align = alignment(cell.align.as_deref());
                self.paragraph.quote |= block.quote;
                let level = block.depth.saturating_sub(usize::from(block.list.is_some())).min(8);
                self.paragraph.indent = self.paragraph.indent.max(level);
                if let Some(number) = block.list {
                    let previous = lists[level].filter(|item| item.number.map(|n| n.saturating_add(1)) == number);
                    let id = previous.map_or_else(|| { self.model.lists.push(number); self.model.lists.len() }, |item| item.id);
                    lists[level] = Some(ListItem { id, level, number });
                    lists[level + 1..].fill(None);
                    self.paragraph.list = lists[level];
                } else { lists.fill(None); }
                for run in &mut self.paragraph.runs {
                    run.style.mono |= block.pre;
                    run.style.bold |= block.definition;
                }
            }
            self.flush()?;
        }
        for table in tables { self.html_table(source, table, &mut cursor, base)?; }
        self.html_styles_until(source, &mut cursor, end)?;
        Ok(())
    }
    fn html_run(&mut self, run: html_table::InlineRun, base: usize) -> Result<(), String> {
        // html_styles_until 已按源码顺序计算嵌套和样式重置，不能在末尾重新套用外层粗斜体。
        let mut style = self.style();
        style.highlight |= run.formats.contains(&InlineFormat::Highlight);
        style.link = run.link.map(|url| url.to_string()).or(style.link);
        let content = match run.atom {
            Some(InlineAtom::Image { src, alt, width, align, .. }) => Content::Image(ImageProperties { src, alt, title: String::new(), width: width.map(|w| match w {
                crate::nomo_mark::image_properties::ImageWidth::Pixels(v) => format!("{v}px"),
                crate::nomo_mark::image_properties::ImageWidth::Percent(v) => format!("{v}%"),
            }).unwrap_or_default(), align: align.unwrap_or_default() }),
            Some(InlineAtom::Math(tex)) => Content::Math(tex, false),
            Some(InlineAtom::Comment(text)) => {
                if self.job.format == super::Format::Png || matches!(text.trim(), "toc" | "/toc") || crate::text_document::markdown_lint::is_directive(&text) { return Ok(()); }
                style.color = Some([55, 120, 65]); Content::Text(text) },
            Some(InlineAtom::Footnote(label)) => Content::Footnote(label), None => Content::Text(run.text),
        };
        self.push_run(Run { content, style, source: Some(base + run.source.start..base + run.source.end) })
    }
    fn html_table(&mut self, source: &str, t: HtmlTable, cursor: &mut usize, base: usize) -> Result<(), String> {
        if t.columns > 64 || t.rows > 2048 { return Err("表格超过导出预算（2048 行／64 列）。".into()); }
        if let Some(range) = &t.caption {
            self.raw_html(&source[range.clone()], base + range.start)?;
            self.flush()?;
        }
        let mut table = Table { rows: t.rows, columns: t.columns, cells: Vec::new(), widths: vec![0.0; t.columns] };
        for c in t.cells {
            for (offset, width) in c.widths.iter().enumerate() { if let Some(w) = table.widths.get_mut(c.column + offset) { *w = (*width as f32).max(*w); } }
            for run in c.runs { self.html_styles_until(source, cursor, run.source.start)?; self.html_run(run, base)?; }
            let p = std::mem::take(&mut self.paragraph);
            table.cells.push(Cell { row: c.row, column: c.column, rowspan: c.rowspan, colspan: c.colspan, header: c.header,
                align: match c.align.as_deref() { Some("center") => Alignment::Center, Some("right") => Alignment::Right, _ => Alignment::Left }, runs: p.runs });
        }
        self.html_styles_until(source, cursor, t.source.end)?;
        self.block(Block::Table(table))
    }
    fn html_style_tag(&mut self, tag: &nomo_syntax::HtmlTag) -> Result<(), String> {
        if !matches!(tag.name.as_str(), "font" | "span" | "kbd" | "small" | "big" | "p" | "div" | "section" | "td" | "th"
            | "article" | "center" | "header" | "footer" | "figure" | "figcaption" | "li" | "ul" | "ol" | "dt" | "dd" | "blockquote" | "pre"
            | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "a" | "strong" | "b" | "i" | "em" | "u" | "ins" | "mark"
            | "s" | "del" | "strike" | "sup" | "sub" | "code") || tag.self_closing { return Ok(()); }
        if tag.closing { self.end_style(&tag.name); }
        else {
            self.start_style(&tag.name, None, None)?;
            self.styles.last_mut().unwrap().1.html(crate::nomo_mark::html_style::HtmlStyle::parse(tag));
        }
        Ok(())
    }
    // HTML 表格/容器的语义 run 不含标签；按源位置顺序恢复样式作用域。
    fn html_styles_until(&mut self, source: &str, cursor: &mut usize, to: usize) -> Result<(), String> {
        while *cursor < to {
            self.tick()?;
            let Some(relative) = source[*cursor..to].find('<') else { *cursor = to; break; };
            let at = *cursor + relative;
            if source[at..].starts_with("<!--") { *cursor = source[at..to].find("-->").map_or(to, |end| at + end + 3); }
            else if let Some(tag) = nomo_syntax::html_tag(source, at).filter(|tag| tag.end <= to) {
                self.html_style_tag(&tag)?; *cursor = tag.end;
            } else { *cursor = at + 1; }
        }
        Ok(())
    }
    fn raw_html(&mut self, source: &str, base: usize) -> Result<(), String> {
        let mut at = 0;
        while at < source.len() {
            self.tick()?;
            if self.hidden.active() {
                if let Some(tag) = nomo_syntax::html_tag(source, at) {
                    self.hidden.consume(&tag); at = tag.end;
                } else {
                    at += source[at..].chars().next().unwrap().len_utf8();
                    at += source[at..].find('<').unwrap_or(source.len() - at);
                }
                continue;
            }
            if source[at..].starts_with("<!--") {
                if let Some(end) = source[at+4..].find("-->") {
                    let text = source[at+4..at+4+end].trim();
                    if self.job.format != super::Format::Png && !matches!(text, "toc" | "/toc") && !crate::text_document::markdown_lint::is_directive(text) { let mut r = Run::text(text); r.source = Some(base + at..base + at + end + 7); r.style.color = Some([55,120,65]); self.push_run(r)?; }
                    at += end+7; continue;
                }
            }
            if let Some(run) = html_table::atom_at(source, at).filter(|r| r.atom.is_some()) { at = run.source.end; self.html_run(run, base)?; continue; }
            if let Some(tag) = nomo_syntax::html_tag(source, at) {
                let origin = base + at..base + tag.end;
                at = tag.end;
                if self.hidden.consume(&tag) { continue; }
                if matches!(tag.name.as_str(), "font" | "span" | "small" | "big" | "kbd") { self.html_style_tag(&tag)?; continue; }
                let format = match tag.name.as_str() { "b" | "strong" => Some(InlineFormat::Strong), "i" | "em" => Some(InlineFormat::Emphasis),
                    "u" | "ins" => Some(InlineFormat::Underline), "mark" => Some(InlineFormat::Highlight), "code" => Some(InlineFormat::Code),
                    "s" | "strike" | "del" => Some(InlineFormat::Strike), "sup" => Some(InlineFormat::Superscript), "sub" => Some(InlineFormat::Subscript), _ => None };
                if format.is_some() || tag.name == "a" {
                    if tag.closing { self.end_style(&tag.name); }
                    else if !tag.self_closing {
                        let link = tag.attrs.get("href").filter(|url| tag.name == "a" && html_table::safe_target(url, false)).cloned();
                        self.start_style(&tag.name, format, link)?;
                        self.styles.last_mut().unwrap().1.html(crate::nomo_mark::html_style::HtmlStyle::parse(&tag));
                    }
                } else { match tag.name.as_str() {
                    "br" => self.run(Content::Break, origin)?, "hr" => { self.flush()?; self.block(Block::Rule)?; },
                    "p" | "div" | "section" | "details" | "summary" | "center" | "article" | "header" | "footer" | "figure" | "figcaption" | "li" | "dt" | "dd" => {
                        self.flush()?;
                        self.html_style_tag(&tag)?;
                        if !tag.closing {
                            self.paragraph.align = if tag.name == "center" { Alignment::Center }
                                else { alignment(tag.attrs.get("align").map(String::as_str)) };
                        }
                    }
                    "input" if tag.attrs.get("type").is_some_and(|v| v.eq_ignore_ascii_case("checkbox")) => {
                        self.run(Content::Text(if tag.attrs.contains_key("checked") { "☑ " } else { "☐ " }.into()), origin)?;
                    }
                    _ => {},
                } }
                continue;
            }
            let end = source[at..].char_indices().skip(1).find(|(_, c)| *c == '<').map_or(source.len(), |(i, _)| at+i);
            self.run(Content::Text(html_escape::decode_html_entities(&source[at..end]).into_owned()), base + at..base + end)?; at = end;
        }
        Ok(())
    }
}

pub(super) fn composite(color: gpui::Hsla, background: [u8; 3]) -> [u8; 3] {
    let color = gpui::Rgba::from(color);
    let channels = [color.r, color.g, color.b];
    std::array::from_fn(|index| (channels[index] * 255.0 * color.a + f32::from(background[index]) * (1.0 - color.a)).round() as u8)
}
