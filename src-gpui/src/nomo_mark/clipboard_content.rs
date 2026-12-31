//! 剪贴板语义投影只处理选区所在窗口；输出按需生成，不缓存正文。
use super::{mapping::text_segments, parse::ParsedWindow, protocol::{ControlError, CopyFormat}};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use std::ops::Range;

#[cfg(test)]
#[path = "clipboard_content_tests.rs"]
mod tests;

pub(crate) struct Payload { pub text: String, pub html: String, pub source: String }

impl Payload {
    pub(super) fn write(self, format: CopyFormat, cx: &mut gpui::App) -> Result<(), String> {
        if format == CopyFormat::MarkdownOnly { return crate::clipboard::write_text(&self.text, cx); }
        let html = super::clipboard_fragment::encode(&self.text, &self.html, &self.source)?;
        crate::clipboard::write_rich(&self.text, &html, cx)
    }
}

const CLIPBOARD_MARKDOWN: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS)
    .union(Options::ENABLE_MATH);

/// 源码和整篇复制都要保留原文。局部语义选区可能去掉边界标记，仍以实际生成的内容为准。
pub(super) fn exceeds_budget_before_read(range: Range<u64>, semantic: bool, total: u64) -> bool {
    (!semantic || range == (0..total)) && range.end.saturating_sub(range.start) > super::clipboard_fragment::MAX_BYTES as u64
}

pub(super) fn from_session(port: &super::native_port::NativeWindowPort, revision: u64, range: Range<u64>, format: CopyFormat, request: &super::session_window::WindowRequest) -> Result<Payload, ControlError> {
    let mut payload = Payload { text: String::new(), html: String::new(), source: String::new() };
    let mut at = range.start;
    while at < range.end {
        request.check()?;
        let loaded = port.load_group(revision, at, None, request)?;
        if loaded.input.from_byte > at || loaded.input.to_byte <= at { return Err(ControlError::InvalidRange); }
        let end = loaded.input.to_byte.min(range.end);
        let base = loaded.input.from_byte;
        let parsed = ParsedWindow::parse(loaded.input, "clipboard", 0, loaded.context)?;
        if parsed.context.source_only { return Err(ControlError::NeedsContext("选区含不完整的超大结构，请在源码模式复制以保留原文".into())); }
        let part = selected(&parsed, (at - base) as usize..(end - base) as usize, format)?;
        payload.text.push_str(&part.text);
        payload.html.push_str(&part.html);
        payload.source.push_str(&part.source);
        if payload.text.len().saturating_add(payload.html.len()).saturating_add(payload.source.len()) > super::clipboard_fragment::MAX_BYTES {
            return Err(ControlError::Unsupported("复制内容超过 64 MiB 剪贴板预算；原文已保留".into()));
        }
        if format == CopyFormat::Readable && end < range.end && !payload.text.ends_with('\n') { payload.text.push('\n'); }
        at = end;
    }
    Ok(payload)
}

pub(super) fn selected(parsed: &ParsedWindow, mut range: Range<usize>, format: CopyFormat) -> Result<Payload, ControlError> {
    parsed.source.get(range.clone()).ok_or(ControlError::InvalidRange)?;
    // 拖选隐藏格式边界时，端点可能带上相邻未选中文字的闭合/起始标记。
    // 这些孤立标记不属于所选内容，不能写入富文本或内部 Markdown 片段。
    while let Some(span) = parsed.inline.iter().find(|span| span.close.start == range.start && span.close.end <= range.end && !span.close.is_empty()) {
        range.start = span.close.end;
    }
    while let Some(span) = parsed.inline.iter().find(|span| span.open.end == range.end && span.open.start >= range.start && !span.open.is_empty()) {
        range.end = span.open.start;
    }
    let raw = parsed.source.get(range.clone()).ok_or(ControlError::InvalidRange)?;
    // HTML 样式与 Markdown 分隔符共用源码嵌套顺序，避免局部复制时调换内外层。
    let mut before = std::collections::BTreeMap::new();
    let mut after = std::collections::BTreeMap::new();
    for (_, open) in html_scopes(parsed, range.start) {
        before.insert(open.start, &parsed.source[open]);
    }
    for (name, open) in html_scopes(parsed, range.end) {
        after.insert(open.start, format!("</{name}>"));
    }
    let mut code_fragment = None;
    for span in parsed.inline.iter().filter(|s| s.content.start < range.end && range.start < s.content.end) {
        if span.format == super::parse::InlineFormat::Code && span.content.start <= range.start && range.end <= span.content.end
            && parsed.source[span.open.clone()].starts_with('`') {
            code_fragment = Some(inline_code(&selected_code_text(parsed, span.content.clone(), &range)));
            continue;
        }
        if span.open.start < range.start && range.start <= span.content.end {
            before.insert(span.open.start, &parsed.source[span.open.clone()]);
        }
        if span.content.start <= range.end && range.end < span.close.end {
            after.insert(span.open.start, parsed.source[span.close.clone()].to_owned());
        }
    }
    let mut fragment: String = before.into_values().collect();
    if let Some(code) = code_fragment {
        fragment.push_str(&code);
    } else if raw.contains(r"\|") && super::table_inline::markdown_cell(parsed, &range) {
        // 整格与带格式的局部选区会被当成独立 Markdown 解析。只解开代码中的表格转义，
        // 复制整行/整表仍使用原文，保留分列所需的反斜杠。
        let mut at = range.start;
        for span in parsed.inline.iter().filter(|span| span.format == super::parse::InlineFormat::Code
            && parsed.source[span.open.clone()].starts_with('`')) {
            let start = span.content.start.max(range.start);
            let end = span.content.end.min(range.end);
            if start >= end { continue; }
            fragment.push_str(&parsed.source[at..start]);
            fragment.push_str(&parsed.source[start..end].replace(r"\|", "|"));
            at = end;
        }
        fragment.push_str(&parsed.source[at..range.end]);
    } else {
        fragment.push_str(raw);
    }
    fragment.extend(after.into_values().rev());
    // 代码正文里的星号、反斜线等都是内容，不能重新按普通 Markdown 解释。
    if let Some(node) = parsed.nodes.iter().find(|n| n.kind == "code"
        && n.source.start <= range.start && range.end <= n.source.end) {
        if let Some(code) = super::code_blocks::FencedCode::at(parsed, node.source.start)
            .filter(|c| c.body.start <= range.start && range.end <= c.body.end) {
            let body = plain(parsed, &range)?;
            let fence = "`".repeat((body.split(|c| c != '`').map(str::len).max().unwrap_or(0) + 1).max(3));
            let eol = if body.contains("\r\n") { "\r\n" } else { "\n" };
            let tail = if body.ends_with('\n') { "" } else { eol };
            fragment = format!("{fence}{}{eol}{body}{tail}{fence}", &parsed.source[code.language]);
        }
    }
    if format == CopyFormat::MarkdownOnly { return Ok(Payload { text: fragment, html: String::new(), source: String::new() }); }
    let text = if format == CopyFormat::Markdown { fragment.clone() } else { plain(parsed, &range)? };
    Ok(Payload { text, html: html(&fragment), source: fragment })
}

