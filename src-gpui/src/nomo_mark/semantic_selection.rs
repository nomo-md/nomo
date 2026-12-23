//! 局部语义文字投影与块转换；拆开跨边界的行内格式并保留两侧源码。
use super::{
    commands::{EditIntent, EditResult, line_ending},
    mapping::text_segments,
    parse::{InlineFormat, ParsedWindow},
    protocol::{ControlError, DocumentSelection, SourceEdit},
};
use pulldown_cmark::{Event, TagEnd};
use std::ops::Range;

/// 可见文字的两端可能落在不同格式中。仅修补被完整移除的另一半标记，
/// 单独编辑已展开的星号、链接地址等源码时仍保留原操作。
pub(super) fn balance_cut(parsed: &ParsedWindow, edit: &mut SourceEdit, after: &mut DocumentSelection) {
    if edit.from_byte >= edit.to_byte || parsed.context.source_only { return; }
    let base = parsed.identity.from_byte;
    let original = edit.from_byte;
    let source = &parsed.source;
    let mut before = String::new();
    let mut following = String::new();
    // HTML 文本节点由 html_replacement 负责闭合和转义，不能再套用 Markdown 规则。
    let markdown = || parsed.inline.iter().filter(|span| {
        !span.open.is_empty() && !span.close.is_empty() && !source[span.open.clone()].starts_with('<')
    });
    // 从里向外合并紧邻端点且不再有内容的成对定界符。
    for span in markdown().rev() {
        let start = base + span.content.start as u64;
        let end = base + span.content.end as u64;
        let left = base + span.open.start as u64;
        let right = base + span.close.end as u64;
        if (edit.from_byte == start && edit.to_byte >= right)
            || (edit.to_byte == end && edit.from_byte <= left)
            || (edit.inserted_text.is_empty() && edit.from_byte == start && edit.to_byte == end)
        {
            edit.from_byte = edit.from_byte.min(left);
            edit.to_byte = edit.to_byte.max(right);
        }
    }
    for span in markdown().rev() {
        if base + (span.content.start as u64) < edit.from_byte && edit.from_byte <= base + span.content.end as u64
            && base + span.close.end as u64 <= edit.to_byte {
            before.push_str(&source[span.close.clone()]);
        }
    }
    for span in markdown() {
        if edit.from_byte <= base + span.open.start as u64 && base + span.content.start as u64 <= edit.to_byte
            && edit.to_byte < base + span.content.end as u64 {
            following.push_str(&source[span.open.clone()]);
        }
    }
    // 跨过代码块边界时，保留未选中代码的语言、换行类型和围栏长度。
    for node in parsed.nodes.iter().filter(|n| n.kind == "code") {
        let left = base + node.source.start as u64;
        let right = base + node.source.end as u64;
        let starts_in = left < edit.from_byte && edit.from_byte < right && right <= edit.to_byte;
        let ends_in = edit.from_byte <= left && left < edit.to_byte && edit.to_byte < right;
        if !(starts_in || ends_in) { continue; }
        let Some(code) = super::code_blocks::FencedCode::at(parsed, node.source.start) else { continue; };
        if code.opening.is_empty() || code.closing_suffix(source).is_some() { continue; }
        let body = base + code.body.start as u64..=base + code.body.end as u64;
        if starts_in && body.contains(&edit.from_byte) {
            if edit.from_byte == *body.start() { edit.from_byte = left; }
            else {
                before.push_str(&source[code.body.end..node.source.end]);
                if !before.ends_with('\n') { before.push_str(line_ending(source, code.body.end)); }
            }
        }
        if ends_in && body.contains(&edit.to_byte) {
            if edit.to_byte == *body.end() { edit.to_byte = right; }
            else {
                let line = line_ending(source, code.body.start);
                if !edit.inserted_text.ends_with('\n') && (edit.from_byte != 0 || !edit.inserted_text.is_empty()) {
                    following.push_str(line);
                }
                following.push_str(&source[node.source.start..code.body.start]);
            }
        }
    }
    edit.inserted_text.insert_str(0, &before);
    edit.inserted_text.push_str(&following);
    let shift = |at: u64| at.saturating_sub(original - edit.from_byte) + before.len() as u64;
    *after = DocumentSelection { anchor_byte: shift(after.anchor_byte), head_byte: shift(after.head_byte) };
    // 删除粗体、斜体等的首词或末词后，不能让空格贴到定界符内侧，否则剩余文字会丢失格式。
    if edit.inserted_text.is_empty() {
        for span in markdown().rev().filter(|s| source[s.open.clone()].starts_with(['*', '_', '~'])) {
            let start = base + span.content.start as u64;
            let end = base + span.content.end as u64;
            if edit.from_byte == start && edit.to_byte < end {
                let rest = &source[(edit.to_byte - base) as usize..span.content.end];
                let spaces = rest.len() - rest.trim_start_matches([' ', '\t']).len();
                if spaces == 0 || spaces == rest.len() { continue; }
                edit.from_byte = base + span.open.start as u64;
                edit.to_byte += spaces as u64;
                edit.inserted_text.push_str(&rest[..spaces]);
                edit.inserted_text.push_str(&source[span.open.clone()]);
                *after = DocumentSelection::caret(edit.from_byte);
                break;
            }
            if edit.to_byte == end && start < edit.from_byte {
                let rest = &source[span.content.start..(edit.from_byte - base) as usize];
                let keep = rest.trim_end_matches([' ', '\t']).len();
                if keep == 0 || keep == rest.len() { continue; }
                edit.from_byte = start + keep as u64;
                edit.to_byte = base + span.close.end as u64;
                edit.inserted_text.push_str(&source[span.close.clone()]);
                edit.inserted_text.push_str(&rest[keep..]);
                *after = DocumentSelection::caret(edit.from_byte + edit.inserted_text.len() as u64);
                break;
            }
        }
    }
}

