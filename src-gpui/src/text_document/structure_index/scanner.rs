//! 读取页不是 Markdown 块；保留未确认后缀，在有界语义片段之间推进。
use super::parser::{self, Batch, Block, Enhancements, MAX_SEMANTIC_BYTES};
use std::collections::BTreeMap;

#[derive(Default)]
struct OpenObject {
    kind: String,
    fence: Option<(u8, usize)>,
    fence_opened: bool,
    blank: bool,
    continued_line: bool,
    front_end: Option<&'static str>,
    math_end: Option<&'static str>,
    details: Option<DetailsBoundary>,
    html_end: Option<String>,
    images: Option<ImageContainer>,
    block: Option<Block>,
}

impl OpenObject {
    fn classify(block: &mut Block, images: Option<&ImageContainer>, finished: bool) {
        if let Some(images) = images {
            // 分页一旦发布，就会把整个修订标为结构不完整。先确认整个 HTML 块的内容。
            if !finished { return; }
            if images.complete() {
                block.kind = "embedded_image".into();
                block.semantic_complete = true;
                block.source_hash = Some(images.hash);
                block.enhancements.html_details = 1;
                block.enhancement_objects = 1;
                return;
            }
        }
        if block.to_byte - block.from_byte > parser::object_budget(&block.kind) as u64 {
            block.mode = "object_pages".into();
        }
    }
}

/// 只有块边界明确后才发布完整对象。排除注释、围栏内的伪闭合标签。
#[derive(Default)]
struct DetailsBoundary {
    depth: usize,
    fence: Option<(u8, usize)>,
    comment: bool,
    raw_end: Option<String>,
    source: String,
    streaming: bool,
    ticks: usize,
}
impl DetailsBoundary {
    fn closes(&mut self, line: &str, whole_line: bool) -> bool {
        if !self.streaming {
            if self.source.len() + line.len() <= parser::MAX_OBJECT_BYTES {
                self.source.push_str(line);
            } else {
                self.source = String::new();
                self.streaming = true;
            }
        }
        if whole_line && !self.comment && self.raw_end.is_none() && self.ticks == 0 {
            if let Some((marker, count)) = self.fence {
                if fence(line).is_some_and(|(m, n, end)| m == marker && n >= count && end) { self.fence = None; }
                return false;
            }
            if let Some((marker, count, _)) = fence(line) {
                self.fence = Some((marker, count));
                return false;
            }
            if line.starts_with("    ") || line.starts_with('\t') { return false; }
        }
        let mut at = 0;
        while at < line.len() {
            if self.comment {
                let Some(end) = line[at..].find("-->") else { break; };
                self.comment = false;
                at += end + 3;
                continue;
            }
            let Some(next) = line[at..].find(['<', '`', '\\']) else { break; };
            at += next;
            if line.as_bytes()[at] == b'\\' {
                at += 1;
                if let Some(ch) = line[at..].chars().next() { at += ch.len_utf8(); }
                continue;
            }
            if line.as_bytes()[at] == b'`' {
                let ticks = line[at..].bytes().take_while(|b| *b == b'`').count();
                if self.ticks == 0 { self.ticks = ticks; } else if self.ticks == ticks { self.ticks = 0; }
                at += ticks;
                continue;
            }
            if self.ticks != 0 { at += 1; continue; }
            if self.raw_end.is_none() && line[at..].starts_with("<!--") {
                self.comment = true;
                at += 4;
                continue;
            }
            let Some(tag) = parser::syntax::html_tag(line, at) else { at += 1; continue; };
            at = tag.end;
            if let Some(name) = &self.raw_end {
                if tag.closing && tag.name == *name { self.raw_end = None; }
            } else if !tag.closing && matches!(tag.name.as_str(), "code" | "pre" | "script" | "style" | "textarea") {
                self.raw_end = Some(tag.name);
            } else if tag.name == "details" && !tag.self_closing {
                if tag.closing {
                    self.depth = self.depth.saturating_sub(1);
                    if self.depth == 0 {
                        if self.streaming { return true; }
                        let start = self.source.len() - self.source.trim_start().len();
                        if parser::syntax::details(&self.source, start).is_some() { return true; }
                    }
                } else { self.depth += 1; }
            }
        }
        false
    }
}

#[path = "table_scan.rs"]
mod table_scan;
use table_scan::LongTable;
pub(crate) use table_scan::{projection_header, table_projection};
#[path = "code_scan.rs"]
mod code_scan;
use code_scan::LongCode;
#[path = "image_scan.rs"]
mod image_scan;
use image_scan::ImageContainer;

