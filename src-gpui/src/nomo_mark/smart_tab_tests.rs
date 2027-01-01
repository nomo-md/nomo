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

fn details_rows(view: &NomoMark) -> Vec<&str> {
    let body = &view.host.parsed.details[0].body;
    view.layout.as_ref().unwrap().items.iter().filter_map(|item| match item {
        DisplayItem::Text { layout, map, .. } if map.iter().any(|s| body.contains(&s.source)) => Some(layout.text.as_str()),
        _ => None,
    }).collect()
}

#[test]
fn issue_258_details_enter_keeps_the_second_row_editable() {
    let header = "<details>\n<summary>测试折叠块</summary>\n\n";
    let tail = "\n</details>\n\n";
    for (left, right, key, split) in [
        ("", "任意一句话", "enter", "\n\n"),
        ("任意一句话", "", "enter", "\n\n"),
        ("任意", "一句话", "enter", "\n\n"),
        ("", "任意一句话", "shift-enter", "  \n"),
        ("任意一句话", "", "shift-enter", "  \n"),
    ] {
        let mut app = TestAppContext::single();
        let (view, cx) = editor(&mut app, ViewMode::Semantic, "", 0);
        view.update(cx, |v, cx| {
            v.command(EditIntent::InsertDetails, cx);
            v.replace_ime(None, "测试折叠块", None, false, cx);
        });
        cx.simulate_keystrokes("enter");
        let at = header.len() + left.len();
        let y = cx.update(|window, cx| view.update(cx, |v, cx| {
            assert_eq!(v.local_cursor(), header.len());
            v.prepare_layout(720., window, cx);
            assert_eq!(details_rows(v), [""]);
            v.replace_ime(None, "任意一句话", None, false, cx);
            v.select(DocumentSelection::caret(100 + at as u64), cx);
            v.prepare_layout(720., window, cx);
            assert_eq!(details_rows(v), ["任意一句话"]);
            v.visual_caret_at(at).unwrap().1
        }));
        cx.simulate_keystrokes(key);
        cx.update(|window, cx| view.update(cx, |v, cx| {
            v.prepare_layout(720., window, cx);
            assert_eq!(&*v.host.parsed.source, format!("{header}{left}{split}{right}{tail}"));
            assert_eq!(v.local_cursor(), at + split.len());
            assert_eq!(details_rows(v), [left, right], "{key} at {at}");
            let next_y = v.visual_caret_at(v.local_cursor()).unwrap().1;
            assert!(next_y > y, "{key} at {at}: {y} -> {next_y}");
            v.replace_ime(None, "续", None, false, cx);
            v.prepare_layout(720., window, cx);
            assert_eq!(&*v.host.parsed.source, format!("{header}{left}{split}续{right}{tail}"));
            assert_eq!(details_rows(v), [left, &format!("续{right}")]);
            assert_eq!(v.visual_caret_at(v.local_cursor()).unwrap().1, next_y);
        }));
    }
}

