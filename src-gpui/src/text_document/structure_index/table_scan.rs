//! GFM 解析器判定表尾，按真实行分片。超长行携带当前列，所有范围仍指向原文。
use super::{Scanner, line_end, parser, prefix};
use parser::{Block, TableSlice};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};

pub(super) struct LongTable {
    start: u64,
    html: bool,
    nested: bool,
    header: String,
    header_bytes: usize,
    header_hash: u32,
    sample_hash: u32,
    first_body_row: u64,
    column_offset: Option<usize>,
}

impl LongTable {
    pub(super) fn from_header(source: &str, start: u64, html: bool) -> Option<Self> {
        let offset = source.len() - source.trim_start().len();
        if html {
            let tag = parser::syntax::html_tag(source, offset)?;
            if tag.name != "table" || tag.closing { return None; }
            let after = tag.end + source[tag.end..].len() - source[tag.end..].trim_start().len();
            let body = parser::syntax::html_tag(source, after)?;
            if body.closing { return None; }
            let header_end = match body.name.as_str() {
                "tbody" => body.end,
                "tr" => tag.end,
                _ => return None,
            };
            let header = source[..header_end].to_string();
            return Some(Self { start, html: true, nested: false, header_hash: parser::source_hash(&header), sample_hash: parser::source_hash(&source[..prefix(source, header.len() + 4096)]), header_bytes: header.len(), header, first_body_row: 0, column_offset: None });
        }
        let first = source[..offset].rfind(['\r','\n']).map_or(0, |at| at + 1);
        let first = first + line_end(&source[first..], false)?;
        let second = line_end(&source[first..], false)?;
        let header = source.get(..first + second)?.to_owned();
        let mut nested = false;
        let found = Parser::new_ext(&header, parser::options()).any(|event| match event {
            Event::Start(Tag::Table(_)) => true,
            Event::Start(Tag::BlockQuote(_) | Tag::List(_) | Tag::Item) => { nested = true; false }
            _ => false,
        });
        if !found { return None; }
        Some(Self { start, html: false, nested, header_hash: parser::source_hash(&header), sample_hash: parser::source_hash(&source[..prefix(source, header.len() + 4096)]), header_bytes: header.len(), header: projection_header(&header, nested), first_body_row: 0, column_offset: None })
    }
}

impl Scanner {
    pub(in crate::text_document::structure_index) fn resume_table(&mut self, header: String, slice: &TableSlice) {
        if slice.preceding_bytes > 0 {
            self.table = Some(LongTable {
                start: self.from - slice.preceding_bytes, html: slice.html, nested: slice.nested, header_bytes: slice.header_bytes, header: if slice.html { header } else { projection_header(&header, slice.nested) }, header_hash: slice.header_hash, sample_hash: slice.sample_hash,
                first_body_row: slice.first_body_row, column_offset: slice.column_offset,
            });
        }
    }

