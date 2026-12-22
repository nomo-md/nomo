use super::*;

#[test]
fn password_hit_testing_roundtrips_full_clusters_without_exposing_contents() {
    let content = "e\u{301}🇨🇳👨‍👩‍👧‍👦👍🏾z";
    for (index, (start, g)) in content.grapheme_indices(true).enumerate() {
        let pos = index * '•'.len_utf8();
        assert_eq!(mask_offset(content, start), pos);
        assert_eq!(unmask_offset(content, pos), start);
        assert_eq!(unmask_offset(content, pos + '•'.len_utf8()), start + g.len());
    }
    assert_eq!(mask_offset(content, content.len()), "•••••".len());
}

#[test]
fn field_utf16_ime_cannot_split_a_surrogate_or_a_combining_sequence() {
    let text = "a😀e\u{301}国";
    assert_eq!(from_utf16(text, &(1..2)), 1..5);
    assert_eq!(from_utf16(text, &(2..2)), 1..1);
    assert_eq!(from_utf16(text, &(3..4)), 5..8);
    assert_eq!(from_utf16(text, &(5..3)), 5..8);
    assert_eq!(from_utf16(text, &(5..999)), 8..11);
    assert_eq!(from_utf16("", &(0..1)), 0..0);
}

#[cfg(windows)]
#[test]
fn text_field_moves_selects_cancels_composition_and_commits_from_the_original_range() {
    let app = gpui::Application::with_platform(std::rc::Rc::new(gpui_platform_windows::WindowsPlatform::new(true).unwrap()));
    app.run(move |cx| {
        let field = cx.new(|cx| TextField::new("test", cx));
        field.update(cx, |f, cx| {
            f.set_text("你好👨‍👩‍👧‍👦e\u{301}.md", cx);
            f.select_file_stem(cx);
            let stem = f.selected.clone();
            assert_eq!(&f.content[stem.clone()], "你好👨‍👩‍👧‍👦e\u{301}");
            f.move_to(stem.end, cx);
            f.extend_to(f.previous_boundary(f.cursor()), cx);
            f.extend_to(f.previous_boundary(f.cursor()), cx);
            assert!(f.reversed);
            let range = f.selected.clone();
            assert_eq!(&f.content[range.clone()], "👨‍👩‍👧‍👦e\u{301}");
            f.mark(None, "n", Some(1..1), cx);
            f.mark(None, "ni", Some(2..2), cx);
            assert_eq!(f.content, "你好ni.md");
            assert_eq!(f.cursor(), 8);
            f.word(false, false, true, cx);
            assert_eq!(f.content, "你好ni.md");
            f.mark(None, "", None, cx);
            assert!(!f.is_composing() && f.reversed);
            assert_eq!(f.selected, range);
            assert_eq!(f.content, "你好👨‍👩‍👧‍👦e\u{301}.md");
            f.mark(None, "ni", None, cx);
            f.replace(f.marked.clone().unwrap(), "你", cx);
            assert_eq!(f.content, "你好你.md");
            assert!(!f.is_composing() && !f.reversed);
            assert_eq!(f.cursor(), 9);
            f.set_text("研究人工智能", cx);
            f.move_to(f.content.len(), cx);
            f.word(false, true, false, cx);
            assert_eq!(&f.content[f.selected.clone()], "智能");
            f.word(false, false, true, cx);
            assert_eq!(f.content, "研究人工");
            f.word(false, false, true, cx);
            assert_eq!(f.content, "研究");
            f.password = true;
            f.word(false, true, false, cx);
            assert_eq!(f.selected, 0..f.content.len());
            f.password = false;
            f.set_multiline(3);
            f.set_text("first\nsecond", cx);
            f.edge(false, true, true, cx);
            assert_eq!(f.selected, 0..12);
            f.submit(false, cx);
            assert_eq!(f.content, "\n");
        });
        cx.quit();
    });
}