#[test]
fn issue_258_details_repeated_space_and_enter_preserves_both_paragraphs() {
    let first = "<details open>\r\n<summary>测试折叠块</summary>\r\n\r\n任意一句话";
    let tail = "\r\n</details>\r\n\r\n";
    let mut app = TestAppContext::single();
    let (view, cx) = editor(&mut app, ViewMode::Semantic, &format!("{first}{tail}"), first.len());
    for n in 1..=2 {
        if n == 2 { cx.simulate_keystrokes("up end"); }
        view.update(cx, |v, cx| {
            assert_eq!(v.local_cursor(), first.len() + n - 1);
            v.replace_ime(None, " ", None, false, cx);
        });
        cx.simulate_keystrokes("enter");
        cx.update(|window, cx| view.update(cx, |v, cx| {
            v.prepare_layout(720., window, cx);
            let at = first.len() + n + "\r\n\r\n".len();
            assert_eq!(v.local_cursor(), at);
            let spaces = " ".repeat(n);
            let breaks = "\r\n\r\n".repeat(n);
            assert_eq!(&*v.host.parsed.source, format!("{first}{spaces}{breaks}{tail}"));
            let rows = details_rows(v);
            assert_eq!(rows[0], format!("任意一句话{spaces}"));
            assert_eq!(&rows[1..], vec![""; n]);
            assert!(v.visual_caret_at(at).unwrap().1 > v.visual_caret_at(first.len()).unwrap().1);
        }));
    }
    cx.update(|window, cx| view.update(cx, |v, cx| {
        v.replace_ime(None, "续", None, false, cx);
        v.prepare_layout(720., window, cx);
        assert_eq!(&*v.host.parsed.source, format!("{first}  \r\n\r\n续\r\n\r\n{tail}"));
        assert_eq!(details_rows(v), ["任意一句话  ", "续", ""]);
    }));
    cx.simulate_keystrokes("down enter");
    view.update(cx, |v, cx| {
        assert_eq!(v.local_cursor(), v.host.parsed.source.len());
        v.replace_ime(None, "外", None, false, cx);
        assert!(v.host.parsed.source.ends_with("</details>\r\n\r\n外"));
    });
}

#[test]
fn issue_258_source_and_regular_paragraphs_keep_their_enter_rules() {
    for (mode, prefix, suffix, split) in [
        (ViewMode::Source, "<details>\n<summary>标题</summary>\n\n", "\n</details>", "\n"),
        (ViewMode::Semantic, "", "", "\n\n"),
    ] {
        let mut app = TestAppContext::single();
        let first = format!("{prefix}任意一句话");
        let (view, cx) = editor(&mut app, mode, &format!("{first}{suffix}"), first.len());
        cx.simulate_keystrokes("enter");
        cx.update(|window, cx| view.update(cx, |v, cx| {
            v.prepare_layout(720., window, cx);
            assert_eq!(&*v.host.parsed.source, format!("{first}{split}{suffix}"));
            assert_eq!(v.local_cursor(), first.len() + split.len());
            assert!(v.visual_caret_at(v.local_cursor()).unwrap().1 > v.visual_caret_at(first.len()).unwrap().1);
            v.replace_ime(None, "续", None, false, cx);
            assert_eq!(&*v.host.parsed.source, format!("{first}{split}续{suffix}"));
        }));
    }
}

#[test]
fn issue_254_list_prefixes_keep_the_caret_after_each_key() {
    for (prefix, suffix) in [
        ("## TEST 1\n\n- 123\n\n", "\n\n\n\n\n## TEST 2"),
        ("", "\r\n\r\n后文"), ("", "\n"), ("## TEST 2\n\n", ""),
    ] {
        let mut app = TestAppContext::single();
        let (view, cx) = editor(&mut app, ViewMode::Semantic, &format!("{prefix}{suffix}"), prefix.len());
        let mut typed = String::new();
        for key in ["-", " ", "[", " ", "]", " "] {
            typed.push_str(key);
            cx.update(|window, cx| view.update(cx, |v, cx| {
                v.replace_ime(None, key, None, false, cx);
                v.prepare_layout(720., window, cx);
                let source = format!("{prefix}{typed}{suffix}");
                assert_eq!(&*v.host.parsed.source, source);
                assert_eq!(v.local_cursor(), prefix.len() + typed.len(), "{source:?}");
                let items = &v.layout.as_ref().unwrap().items;
                let checkbox_visible = items.iter().any(|item| matches!(item, DisplayItem::Checkbox {
                    source, checked: false, .. } if *source == prefix.len() + 2));
                assert_eq!(checkbox_visible, typed == "- [ ] ", "{source:?}");
                if typed == "-" || typed == "- [ ]" {
                    let start = prefix.len() + if typed == "-" { 0 } else { 2 };
                    assert!(items.iter().any(|item| matches!(item, DisplayItem::Text { layout, map, .. }
                        if layout.text == source[start..v.local_cursor()] && map.iter().any(|seg|
                            seg.exact && seg.source == start && seg.source_end == v.local_cursor()))), "{source:?}");
                }
            }));
        }
        view.update(cx, |v, _| assert_eq!(v.host.pending_count(), 6));
    }
}

