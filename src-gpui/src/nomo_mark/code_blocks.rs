//! 代码块原位编辑：只处理当前窗口的围栏和局部补丁，历史仍由文档会话持有。
use super::{commands::{self, EditIntent, EditResult}, mapping::local_range, parse::ParsedWindow, protocol::*};
use std::{borrow::Cow, ops::Range};

pub(crate) const LANGUAGES: &[(&str, &str, &[&str])] = &[
    ("Plain Text", "text", &["plaintext", "txt"]), ("JavaScript", "javascript", &["js"]),
    ("TypeScript", "typescript", &["ts"]), ("HTML", "html", &[]), ("CSS", "css", &[]),
    ("JSON", "json", &[]), ("Markdown", "markdown", &["md"]), ("Python", "python", &["py"]),
    ("Java", "java", &[]), ("Shell", "shell", &["sh", "bash"]), ("SQL", "sql", &[]),
    ("YAML", "yaml", &["yml"]), ("Diff", "diff", &[]), ("Mermaid", "mermaid", &[]),
    ("XML", "xml", &[]), ("C", "c", &[]), ("C++", "cpp", &["c++"]), ("C#", "csharp", &["cs", "c#"]),
    ("Go", "go", &["golang"]), ("Rust", "rust", &["rs"]), ("Ruby", "ruby", &["rb"]),
    ("PHP", "php", &[]), ("Swift", "swift", &[]), ("Kotlin", "kotlin", &["kt"]),
    ("Dart", "dart", &[]), ("Lua", "lua", &[]), ("R", "r", &[]), ("Scala", "scala", &[]),
    ("Bash", "bash", &[]), ("PowerShell", "powershell", &["ps"]), ("TOML", "toml", &[]),
    ("INI", "ini", &[]), ("GraphQL", "graphql", &["gql"]), ("Docker", "docker", &["dockerfile"]),
];

pub(crate) fn language_label(value: &str) -> &str {
    if value.is_empty() { return "code"; }
    LANGUAGES.iter().find(|(_, name, aliases)| name.eq_ignore_ascii_case(value)
        || aliases.iter().any(|alias| alias.eq_ignore_ascii_case(value))).map_or(value, |entry| entry.0)
}

pub(super) fn language_matches(entry: &(&str, &str, &[&str]), query: &str) -> bool {
    entry.0.to_ascii_lowercase().contains(query) || entry.1.contains(query)
        || entry.2.iter().any(|alias| alias.contains(query))
}

pub(super) struct FencedCode {
    pub source: usize,
    pub opening: Range<usize>,
    pub language: Range<usize>,
    pub body: Range<usize>,
    closing: Option<Range<usize>>,
    container: Range<usize>,
    header_only: bool,
}

impl FencedCode {
    pub fn at(parsed: &ParsedWindow, at: usize) -> Option<Self> {
        let node = parsed.nodes.iter().find(|node| node.kind == "code" && node.source.start <= at && at <= node.source.end)?;
        let source = &*parsed.source;
        let raw = &source[node.source.clone()];
        if let Some(slice) = parsed.context.code_slice.as_ref().filter(|s| s.preceding_bytes > 0) {
            let body = parsed.events.iter().find_map(|(event, range)| matches!(event, pulldown_cmark::Event::Text(_)).then(|| range.clone()))?;
            // 开围栏属于另一页，此处只接受真实代码正文上的局部编辑。
            return Some(Self { source: 0, opening: 0..0, language: 0..0, body, closing: None, container: 0..0,
                header_only: false }).filter(|code| slice.continues || code.body.contains(&at) || at == code.body.end);
        }
        let first_end = raw.find('\n').unwrap_or(raw.len());
        let first = raw[..first_end].trim_end_matches('\r');
        let indent = first.len() - first.trim_start().len();
        let marker = *first.as_bytes().get(indent)?;
        if !matches!(marker, b'`' | b'~') { return None; }
        let count = first.as_bytes()[indent..].iter().take_while(|b| **b == marker).count();
        if count < 3 { return None; }
        let opening = node.source.start + indent..node.source.start + indent + count;
        let info = &first[indent + count..];
        let language_start = opening.end + info.len() - info.trim_start().len();
        let language_end = language_start + info.trim_start().split_whitespace().next().unwrap_or("").len();
        let mut body_start = (node.source.start + first_end + 1).min(node.source.end);
        let trimmed_end = node.source.start + raw.trim_end_matches(['\r', '\n']).len();
        let last_start = commands::line_start(source, trimmed_end);
        let last = &source[last_start..trimmed_end];
        // 引用／列表中的围栏前缀属于容器，不随语言和正文修改。
        let prefix = last.len() - last.trim_start_matches([' ', '\t', '>']).len();
        let tail = last[prefix..].trim_end();
        let closing = (last_start >= body_start && tail.len() >= count
            && tail.bytes().all(|b| b == marker)).then_some(last_start + prefix..last_start + prefix + tail.len());
        if at == node.source.end && closing.is_some() { return None; }
        let body_end = if closing.is_some() && last_start > body_start {
            let end = last_start - 1;
            if source[..end].ends_with('\r') { end - 1 } else { end }
        } else if let Some(close) = &closing { body_start = close.start; body_start } else { node.source.end };
        let container = closing.as_ref().map(|close| commands::line_start(source, close.start)..close.start)
            .unwrap_or_else(|| {
                // 首个 Enter 前正文尚不存在；容器前缀只能取开围栏之前的部分。
                if first_end == raw.len() { return commands::line_start(source, opening.start)..opening.start; }
                let first_text = parsed.events.iter().find_map(|(event, span)| {
                    (matches!(event, pulldown_cmark::Event::Text(_)) && body_start <= span.start && span.start <= body_end).then_some(span.start)
                }).unwrap_or(body_start);
                commands::line_start(source, first_text)..first_text
            });
        if body_start < body_end && source[body_start..body_end].starts_with(&source[container.clone()]) {
            body_start += container.len();
        }
        Some(Self { source: node.source.start, opening, language: language_start..language_end, body: body_start..body_end, closing, container, header_only: first_end == raw.len() })
    }

