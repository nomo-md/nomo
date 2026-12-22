//! 真实会话和 GPUI 实体，不建桌面窗口。两次独立选择覆盖同栏第 64/65 段的边界。
use super::*;
use crate::nomo_mark::session_window::WindowRequest;
use std::rc::Rc;

#[test]
fn selection_follows_the_current_fragment_in_both_directions() {
    let dir = tempfile::tempdir().unwrap();
    let source = (1..=70).map(|i| format!("Row {i:02} alpha beta gamma\n\n")).collect::<String>();
    let port = NativeWindowPort::open(dir.path().into(), "selection".into(), None, Some(source.clone())).unwrap();
    let request = WindowRequest::default();
    let first = port.load_initial_group(0, &request).unwrap();
    let split = source.find("Row 65").unwrap() as u64;
    assert_eq!(first.input.to_byte, split);
    let second = port.load_group(0, split, None, &request).unwrap();
    let mut a = WindowHostAdapter::new(first.input, "first", 0, first.context).unwrap();
    let mut b = WindowHostAdapter::new(second.input, "second", 0, second.context).unwrap();
    for view in [&mut a, &mut b] {
        let stamp = LayoutStamp {
            identity: view.parsed.identity.clone(),
            width: 600.,
            font_generation: 0,
            resource_generation: 0,
            zoom: 1.,
        };
        view.mark_layout_ready(stamp, 32.).unwrap();
    }
    b.set_readonly(true);
    let status = port.status().unwrap();
    let offset_source = source.clone();
    let fragment = move |s: &str| {
        let anchor_byte = offset_source.find(s).unwrap() as u64;
        DocumentSelection { anchor_byte, head_byte: anchor_byte + s.len() as u64 }
    };
    let left = fragment("Row 64");
    let right = fragment("Row 65");
    let app = gpui::Application::with_platform(Rc::new(gpui_platform_windows::WindowsPlatform::new(true).unwrap()));
    app.run(move |cx| {
        cx.set_global(crate::settings::Settings::default());
        cx.set_global(crate::images::ImageStore::default());
        cx.set_global(crate::embeds::EmbedStore::default());
        let host = cx.new(|cx| DocumentHost::workspace(port, a, status, ViewMode::Semantic, None, cx));
        let first = host.read(cx).control.clone();
        let second = cx.new(|cx| NomoMark::new(b, cx));
        host.update(cx, |h, cx| {
            let viewport = &mut h.panes[0].viewport;
            viewport.dirty = false;
            viewport.mounts.push(viewport_ui::Mounted {
                view: second.clone(),
                _subscription: cx.subscribe(&second, DocumentHost::event),
                height: 32.0,
            });
        });
        let select = |view: &Entity<NomoMark>, selection: DocumentSelection, cx: &mut gpui::App| {
            host.update(cx, |h, cx| {
                assert!(h.promote(view, cx));
                view.update(cx, |v, cx| v.select(selection, cx));
                h.sync_selection(cx);
                assert_eq!(h.selection(cx), selection);
            });
        };
        select(&first, left, cx);
        select(&second, right, cx);
        assert_eq!(host.read(cx).port.copy_range(0, host.read(cx).selection(cx).range()).unwrap(), "Row 65");
        let old = first.read(cx).host.selection.range();
        assert!(old.is_empty() || old.start >= split, "first fragment kept {old:?}");
        select(&second, DocumentSelection { anchor_byte: left.anchor_byte, head_byte: right.head_byte }, cx);
        second.update(cx, |v, cx| v.test_cancel_composition(cx));
        assert_eq!(host.read(cx).port.copy_range(0, 0..source.len() as u64).unwrap(), source);
        select(&first, left, cx);
        let old = second.read(cx).host.selection.range();
        assert!(old.is_empty() || old.end <= split, "second fragment kept {old:?}");
        let reverse = DocumentSelection { anchor_byte: right.head_byte, head_byte: left.anchor_byte };
        select(&first, reverse, cx);
        assert_eq!(second.read(cx).host.selection, reverse);
        assert_eq!(host.read(cx).port.copy_range(0, reverse.range()).unwrap(), "Row 64 alpha beta gamma\n\nRow 65");
        select(&first, DocumentSelection::caret(left.anchor_byte), cx);
        assert!(second.read(cx).host.selection.range().is_empty());
        for (from, to, source_view, target_view) in
            [("Row 60", "Row 70", &first, &second), ("Row 70", "Row 50", &second, &first)]
        {
            let from = fragment(from).anchor_byte;
            let to = fragment(to).head_byte;
            let selection = DocumentSelection { anchor_byte: from, head_byte: to };
            select(source_view, DocumentSelection::caret(from), cx);
            source_view.update(cx, |v, cx| v.test_drag_to(to, cx));
            host.update(cx, |h, cx| {
                h.sync_selection(cx);
                assert_eq!(target_view.read(cx).host.selection, selection);
                assert!(h.promote(target_view, cx));
                assert_eq!(h.selection(cx), selection);
                let span = selection.range();
                assert_eq!(h.port.copy_range(0, span.clone()).unwrap(), source[span.start as usize..span.end as usize]);
            });
        }
        // 先交接输入片段，再走 Shift 点击实际使用的定位逻辑，沿用原始起点。
        for (from, to, source_view, target_view) in
            [("Row 01", "Row 70", &first, &second), ("Row 70", "Row 01", &second, &first)]
        {
            let anchor_byte = fragment(from).anchor_byte;
            let head_byte = fragment(to).head_byte;
            let expected = DocumentSelection { anchor_byte, head_byte };
            select(source_view, DocumentSelection::caret(anchor_byte), cx);
            host.update(cx, |h, cx| {
                assert!(h.promote(target_view, cx));
                target_view.update(cx, |v, cx| v.test_shift_click(head_byte, cx));
                h.sync_selection(cx);
                assert_eq!(h.selection(cx), expected);
                assert_eq!(source_view.read(cx).host.selection, expected);
                let span = expected.range();
                assert_eq!(h.port.copy_range(0, span.clone()).unwrap(), source[span.start as usize..span.end as usize]);
            });
        }
        host.update(cx, |h, cx| {
            h.event(first.clone(), &ControlEvent::SelectAll, cx);
            h.sync_selection(cx);
            let full = DocumentSelection { anchor_byte: 0, head_byte: source.len() as u64 };
            assert_eq!(h.selection(cx), full);
            assert_eq!(second.read(cx).host.selection, full);
            assert_eq!(h.port.copy_range(0, full.range()).unwrap(), source);
        });
        host.update(cx, |h, cx| {
            let origin = keyboard_session::NavigationOrigin::capture(h, cx);
            let request = WindowRequest::default();
            h.navigating = true;
            first.update(cx, |v, cx| v.select(left, cx));
            assert!(!origin.accept(h, &request, cx));
            assert!(!h.navigating);
            assert_eq!(h.selection(cx), left);
            let origin = keyboard_session::NavigationOrigin::capture(h, cx);
            h.navigating = true;
            request.cancel();
            assert!(!origin.accept(h, &request, cx));
            assert!(h.navigating, "cancelled request must not release newer navigation");
            h.navigating = false;
            let initial = h.port.load_initial_group(0, &WindowRequest::default()).unwrap();
            assert_eq!(initial.input.to_byte, split);
            let full = DocumentSelection { anchor_byte: 0, head_byte: source.len() as u64 };
            h.install(initial, Some(full), cx).unwrap();
            assert_eq!(h.selection(cx), full, "restoring a full selection must not clip to the first group");
        });
        cx.quit();
    });
}