/// 跨片段替换只检查起点和终点所在的结构组。全选不需要解析任何额外片段。
pub(super) fn balance_session_cut(
    port: &super::native_port::NativeWindowPort, revision: u64, total: u64, request: &super::session_window::WindowRequest,
    edit: &mut SourceEdit, after: &mut DocumentSelection,
) -> Result<(), ControlError> {
    if edit.from_byte >= edit.to_byte { return Ok(()); }
    let mut last_end = 0;
    for at in [edit.from_byte, edit.to_byte] {
        if at == 0 || at >= total || at <= last_end { continue; }
        request.check()?;
        let loaded = port.load_nearby_group(revision, at, request)?;
        last_end = loaded.input.to_byte;
        let parsed = ParsedWindow::parse(loaded.input, "selection-edges", 0, loaded.context)?;
        balance_cut(&parsed, edit, after);
    }
    request.check()
}

#[test]
fn selection_edges_preserve_format_across_groups_and_restore_the_original_direction() {
    use super::{native_port::NativeWindowPort, protocol::DocumentTransaction, session_window::WindowRequest};
    let dir = tempfile::tempdir().unwrap();
    let source = format!("**left**\n\n{}[right](url) end", "paragraph\n\n".repeat(130));
    let port = NativeWindowPort::open(dir.path().into(), "edges".into(), None, Some(source.clone())).unwrap();
    let request = WindowRequest::default();
    let selection = DocumentSelection { anchor_byte: source.find("ght").unwrap() as u64, head_byte: 4 };
    let mut edit = SourceEdit { from_byte: selection.head_byte, to_byte: selection.anchor_byte, inserted_text: "你".into() };
    let mut after = DocumentSelection::caret(7);
    balance_session_cut(&port, 0, source.len() as u64, &request, &mut edit, &mut after).unwrap();
    assert_eq!(edit.inserted_text, "**你[");
    assert_eq!(after, DocumentSelection::caret(9));
    let revision = port.submit(DocumentTransaction {
        base_revision: 0, operation_id: "edges".into(), history_group_id: "edges".into(),
        edits: vec![edit], selection_before: selection, selection_after: after, template_update: None,
    }).unwrap();
    let expected = "**le**你[ght](url) end";
    assert_eq!(port.copy_range(revision, 0..expected.len() as u64).unwrap(), expected);
    let (revision, restored) = port.history(revision, false).unwrap();
    assert_eq!(restored, Some(selection));
    assert_eq!(port.copy_range(revision, 0..source.len() as u64).unwrap(), source);
}

