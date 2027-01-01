use super::*;
use crate::nomo_mark::{clipboard_content, commands::{self, EditIntent}, protocol::CopyFormat};

fn toggle(parsed: &ParsedWindow, selection: DocumentSelection) -> (ParsedWindow, DocumentSelection) {
    let result = commands::apply_semantic(parsed, selection, EditIntent::ToggleInline(InlineFormat::Code)).unwrap();
    apply_result(parsed, result)
}

fn apply_result(parsed: &ParsedWindow, result: EditResult) -> (ParsedWindow, DocumentSelection) {
    let base = parsed.identity.from_byte;
    let mut source = parsed.source.to_string();
    for edit in result.edits.iter().rev() {
        source.replace_range((edit.from_byte - base) as usize..(edit.to_byte - base) as usize, &edit.inserted_text);
    }
    (crate::nomo_mark::parse::fixture(&source), result.selection)
}

#[test]
fn inline_code_toggle_source_mode_keeps_selected_source_literal() {
    let source = "`a`\\*x\\*";
    let parsed = crate::nomo_mark::parse::fixture(source);
    let selection = DocumentSelection { anchor_byte: 103, head_byte: 100 + source.len() as u64 };
    let result = commands::apply(&parsed, selection, EditIntent::ToggleInline(InlineFormat::Code)).unwrap();
    let (parsed, selection) = apply_result(&parsed, result);
    assert_eq!(visible(&parsed), "a\\*x\\*");
    assert_eq!(selected_text(&parsed, selection), "\\*x\\*");
}

#[test]
fn inline_code_toggle_keeps_external_format_and_separating_whitespace() {
    for source in ["`left` middle", "**middle**`right`", "`left`\r\n\r\nmiddle"] {
        let parsed = crate::nomo_mark::parse::fixture(source);
        let start = source.find("middle").unwrap() as u64 + 100;
        let selection = DocumentSelection { anchor_byte: start, head_byte: start + 6 };
        let expected = visible(&parsed);
        let (after, selection) = toggle(&parsed, selection);
        assert_eq!(visible(&after), expected);
        assert_eq!(selected_text(&after, selection), "middle");
        assert_eq!(after.inline.iter().filter(|span| span.format == InlineFormat::Code).count(), 2);
        if source.starts_with("**") { assert!(after.source.starts_with("**`middle`**")); }
        if source.contains("\r\n") { assert!(after.source.contains("\r\n\r\n")); }
    }
}

#[test]
fn table_code_pipe_deletes_one_visible_character() {
    use EditIntent::{Backspace, Delete};
    for (body, expected) in [
        (r"`<\|>`", "`<>`"), (r"`\|中文`", "`中文`"),
        (r"``a\\\|b``", r"``a\\b``"), (r"a\|b", "ab"),
    ] {
        let table = |value: &str| format!("| A | B |\r\n| --- | --- |\r\n| {value} | keep |\r\n");
        let source = table(body);
        let parsed = crate::nomo_mark::parse::fixture(&source);
        let at = 100 + source.find(r"\|").unwrap() as u64;
        for (caret, action) in [(at, Delete), (at + 2, Backspace)] {
            let result = commands::apply_semantic(&parsed, DocumentSelection::caret(caret), action).unwrap();
            let (after, selection) = apply_result(&parsed, result);
            assert_eq!(after.source.as_ref(), table(expected));
            assert_eq!(selection, DocumentSelection::caret(at));
        }
        let raw = commands::apply(&parsed, DocumentSelection::caret(at + 2), Backspace).unwrap();
        assert_eq!(apply_result(&parsed, raw).0.source.as_ref(), source.replace(r"\|", "\\"));
    }
    let parsed = crate::nomo_mark::parse::fixture(r"`a\|b`");
    let result = commands::apply_semantic(&parsed, DocumentSelection::caret(104), Backspace).unwrap();
    assert_eq!(apply_result(&parsed, result).0.source.as_ref(), r"`a\b`");
}