    fn contains(&self, range: &Range<usize>) -> bool {
        !self.header_only && self.body.start <= range.start && range.end <= self.body.end
    }

    fn continuation_prefix<'a>(&self, source: &'a str) -> Cow<'a, str> {
        let prefix = &source[self.container.clone()];
        if self.header_only && prefix.bytes().any(|b| !matches!(b, b'>' | b' ' | b'\t')) {
            // 第一行可能以列表项开头；续行保留缩进宽度，不再生成列表标记。
            Cow::Owned(prefix.chars().map(|c| if matches!(c, '>' | '\t') { c } else { ' ' }).collect())
        } else { Cow::Borrowed(prefix) }
    }

    pub(super) fn closing_suffix(&self, source: &str) -> Option<String> {
        if self.closing.is_some() { return None; }
        let eol = commands::line_ending(source, self.body.end);
        let separator = if source[..self.body.end].ends_with('\n') { "" } else { eol };
        Some(format!("{separator}{}{}", self.continuation_prefix(source), &source[self.opening.clone()]))
    }
}

pub(super) fn input_prefix<'a>(parsed: &'a ParsedWindow, range: &Range<usize>) -> &'a str {
    FencedCode::at(parsed, range.start).filter(|code| code.contains(range))
        .map_or("", |code| &parsed.source[code.container])
}

pub(super) fn body_selection(parsed: &ParsedWindow, selection: DocumentSelection) -> Option<DocumentSelection> {
    use pulldown_cmark::{CodeBlockKind, Event, Tag};
    let base = parsed.identity.from_byte;
    let range = local_range(&parsed.source, base, selection.range()).ok()?;
    let body = if let Some((_, span)) = parsed.events.iter().find(|(event, span)|
        matches!(event, Event::Start(Tag::CodeBlock(CodeBlockKind::Indented)))
            && span.start <= range.start && range.end <= span.end)
    {
        // 缩进代码的事件从首行正文开始，末行的换行属于块与后文之间的分隔。
        let raw = &parsed.source[span.clone()];
        let text = raw.strip_suffix("\r\n").or_else(|| raw.strip_suffix('\n')).unwrap_or(raw);
        span.start..span.start + text.len()
    } else {
        let code = FencedCode::at(parsed, range.start)?;
        if !code.contains(&range) { return None; }
        code.body
    };
    (range.end <= body.end).then(|| DocumentSelection {
        anchor_byte: base + body.start as u64,
        head_byte: base + body.end as u64,
    })
}