/// 仅保存超长图片所在行的语法外壳。每页消耗编码，原字节始终由文档会话拥有。
#[derive(Default)]
struct EmbeddedLine {
    omitted: usize,
    hash: u32,
}

pub struct Scanner {
    image: Option<EmbeddedLine>,
    revision: u64,
    pending: String,
    from: u64,
    line: u64,
    pub(super) starts_mid_line: bool,
    object: Option<OpenObject>,
    table: Option<LongTable>,
    code: Option<LongCode>,
    finished: bool,
    limit: usize,
    examined: usize,
    pub(super) list_start: Option<u64>,
    pub(super) heading_level: Option<u8>,
}

fn prefix(source: &str, limit: usize) -> usize {
    let mut end = source.len().min(limit);
    while !source.is_char_boundary(end) {
        end -= 1;
    }
    if source.as_bytes().get(end.wrapping_sub(1)) == Some(&b'\r')
        && source.as_bytes().get(end) == Some(&b'\n')
    {
        end -= 1;
    }
    end
}
fn line_end(source: &str, eof: bool) -> Option<usize> {
    let at = source.find(['\r', '\n'])?;
    if source.as_bytes()[at] == b'\r' {
        if at + 1 == source.len() && !eof {
            return None;
        }
        Some(at + 1 + usize::from(source.as_bytes().get(at + 1) == Some(&b'\n')))
    } else {
        Some(at + 1)
    }
}
pub(in crate::text_document) fn fence(line: &str) -> Option<(u8, usize, bool)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let marker = *trimmed.as_bytes().first()?;
    if !b"`~".contains(&marker) {
        return None;
    }
    let run = trimmed.bytes().take_while(|ch| *ch == marker).count();
    (run >= 3).then(|| (marker, run, trimmed[run..].trim().is_empty()))
}