    pub(super) fn advance_table(&mut self, blocks: &mut Vec<Block>, eof: bool) -> Result<bool, String> {
        let table = self.table.as_ref().unwrap();
        if table.html { return self.advance_html_table(blocks, eof); }
        let first = self.from == table.start;
        if !eof && self.pending.len() <= self.limit { return Ok(false); }
        let budget = if first { self.limit.max(table.header_bytes) } else { self.limit };
        let target = prefix(&self.pending, budget);
        let mut end = target;
        let true_eof = eof && end == self.pending.len();
        if !true_eof && let Some(at) = self.pending[..end].rfind(['\n', '\r']) {
            end = at + 1;
        }
        let partial = !true_eof && !self.pending[..end].ends_with(['\n', '\r']);
        if partial {
            // Keep an escaped pipe with its backslash even when the row spans pages.
            let slashes = self.pending[..end].bytes().rev().take_while(|b| *b == b'\\').count();
            if slashes % 2 == 1 && end > 1 { end -= 1; }
        }
        let leading = if first { String::new() } else { table_projection(&table.header, table.column_offset) };
        // One line of lookahead distinguishes a final page from a following paragraph.
        let tail = &self.pending[end..];
        let look = if partial { 0 } else {
            let probe = prefix(tail, self.limit);
            line_end(&tail[..probe], eof && probe == tail.len()).unwrap_or(probe)
        };
        if !eof && look == 0 && !partial { return Ok(false); }
        let projected = format!("{leading}{}", &self.pending[..end + look]);
        let boundary = leading.len() + end;
        let mut finish = 0;
        let mut rows = 0;
        let mut continues = false;
        let mut columns = 0;
        let mut actual_columns = 0usize;
        let mut events = Parser::new_ext(&projected, parser::options()).into_offset_iter();
        if let Some((Event::Start(Tag::Table(alignments)), range)) = events.find(|(event, _)| matches!(event, Event::Start(Tag::Table(_)))) {
            columns = alignments.len();
            finish = range.end.min(boundary);
            continues = range.end > boundary || (partial && range.end == boundary);
            for (event, range) in events {
                if matches!(event, Event::Start(Tag::TableRow)) && range.start >= boundary { break; }
                match event {
                    Event::Start(Tag::TableRow) => actual_columns = 0,
                    Event::Start(Tag::TableCell) if !range.is_empty() => actual_columns += 1,
                    Event::End(TagEnd::TableRow) => {
                        rows += 1;
                        if rows == 64 && range.end < finish { finish = range.end; continues = true; break; }
                    }
                    Event::End(TagEnd::Table) => break,
                    _ => {}
                }
            }
        }
        let consumed = finish.saturating_sub(leading.len());
        if consumed == 0 { self.table = None; return Ok(true); }
        let split_row = partial && finish == boundary && continues;
        let slice = TableSlice { html: false, nested: table.nested, preceding_bytes: self.from - table.start, header_bytes: table.header_bytes,
            first_body_row: table.first_body_row, continues, header_hash: table.header_hash, sample_hash: table.sample_hash, column_offset: table.column_offset };
        let mut block = parser::table_metadata(&projected[..finish], self.revision);
        let source = &self.pending[..consumed];
        let lines = parser::line_count(source);
        block.from_byte = self.from;
        block.to_byte = self.from + consumed as u64;
        block.from_line = self.line;
        block.to_line = self.line + lines;
        // 续页合成的表头和跨页单元格的续行都已经在前面的页计过。
        block.body_rows.fixed = block.body_rows.fixed.saturating_sub(u32::from(!first) + u32::from(table.column_offset.is_some()));
        block.kind = "table_slice".into();
        block.source_hash = Some(parser::source_hash(source));
        block.footnotes.retain(|note| note.from_byte >= leading.len() as u64);
        for note in &mut block.footnotes {
            note.from_byte = self.from + (note.from_byte - leading.len() as u64);
            note.to_byte = self.from + (note.to_byte - leading.len() as u64);
        }
        block.table_slice = Some(slice);
        blocks.push(block);
        if continues {
            let state = self.table.as_mut().unwrap();
            state.first_body_row += rows - u64::from(split_row && rows > 0);
            state.column_offset = split_row.then(|| actual_columns.saturating_sub(1).min(columns.saturating_sub(1)));
        } else { self.table = None; }
        self.consume(consumed);
        Ok(true)
    }
}