pub(super) fn selected_text(parsed: &ParsedWindow, selection: &Range<usize>, eol: &str) -> Result<String, ControlError> {
    let mut output = String::new();
    for (event, source) in &parsed.events {
        if source.end <= selection.start || selection.end <= source.start { continue; }
        let (text, source) = match event {
            Event::Text(text) => (text.as_ref(), source.clone()),
            Event::Code(text) => {
                let span = parsed.inline.iter().find(|span| span.format == InlineFormat::Code && span.open.start == source.start && span.close.end == source.end)
                    .ok_or_else(|| ControlError::NeedsContext("行内代码边界不完整".into()))?;
                (text.as_ref(), span.content.clone())
            }
            Event::InlineMath(text) => {
                if selection.start > source.start || selection.end < source.end {
                    return Err(ControlError::NeedsContext("行内公式的部分选区需要完整公式边界".into()));
                }
                output.push_str(text);
                continue;
            }
            Event::SoftBreak | Event::HardBreak => { output.push_str(eol); continue; }
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_)) if source.end < selection.end => {
                if !output.is_empty() && !output.ends_with(eol) { output.push_str(eol); }
                continue;
            }
            Event::FootnoteReference(_) | Event::Rule | Event::DisplayMath(_) => {
                return Err(ControlError::NeedsContext("选区包含需要单独处理的结构对象".into()));
            }
            Event::InlineHtml(html) => {
                let known_marker = parsed.inline.iter().any(|span| span.open == *source || span.close == *source);
                if !known_marker {
                    if html.trim().eq_ignore_ascii_case("<br>") || html.trim().eq_ignore_ascii_case("<br />") {
                        output.push_str(eol);
                    } else {
                        return Err(ControlError::NeedsContext("选区包含不能安全拆分的 HTML".into()));
                    }
                }
                continue;
            }
            _ => continue,
        };
        if source.end <= selection.start || selection.end <= source.start { continue; }
        let raw = parsed.source.get(source.clone()).ok_or(ControlError::InvalidRange)?;
        for segment in text_segments(text, raw, source.start) {
            let start = selection.start.max(segment.source.start);
            let end = selection.end.min(segment.source.end);
            if start >= end { continue; }
            if !segment.exact && (start != segment.source.start || end != segment.source.end) {
                return Err(ControlError::NeedsContext("选区截断了转义或实体字符".into()));
            }
            let shown = if segment.exact {
                segment.display.start + start - segment.source.start..segment.display.start + end - segment.source.start
            } else { segment.display.clone() };
            output.push_str(text.get(shown).ok_or(ControlError::InvalidRange)?);
        }
    }
    if eol == "\r\n" { output = output.replace("\r\n", "\n").replace('\n', "\r\n"); }
    Ok(output)
}

