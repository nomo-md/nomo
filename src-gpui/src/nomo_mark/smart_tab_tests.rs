//! 使用 GPUI 测试平台派发真实键位，不启动系统窗口。
use super::*;
use gpui::{TestAppContext, VisualTestContext};

fn editor<'a>(
    app: &'a mut TestAppContext, mode: ViewMode, source: &str, at: usize,
) -> (Entity<NomoMark>, &'a mut VisualTestContext) {
    app.update(|cx| {
        cx.set_global(Settings::default());
        cx.set_global(Theme::light());
        cx.set_global(ImageStore::default());
        cx.set_global(EmbedStore::default());
        bind_keys(cx);
    });
    let host = WindowHostAdapter::new(DocumentWindow {
        document_id: "smart-tab".into(), revision: 0, from_byte: 100,
        to_byte: 100 + source.len() as u64, text: source.into(), inline_templates: vec![],
    }, "test", 0, WindowContext::Complete).unwrap();
    app.add_window_view(|window, cx| {
        let mut view = NomoMark::new(host, cx);
        view.mode = mode;
        view.host.selection = DocumentSelection::caret(100 + at as u64);
        window.focus(&view.focus, cx);
        view
    })
}

fn assert_position(view: &Entity<NomoMark>, cx: &mut VisualTestContext, at: usize) {
    view.update(cx, |v, _| {
        assert_eq!(v.host.selection, DocumentSelection::caret(100 + at as u64));
        assert_eq!(v.host.pending_count(), 0);
        assert_eq!(v.host.parsed.identity.projection_generation, 0);
    });
}

#[test]
fn table_typing_spaces_survive_each_layout() {
    for (prefix, suffix, text) in [
        ("|", "  | B |\n| --- | --- |\n|  |  |\n", "A B C"),
        ("| A | B |\n| --- | --- |\n|", "  | next |\n", "在方案 A 中"),
        ("| A | B |\n| --- | --- |\n| one", "| next |\n", "  two"),
    ] {
        let mut app = TestAppContext::single();
        let (view, cx) = editor(&mut app, ViewMode::Semantic, &format!("{prefix}{suffix}"), prefix.len());
        let mut written = String::new();
        for ch in text.chars() {
            written.push(ch);
            cx.update(|window, cx| view.update(cx, |v, cx| {
                v.replace_ime(None, &ch.to_string(), None, false, cx);
                v.prepare_layout(720., window, cx);
                assert_eq!(&*v.host.parsed.source, format!("{prefix}{written}{suffix}"));
                assert_eq!(v.local_cursor(), prefix.len() + written.len(), "after {written:?}");
            }));
        }
        cx.update(|window, cx| view.update(cx, |v, cx| {
            v.replace_ime(None, " ", None, false, cx);
            v.prepare_layout(720., window, cx);
            v.command(EditIntent::Backspace, cx);
            v.prepare_layout(720., window, cx);
            assert_eq!(&*v.host.parsed.source, format!("{prefix}{text}{suffix}"));
            assert_eq!(v.local_cursor(), prefix.len() + text.len());
        }));
    }
}

#[test]
fn table_trailing_space_selection_stays_visible_and_collapses_in_the_same_cell() {
    let mut app = TestAppContext::single();
    let (view, cx) = editor(&mut app, ViewMode::Semantic, "|  | B |\n| --- | --- |\n", 1);
    for ch in ["A", " "] {
        cx.update(|window, cx| view.update(cx, |v, cx| {
            v.replace_ime(None, ch, None, false, cx);
            v.prepare_layout(720., window, cx);
        }));
    }
    cx.simulate_keystrokes("shift-left");
    let visible = cx.update(|window, cx| view.update(cx, |v, cx| {
        v.prepare_layout(720., window, cx);
        assert_eq!(v.host.selection, DocumentSelection { anchor_byte: 103, head_byte: 102 });
        let layout = v.layout.as_ref().unwrap();
        layout.selection_rects(2..3, 0.0..layout.height, &v.host.parsed.source)
            .iter().any(|rect| rect.2 > 0.0 && rect.3 > 0.0)
    }));
    cx.simulate_keystrokes("shift-right");
    cx.update(|window, cx| view.update(cx, |v, cx| {
        v.prepare_layout(720., window, cx);
        assert_eq!((visible, v.host.selection), (true, DocumentSelection::caret(103)));
        assert_eq!(&*v.host.parsed.source, "|A   | B |\n| --- | --- |\n");
    }));
}

#[test]
fn table_caret_after_word_space_or_left_padding_reuses_layout() {
    let mut app = TestAppContext::single();
    let (view, cx) = editor(&mut app, ViewMode::Semantic, "| A B | C |\n| --- | --- |\n", 3);
    cx.update(|window, cx| view.update(cx, |v, cx| {
        v.prepare_layout(720., window, cx);
        let layout = v.layout.clone().unwrap();
        let reused = [4, 2].map(|at| {
            v.move_to(at, false, cx);
            v.prepare_layout(720., window, cx);
            assert_eq!(v.local_cursor(), at);
            Rc::ptr_eq(&layout, v.layout.as_ref().unwrap())
        });
        assert_eq!(reused, [true, true]);
    }));
}