impl Scanner {
    /// HTML 表在不跨越 rowspan 的行尾封页。标签由同一 HTML 词法器读取。
    fn advance_html_table(&mut self, blocks: &mut Vec<Block>, eof: bool) -> Result<bool, String> {
        let table = self.table.as_ref().unwrap();
        let first = self.from == table.start;
        if !eof && self.pending.len() < self.limit { return Ok(false); }
        let mut at = if first { table.header.len() } else { 0 };
        let mut end = 0;
        let mut rows = 0u64;
        let mut open_through = 0;
        let mut committed_rows = 0;
        let mut inside_row = false;
        let mut closed = false;
        while let Some(next) = self.pending[at..].find('<') {
            at += next;
            let Some(tag) = parser::syntax::html_tag(&self.pending, at) else {
                if !self.pending[at..].contains('>') { break; }
                at += 1;
                continue;
            };
            at = tag.end;
            match (tag.name.as_str(), tag.closing) {
                ("tr", false) => {
                    if end > 0 && (end >= self.limit / 2 || committed_rows >= 32) { break; }
                    inside_row = true;
                }
                ("th" | "td", false) if inside_row => {
                    if let Some(span) = tag.attrs.get("rowspan").and_then(|s| s.parse::<u64>().ok()) {
                        open_through = open_through.max(rows.saturating_add(span));
                    }
                }
                ("tr", true) if inside_row => {
                    rows += 1;
                    inside_row = false;
                    if rows >= open_through { end = at; committed_rows = rows; }
                }
                ("table", true) => { end = at; committed_rows = rows; closed = true; break; }
                _ => {}
            }
        }
        if !closed && (end == 0 || at == self.pending.len() || self.pending[at..].trim().is_empty())
            && !eof && self.pending.len() < parser::MAX_OBJECT_BYTES - 16 * 1024 {
            return Ok(false);
        }
        if end == 0 {
            // 超大不可切分的跨行网格仍遵守完整对象的工作量预算。
            self.object = Some(super::OpenObject { kind: "html_block".into(), html_end: Some("</table>".into()), ..Default::default() });
            self.table = None;
            return Ok(true);
        }
        if closed {
            let rest = &self.pending[end..];
            if let Some(n) = line_end(rest, eof) && rest[..n].trim().is_empty() { end += n; }
        }
        let continues = !closed && (!eof || end < self.pending.len());
        let slice = TableSlice { html: true, nested: false, preceding_bytes: self.from - table.start, header_bytes: table.header_bytes,
            header_hash: table.header_hash, sample_hash: table.sample_hash, first_body_row: table.first_body_row, column_offset: None, continues };
        let real = &self.pending[..end];
        let lines = parser::line_count(real);
        blocks.push(Block { id: parser::new_block_id(), version: self.revision, content_version: self.revision,
            from_byte: self.from, to_byte: self.from + end as u64, from_line: self.line, to_line: self.line + lines,
            body_rows: parser::BodyRows { fixed: committed_rows as u32, soft: 0 },
            kind: "table_slice".into(), mode: "semantic".into(), layout_units: committed_rows.max(1) as usize,
            metrics_complete: false, semantic_complete: true, has_toc: false, enhancements: Default::default(), enhancement_objects: 0,
            definitions: Default::default(), references: Vec::new(), headings: Vec::new(), footnotes: Vec::new(),
            source_hash: Some(parser::source_hash(real)), table_slice: Some(slice), list_start: None, code_slice: None });
        if continues { self.table.as_mut().unwrap().first_body_row += committed_rows; } else { self.table = None; }
        self.consume(end);
        Ok(true)
    }
}

/// A very long header's *text* is only drawn once. Every body page needs the
/// column count and alignments, which are present in the delimiter line.
pub(crate) fn projection_header(header: &str, nested: bool) -> String {
    if nested || header.len() <= 4096 { return header.to_owned(); }
    let delimiter = header.trim_end_matches(['\r', '\n']).rsplit(['\r', '\n']).next().unwrap_or("");
    let columns = delimiter.trim().trim_matches('|').split('|').count();
    format!("|{}\n{}\n", " x |".repeat(columns), delimiter)
}

/// 续行前缀仅供解析器使用，前面的空单元格保留原列号。
pub(crate) fn table_projection(header: &str, column: Option<usize>) -> String {
    let mut result = header.to_owned();
    if let Some(column) = column {
        result.push('|');
        for _ in 0..column { result.push_str(" |"); }
        result.push(' ');
    }
    result
}
