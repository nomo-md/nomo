//! 源码行与块上下文。只使用适配层已经解析的范围，不重新解析 Markdown。
use super::parse::ParsedWindow;
use crate::{
    layout::{InlineStyle, ParaSpec, Wrap},
    markdown::{highlight::{LineContext, Spans}, render::MapSeg},
    theme::{Family, Metrics},
};
use pulldown_cmark::{CodeBlockKind, Event, Tag};
use std::ops::Range;

pub struct SourceLine<'a> {
    pub range: Range<usize>,
    pub context: LineContext,
    pub language: &'a str,
    /// 行内代码、公式在原始窗口中的字节范围，跨行时只保留与当前行相交的部分。
    inline_mono: Vec<Range<usize>>,
}
pub fn lines(parsed: &ParsedWindow) -> Vec<SourceLine<'_>> {
    // 超大对象的分页可能没有解析事件，续页也不一定带着围栏或表头。
    let page = match parsed.context.paged_object.as_deref() {
        Some("fence") => LineContext::Code,
        Some("math_display" | "unclosed_math_display") => LineContext::Math,
        Some("front_matter" | "unclosed_front_matter") => LineContext::FrontMatter,
        _ if parsed.context.table_slice.as_ref().is_some_and(|slice| !slice.html) => LineContext::Table,
        _ => LineContext::Normal,
    };
    let mut blocks = Vec::new();
    let mut headings = Vec::new();
    let mut inline = Vec::new();
    for (event, range) in &parsed.events {
        match event {
            Event::Start(Tag::Heading { .. }) => {
                if let Some(underline) = parsed.setext_underline(range) {
                    headings.push((range.start, underline));
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => blocks.push((
                range.clone(),
                LineContext::Code,
                match kind {
                    CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or(""),
                    _ => "",
                },
                matches!(kind, CodeBlockKind::Fenced(_)),
            )),
            Event::Start(Tag::Table(_)) => blocks.push((range.clone(), LineContext::Table, "", false)),
            // 跨行公式的首尾也可能与普通文字共行。独占整行时才应用整块样式。
            Event::DisplayMath(_) if (range.start == 0 || parsed.source.as_bytes()[range.start - 1] == b'\n')
                && matches!(parsed.source.as_bytes().get(range.end), None | Some(b'\r' | b'\n')) => {
                blocks.push((range.clone(), LineContext::Math, "", false));
            }
            Event::InlineMath(_) | Event::DisplayMath(_) | Event::Code(_) => inline.push(range),
            _ => {}
        }
    }
    if parsed.identity.from_byte == 0 {
        if let Some(end) = super::nomo_syntax::front_matter_end(&parsed.source) {
            blocks.push((0..end, LineContext::FrontMatter, "", false));
        }
    }
    blocks.sort_by_key(|(range, ..)| range.start);
    let mut result = Vec::new();
    let mut at = 0;
    let mut block_index = 0;
    let mut headings = headings.into_iter().peekable();
    let mut inline = inline.into_iter().peekable();
    for raw in parsed.source.split('\n') {
        let text = raw.strip_suffix('\r').unwrap_or(raw);
        while blocks
            .get(block_index)
            .is_some_and(|(range, ..)| range.end <= at)
        {
            block_index += 1;
        }
        let (mut context, language) = blocks
            .get(block_index)
            // 引用、列表和缩进会让第一个标记落在物理行首之后。
            .filter(|(range, ..)| range.start <= at + text.len() && at < range.end)
            .map_or(
                (page, ""),
                |(range, context, language, fenced)| {
                    let marker = *fenced
                        && ((at <= range.start && parsed.context.code_slice.as_ref().is_none_or(|s| s.preceding_bytes == 0))
                            || (at + raw.len() + 1 >= range.end
                                && (text.trim_start().starts_with("```")
                                    || text.trim_start().starts_with("~~~"))));
                    (
                        if marker {
                            LineContext::FenceMarker
                        } else {
                            *context
                        },
                        *language,
                    )
                },
            );
        let end = at + text.len();
        // 标题正文可能包含独占一行的公式，保留这些行已有的专用高亮。
        while headings.peek().is_some_and(|(_, underline)| underline.end <= at) { headings.next(); }
        if context == LineContext::Normal && let Some((start, underline)) = headings.peek()
            && *start < end
        {
            context = if at == underline.start { LineContext::SetextUnderline } else { LineContext::SetextHeading };
        }
        let mut inline_mono = Vec::new();
        while let Some(span) = inline.peek().filter(|span| span.start < end) {
            if context.is_prose() && span.end > at && at < end {
                inline_mono.push(span.start.max(at)..span.end.min(end));
            }
            if span.end > end { break; }
            inline.next();
        }
        result.push(SourceLine { range: at..end, context, language, inline_mono });
        at += raw.len() + 1;
    }
    result
}

impl SourceLine<'_> {
    /// 只用于文档源码及分屏源码。对象内部的输入框有自己的字号和行高。
    pub fn document_spec(&self, text: &str, mut spans: Spans, projection: Option<&[MapSeg]>, metrics: Metrics) -> ParaSpec {
        let family = if self.context.is_prose() { Family::Text } else { Family::Mono };
        if self.context == LineContext::Table {
            // 行内代码背景会缩字并插入左右留白，破坏手排表格的列宽。保留原有着色。
            for (_, style) in &mut spans { style.code_bg = false; }
        }
        if !self.inline_mono.is_empty() {
            let ranges = self.inline_mono.iter().filter_map(|r| {
                let Some(map) = projection else {
                    return Some(r.start - self.range.start..r.end - self.range.start);
                };
                // 同行的图片数据可能已折叠，行内样式只落在一一对应的文字上。
                let part = map.get(map.partition_point(|m| m.source_end <= r.start))?;
                if !part.exact || r.end > part.source_end { return None; }
                let start = part.text.start + (r.start - part.source);
                Some(start..start + r.len())
            });
            spans = inline_fonts(spans, ranges, text.len());
        }
        let mut spec = ParaSpec::plain(text.into(), InlineStyle::default(), family,
            metrics.body_size(), metrics.body_line_height(), Wrap::Greedy);
        spec.spans = spans;
        spec
    }
}