/// 只扫描解析器已确认的 HTML 事件，避免把代码里的标签当成选区格式。
fn html_scopes(parsed: &ParsedWindow, to: usize) -> Vec<(String, Range<usize>)> {
    let mut scopes: Vec<(String, Range<usize>)> = Vec::new();
    let mut overflow = 0usize;
    for (event, range) in &parsed.events {
        if range.start >= to { break; }
        if !matches!(event, Event::Html(_) | Event::InlineHtml(_)) { continue; }
        let mut cursor = range.start;
        let end = range.end.min(to);
        while cursor < end {
            let Some(relative) = parsed.source[cursor..end].find('<') else { break; };
            let at = cursor + relative;
            if parsed.source[at..].starts_with("<!--") {
                cursor = parsed.source[at..end].find("-->").map_or(end, |n| at + n + 3); continue;
            }
            let Some(tag) = super::nomo_syntax::html_tag(&parsed.source, at).filter(|tag| tag.end <= end) else { cursor = at + 1; continue; };
            cursor = tag.end;
            if !matches!(tag.name.as_str(), "font" | "span" | "kbd" | "small" | "big" | "ins") || tag.self_closing { continue; }
            if tag.closing {
                if overflow > 0 { overflow -= 1; }
                else if let Some(index) = scopes.iter().rposition(|(name, _)| name == &tag.name) { scopes.truncate(index); }
            } else if scopes.len() >= 64 || overflow > 0 { overflow = overflow.saturating_add(1); }
            else { scopes.push((tag.name, at..tag.end)); }
        }
    }
    scopes
}

pub(super) fn plain(parsed: &ParsedWindow, range: &Range<usize>) -> Result<String, ControlError> {
    if super::code_blocks::FencedCode::at(parsed, range.start)
        .is_some_and(|code| code.body.start <= range.start && range.end <= code.body.end) {
        let prefix = super::code_blocks::input_prefix(parsed, range);
        if prefix.is_empty() { return Ok(parsed.source[range.clone()].to_owned()); }
        let mut output = String::new();
        let mut at = range.start;
        while at < range.end {
            let line_start = super::commands::line_start(&parsed.source, at);
            let end = parsed.source[at..range.end].find('\n').map_or(range.end, |n| at + n + 1);
            let start = if parsed.source[line_start..].starts_with(prefix) { at.max(line_start + prefix.len()) } else { at };
            if start < end { output.push_str(&parsed.source[start..end]); }
            at = end;
        }
        return Ok(output);
    }
    let mut output = String::new();
    let mut fragments = std::collections::HashSet::new();
    for (event, span) in &parsed.events {
        if span.end <= range.start || range.end <= span.start { continue; }
        match event {
            Event::Text(text) => {
                for segment in text_segments(text, &parsed.source[span.clone()], span.start) {
                    let start = range.start.max(segment.source.start);
                    let end = range.end.min(segment.source.end);
                    if start >= end { continue; }
                    let display = if segment.exact { segment.display.start + start - segment.source.start..segment.display.start + end - segment.source.start } else { segment.display.clone() };
                    output.push_str(text.get(display).ok_or(ControlError::InvalidRange)?);
                }
            }
            Event::Code(text) => {
                if let Some(content) = parsed.inline.iter().find(|s| s.open.start == span.start && s.close.end == span.end).map(|s| s.content.clone()) {
                    output.push_str(&selected_code_text(parsed, content, range));
                } else { output.push_str(text); }
            }
            Event::InlineMath(text) | Event::DisplayMath(text) => {
                let content = parsed.inline.iter().find(|s| s.open.start == span.start && s.close.end == span.end).map(|s| s.content.clone());
                if let Some(content) = content {
                    let start = range.start.max(content.start); let end = range.end.min(content.end);
                    if start < end { output.push_str(&parsed.source[start..end]); }
                } else { output.push_str(text); }
            }
            Event::SoftBreak | Event::HardBreak => output.push('\n'),
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::TableRow | TagEnd::CodeBlock) if span.end < range.end => {
                if !output.ends_with('\n') { output.push('\n'); }
            }
            Event::End(TagEnd::TableCell) if span.end < range.end => output.push('\t'),
            Event::TaskListMarker(done) => output.push_str(if *done { "☑ " } else { "☐ " }),
            Event::FootnoteReference(id) => output.push_str(&format!("[{id}]")),
            Event::Html(_) => {
                for fragment in parsed.html_fragments.iter().filter(|fragment| fragment.source.start < span.end && span.start < fragment.source.end) {
                    if !fragments.insert(fragment.source.start) { continue; }
                    let mut cells = fragment.cells.iter().map(|cell| (None, cell)).collect::<Vec<_>>();
                    for table in parsed.html_tables.iter().filter(|table| fragment.source.start <= table.source.start && table.source.end <= fragment.source.end) {
                        cells.extend(table.cells.iter().map(|cell| (Some((table.source.start, cell.row)), cell)));
                    }
                    cells.sort_by_key(|(_, cell)| cell.source.start);
                    let mut previous = None;
                    for (row, cell) in cells {
                        if cell.content.end <= range.start || range.end <= cell.content.start { continue; }
                        if let Some(last) = previous {
                            if row.is_some() && row == last { output.push('\t'); }
                            else if !output.ends_with('\n') { output.push('\n'); }
                        }
                        previous = Some(row);
                        for run in &cell.runs {
                            let start = run.source.start.max(range.start); let end = run.source.end.min(range.end);
                            if start >= end { continue; }
                            if parsed.source.get(run.source.clone()) == Some(run.text.as_str()) {
                                output.push_str(&run.text[start - run.source.start..end - run.source.start]);
                            } else { output.push_str(&run.text); }
                        }
                    }
                }
                if let Some(table) = parsed.html_tables.iter().find(|t| t.source.start == span.start
                    && !parsed.html_fragments.iter().any(|fragment| fragment.source.start <= t.source.start && t.source.end <= fragment.source.end)) {
                    let mut last_row = None;
                    for cell in &table.cells {
                        if cell.content.end <= range.start || range.end <= cell.content.start { continue; }
                        if let Some(row) = last_row { output.push(if row == cell.row { '\t' } else { '\n' }); }
                        last_row = Some(cell.row);
                        for run in &cell.runs {
                            if run.source.start < range.end && range.start < run.source.end {
                                if run.text.len() == run.source.len() {
                                    output.push_str(&run.text[range.start.saturating_sub(run.source.start)..range.end.saturating_sub(run.source.start).min(run.text.len())]);
                                } else { output.push_str(&run.text); }
                            }
                        }
                    }
                }
            }
            Event::InlineHtml(value) if value.to_ascii_lowercase().starts_with("<br") => output.push('\n'),
            _ => {}
        }
    }
    Ok(output)
}

