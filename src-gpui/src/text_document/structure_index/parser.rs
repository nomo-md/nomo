//! Rust 权威结构解析：内核只处理有界片段，Nomo 容器和标题语义保留原文坐标。
#[path = "syntax.rs"]
pub(crate) mod syntax;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::nomo_mark::html_table::{HtmlFragment, HtmlTable, InlineAtom, raw_block};

pub const SYNTAX_VERSION: &str = "nomo-markdown-v4";
pub const MAX_SEMANTIC_BYTES: usize = 32 * 1024;
pub const MAX_EXTENDED_BYTES: usize = 2 * MAX_SEMANTIC_BYTES;
/// 最大单次原生窗口读取量。不可分割对象超过此值按页展示。
pub const MAX_OBJECT_BYTES: usize = 1024 * 1024;
pub(crate) fn object_budget(kind: &str) -> usize {
    // 图表与公式只产生一个增强对象，其源码预算沿用实际渲染器。
    if matches!(kind, "fence" | "math_display") { crate::embeds::MAX_SPEC_BYTES } else { MAX_OBJECT_BYTES }
}
pub(crate) fn continued_heading_level(kind: &str) -> Option<u8> {
    let level = kind.strip_prefix("heading_continuation_")?.parse().ok()?;
    (1..=6).contains(&level).then_some(level)
}
static NEXT_BLOCK: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Enhancements {
    pub inline_code: usize,
    pub inline_math: usize,
    pub images: usize,
    pub code_blocks: usize,
    pub diagrams: usize,
    pub block_math: usize,
    pub html_details: usize,
}
impl Enhancements {
    pub fn total(&self) -> usize {
        self.inline_code
            + self.inline_math
            + self.images
            + self.code_blocks
            + self.diagrams
            + self.block_math
            + self.html_details
    }
    pub fn add(&mut self, other: &Self) {
        self.inline_code += other.inline_code;
        self.inline_math += other.inline_math;
        self.images += other.images;
        self.code_blocks += other.code_blocks;
        self.diagrams += other.diagrams;
        self.block_math += other.block_math;
        self.html_details += other.html_details;
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Reference {
    /// 相对定义块的字节范围及内容摘要，避免在索引与查询页中复制整段图片。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded: Option<(usize, usize, u32)>,
    pub href: String,
    pub title: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Heading {
    pub level: u8,
    pub text: String,
    pub title: String,
    pub byte: u64,
    pub line: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Footnote {
    pub label: String,
    pub from_byte: u64,
    pub to_byte: u64,
    pub definition: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub struct CodeSlice {
    pub preceding_bytes: u64,
    pub line_offset: u64,
    pub marker: u8,
    pub marker_count: usize,
    pub language: String,
    pub body_start: usize,
    pub body_end: usize,
    pub starts_mid_line: bool,
    pub continues: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub struct TableSlice {
    #[serde(default)]
    pub html: bool,
    #[serde(default)]
    pub nested: bool,
    /// Relative offsets survive moving an entire table during snapshot reuse.
    pub preceding_bytes: u64,
    pub header_bytes: usize,
    pub first_body_row: u64,
    pub continues: bool,
    pub header_hash: u32,
    /// Column containing the start of a continued physical row.
    #[serde(default)]
    pub column_offset: Option<usize>,
    #[serde(default)]
    pub sample_hash: u32,
}

/// 仅记录块自身的正文行数，复用后续块时无需重写行号。精细排版合并普通软换行。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BodyRows {
    pub fixed: u32,
    pub soft: u32,
}

impl Default for BodyRows {
    fn default() -> Self { Self { fixed: 1, soft: 0 } }
}

impl BodyRows {
    fn single(&self) -> bool { *self == Self::default() }
}

/// 视口只读分组要用的字段。大标题、引用和增强项不进入临时分页。
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BlockSummary {
    pub id: String,
    pub from_byte: u64,
    pub to_byte: u64,
    pub from_line: u64,
    pub to_line: u64,
    #[serde(default)]
    pub body_rows: BodyRows,
    /// 大对象内按字节切出的页只能估算高度，实际行号在挂载时按需补齐。
    #[serde(skip)]
    pub estimated_lines: Option<u64>,
    pub mode: String,
    pub kind: String,
    pub semantic_complete: bool,
    #[serde(default)] pub table_slice: Option<TableSlice>,
    #[serde(default)] pub code_slice: Option<CodeSlice>,
    #[serde(default)] pub list_start: Option<u64>,
    pub layout_units: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Block {
    pub id: String,
    pub version: u64,
    pub content_version: u64,
    pub from_byte: u64,
    pub to_byte: u64,
    pub from_line: u64,
    pub to_line: u64,
    #[serde(default, skip_serializing_if = "BodyRows::single")]
    pub body_rows: BodyRows,
    pub kind: String,
    pub mode: String,
    pub layout_units: usize,
    pub enhancement_objects: usize,
    // 临时索引可省略全零计数和空集合。查询恢复 Block 后仍序列化完整字段。
    #[serde(default)]
    pub enhancements: Enhancements,
    pub metrics_complete: bool,
    pub semantic_complete: bool,
    /// HTML 中独占一行的目录起始标记。普通 HTML 不参与每次编辑后的目录读取。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_toc: bool,
    #[serde(default)]
    pub headings: Vec<Heading>,
    #[serde(default)]
    pub references: Vec<String>,
    #[serde(default)]
    pub definitions: BTreeMap<String, Reference>,
    pub source_hash: Option<u32>,
    #[serde(default)]
    pub footnotes: Vec<Footnote>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_slice: Option<TableSlice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_start: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_slice: Option<CodeSlice>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Batch {
    pub blocks: Vec<Block>,
    pub references: BTreeMap<String, Reference>,
    pub consumed_bytes: u64,
    pub complete: bool,
}

pub fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH
        | Options::ENABLE_OLD_FOOTNOTES
}
pub fn normalize_label(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .to_uppercase()
}
pub fn new_block_id() -> String {
    format!(
        "native-block-{}",
        NEXT_BLOCK.fetch_add(1, Ordering::Relaxed)
    )
}
pub fn line_count(source: &str) -> u64 {
    let mut previous = 0;
    source
        .bytes()
        .filter(|ch| {
            let newline = *ch == b'\r' || (*ch == b'\n' && previous != b'\r');
            previous = *ch;
            newline
        })
        .count() as u64
}
fn line_start(source: &str, at: usize) -> usize {
    source[..at].rfind(['\r', '\n']).map(|i| i + 1).unwrap_or(0)
}
pub(super) fn source_hash(source: &str) -> u32 {
    source.encode_utf16().fold(2166136261, |hash, ch| {
        (hash ^ ch as u32).wrapping_mul(16777619)
    })
}

#[derive(Clone, Debug)]
struct Span {
    from: usize,
    to: usize,
    kind: String,
    body: Option<Range<usize>>,
}
fn kind(tag: &Tag<'_>) -> &'static str {
    match tag {
        Tag::Paragraph => "paragraph_open",
        Tag::Heading { .. } => "heading_open",
        Tag::BlockQuote(_) => "blockquote_open",
        Tag::List(None) => "bullet_list_open",
        Tag::List(Some(_)) => "ordered_list_open",
        Tag::CodeBlock(CodeBlockKind::Fenced(_)) => "fence",
        Tag::CodeBlock(_) => "code_block",
        Tag::HtmlBlock => "html_block",
        Tag::Table(_) => "table_open",
        Tag::FootnoteDefinition(_) => "footnote_def_open",
        _ => "fragment",
    }
}

/// 把内核顶层块合并为 Nomo 容器。只在内核确认不是代码的位置识别扩展。
fn spans(source: &str, document_start: bool) -> Vec<Span> {
    if document_start {
        if let Some(end) = syntax::front_matter_end(source) {
            let mut result = vec![Span {
                from: 0,
                to: end,
                kind: "front_matter".into(),
                body: None,
            }];
            result.extend(spans(&source[end..], false).into_iter().map(|mut span| {
                span.from += end;
                span.to += end;
                if let Some(body) = &mut span.body {
                    body.start += end;
                    body.end += end;
                }
                span
            }));
            return result;
        }
    }
    let mut depth = 0usize;
    let mut roots = vec![];
    let projected = syntax::project_comment_paragraphs(source, options());
    let math = syntax::project_math(&projected, options());
    for (event, range) in Parser::new_ext(math.as_ref(), options()).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                if depth == 0 {
                    roots.push((line_start(source, range.start), kind(&tag).to_string()));
                }
                depth += 1;
            }
            Event::End(_) => depth = depth.saturating_sub(1),
            Event::Rule if depth == 0 => roots.push((range.start, "hr".into())),
            _ => {}
        }
    }
    if roots.is_empty() && !source.is_empty() {
        roots.push((0, "fragment".into()));
    }
    let mut result: Vec<Span> = vec![];
    let mut skip_until = 0;
    for (index, (from, original_kind)) in roots.iter().enumerate() {
        if *from < skip_until {
            continue;
        }
        let tail = &source[*from..];
        let indent = tail.len() - tail.trim_start_matches(' ').len();
        let at = from + indent;
        let mut end = roots
            .get(index + 1)
            .map(|(from, _)| *from)
            .unwrap_or(source.len());
        let mut span = Span {
            from: *from,
            to: end,
            kind: original_kind.clone(),
            body: None,
        };
        if indent <= 3 && original_kind == "html_block" {
            if let Some(details) = syntax::details(source, at) {
                let line_end = syntax::line_end(source, details.end);
                if source[details.end..line_end].trim().is_empty() {
                    end = roots
                        .iter()
                        .find(|(start, _)| *start >= line_end)
                        .map(|(start, _)| *start)
                        .unwrap_or(source.len());
                    span.kind = "details_open".into();
                    span.to = end;
                    span.body = Some(details.body_from..details.body_to);
                    skip_until = end;
                }
            } else if let Some(body_from) = syntax::details_body_start(source, at) {
                // EOF is also a valid provisional end while the closing tag is being typed.
                span.kind = "details_open".into();
                span.to = source.len();
                span.body = Some(body_from..source.len());
                skip_until = source.len();
            } else if source[at..syntax::line_end(source, at)].trim() == "<!-- toc -->" {
                let mut cursor = syntax::line_end(source, at);
                let mut fence = None;
                while cursor < source.len() {
                    let next = syntax::line_end(source, cursor);
                    let line = source[cursor..next].trim();
                    if let Some((marker, length)) = fence {
                        let run = line.bytes().take_while(|ch| *ch == marker).count();
                        if run >= length && line[run..].trim().is_empty() {
                            fence = None;
                        }
                    } else if line.starts_with("```") || line.starts_with("~~~") {
                        let marker = line.as_bytes()[0];
                        fence = Some((marker, line.bytes().take_while(|ch| *ch == marker).count()));
                    } else if line == "<!-- /toc -->" {
                        end = roots
                            .iter()
                            .find(|(start, _)| *start >= next)
                            .map(|(start, _)| *start)
                            .unwrap_or(source.len());
                        span.kind = "toc_block".into();
                        span.to = end;
                        skip_until = end;
                        break;
                    }
                    cursor = next;
                }
            }
        }
        if original_kind == "blockquote_open" {
            let line = tail.lines().next().unwrap_or("").trim_start();
            let marker = line.strip_prefix('>').unwrap_or("").trim_start();
            if [
                "[!NOTE]",
                "[!TIP]",
                "[!IMPORTANT]",
                "[!WARNING]",
                "[!CAUTION]",
            ]
            .iter()
            .any(|prefix| marker.starts_with(prefix))
            {
                span.kind = "callout_open".into();
            }
        }
        if original_kind == "paragraph_open" && (tail.trim_start().starts_with("$$") || tail.trim_start().starts_with(r"\[")) {
            let math = syntax::project_math(&source[*from..end], options());
            let events: Vec<_> = Parser::new_ext(math.as_ref(), options()).collect();
            if events
                .iter()
                .any(|event| matches!(event, Event::DisplayMath(_)))
                && !events
                    .iter()
                    .any(|event| matches!(event, Event::Text(text) if !text.trim().is_empty()))
            {
                span.kind = "math_display".into();
            }
        }
        result.push(span);
    }
    if let Some(first) = result.first_mut() {
        first.from = 0;
    }
    result
}

fn prepare_scripts(source: &str) -> String {
    // 代码内部的定界符没有格式语义；在原文上处理脚本，防止解码后的转义符再次生效。
    let math = syntax::project_math(source, options());
    let protected: Vec<_> = Parser::new_ext(math.as_ref(), options())
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            Event::Code(_) | Event::InlineMath(_) | Event::DisplayMath(_) => Some(range),
            Event::InlineHtml(_) => {
                syntax::html_code(source, range.start).map(|(end, _)| range.start..end)
            }
            _ => None,
        })
        .collect();
    let mut result = String::new();
    let mut at = 0;
    let bytes = source.as_bytes();
    while at < source.len() {
        if let Some(range) = protected.iter().find(|range| range.start == at) {
            result.push_str(&source[range.clone()]);
            at = range.end;
            continue;
        }
        if bytes[at] == b'\\' && at + 1 < source.len() {
            let end = at + 1 + source[at + 1..].chars().next().unwrap().len_utf8();
            result.push_str(&source[at..end]);
            at = end;
            continue;
        }
        let marker = bytes[at];
        if matches!(marker, b'^' | b'~')
            && bytes.get(at + 1) != Some(&marker)
            && (at == 0 || bytes[at - 1] != marker)
        {
            let mut end = at + 1;
            while end < source.len() {
                if let Some(range) = protected.iter().find(|range| range.start == end) {
                    end = range.end;
                    continue;
                }
                let ch = source[end..].chars().next().unwrap();
                if ch == '\\' && end + 1 < source.len() && !matches!(bytes[end + 1], b'\r' | b'\n')
                {
                    end += 1 + source[end + 1..].chars().next().unwrap().len_utf8();
                    continue;
                }
                if ch.is_whitespace() || bytes[end] == marker {
                    break;
                }
                end += ch.len_utf8();
            }
            if end > at + 1
                && bytes.get(end) == Some(&marker)
                && bytes.get(end + 1) != Some(&marker)
            {
                result.push_str(
                    &source[at + 1..end]
                        .replace("\\ ", " ")
                        .replace("\\\t", "\t"),
                );
                at = end + 1;
                continue;
            }
        }
        let ch = source[at..].chars().next().unwrap();
        result.push(ch);
        at += ch.len_utf8();
    }
    result
}

/// 标题文本独立于 slug。公式保留现有标题展示中的 $，code 的内容禁止二次解释。
pub fn heading_title(source: &str) -> String {
    // 标题内容只解释行内语法；前缀防止编号、引用符号或 HTML 被重新识别成块。
    let prepared = prepare_scripts(&format!("x {source}"));
    let source = prepared.as_str();
    let mut text = String::new();
    let mut skip = 0usize;
    let mut image_end = None;
    let math = syntax::project_math(source, options());
    for (event, range) in Parser::new_ext(math.as_ref(), options()).into_offset_iter() {
        let event = math.restore(event);
        if range.start < skip {
            continue;
        }
        match event {
            Event::Text(value) => {
                let mut value = value.to_string();
                if range.start == 0 {
                    value.drain(..value.len().min(2));
                }
                if let Some(end) = image_end.take() {
                    if source[end..].starts_with('{') {
                        if let Some(close) = source[end..].find('}') {
                            if !source[end + 1..end + close].trim().is_empty() {
                                skip = end + close + 1;
                                if range.end <= skip {
                                    continue;
                                }
                                value = source[skip..range.end].to_string();
                            }
                        }
                    }
                }
                text.push_str(&value);
            }
            Event::Code(value) | Event::InlineMath(value) => {
                let value = if matches!(source.as_bytes().get(range.start), Some(b'$')) {
                    source[range.clone()].to_string()
                } else {
                    value.to_string()
                };
                text.push_str(&value);
            }
            Event::End(TagEnd::Image) => {
                image_end = Some(range.end);
            }
            Event::InlineHtml(_) => {
                if let Some((end, literal)) = syntax::html_code(source, range.start) {
                    skip = end;
                    text.push_str(&literal);
                } else if let Some(tag) = syntax::html_tag(source, range.start) {
                    if tag.name == "br" {
                        text.push(' ');
                    }
                    if tag.name == "img" {
                        if let Some(alt) = tag.attrs.get("alt") {
                            text.push_str(alt);
                        }
                    }
                }
            }
            Event::SoftBreak | Event::HardBreak => text.push(' '),
            Event::FootnoteReference(label) => {
                text.push_str("[^");
                text.push_str(&label);
                text.push(']');
            }
            _ => {}
        }
    }
    text.replace(['\r', '\n'], " ").trim().to_owned()
}

fn raw_heading(source: &str, range: Range<usize>, level: u8) -> String {
    let mut lines = source[range]
        .trim_end_matches(['\r', '\n'])
        .lines()
        .collect::<Vec<_>>();
    if lines.is_empty() {
        return String::new();
    }
    let first = lines[0].trim_start();
    if first.starts_with(&"#".repeat(level as usize)) {
        let title = first[level as usize..].trim();
        let trimmed = title.trim_end_matches('#');
        if trimmed.len() < title.len() && (trimmed.is_empty() || trimmed.ends_with([' ', '\t'])) {
            return trimmed.trim().into();
        }
        return title.into();
    }
    if lines.len() > 1 {
        lines.pop();
    }
    lines.join("\n").trim().into()
}

/// 与编辑投影的 blank_paragraphs 一致。块间第一空行分段，之后每两行才是一个空段。
/// 文档末尾的输入位置由最后一个窗口的实际布局提供，不计入后续窗口的起始行。
fn blank_rows(gap: &str, leading: bool) -> u32 {
    let mut lines = gap.lines().enumerate().peekable();
    let mut rows = 0;
    while let Some((i, text)) = lines.next() {
        if !text.is_empty() || (i % 2 == usize::from(!leading) && lines.peek().is_some()) {
            rows += 1;
        }
    }
    rows
}

fn trailing_blanks(part: &str) -> u32 {
    let end = part.trim_end_matches([' ', '\t', '\r', '\n']).len();
    if end == 0 { return 0; }
    let tail = &part[end..];
    let Some((_, gap)) = tail.split_once('\n') else { return 0; };
    blank_rows(gap, false)
}

fn metadata(source: &str, span: &Span, revision: u64, depth: usize) -> Block {
    let part = &source[span.from..span.to];
    let leading = part.len() - part.trim_start_matches([' ', '\t', '\r', '\n']).len();
    let mut block = Block {
        id: new_block_id(),
        version: revision,
        content_version: revision,
        from_byte: span.from as u64,
        to_byte: span.to as u64,
        from_line: line_count(&source[..span.from]) + 1,
        to_line: line_count(&source[..span.to]) + 1,
        body_rows: BodyRows {
            fixed: 1 + if depth == 0 {
                blank_rows(&part[..line_start(part, leading)], true) + trailing_blanks(part)
            } else { 0 },
            soft: 0,
        },
        kind: span.kind.clone(),
        mode: "semantic".into(),
        layout_units: 0,
        enhancement_objects: 0,
        enhancements: Enhancements::default(),
        metrics_complete: true,
        semantic_complete: true,
        has_toc: span.kind == "html_block"
            && part.split(['\r', '\n']).any(|line| line.trim() == "<!-- toc -->"),
        headings: vec![],
        references: vec![],
        definitions: BTreeMap::new(),
        source_hash: Some(source_hash(part)),
        footnotes: vec![],
        list_start: None,
        table_slice: None,
        code_slice: None,
    };
    if span.kind == "toc_block" {
        block.body_rows.fixed += Parser::new(part).filter(|e| matches!(e, Event::Start(Tag::Link { .. }))).count() as u32;
        return block;
    }
    if span.kind == "front_matter" {
        return block;
    }
    if let Some(body) = &span.body {
        block.enhancements.html_details = 1;
        let open = syntax::html_tag(part, leading).is_some_and(|tag| tag.attrs.contains_key("open"));
        if depth < 100 {
            for child in parse_inner(&source[body.clone()], revision, false, depth + 1) {
                // 折叠时只显示摘要，标题和引用仍要继续索引。
                if open {
                    block.body_rows.fixed += child.body_rows.fixed;
                    block.body_rows.soft += child.body_rows.soft;
                }
                block.layout_units += child.layout_units;
                block.enhancements.add(&child.enhancements);
                block.metrics_complete &= child.metrics_complete;
                block.semantic_complete &= child.semantic_complete;
                block
                    .headings
                    .extend(child.headings.into_iter().map(|mut h| {
                        h.byte += body.start as u64;
                        h.line += line_count(&source[..body.start]);
                        h
                    }));
                block
                    .footnotes
                    .extend(child.footnotes.into_iter().map(|mut note| {
                        note.from_byte += body.start as u64;
                        note.to_byte += body.start as u64;
                        note
                    }));
                block.references.extend(child.references);
                for (key, value) in child.definitions {
                    block.definitions.entry(key).or_insert(value);
                }
            }
        } else {
            block.metrics_complete = false;
            block.semantic_complete = false;
        }
        block.enhancement_objects = block.enhancements.total();
        return block;
    }
    let projected = syntax::project_comment_paragraphs(part, options());
    let math = syntax::project_math(&projected, options());
    let parser = Parser::new_ext(math.as_ref(), options());
    for (label, definition) in parser.reference_definitions().iter() {
        let embedded = if crate::embedded_images::is_data(&definition.dest) {
            part.get(definition.span.clone()).and_then(|raw| raw.find(definition.dest.as_ref()))
                .map(|at| {
                    let start = at + definition.span.start;
                    (start, start + definition.dest.len(), source_hash(&definition.dest))
                })
        } else { None };
        block.definitions.insert(
            normalize_label(label),
            Reference {
                embedded,
                href: if embedded.is_some() { String::new() } else { definition.dest.to_string() },
                title: definition.title.as_deref().unwrap_or("").into(),
            },
        );
    }
    let mut text_ranges = vec![];
    let mut skip_until = 0;
    let mut last_row = None;
    let mut previous_item = None;
    let mut quotes = crate::nomo_mark::parse::QuoteGaps::default();
    for (event, range) in parser.into_offset_iter() {
        let event = syntax::restore_inline_comment(part, math.restore(event), &range);
        quotes.observe(part, &event, &range, |_| block.body_rows.fixed += 1);
        if range.start < skip_until {
            continue;
        }
        if let Some(start) = previous_item.take() && matches!(event, Event::Start(Tag::Item))
            && let Some(item) = part.get(start..line_start(part, range.start)) {
            block.body_rows.fixed += trailing_blanks(item);
        }
        // 紧列表没有 Paragraph 事件，松列表的 Item 与首段又可能在同一行。
        // 按行首去重，同时避开表格单元格、围栏正文和行内格式标记。
        match &event {
            Event::SoftBreak => block.body_rows.soft += 1,
            Event::HardBreak => block.body_rows.fixed += 1,
            Event::End(TagEnd::Item) => previous_item = Some(range.start),
            Event::Start(Tag::Heading { .. } | Tag::Paragraph | Tag::Item | Tag::CodeBlock(_)
                | Tag::TableHead | Tag::TableRow | Tag::FootnoteDefinition(_) | Tag::BlockQuote(Some(_)))
            | Event::Rule | Event::DisplayMath(_) | Event::Start(Tag::HtmlBlock) => {
                if let Some(previous) = last_row.replace(range.start)
                    && part.get(previous..range.start).is_some_and(|gap| gap.contains(['\r', '\n'])) {
                    block.body_rows.fixed += 1;
                }
            }
            _ => {}
        }
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                let byte = line_start(part, range.start);
                let text = raw_heading(part, range, level as u8);
                let title = heading_title(&text);
                block.headings.push(Heading {
                    level: level as u8,
                    text,
                    title,
                    byte: (span.from + byte) as u64,
                    line: block.from_line + line_count(&part[..byte]),
                });
                block.layout_units += 1;
            }
            Event::Start(Tag::Paragraph | Tag::TableCell) => block.layout_units += 1,
            Event::Start(Tag::CodeBlock(code)) => {
                block.layout_units += 1;
                if matches!(code, CodeBlockKind::Fenced(ref language) if language.split_whitespace().next().unwrap_or("").eq_ignore_ascii_case("mermaid"))
                {
                    block.enhancements.diagrams += 1;
                } else {
                    block.enhancements.code_blocks += 1;
                }
            }
            Event::Start(Tag::Image { link_type, id, .. }) => {
                block.enhancements.images += 1;
                if !matches!(
                    link_type,
                    pulldown_cmark::LinkType::Inline
                        | pulldown_cmark::LinkType::Autolink
                        | pulldown_cmark::LinkType::Email
                ) {
                    block.references.push(normalize_label(&id));
                }
            }
            Event::Start(Tag::Link { link_type, id, .. }) => {
                if !matches!(
                    link_type,
                    pulldown_cmark::LinkType::Inline
                        | pulldown_cmark::LinkType::Autolink
                        | pulldown_cmark::LinkType::Email
                ) {
                    block.references.push(normalize_label(&id));
                }
            }
            Event::Start(Tag::FootnoteDefinition(label)) => block.footnotes.push(Footnote {
                label: label.to_string(),
                from_byte: (span.from + range.start) as u64,
                to_byte: (span.from + range.end) as u64,
                definition: true,
            }),
            Event::FootnoteReference(label) => block.footnotes.push(Footnote {
                label: label.to_string(),
                from_byte: (span.from + range.start) as u64,
                to_byte: (span.from + range.end) as u64,
                definition: false,
            }),
            Event::Code(_) => block.enhancements.inline_code += 1,
            Event::InlineMath(_) => block.enhancements.inline_math += 1,
            Event::DisplayMath(_) => {
                block.enhancements.block_math += 1;
                if span.kind != "math_display" {
                    block.layout_units += 1;
                }
            }
            Event::Start(Tag::HtmlBlock) => {
                block.enhancements.html_details += 1;
                block.metrics_complete = false;
                // HTML 的多个段落可能共用一行源码。沿用编辑器的块划分，避免按标签的换行计数。
                let html = &part[range.clone()];
                if raw_block(html) { continue; }
                if let Some(table) = HtmlTable::parse(part, range.clone()) {
                    block.body_rows.fixed += table.rows.saturating_sub(1) as u32;
                } else if let Some(fragments) = HtmlFragment::parse_all(part, range) {
                    let mut rows = 0;
                    for fragment in fragments {
                        rows += fragment.cells.len() + fragment.tables.iter().map(|t| t.rows).sum::<usize>();
                        rows += fragment.cells.iter().flat_map(|c| &c.runs)
                            .filter(|run| run.atom.is_none() && run.text == "\n" && part[run.source.clone()] != *"\n").count();
                        let Some(level) = fragment.heading_level else { continue; };
                        let cell = &fragment.cells[0];
                        let title: String = cell.runs.iter().map(|run| match &run.atom {
                            Some(InlineAtom::Image { alt, .. }) => alt.as_str(),
                            Some(InlineAtom::Comment(_)) => "",
                            _ => run.text.as_str(),
                        }).collect();
                        let byte = fragment.source.start;
                        block.headings.push(Heading {
                            level,
                            text: part[cell.content.clone()].to_owned(),
                            title: title.replace(['\r', '\n'], " ").trim().to_owned(),
                            byte: (span.from + byte) as u64,
                            line: block.from_line + line_count(&part[..byte]),
                        });
                        block.layout_units += 1;
                    }
                    block.body_rows.fixed += rows.saturating_sub(1) as u32;
                }
            }
            Event::InlineHtml(_) => {
                if let Some((end, _)) = syntax::html_code(part, range.start) {
                    skip_until = end;
                    block.enhancements.inline_code += 1;
                } else if syntax::html_tag(part, range.start).is_some_and(|tag| tag.name == "img") {
                    block.enhancements.images += 1;
                }
            }
            Event::Text(_) => {
                if let Some(previous) = text_ranges
                    .last_mut()
                    .filter(|previous: &&mut Range<usize>| previous.end == range.start)
                {
                    previous.end = range.end;
                } else {
                    text_ranges.push(range);
                }
            }
            _ => {}
        }
    }
    // 未解析成功的候选也要登记，才能在后方定义新增时使当前块失效。
    for range in text_ranges {
        let text = &part[range.clone()];
        let mut at = 0;
        while let Some(open) = text[at..].find('[') {
            let open = at + open;
            let Some(close) = text[open + 1..].find(']') else {
                break;
            };
            let close = open + 1 + close;
            let label = &text[open + 1..close];
            if let Some(label) = label
                .strip_prefix('^')
                .filter(|label| !label.is_empty() && !label.chars().any(char::is_whitespace))
            {
                block.footnotes.push(Footnote {
                    label: label.to_string(),
                    from_byte: (span.from + range.start + open) as u64,
                    to_byte: (span.from + range.start + close + 1) as u64,
                    definition: false,
                });
            } else if !label.is_empty() {
                block.references.push(normalize_label(label));
            }
            at = close + 1;
        }
    }
    block.references = block
        .references
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    block.enhancement_objects = block.enhancements.total();
    block
}