/// 有序合并行内语法范围与高亮范围；保留链接、标题和强调中的颜色与字重。
fn inline_fonts(spans: Spans, ranges: impl Iterator<Item = Range<usize>>, len: usize) -> Spans {
    let mut mono = ranges.peekable();
    let mut output = Vec::with_capacity(spans.len());
    let mut at = 0;
    let mut emit = |end: usize, style: Option<&InlineStyle>| {
        while at < end {
            while mono.peek().is_some_and(|r| r.end <= at) { mono.next(); }
            let inside = mono.peek().is_some_and(|r| r.start <= at);
            let to = mono.peek().map_or(end, |r| end.min(if inside { r.end } else { r.start }));
            if inside || style.is_some() {
                let mut run = style.cloned().unwrap_or_default();
                run.mono |= inside;
                output.push((at..to, run));
            }
            at = to;
        }
    };
    for (range, style) in spans {
        emit(range.start, None);
        emit(range.end, Some(&style));
    }
    emit(len, None);
    output
}

/// 同一代码节点连续着色，围栏与相邻节点重置状态；仅持有当前加载窗口的样式。
pub fn line_spans(parsed: &ParsedWindow, lines: &[SourceLine<'_>], auxiliary: Option<&str>) -> Vec<Spans> {
    use crate::markdown::highlight;
    let mut result = Vec::with_capacity(lines.len());
    let mut at = 0;
    while at < lines.len() {
        let line = &lines[at];
        if auxiliary.is_some() || line.context == LineContext::Code {
            let language = auxiliary.unwrap_or(line.language);
            let mut end = at + 1;
            while end < lines.len() && (auxiliary.is_some() || (lines[end].context == LineContext::Code && lines[end].language == language)) { end += 1; }
            let text = &parsed.source[line.range.start..lines[end - 1].range.end];
            let highlighted = highlight::code_block(text, language);
            result.extend(highlighted.iter().cloned());
            at = end;
        } else {
            if parsed.image_bodies.iter().any(|body| line.range.contains(&body.range.start)) {
                result.push(Vec::new());
            } else {
                result.push(highlight::markdown_line(&parsed.source[line.range.clone()], line.context, line.language));
            }
            at += 1;
        }
    }
    result
}

/// 源码模式只投影编码区。展开时分页排字，所有位置仍指向原始文档。
pub const PAGE: usize = 4096;
pub type Expanded = Option<(usize,usize)>;

pub fn project(parsed: &ParsedWindow, range: Range<usize>, expanded: Expanded, labels: (&str, &str))
    -> Option<(String, Vec<MapSeg>)> {
    let mut bodies = parsed.image_bodies.iter().filter(|b| range.contains(&b.range.start) && b.range.end <= range.end).peekable();
    bodies.peek()?;
    let mut output = String::new();
    let mut map = Vec::new();
    let mut append = |span: Range<usize>, replacement: Option<&str>| {
        if span.is_empty() { return; }
        let start = output.len();
        output.push_str(replacement.unwrap_or(&parsed.source[span.clone()]));
        map.push(MapSeg { text: start..output.len(), source: span.start, source_end: span.end, exact: replacement.is_none() });
    };
    let mut offset = range.start;
    for body in bodies {
        let start = body.range.start;
        let end = body.range.end;
        if let Some((_, at)) = expanded.filter(|(s,_)| *s == start) {
            let from = start + (at.clamp(start,end-1) - start) / PAGE * PAGE;
            let to = (from + PAGE).min(end);
            append(offset..start-1, None);
            append(start-1..start, Some(&format!(",⟦{}⟧",labels.1)));
            append(start..from, Some("⟦◀⟧"));
            append(from..to, None);
            append(to..end, Some("⟦▶⟧"));
        } else {
            append(offset..start, None);
            let format = crate::embedded_images::extension(body.mime).to_ascii_uppercase();
            let size = if body.bytes < 1024 { format!("{} B",body.bytes) }
                else { format!("{:.1} KiB",body.bytes as f64/1024.0) };
            append(start..end, Some(&format!("⟦{format} · {size} · {}⟧",labels.0)));
        }
        offset = end;
    }
    append(offset..range.end, None);
    Some((output, map))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::parse::fixture;

    fn document_specs(parsed: &ParsedWindow, metrics: Metrics) -> Vec<ParaSpec> {
        let rows = lines(parsed);
        let spans = line_spans(parsed, &rows, None);
        assert_eq!(spans.len(), rows.len());
        rows.iter().zip(spans).map(|(line, spans)| {
            line.document_spec(&parsed.source[line.range.clone()], spans, None, metrics)
        }).collect()
    }

    const DEFAULT: Metrics = Metrics { font_size: 16.0, line_height: 1.75, zoom: 1.0 };

    #[test]
    fn setext_uses_heading_styles_only_for_parsed_headings() {
        use crate::layout::ColorRole;
        for source in ["hallo\n- \nasd", "hallo\r\n-\r\nasd", "hallo\n--- ", "> hallo\n> - ", "标题\n==="] {
            let rows = document_specs(&fixture(source), DEFAULT);
            assert!(rows[0].spans.iter().any(|(_, s)| s.bold && s.color == ColorRole::Heading), "{source:?}");
            assert_eq!(rows[1].family, Family::Text);
            assert_eq!(rows[1].spans.len(), 1);
            assert_eq!(rows[1].spans[0].1.color, ColorRole::Marker);
            if let Some(body) = rows.get(2) { assert!(body.spans.is_empty()); }
        }
        for source in ["hallo\n\n- ", "hallo\n- asd", "## hallo\n- "] {
            let rows = document_specs(&fixture(source), DEFAULT);
            assert!(rows.last().unwrap().spans.iter().any(|(_, s)| s.color == ColorRole::Accent), "{source:?}");
        }
        let rows = document_specs(&fixture("hallo\n`code`\n- "), DEFAULT);
        assert!(rows[1].spans.iter().any(|(_, s)| s.mono && s.bold));
        let parsed = fixture("正文\n$$x$$\n- ");
        assert_eq!(lines(&parsed)[1].context, LineContext::Math);
    }

    #[test]
    fn prose_and_structured_lines_share_body_metrics_at_any_zoom() {
        let source = "# 标题 ABC\r\n\r\n> 引用\r\n\r\n- [ ] [链接](url)\r\n\r\n正文 a | b\r\n\r\n```text\r\nplain 代码\r\n```\r\n\r\n$$\r\nx_1\r\n$$\r\n\r\n尾段";
        let parsed = fixture(source);
        for metrics in [DEFAULT, Metrics { font_size: 20.0, line_height: 1.2, zoom: 1.25 }] {
            let specs = document_specs(&parsed, metrics);
            assert_eq!(specs.len(), source.lines().count());
            for (i, spec) in specs.iter().enumerate() {
                let expected = if matches!(i, 8..=10 | 12..=14) { Family::Mono } else { Family::Text };
                assert_eq!(spec.family, expected, "line {i}: {}", spec.text);
                assert_eq!(spec.font_size, metrics.font_size * metrics.zoom);
                assert_eq!(spec.line_height, metrics.font_size * metrics.line_height * metrics.zoom);
            }
            assert!(specs[0].spans.iter().any(|(_, style)| style.bold));
        }
    }

    #[test]
    fn front_matter_tables_and_nested_fences_keep_columns() {
        let source = "---\ntitle: Test\n---\n正文\n\n> A | B\n> --- | ---\n> `a` | 汉字\n\n> ```js\n> let n = 1;\n> ```\n\n尾段";
        let mut id = fixture(source).identity;
        id.from_byte = 0;
        id.to_byte = source.len() as u64;
        let parsed = ParsedWindow::from_source(id, source.into());
        let specs = document_specs(&parsed, DEFAULT);
        for (i, spec) in specs.iter().enumerate() {
            let expected = if matches!(i, 0..=2 | 5..=7 | 9..=11) { Family::Mono } else { Family::Text };
            assert_eq!(spec.family, expected, "line {i}: {}", spec.text);
        }
        assert!(specs[7].spans.iter().any(|(_, s)| s.color == crate::layout::ColorRole::InlineCode));
        assert!(specs[7].spans.iter().all(|(_, s)| !s.code_bg));
    }

    #[test]
    fn inline_code_and_math_only_change_their_own_runs() {
        let parsed = fixture("# 甲 `foo` **乙 $x_1$ 丙** [丁 `y`](url) \\(z\\) 尾\r\n\r\n前 `ab\r\ncd` 后");
        let specs = document_specs(&parsed, DEFAULT);
        for (i, targets) in [(0, &["`foo`", "$x_1$", "`y`", "\\(z\\)"][..]), (2, &["`ab"][..]), (3, &["cd`"][..])] {
            let spec = &specs[i];
            let expected: Vec<_> = targets.iter().map(|t| {
                let start = spec.text.find(t).unwrap();
                start..start + t.len()
            }).collect();
            assert_eq!(spec.family, Family::Text);
            assert!(spec.spans.windows(2).all(|pair| pair[0].0.end <= pair[1].0.start));
            for (at, ch) in spec.text.char_indices() {
                let style = spec.spans.iter().find(|(r, _)| r.contains(&at)).map(|(_, s)| s);
                assert_eq!(style.is_some_and(|s| s.mono), expected.iter().any(|r| r.contains(&at)), "{ch} at {at} in {}", spec.text);
            }
        }
        let x = specs[0].text.find("x_1").unwrap();
        assert!(specs[0].spans.iter().any(|(r, s)| r.contains(&x) && s.bold && s.mono));
    }

    #[test]
    fn display_math_sharing_a_line_leaves_surrounding_prose_alone() {
        let parsed = fixture("前文 $$a\r\nb$$ 后文");
        assert!(parsed.events.iter().any(|(event, _)| matches!(event, Event::DisplayMath(_))));
        let specs = document_specs(&parsed, DEFAULT);
        for (spec, formula) in specs.iter().zip(["$$a", "b$$"]) {
            assert_eq!(spec.family, Family::Text);
            let mono: String = spec.spans.iter().filter(|(_, style)| style.mono)
                .map(|(range, _)| &spec.text[range.clone()]).collect();
            assert_eq!(mono, formula);
        }
    }

    #[test]
    fn inline_fonts_follow_projected_text_around_embedded_images() {
        let source = format!("$a$ ![图](data:image/jpeg;base64,{}) 后 `code`", "AbC1".repeat(3000));
        let parsed = fixture(&source);
        let line = &lines(&parsed)[0];
        let start = parsed.image_bodies[0].range.start;
        for expanded in [None, Some((start, start + PAGE))] {
            let (text, map) = project(&parsed, line.range.clone(), expanded, ("展开", "收起")).unwrap();
            let spec = line.document_spec(&text, Vec::new(), Some(&map), DEFAULT);
            let mono: Vec<_> = spec.spans.iter().filter(|(_, style)| style.mono)
                .map(|(range, _)| &spec.text[range.clone()]).collect();
            assert_eq!(mono, ["$a$", "`code`"]);
        }
    }

    #[test]
    fn paged_objects_keep_their_font_without_reparsing_the_page() {
        use super::super::protocol::ParseContext;
        let page = fixture("a | b\n内容");
        for kind in ["math_display", "front_matter", "fence"] {
            let context = ParseContext { paged_object: Some(kind.into()), ..Default::default() };
            let parsed = ParsedWindow::from_source_with_context(page.identity.clone(), page.source.clone(), context);
            assert!(parsed.events.is_empty());
            assert!(document_specs(&parsed, DEFAULT).iter().all(|spec| spec.family == Family::Mono));
        }
    }

    #[test]
    fn fences_reset_lexical_state_without_changing_source_offsets() {
        use crate::layout::ColorRole;
        let parsed = super::super::parse::fixture("```rust\r\n/* 注释\r\n继续\r\n```\r\n\r\n```rust\r\nlet x = 1;\r\n```\r\n");
        let source = lines(&parsed);
        let spans = line_spans(&parsed, &source, None);
        assert_eq!(source.len(), spans.len());
        assert_eq!(spans[2][0].1.color, ColorRole::Comment);
        assert!(spans[6].iter().any(|(range, style)| range == &(0..3) && style.color == ColorRole::Keyword));
        for (line, spans) in source.iter().zip(spans) {
            let text = &parsed.source[line.range.clone()];
            assert!(spans.iter().all(|(range, _)| text.is_char_boundary(range.start) && text.is_char_boundary(range.end)));
        }
    }

    #[test]
    fn base64_projection_keeps_source_and_exact_endpoints() {
        let data = format!("data:image/jpeg;base64,{}", "AbC1".repeat(25000));
        let source = format!("前![示例]({data}){{width=30%}}后\r\n\r\n~~~\r\n![示例]({data})\r\n~~~");
        let parsed = super::super::parse::fixture(&source);
        assert_eq!(parsed.image_bodies.len(),1);
        let body = parsed.image_bodies[0].range.clone();
        let line = lines(&parsed)[0].range.clone();
        for expanded in [None,Some((body.start,body.start+9000))] {
            let (text,map) = project(&parsed,line.clone(),expanded,("展开","收起")).unwrap();
            assert!(text.len() < PAGE+256 && text.ends_with("){width=30%}后"));
            assert_eq!(map.last().unwrap().source_end,line.end);
            assert!(map.windows(2).all(|pair|pair[0].source_end == pair[1].source));
            for m in &map {
                if m.exact { assert_eq!(&text[m.text.clone()],&source[m.source..m.source_end]); }
            }
            if expanded.is_none() { assert!(text.contains("展开")); }
            else { assert!(text.contains("收起") && text.contains("AbC1")); }
        }
        assert_eq!(parsed.source.as_ref(),source);
    }

    #[test]
    fn mixed_endings_keep_original_offsets_and_code_context() {
        let parsed = super::super::parse::fixture("# 标题\r\n\r\n```rust\r\nlet x = 1;\n```\r\n\n");
        let lines = lines(&parsed);
        assert_eq!(lines[2].context, LineContext::FenceMarker);
        assert_eq!(lines[3].context, LineContext::Code);
        assert_eq!(lines[3].language, "rust");
        assert_eq!(&parsed.source[lines[3].range.clone()], "let x = 1;");
        assert!(lines.last().unwrap().range.is_empty());
        assert_eq!(lines.last().unwrap().range.end, parsed.source.len());
    }
}