// 行内代码中每个换行折成一个空格，CRLF 算一次。围栏代码保留原始换行。
fn inline_code_breaks(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains(['\r', '\n']) { return std::borrow::Cow::Borrowed(text); }
    std::borrow::Cow::Owned(text.replace("\r\n", " ").replace(['\r', '\n'], " "))
}

pub(super) fn selected_code_text(parsed: &ParsedWindow, mut content: Range<usize>, range: &Range<usize>) -> String {
    let raw = &parsed.source[content.clone()];
    // CommonMark 的两端配对空格是代码定界填充；全空格内容不去掉任何字符。
    let normalized = inline_code_breaks(raw);
    if normalized.starts_with(' ') && normalized.ends_with(' ') && normalized.chars().any(|c| c != ' ') {
        content.start += if raw.starts_with("\r\n") { 2 } else { 1 };
        content.end -= if raw.ends_with("\r\n") { 2 } else { 1 };
    }
    let start = content.start.max(range.start);
    let end = content.end.min(range.end);
    if start >= end { return String::new(); }
    let text = super::table_inline::code_text(parsed, start..end);
    if text.contains(['\r', '\n']) { inline_code_breaks(&text).into_owned() } else { text.into_owned() }
}

fn inline_code(text: &str) -> String {
    let fence = "`".repeat(text.split(|c| c != '`').map(str::len).max().unwrap_or(0) + 1);
    let pad = if text.starts_with('`') || text.ends_with('`')
        || (text.starts_with(' ') && text.ends_with(' ') && text.chars().any(|c| c != ' ')) { " " } else { "" };
    format!("{fence}{pad}{text}{pad}{fence}")
}

/// 外部富文本与文档导出共用的输出边界。未知包装只保留文字，不能借此激活链接或媒体。
pub(crate) fn output_tag(name: &str) -> bool {
    matches!(name,
        "p" | "div" | "section" | "article" | "center" | "header" | "footer" | "figure" | "figcaption"
        | "span" | "font" | "br" | "wbr" | "strong" | "b" | "em" | "i" | "u" | "ins" | "s" | "strike"
        | "del" | "mark" | "sub" | "sup" | "small" | "big" | "kbd" | "pre" | "code" | "blockquote"
        | "ul" | "ol" | "li" | "dl" | "dt" | "dd" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
        | "a" | "img" | "table" | "caption" | "tbody" | "thead" | "tfoot" | "tr" | "td" | "th" | "hr"
        | "details" | "summary" | "colgroup" | "col")
}

/// Markdown 会将原始 HTML 拆成多条事件。抑制状态只持有标签名和深度，不能跨事件泄漏内容。
#[derive(Default)]
pub(crate) struct HiddenHtml {
    scope: Option<(String, usize)>,
}

impl HiddenHtml {
    pub(crate) fn active(&self) -> bool { self.scope.is_some() }

    pub(crate) fn consume(&mut self, tag: &super::nomo_syntax::HtmlTag) -> bool {
        if let Some((name, depth)) = &mut self.scope {
            if tag.name == *name {
                if tag.closing {
                    *depth -= 1;
                    if *depth == 0 { self.scope = None; }
                } else if !tag.self_closing && matches!(name.as_str(), "object" | "svg" | "template") {
                    *depth += 1;
                }
            }
            return true;
        }
        if matches!(tag.name.as_str(), "script" | "style" | "iframe" | "object" | "textarea" | "xmp" | "svg" | "template") {
            if !tag.closing && !tag.self_closing { self.scope = Some((tag.name.clone(), 1)); }
            return true;
        }
        false
    }
}

pub(crate) fn image_dimension(value: &str) -> Option<String> {
    let value = crate::image_import::normalize_width(value).filter(|value| !value.is_empty())?;
    Some(value.strip_suffix("px").unwrap_or(&value).to_owned())
}

pub(crate) fn image_align(value: &str) -> bool {
    matches!(value, "left" | "center" | "right" | "middle" | "absmiddle" | "top" | "bottom" | "baseline" | "texttop")
}

fn safe_image(value: &str) -> bool {
    if crate::embedded_images::is_data(value.trim()) { return crate::embedded_images::original(value.trim()).is_ok(); }
    !value.trim().get(..5).is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
        && super::html_table::safe_target(value, true)
}

fn safe_url(value: &str) -> bool {
    super::html_table::safe_target(value, false)
}