pub(super) fn table_metadata(source: &str, revision: u64) -> Block {
    metadata(source, &Span { from: 0, to: source.len(), kind: "table_open".into(), body: None }, revision, 0)
}

fn parse_inner(source: &str, revision: u64, document_start: bool, depth: usize) -> Vec<Block> {
    spans(source, document_start)
        .iter()
        .map(|span| metadata(source, span, revision, depth))
        .collect()
}
pub fn parse_fragment(
    source: &str,
    revision: u64,
    document_start: bool,
) -> Result<Vec<Block>, String> {
    if source.len() > MAX_EXTENDED_BYTES {
        return Err("结构语义片段超过 64 KiB".into());
    }
    Ok(parse_inner(source, revision, document_start, 0))
}

/// 尚未完整的 Nomo 容器禁止在最后一个普通 CommonMark 块之前提前提交。
pub fn stable_cutoff(source: &str, document_start: bool) -> usize {
    if document_start
        && (source.starts_with("---\n") || source.starts_with("---\r\n"))
        && syntax::front_matter_end(source).is_none()
    {
        return 0;
    }
    let spans = spans(source, document_start);
    let mut cut = spans.last().map(|span| span.from).unwrap_or(0);
    for span in &spans {
        let tail = source[span.from..].trim_start();
        let start = source.len() - tail.len();
        if span.kind == "html_block"
            && ((tail.to_ascii_lowercase().starts_with("<details")
                && syntax::details(source, start).is_none())
                || tail
                    .lines()
                    .next()
                    .is_some_and(|line| line.trim() == "<!-- toc -->"))
        {
            cut = cut.min(span.from);
        }
    }
    cut
}