#[test]
fn table_code_pipe_keeps_visible_text_on_copy_and_format_changes() {
    let source = "| A | B |\n| --- | --- |\n| `` 中\\|😀\\|b `` | keep |\n";
    let parsed = crate::nomo_mark::parse::fixture(source);
    let start = source.find(r"\|").unwrap();
    let range = start..start + r"\|😀".len();
    let copied = clipboard_content::selected(&parsed, range.clone(), CopyFormat::Readable).unwrap();
    assert_eq!(copied.text, "|😀");
    assert_eq!(copied.source, "`|😀`");
    assert_eq!(clipboard_content::selected(&parsed, 0..source.len(), CopyFormat::MarkdownOnly).unwrap().text, source);
    assert_eq!(crate::nomo_mark::semantic_selection::selected_text(&parsed, &range, "\n").unwrap(), "|😀");
    let selection = DocumentSelection { anchor_byte: 100 + range.start as u64, head_byte: 100 + range.end as u64 };
    let (after, selected) = toggle(&parsed, selection);
    assert_eq!(selected_text(&after, selected), "|😀");
    assert_eq!(visible(&after), visible(&parsed));
    let (plain, _) = toggle(&parsed, DocumentSelection::caret(selection.head_byte));
    assert_eq!(visible(&plain), visible(&parsed));
}

#[test]
fn table_code_pipe_rich_paste_into_empty_cell_preserves_literal_backslashes() {
    use crate::nomo_mark::{clipboard_fragment, parse::fixture};
    for count in 1..=4 {
        let body = format!("`a{}|b`", "\\".repeat(count));
        let table = |dest: &str| format!("| A | B |\n| --- | --- |\n| {body} | {dest} |\n");
        let source = table("");
        let parsed = fixture(&source);
        let start = source.find('`').unwrap();
        let dest = DocumentSelection::caret(parsed.identity.from_byte + source.find("|  |").unwrap() as u64 + 2);
        for trim in [0, 1] {
            let range = start + trim..start + body.len() - trim;
            let copied = clipboard_content::selected(&parsed, range, CopyFormat::Readable).unwrap();
            let rich = clipboard_fragment::encode(&copied.text, &copied.html, &copied.source).unwrap();
            let fragment = clipboard_content::from_rich_clipboard(&copied.text, &rich);
            let change = commands::apply_semantic(&parsed, dest, EditIntent::Replace(fragment)).unwrap();
            assert_eq!(apply_result(&parsed, change).0.source.as_ref(), table(&body), "trim={trim}");
        }
    }
}

#[test]
fn table_code_pipe_only_adds_an_escape_inside_pasted_code_spans() {
    use crate::nomo_mark::table_inline::markdown_input;
    let fragment = r"left\| ``中\|`a`` and `b\\|c` right\| `unclosed\|";
    assert_eq!(markdown_input("", 0, fragment), r"left\| ``中\\|`a`` and `b\\\|c` right\| `unclosed\|");
}

#[test]
fn table_code_pipe_link_selection_has_no_literal_escape() {
    let source = "| A | B |\n| --- | --- |\n| `a\\|b` | keep |\n";
    let parsed = crate::nomo_mark::parse::fixture(source);
    let at = 100 + source.find(r"\|").unwrap() as u64;
    let selection = DocumentSelection { anchor_byte: at, head_byte: at + 2 };
    let draft = crate::nomo_mark::link_edit::LinkDraft::begin(&parsed, selection).unwrap();
    assert_eq!(draft.text, "|");
    let result = draft.edit(&parsed, &draft.text, Some("https://example.com")).unwrap();
    let (after, _) = apply_result(&parsed, result);
    assert!(after.source.contains("&#124;"));
    assert!(!after.source.contains("&#92;"));
    assert_eq!(visible(&after), visible(&parsed));
}

