use super::*;
use crate::text_document::chunk_reader::DocumentSnapshot;
use crate::text_document::markdown_search::matcher::ImageScan;
use pulldown_cmark::{BrokenLink, Event, LinkType, Options, Parser, Tag};
use std::time::{Duration, Instant};

pub(super) struct Syntax<'a> {
    pub source: &'a str,
    pub lines: Vec<Range<usize>>,
    pub events: Vec<(Event<'a>, Range<usize>)>,
    pub code: Vec<bool>,
    pub html: Vec<bool>,
    pub tables: Vec<bool>,
    pub comments: Vec<bool>,
    pub body_line: usize,
    pub title: bool,
    pub missing: Vec<Range<usize>>,
    pub definitions: Vec<(String, String, Range<usize>)>,
    pub config: super::directives::Configuration,
}
impl Syntax<'_> {
    pub fn line_at(&self, byte: usize) -> usize {
        self.lines
            .partition_point(|line| line.start <= byte)
            .saturating_sub(1)
    }
    pub fn line(&self, index: usize) -> &str {
        &self.source[self.lines[index].clone()]
    }
    pub fn last_line(&self, range: &Range<usize>) -> usize {
        self.line_at(range.end.saturating_sub(1).max(range.start))
    }
    pub fn blank(&self, index: usize) -> bool {
        self.line(index)
            .trim_matches(|c: char| c.is_whitespace() || c == '>')
            .is_empty()
    }
    pub fn eol(&self) -> &'static str {
        if let Some(first) = self.lines.first()
            && self.source.as_bytes().get(first.end) == Some(&b'\r')
        {
            "\r\n"
        } else {
            "\n"
        }
    }
}

/// 只保留检查需要的文本。每张图记录一个省略点和到该点为止的累计编码长度，
/// 即使编码跨越很多读取页，也不会复制进规则解析器。
struct LintSource {
    text: String,
    omissions: Vec<(usize, u64)>,
}

impl LintSource {
    fn read(
        snapshot: &DocumentSnapshot,
        request: &Request,
        started: Instant,
    ) -> TextDocumentResult<Option<Self>> {
        const PAGE: usize = 16 * 1024;
        const CONTEXT: usize = 64;
        let mut text = String::with_capacity(snapshot.len().min(MAX_SOURCE_BYTES as u64) as usize);
        let mut omissions = Vec::new();
        let mut images = ImageScan::default();
        let mut offset = 0u64;
        while offset < snapshot.len() {
            checkpoint(request, started)?;
            // 前后各留出少量上下文，识别跨页的 src=、Markdown 链接和 data: 头。
            let base = offset.saturating_sub(CONTEXT as u64);
            let bytes = snapshot.read_range(base, PAGE)?;
            let skip = bytes.iter().take_while(|&&b| b & 0xc0 == 0x80).count();
            let bytes = &bytes[skip..];
            let base = base + skip as u64;
            let last = base + bytes.len() as u64 == snapshot.len();
            let page = match std::str::from_utf8(bytes) {
                Ok(s) => s,
                Err(e) if !last && e.error_len().is_none() => {
                    std::str::from_utf8(&bytes[..e.valid_up_to()]).expect("validated UTF-8")
                }
                Err(_) => return Err(TextDocumentError::new("lint-utf8", "检查快照不是有效 UTF-8")),
            };
            let end = if last { page.len() } else { page.floor_char_boundary(page.len() - CONTEXT) };
            let mut at = (offset - base) as usize;
            for range in images.scan(page, at, end) {
                if text.len() + range.start - at > MAX_SOURCE_BYTES {
                    return Ok(None);
                }
                text.push_str(&page[at..range.start]);
                at = range.end.min(end);
                let omitted = base + at as u64 - text.len() as u64;
                if let Some((_, total)) = omissions.last_mut().filter(|(pos, _)| *pos == text.len()) {
                    *total = omitted;
                } else {
                    omissions.push((text.len(), omitted));
                }
            }
            if text.len() + end - at > MAX_SOURCE_BYTES {
                return Ok(None);
            }
            text.push_str(&page[at..end]);
            offset = base + end as u64;
        }
        Ok(Some(Self { text, omissions }))
    }

    fn restore_positions(&self, report: &mut Report, lines: &[Range<usize>]) {
        if self.omissions.is_empty() {
            return;
        }
        let omitted = |byte: u64| {
            let n = self.omissions.partition_point(|&(at, _)| at as u64 <= byte);
            if n == 0 { 0 } else { self.omissions[n - 1].1 }
        };
        for issue in &mut report.issues {
            let before = omitted(issue.range.start);
            // Base64 全是 ASCII，不含换行，省略的字节数也正好是省略的 UTF-16 单位数。
            issue.column += before - omitted(lines[issue.line as usize - 1].start as u64);
            issue.range.start += before;
            issue.range.end += omitted(issue.range.end);
            if issue.range.end - issue.range.start > MAX_SELECTION_BYTES as u64 {
                issue.range.end = issue.range.start;
            }
            if let Some(fix) = &mut issue.fix {
                let start_omitted = omitted(fix.range.start);
                let end_omitted = omitted(fix.range.end);
                // 若修复区间跨越被省略的 Base64 数据，放弃自动修复以免破坏图片。
                if start_omitted != end_omitted {
                    issue.fix = None;
                } else {
                    fix.range.start += start_omitted;
                    fix.range.end += end_omitted;
                }
            }
        }
    }
}