pub(super) fn wrap_formatted(
    parsed: &ParsedWindow,
    selection: DocumentSelection,
    range: Range<usize>,
    intent: &EditIntent,
) -> Result<Option<EditResult>, ControlError> {
    if range.is_empty() { return Ok(None); }
    if parsed.nodes.iter().any(|node| node.kind == "code" && node.source.contains(&range.start))
        || parsed.events.iter().any(|(event, source)| matches!(event, Event::DisplayMath(_)) && source.contains(&range.start))
    {
        return Ok(None);
    }
    if !parsed.context.ancestors.is_empty() || parsed.nodes.iter().any(|node| {
        matches!(node.kind, "quote" | "list" | "item" | "table" | "html" | "image" | "footnote" | "heading" | "code")
            && node.source.start < range.end && range.start < node.source.end
    }) {
        return Err(ControlError::NeedsContext("此容器中的格式选区不能安全转换为块".into()));
    }
    for span in &parsed.inline {
        for marker in [&span.open, &span.close] {
            if [range.start, range.end].iter().any(|at| marker.start < *at && *at < marker.end) {
                return Err(ControlError::NeedsContext("选区截断了行内格式标记".into()));
            }
        }
    }
    let source = &*parsed.source;
    let eol = line_ending(source, range.start);
    let mut body = selected_text(parsed, &range, eol)?;
    if body.is_empty() && source[range.clone()].trim().is_empty() { body.push_str(&source[range.clone()]); }
    let mut replace = range.clone();
    loop {
        let old = replace.clone();
        for span in &parsed.inline {
            if span.open.start < replace.start && replace.start <= span.content.start && replace.end > span.content.start {
                replace.start = span.open.start;
            }
            if span.content.end <= replace.end && replace.end < span.close.end && replace.start < span.content.end {
                replace.end = span.close.end;
            }
        }
        if replace == old { break; }
    }
    let mut close_before = String::new();
    for span in parsed.inline.iter().rev().filter(|span| span.content.start < replace.start && replace.start < span.content.end) {
        close_before.push_str(&source[span.close.clone()]);
    }
    let mut open_after = String::new();
    for span in parsed.inline.iter().filter(|span| span.content.start < replace.end && replace.end < span.content.end) {
        open_after.push_str(&source[span.open.clone()]);
    }
    let before_source = &source[..replace.start];
    let after_source = &source[replace.end..];
    let before_breaks = if close_before.is_empty() { before_source[before_source.trim_end_matches(['\r', '\n']).len()..].bytes().filter(|byte| *byte == b'\n').count() } else { 0 };
    let after_breaks = if open_after.is_empty() { after_source[..after_source.len() - after_source.trim_start_matches(['\r', '\n']).len()].bytes().filter(|byte| *byte == b'\n').count() } else { 0 };
    let before = eol.repeat(if before_source.is_empty() { 0 } else { 2usize.saturating_sub(before_breaks) });
    let after = eol.repeat(if after_source.is_empty() { 0 } else { 2usize.saturating_sub(after_breaks) });
    let (opening, closing) = match intent {
        EditIntent::InsertCodeBlock(language) | EditIntent::InsertDiagram(language) => {
            let ticks = body.split(|ch| ch != '`').map(str::len).max().unwrap_or(0).saturating_add(1).max(3);
            let fence = "`".repeat(ticks);
            let language = if matches!(intent, EditIntent::InsertDiagram(_)) { "mermaid" } else if language.len() <= 32 && language.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_+#.-".contains(&byte)) { language } else { "" };
            (format!("{fence}{language}{eol}"), fence)
        }
        EditIntent::InsertMathBlock => {
            if body.contains("$$") { return Err(ControlError::Unsupported("选区包含公式块围栏".into())); }
            (format!("$${eol}"), "$$".to_string())
        }
        _ => return Ok(None),
    };
    let ending = if body.ends_with('\n') { "" } else { eol };
    if body.len().saturating_add(opening.len()).saturating_add(ending.len()).saturating_add(closing.len()) > crate::text_document::MAX_SEMANTIC_BYTES {
        return Err(ControlError::NeedsContext("转换后的块超过语义窗口预算；选区原文已保留".into()));
    }
    let inserted = format!("{close_before}{before}{opening}{body}{ending}{closing}{after}{open_after}");
    let content_start = parsed.identity.from_byte + (replace.start + close_before.len() + before.len() + opening.len()) as u64;
    let content_end = content_start + body.len() as u64;
    let after_selection = if selection.anchor_byte <= selection.head_byte {
        DocumentSelection { anchor_byte: content_start, head_byte: content_end }
    } else { DocumentSelection { anchor_byte: content_end, head_byte: content_start } };
    Ok(Some(EditResult {
        edits: vec![SourceEdit { from_byte: parsed.identity.from_byte + replace.start as u64, to_byte: parsed.identity.from_byte + replace.end as u64, inserted_text: inserted }],
        selection: after_selection,
        template_update: None,
    }))
}