#[test]
fn issue_208_backspace_reaches_the_image_row_even_at_a_shared_end_byte() {
    let image = "![图](photo.png)";
    for suffix in ["", "\n", "\n\n", "\n\n\n\n后文"] {
        let mut app = TestAppContext::single();
        let source = format!("{image}{suffix}");
        let at = image.len() + suffix.len().min(2);
        let (view, cx) = editor(&mut app, ViewMode::Semantic, &source, at);
        let top = cx.update(|window, cx| view.update(cx, |v, cx| {
            v.base_dir = Some(std::env::temp_dir());
            v.prepare_layout(500., window, cx);
            let top = v.visual_caret_at(0).unwrap().1;
            assert!(v.visual_caret_at(at).unwrap().1 > top, "{source:?}");
            v.invalidate();
            top
        }));
        cx.simulate_keystrokes("backspace");
        assert_position(&view, cx, image.len());
        view.update(cx, |v, _| assert_eq!(v.visual_caret_at(image.len()).unwrap().1, top));
        cx.simulate_keystrokes("backspace");
        view.update(cx, |v, _| assert_eq!(v.host.parsed.source.as_ref(), suffix));
    }
}

#[test]
fn issue_208_backspace_below_adjacent_images_preserves_both_on_first_press() {
    for (first, last, suffix) in [
        ("![甲](a.png)", "![乙](b.png)", ""),
        ("![甲](a.png)", "![乙](b.png)", "\n\n"),
        ("![甲](a.png){width=30%} ", "![乙](b.png){width=40%}", "\r\n\r\n"),
    ] {
        let mut app = TestAppContext::single();
        let source = format!("{first}{last}{suffix}");
        let (view, cx) = editor(&mut app, ViewMode::Semantic, &source, source.len());
        cx.simulate_keystrokes("backspace");
        view.update(cx, |v, _| assert_eq!(v.host.parsed.source.as_ref(), source));
        assert_position(&view, cx, first.len() + last.len());
        cx.simulate_keystrokes("backspace");
        view.update(cx, |v, _| assert_eq!(v.host.parsed.source.as_ref(), format!("{first}{suffix}")));
    }

    let mut app = TestAppContext::single();
    let inline = "![甲](a.png)正文![乙](b.png)";
    let (view, cx) = editor(&mut app, ViewMode::Semantic, inline, inline.len());
    cx.simulate_keystrokes("backspace");
    view.update(cx, |v, _| assert_eq!(v.host.parsed.source.as_ref(), "![甲](a.png)正文"));
}

#[test]
fn issue_208_enter_at_image_end_opens_one_paragraph_but_enter_on_virtual_row_opens_another() {
    for image in ["![图](photo.png)", "![图](data:image/png;base64,YWJj){width=30% align=right}", "<img src=\"photo.png\" width=\"120\">"] {
        for eol in ["\n", "\r\n"] {
            let source = format!("前文{eol}{eol}{image}");
            let end = 100 + source.len() as u64;
            let mut app = TestAppContext::single();
            let (view, cx) = editor(&mut app, ViewMode::Semantic, &source, source.len());
            cx.simulate_keystrokes("backspace");
            view.update(cx, |v, _| assert_eq!(v.upstream_caret, Some(end), "{source:?}"));
            cx.simulate_keystrokes("enter");
            let next = format!("{source}{eol}{eol}");
            view.update(cx, |v, _| {
                assert_eq!(v.host.parsed.source.as_ref(), next);
                assert_eq!(v.host.selection, DocumentSelection::caret(100 + next.len() as u64));
                assert_eq!(v.host.pending_count(), 1);
            });
            cx.simulate_keystrokes("backspace");
            view.update(cx, |v, _| {
                assert_eq!(v.host.parsed.source.as_ref(), next);
                assert_eq!(v.host.selection, DocumentSelection::caret(end));
                assert_eq!(v.host.pending_count(), 1);
            });

            let mut app = TestAppContext::single();
            let (view, cx) = editor(&mut app, ViewMode::Semantic, &source, source.len());
            cx.simulate_keystrokes("enter");
            view.update(cx, |v, _| assert_eq!(v.host.parsed.source.as_ref(), format!("{next}{eol}{eol}")));
        }
    }
}