/// 在有界前瞻中尽量保留完整行内结构，避免正文一行很长时切开链接、强调或行内公式。
pub(super) fn flow_cutoff(source: &str, target: usize) -> usize {
    let mut end = source[..target].rfind(['\n', '\r']).map_or(target, |at| at + 1);
    if source.as_bytes().get(end.wrapping_sub(1)) == Some(&b'\r') && source.as_bytes().get(end) == Some(&b'\n') { end += 1; }
    let parser = Parser::new_ext(source, options()).into_offset_iter();
    for (event, range) in parser {
        if range.start >= end { break; }
        if range.end <= end { continue; }
        if matches!(event, Event::Start(Tag::Strong | Tag::Emphasis | Tag::Strikethrough | Tag::Link { .. } | Tag::Image { .. })
            | Event::Code(_) | Event::InlineMath(_) | Event::DisplayMath(_) | Event::InlineHtml(_)) {
            end = range.end;
        }
    }
    end
}

/// 在顶层兄弟项之间切分，并记录有序列表下一页的真实编号。
pub fn list_cutoff(source: &str, start: Option<u64>) -> (usize, Option<u64>) {
    let mut depth = 0usize;
    let mut cut = 0;
    let mut number = None;
    let mut next = None;
    let projected = syntax::project_comment_paragraphs(source, options());
    let math = syntax::project_math(&projected, options());
    for (event, range) in Parser::new_ext(math.as_ref(), options()).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                if depth == 0 {
                    let Tag::List(initial) = tag else { return (0, None); };
                    number = initial.map(|n| start.unwrap_or(n));
                }
                if depth == 1 && tag == Tag::Item {
                    cut = line_start(source, range.start);
                    next = number;
                    number = number.map(|n| n.saturating_add(1));
                }
                depth += 1;
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 { break; }
            }
            _ => {}
        }
    }
    (cut, next)
}

