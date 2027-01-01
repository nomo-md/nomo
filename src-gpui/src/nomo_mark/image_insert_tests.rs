//! 使用 GPUI 测试平台的文件选择器和正式文档会话，不打开系统窗口。
use super::*;
use crate::{editor, embeds::EmbedStore, images::ImageStore, settings::Settings};
use gpui::{TestAppContext, VisualTestContext};
use std::path::Path;

fn editor<'a>(
    app: &'a mut TestAppContext, root: &Path, mode: ViewMode, source: &str, at: usize,
) -> (Entity<DocumentHost>, &'a mut VisualTestContext) {
    let path = root.join("note.md");
    std::fs::write(&path, source).unwrap();
    let port = NativeWindowPort::open(root.into(), "insert".into(), Some(path), None).unwrap();
    let status = port.status().unwrap();
    let loaded = port.load_initial_group(status.revision, &Default::default()).unwrap();
    let mut adapter = WindowHostAdapter::new(loaded.input, "image", 0, loaded.context).unwrap();
    adapter.selection = DocumentSelection::caret(at as u64);
    app.update(|cx| {
        cx.set_global(Settings::default());
        cx.set_global(Theme::light());
        cx.set_global(ImageStore::default());
        cx.set_global(EmbedStore::default());
        cx.set_global(crate::ui::motion::MotionPreference { reduced: true });
        crate::nomo_mark::view::bind_keys(cx);
    });
    app.add_window_view(|window, cx| {
        let host = DocumentHost::workspace(port, adapter, status, mode, None, cx);
        window.focus(&host.control.focus_handle(cx), cx);
        host
    })
}

fn insert(
    host: &Entity<DocumentHost>, cx: &mut VisualTestContext, name: &str, align: &str, width: &str,
) {
    let path = cx.update(|window, cx| {
        Settings::set_with(cx, "imageHandlingSettings", serde_json::json!({
            "defaultImageAlign": align, "defaultImageWidth": width,
        }), false);
        host.update(cx, |doc, cx| {
            doc.choose_images(window, cx);
            doc.path().unwrap().with_file_name(name)
        })
    });
    let color = if name == "first.png" { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
    image::RgbaImage::from_pixel(80, 40, image::Rgba(color)).save(&path).unwrap();
    cx.simulate_path_prompt_response(|_| Some(vec![path]));
    cx.run_until_parked();
    cx.update(|_, cx| {
        let doc = host.read(cx);
        let view = doc.control.read(cx);
        assert_eq!(view.host.pending_count(), 0);
        assert!(view.host.parsed.source.contains(name), "{}", doc.message);
    });
}

fn snapshot(host: &Entity<DocumentHost>, cx: &mut VisualTestContext) -> (String, DocumentSelection) {
    cx.update(|_, cx| {
        let view = host.read(cx).control.read(cx);
        (view.host.parsed.source.to_string(), view.host.selection)
    })
}

fn visible_images(host: &Entity<DocumentHost>, cx: &mut VisualTestContext) -> Vec<(ImageProperties, gpui::Pixels)> {
    cx.update(|_, cx| {
        let view = host.read(cx).control.read(cx);
        let parsed = &view.host.parsed;
        let (layout, origin, clip) = view.visible_review_layout().unwrap();
        let mut images = Vec::new();
        layout.find_visible_image(origin, clip, &mut |range, bounds| {
            let mut image = ImageProperties::read(&parsed.source[range.clone()]).unwrap();
            if image.align.is_empty() && let Some(cell) = parsed.html_cell_at(range.start) {
                image.align = cell.align.clone().unwrap_or_default();
            }
            images.push((image, bounds.top()));
            false
        });
        images
    })
}

fn insert_above(first: &str, second: &str, width: &str) {
    let dir = tempfile::tempdir().unwrap();
    let mut app = TestAppContext::single();
    let (host, cx) = editor(&mut app, dir.path(), ViewMode::Semantic, "", 0);
    insert(&host, cx, "first.png", first, "");
    let original = visible_images(&host, cx);
    assert_eq!(original.len(), 1, "{:?}", snapshot(&host, cx));
    assert_eq!(original[0].0.alt, "first.png");
    assert_eq!(original[0].0.align, if first == "none" { "" } else { first });
    cx.dispatch_action(editor::MoveDocStart);
    cx.simulate_keystrokes("enter");
    let below = snapshot(&host, cx);
    cx.simulate_keystrokes("up");
    let before = snapshot(&host, cx);
    assert!(before.1.head_byte < below.1.head_byte, "{below:?} -> {before:?}");
    insert(&host, cx, "second.png", second, width);
    let after = snapshot(&host, cx);
    let images = visible_images(&host, cx);
    assert_eq!(images.len(), 2, "{before:?} -> {after:?}");
    assert_eq!(images[0].0.alt, "second.png");
    assert_eq!(images[0].0.width, width);
    assert_eq!(images[0].0.align, if second == "none" { "" } else { second });
    assert_ne!(images[0].0.src, images[1].0.src);
    assert_eq!(images[1].0, original[0].0);
    assert!(images[0].1 < images[1].1);
    cx.dispatch_action(editor::Undo);
    assert_eq!(snapshot(&host, cx), before);
    cx.dispatch_action(editor::Redo);
    assert_eq!(snapshot(&host, cx), after);
    assert_eq!(visible_images(&host, cx), images);
}

#[test]
fn issue_260_default() { insert_above("none", "none", ""); }

#[test]
fn issue_260_left() { insert_above("left", "left", ""); }

#[test]
fn issue_260_center() { insert_above("center", "center", ""); }

#[test]
fn issue_260_right() { insert_above("right", "right", ""); }

#[test]
fn issue_260_changed_alignment() {
    insert_above("left", "right", "48px");
    insert_above("right", "none", "");
    insert_above("none", "center", "25%");
}

#[test]
fn only_an_empty_standalone_alignment_paragraph_can_be_replaced() {
    for html in [
        "<p>@</p>", "<p align='right' id='keep'>@</p>", "<div align='right'>@</div>",
        "<p align='left'>前@后</p>", "<p align='center'>@<span></span></p>",
        "<div><p align='left'>@</p></div>", "<p align='center'>@&nbsp;</p>",
    ] {
        let at = html.find('@').unwrap();
        let parsed = crate::nomo_mark::parse::fixture(&html.replace('@', ""));
        assert_eq!(image_properties::empty_alignment_paragraph(&parsed, &(at..at)), None, "{html}");
    }
}

#[test]
fn inline_markdown_and_source_keep_literal_image_syntax() {
    for (mode, prefix, suffix) in [
        (ViewMode::Semantic, "前", "后"),
        (ViewMode::Source, "<p align=\"center\">", "</p>"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut app = TestAppContext::single();
        let source = format!("{prefix}{suffix}");
        let (host, cx) = editor(&mut app, dir.path(), mode, &source, prefix.len());
        insert(&host, cx, "first.png", "right", "48px");
        let (text, selection) = snapshot(&host, cx);
        assert!(text.starts_with(&format!("{prefix}![first.png](<./assets/")), "{text:?}");
        assert!(text.ends_with(&format!(">){{width=48px align=right}}{suffix}")), "{text:?}");
        assert_eq!(selection, DocumentSelection::caret((text.len() - suffix.len()) as u64));
        if mode == ViewMode::Semantic { assert_eq!(visible_images(&host, cx).len(), 1); }
    }
}