pub(super) fn html(markdown: &str) -> String {
    let mut output = String::new();
    let mut image: Option<(String, String, String)> = None;
    let options = CLIPBOARD_MARKDOWN;
    let mut hidden = HiddenHtml::default();
    let projected = super::nomo_syntax::project_comment_paragraphs(markdown, options);
    let math = super::nomo_syntax::project_math(&projected, options);
    for (event, range) in Parser::new_ext(math.as_ref(), options).into_offset_iter() {
        let event = super::nomo_syntax::restore_inline_comment(markdown, math.restore(event), &range);
        if hidden.active() {
            if let Event::Html(value) | Event::InlineHtml(value) = event {
                append_html(&mut output, &value, &mut hidden);
            }
            continue;
        }
        match &event {
            Event::Start(Tag::Image { dest_url, title, .. }) => { image = Some((dest_url.to_string(), title.to_string(), String::new())); continue; }
            Event::Text(text) | Event::Code(text) if image.is_some() => { image.as_mut().unwrap().2.push_str(text); continue; }
            Event::End(TagEnd::Image) => {
                if let Some((url, title, alt)) = image.take().filter(|(url, _, _)| safe_image(url)) {
                    output.push_str(&format!("<img src=\"{}\" alt=\"{}\" title=\"{}\">",
                        html_escape::encode_double_quoted_attribute(&url), html_escape::encode_double_quoted_attribute(&alt), html_escape::encode_double_quoted_attribute(&title)));
                }
                continue;
            }
            _ if image.is_some() => continue,
            _ => {}
        }
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => output.push_str("<p>"),
                Tag::Heading { level, .. } => output.push_str(&format!("<h{}>", level as u8)),
                Tag::Strong => output.push_str("<strong>"), Tag::Emphasis => output.push_str("<em>"),
                Tag::Strikethrough => output.push_str("<del>"), Tag::BlockQuote(_) => output.push_str("<blockquote>"),
                Tag::CodeBlock(_) => output.push_str("<pre><code>"),
                Tag::List(start) => output.push_str(&start.map_or("<ul>".into(), |n| format!("<ol start=\"{n}\">"))),
                Tag::Item => output.push_str("<li>"), Tag::Table(_) => output.push_str("<table>"),
                Tag::TableHead => output.push_str("<thead><tr>"), Tag::TableRow => output.push_str("<tr>"), Tag::TableCell => output.push_str("<td>"),
                Tag::Link { dest_url, .. } => output.push_str(&format!("<a href=\"{}\">", html_escape::encode_double_quoted_attribute(if safe_url(&dest_url) { dest_url.as_ref() } else { "" }))),
                _ => {}
            },
            Event::End(tag) => output.push_str(&match tag {
                TagEnd::Paragraph => "</p>".into(), TagEnd::Heading(level) => format!("</h{}>", level as u8),
                TagEnd::Strong => "</strong>".into(), TagEnd::Emphasis => "</em>".into(), TagEnd::Strikethrough => "</del>".into(),
                TagEnd::BlockQuote(_) => "</blockquote>".into(), TagEnd::CodeBlock => "</code></pre>".into(),
                TagEnd::List(true) => "</ol>".into(), TagEnd::List(false) => "</ul>".into(), TagEnd::Item => "</li>".into(),
                TagEnd::Table => "</table>".into(), TagEnd::TableHead => "</tr></thead>".into(), TagEnd::TableRow => "</tr>".into(), TagEnd::TableCell => "</td>".into(),
                TagEnd::Link => "</a>".into(), _ => String::new()
            }),
            Event::Text(text) => output.push_str(&html_escape::encode_text(&text)),
            Event::InlineMath(ref text) | Event::DisplayMath(ref text) => {
                let (tag, class) = if matches!(event, Event::DisplayMath(_)) { ("div", "math-block") } else { ("span", "math-inline") };
                let source = html_escape::encode_double_quoted_attribute(&markdown[range])
                    .replace('\r', "&#13;").replace('\n', "&#10;");
                output.push_str(&format!("<{tag} class=\"{class}\" data-tex=\"{}\" data-nomo-math-source=\"{source}\">{}</{tag}>",
                    html_escape::encode_double_quoted_attribute(text), html_escape::encode_text(text)));
            }
            Event::Code(text) => output.push_str(&format!("<code>{}</code>", html_escape::encode_text(&text))),
            Event::SoftBreak | Event::HardBreak => output.push_str("<br>"),
            Event::Rule => output.push_str("<hr>"),
            Event::TaskListMarker(done) => output.push_str(if done { "☑ " } else { "☐ " }),
            Event::Html(value) | Event::InlineHtml(value) => append_html(&mut output, &value, &mut hidden),
            _ => {}
        }
    }
    output
}

/// 不执行外部 HTML；仅保留编辑器支持的文本、结构与安全链接。
pub(super) fn sanitize_html(input: &str) -> String {
    let mut output = String::new();
    append_html(&mut output, input, &mut HiddenHtml::default());
    output
}