#[cfg(test)]
#[derive(Default)]
pub struct HeadingIds {
    used: BTreeSet<String>,
    next: BTreeMap<String, usize>,
}
#[cfg(test)]
impl HeadingIds {
    pub fn allocate(&mut self, title: &str, ordinal: usize) -> String {
        let filtered: String = title
            .to_lowercase()
            .chars()
            .filter(|ch| ch.is_alphanumeric() || ch.is_whitespace() || *ch == '-')
            .collect();
        let slug = filtered.split_whitespace().collect::<Vec<_>>().join("-");
        let base = if slug.is_empty() {
            format!("heading-{ordinal}")
        } else {
            slug
        };
        let mut id = base.clone();
        let suffix = self.next.entry(base.clone()).or_insert(2);
        while self.used.contains(&id) {
            id = format!("{base}-{}", *suffix);
            *suffix += 1;
        }
        self.used.insert(id.clone());
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn body_rows_skip_separators_and_count_real_breaks_and_blank_paragraphs() {
        for newline in ["\n", "\r\n"] {
            for (text, fixed, soft) in [
                ("123\n\n456\n\n789", 3, 0),
                ("123\n\n\n\n456\n\n789", 4, 0),
                ("\n\n# 标题\n\nA\nB  \nC", 4, 1),
                ("- a\n- b\n  - c", 3, 0),
                ("- a\n\n- b\n\n- c", 3, 0),
                ("> A\n> \n> \n> \n> B", 3, 0),
                ("<p>A</p><p>B<br>C</p>\n\n尾段", 4, 0),
                ("<table><tr><td>A</td></tr><tr><td>B</td></tr></table>", 2, 0),
                ("<!-- toc -->\n- [一](#a)\n- [二](#b)\n<!-- /toc -->\n\n尾段", 4, 0),
                ("| A | B |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |", 3, 0),
                ("~~~text\n1\n\n2\n~~~\n\n尾段", 2, 0),
                ("<details>\n<summary>摘要</summary>\n\n甲\n\n乙\n</details>\n\n尾段", 2, 0),
                ("<details open>\n<summary>摘要</summary>\n\n甲\n\n乙\n</details>\n\n尾段", 4, 0),
            ] {
                let blocks = parse_fragment(&text.replace('\n', newline), 0, true).unwrap();
                assert_eq!(blocks.iter().map(|b| b.body_rows.fixed).sum::<u32>(), fixed, "{text:?}");
                assert_eq!(blocks.iter().map(|b| b.body_rows.soft).sum::<u32>(), soft, "{text:?}");
            }
        }
        let block = parse_fragment("正文", 0, true).unwrap().pop().unwrap();
        let json = serde_json::to_value(&block).unwrap();
        assert!(json.get("bodyRows").is_none());
        assert_eq!(serde_json::from_value::<Block>(json).unwrap().body_rows, BodyRows::default());
    }
    #[test]
    fn latex_delimiters_share_editor_and_index_boundaries() {
        let source = "中文 \\(x_1\\)。\n\n\\[\nx\n=\ny\n\\]\n\n末段\n";
        let blocks = parse_fragment(source, 0, true).unwrap();
        assert_eq!(blocks.iter().map(|block| block.enhancements.inline_math).sum::<usize>(), 1);
        assert_eq!(blocks.iter().map(|block| block.enhancements.block_math).sum::<usize>(), 1);
        assert!(blocks.iter().all(|block| block.headings.is_empty()));
        let math = blocks.iter().find(|block| block.kind == "math_display").unwrap();
        let raw = &source[math.from_byte as usize..math.to_byte as usize];
        assert_eq!(raw.trim(), "\\[\nx\n=\ny\n\\]");
        let cut = stable_cutoff(source, true);
        assert!(cut <= math.from_byte as usize || cut >= math.to_byte as usize);
    }

    #[test]
    fn standalone_equal_stays_in_one_math_block() {
        let source = "$$\np_{\\theta,v}(z_v\\mid K,H,z_{<v})\n=\n\\frac{a}{b}\n$$\n";
        for source in [source.to_owned(), source.replace('\n', "\r")] {
            let blocks = parse_fragment(&source, 0, true).unwrap();
            assert_eq!(blocks.len(), 1);
            assert_eq!(blocks[0].kind, "math_display");
            assert_eq!(blocks[0].enhancements.block_math, 1);
            assert!(blocks[0].headings.is_empty());
            assert_eq!(blocks[0].from_byte, 0);
            assert_eq!(blocks[0].to_byte, source.len() as u64);
        }
    }

    #[test]
    fn math_does_not_create_outline_titles_or_internal_window_boundaries() {
        let source = "标题\n===\n\n$$\nx\n=\ny\n$$\n\n末段\n";
        let blocks = parse_fragment(source, 0, true).unwrap();
        assert_eq!(blocks.iter().flat_map(|block| &block.headings).count(), 1);
        assert_eq!(blocks.iter().map(|block| block.enhancements.block_math).sum::<usize>(), 1);
        let math = blocks.iter().find(|block| block.kind == "math_display").unwrap();
        let cut = stable_cutoff(source, true);
        assert!(cut <= math.from_byte as usize || cut >= math.to_byte as usize);
    }

    #[test]
    fn container_math_keeps_its_enhancement_and_original_range() {
        for source in ["> $$\n> x\n> =\n> y\n> $$\n", "- $$\n  x\n  =\n  y\n  $$\n"] {
            let blocks = parse_fragment(source, 0, true).unwrap();
            assert_eq!(blocks.len(), 1);
            assert_eq!(blocks[0].enhancements.block_math, 1, "{source:?}");
            assert!(blocks[0].headings.is_empty());
            assert_eq!(blocks[0].to_byte, source.len() as u64);
        }
    }
    #[test]
    fn unresolved_references_and_footnotes_are_dependencies_without_code_false_targets() {
        let blocks = parse_fragment(
            "[shown][late] ![image][pic] [^note] `[ignored] [^code]`\n",
            1,
            true,
        )
        .unwrap();
        assert!(blocks[0].references.contains(&"LATE".to_owned()));
        assert!(blocks[0].references.contains(&"PIC".to_owned()));
        assert!(!blocks[0].references.contains(&"IGNORED".to_owned()));
        assert_eq!(blocks[0].footnotes.len(), 1);
        assert_eq!(blocks[0].footnotes[0].label, "note");
    }
    #[test]
    fn exhausted_container_depth_is_not_reported_as_complete_semantics() {
        let source = format!(
            "{}# Hidden\n\n{}",
            "<details>\n<summary>Nested</summary>\n\n".repeat(102),
            "</details>\n\n".repeat(102)
        );
        let blocks = parse_fragment(&source, 0, true).unwrap();
        assert!(blocks.iter().any(|block| !block.semantic_complete));
    }
    #[test]
    fn title_literal_code_escapes_and_private_unicode_are_preserved() {
        assert_eq!(heading_title("\\^a\\^ x^a\\ b^"), "^a^ xa b");
        assert_eq!(
            heading_title("x^`a^b`^ y~**hi**~ \u{e000}0\u{e001} `ok`"),
            "xa^b yhi \u{e000}0\u{e001} ok"
        );
        assert_eq!(
            heading_title("<code>^a^ <b>x</b> &amp;</code> ^b^"),
            "^a^ <b>x</b> & b"
        );
    }
    #[test]
    fn headings_allocate_global_collisions_and_empty_fallback() {
        let mut ids = HeadingIds::default();
        let actual: Vec<_> = ["重复", "重复", "重复-2", "😀", "heading-4"]
            .iter()
            .enumerate()
            .map(|(i, title)| ids.allocate(title, i + 1))
            .collect();
        assert_eq!(
            actual,
            ["重复", "重复-2", "重复-2-2", "heading-4", "heading-4-2"]
        );
        assert_eq!(normalize_label("  ẞ\tX "), normalize_label("ss x"));
    }
}