#[test]
fn issue_254_tab_completes_a_list_before_acknowledgement() {
    let mut app = TestAppContext::single();
    let (view, cx) = editor(&mut app, ViewMode::Semantic, "", 0);
    cx.update(|window, cx| view.update(cx, |v, cx| {
        v.replace_ime(None, "-", None, false, cx);
        v.tab(false, cx);
        v.prepare_layout(720., window, cx);
        assert_eq!(&*v.host.parsed.source, "- ");
        assert_eq!(v.local_cursor(), 2);
        assert_eq!(v.host.pending_count(), 2);
    }));
}

#[test]
fn issue_254_bare_markers_edit_as_text_until_completed() {
    for marker in ["-", "*", "+", "12.", "3)"] {
        let mut app = TestAppContext::single();
        let (view, cx) = editor(&mut app, ViewMode::Semantic, marker, marker.len());
        cx.update(|window, cx| view.update(cx, |v, cx| {
            v.prepare_layout(720., window, cx);
            v.command(EditIntent::ParagraphBreak, cx);
            v.prepare_layout(720., window, cx);
            assert_eq!(&*v.host.parsed.source, format!("{marker}\n\n"));
            v.command(EditIntent::Backspace, cx);
            v.prepare_layout(720., window, cx);
            assert_eq!(&*v.host.parsed.source, marker);
            assert_eq!(v.local_cursor(), marker.len());
            v.command(EditIntent::Backspace, cx);
            assert_eq!(&*v.host.parsed.source, &marker[..marker.len() - 1]);
        }));
    }
}

const DELETE_ROW_KEY: &str = if cfg!(target_os = "macos") { "cmd-shift-backspace" } else { "ctrl-shift-backspace" };