#[test]
fn nested_tab_and_shift_tab_only_move_the_caret_in_both_modes() {
    let source = "**前 *重点* 后**";
    for mode in [ViewMode::Semantic, ViewMode::Source] {
        let mut app = TestAppContext::single();
        let at = source.find('点').unwrap();
        let (view, cx) = editor(&mut app, mode, source, at);
        view.update(cx, |v, _| v.host.interaction.begin_composition(at));
        cx.simulate_keystrokes("tab shift-tab");
        assert_position(&view, cx, at);
        view.update(cx, |v, _| v.host.interaction.end_composition());
        cx.simulate_keystrokes("tab");
        assert_position(&view, cx, source.find(" 后").unwrap());
        cx.simulate_keystrokes("tab");
        assert_position(&view, cx, source.len());
        view.update(cx, |v, cx| v.move_to(at, false, cx));
        cx.simulate_keystrokes("shift-tab");
        assert_position(&view, cx, source.find("*重").unwrap());
        cx.simulate_keystrokes("shift-tab");
        assert_position(&view, cx, 0);
        view.update(cx, |v, _| assert_eq!(v.host.parsed.source.as_ref(), source));
    }
}

#[test]
fn leaves_the_format_before_advancing_a_cell_or_indenting_a_list() {
    for (source, marker) in [
        ("| A | B |\n|---|---|\n| **重点** | next |\n", "重点**"),
        ("<table><tr><td><b>重点</b></td><td>next</td></tr></table>", "重点</b>"),
        ("- first\n- **重点**\n", "重点**"),
    ] {
        let mut app = TestAppContext::single();
        let (view, cx) = editor(&mut app, ViewMode::Semantic, source, source.find('点').unwrap());
        cx.simulate_keystrokes("tab");
        assert_position(&view, cx, source.find(marker).unwrap() + marker.len());
        cx.simulate_keystrokes("tab");
        if let Some(at) = source.find("next") {
            assert_position(&view, cx, at);
        } else {
            view.update(cx, |v, _| {
                assert_eq!(&*v.host.parsed.source, "- first\n  - **重点**\n");
                assert_eq!(v.host.pending_count(), 1);
            });
        }
    }
}

#[test]
fn tab_clears_only_the_innermost_empty_template_even_before_acknowledgement() {
    for mode in [ViewMode::Semantic, ViewMode::Source] {
        let mut app = TestAppContext::single();
        let (view, cx) = editor(&mut app, mode, "", 0);
        cx.dispatch_action(crate::ui::workspace::Bold);
        cx.dispatch_action(crate::ui::workspace::Italic);
        view.update(cx, |v, _| {
            assert_eq!(&*v.host.parsed.source, "******");
            assert_eq!(v.local_cursor(), 3);
        });
        cx.simulate_keystrokes("tab");
        view.update(cx, |v, _| {
            assert_eq!(&*v.host.parsed.source, "****");
            assert_eq!(v.host.parsed.context.inline_templates.len(), 1);
            assert_eq!(v.local_cursor(), 2);
        });
        cx.simulate_keystrokes("tab");
        view.update(cx, |v, _| {
            assert!(v.host.parsed.source.is_empty());
            assert!(v.host.parsed.context.inline_templates.is_empty());
            assert_eq!(v.local_cursor(), 0);
            assert_eq!(v.host.pending_count(), 4);
        });
    }
}

#[test]
fn source_selection_and_blocks_keep_their_normal_indentation() {
    for (source, expected, select) in [
        ("**ab**", "  **ab**", true),
        ("plain)", "  plain)", true),
        ("$$\nf(x)\n$$", "$$\n  f(x)\n$$", false),
        ("    f(x)", "      f(x)", false),
    ] {
        let mut app = TestAppContext::single();
        let at = source.find(')').unwrap_or(4);
        let (view, cx) = editor(&mut app, ViewMode::Source, source, at);
        if select {
            view.update(cx, |v, cx| v.select(DocumentSelection {
                anchor_byte: 100 + at as u64 - 1,
                head_byte: 100 + at as u64,
            }, cx));
        }
        cx.simulate_keystrokes("tab");
        view.update(cx, |v, _| assert_eq!(&*v.host.parsed.source, expected));
    }
}

#[test]
fn tab_exits_the_inline_math_editor_and_returns_focus_to_the_parent() {
    let source = "前 $x+y$ 后";
    let range = source.find('$').unwrap()..source.rfind('$').unwrap() + 1;
    let mut app = TestAppContext::single();
    let (view, cx) = editor(&mut app, ViewMode::Semantic, source, range.start);
    for (key, at) in [("tab", range.end), ("shift-tab", range.start)] {
        cx.update(|window, cx| view.update(cx, |v, cx| {
            v.begin_object(range.clone(), crate::nomo_mark::widgets::ObjectKind::InlineMath, window, cx);
            assert!(v.inline_editing());
        }));
        cx.run_until_parked();
        cx.simulate_keystrokes(key);
        cx.update(|window, cx| {
            assert!(!view.read(cx).inline_editing());
            assert!(view.read(cx).focus.is_focused(window));
        });
        assert_position(&view, cx, at);
    }
}
