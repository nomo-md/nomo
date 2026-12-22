//! Bounded continuation of top-level fenced code. Partial physical lines retain their line number.
use super::{Scanner, fence, line_end, parser, prefix};
use parser::{Block, CodeSlice, Enhancements};

pub(super) struct LongCode {
    start: u64,
    offset: u64,
    marker: u8,
    count: usize,
    language: String,
    partial_line: bool,
}

impl LongCode {
    pub(super) fn from_header(source: &str, start: u64) -> Option<Self> {
        let line = &source[..line_end(source, false)?];
        let (marker, count, _) = fence(line)?;
        // Only the language identifier affects highlighting. Do not copy the
        // rest of a long info string into every persisted continuation.
        let info = line.trim_start_matches(' ').get(count..)?;
        let language = info.split_whitespace().next().unwrap_or("");
        if language.eq_ignore_ascii_case("mermaid") { return None; }
        let language = if language.len() <= 256 { language.to_owned() } else { String::new() };
        Some(Self { start, offset: 0, marker, count, language, partial_line: false })
    }
}

impl Scanner {
    pub(in crate::text_document::structure_index) fn resume_code(&mut self, slice: &CodeSlice) {
        if slice.preceding_bytes != 0 {
            self.code = Some(LongCode { start: self.from - slice.preceding_bytes, offset: slice.line_offset,
                marker: slice.marker, count: slice.marker_count, language: slice.language.clone(), partial_line: slice.starts_mid_line });
        }
    }

    pub(super) fn advance_code(&mut self, blocks: &mut Vec<Block>, eof: bool) -> bool {
        let state = self.code.as_mut().unwrap();
        if !eof && self.pending.len() <= self.limit { return false; }
        let first = state.start == self.from;
        let body_start = if first { line_end(&self.pending, eof).unwrap_or(0) } else { 0 };
        let mut end = body_start;
        let mut body_end = end;
        let mut closed = false;
        let mut partial = state.partial_line;
        let mut lines = 0;
        while end < self.pending.len() && lines < 128 {
            let tail = &self.pending[end..];
            let full = line_end(tail, eof).or_else(|| eof.then_some(tail.len()));
            let room = self.limit.saturating_sub(end);
            if full.is_none_or(|length| length > room) && end > 0 { break; }
            let count = full.unwrap_or(tail.len()).min(room);
            let count = prefix(tail, count);
            if count == 0 { break; }
            let whole = full == Some(count);
            let line = &tail[..count];
            closed = !partial && whole && fence(line).is_some_and(|(m, n, close)| m == state.marker && n >= state.count && close);
            end += count;
            if closed { break; }
            body_end = end;
            lines += parser::line_count(line);
            let completed_fragment = partial && whole;
            partial = !whole;
            // The final part of a split physical line can share one horizontal row with its predecessors.
            if completed_fragment || end >= self.limit { break; }
        }
        if end == 0 { return false; }
        let continues = !closed && !(eof && end == self.pending.len());
        let text = &self.pending[..end];
        let newlines = parser::line_count(text);
        let body = &text[body_start..body_end];
        let rows = lines + u64::from(!body.is_empty() && !body.ends_with(['\r', '\n']));
        let slice = CodeSlice { preceding_bytes: self.from - state.start, line_offset: state.offset, marker: state.marker,
            marker_count: state.count, language: state.language.clone(), body_start, body_end,
            starts_mid_line: state.partial_line, continues };
        blocks.push(Block { id: parser::new_block_id(), version: self.revision, content_version: self.revision,
            from_byte: self.from, to_byte: self.from + end as u64, from_line: self.line, to_line: self.line + newlines,
            body_rows: parser::BodyRows { fixed: u32::from(first), soft: 0 },
            kind: "code_slice".into(), mode: "semantic".into(), layout_units: rows.max(1) as usize,
            enhancement_objects: usize::from(first), enhancements: Enhancements { code_blocks: usize::from(first), ..Default::default() },
            metrics_complete: true, semantic_complete: true, has_toc: false, headings: vec![], references: vec![], definitions: Default::default(),
            source_hash: Some(parser::source_hash(text)), footnotes: vec![], list_start: None, table_slice: None, code_slice: Some(slice) });
        state.offset += lines;
        state.partial_line = partial;
        self.consume(end);
        if !continues { self.code = None; }
        true
    }
}