#[test]
fn delete_table_row_shortcut_uses_the_active_cell() {
    for (source, at, expected, cell) in [
        ("| A | B |\n| --- | --- |\n| 一 | 二 |\n| 三 | 四 |\n\n后文", "二",
            "| A | B |\n| --- | --- |\n| 三 | 四 |\n\n后文", (1, 1)),
        ("甲 | 乙\r\n--- | ---\r\n丙 | 丁", "乙", "丙 | 丁\r\n--- | ---", (0, 1)),
        ("| A | B |\n| --- | --- |\n| x |  |", "  |", "| A | B |\n| --- | --- |\n", (0, 1)),
        (r#"<table data-nomo-table="semantic"><tbody><tr><td><p>甲</p></td></tr><tr><td><p>乙</p></td></tr></tbody></table>"#, "乙",
            r#"<table data-nomo-table="semantic"><tbody><tr><td><p>甲</p></td></tr></tbody></table>"#, (0, 0)),
    ] {
        let mut app = TestAppContext::single();
        let (view, cx) = editor(&mut app, ViewMode::Semantic, source, source.find(at).unwrap());
        cx.update(|_, cx| crate::ui::shortcuts::bind_keys(cx));
        cx.simulate_keystrokes(DELETE_ROW_KEY);
        view.update(cx, |v, _| {
            assert_eq!(v.host.parsed.source.as_ref(), expected);
            assert_eq!(v.host.pending_count(), 1);
            assert_eq!(v.active_cell(), Some(cell));
        });
    }
}

#[test]
fn delete_table_row_shortcut_after_typing_a_trailing_space() {
    let mut app = TestAppContext::single();
    let source = "| A | B |\n| --- | --- |\n| x | word  |\n| y | next |";
    let at = source.find("word").unwrap() + 4;
    let (view, cx) = editor(&mut app, ViewMode::Semantic, source, at);
    cx.update(|_, cx| crate::ui::shortcuts::bind_keys(cx));
    cx.simulate_keystrokes("space");
    view.update(cx, |v, _| assert_eq!(v.local_cursor(), at + 1));
    cx.simulate_keystrokes(DELETE_ROW_KEY);
    view.update(cx, |v, _| {
        assert_eq!(v.host.parsed.source.as_ref(), "| A | B |\n| --- | --- |\n| y | next |");
        assert_eq!(v.active_cell(), Some((1, 1)));
    });
}

#[test]
fn delete_table_row_shortcut_ignores_text_source_and_protected_input() {
    let table = "| A | B |\n| --- | --- |\n| x | y |";
    for (mode, source, state) in [
        (ViewMode::Semantic, "text", ""), (ViewMode::Source, table, ""),
        (ViewMode::Semantic, "| x | y |\n| --- | --- |", ""),
        (ViewMode::Semantic, table, "locked"), (ViewMode::Semantic, table, "composing"),
        (ViewMode::Semantic, table, "across"),
    ] {
        let mut app = TestAppContext::single();
        let (view, cx) = editor(&mut app, mode, source, source.find('x').unwrap());
        cx.update(|_, cx| crate::ui::shortcuts::bind_keys(cx));
        view.update(cx, |v, _| match state {
            "locked" => v.host.set_editing_locked(true),
            "composing" => v.host.interaction.composing = true,
            "across" => v.host.selection.anchor_byte = v.host.parsed.identity.from_byte + 2,
            _ => {}
        });
        cx.simulate_keystrokes(DELETE_ROW_KEY);
        view.update(cx, |v, _| {
            assert_eq!(v.host.parsed.source.as_ref(), source, "{state}");
            assert_eq!(v.host.pending_count(), 0);
        });
    }
}

#[test]
fn table_controls_follow_the_caret_while_typing_and_composing() {
    let source = "pre\n\n| A | B |\n| --- | --- |\n| one | two |\n\nend";
    let table = source.find('|').unwrap();
    for (at, in_cell) in [(3, false), (source.find("one").unwrap()+1, true), (source.len(), false)] {
        let mut app = TestAppContext::single();
        let (view, cx) = editor(&mut app, ViewMode::Semantic, source, at);
        cx.update(|window, cx| view.update(cx, |v, cx| {
            // 在渲染回调外检查每一步的最终状态，禁止向不存在的绘制帧申请动画。
            cx.set_global(crate::ui::motion::MotionPreference { reduced: true });
            v.bounds = Some(Bounds::new(point(px(0.), px(0.)), size(px(720.), px(600.))));
            v.prepare_layout(720., window, cx);
            v.table_ui.get_or_insert_with(Default::default).hover = Some(table_handles::Hit {
                table, row: 1, column: 0, zone: table_handles::Zone::Handle(table_controls::Axis::Row),
            });
            assert!(v.table_controls(window, cx).is_some());
            assert!(v.table_ready(table));
            let check = |v: &mut NomoMark, window: &mut Window, cx: &mut Context<NomoMark>| {
                v.prepare_layout(720., window, cx);
                assert_eq!(v.table_controls(window, cx).is_some(), in_cell);
                v.update_table_hover(window.mouse_position(), window, cx);
                let ui = v.table_ui.as_ref().unwrap();
                assert!(ui.paused() && ui.hover.is_none());
                assert_eq!(ui.area.is_some(), in_cell);
                if let Some(area) = &ui.area { assert_eq!(area.hit.zone, table_handles::Zone::Body); }
            };
            v.replace_text_in_range(None, "7", window, cx);
            check(v, window, cx);
            v.command(EditIntent::Backspace, cx);
            check(v, window, cx);
            assert_eq!(v.host.parsed.source.as_ref(), source);
            v.replace_and_mark_text_in_range(None, "ni", Some(2..2), window, cx);
            assert!(v.host.interaction.composing);
            check(v, window, cx);
            assert!(!v.table_ready(table));
            v.replace_text_in_range(None, "你", window, cx);
            assert!(!v.host.interaction.composing);
            check(v, window, cx);
            assert_eq!(v.table_ready(table), in_cell);
        }));
    }
}

#[test]
fn table_ime_preedit_uses_spare_width_until_commit_or_cancel() {
    let markdown = "| 符号 | 含义 | 理解 |\n| --- | --- | --- |\n| Q | 观测查询矩阵 | 例 |\n";
    let html = "<table><tr><th>符号</th><th>含义</th><th>理解</th></tr><tr><td>Q</td><td>观测查询矩阵</td><td>例</td></tr></table>";
    // 宽度只写在表头，输入发生在同列没有宽度属性的正文格。
    let fixed_html = html.replace("<th>理解", "<th width=\"60\">理解");
    for (source, fixed) in [(markdown, false), (html, false), (fixed_html.as_str(), true)] {
        let at = source.find('例').unwrap() + '例'.len_utf8();
        // 同时覆盖 Windows 的空文本提交和清空 marked text 两种取消路径。
        for committed in [Some("你"), Some(""), None] {
            let mut app = TestAppContext::single();
            let (view, cx) = editor(&mut app, ViewMode::Semantic, source, at);
            cx.update(|window, cx| view.update(cx, |v, cx| {
                v.bounds = Some(Bounds::new(point(px(0.), px(0.)), size(px(720.), px(600.))));
                let geometry = |v: &NomoMark| {
                    let cells = v.layout.as_ref().unwrap().table_cells(0);
                    let (_, _, _, _, x, _, w, h, _) = cells.iter()
                        .find(|(r, c, ..)| (*r, *c) == (1, 2)).unwrap();
                    (*x, *w, *h)
                };
                v.prepare_layout(720., window, cx);
                let original = geometry(v);
                if fixed { assert_eq!(original.1, 60.); }
                let caret = v.caret_bounds(v.host.selection.head_byte).unwrap().1;
                let mut widest = original.1;
                for text in ["cong", "cong'you'kan", "cong'you'kan'shu'ru", "cong'you", "cong"] {
                    v.replace_and_mark_text_in_range(None, text, Some(text.len()..text.len()), window, cx);
                    v.prepare_layout(720., window, cx);
                    assert!(v.host.interaction.composing);
                    let (x, w, h) = geometry(v);
                    if fixed {
                        assert_eq!((x, w), (original.0, original.1));
                        continue;
                    }
                    let marked = v.caret_bounds(v.host.selection.head_byte).unwrap().1;
                    assert_eq!((x, h), (original.0, original.2), "{text}");
                    assert_eq!(marked.top(), caret.top(), "{text}");
                    assert!(marked.left() > caret.left() && marked.left() < px(x + w));
                    assert!(w >= widest && x + w <= 720., "{text}");
                    widest = w;
                }
                if !fixed { assert!(widest > original.1); }
                if let Some(text) = committed {
                    v.replace_text_in_range(None, text, window, cx);
                } else {
                    v.replace_and_mark_text_in_range(None, "", None, window, cx);
                }
                v.prepare_layout(720., window, cx);
                assert!(!v.host.interaction.composing);
                assert_eq!(geometry(v), original);
                let mut expected = source.to_string();
                expected.insert_str(at, committed.unwrap_or_default());
                assert_eq!(&*v.host.parsed.source, expected);
            }));
        }
    }
}

#[test]
fn empty_table_cell_cancelling_after_resize_drops_the_preedit_width() {
    let source = "| A | B | C |\n| --- | --- | --- |\n| Q |  | K |\n";
    let at = source.find("  | K").unwrap();
    let mut app = TestAppContext::single();
    let (view, cx) = editor(&mut app, ViewMode::Semantic, source, at);
    cx.update(|window, cx| view.update(cx, |v, cx| {
        let widths = |v: &NomoMark| v.layout.as_ref().unwrap().table_cells(0).into_iter()
            .filter(|cell| cell.0 == 1).map(|cell| cell.6).collect::<Vec<_>>();
        v.prepare_layout(720., window, cx);
        let original = widths(v);
        v.replace_and_mark_text_in_range(None, "cong'you'kan'shu'ru", None, window, cx);
        v.prepare_layout(720., window, cx);
        let active = widths(v);
        assert_eq!(active[0], original[0]);
        assert!(active[1] > original[1]);
        assert_eq!(active[2], original[2]);
        v.prepare_layout(640., window, cx);
        v.replace_text_in_range(None, "", window, cx);
        v.prepare_layout(640., window, cx);
        assert_eq!(widths(v), original);
        assert_eq!(&*v.host.parsed.source, source);
    }));
}

#[test]
fn table_ime_resize_uses_the_unmarked_table_for_neighbor_widths() {
    let markdown = "| 项目 | 备注 | 状态 |\n| --- | --- | --- |\n| 编辑 |  | 通过 |\n";
    let html = "<table><tr><th>项目</th><th>备注</th><th>状态</th></tr><tr><td>编辑</td><td></td><td>通过</td></tr></table>";
    let filled_md = markdown.replace("|  |", "| 交付前复核 |");
    let filled_html = html.replace("<td></td>", "<td>交付前复核</td>");
    for (source, anchor) in [
        (markdown, "  | 通过"), (html, "</td><td>通过"),
        (filled_md.as_str(), "前复核"), (filled_html.as_str(), "前复核"),
    ] {
        let at = source.find(anchor).unwrap();
        let mut app = TestAppContext::single();
        let (view, cx) = editor(&mut app, ViewMode::Semantic, source, at);
        cx.update(|window, cx| view.update(cx, |v, cx| {
            let layout = |v: &mut NomoMark, width: f32, window: &Window, cx: &mut Context<NomoMark>| {
                v.bounds = Some(Bounds::new(point(px(0.), px(0.)), size(px(width), px(440.))));
                v.prepare_layout(width, window, cx);
                v.layout.as_ref().unwrap().table_cells(0).into_iter()
                    .filter(|cell| cell.0 == 1).map(|cell| cell.6).collect::<Vec<_>>()
            };
            // 先取未组字时在各宽度的排版，避免将拼音误算为列的正文需求。
            let sizes = [296., 297., 288., 204., 360., 296.];
            let stable = sizes.map(|width| layout(v, width, window, cx));
            v.replace_and_mark_text_in_range(None, "zhong'wen'shu'ru'fa", None, window, cx);
            for (width, expected) in sizes.into_iter().zip(stable.iter()) {
                let active = layout(v, width, window, cx);
                assert!(v.host.interaction.composing);
                // HTML 单元格宽度由左右坐标相减得到，允许浮点舍入误差。
                for col in [0, 2] {
                    assert!((active[col] - expected[col]).abs() < 0.001, "{source} {width}: {active:?} vs {expected:?}");
                }
                assert!(active[1] + 0.001 >= expected[1]);
                assert!(active.iter().sum::<f32>() <= (width - 1.).max(expected.iter().sum::<f32>()) + 0.01);
                if width == 296. { assert!(active[1] > expected[1]); }
            }
            v.replace_text_in_range(None, "", window, cx);
            assert_eq!(layout(v, sizes[0], window, cx), stable[0]);
            assert_eq!(&*v.host.parsed.source, source);
        }));
    }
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
fn document_start_then_enter_keeps_inline_math_intact() {
    for source in ["$x^3$", r"\(x^3\)"] {
        let mut app = TestAppContext::single();
        let (view, cx) = editor(&mut app, ViewMode::Semantic, source, source.len());
        cx.update(|window, cx| view.update(cx, |v, cx| {
            v.prepare_layout(720., window, cx);
            assert!(v.host.parsed.events.iter().any(|(event, range)|
                matches!(event, pulldown_cmark::Event::InlineMath(_)) && *range == (0..source.len())));
        }));
        cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-up" } else { "ctrl-home" });
        assert_position(&view, cx, 0);
        cx.simulate_keystrokes("enter");
        view.update(cx, |v, _| {
            assert_eq!(v.host.parsed.source.as_ref(), format!("\n\n{source}"));
            assert_eq!(v.local_cursor(), 2);
        });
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