/// 普通文本行开头的第三个反引号建块。保留已有的两字符与后续原文，只插入缺少的部分。
pub(super) fn complete_opening(parsed: &ParsedWindow, at: usize, language: &str) -> Option<EditResult> {
    let source = &parsed.source;
    let start = at.checked_sub(2)?;
    if source.get(start..at) != Some("``") { return None; }
    let prefix = &source[commands::line_start(source, start)..start];
    let mut rest = prefix;
    while let Some(length) = commands::structural_prefix_len(rest) {
        rest = &rest[length..];
    }
    if !rest.bytes().all(|b| b == b' ') || prefix.contains('[') { return None; }
    if rest.len() > 3 && !parsed.nodes.iter().any(|node| node.kind == "item" && node.source.contains(&start)) {
        return None;
    }
    // 围栏、表格、HTML、公式及行内代码中的反引号属于其内容。
    if parsed.nodes.iter().any(|node| node.source.contains(&start)
        && !matches!(node.kind, "paragraph" | "quote" | "list" | "item"))
        || !parsed.events.iter().any(|(event, span)| matches!(event, pulldown_cmark::Event::Text(_))
            && span.start <= start && at <= span.end)
    { return None; }

    let continuation: String = prefix.chars().map(|ch| if ch == '>' || ch.is_whitespace() { ch } else { ' ' }).collect();
    let eol = commands::line_ending(source, at);
    let language = commands::fence_language(language);
    let opening = format!("`{language}{eol}{continuation}");
    let position = parsed.identity.from_byte + at as u64;
    let caret = position + opening.len() as u64;
    let mut inserted_text = format!("{opening}{eol}{continuation}```");
    if !source[at..].is_empty() && !source[at..].starts_with(['\r', '\n']) {
        inserted_text.push_str(eol);
        inserted_text.push_str(&continuation);
    }
    Some(EditResult {
        edits: vec![SourceEdit { from_byte: position, to_byte: position, inserted_text }],
        selection: DocumentSelection::caret(caret),
        template_update: None,
    })
}

/// 输入和键盘命令共用围栏保护；仅扫描本次变化的行，不复制整块正文。
/// 返回开围栏增长的字节数，供 IME 同步标记区间。
pub(super) fn protect_input(parsed: &ParsedWindow, result: &mut EditResult) -> usize {
    let base = parsed.identity.from_byte;
    if parsed.context.code_slice.is_some() { return 0; }
    let Some(first) = result.edits.first() else { return 0; };
    let Some(code) = FencedCode::at(parsed, first.from_byte.saturating_sub(base) as usize) else { return 0; };
    if !result.edits.iter().all(|edit| code.contains(&(edit.from_byte.saturating_sub(base) as usize..edit.to_byte.saturating_sub(base) as usize))) { return 0; }
    let source = &*parsed.source;
    let marker = source.as_bytes()[code.opening.start];
    let mut longest = 0;
    for edit in &mut result.edits {
        let from = (edit.from_byte - base) as usize;
        let to = (edit.to_byte - base) as usize;
        let start = commands::line_start(source, from).max(code.body.start);
        let end = source[to..code.body.end].find('\n').map_or(code.body.end, |n| to + n);
        let mut leading = true;
        let mut run = 0;
        for byte in source[start..from].bytes().chain(edit.inserted_text.bytes()).chain(source[to..end].bytes()) {
            if byte == b'\n' { leading = true; run = 0; }
            else if leading && matches!(byte, b' ' | b'\t' | b'\r' | b'>') && run == 0 { continue; }
            else if leading && byte == marker { run += 1; longest = longest.max(run); }
            else { leading = false; }
        }
        // 空围栏之间没有正文行时，为首次输入补上必要换行，光标仍停在输入之后。
        if code.closing.as_ref().is_some_and(|close| close.start == code.body.end)
            && to == code.body.end && !edit.inserted_text.is_empty() {
            edit.inserted_text.push_str(commands::line_ending(source, from));
            if let Some(close) = &code.closing {
                edit.inserted_text.push_str(&source[commands::line_start(source, close.start)..close.start]);
            }
        }
    }
    if longest < code.opening.len() { return 0; }
    let length = longest + 1;
    let fence = (marker as char).to_string().repeat(length);
    let delta = length - code.opening.len();
    result.edits.push(SourceEdit { from_byte: base + code.opening.start as u64, to_byte: base + code.opening.end as u64, inserted_text: fence.clone() });
    if let Some(closing) = code.closing {
        if closing.len() < length {
            result.edits.push(SourceEdit { from_byte: base + closing.start as u64, to_byte: base + closing.end as u64, inserted_text: fence });
        }
    }
    result.edits.sort_by_key(|edit| edit.from_byte);
    result.selection.anchor_byte += delta as u64;
    result.selection.head_byte += delta as u64;
    delta
}

