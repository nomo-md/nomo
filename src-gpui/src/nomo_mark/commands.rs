//! 工具栏、菜单、键盘和对象编辑共用源码补丁；未触及的源码保持原样。
use super::{
    mapping::local_range,
    parse::{InlineFormat, ParsedWindow},
    protocol::*,
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditIntent {
    Replace(String),
    ToggleInline(InlineFormat),
    ClearFormatting,
    Heading(u8),
    AdjustHeading { increase: bool },
    ToggleRule,
    IndentWith { outdent: bool, unit: String },
    LinePrefix(String),
    Indent { outdent: bool },
    Newline,
    ParagraphBreak,
    SoftBreak,
    Backspace,
    Delete,
    InsertBlock(String),
    InsertBlockAt { block: String, caret: usize },
    InsertCodeBlock(String),
    InsertMathBlock,
    InsertDetails,
    InsertDiagram(String),
    InsertParagraph { before: bool },
    Link { label: String, target: String },
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditResult {
    pub edits: Vec<SourceEdit>,
    pub selection: DocumentSelection,
    pub template_update: Option<TemplateUpdate>,
}

/// HTML 表格里的文字是 HTML 文本节点。输入必须转义，格式命令使用其原生标签。
/// 源码视图仍调用 apply，保留逐字节编辑能力。
pub fn apply_semantic(
    parsed: &ParsedWindow,
    selection: DocumentSelection,
    intent: EditIntent,
) -> Result<EditResult, ControlError> {
    let cut = selection.range();
    let repair = !cut.is_empty() && matches!(intent, EditIntent::Replace(_) | EditIntent::Backspace | EditIntent::Delete
        | EditIntent::ParagraphBreak | EditIntent::SoftBreak);
    let mut result = apply_with_styles(parsed, selection, intent)?;
    if result.template_update.is_none() && let [edit] = result.edits.as_mut_slice() {
        if repair && edit.from_byte == cut.start && edit.to_byte == cut.end {
            super::semantic_selection::balance_cut(parsed, edit, &mut result.selection);
        }
        // 选区、剪切和紧邻图片的按键共用实际删除范围，不参与空行退格的动作判断。
        let base = parsed.identity.from_byte;
        if !parsed.html_fragments.is_empty() && edit.inserted_text.is_empty() && edit.from_byte < edit.to_byte
            && let Some(wrapper) = super::image_properties::alignment_wrapper(
                parsed, &local_range(&parsed.source, base, edit.from_byte..edit.to_byte)?,
            )
        {
            edit.from_byte = base + wrapper.start as u64;
            edit.to_byte = base + wrapper.end as u64;
            result.selection = DocumentSelection::caret(edit.from_byte);
        }
    }
    Ok(result)
}

fn apply_with_styles(
    parsed: &ParsedWindow, selection: DocumentSelection, intent: EditIntent,
) -> Result<EditResult, ControlError> {
    let styles = &parsed.styles;
    if styles.is_empty() || !matches!(intent, EditIntent::ParagraphBreak | EditIntent::SoftBreak
        | EditIntent::Backspace | EditIntent::Delete | EditIntent::Replace(_))
    {
        return semantic_command(parsed, selection, intent);
    }

    let base = parsed.identity.from_byte;
    let range = local_range(&parsed.source, base, selection.range())?;
    let selection = if range.is_empty() {
        let at = match intent {
            EditIntent::Backspace => styles.skip(range.start, false),
            EditIntent::Delete => styles.skip(range.start, true),
            EditIntent::ParagraphBreak | EditIntent::SoftBreak => styles.break_at(range.start),
            _ => styles.snap(range.start),
        };
        if at != range.start && ((at == 0 && matches!(intent, EditIntent::Backspace))
            || (at == parsed.source.len() && matches!(intent, EditIntent::Delete)))
        {
            return Ok(EditResult { edits: Vec::new(), selection, template_update: None });
        }
        DocumentSelection::caret(base + at as u64)
    } else if matches!(intent, EditIntent::ParagraphBreak) {
        DocumentSelection {
            anchor_byte: base + styles.break_at(range.start) as u64,
            head_byte: base + styles.break_at(range.end) as u64,
        }
    } else {
        styles.selection(selection, base)
    };
    let cut = selection.range();
    let paragraph = matches!(intent, EditIntent::ParagraphBreak);
    let mut result = semantic_command(parsed, selection, intent)?;
    // 保留列表、引用等命令生成的前缀和其他补丁，只调整实际分割文字的那一笔。
    if let Some(edit) = result.edits.iter_mut().find(|e| e.from_byte == cut.start && e.to_byte == cut.end) {
        let split = paragraph && edit.inserted_text.contains('\n');
        let shift = styles.balance(&parsed.source, local_range(&parsed.source, base, cut)?, &mut edit.inserted_text, split);
        result.selection.anchor_byte += shift as u64;
        result.selection.head_byte += shift as u64;
    }
    Ok(result)
}

fn semantic_command(
    parsed: &ParsedWindow,
    selection: DocumentSelection,
    intent: EditIntent,
) -> Result<EditResult, ControlError> {
    if let Some(result) = super::code_blocks::apply(parsed, selection, &intent) {
        return result;
    }
    let large_text = matches!(&intent, EditIntent::Replace(text) if text.len() > super::session_window::policy().group_bytes as usize);
    let base = parsed.identity.from_byte;
    let range = local_range(&parsed.source, base, selection.range())?;
    let intent = if matches!(intent, EditIntent::SoftBreak)
        && parsed.nodes.iter().any(|n| matches!(n.kind, "heading" | "footnote")
            && n.source.start <= range.start && range.end <= n.source.end
            && range.start <= n.source.start + parsed.source[n.source.clone()].trim_end_matches(['\r', '\n']).len())
    {
        EditIntent::ParagraphBreak
    } else { intent };
    if matches!(&intent, EditIntent::Heading(_) | EditIntent::AdjustHeading { .. })
        && parsed.html_fragments.iter().any(|fragment| fragment.heading_level.is_some())
    {
        let lines = selected_lines(&parsed.source, range.clone());
        let affected = lines[0].start..lines.last().unwrap().end;
        if parsed.html_fragments.iter().any(|fragment| fragment.heading_level.is_some()
            && fragment.source.start < affected.end && affected.start < fragment.source.end)
        {
            return Err(ControlError::Unsupported("请在源码模式调整 HTML 标题级别。".into()));
        }
    }
    let deleting = range.is_empty() && matches!(&intent, EditIntent::Backspace | EditIntent::Delete);
    let backward = matches!(&intent, EditIntent::Backspace);
    let at = if backward { range.start.checked_sub(1) } else { Some(range.start) };
    let atom = if deleting { at.and_then(|at| super::table_inline::atomic_range_at(parsed, at)) } else { None };
    // 只有光标紧贴对象时才直接删除；空段退格由语义块规则处理。
    if atom.is_none() && let Some(result) = super::editing_rules::semantic(parsed, selection, &intent) {
        return Ok(result);
    }
    if deleting {
        let source = atom.or_else(|| at.and_then(|at| super::comments::at(parsed, at).map(|(range, _)| range)))
            .or_else(|| super::link_display::deletion(parsed, range.start, backward));
        if let Some(source) = source {
            return Ok(EditResult { template_update: None, edits: vec![SourceEdit {
                from_byte: base + source.start as u64, to_byte: base + source.end as u64, inserted_text: String::new(),
            }], selection: DocumentSelection::caret(base + source.start as u64) });
        }
    }
    if let EditIntent::Replace(text) = &intent {
        if super::table_inline::markdown_cell(parsed, &range) {
            let escaped = super::table_inline::markdown_input(&parsed.source, range.start, text);
            return apply(parsed, selection, EditIntent::Replace(escaped));
        }
    }
    if matches!(&intent, EditIntent::Newline | EditIntent::ParagraphBreak | EditIntent::SoftBreak)
        && super::table_inline::markdown_cell(parsed, &range)
    {
        // GFM 单元格内的真实换行会拆开表格行，统一复用段内换行标记。
        return apply(parsed, selection, EditIntent::Replace("<br>".into()));
    }
    if matches!(&intent, EditIntent::InsertCodeBlock(_) | EditIntent::InsertMathBlock | EditIntent::InsertDiagram(_)) {
        if let Some(result) = super::semantic_selection::wrap_formatted(parsed, selection, range.clone(), &intent)? {
            return Ok(result);
        }
    }
    let Some(cell) = parsed
        .html_cell_at(range.start)
        .filter(|cell| range.end <= cell.content.end)
    else {
        if matches!(intent, EditIntent::ParagraphBreak) && range.is_empty()
            && let Some(result) = super::table::complete_header(parsed, range.start)
        {
            return Ok(result);
        }
        if let Some(result) = super::list_commands::apply(parsed, selection, &intent) {
            return result;
        }
        if let Some(result) = delete_paragraph_boundary(parsed, range, &intent) {
            return Ok(result);
        }
        let joined = if matches!(intent, EditIntent::ToggleInline(InlineFormat::Code)) {
            super::inline_commands::join_code_selection(parsed, selection, true)?
        } else { None };
        let result = if let Some(result) = joined { result } else { apply(parsed, selection, intent)? };
        validate_html_edits(parsed, &result.edits)?;
        return Ok(result);
    };
    let result = |range: Range<usize>, text: String, caret: usize| EditResult {
        template_update: None,
        edits: vec![SourceEdit {
            from_byte: base + range.start as u64,
            to_byte: base + range.end as u64,
            inserted_text: text,
        }],
        selection: DocumentSelection::caret(base + caret as u64),
    };
    let result = match intent {
        EditIntent::Replace(text) => {
            let (text, caret) = html_replacement(parsed, range.clone(), &text)?;
            Ok(result(range, text, caret))
        }
        EditIntent::SoftBreak | EditIntent::Newline | EditIntent::ParagraphBreak => {
            let (cut, text, caret) = html_break(parsed, cell, range, matches!(intent, EditIntent::ParagraphBreak))?;
            Ok(result(cut, text, caret))
        }
        EditIntent::Backspace | EditIntent::Delete if range.is_empty() => {
            let backwards = matches!(intent, EditIntent::Backspace);
            let adjacent = |at| {
                if backwards {
                    cell.runs.iter().rev().find(|run| run.source.start < at && at <= run.source.end)
                } else {
                    cell.runs.iter().find(|run| run.source.start <= at && at < run.source.end)
                }
            };
            let mut at = range.start;
            let mut run = adjacent(at);
            if run.is_none() && let Some(tags) = super::style_boundaries::StyleBoundaries::for_cell(
                &parsed.source, cell.content.clone(),
            ) {
                at = tags.skip(at, !backwards);
                run = adjacent(at);
            }
            // 只合并紧邻且没有独立段落属性的同级 p。保留有 id、对齐等信息的边界。
            if let Some(cut) = adjacent_html_paragraphs(parsed, cell, at, backwards) {
                return Ok(result(cut.clone(), String::new(), cut.start));
            }
            let Some(run) = run else {
                return Ok(EditResult { template_update: None, edits: Vec::new(), selection });
            };
            if parsed.source.get(run.source.clone()) != Some(run.text.as_str()) {
                Ok(result(run.source.clone(), String::new(), run.source.start))
            } else {
                // 仅在当前文字内找字素边界，避免开头的组合字符把标签的 > 一起删掉。
                let offset = at - run.source.start;
                let cut = if backwards {
                    let previous = run.text[..offset].grapheme_indices(true).next_back().unwrap().0;
                    run.source.start + previous..at
                } else {
                    at..at + run.text[offset..].graphemes(true).next().unwrap().len()
                };
                Ok(result(cut.clone(), String::new(), cut.start))
            }
        }
        EditIntent::Backspace | EditIntent::Delete => {
            let (text, caret) = html_replacement(parsed, range.clone(), "")?;
            Ok(result(range, text, caret))
        }
        _ => apply(parsed, selection, intent),
    }?;
    if !large_text { validate_html_edits(parsed, &result.edits)?; }
    Ok(result)
}

/// 语义段落用两个原文换行分隔，删除时作为一个边界处理。
fn delete_paragraph_boundary(parsed: &ParsedWindow, range: Range<usize>, intent: &EditIntent) -> Option<EditResult> {
    if !range.is_empty() || !matches!(intent, EditIntent::Backspace | EditIntent::Delete) { return None; }
    let backward = matches!(intent, EditIntent::Backspace);
    let source = &parsed.source;
    let at = range.start;
    let content_end = |node: &super::parse::SemanticNode| {
        node.source.start + source[node.source.clone()].trim_end_matches(['\r', '\n']).len()
    };
    let blank = parsed.blank_paragraphs.partition_point(|anchor| *anchor <= at).checked_sub(1)
        .map(|index| parsed.blank_paragraphs[index])
        .filter(|anchor| matches!(&source[*anchor..at], "" | "\n" | "\r\n"));
    let boundary = if let Some(blank) = blank {
        blank
    } else {
        parsed.nodes.iter().find_map(|node| {
            if node.parent.is_some() || !matches!(node.kind, "paragraph" | "heading")
                || (backward && node.kind != "paragraph") || at < node.source.start || at > content_end(node)
            { return None; }
            let end = if backward { node.source.start } else { content_end(node) };
            let mut cursor = if backward { end } else { at };
            let target = if backward { at } else { end };
            // 行首/行尾可能隔着隐藏的行内定界符，只移除块间分隔，不破坏格式。
            while cursor < target {
                let span = parsed.inline.iter().find_map(|span| {
                    let marker = if backward { &span.open } else { &span.close };
                    (marker.start == cursor && marker.end > cursor && marker.end <= target).then_some(marker)
                })?;
                cursor = span.end;
            }
            (cursor == target).then_some(end)
        })?
    };
    let mut cut = boundary..boundary;
    for index in 0..2 {
        if backward {
            let prefix = source[..cut.start].strip_suffix('\n')?;
            cut.start = prefix.strip_suffix('\r').unwrap_or(prefix).len();
            if index == 0 { cut.start = source[..cut.start].trim_end_matches([' ', '\t']).len(); }
        } else {
            let suffix = source[cut.end..].strip_prefix("\r\n").or_else(|| source[cut.end..].strip_prefix('\n'))?;
            cut.end = source.len() - suffix.len();
            if index == 0 { cut.end += source[cut.end..].bytes().take_while(|byte| matches!(byte, b' ' | b'\t')).count(); }
        }
    }
    let other = if backward { cut.start } else { cut.end };
    if parsed.blank_paragraphs.binary_search(&other).is_err() && !parsed.nodes.iter().any(|node| {
        node.parent.is_none() && if backward {
            matches!(node.kind, "paragraph" | "heading") && content_end(node) == other
        } else {
            node.kind == "paragraph" && node.source.start == other
        }
    }) { return None; }
    let base = parsed.identity.from_byte;
    Some(EditResult {
        edits: vec![SourceEdit { from_byte: base + cut.start as u64, to_byte: base + cut.end as u64, inserted_text: String::new() }],
        selection: DocumentSelection::caret(base + if backward { cut.start } else { at.min(boundary) } as u64),
        template_update: None,
    })
}

pub(crate) fn html_text_boundary(parsed: &ParsedWindow, cell: &super::html_table::Cell, at: usize) -> bool {
    at == cell.content.start || at == cell.content.end
        || cell.spans.iter().any(|span| [span.open.start, span.open.end, span.close.start, span.close.end].contains(&at))
        || cell.runs.iter().any(|run| {
            at == run.source.start || at == run.source.end
                || (run.source.start < at && at < run.source.end
                    && parsed.source.get(run.source.clone()) == Some(run.text.as_str()))
        })
}

fn adjacent_html_paragraphs(
    parsed: &ParsedWindow, cell: &super::html_table::Cell, at: usize, backwards: bool,
) -> Option<Range<usize>> {
    let boundary = "</p><p>";
    let start = if backwards { at.checked_sub(boundary.len())? } else { at };
    let end = start + boundary.len();
    let source = &parsed.source;
    if !source.get(start..end)?.eq_ignore_ascii_case(boundary) { return None; }
    if cell.content.start <= start && end <= cell.content.end {
        // 同一表格单元格内的下一段由换行 run 标识。
        return cell.runs.iter().any(|run| run.text == "\n" && run.source == (start + 4..end))
            .then_some(start..end);
    }
    let left = parsed.html_cell_at(start)?;
    let right = parsed.html_cell_at(end)?;
    (left.content.end == start && right.content.start == end && left.source.end == right.source.start
        && left.source.start + 3 == left.content.start && right.source.start + 3 == right.content.start
        && source[left.source.start..left.content.start].eq_ignore_ascii_case("<p>"))
        .then_some(start..end)
}

// 普通 p 和列表项可原位分为同级节点。标题、summary、无段落包装的单元格等
// 仍用 <br>，不凭空结束外层容器；跨格式选区复用替换时的配平规则。
fn html_break(
    parsed: &ParsedWindow, cell: &super::html_table::Cell, range: Range<usize>, paragraph: bool,
) -> Result<(Range<usize>, String, usize), ControlError> {
    let source = &parsed.source;
    let invalid = || ControlError::Unsupported("换行不能截断 HTML 标记或实体；原文已保留".into());
    if !html_text_boundary(parsed, cell, range.start) || !html_text_boundary(parsed, cell, range.end) {
        return Err(invalid());
    }
    let mut split = String::new();
    if paragraph {
        if let Some(parent) = super::nomo_syntax::html_tag(source, cell.source.start)
            .filter(|tag| tag.end == cell.content.start && matches!(tag.name.as_str(), "p" | "li")) {
            split.push_str(&source[cell.content.end..cell.source.end]);
            super::style_boundaries::continue_tag(&source[cell.source.start..parent.end], &mut split);
        } else if parsed.html_tables.iter().any(|table| table.source.contains(&range.start)) {
            // 表格的 content 是整个单元格内部。只在当前段落内拆分，继承该段属性。
            let mut start = cell.content.start;
            while let Some(offset) = source[start..range.start].find('<') {
                start += offset;
                if source[start..].starts_with("<!--") {
                    start = start + 4 + source[start + 4..cell.content.end].find("-->").ok_or_else(invalid)? + 3;
                    continue;
                }
                let tag = super::nomo_syntax::html_tag(&source[..cell.content.end], start).ok_or_else(invalid)?;
                if tag.name == "p" {
                    split.clear();
                    if !tag.closing {
                        split.push_str("</p>");
                        super::style_boundaries::continue_tag(&source[start..tag.end], &mut split);
                    }
                }
                start = tag.end;
            }
        }
    }
    if split.is_empty() {
        let (suffix, _) = html_replacement(parsed, range.clone(), "")?;
        let at = range.start + 4;
        return Ok((range, format!("<br>{suffix}"), at));
    }
    let tags = super::style_boundaries::StyleBoundaries::for_cell(source, cell.content.clone()).ok_or_else(invalid)?;
    let cut = tags.break_at(range.start)..tags.break_at(range.end);
    tags.balance(source, cut.clone(), &mut split, true);
    let at = cut.start + split.len();
    Ok((cut, split, at))
}

pub fn html_replacement(
    parsed: &ParsedWindow,
    range: Range<usize>,
    text: &str,
) -> Result<(String, usize), ControlError> {
    let cell = parsed
        .html_cell_at(range.start)
        .filter(|cell| range.end <= cell.content.end)
        .ok_or(ControlError::InvalidRange)?;
    let mut inserted = html_escape::encode_text(text).into_owned();
    let caret = range.start + inserted.len();
    let large_text = text.len() > super::session_window::policy().group_bytes as usize;
    if !html_text_boundary(parsed, cell, range.start) || !html_text_boundary(parsed, cell, range.end) {
        return Err(ControlError::Unsupported("替换不能截断 HTML 标记或实体；原文已保留".into()));
    }
    // 大文本已经转义，只用占位文字验证标签结构，避免临时拼出并解析扩张后的整张表。
    let mut probe = large_text.then(|| "x".to_string());
    if !range.is_empty() && parsed.source[range.clone()].contains('<') {
        let tags = super::style_boundaries::StyleBoundaries::for_cell(&parsed.source, cell.content.clone())
            .ok_or_else(|| ControlError::Unsupported("替换不能截断 HTML 标记；原文已保留".into()))?;
        tags.balance(&parsed.source, range.clone(), &mut inserted, false);
        if let Some(probe) = &mut probe { probe.push_str(&inserted[caret - range.start..]); }
    }
    if let Some(probe) = probe {
        validate_html_edits(parsed, &[SourceEdit {
            from_byte: parsed.identity.from_byte + range.start as u64,
            to_byte: parsed.identity.from_byte + range.end as u64, inserted_text: probe,
        }])?;
    }
    Ok((inserted, caret))
}
/// 语义交互不得把已有表格变成残缺 HTML；源码模式保留显式修改原文的权限。
pub fn validate_html_edits(
    parsed: &ParsedWindow,
    edits: &[SourceEdit],
) -> Result<(), ControlError> {
    let base = parsed.identity.from_byte;
    // 仅改同一普通文字 run 内的转义文本没有触及标签，不必在宿主重解析前
    // 再复制并解析整个 HTML 容器。对象、实体、跨节点和结构补丁仍完整校验。
    if (!parsed.html_fragments.is_empty() || !parsed.html_tables.is_empty())
        && let [edit] = edits
        && !edit.inserted_text.contains('<')
        && let Ok(cut) = local_range(&parsed.source, base, edit.from_byte..edit.to_byte)
        && let Some(cell) = super::table_inline::html_cell(parsed, &cut)
        && cell.runs.iter().any(|run| run.atom.is_none()
            && run.source.start <= cut.start && cut.end <= run.source.end
            && parsed.source.get(run.source.clone()) == Some(run.text.as_str()))
    {
        return Ok(());
    }
    for fragment in &parsed.html_fragments {
        let whole = base + fragment.source.start as u64..base + fragment.source.end as u64;
        let touched: Vec<_> = edits.iter().filter(|edit| edit.from_byte < whole.end && whole.start < edit.to_byte
            || edit.from_byte == edit.to_byte && whole.start < edit.from_byte && edit.from_byte < whole.end).collect();
        if touched.is_empty() || touched.iter().any(|edit| edit.from_byte <= whole.start && whole.end <= edit.to_byte) { continue; }
        if touched.iter().any(|edit| edit.from_byte < whole.start || whole.end < edit.to_byte) {
            return Err(ControlError::Unsupported("选区不能截断 HTML 容器；原文已保留".into()));
        }
        let mut text = parsed.source[fragment.source.clone()].to_string();
        for edit in touched.into_iter().rev() {
            text.replace_range((edit.from_byte - whole.start) as usize..(edit.to_byte - whole.start) as usize, &edit.inserted_text);
        }
        // 根段落按 Enter 拆分后，原范围内有两个完整的同级段落。
        if super::html_table::HtmlFragment::parse_all(&text, 0..text.len()).is_none() {
            return Err(ControlError::Unsupported("此操作会破坏 HTML 标签或实体；原文已保留".into()));
        }
    }
    for table in &parsed.html_tables {
        let inside: Vec<_> = edits
            .iter()
            .filter(|edit| {
                edit.from_byte >= base + table.source.start as u64
                    && edit.to_byte <= base + table.source.end as u64
            })
            .collect();
        if inside.is_empty()
            || inside.iter().any(|edit| {
                edit.from_byte == base + table.source.start as u64
                    && edit.to_byte == base + table.source.end as u64
            })
        {
            continue;
        }
        let mut text = parsed.source[table.source.clone()].to_string();
        for edit in inside.into_iter().rev() {
            let start = (edit.from_byte - base) as usize - table.source.start;
            let end = (edit.to_byte - base) as usize - table.source.start;
            text.replace_range(start..end, &edit.inserted_text);
        }
        if super::html_table::HtmlTable::parse(&text, 0..text.len()).is_none() {
            return Err(ControlError::Unsupported(
                "跨越 HTML 表格结构的此项操作；原文已保留".into(),
            ));
        }
    }
    Ok(())
}

pub fn apply(
    parsed: &ParsedWindow,
    selection: DocumentSelection,
    intent: EditIntent,
) -> Result<EditResult, ControlError> {
    let base = parsed.identity.from_byte;
    let range = local_range(&parsed.source, base, selection.range())?;
    let source = &*parsed.source;
    if let Some(result) = super::template_projection::command(parsed, selection, &intent) {
        return Ok(result);
    }
    let replace = |range: Range<usize>, text: String, caret: usize| EditResult {
        template_update: None,
        edits: vec![SourceEdit {
            from_byte: base + range.start as u64,
            to_byte: base + range.end as u64,
            inserted_text: text,
        }],
        selection: DocumentSelection::caret(base + caret as u64),
    };
    match intent {
        EditIntent::AdjustHeading { increase } => super::editing_rules::adjust_heading(parsed, selection, increase),
        EditIntent::ToggleRule => super::editing_rules::toggle_rule(parsed, selection),
        EditIntent::IndentWith { outdent, unit } => super::editing_rules::indent(parsed, selection, outdent, &unit),
        EditIntent::Replace(text) => {
            let caret = range.start + text.len();
            Ok(replace(range, text, caret))
        }
        EditIntent::ToggleInline(format) => {
            if !range.is_empty() && format != InlineFormat::Code {
                return super::inline_commands::selected(parsed, selection, Some(format));
            }
            if parsed
                .nodes
                .iter()
                .any(|node| node.kind == "code" && node.source.contains(&range.start))
            {
                return Ok(EditResult {
                    template_update: None,
                    edits: Vec::new(),
                    selection,
                });
            }
            if range.is_empty() {
                if let Some(other) = super::inline_commands::opposite(format) {
                    if let Some(span) = parsed
                        .inline
                        .iter()
                        .find(|span| span.format == other && span.intersects(&range))
                    {
                        let (open, close) = super::inline_commands::script_pair(parsed, span, format);
                        let edits = vec![
                            SourceEdit {
                                from_byte: base + span.open.start as u64,
                                to_byte: base + span.open.end as u64,
                                inserted_text: open,
                            },
                            SourceEdit {
                                from_byte: base + span.close.start as u64,
                                to_byte: base + span.close.end as u64,
                                inserted_text: close,
                            },
                        ];
                        return Ok(EditResult {
                            template_update: None,
                            selection: map_selection(selection, &edits),
                            edits,
                        });
                    }
                }
            }
            if let Some(span) = parsed
                .inline
                .iter()
                .filter(|s| {
                    s.format == format && s.open.start <= range.start && s.close.end >= range.end
                })
                .min_by_key(|s| s.range().len())
            {
                if format == InlineFormat::Code {
                    if !range.is_empty()
                        && (range.start > span.content.start || range.end < span.content.end)
                    {
                        return super::inline_commands::release_code_selection(
                            parsed, selection, span,
                        );
                    }
                    let edits = super::inline_commands::release_code(parsed, span);
                    return Ok(EditResult {
                        template_update: None,
                        selection: map_selection(selection, &edits),
                        edits,
                    });
                }
                let edits = super::inline_commands::release_mark(parsed, span);
                return Ok(EditResult {
                    template_update: None,
                    selection: map_selection(selection, &edits),
                    edits,
                });
            }
            if format == InlineFormat::Code {
                if let Some(result) = super::inline_commands::join_code_selection(parsed, selection, false)? {
                    return Ok(result);
                }
            }
            let (mut open, mut close) = {
                let (a, b) = format.markers();
                (a.to_string(), b.to_string())
            };
            let in_html_cell = parsed.html_cell_at(range.start).is_some_and(|cell| range.end <= cell.content.end);
            if in_html_cell {
                let tag = match format {
                    InlineFormat::Strong => "strong",
                    InlineFormat::Emphasis => "em",
                    InlineFormat::Code => "code",
                    InlineFormat::Strike => "s",
                    InlineFormat::Underline => "u",
                    InlineFormat::Highlight => "mark",
                    InlineFormat::Superscript => "sup",
                    InlineFormat::Subscript => "sub",
                    InlineFormat::Link => "a",
                };
                open = format!("<{tag}>");
                close = format!("</{tag}>");
            }
            if format == InlineFormat::Code && !in_html_cell {
                (open, close) = super::inline_commands::code_markers(&source[range.clone()]);
            }
            let template =
                (range.is_empty() && format != InlineFormat::Link).then(|| InlineTemplate {
                    format,
                    from_byte: base + range.start as u64,
                    open_end_byte: base + (range.start + open.len()) as u64,
                    close_start_byte: base + (range.start + open.len()) as u64,
                    to_byte: base + (range.start + open.len() + close.len()) as u64,
                    html: in_html_cell,
                });
            let text = format!("{open}{}{close}", &source[range.clone()]);
            let anchor = base + (range.start + open.len()) as u64;
            let head = anchor + range.len() as u64;
            let mut result = replace(range, text, 0);
            result.template_update = template.map(|t| TemplateUpdate { add: vec![t] });
            result.selection = if selection.anchor_byte <= selection.head_byte {
                DocumentSelection {
                    anchor_byte: anchor,
                    head_byte: head,
                }
            } else {
                DocumentSelection {
                    anchor_byte: head,
                    head_byte: anchor,
                }
            };
            Ok(result)
        }
        EditIntent::ClearFormatting => {
            if !range.is_empty() {
                return super::inline_commands::selected(parsed, selection, None);
            }
            let mut edits: Vec<_> = parsed
                .inline
                .iter()
                .filter(|span| span.intersects(&range))
                .flat_map(|span| {
                    if span.format == InlineFormat::Code {
                        super::inline_commands::release_code(parsed, span)
                    } else {
                        super::inline_commands::release_mark(parsed, span)
                    }
                })
                .collect();
            edits.sort_by_key(|e| (e.from_byte, e.to_byte));
            edits.dedup();
            Ok(EditResult {
                template_update: (!parsed.context.inline_templates.is_empty())
                    .then(TemplateUpdate::default),
                selection: map_selection(selection, &edits),
                edits,
            })
        }
        EditIntent::Heading(level) => {
            if level > 6 {
                return Err(ControlError::InvalidRange);
            }
            let lines = selected_lines(source, range);
            let remove = level > 0 && lines.iter().all(|line| {
                let raw = &source[line.clone()];
                let hashes = raw.bytes().take_while(|byte| *byte == b'#').count();
                hashes == level as usize && raw.as_bytes().get(hashes) == Some(&b' ')
            });
            let mut edits = Vec::new();
            for line in lines {
                let raw = &source[line.clone()];
                let hashes = raw.bytes().take_while(|b| *b == b'#').count();
                let old = if hashes > 0 && hashes <= 6 && raw.as_bytes().get(hashes) == Some(&b' ')
                {
                    hashes + 1
                } else {
                    0
                };
                edits.push(SourceEdit {
                    from_byte: base + line.start as u64,
                    to_byte: base + (line.start + old) as u64,
                    inserted_text: if level == 0 || remove {
                        String::new()
                    } else {
                        format!("{} ", "#".repeat(level as usize))
                    },
                });
            }
            Ok(EditResult {
                template_update: None,
                selection: map_selection(selection, &edits),
                edits,
            })
        }
        EditIntent::LinePrefix(prefix) => {
            let lines = selected_lines(source, range);
            if let Some(target) = list_marker(&prefix).map(|(_, kind)| kind) {
                let multiline = lines.len() > 1;
                let rows: Vec<_> = lines
                    .into_iter()
                    .filter(|line| {
                        // 多行转换保留段落分隔，单独在空行上仍可起列表。
                        if multiline && source[line.clone()].trim_matches([' ', '\t', '>']).is_empty() {
                            return false;
                        }
                        !parsed
                            .nodes
                            .iter()
                            .any(|node| node.kind == "code" && node.source.contains(&line.start))
                    })
                    .map(|line| {
                        let raw = &source[line.clone()];
                        let outer = outer_prefix(raw);
                        let marker = list_marker(&raw[outer..]);
                        (line, outer, marker)
                    })
                    .collect();
                let remove = rows
                    .iter()
                    .all(|(_, _, marker)| marker.is_some_and(|(_, kind)| kind == target));
                let edits: Vec<_> = rows
                    .into_iter()
                    .enumerate()
                    .map(|(index, (line, outer, marker))| SourceEdit {
                        from_byte: base + (line.start + outer) as u64,
                        to_byte: base
                            + (line.start + outer + marker.map_or(0, |(len, _)| len)) as u64,
                        inserted_text: if remove {
                            String::new()
                        } else if target == ListKind::Ordered {
                            format!("{}. ", index + 1)
                        } else {
                            prefix.clone()
                        },
                    })
                    .collect();
                return Ok(EditResult {
                    template_update: None,
                    selection: map_selection(selection, &edits),
                    edits,
                });
            }
            let remove = lines
                .iter()
                .all(|line| source[line.clone()].starts_with(&prefix));
            let edits: Vec<_> = lines
                .into_iter()
                .map(|line| SourceEdit {
                    from_byte: base + line.start as u64,
                    to_byte: base + (line.start + if remove { prefix.len() } else { 0 }) as u64,
                    inserted_text: if remove {
                        String::new()
                    } else {
                        prefix.clone()
                    },
                })
                .collect();
            Ok(EditResult {
                template_update: None,
                selection: map_selection(selection, &edits),
                edits,
            })
        }
        EditIntent::Indent { outdent } => {
            let edits: Vec<_> = selected_lines(source, range)
                .into_iter()
                .map(|line| {
                    let text = &source[line.clone()];
                    let trim = if !outdent {
                        0
                    } else if text.starts_with('\t') {
                        1
                    } else {
                        text.bytes().take_while(|c| *c == b' ').count().min(2)
                    };
                    SourceEdit {
                        from_byte: base + line.start as u64,
                        to_byte: base + (line.start + trim) as u64,
                        inserted_text: if outdent { String::new() } else { "  ".into() },
                    }
                })
                .collect();
            Ok(EditResult {
                template_update: None,
                selection: map_selection(selection, &edits),
                edits,
            })
        }
        EditIntent::Newline | EditIntent::ParagraphBreak | EditIntent::SoftBreak => {
            let start = line_start(source, range.start);
            let before = &source[start..range.start];
            let ending = line_ending(source, range.start);
            let literal = parsed
                .nodes
                .iter()
                .any(|node| node.kind == "code" && node.source.contains(&range.start));
            if matches!(intent, EditIntent::SoftBreak) {
                if literal {
                    return Ok(replace(range.clone(), ending.into(), range.start + ending.len()));
                }
                // 显式断行在精细排版下也不能被当成可合并的源码折行。
                // 解析器把列表之间的空段归入前一项。已退出的空段只继承本行的引用前缀。
                let prefix = if parsed.blank_paragraphs.binary_search(&range.start).is_ok() {
                    before.to_owned()
                } else {
                    super::table_insert::continuation_prefix(parsed, range.start)?
                };
                let mut text = format!("  {ending}{prefix}");
                let mut cut = range;
                // 光标落在可见边界时，换行放在整组行内标记外，避免打断闭合标记。
                if cut.is_empty() {
                    while let Some(span) = parsed.inline.iter().rev().find(|span| !span.content.is_empty()
                        && span.content.end == cut.start && span.close.end > cut.start)
                    {
                        cut = span.close.end..span.close.end;
                    }
                }
                if let Some(span) = parsed.inline.iter().find(|span| span.format == InlineFormat::Code
                    && span.content.start <= cut.start && cut.end <= span.content.end)
                {
                    // 代码跨度中的换行会变成空格。切开两侧代码，让断行位于反引号外。
                    if cut.start == span.content.start && cut.end == span.content.end {
                        cut = span.range();
                    } else if cut.start == span.content.start {
                        cut.start = span.open.start;
                        text.push_str(&source[span.open.clone()]);
                    } else if cut.end == span.content.end {
                        cut.end = span.close.end;
                        text.insert_str(0, &source[span.close.clone()]);
                    } else {
                        text.insert_str(0, &source[span.close.clone()]);
                        text.push_str(&source[span.open.clone()]);
                    }
                }
                let caret = cut.start + text.len();
                return Ok(replace(cut, text, caret));
            }
            // 标题下划线 "- " 不是空列表项。源码回车保留原文，只延续缩进和引用前缀。
            if matches!(intent, EditIntent::Newline)
                && let Some((outer, tail)) = before.split_once('-') && tail.starts_with(' ')
                && parsed.nodes.iter().any(|node| node.kind == "heading" && node.source.start < start
                    && range.start <= node.source.end
                    && parsed.setext_underline(&node.source).is_some_and(|line| line.start == start))
            {
                let caret = range.start + ending.len() + outer.len();
                return Ok(replace(range, format!("{ending}{outer}"), caret));
            }
            let prefix = if literal {
                before[..before.len() - before.trim_start_matches([' ', '\t']).len()].into()
            } else {
                continuation(before)
            };
            let empty_tail = source[range.end..].split('\n').next().unwrap_or("").trim().is_empty();
            if !literal && range.is_empty() && empty_tail {
                let mut cursor = before.len() - before.trim_start_matches([' ', '\t']).len();
                let mut last_quote = None;
                while before.as_bytes().get(cursor) == Some(&b'>') {
                    last_quote = Some(cursor);
                    cursor += 1;
                    cursor += before[cursor..].len() - before[cursor..].trim_start_matches([' ', '\t']).len();
                }
                if let Some(last_quote) = last_quote.filter(|_| cursor == before.len()) {
                    let outer = &before[..last_quote];
                    let continuing = parsed.nodes.iter()
                        .filter(|node| node.kind == "quote" && node.source.start <= range.start && range.start <= node.source.end)
                        .min_by_key(|node| node.source.len())
                        .is_some_and(|node| node.source.start < start);
                    // 已有引用正文必须保留一个空行，否则下一次输入会成为引用的懒续行。
                    // 嵌套引用每次只退出最内层，并保留外层前缀。
                    let text = if continuing { format!("{outer}{ending}{outer}") } else { outer.into() };
                    let caret = start + text.len();
                    return Ok(replace(start..range.end, text, caret));
                }
            }
            if !literal
                && empty_tail
                && structural_prefix_len(before)
                    .is_some_and(|length| before[length..].trim().is_empty())
            {
                return Ok(replace(start..range.end, String::new(), start));
            }
            let text = if matches!(intent, EditIntent::ParagraphBreak)
                && !literal
                && prefix.contains('>')
                && prefix.trim_matches([' ', '\t', '>']).is_empty()
            {
                // 引用内 Enter 仍是段落边界；单换行会在输入后变成上一段的 SoftBreak。
                // 正文起点只新增一个空行，避免在前面重复插入空段。
                if before.strip_prefix(prefix.as_str()).is_some_and(|text| !text.trim().is_empty()) {
                    format!("{ending}{prefix}{ending}{prefix}")
                } else {
                    format!("{ending}{prefix}")
                }
            } else if matches!(intent, EditIntent::ParagraphBreak)
                && !literal
                && structural_prefix_len(before).is_none()
            {
                format!("{ending}{ending}{prefix}")
            } else {
                format!("{ending}{prefix}")
            };
            let caret = range.start + text.len();
            Ok(replace(range, text, caret))
        }
        EditIntent::Backspace | EditIntent::Delete => {
            let backward = matches!(intent, EditIntent::Backspace);
            let mut cut = range;
            if cut.is_empty() {
                if backward {
                    if cut.start == 0 {
                        if base == 0 {
                            return Ok(EditResult { edits: Vec::new(), selection, template_update: None });
                        }
                        return Err(ControlError::NeedsContext("需要前一窗口以继续删除".into()));
                    }
                    let start = line_start(source, cut.start);
                    // 未闭合围栏的 EOF 也是代码正文落点，行内的 "- " 只删一个字符。
                    if structural_prefix_len(&source[start..cut.start]) == Some(cut.start - start)
                        && !parsed.nodes.iter().any(|node| node.kind == "code"
                            && node.source.start <= cut.start && cut.start <= node.source.end)
                    {
                        return Ok(replace(start..cut.end, String::new(), start));
                    }
                    cut.start = source[..cut.start]
                        .grapheme_indices(true)
                        .last()
                        .map(|(at, _)| at)
                        .unwrap_or(0);
                } else {
                    if cut.end == source.len() {
                        return Err(ControlError::NeedsContext("需要后一窗口以继续删除".into()));
                    }
                    cut.end += source[cut.end..]
                        .graphemes(true)
                        .next()
                        .map(str::len)
                        .unwrap_or(0);
                }
            }
            let caret = cut.start;
            Ok(replace(cut, String::new(), caret))
        }
        EditIntent::InsertCodeBlock(language) => {
            insert_wrapped_block(parsed, selection, range, Some(&language), "", true)
        }
        EditIntent::InsertMathBlock => insert_wrapped_block(parsed, selection, range, None, "", true),
        EditIntent::InsertDetails => insert_details(parsed, range),
        EditIntent::InsertDiagram(template) => insert_wrapped_block(parsed, selection, range, Some("mermaid"), &template, false),
        EditIntent::InsertBlockAt { block, caret } => {
            let prefix = block.get(..caret).ok_or(ControlError::InvalidRange)?;
            let eol = line_ending(source, range.start);
            let normalized = block.replace('\n', eol);
            let caret_in_block = prefix.replace('\n', eol).len();
            let mut result = apply(parsed, selection, EditIntent::InsertBlock(block))?;
            let edit = result.edits.first().ok_or(ControlError::InvalidRange)?;
            let start = edit.inserted_text.find(&normalized).ok_or(ControlError::InvalidRange)?;
            result.selection = DocumentSelection::caret(edit.from_byte + (start + caret_in_block) as u64);
            Ok(result)
        }
        EditIntent::InsertBlock(block) => {
            let eol = line_ending(source, range.start);
            let before_source = &source[..range.start];
            let after_source = &source[range.end..];
            let before_breaks = before_source[before_source.trim_end_matches(['\r', '\n']).len()..]
                .bytes()
                .filter(|b| *b == b'\n')
                .count();
            let after_breaks = after_source
                [..after_source.len() - after_source.trim_start_matches(['\r', '\n']).len()]
                .bytes()
                .filter(|b| *b == b'\n')
                .count();
            // 分隔线不能误变成前一段的 Setext 标题，HTML 块也不能吞掉后一段。
            let before = eol.repeat(if before_source.is_empty() {
                0
            } else {
                2usize.saturating_sub(before_breaks)
            });
            let after = eol.repeat(if after_source.is_empty() {
                2
            } else {
                2usize.saturating_sub(after_breaks)
            });
            let text = format!("{before}{}{after}", block.replace('\n', eol));
            let caret = range.start + text.len();
            Ok(replace(range, text, caret))
        }
        EditIntent::InsertParagraph { before } => {
            if !parsed.context.ancestors.is_empty() {
                return Err(ControlError::NeedsContext(
                    "在片段外层容器前后插入段落需要宿主定位完整顶层块".into(),
                ));
            }
            let block = parsed
                .nodes
                .iter()
                .filter(|node| node.parent.is_none())
                .find(|node| node.source.start <= range.start && range.start <= node.source.end)
                .map(|node| node.source.clone())
                .unwrap_or(range.start..range.start);
            let at = if before { block.start } else { block.end };
            let eol = line_ending(source, at);
            // 未闭合围栏直到文件末尾都属于代码；块后插段必须先显式闭合。
            let closing = if before { None } else {
                super::code_blocks::FencedCode::at(parsed, range.start)
                    .filter(|code| code.body.end == at)
                    .and_then(|code| code.closing_suffix(source))
            };
            let closing_len = closing.as_ref().map_or(0, String::len);
            let text = format!("{}{eol}{eol}", closing.unwrap_or_default());
            let caret = if before {
                at
            } else if at < source.len() {
                // 有些块范围已包含行末换行，闭围栏则可能恰好截止在标记后。
                let consumed = usize::from(closing_len == 0 && source[..at].ends_with('\n'));
                at + closing_len + (2 - consumed) * eol.len()
            } else {
                at + text.len()
            };
            Ok(replace(at..at, text, caret))
        }
        EditIntent::Link { label, target } => {
            let label = label
                .replace('\\', "\\\\")
                .replace('[', "&#91;")
                .replace(']', "&#93;");
            let target = target
                .replace('\\', "\\\\")
                .replace('(', "\\(")
                .replace(')', "\\)");
            let text = format!("[{label}]({target})");
            let caret = range.start + text.len();
            Ok(replace(range, text, caret))
        }
    }
}

pub fn map_selection(selection: DocumentSelection, edits: &[SourceEdit]) -> DocumentSelection {
    let map = |point: u64| {
        let mut shift: i128 = 0;
        for edit in edits {
            if point < edit.from_byte {
                break;
            }
            if point <= edit.to_byte {
                return (edit.from_byte as i128 + shift + edit.inserted_text.len() as i128) as u64;
            }
            shift += edit.inserted_text.len() as i128 - (edit.to_byte - edit.from_byte) as i128;
        }
        (point as i128 + shift) as u64
    };
    DocumentSelection {
        anchor_byte: map(selection.anchor_byte),
        head_byte: map(selection.head_byte),
    }
}
pub fn line_start(source: &str, at: usize) -> usize {
    source[..at].rfind('\n').map_or(0, |p| p + 1)
}
fn insert_details(parsed: &ParsedWindow, range: Range<usize>) -> Result<EditResult, ControlError> {
    let source = &*parsed.source;
    if !parsed.context.ancestors.is_empty() || parsed.nodes.iter().any(|node| matches!(node.kind, "code" | "table" | "html") && node.source.contains(&range.start)) {
        return Err(ControlError::NeedsContext("当前容器内的折叠块需要完整结构；原文已保留".into()));
    }
    let eol = line_ending(source, range.start);
    let before_source = &source[..range.start];
    let after_source = &source[range.end..];
    let before_breaks = before_source[before_source.trim_end_matches(['\r', '\n']).len()..].bytes().filter(|byte| *byte == b'\n').count();
    let after_breaks = after_source[..after_source.len() - after_source.trim_start_matches(['\r', '\n']).len()].bytes().filter(|byte| *byte == b'\n').count();
    let before = if before_source.is_empty() { String::new() } else { eol.repeat(2usize.saturating_sub(before_breaks)) };
    let after = eol.repeat(2usize.saturating_sub(after_breaks));
    let header = format!("<details>{eol}<summary></summary>{eol}{eol}");
    let selected = &source[range.clone()];
    let ending = if selected.ends_with('\n') { "" } else { eol };
    let inserted = format!("{before}{header}{selected}{ending}</details>{after}");
    let caret = parsed.identity.from_byte + (range.start + before.len() + "<details>".len() + eol.len() + "<summary>".len()) as u64;
    Ok(EditResult { edits: vec![SourceEdit { from_byte: parsed.identity.from_byte + range.start as u64, to_byte: parsed.identity.from_byte + range.end as u64, inserted_text: inserted }], selection: DocumentSelection::caret(caret), template_update: None })
}

pub(super) fn fence_language(language: &str) -> &str {
    if language.len() <= 32 && language.bytes().all(|b| b.is_ascii_alphanumeric() || b"_+#.-".contains(&b)) {
        language
    } else {
        ""
    }
}

/// 保留选区原文和方向，围栏长度根据正文计算，避免内容中的反引号提前结束代码块。
fn insert_wrapped_block(
    parsed: &ParsedWindow,
    selection: DocumentSelection,
    range: Range<usize>,
    language: Option<&str>,
    default_body: &str,
    toggle_existing: bool,
) -> Result<EditResult, ControlError> {
    let source = &*parsed.source;
    let base = parsed.identity.from_byte;
    let in_code = parsed.nodes.iter().any(|node| {
        node.kind == "code" && node.source.start <= range.start && range.start < node.source.end
    });
    let in_math = parsed.events.iter().any(|(event, span)| {
        matches!(event, pulldown_cmark::Event::DisplayMath(_))
            && span.start <= range.start && range.start < span.end
    });
    if in_code && language.is_some() && toggle_existing {
        let node = parsed.nodes.iter().find(|node| node.kind == "code" && node.source.start <= range.start && range.start < node.source.end).unwrap();
        if node.parent.is_some() || !parsed.context.ancestors.is_empty() || range.end > node.source.end {
            return Err(ControlError::NeedsContext("嵌套或跨窗口代码块需要完整结构；原文已保留".into()));
        }
        return unwrap_fenced_block(parsed, selection, node.source.clone(), true);
    }
    if in_math && language.is_none() && toggle_existing {
        let span = parsed.events.iter().find_map(|(event, span)| {
            (matches!(event, pulldown_cmark::Event::DisplayMath(_)) && span.start <= range.start && range.start < span.end).then(|| span.clone())
        }).unwrap();
        if !parsed.context.ancestors.is_empty() || range.end > span.end {
            return Err(ControlError::NeedsContext("嵌套或跨窗口公式块需要完整结构；原文已保留".into()));
        }
        return unwrap_fenced_block(parsed, selection, span, false);
    }
    if in_code || in_math {
        return Err(ControlError::Unsupported("不能在代码块或公式块中插入另一种块；原文已保留".into()));
    }
    let eol = line_ending(source, range.start);
    let before_source = &source[..range.start];
    let after_source = &source[range.end..];
    let before_breaks = before_source[before_source.trim_end_matches(['\r', '\n']).len()..]
        .bytes().filter(|byte| *byte == b'\n').count();
    let after_breaks = after_source[..after_source.len() - after_source.trim_start_matches(['\r', '\n']).len()]
        .bytes().filter(|byte| *byte == b'\n').count();
    let before = eol.repeat(if before_source.is_empty() { 0 } else { 2usize.saturating_sub(before_breaks) });
    let after = eol.repeat(2usize.saturating_sub(after_breaks));
    let selected = &source[range.clone()];
    let body = if selected.is_empty() { default_body } else { selected };
    if language.is_none() && body.contains("$$") { return Err(ControlError::Unsupported("选区包含公式块围栏；原文已保留".into())); }
    let (opening, closing) = if let Some(language) = language {
        let ticks = body.split(|ch| ch != '`').map(str::len).max().unwrap_or(0).saturating_add(1).max(3);
        let fence = "`".repeat(ticks);
        let language = fence_language(language);
        (format!("{fence}{language}{eol}"), fence)
    } else {
        (format!("$${eol}"), "$$".to_string())
    };
    // 空公式只保留围栏之间的一次换行；空行会把两个 $$ 解析成独立段落。
    let ending = if body.ends_with('\n') || (language.is_none() && body.is_empty()) { "" } else { eol };
    if body.len().saturating_add(opening.len()).saturating_add(ending.len()).saturating_add(closing.len()) > crate::text_document::MAX_SEMANTIC_BYTES {
        return Err(ControlError::NeedsContext("转换后的块超过语义窗口预算；选区原文已保留".into()));
    }
    let inserted = format!("{before}{opening}{body}{ending}{closing}{after}");
    let content_start = base + (range.start + before.len() + opening.len()) as u64;
    let content_end = content_start + body.len() as u64;
    let selected_after = if range.is_empty() {
        DocumentSelection::caret(content_start)
    } else if selection.anchor_byte <= selection.head_byte {
        DocumentSelection { anchor_byte: content_start, head_byte: content_end }
    } else {
        DocumentSelection { anchor_byte: content_end, head_byte: content_start }
    };
    Ok(EditResult {
        edits: vec![SourceEdit { from_byte: base + range.start as u64, to_byte: base + range.end as u64, inserted_text: inserted }],
        selection: selected_after,
        template_update: None,
    })
}

/// 仅在当前窗口包含完整围栏时拆除；不读取或复制窗口外的正文。
fn unwrap_fenced_block(parsed: &ParsedWindow, selection: DocumentSelection, span: Range<usize>, code: bool) -> Result<EditResult, ControlError> {
    let raw = &parsed.source[span.clone()];
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    let suffix = &raw[trimmed.len()..];
    let (mut content_start, mut content_end) = if code {
        let first_end = trimmed.find('\n').ok_or_else(|| ControlError::NeedsContext("代码围栏不完整；原文已保留".into()))? + 1;
        let close_start = trimmed.rfind('\n').map(|at| at + 1).ok_or_else(|| ControlError::NeedsContext("代码围栏不完整；原文已保留".into()))?;
        let opening = trimmed[..first_end].trim();
        let closing = trimmed[close_start..].trim();
        let character = opening.chars().next().unwrap_or(' ');
        let length = opening.chars().take_while(|ch| *ch == character).count();
        if !matches!(character, '`' | '~') || length < 3 || closing.len() < length || !closing.chars().all(|ch| ch == character) || close_start < first_end {
            return Err(ControlError::NeedsContext("代码围栏不完整；原文已保留".into()));
        }
        (first_end, close_start)
    } else {
        if !trimmed.starts_with("$$") || !trimmed.ends_with("$$") || trimmed.len() < 4 {
            return Err(ControlError::NeedsContext("公式围栏不完整；原文已保留".into()));
        }
        (2, trimmed.len() - 2)
    };
    if !code && raw[content_start..].starts_with("\r\n") { content_start += 2; }
    else if !code && raw[content_start..].starts_with('\n') { content_start += 1; }
    if raw[..content_end].ends_with("\r\n") { content_end -= 2; }
    else if raw[..content_end].ends_with('\n') { content_end -= 1; }
    if content_end < content_start { content_end = content_start; }
    let content = &raw[content_start..content_end];
    let inserted = format!("{content}{suffix}");
    let base = parsed.identity.from_byte;
    let body_start = base + (span.start + content_start) as u64;
    let mapped = |position: u64| base + span.start as u64 + position.saturating_sub(body_start).min(content.len() as u64);
    Ok(EditResult {
        edits: vec![SourceEdit { from_byte: base + span.start as u64, to_byte: base + span.end as u64, inserted_text: inserted }],
        selection: DocumentSelection { anchor_byte: mapped(selection.anchor_byte), head_byte: mapped(selection.head_byte) },
        template_update: None,
    })
}

pub fn line_ending(source: &str, at: usize) -> &str {
    if let Some(end) = source[at..].find('\n') {
        if at + end > 0 && source.as_bytes()[at + end - 1] == b'\r' {
            "\r\n"
        } else {
            "\n"
        }
    } else if let Some(end) = source[..at].rfind('\n') {
        if end > 0 && source.as_bytes()[end - 1] == b'\r' {
            "\r\n"
        } else {
            "\n"
        }
    } else {
        "\n"
    }
}
pub(super) fn selected_lines(source: &str, range: Range<usize>) -> Vec<Range<usize>> {
    let mut start = line_start(source, range.start);
    let mut lines = Vec::new();
    loop {
        let end = source[start..]
            .find('\n')
            .map_or(source.len(), |p| start + p);
        let content_end = if end > start && source.as_bytes()[end - 1] == b'\r' {
            end - 1
        } else {
            end
        };
        lines.push(start..content_end);
        if end == source.len() || end + 1 >= range.end {
            break;
        }
        start = end + 1;
    }
    lines
}
pub(super) fn continuation(before: &str) -> String {
    let indent = &before[..before.len() - before.trim_start_matches([' ', '\t']).len()];
    let rest = &before[indent.len()..];
    // > 后的空格不是必需语法；保留手写前缀，避免 Enter 插入块外空行。
    if let Some(quoted) = rest.strip_prefix('>') {
        return format!("{indent}>{}", continuation(quoted));
    }
    for marker in [
        "- [ ] ", "- [x] ", "- [X] ", "* [ ] ", "* [x] ", "* [X] ", "+ [ ] ", "+ [x] ", "+ [X] ",
    ] {
        if rest.starts_with(marker) {
            return format!("{indent}{}[ ] ", &marker[..2]);
        }
    }
    for marker in ["- ", "* ", "+ ", "> "] {
        if rest.starts_with(marker) {
            return format!("{indent}{marker}");
        }
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && matches!(rest.as_bytes().get(digits), Some(b'.' | b')'))
        && rest.as_bytes().get(digits + 1) == Some(&b' ')
    {
        if let Ok(number) = rest[..digits].parse::<u64>() {
            return format!(
                "{indent}{}{} ",
                number.saturating_add(1),
                &rest[digits..digits + 1]
            );
        }
    }
    indent.into()
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ListKind {
    Bullet,
    Ordered,
    Task,
}
fn list_marker(line: &str) -> Option<(usize, ListKind)> {
    if [
        "- [ ] ", "- [x] ", "- [X] ", "* [ ] ", "* [x] ", "* [X] ", "+ [ ] ", "+ [x] ", "+ [X] ",
    ]
    .iter()
    .any(|p| line.starts_with(p))
    {
        return Some((6, ListKind::Task));
    }
    if ["- ", "* ", "+ "].iter().any(|p| line.starts_with(p)) {
        return Some((2, ListKind::Bullet));
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && matches!(line.as_bytes().get(digits), Some(b'.' | b')'))
        && line.as_bytes().get(digits + 1) == Some(&b' ')
    {
        Some((digits + 2, ListKind::Ordered))
    } else {
        None
    }
}
fn outer_prefix(line: &str) -> usize {
    let mut offset = 0;
    loop {
        offset += line[offset..].len() - line[offset..].trim_start_matches([' ', '\t']).len();
        if line[offset..].starts_with("> ") {
            offset += 2;
        } else {
            return offset;
        }
    }
}
pub(crate) fn structural_prefix_len(line: &str) -> Option<usize> {
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    let rest = &line[indent..];
    for prefix in [
        "- [ ] ", "- [x] ", "- [X] ", "* [ ] ", "* [x] ", "* [X] ", "+ [ ] ", "+ [x] ", "+ [X] ",
        "- ", "* ", "+ ", "> ",
    ] {
        if rest.starts_with(prefix) {
            return Some(indent + prefix.len());
        }
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && matches!(rest.as_bytes().get(digits), Some(b'.' | b')'))
        && rest.as_bytes().get(digits + 1) == Some(&b' ')
    {
        return Some(indent + digits + 2);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nomo_mark::parse::fixture;
    fn edited(parsed: &ParsedWindow, edits: &[SourceEdit]) -> String {
        let mut source = parsed.source.to_string();
        for edit in edits.iter().rev() {
            source.replace_range(
                (edit.from_byte - 100) as usize..(edit.to_byte - 100) as usize,
                &edit.inserted_text,
            );
        }
        source
    }

    #[test]
    fn issue_208_backspace_moves_from_blank_paragraph_to_image_without_editing() {
        for eol in ["\n", "\r\n"] {
            for image in [
                "![图](photo.png)",
                "![图](data:image/png;base64,YWJj){width=30% align=right}",
                "<img src=\"photo.png\" width=\"120\">",
                "<p align=\"center\">\n  <img src=\"photo.png\" alt=\"图\">\n</p>",
            ] {
                let image = image.replace('\n', eol);
                let before = format!("前文{eol}{eol}{image}");
                let end = before.find(&format!("{eol}</p>")).unwrap_or(before.len());
                for (breaks, after) in [(1, ""), (2, ""), (2, "\n\n后文")] {
                    let blank = format!("{before}{}", eol.repeat(breaks));
                    let text = format!("{blank}{}", after.replace('\n', eol));
                    let parsed = fixture(&text);
                    let base = parsed.identity.from_byte;
                    let at = DocumentSelection::caret(base + blank.len() as u64);
                    let moved = apply_semantic(&parsed, at, EditIntent::Backspace).unwrap();
                    assert!(moved.edits.is_empty(), "{text:?}: {moved:?}");
                    assert_eq!(moved.selection, DocumentSelection::caret(base + end as u64), "{text:?}");
                    let removed = apply_semantic(&parsed, moved.selection, EditIntent::Backspace).unwrap();
                    let deleted = edited(&parsed, &removed.edits);
                    assert!(deleted.starts_with("前文") && !deleted.contains("photo.png") && !deleted.contains("data:image"), "{deleted:?}");
                }
            }
        }
    }

    #[test]
    fn issue_208_enter_then_backspace_preserves_the_image_and_only_moves_one_row() {
        use EditIntent::{Backspace, ParagraphBreak};
        assert_eq!(semantic_keys("![图](a)|\n\n后文", vec![ParagraphBreak, Backspace]), "![图](a)|\n\n\n\n后文");
        assert_eq!(semantic_keys("![图](a)\n\n\n\n|", vec![Backspace]), "![图](a)\n\n|");
        assert_eq!(semantic_keys("行内![图](a)|", vec![Backspace]), "行内|");
        let parsed = fixture("![图](a)\r\n\r\n");
        let raw = apply(&parsed, DocumentSelection::caret(parsed.identity.to_byte), Backspace).unwrap();
        assert_eq!(edited(&parsed, &raw.edits), "![图](a)\r\n");
    }

    #[test]
    fn issue_208_selected_image_deletes_and_undo_restores_its_source_and_selection() {
        use crate::nomo_mark::{native_port::NativeWindowPort, session_window::WindowRequest};
        for image in [
            "![图](photo.png)",
            "![图](./My Image.assets/示例 (1).png \"标题\"){width=50%}",
            "![图](data:image/png;base64,YWJj){width=30% align=right}",
            "<p align=\"center\">\n  <img src=\"photo.png\" alt=\"图\">\n</p>",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let source = format!("前文\n\n{image}\n\n\n\n后文");
            let port = NativeWindowPort::open(dir.path().into(), "image".into(), None, Some(source.clone())).unwrap();
            let start = source.find("<img").unwrap_or("前文\n\n".len());
            for intent in [EditIntent::Backspace, EditIntent::Delete] {
                let revision = port.status().unwrap().revision;
                let loaded = port.load_nearby_group(revision, 0, &WindowRequest::default()).unwrap();
                let parsed = ParsedWindow::parse(loaded.input, "image", 0, loaded.context).unwrap();
                let hit = super::super::image_properties::image_range_at(&parsed, start).unwrap();
                let selection = DocumentSelection { anchor_byte: hit.end as u64, head_byte: hit.start as u64 };
                let operation = format!("delete-{intent:?}");
                let result = apply_semantic(&parsed, selection, intent).unwrap();
                let rev = port.submit(DocumentTransaction {
                    base_revision: revision, operation_id: operation.clone(), history_group_id: operation,
                    edits: result.edits, selection_before: selection, selection_after: result.selection, template_update: result.template_update,
                }).unwrap();
                let deleted = port.copy_range(rev, 0..port.status().unwrap().byte_length).unwrap();
                assert_eq!(deleted, "前文\n\n\n\n\n\n后文");
                let (rev, restored) = port.history(rev, false).unwrap();
                assert_eq!(restored, Some(selection));
                assert_eq!(port.copy_range(rev, 0..source.len() as u64).unwrap(), source);
            }
        }
    }

    #[test]
    fn selection_replacement_repairs_both_markdown_edges_only_in_semantic_mode() {
        use EditIntent::{Delete, Replace};
        for (case, expected) in [
            ("One |**bold** then [examp|le](https://example.org/) end", "One X|[le](https://example.org/) end"),
            ("[ex|ample](url) and **bo|ld** end", "[ex](url)X|**ld** end"),
            ("|a [**bo|ld**](url)", "X|[**ld**](url)"),
            ("a [**bo|ld**](url) b|c", "a [**bo**](url)X|c"),
            ("|a `code|word`", "X|`word`"),
            ("a **|bold** an|d", "a X|d"),
            ("a **b|ol|d**", "a **bX|d**"),
            ("a [link](url) |before|", "a [link](url) X|"),
            ("a\n\n```rust\nfn |test() {}\n```\n\nEnd|.", "a\n\n```rust\nfn \n```\nX|."),
            ("a |start\n\n```rust\nfn |test() {}\n```", "a X|\n```rust\ntest() {}\n```"),
        ] {
            let start = case.find('|').unwrap();
            let end = case.rfind('|').unwrap() - 1;
            let source = case.replace('|', "");
            let parsed = fixture(&source);
            for (a, b) in [(start, end), (end, start)] {
                let selection = DocumentSelection { anchor_byte: 100 + a as u64, head_byte: 100 + b as u64 };
                let result = apply_semantic(&parsed, selection, Replace("X".into())).unwrap();
                let mut actual = edited(&parsed, &result.edits);
                assert!(result.selection.range().is_empty());
                actual.insert((result.selection.head_byte - 100) as usize, '|');
                assert_eq!(actual, expected, "{case}");
                let raw = apply(&parsed, selection, Delete).unwrap();
                assert_eq!(edited(&parsed, &raw.edits), format!("{}{}", &source[..start], &source[end..]));
            }
        }
    }

    fn semantic_keys(input: &str, intents: Vec<EditIntent>) -> String {
        let mut at = input.find('|').unwrap();
        let mut source = input.replacen('|', "", 1);
        for intent in intents {
            let window = DocumentWindow { document_id: "keys".into(), revision: 1, from_byte: 0,
                to_byte: source.len() as u64, text: source.clone(), inline_templates: Vec::new() };
            let parsed = ParsedWindow::parse(window, "keys", 0, WindowContext::Complete).unwrap();
            let result = apply_semantic(&parsed, DocumentSelection::caret(at as u64), intent).unwrap();
            for edit in result.edits.into_iter().rev() {
                source.replace_range(edit.from_byte as usize..edit.to_byte as usize, &edit.inserted_text);
            }
            at = result.selection.head_byte as usize;
        }
        source.insert(at, '|');
        source
    }

    #[test]
    fn backspace_at_document_start_is_silent_but_later_windows_need_context() {
        for (input, expected) in [("|", "|"), ("|正文", "|正文"), ("文|", "|")] {
            assert_eq!(semantic_keys(input, vec![EditIntent::Backspace, EditIntent::Backspace]), expected);
        }
        let later = fixture("正文");
        let start = DocumentSelection::caret(later.identity.from_byte);
        assert!(matches!(apply(&later, start, EditIntent::Backspace), Err(ControlError::NeedsContext(_))));
    }

    #[test]
    fn aligned_image_deletion_restores_plain_typing_for_each_default_alignment() {
        use super::super::{image_properties::{ImageProperties, image_range_at}, quick_insert};
        use EditIntent::{Backspace, Delete, Replace};
        for align in ["left", "center", "right"] {
            for eol in ["\n", "\r\n"] {
                let image = ImageProperties { src: "https://example.org/image.png".into(), alt: "示例".into(),
                    title: String::new(), width: "60%".into(), align: align.into() };
                let block = image.write("", false, eol).unwrap();
                let prefix = format!("上文{eol}{eol}");
                let before = fixture(&prefix);
                let caret = DocumentSelection::caret(before.identity.to_byte);
                let mut insert = apply_semantic(&before, caret, Replace(block.clone())).unwrap();
                quick_insert::continue_after_block(&before, &mut insert).unwrap();
                let source = edited(&before, &insert.edits);
                assert_eq!(source, format!("{prefix}{block}{eol}{eol}"));
                let parsed = fixture(&source);
                let hit = image_range_at(&parsed, source.find("<img").unwrap()).unwrap();
                assert_eq!(&source[hit.clone()], image.html(false));
                let start = parsed.identity.from_byte + hit.start as u64;
                let end = parsed.identity.from_byte + hit.end as u64;
                let selected = DocumentSelection { anchor_byte: start, head_byte: end };
                for (selection, intent) in [
                    (DocumentSelection::caret(start), Delete),
                    (DocumentSelection::caret(end), Backspace),
                    (selected, Delete),
                    (DocumentSelection { anchor_byte: end, head_byte: start }, Backspace),
                    (selected, Replace(String::new())),
                ] {
                    let result = apply_semantic(&parsed, selection, intent).unwrap();
                    assert_eq!(result.edits.len(), 1);
                    assert_eq!(result.selection, caret);
                    let text = edited(&parsed, &result.edits);
                    assert_eq!(text, format!("{prefix}{eol}{eol}"));
                    let plain = fixture(&text);
                    assert!(plain.html_fragments.is_empty());
                    let typed = apply_semantic(&plain, result.selection, Replace("正文".into())).unwrap();
                    assert_eq!(edited(&plain, &typed.edits), format!("{prefix}正文{eol}{eol}"));
                }
            }
        }
    }

    #[test]
    fn aligned_image_deletion_includes_only_recognized_markdown_attributes() {
        use super::super::image_properties::{ImageProperties, image_range_at};
        let original = "![示例](https://example.org/image.png)";
        let mut image = ImageProperties::read(original).unwrap();
        image.align = "center".into();
        let manual = image.write(original, true, "\n").unwrap();
        assert!(manual.ends_with("{align=center}"));
        for (markup, width, align) in [
            (manual.as_str(), "", "center"),
            ("![图](a.png) {width=320 align=\"right\"}", "320", "right"),
            ("![图][ref]{align=left}", "", "left"),
            (original, "", ""),
        ] {
            let source = format!("前{markup}{{保留}}\n\n[ref]: a.png");
            let parsed = fixture(&source);
            let hit = image_range_at(&parsed, "前".len()).unwrap();
            assert_eq!(&source[hit.clone()], markup);
            let properties = super::super::table_inline::image_properties(&parsed, &hit).unwrap();
            assert_eq!((properties.width.as_str(), properties.align.as_str()), (width, align));
            let start = parsed.identity.from_byte + hit.start as u64;
            let end = parsed.identity.from_byte + hit.end as u64;
            let selected = DocumentSelection { anchor_byte: start, head_byte: end };
            for selection in [selected, DocumentSelection::caret(end)] {
                let result = apply_semantic(&parsed, selection, EditIntent::Backspace).unwrap();
                assert_eq!(edited(&parsed, &result.edits), "前{保留}\n\n[ref]: a.png");
                assert_eq!(result.selection, DocumentSelection::caret(start));
            }
        }
    }

    #[test]
    fn aligned_image_deletion_preserves_other_html_and_source_mode() {
        let img = "<img src='photo.png'>";
        for (html, expected) in [
            ("<P ALIGN='CENTER'> \t@ </P>", ""),
            ("<div align='right'>@</div>", ""),
            ("<p align=right>@</p>\n<p>下文</p>", "\n<p>下文</p>"),
            ("<p>@</p>", "<p></p>"),
            ("<p align='unknown'>@</p>", "<p align='unknown'></p>"),
            ("<p align=left id='a'>@</p>", "<p align=left id='a'></p>"),
            ("<p class='figure' align=left>@</p>", "<p class='figure' align=left></p>"),
            ("<p align=left style='color:red'>@</p>", "<p align=left style='color:red'></p>"),
            ("<p align=left data-x='1'>@</p>", "<p align=left data-x='1'></p>"),
            ("<p align=center>图注@{正文}</p>", "<p align=center>图注{正文}</p>"),
            ("<p align=center>@<img src='b'></p>", "<p align=center><img src='b'></p>"),
            ("<p align=center>@&nbsp;</p>", "<p align=center>&nbsp;</p>"),
            ("<p align=center><a href='doc'>@</a></p>", "<p align=center><a href='doc'></a></p>"),
            ("<p align=center>@<span></span></p>", "<p align=center><span></span></p>"),
            ("<p align=center>@<!-- note --></p>", "<p align=center><!-- note --></p>"),
            ("<div align=center><p>@</p></div>", "<div align=center><p></p></div>"),
        ] {
            let source = html.replace('@', img);
            let parsed = fixture(&source);
            let hit = super::super::image_properties::image_range_at(&parsed, html.find('@').unwrap()).unwrap();
            assert_eq!(&source[hit], img);
            let start = parsed.identity.from_byte + html.find('@').unwrap() as u64;
            let selection = DocumentSelection { anchor_byte: start, head_byte: start + img.len() as u64 };
            let raw = apply(&parsed, selection, EditIntent::Delete).unwrap();
            assert_eq!(edited(&parsed, &raw.edits), html.replace('@', ""));
            let deleted = apply_semantic(&parsed, selection, EditIntent::Delete).unwrap();
            assert_eq!(edited(&parsed, &deleted.edits), expected, "{html}");
        }
    }

    #[test]
    fn aligned_image_deletion_undo_redo_restores_source_and_selection() {
        use super::super::native_port::NativeWindowPort;
        let dir = tempfile::tempdir().unwrap();
        let source = "<p align=\"right\">\r\n  <img src=\"https://example.org/a.png\">\r\n</p>\r\n\r\n尾段";
        let port = NativeWindowPort::open(dir.path().into(), "image".into(), None, Some(source.into())).unwrap();
        let parsed = ParsedWindow::parse(port.read_window(0, 0..source.len() as u64).unwrap(),
            "image", 0, WindowContext::Complete).unwrap();
        let image = &parsed.html_fragments[0].cells[0].runs[0].source;
        let before = DocumentSelection { anchor_byte: image.start as u64, head_byte: image.end as u64 };
        let change = apply_semantic(&parsed, before, EditIntent::Backspace).unwrap();
        let revision = port.submit(DocumentTransaction {
            base_revision: 0, operation_id: "delete".into(), history_group_id: "delete".into(),
            edits: change.edits, selection_before: before, selection_after: change.selection, template_update: change.template_update,
        }).unwrap();
        let (undo, selection) = port.history(revision, false).unwrap();
        assert_eq!(selection, Some(before));
        assert_eq!(port.copy_range(undo, 0..port.status().unwrap().byte_length).unwrap(), source);
        let (redo, selection) = port.history(undo, true).unwrap();
        assert_eq!(selection, Some(DocumentSelection::caret(0)));
        assert_eq!(port.copy_range(redo, 0..port.status().unwrap().byte_length).unwrap(), "\r\n\r\n尾段");
        port.close(true).unwrap();
    }

    #[test]
    fn hidden_style_enter_keeps_the_issue_206_tags_out_of_the_new_paragraph() {
        use EditIntent::{ParagraphBreak as Enter, Replace};
        let open = r#"<span style="font-family:&quot;PingFangSC-Regular&quot;;color:#2d2d2dff;background-color:#ffffffff">"#;
        let leading = fixture(&format!("\n\n{open}BCD</span>E"));
        let first_text = 2 + open.len();
        // 分段后有两个可见行首，按原始字节距离会误选上一行的 0。
        let nearest = |at: usize| [0, first_text].into_iter().min_by_key(|pos| pos.abs_diff(at));
        assert_eq!(leading.styles.nearest_caret(2, nearest), Some(first_text));
        assert_eq!(leading.styles.nearest_caret(0, nearest), Some(0));
        for eol in ["\n", "\r\n"] {
            let tail = format!("{eol}{open}</span>");
            let input = format!("A{open}B|</span>{tail}");
            let pending = semantic_keys(&input, vec![Enter]);
            let at = pending.find('|').unwrap();
            let parsed = fixture(&pending.replace('|', ""));
            assert!(parsed.blank_paragraphs.contains(&at), "{pending:?}");
            assert!(parsed.with_blank_paragraphs(parsed.display_events(&[])).iter()
                .any(|(event, range)| matches!(event, pulldown_cmark::Event::Start(pulldown_cmark::Tag::Paragraph))
                    && range == &(at..at)));
            assert_eq!(semantic_keys(&input, vec![Enter, Replace("x".into())]),
                format!("A{open}B</span>{eol}{eol}x|{tail}"));
        }
        for (input, expected) in [
            ("<span>|AB</span>", "\n\n|<span>AB</span>"),
            ("A<span>B|</span>C", "A<span>B</span>\n\n|C"),
            ("A<span>B|C</span>D", "A<span>B</span>\n\n<span>|C</span>D"),
            ("A<span><font face='x'>B|C</font></span>", "A<span><font face='x'>B</font></span>\n\n<span><font face='x'>|C</font></span>"),
            ("- <span>B|C</span>", "- <span>B</span>\n- <span>|C</span>"),
            ("A<span>B|</span><font>C</font>", "A<span>B</span>\n\n|<font>C</font>"),
        ] {
            assert_eq!(semantic_keys(input, vec![Enter]), expected, "{input}");
        }
    }

    #[test]
    fn hidden_style_edits_skip_markers_but_keep_visible_text_editable() {
        use EditIntent::{Backspace, Delete, Replace, SoftBreak};
        for (input, intent, expected) in [
            ("A<span>BC|</span>D", Replace("x".into()), "A<span>BCx|</span>D"),
            ("A<span>BC|</span>D", Backspace, "A<span>B|</span>D"),
            ("A<span>BC|</span>D", Delete, "A<span>BC</span>|"),
            ("A|<span>BC</span>D", Delete, "A<span>|C</span>D"),
            ("A<span>|BC</span>D", Backspace, "|<span>BC</span>D"),
            ("A|<span></span>😀B", Delete, "A<span></span>|B"),
            ("A<span>B|</span>", Delete, "A<span>B|</span>"),
            ("A<span>B|</span>C", SoftBreak, "A<span>B</span>  \n|C"),
        ] {
            assert_eq!(semantic_keys(input, vec![intent]), expected, "{input}");
        }
        let parsed = fixture("A<span>BC</span>DE");
        for (start, end, expected) in [
            (1, 8, "A<span>xC</span>DE"),
            (8, 17, "A<span>Bx</span>E"),
            (17, 8, "A<span>Bx</span>E"),
            (0, 8, "x<span>C</span>DE"),
            (0, 18, "x"),
        ] {
            let selection = DocumentSelection { anchor_byte: 100 + start, head_byte: 100 + end };
            let result = apply_semantic(&parsed, selection, Replace("x".into())).unwrap();
            assert_eq!(edited(&parsed, &result.edits), expected);
        }
        assert!(fixture("A `<span>x</span>`").styles.is_empty());
        assert!(fixture("A<span class=\"comment-inline\" data-comment=\"c\"></span>").styles.is_empty());
        let raw = apply(&parsed, DocumentSelection::caret(109), EditIntent::Newline).unwrap();
        assert_eq!(edited(&parsed, &raw.edits), "A<span>BC\n</span>DE");
    }

    #[test]
    fn middle_list_exit_has_a_visible_editable_paragraph() {
        use EditIntent::{ParagraphBreak as Enter, Replace};
        use pulldown_cmark::{Event, Tag, TagEnd};
        for (first, last) in [("- A", "- B"), ("1. A", "2. B"), ("- [x] A", "- [ ] B")] {
            for eol in ["\n", "\r\n"] {
                let input = format!("{first}|{eol}{last}");
                let exit = semantic_keys(&input, vec![Enter, Enter]);
                assert_eq!(exit, format!("{first}{eol}{eol}|{eol}{eol}{last}"));
                let at = exit.find('|').unwrap();
                let parsed = fixture(&exit.replace('|', ""));
                assert_eq!(parsed.blank_paragraphs, [at]);
                let events = parsed.with_blank_paragraphs(parsed.display_events(&[]));
                assert!(events.windows(4).any(|events| matches!(events[0].0, Event::End(TagEnd::Item))
                    && matches!(events[1].0, Event::Start(Tag::Paragraph)) && events[1].1 == (at..at)
                    && matches!(events[2].0, Event::End(TagEnd::Paragraph))
                    && matches!(events[3].0, Event::Start(Tag::Item))), "{events:?}");
                assert_eq!(semantic_keys(&exit, vec![Replace("中文".into())]),
                    format!("{first}{eol}{eol}中文|{eol}{eol}{last}"));
                assert_eq!(semantic_keys(&exit, vec![EditIntent::Backspace]), format!("{first}|{eol}{eol}{last}"));
                assert!(fixture(&format!("{first}{eol}{eol}{last}")).blank_paragraphs.is_empty());
            }
        }
        assert_eq!(semantic_keys("> - A|\n> - B", vec![Enter, Enter]), "> - A\n> \n> |\n> \n> - B");
        assert_eq!(fixture("> - A\n> \n> \n> \n> - B").blank_paragraphs, [11]);
    }

    #[test]
    fn explicit_break_keeps_the_caret_during_composition_and_deletes_atomically() {
        use EditIntent::{SoftBreak, Replace, Backspace, Delete};
        use pulldown_cmark::Event;
        for eol in ["\n", "\r\n"] {
            for (first, prefix, tail) in [
                ("a", "", ""), ("- a", "  ", ""), ("- a", "  ", "\n- b"),
                ("1. a", "   ", "\n2. b"), ("- [x] a", "  ", "\n- [ ] b"),
                ("> a", "> ", ""), ("> [!NOTE]\n> a", "> ", ""), ("> - a", ">   ", ""),
                ("- a\n  - b", "    ", ""),
            ] {
                let first = first.replace('\n', eol);
                // 无换行的单行文档没有 CRLF 信息，补上前一段作为本地换行依据。
                let first = if eol == "\r\n" && !first.contains('\n') && tail.is_empty() {
                    format!("上文{eol}{eol}{first}")
                } else { first };
                let tail = tail.replace('\n', eol);
                let input = format!("{first}|{tail}");
                let pending = semantic_keys(&input, vec![SoftBreak]);
                assert_eq!(pending, format!("{first}  {eol}{prefix}|{tail}"));
                let at = pending.find('|').unwrap();
                for word in ["", "z", "zhong", "中"] {
                    let line = pending.replace('|', word);
                    let parsed = fixture(&line);
                    let events = parsed.with_blank_paragraphs(parsed.display_events(&[]));
                    assert!(events.iter().any(|(e, r)| matches!(e, Event::HardBreak) && *r == (first.len()..at)),
                        "{line:?} {events:?}");
                    assert!(!events.iter().any(|(e, _)| matches!(e, Event::Text(t) if t.as_ref() == "x")));
                    assert!(parsed.blank_paragraphs.is_empty(), "{line:?} {:?}", parsed.blank_paragraphs);
                }
                assert_eq!(semantic_keys(&pending, vec![Backspace]), input);
                let with_text = semantic_keys(&pending, vec![Replace("汉".into())]);
                assert_eq!(with_text, format!("{first}  {eol}{prefix}汉|{tail}"));
                let before = format!("{first}|  {eol}{prefix}汉{tail}");
                assert_eq!(semantic_keys(&before, vec![Delete]), format!("{first}|汉{tail}"));
            }
        }
        for (input, expected) in [
            ("a|", "a  \n  \n|"),
            ("- a|", "- a  \n    \n  |"),
            ("- 啊|\n- 你", "- 啊  \n    \n  |\n- 你"),
            ("- 啊|\r\n- 你", "- 啊  \r\n    \r\n  |\r\n- 你"),
            ("> a|\n> b", "> a  \n>   \n> |\n> b"),
        ] {
            let twice = semantic_keys(input, vec![SoftBreak, SoftBreak]);
            assert_eq!(twice, expected);
            let p = fixture(&twice.replace('|', ""));
            assert_eq!(p.events.iter().filter(|(e, _)| matches!(e, Event::HardBreak)).count(), 2, "{:?}", p.events);
        }
    }

    #[test]
    fn blank_inputs_and_existing_separators_do_not_lose_their_boundaries() {
        use EditIntent::{SoftBreak, Delete, ParagraphBreak as Enter};
        use pulldown_cmark::Event;
        for (start, expected) in [
            ("- A\n\n|\n\n- B", "- A\n\n  \n|\n\n- B"),
            ("1. A\n\n|", "1. A\n\n  \n|"),
            ("> - A\n> \n> |\n> \n> - B", "> - A\n> \n>   \n> |\n> \n> - B"),
        ] {
            assert_eq!(semantic_keys(start, vec![SoftBreak]), expected);
        }
        for start in ["|", "|ab", "- |", "- |abc", "> |", "> |abc", "- A\n\n|\n\n- B",
            "1. A\n\n|", "> - A\n> \n> |\n> \n> - B"] {
            let next = semantic_keys(start, vec![SoftBreak]);
            let at = next.find('|').unwrap();
            let parsed = fixture(&next.replace('|', ""));
            assert!(parsed.events.iter().any(|(e, r)| matches!(e, Event::HardBreak) && r.end == at), "{next:?}: {:?}", parsed.events);
        }
        for s in ["a  \n\nb", "- a  \n\n- b", "a  \n\n---", "a  \n\n", "> a\n>   \n> b"] {
            let parsed = fixture(s);
            assert!(!parsed.events.iter().any(|(event, _)| matches!(event, Event::HardBreak)), "{s:?}: {:?}", parsed.events);
        }
        for s in ["`a  \n  \nb`", "```\nfoo  \n\n```"] {
            let parsed = fixture(s);
            assert!(!parsed.events.iter().any(|(event, _)| matches!(event, Event::Code(t) | Event::Text(t) if t.contains('x'))));
        }
        assert!(fixture("- a\n  >\n  >\n  >\n- b").blank_paragraphs.is_empty());
        assert_eq!(semantic_keys("> - A\n> \n> |\n> \n> - B", vec![Delete]), "> - A\n> \n> - |B");
        assert_eq!(semantic_keys("1. A\n   1. |\n2. B", vec![Enter]), "1. A\n2. |\n3. B");
    }

    #[test]
    fn node_specific_enter_and_task_backspace_preserve_content() {
        use EditIntent::{SoftBreak, ParagraphBreak as Enter, Backspace};
        assert_eq!(semantic_keys("# A|B", vec![SoftBreak]), "# A\n\n|B");
        assert_eq!(semantic_keys("[^1]: A|B", vec![SoftBreak]), "[^1]: A\n\n|B");
        assert_eq!(semantic_keys("[^1]: |AB", vec![SoftBreak]), "|\n\n[^1]: AB");
        assert_eq!(semantic_keys("**A|**", vec![SoftBreak]), "**A**  \n|");
        assert_eq!(semantic_keys("`a|b`", vec![SoftBreak]), "`a`  \n`|b`");
        assert_eq!(semantic_keys("- [x] |A\n  - B", vec![Backspace]), "- |A\n  - B");
        assert_eq!(semantic_keys("8. A|\n9. B\n   - C", vec![Enter]), "8. A\n9. |\n10. B\n    - C");
        assert_eq!(semantic_keys("8. A|\n9. B\n   - C", vec![Enter, Enter]), "8. A\n\n|\n\n9. B\n   - C");
        let p = fixture("| a | b |");
        let change = apply_semantic(&p, DocumentSelection::caret(p.identity.to_byte), Enter).unwrap();
        let output = edited(&p, &change.edits);
        assert_eq!(output, "| a | b |\n| --- | --- |\n|  |  |");
        let table = fixture(&output);
        let at = change.selection;
        assert_eq!(table.source.as_bytes()[(at.head_byte - table.identity.from_byte) as usize], b' ');
        for intent in [Enter, SoftBreak] {
            let r = apply_semantic(&table, at, intent).unwrap();
            assert_eq!(r.edits[0].inserted_text, "<br>");
        }
    }

    #[test]
    fn footnote_definition_stays_editable_through_the_first_word() {
        use EditIntent::{Replace, ParagraphBreak};
        use pulldown_cmark::{Event, Tag};
        for prefix in ["[^1]:", "a[^z]\n\n[^z]: "] {
            let parsed = fixture(prefix);
            assert!(super::super::editing_rules::trailing_prefix(&parsed).is_none());
            let events = parsed.with_blank_paragraphs(parsed.display_events(&[]));
            assert!(events.iter().any(|(e,r)| matches!(e, Event::Start(Tag::Paragraph)) && r.start == prefix.len()), "{events:?}");
        }
        let result = semantic_keys("[^1]:|", vec![Replace(" ".into()), Replace("你".into()), Replace("好".into()),
            ParagraphBreak, Replace("x".into())]);
        assert_eq!(result, "[^1]: 你好\n\nx|");
    }

    #[test]
    fn highlight_uses_original_delimiters_and_skips_literals() {
        let p = fixture("甲 ==你好== ==ok==");
        assert_eq!(p.inline.iter().filter(|s| s.format == InlineFormat::Highlight).count(), 2);
        for span in &p.inline {
            assert_eq!(&p.source[span.open.clone()], "==");
            assert_eq!(&p.source[span.close.clone()], "==");
        }
        for text in ["== x ==", "a===x===", "\x60==x==\x60", "\\==x==", "~~~\n==x==\n~~~"] {
            assert!(!fixture(text).inline.iter().any(|s| s.format == InlineFormat::Highlight), "{text:?}");
        }
    }

    #[test]
    fn typed_document_blocks_have_single_entry_and_preserve_surroundings() {
        use EditIntent::ParagraphBreak as Enter;
        assert_eq!(semantic_keys("---|", vec![Enter]), "---\n|---\n\n");
        assert_eq!(semantic_keys("---|\r\n\r\nbody", vec![Enter]), "---\r\n|---\r\n\r\nbody");
        assert_eq!(semantic_keys("p\n\n---|", vec![Enter]), "p\n\n---\n\n|");
        assert_eq!(semantic_keys("***|", vec![Enter]), "***\n\n|");
        assert_eq!(semantic_keys("[toc]|", vec![Enter]), "<!-- toc -->\n<!-- /toc -->\n\n|");
        assert_eq!(semantic_keys("# H\r\n\r\n[TOC]|", vec![Enter]),
            "# H\r\n\r\n<!-- toc -->\r\n<!-- /toc -->\r\n\r\n|");
        for input in ["abc[toc]|", "p\n[toc]|", "> [toc]|", "- [toc]|", "~~~\n[toc]|\n~~~"] {
            assert!(!semantic_keys(input, vec![Enter]).contains("<!-- toc -->"));
        }
    }

    #[test]
    fn backspace_removes_only_the_adjacent_rule_in_semantic_mode() {
        use EditIntent::{Backspace, ParagraphBreak as Enter, Replace, ToggleRule};
        for (before, after) in [
            ("---|", "|"), ("前文\n\n---\n|", "前文\n\n|"),
            ("前文\r\n\r\n***\r\n\r\n|", "前文\r\n\r\n|"),
            ("___|\n\n后文", "|\n\n后文"),
            ("前文\n\n---\n\n|\n\n后文", "前文\n\n|\n\n后文"),
            ("***\n\n- - -\n\n|", "***\n\n|"),
            ("***\n\n\n\n|", "***\n\n|"),
            ("> ---|", "> |"),
            ("前文---|", "前文--|"), ("标题\n---|", "标题\n--|"),
            ("~~~\n---|\n~~~", "~~~\n--|\n~~~"),
            ("前文\n\n---\n\n|后文", "前文\n\n---\n|后文"),
        ] {
            assert_eq!(semantic_keys(before, vec![Backspace]), after, "{before:?}");
        }
        assert!(semantic_keys("---\ntitle: 文档\n---\n\n|", vec![Backspace]).starts_with("---\ntitle: 文档\n---"));
        assert_eq!(semantic_keys("前文\n\n---|", vec![Enter, Backspace, Replace("继续".into())]), "前文\n\n继续|");
        assert_eq!(semantic_keys("前文|", vec![ToggleRule, Backspace]), "前文\n\n|");
        let parsed = fixture("---");
        let raw = apply(&parsed, DocumentSelection::caret(parsed.identity.to_byte), Backspace).unwrap();
        assert_eq!(edited(&parsed, &raw.edits), "--");
    }

    #[test]
    fn semantic_keys_delete_empty_heading_in_one_backspace() {
        for level in 1..=6 {
            assert_eq!(semantic_keys("上文\r\n\r\n|", vec![EditIntent::Heading(level), EditIntent::Backspace]), "上文|");
        }
        for (before, after) in [
            ("### |", "|"), ("### |\r\n\r\n正文", "|正文"),
            ("前\n### |\n后", "前|\n\n后"), ("前\n\n### |\n\n后", "前|\n\n后"),
            ("前\n\n\n\n### |", "前\n\n|"), ("> ### |", "> |"),
            ("### AB|", "### A|"), ("```\n### |\n```", "```\n###|\n```"),
        ] {
            assert_eq!(semantic_keys(before, vec![EditIntent::Backspace]), after, "{before:?}");
        }
    }

    #[test]
    fn semantic_keys_exit_quote_without_leaving_an_empty_paragraph() {
        use EditIntent::{ParagraphBreak as Enter, Replace};
        for (before, after) in [
            ("> 引用|", "> 引用\n\n外|"), (">引用|", ">引用\n\n外|"),
            ("> a\r\n>\r\n> b|", "> a\r\n>\r\n> b\r\n\r\n外|"),
            ("> > 内|", "> > 内\n> \n> 外|"), ("> [!NOTE]\n> 注|", "> [!NOTE]\n> 注\n\n外|"),
            ("> 引用|\n\n后文", "> 引用\n\n外|\n\n后文"),
        ] {
            assert_eq!(semantic_keys(before, vec![Enter, Enter, Replace("外".into())]), after, "{before:?}");
        }
        assert_eq!(semantic_keys("> a|", vec![Enter, Replace("b".into())]), "> a\n> \n> b|");
        assert_eq!(semantic_keys("> a\n> \n> \n> \n> |", vec![Enter]), "> a\n> \n> \n\n|");
        assert_eq!(semantic_keys("> a\n> |", vec![Enter]), "> a\n\n|");
    }
    #[test]
    fn toggles_preserve_nested_markup_and_unmodified_line_endings() {
        let parsed = fixture("a\r\n**粗*斜***\nb");
        let at = 100 + parsed.source.find('斜').unwrap() as u64;
        let result = apply(
            &parsed,
            DocumentSelection::caret(at),
            EditIntent::ToggleInline(InlineFormat::Strong),
        )
        .unwrap();
        assert_eq!(edited(&parsed, &result.edits), "a\r\n粗*斜*\nb");
        assert_eq!(result.selection.head_byte, at - 2);
    }
    #[test]
    fn empty_template_and_grapheme_delete_do_not_split_unicode() {
        let parsed = fixture("a👨‍👩‍👧‍👦");
        let result = apply(
            &parsed,
            DocumentSelection::caret(100 + parsed.source.len() as u64),
            EditIntent::Backspace,
        )
        .unwrap();
        assert_eq!(edited(&parsed, &result.edits), "a");
        let result = apply(
            &parsed,
            DocumentSelection::caret(101),
            EditIntent::ToggleInline(InlineFormat::Strong),
        )
        .unwrap();
        assert_eq!(result.selection.head_byte, 103);
        assert_eq!(edited(&parsed, &result.edits), "a****👨‍👩‍👧‍👦");
    }
    #[test]
    fn newline_uses_local_ending_and_resets_task_checkbox() {
        let parsed = fixture("- [x] 完成\r\nnext\n");
        let at = parsed.source.find('\r').unwrap();
        let result = apply(
            &parsed,
            DocumentSelection::caret(100 + at as u64),
            EditIntent::Newline,
        )
        .unwrap();
        assert_eq!(
            edited(&parsed, &result.edits),
            "- [x] 完成\r\n- [ ] \r\nnext\n"
        );
    }
    #[test]
    fn empty_checked_and_ordered_items_exit_without_affecting_code() {
        for source in ["- [x] ", "12. ", "* [X] "] {
            let parsed = fixture(source);
            let result = apply(
                &parsed,
                DocumentSelection::caret(100 + source.len() as u64),
                EditIntent::Newline,
            )
            .unwrap();
            assert_eq!(edited(&parsed, &result.edits), "");
        }
        let parsed = fixture("```text\n- [x] \n```\n");
        let at = parsed.source.find("\n```").unwrap();
        let result = apply(
            &parsed,
            DocumentSelection::caret(100 + at as u64),
            EditIntent::Newline,
        )
        .unwrap();
        assert_eq!(edited(&parsed, &result.edits), "```text\n- [x] \n\n```\n");
    }
    #[test]
    fn html_paragraph_break_preserves_styles_without_copying_anchors() {
        use EditIntent::{ParagraphBreak as Enter, SoftBreak, Replace, Backspace, Delete};
        assert_eq!(semantic_keys("<p>A|B</p>", vec![Enter, Backspace]), "<p>A|B</p>");
        assert_eq!(semantic_keys("<p>A|</p><p>B</p>", vec![Delete]), "<p>A|B</p>");
        assert_eq!(semantic_keys("<p>A</p><p id='keep'>|B</p>", vec![Backspace]), "<p>A</p><p id='keep'>|B</p>");
        assert_eq!(
            semantic_keys("<p id='intro' align='center'><span style='color:red'>A|B</span></p>", vec![Enter, Replace("<&".into())]),
            "<p id='intro' align='center'><span style='color:red'>A</span></p><p align=\"center\"><span style='color:red'>&lt;&amp;|B</span></p>"
        );
        assert_eq!(semantic_keys("<p><span>A|</span>B</p>", vec![Enter]), "<p><span>A</span></p><p>|B</p>");
        assert_eq!(semantic_keys("<p>A|B</p>", vec![SoftBreak]), "<p>A<br>|B</p>");
        assert_eq!(semantic_keys("<div><p>A|B</p></div>", vec![Enter]), "<div><p>A</p><p>|B</p></div>");
        assert_eq!(semantic_keys("A<kbd id='key'><small>X|Y</small></kbd>", vec![Enter]),
            "A<kbd id='key'><small>X</small></kbd>\n\n<kbd><small>|Y</small></kbd>");
    }

    #[test]
    fn html_format_toggle_keeps_independent_attributes_and_original_spelling() {
        use EditIntent::ToggleInline;
        let source = "Prefix <b data-id='abc' STYLE = \"color:red; padding:4px\">ABC</b> end";
        let parsed = fixture(source);
        let start = 100 + source.find("ABC").unwrap() as u64;
        let full = DocumentSelection { anchor_byte: start, head_byte: start + 3 };
        for selection in [full, DocumentSelection::caret(start + 1)] {
            let out = apply_semantic(&parsed, selection, ToggleInline(InlineFormat::Strong)).unwrap();
            assert_eq!(edited(&parsed, &out.edits), "Prefix <span data-id='abc' STYLE = \"color:red; padding:4px\">ABC</span> end");
        }
        assert_eq!(semantic_keys("A<sub id='note'>X|Y</sub>", vec![ToggleInline(InlineFormat::Superscript)]),
            "A<sup id='note'>X|Y</sup>");
    }

    #[test]
    fn html_semantic_edits_cross_style_tags_and_delete_whole_entities() {
        use EditIntent::{Backspace, Delete, Replace};
        for entity in ["&amp;", "&#160;", "&#x4E2D;"] {
            assert_eq!(semantic_keys(&format!("A{entity}|B"), vec![Backspace]), "A|B");
            assert_eq!(semantic_keys(&format!("A|{entity}B"), vec![Delete]), "A|B");
            assert_eq!(semantic_keys(&format!("<p>A<span>{entity}</span>|B</p>"), vec![Backspace]), "<p>A<span>|</span>B</p>");
        }
        assert_eq!(semantic_keys("A `&amp;|`", vec![Backspace]), "A `&amp|`");
        assert_eq!(semantic_keys("<p>A|<span>BC</span></p>", vec![Delete]), "<p>A<span>|C</span></p>");
        let source = "<p><span style='color:red'><b>AB</b></span><font color='green'>CD</font></p>";
        let parsed = fixture(source);
        let selection = DocumentSelection {
            anchor_byte: 100 + source.find("B<").unwrap() as u64,
            head_byte: 100 + source.find("D<").unwrap() as u64,
        };
        let out = apply_semantic(&parsed, selection, Replace("X&".into())).unwrap();
        assert_eq!(edited(&parsed, &out.edits),
            "<p><span style='color:red'><b>AX&amp;</b></span><font color='green'>D</font></p>");
    }

    #[test]
    fn semantic_paragraph_and_html_text_edits_keep_valid_source() {
        let parsed = fixture("中文\r\n");
        let result = apply_semantic(
            &parsed,
            DocumentSelection::caret(106),
            EditIntent::ParagraphBreak,
        )
        .unwrap();
        assert_eq!(edited(&parsed, &result.edits), "中文\r\n\r\n\r\n");
        let html = "<table data-nomo-table=\"semantic\"><tbody><tr><td><p><strong>abc</strong> xyz</p></td></tr></tbody></table>";
        let parsed = fixture(html);
        let from = html.find("bc").unwrap();
        let to = html.find("yz").unwrap();
        let result = apply_semantic(
            &parsed,
            DocumentSelection {
                anchor_byte: 100 + from as u64,
                head_byte: 100 + to as u64,
            },
            EditIntent::Replace("中<&".into()),
        )
        .unwrap();
        let output = edited(&parsed, &result.edits);
        assert!(output.contains("<strong>a中&lt;&amp;</strong>yz"));
        assert_eq!(fixture(&output).html_tables.len(), 1);
        let at = parsed.html_tables[0].cells[0].runs[0].source.start;
        assert!(
            apply_semantic(
                &parsed,
                DocumentSelection::caret(100 + at as u64),
                EditIntent::Backspace
            )
            .unwrap()
            .edits
            .is_empty()
        );
    }
    #[test]
    fn block_exit_targets_the_rendered_blank_before_typing() {
        use EditIntent::{InsertParagraph, ParagraphBreak, Replace};
        for eol in ["\n", "\r\n"] {
            for block in ["```ts\nx|\n```", "<details>\n<summary>title</summary>\n\nin|\n</details>"] {
                let block = block.replace('\n', eol);
                for next in ["", "a"] {
                    let input = format!("{block}{eol}{eol}{next}");
                    let exit = semantic_keys(&input, vec![InsertParagraph { before: false }]);
                    let at = exit.find('|').unwrap();
                    let suffix = if next.is_empty() { String::new() } else { format!("{eol}{eol}{next}") };
                    assert_eq!(exit, format!("{}{eol}{eol}|{suffix}", block.replace('|', "")));
                    assert_eq!(fixture(&exit.replace('|', "")).blank_paragraphs, [at], "{exit:?}");
                    let output = semantic_keys(&exit, vec![Replace("out".into()), ParagraphBreak, Replace("后".into())]);
                    assert_eq!(output, format!("{}{eol}{eol}out{eol}{eol}后|{suffix}", block.replace('|', "")));
                }
            }
        }
    }
    #[test]
    fn paragraph_insertion_keeps_existing_blocks_and_eol() {
        for eol in ["\n", "\r\n"] {
            let input = format!("```ts{eol}x|{eol}```{eol}{eol}a");
            let after = semantic_keys(&input, vec![EditIntent::InsertParagraph { before: false }, EditIntent::Replace("y".into())]);
            assert_eq!(after, format!("```ts{eol}x{eol}```{eol}{eol}y|{eol}{eol}a"));
        }
        for before in [true, false] {
            let parsed = fixture("# 标题\r\n\r\n正文\r\n");
            let result = apply(
                &parsed,
                DocumentSelection::caret(102),
                EditIntent::InsertParagraph { before },
            )
            .unwrap();
            let output = edited(&parsed, &result.edits);
            assert_eq!(result.edits.len(), 1);
            assert_eq!(result.edits[0].from_byte, result.edits[0].to_byte);
            assert_eq!(result.edits[0].inserted_text, "\r\n\r\n");
            assert!(
                fixture(&output)
                    .blank_paragraphs
                    .contains(&((result.selection.head_byte - 100) as usize))
            );
            assert!(output.contains("# 标题\r\n"));
            assert!(output.ends_with("正文\r\n"));
        }
    }
    #[test]
    fn setext_source_enter_preserves_the_underline_and_exits_real_empty_lists() {
        for eol in ["\n", "\r\n"] {
            for (first, marker, prefix) in [
                ("hallo", "- ", ""), ("hallo", "-", ""), ("hallo", "--- ", ""),
                ("hallo", "  -   ", "  "), ("> hallo", "> - ", "> "), ("标题", "= ", ""),
                ("> > hallo", "> > - ", "> > "),
            ] {
                for tail in ["", "asd"] {
                    let head = format!("{first}{eol}{marker}");
                    let rest = if tail.is_empty() { String::new() } else { format!("{eol}{tail}") };
                    let parsed = fixture(&format!("{head}{rest}"));
                    let at = parsed.identity.from_byte + head.len() as u64;
                    let result = apply(&parsed, DocumentSelection::caret(at), EditIntent::Newline).unwrap();
                    assert_eq!(edited(&parsed, &result.edits), format!("{head}{eol}{prefix}{rest}"));
                    assert_eq!(result.selection, DocumentSelection::caret(at + (eol.len() + prefix.len()) as u64));
                }
            }
            let head = format!("hallo{eol}- ");
            let parsed = fixture(&format!("{head}{eol}asd"));
            let selection = DocumentSelection {
                anchor_byte: parsed.identity.to_byte,
                head_byte: parsed.identity.from_byte + head.len() as u64,
            };
            let result = apply(&parsed, selection, EditIntent::Newline).unwrap();
            assert_eq!(edited(&parsed, &result.edits), format!("{head}{eol}"));

            let paragraph = format!("hallo{eol}{eol}");
            let parsed = fixture(&format!("{paragraph}- "));
            let result = apply(&parsed, DocumentSelection::caret(parsed.identity.to_byte), EditIntent::Newline).unwrap();
            assert_eq!(edited(&parsed, &result.edits), paragraph);
        }
    }

    #[test]
    fn list_conversion_skips_paragraph_separators_before_numbering() {
        let source = "甲\n\n乙\n\n丙";
        let parsed = fixture(source);
        let base = parsed.identity.from_byte;
        for (prefix, expected) in [
            ("- ", "- 甲\n\n- 乙\n\n- 丙"),
            ("1. ", "1. 甲\n\n2. 乙\n\n3. 丙"),
            ("- [ ] ", "- [ ] 甲\n\n- [ ] 乙\n\n- [ ] 丙"),
        ] {
            let selection = DocumentSelection { anchor_byte: parsed.identity.to_byte, head_byte: base };
            let result = apply_semantic(&parsed, selection, EditIntent::LinePrefix(prefix.into())).unwrap();
            assert_eq!(edited(&parsed, &result.edits), expected);
            assert_eq!(result.selection.head_byte, base + prefix.len() as u64);
            assert_eq!(result.selection.anchor_byte, base + expected.len() as u64);
            let converted = fixture(expected);
            assert_eq!(converted.nodes.iter().filter(|node| node.kind == "item").count(), 3);
        }
    }

    #[test]
    fn list_conversion_keeps_blank_lines_and_allows_starting_an_empty_item() {
        for (source, expected) in [
            ("A\r\n \t\r\nB\r\n\r\nC", "1. A\r\n \t\r\n2. B\r\n\r\n3. C"),
            ("> A\n> \n> B\n>\n> C", "> 1. A\n> \n> 2. B\n>\n> 3. C"),
            ("A\nB\nC", "1. A\n2. B\n3. C"),
            ("1. A\n\n2. B", "A\n\nB"),
        ] {
            let parsed = fixture(source);
            let selection = DocumentSelection {
                anchor_byte: parsed.identity.from_byte,
                head_byte: parsed.identity.to_byte,
            };
            let result = apply(&parsed, selection, EditIntent::LinePrefix("1. ".into())).unwrap();
            assert_eq!(edited(&parsed, &result.edits), expected);
        }
        for prefix in ["- ", "1. ", "- [ ] "] {
            assert_eq!(
                semantic_keys("正文\n\n|", vec![EditIntent::LinePrefix(prefix.into())]),
                format!("正文\n\n{prefix}|")
            );
        }
    }

    #[test]
    fn list_type_switches_replace_markers_and_keep_quotes_and_line_endings() {
        let text = "> - [x] one\r\n> - [ ] two\n";
        let parsed = fixture(text);
        let result = apply(
            &parsed,
            DocumentSelection {
                anchor_byte: 100,
                head_byte: 100 + text.len() as u64,
            },
            EditIntent::LinePrefix("1. ".into()),
        )
        .unwrap();
        assert_eq!(edited(&parsed, &result.edits), "> 1. one\r\n> 2. two\n");
        let parsed = fixture("> 1. one\r\n> 2. two\n");
        let result = apply(
            &parsed,
            DocumentSelection {
                anchor_byte: 100,
                head_byte: 100 + parsed.source.len() as u64,
            },
            EditIntent::LinePrefix("1. ".into()),
        )
        .unwrap();
        assert_eq!(edited(&parsed, &result.edits), "> one\r\n> two\n");
        assert_eq!(continuation("> + [X] done"), "> + [ ] ");
    }
}