fn append_html(output: &mut String, input: &str, hidden: &mut HiddenHtml) {
    let mut at = 0;
    while at < input.len() {
        if input[at..].starts_with("<!--") {
            at = input[at..].find("-->").map_or(input.len(), |n| at + n + 3); continue;
        }
        if let Some(tag) = super::nomo_syntax::html_tag(input, at) {
            at = tag.end;
            if hidden.consume(&tag) { continue; }
            if tag.name == "input" && tag.attrs.get("type").is_some_and(|v| v.eq_ignore_ascii_case("checkbox")) {
                output.push_str(if tag.attrs.contains_key("checked") { "☑ " } else { "☐ " });
                continue;
            }
            if !output_tag(&tag.name) { continue; }
            if tag.closing { output.push_str(&format!("</{}>", tag.name)); continue; }
            output.push('<'); output.push_str(&tag.name);
            if tag.name == "table" { output.push_str(" data-nomo-table=\"semantic\""); }
            let css = super::html_style::safe_tag_style(&tag, None);
            if !css.is_empty() { output.push_str(&format!(" style=\"{}\"", html_escape::encode_double_quoted_attribute(&css))); }
            for (key, value) in &tag.attrs {
                if key == "style" { continue; }
                if matches!(key.as_str(), "width" | "height") && matches!(tag.name.as_str(), "img" | "table" | "col" | "th" | "td") {
                    if let Some(value) = image_dimension(value) { output.push_str(&format!(" {key}=\"{value}\"")); }
                    continue;
                }
                if let Some(value) = super::html_style::safe_attribute(&tag.name, key, value) {
                    output.push_str(&format!(" {key}=\"{}\"", html_escape::encode_double_quoted_attribute(&value)));
                    continue;
                }
                if (matches!(key.as_str(), "rowspan" | "colspan" | "start" | "span") && value.parse::<u16>().is_ok())
                    || (key == "href" && tag.name == "a" && safe_url(value))
                    || (tag.name == "img" && ((key == "src" && safe_image(value)) || matches!(key.as_str(), "alt" | "title")))
                    || (key == "data-colwidth" && value.len() <= 512 && value.split(',').all(|n| n.parse::<u16>().is_ok()))
                    || (key == "valign" && matches!(value.as_str(), "top" | "middle" | "bottom" | "baseline"))
                    || (key == "class" && matches!(value.as_str(), "math-inline" | "math-block"))
                    || (matches!(key.as_str(), "data-tex" | "data-nomo-math-source")
                        && matches!(tag.attrs.get("class").map(String::as_str), Some("math-inline" | "math-block")))
                    || (matches!(key.as_str(), "align" | "data-align") && (matches!(value.as_str(), "left" | "center" | "right") || tag.name == "img" && image_align(value))) {
                    let key = match (tag.name.as_str(), key.as_str()) {
                        ("th" | "td", "align") => "data-align",
                        ("img" | "p" | "div", "data-align") => "align",
                        _ => key.as_str(),
                    };
                    output.push_str(&format!(" {key}=\"{}\"", html_escape::encode_double_quoted_attribute(value)));
                }
            }
            output.push('>');
            if tag.self_closing && !matches!(tag.name.as_str(), "img" | "br" | "hr" | "wbr" | "col") {
                output.push_str(&format!("</{}>", tag.name));
            }
        } else {
            let step = input[at..].chars().next().unwrap().len_utf8();
            let end = input[at + step..].find('<').map_or(input.len(), |n| at + step + n);
            if !hidden.active() { output.push_str(&html_escape::encode_text(&html_escape::decode_html_entities(&input[at..end]))); }
            at = end;
        }
    }
}

pub(super) fn literal(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '[' => output.push_str("&#91;"),
            ']' => output.push_str("&#93;"),
            _ => {
                if "\\`*_~^<>$#|!+-.".contains(ch) { output.push('\\'); }
                output.push(ch);
            }
        }
    }
    output
}

pub(super) fn literal_paragraphs(text: &str) -> String {
    let text = literal(text);
    let lines: Vec<_> = text.split('\n').collect();
    let mut output = String::with_capacity(text.len());
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            if !lines[i - 1].trim_end_matches('\r').is_empty() && !line.trim_end_matches('\r').is_empty() { output.push_str("  "); }
            output.push('\n');
        }
        output.push_str(line.trim_end_matches('\r'));
    }
    output
}

#[derive(Clone, Copy)]
struct HtmlList {
    ordered: bool,
    next_index: usize,
    content_indent: usize,
    in_item: bool,
    item_started: bool,
    item_para_closed: bool,
}

// 输入已经过 sanitize_html。先去掉高亮标签，再解码一次，避免误删代码里的 &lt;span&gt;。
fn code_text(raw: &str) -> String {
    let mut text = String::with_capacity(raw.len());
    let mut at = 0;
    while at < raw.len() {
        if let Some(tag) = super::nomo_syntax::html_tag(raw, at) {
            if tag.name == "br" && !tag.closing { text.push('\n'); }
            at = tag.end;
        } else {
            let step = raw[at..].chars().next().unwrap().len_utf8();
            let end = raw[at + step..].find('<').map_or(raw.len(), |n| at + step + n);
            text.push_str(&html_escape::decode_html_entities(&raw[at..end]));
            at = end;
        }
    }
    text
}