pub(in crate::text_document) fn scan(
    snapshot: &DocumentSnapshot,
    report: Report,
    request: &Request,
) -> TextDocumentResult<Report> {
    let started = Instant::now();
    let Some(input) = LintSource::read(snapshot, request, started)? else {
        return Ok(report.skip(SkipReason::SourceBudget));
    };
    let source = input.text.as_str();
    let mut lines = Vec::new();
    let mut start = 0;
    let mut at = 0;
    let raw = source.as_bytes();
    while at < raw.len() {
        if raw[at] == b'\r' || raw[at] == b'\n' {
            lines.push(start..at);
            if lines.len() >= MAX_LINES {
                return Ok(report.skip(SkipReason::LineBudget));
            }
            if raw[at] == b'\r' && raw.get(at + 1) == Some(&b'\n') {
                at += 1;
            }
            start = at + 1;
        }
        at += 1;
    }
    lines.push(start..source.len());
    let first = source[lines[0].clone()].trim_start_matches('\u{feff}');
    let mut body_line = 0;
    let mut title = false;
    if matches!(first, "---" | "+++") {
        if let Some(end) = (1..lines.len()).find(|index| {
            let line = source[lines[*index].clone()].trim_end();
            line == first || (first == "---" && line == "...")
        }) {
            title = lines[1..end].iter().any(|range| {
                let line = source[range.clone()].trim_start();
                line.strip_prefix("title")
                    .is_some_and(|rest| rest.trim_start().starts_with([':', '=']))
            });
            body_line = end + 1;
        }
    }
    let body_start = lines
        .get(body_line)
        .map_or(source.len(), |range| range.start);
    let body_start = if body_start == 0 && source.starts_with('\u{feff}') {
        3
    } else {
        body_start
    };
    let mut missing = Vec::new();
    let mut missing_overflow = false;
    let callback = |link: BrokenLink<'_>| {
        if matches!(link.link_type, LinkType::Reference | LinkType::Collapsed)
            && !link.reference.eq_ignore_ascii_case("x")
        {
            if missing.len() < MAX_EVENTS {
                missing.push(link.span.start + body_start..link.span.end + body_start);
            } else {
                missing_overflow = true;
            }
        }
        None
    };
    // 与原版 lint 的 GFM 语法相同范围；Nomo 的公式、Details 编辑模型不参与检查。
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_MATH;
    let parser =
        Parser::new_with_broken_link_callback(&source[body_start..], options, Some(callback));
    let definitions = parser
        .reference_definitions()
        .iter()
        .map(|(label, def)| {
            (
                label.to_owned(),
                def.dest.to_string(),
                def.span.start + body_start..def.span.end + body_start,
            )
        })
        .collect();
    let mut events = Vec::new();
    for (event, range) in parser.into_offset_iter() {
        checkpoint(request, started)?;
        if events.len() == MAX_EVENTS {
            return Ok(report.skip(SkipReason::SyntaxBudget));
        }
        events.push((event, range.start + body_start..range.end + body_start));
    }
    if missing_overflow {
        return Ok(report.skip(SkipReason::SyntaxBudget));
    }
    let mut syntax = Syntax {
        source,
        code: vec![false; lines.len()],
        html: vec![false; lines.len()],
        tables: vec![false; lines.len()],
        comments: vec![false; lines.len()],
        lines,
        events,
        body_line,
        title,
        missing,
        definitions,
        config: super::directives::Configuration::default(),
    };
    for (event, range) in &syntax.events {
        let first = syntax.line_at(range.start);
        let last = syntax.last_line(range);
        match event {
            Event::Start(Tag::CodeBlock(_)) => syntax.code[first..=last].fill(true),
            Event::Start(Tag::HtmlBlock) => syntax.html[first..=last].fill(true),
            Event::Start(Tag::Table(_)) => syntax.tables[first..=last].fill(true),
            Event::Html(text) if text.trim_start().starts_with("<!--") => {
                syntax.comments[first..=last].fill(true)
            }
            _ => {}
        }
    }
    syntax.config = super::directives::read(
        &syntax,
        report.rule_set,
        report.disabled_mask,
        request,
        started,
    )?;
    let mut sink = Sink::new(source, &syntax.lines, &syntax.config.lines, report);
    rules::check(&syntax, &mut sink, request, started)?;
    checkpoint(request, started)?;
    let mut report = sink.finish();
    input.restore_positions(&mut report, &syntax.lines);
    Ok(report)
}

pub(super) fn checkpoint(request: &Request, started: Instant) -> TextDocumentResult<()> {
    request.check()?;
    if started.elapsed() > Duration::from_secs(3) {
        return Err(TextDocumentError::new(
            "lint-timeout",
            "格式检查超过 3 秒，已停止；可以手动重查",
        ));
    }
    Ok(())
}
