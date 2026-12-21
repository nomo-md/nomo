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
    let a = WindowHostAdapter::new(first.input, "first", 0, first.context).unwrap();
    let mut b = WindowHostAdapter::new(second.input, "second", 0, second.context).unwrap();
    b.set_readonly(true);
    let status = port.status().unwrap();
    let fragment = |s: &str| {
        let anchor_byte = source.find(s).unwrap() as u64;
        DocumentSelection { anchor_byte, head_byte: anchor_byte + s.len() as u64 }
    };
    let left = fragment("Row 64");
    let right = fragment("Row 65");
    let app = gpui::Application::with_platform(Rc::new(gpui_windows::WindowsPlatform::new(true).unwrap()));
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
                view: second.clone(), _subscription: cx.subscribe(&second, DocumentHost::event), height: 32.0,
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
        select(&first, left, cx);
        let old = second.read(cx).host.selection.range();
        assert!(old.is_empty() || old.end <= split, "second fragment kept {old:?}");
        let reverse = DocumentSelection { anchor_byte: right.head_byte, head_byte: left.anchor_byte };
        select(&first, reverse, cx);
        assert_eq!(second.read(cx).host.selection, reverse);
        assert_eq!(host.read(cx).port.copy_range(0, reverse.range()).unwrap(), "Row 64 alpha beta gamma\n\nRow 65");
        select(&first, DocumentSelection::caret(left.anchor_byte), cx);
        assert!(second.read(cx).host.selection.range().is_empty());
        cx.quit();
    });
}