#[test]
fn inline_code_toggle_table_join_keeps_pipe_inside_cell() {
    for body in [r"a\|b", r"a\\\|b"] {
        let source = format!("| A | B |\n| --- | --- |\n| `{body}`tail | keep |\n");
        let parsed = crate::nomo_mark::parse::fixture(&source);
        let code = parsed.events.iter().find_map(|(event, _)| match event { Event::Code(text) => Some(text.to_string()), _ => None }).unwrap();
        let start = source.find("tail").unwrap() as u64 + 100;
        let selection = DocumentSelection { anchor_byte: start, head_byte: start + 4 };
        let (after, selection) = toggle(&parsed, selection);
        let after_code = after.events.iter().find_map(|(event, _)| match event { Event::Code(text) => Some(text.to_string()), _ => None }).unwrap();
        assert_eq!(after_code, format!("{code}tail"), "{}", after.source);
        assert_eq!(&after.source[(selection.range().start - 100) as usize..(selection.range().end - 100) as usize], "tail");
        assert_eq!(after.nodes.iter().filter(|node| node.kind == "table-cell").count(), 4);
        assert!(after.source.ends_with(" | keep |\n"));
    }
}

#[test]
fn inline_code_toggle_preserves_code_padding_and_literal_ticks() {
    for source in [" hello ", "  hello  ", "   ", "tick`x", "`"] {
        let parsed = crate::nomo_mark::parse::fixture(source);
        let selection = DocumentSelection { anchor_byte: 100, head_byte: 100 + source.len() as u64 };
        // 源码模式把选中的字符作为代码正文；语法填充不吞掉选中的空格。
        let result = commands::apply(&parsed, selection, EditIntent::ToggleInline(InlineFormat::Code)).unwrap();
        let (after, _) = apply_result(&parsed, result);
        assert_eq!(visible(&after), source);
    }
}

fn selected_text(parsed: &ParsedWindow, selection: DocumentSelection) -> String {
    let range = local_range(&parsed.source, parsed.identity.from_byte, selection.range()).unwrap();
    clipboard_content::selected(parsed, range, CopyFormat::Readable).unwrap().text
}

fn visible(parsed: &ParsedWindow) -> String {
    clipboard_content::selected(parsed, 0..parsed.source.len(), CopyFormat::Readable).unwrap().text
}

#[test]
fn inline_code_toggle_partial_roundtrip_preserves_selection_and_text() {
    for range in [3..7, 4..7, 4..8] {
        for backward in [false, true] {
            let source = "**`hello`**";
            let expected = &source[range.clone()];
            let mut parsed = crate::nomo_mark::parse::fixture(source);
            let (from, to) = (100 + range.start as u64, 100 + range.end as u64);
            let mut selection = if backward { DocumentSelection { anchor_byte: to, head_byte: from } }
                else { DocumentSelection { anchor_byte: from, head_byte: to } };
            for _ in 0..4 {
                (parsed, selection) = toggle(&parsed, selection);
                assert_eq!(selected_text(&parsed, selection), expected);
                assert_eq!(visible(&parsed), "hello");
                (parsed, selection) = toggle(&parsed, selection);
                assert_eq!(selected_text(&parsed, selection), expected, "{}", parsed.source);
                assert_eq!(visible(&parsed), "hello", "{}", parsed.source);
                assert_eq!(parsed.source.as_ref(), source);
                assert_eq!(selection.anchor_byte > selection.head_byte, backward);
            }
        }
    }
}

#[test]
fn inline_code_toggle_partial_literals_and_unicode_remain_visible() {
    for (source, chosen) in [
        ("**``中😀 *x* `y` tail``**", "*x* `y`"),
        ("**`(x) [y] &amp; tail`**", "(x) [y] &amp;"),
        ("**` hello `**", "hell"),
        ("**`  hello  `**", "hello"),
        ("**`a\r\n中😀z`**", "中😀"),
    ] {
        let mut parsed = crate::nomo_mark::parse::fixture(source);
        let expected = visible(&parsed);
        let start = source.find(chosen).unwrap() as u64 + 100;
        let mut selection = DocumentSelection { anchor_byte: start, head_byte: start + chosen.len() as u64 };
        for _ in 0..4 {
            (parsed, selection) = toggle(&parsed, selection);
            assert_eq!(selected_text(&parsed, selection), chosen, "{}", parsed.source);
            assert_eq!(visible(&parsed), expected);
            (parsed, selection) = toggle(&parsed, selection);
            assert_eq!(selected_text(&parsed, selection), chosen, "{}", parsed.source);
            assert_eq!(visible(&parsed), expected, "{}", parsed.source);
        }
    }
}