pub(super) fn from_html(input: &str) -> String {
    let input = sanitize_html(input);
    let mut output = String::new(); let mut at = 0; let mut links = Vec::new();
    let mut lists: Vec<HtmlList> = Vec::new();
    // 仅在外部粘贴时消除无样式和空的行内包装，内部片段先由 from_rich_clipboard 原样恢复。
    let mut wrappers: Vec<(String, usize, usize)> = Vec::new();
    let mut preserved: Option<(String, usize, bool)> = None;
    let mut overflow = 0usize;
    let ensure_item_content = |lists: &mut [HtmlList], output: &mut String| {
        if let Some(list) = lists.last_mut().filter(|l| l.in_item) {
            if list.item_para_closed {
                if !output.ends_with('\n') { output.push('\n'); }
                output.push('\n');
                output.push_str(&" ".repeat(list.content_indent));
                list.item_para_closed = false;
            }
            list.item_started = true;
        }
    };
    while at < input.len() {
        if let Some(tag) = super::nomo_syntax::html_tag(&input, at) {
            let start = at; at = tag.end;
            // 对齐和样式不能用 Markdown 无损表达时保留这段已清洗的 HTML。
            // 单向计数同名嵌套，避免查找闭标签时反复扫描粘贴内容。
            if let Some((name, depth, block)) = &mut preserved {
                output.push_str(&input[start..at]);
                if tag.name == *name {
                    if tag.closing { *depth -= 1; } else { *depth += 1; }
                    if *depth == 0 {
                        if *block { output.push_str("\n\n"); }
                        preserved = None;
                    }
                }
                continue;
            }
            if !tag.closing && matches!(tag.attrs.get("class").map(String::as_str), Some("math-inline" | "math-block")) {
                if let Some(tex) = tag.attrs.get("data-tex") {
                    if let Some(length) = input[at..].find(&format!("</{}>", tag.name)) {
                        let display = tag.attrs.get("class").is_some_and(|c| c == "math-block");
                        if !display { ensure_item_content(&mut lists, &mut output); }
                        if let Some(source) = tag.attrs.get("data-nomo-math-source").filter(|source| {
                            let math = super::nomo_syntax::project_math(source, CLIPBOARD_MARKDOWN);
                            Parser::new_ext(math.as_ref(), CLIPBOARD_MARKDOWN).into_offset_iter().any(|(event, range)| {
                                range == (0..source.len()) && match math.restore(event) {
                                    Event::InlineMath(body) => !display && body.as_ref() == tex,
                                    Event::DisplayMath(body) => display && body.as_ref() == tex,
                                    _ => false,
                                }
                            })
                        }) {
                            output.push_str(source);
                        } else if display {
                            output.push_str(&format!("\n\n$$\n{tex}\n$$\n\n"));
                        } else {
                            output.push_str(&format!("${tex}$"));
                        }
                        at += length + tag.name.len() + 3;
                        continue;
                    }
                }
            }
            match tag.name.as_str() {
                "table" if !tag.closing => {
                    if let Some(end) = input[at..].find("</table>") {
                        let end = at + end + 8;
                        output.push_str("\n\n"); output.push_str(&normalize_table(&input[start..end])); output.push_str("\n\n"); at = end;
                    }
                }
                "ul" | "ol" => {
                    if tag.closing {
                        lists.pop();
                        if lists.is_empty() {
                            if !output.is_empty() && !output.ends_with("\n\n") {
                                if !output.ends_with('\n') { output.push('\n'); }
                                output.push('\n');
                            }
                        } else if let Some(parent) = lists.last_mut().filter(|l| l.in_item) {
                            parent.item_started = true;
                            parent.item_para_closed = true;
                        }
                    } else {
                        if lists.is_empty() {
                            if !output.is_empty() && !output.ends_with("\n\n") {
                                if !output.ends_with('\n') { output.push('\n'); }
                                output.push('\n');
                            }
                        } else {
                            if let Some(parent) = lists.last_mut().filter(|l| l.in_item) {
                                parent.item_started = true;
                                parent.item_para_closed = false;
                            }
                            if !output.is_empty() && !output.ends_with('\n') { output.push('\n'); }
                        }
                        let start_index = tag.attrs.get("start").and_then(|s| s.trim().parse::<usize>().ok()).unwrap_or(1);
                        lists.push(HtmlList {
                            ordered: tag.name == "ol",
                            next_index: start_index,
                            content_indent: 0,
                            in_item: false,
                            item_started: false,
                            item_para_closed: false,
                        });
                    }
                }
                "p" | "div" | "center" | "details" | "figure" if !tag.closing
                    && (matches!(tag.name.as_str(), "center" | "details" | "figure") || tag.attrs.contains_key("style") || tag.attrs.contains_key("align")) => {
                    if !output.is_empty() && !output.ends_with("\n\n") { output.push_str("\n\n"); }
                    output.push_str(&input[start..at]);
                    preserved = Some((tag.name, 1, true));
                }
                "a" | "b" | "strong" | "em" | "i" | "s" | "strike" | "del" if !tag.closing && tag.attrs.contains_key("style") => {
                    ensure_item_content(&mut lists, &mut output);
                    output.push_str(&input[start..at]);
                    preserved = Some((tag.name, 1, false));
                }
                "p" | "div" if lists.last().is_some_and(|l| l.in_item) => {
                    if tag.closing {
                        if let Some(list) = lists.last_mut() && list.item_started {
                            list.item_para_closed = true;
                        }
                    } else if let Some(list) = lists.last_mut().filter(|l| l.item_started) {
                        if !output.ends_with('\n') { output.push('\n'); }
                        output.push('\n');
                        output.push_str(&" ".repeat(list.content_indent));
                        list.item_para_closed = false;
                    }
                }
                "p" | "div" | "section" | "article" | "header" | "footer" | "blockquote" | "dt" | "dd" => {
                    if !output.ends_with("\n\n") && !output.is_empty() { output.push_str("\n\n"); }
                    if tag.name == "blockquote" && !tag.closing { output.push_str("> "); }
                }
                "br" => { ensure_item_content(&mut lists, &mut output); output.push_str("<br>"); }
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => { if tag.closing { output.push_str("\n\n"); } else { output.push_str(&format!("\n\n{} ", "#".repeat(tag.name.as_bytes()[1] as usize - b'0' as usize))); } }
                "strong" | "b" => { if !tag.closing { ensure_item_content(&mut lists, &mut output); } output.push_str("**"); }
                "em" | "i" => { if !tag.closing { ensure_item_content(&mut lists, &mut output); } output.push('*'); }
                "s" | "strike" | "del" => { if !tag.closing { ensure_item_content(&mut lists, &mut output); } output.push_str("~~"); }
                "u" | "ins" | "mark" | "sub" | "sup" | "kbd" | "small" | "big" | "wbr" => {
                    if !tag.closing { ensure_item_content(&mut lists, &mut output); }
                    output.push_str(&input[start..at]);
                }
                "font" | "span" => {
                    if tag.closing {
                        if overflow > 0 { overflow -= 1; }
                        else if wrappers.last().is_some_and(|(name, _, _)| name == &tag.name) {
                            let (_, before, content) = wrappers.pop().unwrap();
                            if output.len() == content { output.truncate(before); }
                            else if before < content { output.push_str(&input[start..at]); }
                        }
                    } else if wrappers.len() >= 64 || overflow > 0 { overflow += 1; }
                    else {
                        let before = output.len();
                        if !tag.attrs.is_empty() {
                            ensure_item_content(&mut lists, &mut output);
                            output.push_str(&input[start..at]);
                        }
                        wrappers.push((tag.name, before, output.len()));
                    }
                }
                "pre" if !tag.closing => {
                    if let Some(length) = input[at..].find("</pre>") {
                        let text = code_text(&input[at..at + length]);
                        let fence = "`".repeat((text.split(|c| c != '`').map(str::len).max().unwrap_or(0) + 1).max(3));
                        let item = lists.last_mut().filter(|list| list.in_item);
                        let indent = item.as_ref().map_or_else(String::new, |list| " ".repeat(list.content_indent));
                        if let Some(list) = item {
                            if list.item_started {
                                if !output.ends_with('\n') { output.push('\n'); }
                                output.push('\n');
                                output.push_str(&indent);
                            }
                            list.item_started = true;
                            list.item_para_closed = true;
                        } else if !output.is_empty() && !output.ends_with("\n\n") {
                            if !output.ends_with('\n') { output.push('\n'); }
                            output.push('\n');
                        }
                        output.push_str(&fence);
                        output.push('\n');
                        for line in text.split_inclusive('\n') {
                            output.push_str(&indent);
                            output.push_str(line);
                        }
                        if !text.ends_with('\n') { output.push('\n'); }
                        output.push_str(&indent);
                        output.push_str(&fence);
                        if indent.is_empty() { output.push_str("\n\n"); }
                        at += length + 6;
                    }
                }
                "code" if !tag.closing => {
                    if let Some(length) = input[at..].find("</code>") {
                        ensure_item_content(&mut lists, &mut output);
                        let text = code_text(&input[at..at + length]);
                        output.push_str(&inline_code(&inline_code_breaks(&text)));
                        at += length + 7;
                    }
                }
                "img" if !tag.closing => { ensure_item_content(&mut lists, &mut output); output.push_str(&input[start..at]); }
                "li" => {
                    if tag.closing {
                        if let Some(list) = lists.last_mut() {
                            list.in_item = false;
                            list.item_started = false;
                            list.item_para_closed = false;
                        }
                        if !output.ends_with('\n') { output.push('\n'); }
                    } else {
                        if !output.is_empty() && !output.ends_with('\n') { output.push('\n'); }
                        if let Some((list, parents)) = lists.split_last_mut() {
                            let line_start = output.len();
                            if let Some(parent) = parents.last() {
                                output.push_str(&" ".repeat(parent.content_indent));
                            }
                            if list.ordered {
                                output.push_str(&format!("{}. ", list.next_index));
                                list.next_index += 1;
                            } else {
                                output.push_str("- ");
                            }
                            // 子列表和续段都要对齐当前项正文，编号从 9 到 10 时宽度也会变化。
                            list.content_indent = output.len() - line_start;
                            list.in_item = true;
                            list.item_started = false;
                            list.item_para_closed = false;
                        } else {
                            output.push_str("- ");
                        }
                    }
                }
                "a" if !tag.closing => {
                    ensure_item_content(&mut lists, &mut output);
                    let url = tag.attrs.get("href").filter(|url| !url.is_empty());
                    if url.is_some() { output.push('['); }
                    links.push(url.cloned());
                }
                "a" => if let Some(Some(url)) = links.pop() { output.push_str(&format!("]({})", url.replace('(', "%28").replace(')', "%29"))); },
                "hr" => output.push_str("\n\n---\n\n"),
                _ => {}
            }
        } else {
            let end = input[at..].find('<').map_or(input.len(), |n| at + n);
            if end == at { at += 1; continue; }
            if preserved.is_some() { output.push_str(&input[at..end]); }
            else {
                let raw = &input[at..end];
                let skip_list_whitespace = if let Some(list) = lists.last() {
                    if !list.in_item {
                        raw.trim().is_empty()
                    } else if !list.item_started || list.item_para_closed {
                        raw.trim().is_empty()
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !skip_list_whitespace {
                    let decoded = html_escape::decode_html_entities(raw);
                    let trimmed = if lists.last().is_some_and(|l| l.in_item && (!l.item_started || l.item_para_closed)) {
                        decoded.trim_start_matches(['\r', '\n', ' ', '\t'])
                    } else {
                        decoded.as_ref()
                    };
                    if !trimmed.is_empty() {
                        ensure_item_content(&mut lists, &mut output);
                        output.push_str(&literal(trimmed));
                    }
                }
            }
            at = end;
        }
    }
    output.trim_matches('\n').to_string()
}

fn math_sources(source: &str) -> Vec<&str> {
    if !source.contains('$') && !source.contains(r"\(") && !source.contains(r"\[") {
        return Vec::new();
    }
    let math = super::nomo_syntax::project_math(source, CLIPBOARD_MARKDOWN);
    Parser::new_ext(math.as_ref(), CLIPBOARD_MARKDOWN).into_offset_iter().filter_map(|(event, range)| {
        matches!(event, Event::InlineMath(_) | Event::DisplayMath(_)).then(|| &source[range])
    }).collect()
}

pub(super) fn from_rich_clipboard(text: &str, html: &str) -> String {
    if let Some(source) = super::clipboard_fragment::decode(text, html) { return source; }
    let converted = from_html(html);
    if !converted.is_empty() {
        let sources = math_sources(text);
        if sources.is_empty() {
            return converted;
        }
        let mut retained = math_sources(&converted).into_iter();
        // External rich text can discard TeX source that is still present in text/plain.
        if sources.into_iter().all(|source| retained.any(|candidate| candidate == source)) {
            return converted;
        }
    }
    text.to_owned()
}

fn url_scheme_len(text: &str) -> Option<usize> {
    let prefix = text.as_bytes();
    if prefix.len() >= 8 && prefix[..8].eq_ignore_ascii_case(b"https://") {
        Some(8)
    } else if prefix.len() >= 7 && prefix[..7].eq_ignore_ascii_case(b"http://") {
        Some(7)
    } else {
        None
    }
}

fn is_url_stop_char(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(
            c,
            '<' | '>' | '"' | '\'' | '\\' | '`' | '，' | '。' | '！' | '？' | '；' | '：' | '、'
                | '（' | '）' | '【' | '】' | '《' | '》' | '“' | '”' | '‘' | '’' | '「' | '」' | '『' | '』'
        )
}

fn scan_bare_url_end(text: &str, start: usize) -> Option<usize> {
    let scheme_len = url_scheme_len(&text[start..])?;
    let host_start = start + scheme_len;
    let mut end = host_start;
    let mut paren_depth = 0usize;
    for (rel, c) in text[host_start..].char_indices() {
        if is_url_stop_char(c) {
            break;
        }
        if c == '(' {
            paren_depth += 1;
        } else if c == ')' {
            if paren_depth == 0 {
                break;
            }
            paren_depth -= 1;
        }
        end = host_start + rel + c.len_utf8();
    }
    while end > host_start {
        let last = text[host_start..end].chars().next_back()?;
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?')
            || (last == ')' && paren_depth == 0 && !text[host_start..end].contains('('))
        {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    let host = text[host_start..end].split(['/', '?', '#']).next().unwrap_or("");
    (!host.is_empty() && host.bytes().any(|b| b.is_ascii_alphanumeric())).then_some(end)
}

/// 判断整段文本（去首尾空白后）是否恰好是单个合法 http(s) URL。
pub(super) fn single_url(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.contains(['\n', '\r']) {
        return None;
    }
    let end = scan_bare_url_end(trimmed, 0)?;
    (end == trimmed.len()).then_some(trimmed)
}

/// 将粘贴文本中的裸 `http(s)://` URL 转为标准 Markdown 链接 `[url](url)`，
/// 同时跳过代码块、行内代码、HTML 标签属性及已有的 Markdown 链接/引用语法。
pub(super) fn autolink_urls(text: &str) -> String {
    if !text.as_bytes().windows(4).any(|w| w.eq_ignore_ascii_case(b"http")) {
        return text.to_owned();
    }
    let mut output = String::with_capacity(text.len());
    let mut at = 0usize;
    // 围栏可以紧跟列表标记，也可能按多层列表缩进。仅含网址和围栏时解析粘贴片段，
    // 按实际范围跳过代码块，避免把列表里的闭围栏误作下一个代码块的开头。
    if text.contains("```") || text.contains("~~~") {
        for (event, range) in Parser::new_ext(text, CLIPBOARD_MARKDOWN).into_offset_iter() {
            if !matches!(event, Event::Start(Tag::CodeBlock(_))) { continue; }
            append_autolinked(&mut output, &text[at..range.start]);
            output.push_str(&text[range.clone()]);
            at = range.end;
        }
    }
    append_autolinked(&mut output, &text[at..]);
    output
}

fn append_autolinked(output: &mut String, text: &str) {
    let mut at = 0usize;
    let mut inline_ticks: Option<usize> = None;
    let mut line_start = true;
    let bytes = text.as_bytes();
    while at < text.len() {
        if line_start {
            let line_end = text[at..].find('\n').map_or(text.len(), |n| at + n + 1);
            let line = &text[at..line_end];
            let indent = line.bytes().take_while(|&b| b == b' ').count();
            if inline_ticks.is_none() && indent <= 3 && line.as_bytes().get(indent) == Some(&b'[') {
                // 跳过 Markdown 引用链接定义行（如 `[ref]: https://example.com`）。
                if let Some(colon) = line.find("]:")
                    && !line[..colon].contains('\n')
                {
                    output.push_str(line);
                    at = line_end;
                    continue;
                }
            }
            line_start = false;
        }
        let b = bytes[at];
        if b == b'\n' {
            output.push('\n');
            at += 1;
            line_start = true;
            continue;
        }
        if b == b'`' {
            let run = bytes[at..].iter().take_while(|&&c| c == b'`').count();
            output.push_str(&text[at..at + run]);
            at += run;
            if inline_ticks == Some(run) {
                inline_ticks = None;
            } else if inline_ticks.is_none() {
                inline_ticks = Some(run);
            }
            continue;
        }
        if inline_ticks.is_some() {
            let ch = text[at..].chars().next().unwrap();
            output.push(ch);
            at += ch.len_utf8();
            continue;
        }
        // 跳过 HTML 标签或已有尖括号自动链接 `<...>`
        if b == b'<' {
            if let Some(close) = text[at + 1..].find('>') {
                let inner = &text[at + 1..at + 1 + close];
                if !inner.contains('\n') && (inner.starts_with('/') || inner.starts_with('!') || inner.starts_with(|c: char| c.is_ascii_alphabetic())) {
                    output.push_str(&text[at..=at + 1 + close]);
                    at += close + 2;
                    continue;
                }
            }
        }
        // 跳过 Markdown 行内链接/图片目标 `](...)`
        if b == b']' && bytes.get(at + 1) == Some(&b'(') {
            let mut cursor = at + 2;
            let mut depth = 1usize;
            while cursor < text.len() && depth > 0 {
                match bytes[cursor] {
                    b'\\' if cursor + 1 < text.len() => cursor += 2,
                    b'(' => { depth += 1; cursor += 1; }
                    b')' => { depth -= 1; cursor += 1; }
                    b'\n' => break,
                    _ => cursor += 1,
                }
            }
            if depth == 0 {
                output.push_str(&text[at..cursor]);
                at = cursor;
                continue;
            }
        }
        let prev_boundary = at == 0 || !text[..at].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '<');
        if prev_boundary && let Some(end) = scan_bare_url_end(text, at) {
            let url = &text[at..end];
            let escaped = url.replace('(', "%28").replace(')', "%29");
            output.push('[');
            output.push_str(url);
            output.push_str("](");
            output.push_str(&escaped);
            output.push(')');
            at = end;
            continue;
        }
        let ch = text[at..].chars().next().unwrap();
        output.push(ch);
        at += ch.len_utf8();
    }
}

fn normalize_table(input: &str) -> String {
    // 含列组、标题或分区的表格不能挪入 tbody，否则标题与宽度会丢失。
    if input.contains("<caption") || input.contains("<col") || input.contains("<tfoot") { return input.to_owned(); }
    let mut output = String::from("<table data-nomo-table=\"semantic\"><tbody>");
    let mut at = 0;
    while at < input.len() {
        if let Some(tag) = super::nomo_syntax::html_tag(input, at) {
            let start = at; at = tag.end;
            match tag.name.as_str() {
                "table" | "tbody" | "thead" | "tfoot" => {}
                "td" | "th" if !tag.closing => {
                    output.push_str(&input[start..at]);
                    let close = format!("</{}>", tag.name);
                    if let Some(length) = input[at..].find(&close) {
                        let content = input[at..at + length].trim();
                        if content.starts_with("<p>") || content.starts_with("<p ") { output.push_str(content); }
                        else { output.push_str("<p>"); output.push_str(content); output.push_str("</p>"); }
                        output.push_str(&close); at += length + close.len();
                    }
                }
                _ => output.push_str(&input[start..at]),
            }
        } else {
            let step = input[at..].chars().next().unwrap().len_utf8();
            let end = input[at + step..].find('<').map_or(input.len(), |n| at + step + n);
            if !input[at..end].trim().is_empty() { output.push_str(&input[at..end]); }
            at = end;
        }
    }
    output.push_str("</tbody></table>");
    output
}
