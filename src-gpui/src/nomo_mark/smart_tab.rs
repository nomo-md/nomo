//! Tab 只读取当前窗口已解析的边界。移动使用局部字节，删除沿用模板事务。
use super::{
    commands::{EditIntent, EditResult},
    html_table::InlineAtom,
    mapping::local_range,
    parse::ParsedWindow,
    protocol::DocumentSelection,
    template_projection,
};
use pulldown_cmark::{Event, Tag};

#[derive(Debug)]
pub(super) enum Action {
    Move(usize),
    Remove(EditResult),
}

pub(super) fn action(
    parsed: &ParsedWindow,
    selection: DocumentSelection,
    backwards: bool,
) -> Option<Action> {
    let context = &parsed.context;
    if !selection.range().is_empty()
        || context.source_only
        || context.code_slice.is_some()
        || matches!(
            context.paged_object.as_deref(),
            Some("fence" | "math_display" | "unclosed_math_display"
                | "front_matter" | "unclosed_front_matter")
        )
    {
        return None;
    }
    let base = parsed.identity.from_byte;
    let source = &parsed.source;
    let at = local_range(source, base, selection.range()).ok()?.start;

    // 两端严格排除，下一次 Tab 才能命中外层，或交还表格、列表。
    let end = parsed.inline.partition_point(|span| span.open.start < at);
    let mut target = parsed.inline[..end]
        .iter()
        .rev()
        .find(|span| at < span.close.end)
        .map(|span| span.range());

    // 行内公式及自动链接不一定有 InlineSpan。块内的括号也应保留原缩进键。
    for (event, range) in &parsed.events {
        if !range.contains(&at) {
            continue;
        }
        let inline = match event {
            Event::Start(Tag::CodeBlock(_)) | Event::DisplayMath(_) | Event::Rule => return None,
            Event::Start(Tag::HtmlBlock)
                if base == 0 && range.start == 0 && source.starts_with("---") => return None,
            Event::InlineMath(_) | Event::Start(Tag::Link { .. }) => true,
            Event::InlineHtml(raw) => raw.starts_with("<!--") && raw.ends_with("-->"),
            _ => false,
        };
        if inline && range.start < at && target.as_ref().is_none_or(|outer| range.len() < outer.len()) {
            target = Some(range.clone());
        }
    }

    // HTML 表格把公式和注释作为单个对象，源码光标可以落在其标签或内容中。
    if let Some(cell) = parsed.html_cell_at(at)
        && let Some(run) = cell.runs.iter().find(|run| {
            run.source.start < at && at < run.source.end
                && matches!(run.atom, Some(InlineAtom::Math(_) | InlineAtom::Comment(_)))
        })
    {
        target = Some(run.source.clone());
    }

    // 手写的星号可能是普通文字或分隔线。只有格式命令创建的空模板可删除。
    if !backwards && let Some(template) = context.inline_templates.iter().find(|t| {
        t.open_end_byte == selection.head_byte
            && t.close_start_byte == selection.head_byte
            && t.valid_in(source, base)
    }) {
        let intent = EditIntent::ToggleInline(template.format);
        return template_projection::command(parsed, selection, &intent).map(Action::Remove);
    }
    if let Some(range) = target {
        return Some(Action::Move(if backwards { range.start } else { range.end }));
    }
    if backwards {
        return None;
    }
    let ch = source[at..].chars().next()?;
    if !")]}\"'）］｝】〕〗〙〛〉》」』”’»›".contains(ch)
        || source[..at].bytes().rev().take_while(|&b| b == b'\\').count() % 2 != 0
    {
        return None;
    }
    // 排除单词中的撇号和紧接正文的开引号。
    let before = &source[..at];
    let after = &source[at + ch.len_utf8()..];
    if matches!(ch, '\'' | '’') && before.as_bytes().last().is_some_and(u8::is_ascii_alphabetic)
        && after.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    if matches!(ch, '\'' | '"') && (before.is_empty() || before.ends_with(char::is_whitespace))
        && after.starts_with(char::is_alphanumeric) {
        return None;
    }
    Some(Action::Move(at + ch.len_utf8()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nomo_mark::parse::fixture;

    fn check_move(text: &str, at: usize, backwards: bool, expected: usize) {
        let parsed = fixture(text);
        let selection = DocumentSelection::caret(parsed.identity.from_byte + at as u64);
        let result = action(&parsed, selection, backwards);
        assert!(matches!(result, Some(Action::Move(pos)) if pos == expected),
            "{text:?} at {at}, backwards={backwards}, expected {expected}, got {result:?}");
    }

    #[test]
    fn leaves_the_innermost_format_in_either_direction() {
        for inner in [
            "**重点**", "_重点_", "~~重点~~", "``重`点``", "<u>重点</u>", "<mark>重点</mark>",
            "[重点](https://example.com/a(b))", "$重点$", r"\(重点\)", "^重点^", "<!-- 重点 -->",
        ] {
            let text = format!("前😀 {inner} 后");
            let start = "前😀 ".len();
            let end = start + inner.len();
            for at in [text.find('重').unwrap(), text.find('点').unwrap(), end - 1] {
                check_move(&text, at, false, end);
                check_move(&text, at, true, start);
            }
        }
        let text = "**[前 $x$ 后](https://example.org)**";
        let math = text.find('x').unwrap();
        let link_end = text.find(')').unwrap() + 1;
        check_move(text, math, false, math + 2);
        check_move(text, math + 2, false, link_end);
        check_move(text, link_end, false, text.len());
        check_move(text, math, true, math - 1);
        check_move(text, math - 1, true, 2);
        check_move(text, 2, true, 0);
        check_move(text, text.find("org").unwrap(), false, link_end);
    }

    #[test]
    fn source_in_an_html_cell_leaves_the_math_object_before_its_parent() {
        let text = r#"<table><tr><td><b><span class="math-inline" data-tex="x">$x$</span></b></td></tr></table>"#;
        let at = text.find("x$").unwrap();
        let end = text.find("</b>").unwrap();
        check_move(text, at, false, end);
        check_move(text, end, false, end + "</b>".len());
        check_move(text, at, true, text.find("<span").unwrap());
    }

    #[test]
    fn skips_only_one_adjacent_closer_and_respects_backslash_parity() {
        for ch in ")]}\"'）】」』》〉”’".chars() {
            let text = format!("中文{ch}》");
            check_move(&text, "中文".len(), false, text.len() - '》'.len_utf8());
        }
        check_move(r"\\)", 2, false, 3);
        check_move("**(x)**", 4, false, 7);
        check_move("‘好’呀", "‘好".len(), false, "‘好’".len());
    }

    #[test]
    fn declines_literal_text_blocks_and_invalid_or_nonempty_selections() {
        for marked in [
            "普|通", "字| 」", "左|「", "无|**", "**|**", "字 **|** 字", r"\*|*", r"\|)",
            "don|'t", "字 |\"开头\"", "don|’t",
            "___|_", "```rs\nx|)\n```", "    x|)", "$$\nx|)\n$$", "\\[\nx|)\n\\]",
        ] {
            let parsed = fixture(&marked.replace('|', ""));
            let caret = DocumentSelection::caret(parsed.identity.from_byte + marked.find('|').unwrap() as u64);
            for backwards in [true, false] {
                assert!(action(&parsed, caret, backwards).is_none(), "{marked}");
            }
        }
        let mut parsed = fixture("**a**");
        let base = parsed.identity.from_byte;
        for selection in [
            DocumentSelection { anchor_byte: base + 2, head_byte: base + 3 },
            DocumentSelection::caret(base - 1), DocumentSelection::caret(base + 6),
            DocumentSelection::caret(base), DocumentSelection::caret(base + 5),
        ] {
            assert!(action(&parsed, selection, false).is_none());
        }
        for kind in ["fence", "math_display", "unclosed_math_display"] {
            parsed.context.paged_object = Some(kind.into());
            assert!(action(&parsed, DocumentSelection::caret(base + 2), false).is_none());
        }
    }
}