impl Scanner {
    pub fn new(revision: u64, from: u64, line: u64) -> Self {
        Self {
            revision,
            pending: String::new(),
            image: None,
            from,
            line,
            starts_mid_line: false,
            object: None,
            table: None,
            code: None,
            finished: false,
            limit: MAX_SEMANTIC_BYTES,
            examined: 0,
            list_start: None,
            heading_level: None,
        }
    }
    #[cfg(test)]
    pub fn consumed(&self) -> u64 {
        self.from
    }
    #[cfg(test)]
    pub fn pending_bytes(&self) -> usize {
        self.pending.len()
    }
    fn consume(&mut self, end: usize) {
        self.from += end as u64;
        self.starts_mid_line = !self.pending[..end].ends_with(['\r', '\n']);
        self.line += parser::line_count(&self.pending[..end]);
        self.pending.drain(..end);
        self.examined = 0;
    }
    /// 每次最多读入 16 KiB；返回定义增量，由索引服务维护全文首次有效定义。
    /// 调用方在读取页之间检查取消，普通语义前瞻最多为目标窗口的两倍。
    pub fn push(&mut self, text: &str, eof: bool) -> Result<Batch, String> {
        if self.finished {
            return Err("结构扫描已结束".into());
        }
        if text.len() > 16 * 1024 {
            return Err("结构读取页超过 16 KiB".into());
        }
        self.pending.push_str(text);
        let mut blocks = vec![];
        let mut references = BTreeMap::new();
        while !self.pending.is_empty() {
            if self.object.is_some() {
                if !self.advance_object(&mut blocks, eof) {
                    break;
                }
                continue;
            }
            if self.code.is_some() {
                if !self.advance_code(&mut blocks, eof) { break; }
                continue;
            }
            if self.table.is_some() {
                if !self.advance_table(&mut blocks, eof)? { break; }
                continue;
            }
            if let Some(level) = self.heading_level {
                let newline = line_end(&self.pending, eof);
                if newline.is_none() && !eof && self.pending.len() <= self.limit { break; }
                let end = prefix(&self.pending, newline.unwrap_or(self.pending.len()).min(self.limit));
                let text = &self.pending[..end];
                let lines = parser::line_count(text);
                blocks.push(Block {
                    id: parser::new_block_id(), version: self.revision, content_version: self.revision,
                    from_byte: self.from, to_byte: self.from + end as u64, from_line: self.line, to_line: self.line + lines,
                    body_rows: parser::BodyRows { fixed: 0, soft: 0 },
                    kind: format!("heading_continuation_{level}"), mode: "semantic".into(), layout_units: 1,
                    metrics_complete: false, semantic_complete: true, has_toc: false,
                    enhancements: Enhancements::default(), enhancement_objects: 0,
                    headings: vec![], references: vec![], definitions: BTreeMap::new(), footnotes: vec![],
                    source_hash: Some(parser::source_hash(text)), table_slice: None, code_slice: None, list_start: None,
                });
                if newline == Some(end) || (eof && end == self.pending.len()) { self.heading_level = None; }
                self.consume(end);
                continue;
            }
            let extended = self.limit * 2;
            let oversized = self.pending.len() > extended;
            let container = oversized && ImageContainer::starts(&self.pending);
            if self.image.is_some() || (oversized && !container && fence(&self.pending).is_none()
                && !self.pending[..prefix(&self.pending, extended)].contains(['\r','\n'])) {
                let mut end = line_end(&self.pending, eof).unwrap_or(self.pending.len());
                let line = &self.pending[..end];
                let ranges = crate::embedded_images::ADDRESS.find_iter(line).filter_map(|m| {
                    let head = line[..m.start()].trim_end().trim_end_matches('<').trim_end();
                    if !(head.ends_with('(') || head.ends_with(':') || head.ends_with(['"', '\'', '='])) { return None; }
                    let keep = m.start() + m.as_str().find(',')? + 1 + 4;
                    (keep < m.end()).then_some(keep..m.end())
                }).collect::<Vec<_>>();
                for range in ranges.into_iter().rev() {
                    let state = self.image.get_or_insert_with(EmbeddedLine::default);
                    state.omitted += range.len();
                    state.hash = self.pending[range.clone()].bytes().fold(state.hash, |h, b|
                        (h ^ u32::from(b)).wrapping_mul(16777619));
                    end -= range.len();
                    self.pending.drain(range);
                }
                if let Some(state) = &self.image {
                    if !eof && line_end(&self.pending, eof).is_none() && end <= extended { break; }
                    end = prefix(&self.pending, end.min(extended));
                    let mut parsed = parser::parse_fragment(&self.pending[..end], self.revision, self.from == 0)?;
                    let mut block = parsed.pop().ok_or("内嵌图片块缺失")?;
                    block.from_byte = self.from;
                    block.to_byte = self.from + (end + state.omitted) as u64;
                    block.from_line = self.line;
                    block.to_line = self.line + parser::line_count(&self.pending[..end]);
                    block.kind = "embedded_image".into();
                    block.mode = "object".into();
                    block.semantic_complete = true;
                    block.source_hash = Some(parser::source_hash(&self.pending[..end]) ^ state.hash);
                    for h in &mut block.headings { h.byte += self.from; h.line += self.line - 1; }
                    for (key, value) in &mut block.definitions {
                        if let Some((_, to, hash)) = &mut value.embedded {
                            *to += state.omitted;
                            *hash ^= state.hash;
                        }
                        references.entry(key.clone()).or_insert_with(|| value.clone());
                    }
                    self.from += state.omitted as u64;
                    self.image = None;
                    self.consume(end);
                    blocks.push(block);
                    continue;
                }
            }
            // A delimiter may follow a header longer than the usual lookahead.
            // Wait only for these two candidate lines and only within the object read budget.
            if oversized && self.pending.len() < parser::MAX_OBJECT_BYTES - 16 * 1024
                && !self.pending[..prefix(&self.pending, self.limit)].contains(['\r', '\n'])
                && self.pending[..prefix(&self.pending, self.limit)].contains('|') {
                if let Some(first) = line_end(&self.pending, eof) {
                    let rest = &self.pending[first..];
                    if let Some(table) = LongTable::from_header(&self.pending, self.from, false) {
                        self.table = Some(table);
                        continue;
                    }
                    if !eof && line_end(rest, false).is_none()
                        && rest.trim().bytes().all(|b| b" |:-\t".contains(&b)) { break; }
                } else if !eof { break; }
            }
            let mut end = prefix(&self.pending, extended);
            if !eof || oversized {
                let candidate = &self.pending[..end];
                end = candidate.rfind(['\r', '\n']).map(|at| at + 1).unwrap_or(0);
                if end > 0 && self.pending.as_bytes()[end - 1] == b'\r' && self.pending.as_bytes().get(end) == Some(&b'\n') {
                    end = (end + 1).min(extended);
                    if self.pending.as_bytes()[end - 1] == b'\r' { end -= 1; }
                }
            }
            if !eof && !oversized && end == self.examined {
                break;
            }
            self.examined = end;
            let candidate = &self.pending[..end];
            let mut cutoff = if eof && !oversized {
                end
            } else {
                parser::stable_cutoff(candidate, self.from == 0)
            };
            let mut next_list = None;
            if cutoff == 0 && oversized {
                (cutoff, next_list) = parser::list_cutoff(candidate, self.list_start);
            }
            let mut kind = String::new();
            // 普通文本容器在物理行或 UTF-8 边界继续。需要配对的对象交给专用扫描状态。
            if cutoff == 0 && oversized {
                let start = self.pending.trim_start();
                let head = if candidate.is_empty() { &self.pending[..prefix(&self.pending, self.limit)] } else { candidate };
                kind = parser::parse_fragment(head, self.revision, self.from == 0)?
                    .first().map(|b| b.kind.clone()).unwrap_or_default();
                if matches!(kind.as_str(), "blockquote_open" | "bullet_list_open" | "ordered_list_open")
                    && let Some(table) = LongTable::from_header(&self.pending, self.from, false) {
                    self.table = Some(table);
                    continue;
                }
                let paired = matches!(kind.as_str(), "table_open" | "fence" | "html_block" | "details_open")
                    || start.starts_with("$$") || start.starts_with("\\[")
                    || self.from == 0 && (start.starts_with("---\n") || start.starts_with("---\r\n"));
                if !paired {
                    let cap = prefix(&self.pending, self.limit);
                    cutoff = parser::flow_cutoff(&self.pending[..prefix(&self.pending, extended)], cap);
                    if kind == "heading_open" && !self.pending[..cutoff].contains(['\r', '\n']) {
                        let level = start.bytes().take_while(|b| *b == b'#').count();
                        if (1..=6).contains(&level) { self.heading_level = Some(level as u8); }
                    }
                }
            }
            if cutoff > 0 {
                let mut parsed = parser::parse_fragment(&self.pending[..cutoff], self.revision, self.from == 0)?;
                // 密集的小单元格也可能产生数千个布局对象，保持同一张表并按行发布。
                if let Some(i) = parsed.iter().position(|b| b.kind == "table_open" &&
                    b.to_byte - b.from_byte > self.limit as u64 && b.to_line.saturating_sub(b.from_line) > 128) {
                    if i == 0 {
                        if let Some(table) = LongTable::from_header(&self.pending, self.from, false) {
                            self.table = Some(table);
                            continue;
                        }
                    } else {
                        cutoff = parsed[i].from_byte as usize;
                        parsed.truncate(i);
                        next_list = None;
                    }
                }
                let mut current_list = self.list_start.take();
                for mut block in parsed {
                    if block.from_byte == 0 && self.starts_mid_line {
                        block.body_rows.fixed = block.body_rows.fixed.saturating_sub(1);
                    }
                    let inherited = current_list.take();
                    if block.kind == "ordered_list_open" && inherited.is_some() {
                        block.kind = "ordered_list_slice".into();
                        block.list_start = inherited;
                    }
                    block.from_byte += self.from;
                    block.to_byte += self.from;
                    block.from_line += self.line - 1;
                    block.to_line += self.line - 1;
                    for h in &mut block.headings {
                        h.byte += self.from;
                        h.line += self.line - 1;
                    }
                    for note in &mut block.footnotes {
                        note.from_byte += self.from;
                        note.to_byte += self.from;
                    }
                    for (key, value) in &block.definitions {
                        references
                            .entry(key.clone())
                            .or_insert_with(|| value.clone());
                    }
                    blocks.push(block);
                }
                self.list_start = next_list;
                self.consume(cutoff);
                continue;
            }
            if !oversized {
                break;
            }
            if kind == "fence" && let Some(code) = LongCode::from_header(candidate, self.from) {
                self.code = Some(code);
                continue;
            }
            if matches!(kind.as_str(), "table_open" | "html_block")
                && let Some(table) = LongTable::from_header(&self.pending, self.from, kind == "html_block") {
                self.table = Some(table);
                continue;
            }
            let lower = self.pending.trim_start().chars().take(512).collect::<String>().to_ascii_lowercase();
            let front = self.from == 0
                && (candidate.starts_with("---\n") || candidate.starts_with("---\r\n"));
            self.object = Some(OpenObject {
                images: (container && kind == "html_block").then(ImageContainer::new),
                fence: if kind == "fence" {
                    fence(candidate.lines().next().unwrap_or(""))
                        .map(|(marker, length, _)| (marker, length))
                } else {
                    None
                },
                front_end: front.then_some(if candidate.starts_with("---\r\n") { "---\r\n" } else { "---\n" }),
                math_end: lower.starts_with("$$").then_some("$$").or_else(|| lower.starts_with("\\[").then_some("\\]")),
                details: lower.starts_with("<details").then(DetailsBoundary::default),
                html_end: ["table", "script", "pre", "style", "textarea"]
                    .iter()
                    .find(|tag| lower.starts_with(&format!("<{tag}")))
                    .map(|tag| format!("</{tag}>"))
                    .or_else(|| {
                        lower
                            .starts_with("<!-- toc -->")
                            .then(|| "<!-- /toc -->".into())
                    }),
                kind: if front { "front_matter".into() } else if lower.starts_with("<details") { "details_open".into() }
                    else if lower.starts_with("$$") || lower.starts_with("\\[") { "math_display".into() }
                    else { kind },
                ..OpenObject::default()
            });
        }
        self.finished = eof && self.pending.is_empty();
        if self.finished && let Some(raw) = self.object.take()
            && let Some(mut block) = raw.block {
            OpenObject::classify(&mut block, raw.images.as_ref(), true);
            blocks.push(block);
        }
        Ok(Batch {
            blocks,
            references,
            consumed_bytes: self.object.as_ref().and_then(|raw| raw.block.as_ref()).filter(|block| block.mode == "object")
                .map_or(self.from, |block| block.from_byte),
            complete: self.finished,
        })
    }
    fn advance_object(&mut self, output: &mut Vec<Block>, eof: bool) -> bool {
        let newline = line_end(&self.pending, eof);
        let length = newline.unwrap_or_else(|| {
            if eof {
                self.pending.len()
            } else if self.pending.len() > self.limit {
                prefix(&self.pending, self.limit)
            } else {
                0
            }
        });
        if length == 0 {
            return false;
        }
        let raw = self.object.as_mut().unwrap();
        let line = &self.pending[..length];
        let whole_line = !raw.continued_line && (newline.is_some() || eof);
        let mut ends = false;
        if let Some(end) = raw.front_end {
            ends = raw.block.is_some() && whole_line && line == end;
        } else if let Some(end) = raw.math_end {
            let body = if raw.block.is_none() { line.trim_start().get(2..).unwrap_or("") } else { line };
            ends = body.trim_end().ends_with(end);
        } else if let Some(details) = &mut raw.details {
            ends = details.closes(line, whole_line);
        } else {
            if let Some((marker, length)) = raw.fence {
                if whole_line {
                    if let Some((next, run, closing)) = fence(line) {
                        ends = raw.fence_opened && next == marker && run >= length && closing;
                        raw.fence_opened = true;
                    }
                }
            } else if let Some(end) = &raw.html_end {
                ends = line.to_ascii_lowercase().contains(end);
            } else if raw.kind == "html_block" && raw.block.is_some() && whole_line && line.trim().is_empty() {
                ends = true;
            } else if raw.kind != "unknown"
                && raw.block.is_some()
                && whole_line
                && raw.blank
                && !line.starts_with(char::is_whitespace)
            {
                let trimmed = line.trim();
                let list = trimmed.starts_with(['-', '+', '*', '>'])
                    || trimmed.chars().next().is_some_and(|ch| ch.is_ascii_digit());
                if !list {
                    if let Some(block) = raw.block.take() { output.push(block); }
                    self.object = None;
                    return true;
                }
            }
        }
        let block = raw.block.get_or_insert_with(|| Block {
            id: parser::new_block_id(),
            version: self.revision,
            content_version: self.revision,
            from_byte: self.from,
            to_byte: self.from,
            from_line: self.line,
            to_line: self.line,
            body_rows: parser::BodyRows::default(),
            kind: raw.kind.clone(),
            mode: "object".into(),
            layout_units: 0,
            enhancement_objects: 0,
            enhancements: Enhancements::default(),
            metrics_complete: false,
            semantic_complete: false,
            has_toc: false,
            headings: vec![],
            references: vec![],
            definitions: BTreeMap::new(),
            source_hash: None,
            footnotes: vec![],
            list_start: None,
            table_slice: None,
            code_slice: None,
        });
        block.to_byte = self.from + length as u64;
        block.to_line = self.line + parser::line_count(line);
        if raw.kind == "html_block" && whole_line && line.trim() == "<!-- toc -->" {
            block.has_toc = true;
        }
        if let Some(images) = &mut raw.images
            && !images.push(line, block.to_byte - block.from_byte) { raw.images = None; }
        let finished_object = ends || (eof && length == self.pending.len());
        OpenObject::classify(block, raw.images.as_ref(), finished_object);
        if finished_object || block.mode == "object_pages" {
            if output.last().is_some_and(|last| last.id == block.id) {
                *output.last_mut().unwrap() = block.clone();
            } else {
                output.push(block.clone());
            }
        }
        raw.blank = whole_line && line.trim().is_empty();
        raw.continued_line = newline.is_none() && !eof;
        self.consume(length);
        if finished_object {
            self.object = None;
        }
        !self.pending.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scan(source: &str, page: usize, limit: usize) -> Vec<Block> {
        let mut scanner = Scanner::new(2, 0, 1);
        scanner.limit = limit;
        let mut at = 0;
        let mut result: Vec<Block> = vec![];
        while at < source.len() {
            let mut to = (at + page).min(source.len());
            if page >= 4 {
                while !source.is_char_boundary(to) { to -= 1; }
            } else {
                while !source.is_char_boundary(to) { to += 1; }
            }
            for block in scanner
                .push(&source[at..to], to == source.len())
                .unwrap()
                .blocks
            {
                if result.last().is_some_and(|last| last.id == block.id) {
                    *result.last_mut().unwrap() = block;
                } else {
                    result.push(block);
                }
            }
            assert!(scanner.pending_bytes() <= 2 * limit + 16384);
            at = to;
        }
        assert_eq!(scanner.consumed(), source.len() as u64);
        assert_eq!(result.first().unwrap().from_byte, 0);
        assert_eq!(result.last().unwrap().to_byte, source.len() as u64);
        for pair in result.windows(2) {
            assert_eq!(pair[0].to_byte, pair[1].from_byte);
        }
        result
    }
    #[test]
    fn html_external_table_keeps_window_budget_and_row_boundaries() {
        for (header, footer) in [("<table>", "</table>"), ("<table class=grid><tbody>", "</tbody></table>")] {
            let source = format!("{header}\n{}{footer}\n\n# End\n", "<tr><td>中文</td><td>content</td></tr>\n".repeat(3000));
            let blocks = scan(&source, 4096, MAX_SEMANTIC_BYTES);
            let mut rows = 0;
            let mut count = 0;
            for block in &blocks {
                let Some(slice) = &block.table_slice else { continue; };
                assert!(slice.html);
                assert_eq!(slice.first_body_row, rows);
                let part = &source[block.from_byte as usize..block.to_byte as usize];
                assert!(part.len() <= MAX_SEMANTIC_BYTES);
                assert_eq!(part.matches("<tr>").count(), part.matches("</tr>").count());
                rows += part.matches("<tr>").count() as u64;
                count += 1;
            }
            assert_eq!(rows, 3000);
            assert!(count > 1);
            assert!(blocks.iter().any(|block| !block.headings.is_empty()));
        }
    }
    #[test]
    fn base64_stream_keeps_small_index_and_following_heading() {
        let url = format!("data:image/png;base64,{}", "Abcd".repeat(34000));
        let source = format!("标题前\r\n\r\n![图]({url}){{width=50%}}\r\n\r\n[id]: <{url}> \"title\"\r\n\r\n# 跟随🙂\r\n");
        for size in [4093, 16384] {
            let blocks = scan(&source,size,MAX_SEMANTIC_BYTES);
            assert_eq!(blocks.iter().filter(|block|block.kind == "embedded_image").count(),2);
            let def = blocks.iter().find(|b| !b.definitions.is_empty()).unwrap();
            let data = def.definitions.values().next().unwrap();
            let (start,end,_) = data.embedded.unwrap();
            assert_eq!(&source[def.from_byte as usize+start..def.from_byte as usize+end],url);
            assert_eq!(data.title,"title");
            assert!(serde_json::to_vec(&blocks).unwrap().len()<10000);
            assert_eq!(blocks.iter().flat_map(|b| &b.headings).last().unwrap().byte,source.find('#').unwrap() as u64);
        }
        let code = format!("~~~\r\n![x]({url})\r\n~~~\r\n");
        assert!(!scan(&code,16384,MAX_SEMANTIC_BYTES).iter().any(|b| b.kind == "embedded_image"));
    }
    #[test]
    fn base64_html_container_keeps_source_and_following_heading() {
        let url = format!("data:image/gif;base64,{}AA==", "R0lG".repeat(199_440));
        for eol in ["\n", "\r\n"] {
            let before = format!("# 前文{eol}{eol}");
            let html = format!("<p align=\"center\">{eol}  <img src=\"{url}\" alt=\"打拳🙂\">{eol}</p>{eol}{eol}");
            let source = format!("{before}{html}## 后续{eol}");
            for page in [4093, 16384] {
                let blocks = scan(&source, page, MAX_SEMANTIC_BYTES);
                assert!(blocks.iter().all(|b| b.semantic_complete));
                let image = blocks.iter().find(|b| b.kind == "embedded_image").unwrap();
                assert_eq!(image.mode, "object");
                assert!(!image.has_toc);
                assert_eq!(image.from_byte, before.len() as u64);
                assert_eq!(image.to_byte, (before.len() + html.len()) as u64);
                assert_eq!((image.from_line, image.to_line), (3, 7));
                assert_eq!(image.body_rows.fixed, 1);
                assert_eq!(image.source_hash, Some(parser::source_hash(&html)));
                assert!(serde_json::to_vec(&blocks).unwrap().len() < 10_000);
                let after = &blocks.last().unwrap().headings[0];
                assert_eq!((after.byte, after.line), (image.to_byte, image.to_line));
                assert_eq!(after.title, "后续");
            }
        }
    }
    #[test]
    fn base64_html_container_waits_for_block_end_past_page_budget() {
        let url = format!("data:image/png;base64,{}", "Abcd".repeat(280_000));
        let html = format!("<div>\n<img src='{url}'/>\n<img src='{url}'/>\n</div>\n");
        let mut scanner = Scanner::new(2, 0, 1);
        for part in html.as_bytes().chunks(16384) {
            let batch = scanner.push(std::str::from_utf8(part).unwrap(), false).unwrap();
            assert!(batch.blocks.is_empty());
            assert_eq!(batch.consumed_bytes, 0);
            assert!(scanner.pending_bytes() <= parser::MAX_EXTENDED_BYTES + 16384);
        }
        let batch = scanner.push("", true).unwrap();
        assert_eq!(batch.blocks.len(), 1);
        let block = &batch.blocks[0];
        assert_eq!(block.kind, "embedded_image");
        assert_eq!(block.mode, "object");
        assert!(block.semantic_complete);
        assert_eq!(block.source_hash, Some(parser::source_hash(&html)));
        assert_eq!(batch.consumed_bytes, html.len() as u64);
    }
    #[test]
    fn base64_html_container_rejects_mixed_or_unclosed_html() {
        let img = format!("<img src=\"data:image/png;base64,{}\">", "Abcd".repeat(20_000));
        for html in [
            format!("<p>\n{img}"),
            format!("<p>\n{img}\n</div>"),
            format!("<p>\n{img}\n标题</p>"),
            format!("<p>{img}</p>\n<h2>标题</h2>"),
            format!("<p>\n{img}\n</p>\n<!-- toc -->\n<!-- /toc -->"),
            format!("<p>\n{img}\n<img src='local.png'>\n</p>"),
            format!("<p>\n<img src='local.png' alt='data:image/gif;base64,{}'>\n</p>", "Abcd".repeat(20_000)),
        ] {
            let source = format!("{html}\n\n# 后续\n");
            let blocks = scan(&source, 16384, MAX_SEMANTIC_BYTES);
            assert_eq!(blocks[0].kind, "html_block");
            assert!(!blocks[0].semantic_complete);
            assert_eq!(blocks[0].has_toc, html.contains("<!-- toc -->"));
            assert_eq!(blocks.last().unwrap().headings[0].title, "后续");
        }
    }
    #[test]
    fn body_rows_skip_continuations_of_the_same_source_line() {
        for prefix in ["", "# "] {
            let source = format!("{prefix}{}\r\n\r\n后续", "正文".repeat(20_000));
            let blocks = scan(&source, 4096, MAX_SEMANTIC_BYTES);
            assert!(blocks.len() > 2);
            assert_eq!(blocks.iter().map(|b| b.body_rows.fixed).sum::<u32>(), 2);
        }
    }
    #[test]
    fn giant_fence_is_bounded_and_resumes_after_real_closing_fence() {
        let source = format!("```\r\n{}\r\n```\r\n\r\n# 后续🙂\r\n", "a".repeat(200000));
        for page in [4096, 16384] {
            let blocks = scan(&source, page, 32768);
            assert!(blocks[0].code_slice.is_some());
            assert_eq!(blocks.iter().map(|b| b.body_rows.fixed).sum::<u32>(), 2);
            assert!(blocks.iter().filter(|b| b.code_slice.is_some()).all(|b| b.mode == "semantic" && b.to_byte - b.from_byte <= 32768));
            assert_eq!(blocks.last().unwrap().headings[0].title, "后续🙂");
        }
    }
    #[test]
    fn table_pages_keep_rows_columns_and_stop_at_the_following_heading() {
        let mut source = "| ID | Value |\r\n| --- | --- |\r\n".to_string();
        for i in 0..950 {
            source.push_str(&format!("| R{i:04} | **{}** |\r\n", "文".repeat(28)));
        }
        source.push_str(&format!("| multi | {} |\r\n", "🙂".repeat(40000)));
        source.push_str("| final | 完 |\r\n");
        let end = source.len() as u64;
        source.push_str("\r\n# After\r\n");
        for page in [4096, 16384] {
            let blocks = scan(&source, page, 32768);
            let pages: Vec<_> = blocks.iter().take_while(|b| b.table_slice.is_some()).collect();
            assert!(pages.len() > 12);
            assert_eq!(pages.iter().map(|b| b.body_rows.fixed).sum::<u32>(), 953);
            assert_eq!(pages.last().unwrap().to_byte, end);
            assert!(!pages.last().unwrap().table_slice.as_ref().unwrap().continues);
            assert!(pages.iter().all(|b| b.to_byte - b.from_byte <= 32768));
            assert!(pages.iter().all(|b| b.mode == "semantic" && b.table_slice.as_ref().unwrap().preceding_bytes == b.from_byte));
            assert!(pages.iter().all(|b| b.table_slice.as_ref().unwrap().first_body_row == b.from_line.saturating_sub(3)));
            assert!(pages.iter().filter_map(|b| b.table_slice.as_ref().unwrap().column_offset).all(|col| col == 1));
            assert!(pages.iter().any(|b| b.table_slice.as_ref().unwrap().column_offset == Some(1)));
            assert_eq!(blocks.last().unwrap().headings[0].title, "After");
        }
    }
    #[test]
    fn quoted_table_and_unclosed_code_keep_their_context() {
        let source = format!("> | A | B |\n> |---|---|\n{}\n# Tail\n", "> | row | value |\n".repeat(5000));
        let blocks = scan(&source, 16384, MAX_SEMANTIC_BYTES);
        assert!(blocks.iter().take_while(|b| b.table_slice.is_some()).count() > 8);
        assert!(blocks[0].table_slice.as_ref().unwrap().nested);
        assert_eq!(blocks.last().unwrap().headings[0].title, "Tail");
        let source = format!("~~~rust\n{}", "# literal\n".repeat(12000));
        let blocks = scan(&source, 4096, MAX_SEMANTIC_BYTES);
        assert!(blocks.iter().all(|b| b.code_slice.is_some() && b.headings.is_empty()));
        assert!(!blocks.last().unwrap().code_slice.as_ref().unwrap().continues);
    }
    #[test]
    fn oversized_details_does_not_invent_headings_from_ambiguous_suffix() {
        let source = format!(
            "<details>\n<summary>x</summary>\n{}\n\n# inside\n</details>\n",
            "a".repeat(90000)
        );
        let blocks = scan(&source, 16384, 32768);
        assert_eq!(blocks.len(), 1);
        assert!(!blocks[0].metrics_complete);
        assert!(blocks[0].headings.is_empty());
    }
    #[test]
    fn crlf_utf8_and_nested_containers_do_not_depend_on_read_pages() {
        let source = "# 中文🙂\r\n\r\n> 引用\r\n>\r\n> ## 子标题\r\n\r\n- list\r\n  continuation\r\n\r\n# End\r\n";
        let expected = scan(source, 16384, 32768);
        for page in [1, 3, 17] {
            let actual = scan(source, page, 32768);
            let facts = |blocks: Vec<Block>| {
                blocks
                    .into_iter()
                    .map(|b| {
                        (
                            b.from_byte,
                            b.to_byte,
                            b.from_line,
                            b.to_line,
                            b.kind,
                            b.headings,
                        )
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(facts(actual), facts(expected.clone()));
        }
    }
}