pub(super) fn apply(parsed: &ParsedWindow, selection: DocumentSelection, intent: &EditIntent) -> Option<Result<EditResult, ControlError>> {
    if !matches!(intent, EditIntent::Replace(_) | EditIntent::Newline | EditIntent::ParagraphBreak
        | EditIntent::SoftBreak | EditIntent::Backspace | EditIntent::Delete | EditIntent::IndentWith { .. }) { return None; }
    let range = local_range(&parsed.source, parsed.identity.from_byte, selection.range()).ok()?;
    let code = FencedCode::at(parsed, range.start)?;
    if code.header_only && range.is_empty() && range.start == code.body.start
        && matches!(intent, EditIntent::Newline | EditIntent::ParagraphBreak | EditIntent::SoftBreak) {
        let text = format!("{}{}", commands::line_ending(&parsed.source, range.start), code.continuation_prefix(&parsed.source));
        return Some(commands::apply(parsed, selection, EditIntent::Replace(text)));
    }
    if !code.contains(&range) { return None; }
    let source = &*parsed.source;
    let base = parsed.identity.from_byte;
    let prefix = &source[code.container.clone()];
    if range.is_empty() && ((matches!(intent, EditIntent::Backspace) && range.start == code.body.start)
        || (matches!(intent, EditIntent::Delete) && range.end == code.body.end)) {
        if let Some(closing) = code.closing.as_ref().filter(|_| source[code.body.clone()].lines()
            .all(|line| line.strip_prefix(prefix).unwrap_or(line).trim().is_empty())) {
            // 只移除完整的空围栏；外层引用／列表前缀和块间换行仍归原容器所有。
            return Some(Ok(EditResult {
                edits: vec![SourceEdit { from_byte: base + code.source as u64, to_byte: base + closing.end as u64, inserted_text: String::new() }],
                selection: DocumentSelection::caret(base + code.source as u64), template_update: None,
            }));
        }
        return Some(Ok(EditResult { edits: Vec::new(), selection, template_update: None }));
    }
    let eol = commands::line_ending(source, range.start);
    let intent = match intent {
        EditIntent::Replace(text) if !prefix.is_empty() && text.contains('\n') =>
            EditIntent::Replace(text.replace('\n', &format!("\n{prefix}"))),
        EditIntent::Newline | EditIntent::ParagraphBreak | EditIntent::SoftBreak => {
            let start = commands::line_start(source, range.start);
            let before = source[start..range.start].strip_prefix(prefix).unwrap_or(&source[start..range.start]);
            let indent = if matches!(intent, EditIntent::SoftBreak) { "" }
                else { &before[..before.len() - before.trim_start_matches([' ', '\t']).len()] };
            EditIntent::Replace(format!("{eol}{prefix}{indent}"))
        }
        _ => intent.clone(),
    };
    // 容器前缀不属于代码正文；合并两行时一并移除它，缩进则从正文起点开始。
    let custom = match &intent {
        EditIntent::IndentWith { outdent, unit } if !prefix.is_empty() => {
            if !matches!(unit.as_str(), "  " | "    " | "\t") { return Some(Err(ControlError::InvalidRange)); }
            let edits: Vec<_> = commands::selected_lines(source, range.clone()).into_iter().map(|line| {
                let start = (line.start + prefix.len()).max(code.body.start).min(code.body.end);
                let text = &source[start..line.end.min(code.body.end).max(start)];
                let trim = if !outdent { 0 } else if text.starts_with('\t') { 1 }
                    else { text.bytes().take_while(|b| *b == b' ').count().min(unit.len()) };
                SourceEdit { from_byte: base + start as u64, to_byte: base + (start + trim) as u64,
                    inserted_text: if *outdent { String::new() } else { unit.clone() } }
            }).collect();
            Some(EditResult { selection: commands::map_selection(selection, &edits), edits, template_update: None })
        }
        EditIntent::Backspace if range.is_empty() && !prefix.is_empty()
            && range.start == commands::line_start(source, range.start) + prefix.len() => {
            let end = commands::line_start(source, range.start) - 1;
            let start = if source[..end].ends_with('\r') { end - 1 } else { end };
            Some(EditResult { edits: vec![SourceEdit { from_byte: base + start as u64, to_byte: selection.head_byte, inserted_text: String::new() }],
                selection: DocumentSelection::caret(base + start as u64), template_update: None })
        }
        EditIntent::Delete if range.is_empty() && !prefix.is_empty() && source[range.start..].starts_with(eol)
            && range.start + eol.len() + prefix.len() <= code.body.end => {
            Some(EditResult { edits: vec![SourceEdit { from_byte: selection.head_byte,
                to_byte: selection.head_byte + (eol.len() + prefix.len()) as u64, inserted_text: String::new() }], selection, template_update: None })
        }
        _ => None,
    };
    Some(custom.map_or_else(|| commands::apply(parsed, selection, intent), Ok).map(|mut result| {
        protect_input(parsed, &mut result);
        result
    }))
}
