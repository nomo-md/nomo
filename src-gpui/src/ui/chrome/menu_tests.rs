use super::*;
use gpui::{Entity, TestAppContext, VisualTestContext};

fn compact_menu(app: &mut TestAppContext) -> (Entity<Chrome>, &mut VisualTestContext) {
    app.update(|cx| {
        cx.set_global(Theme::light());
        cx.set_global(crate::settings::Settings::default());
        cx.set_global(crate::ui::motion::MotionPreference { reduced: true });
    });
    let (view, cx) = app.add_window_view(|_, cx| {
        let mut chrome = Chrome::new(cx);
        chrome.state.compact_document = true;
        chrome.state.view_menu.mode = Some(EditorMode::Semantic);
        chrome.state.capabilities.push(ChromeCapability::ExportHtml);
        chrome
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let trigger = point(px(TITLEBAR_EDGE_INSET + 2.5 * TITLEBAR_BUTTON_HEIGHT), px(TITLEBAR_HEIGHT / 2.));
    cx.simulate_mouse_move(trigger, None, Default::default());
    cx.simulate_click(trigger, Default::default());
    (view, cx)
}

fn panel(chrome: &Chrome, menu: Menu) -> &ScrollHandle {
    &chrome.menus.iter().find(|panel| panel.menu == menu).unwrap().scroll
}

fn row(view: &Entity<Chrome>, cx: &mut VisualTestContext, menu: Menu, child: Menu) -> Point<Pixels> {
    view.update(cx, |chrome, cx| {
        let index = chrome.items(menu, false, cx).iter()
            .position(|entry| matches!(entry.action, MenuAction::Submenu(target) if target == child)).unwrap();
        let scroll = panel(chrome, menu);
        scroll.bounds_for_item(index).unwrap().center() + scroll.offset()
    })
}

fn assert_path(view: &Entity<Chrome>, cx: &mut VisualTestContext, path: &[Menu]) {
    view.update(cx, |chrome, _| {
        assert_eq!(chrome.menus.iter().map(|panel| panel.menu).collect::<Vec<_>>(), path);
    });
}

// 同一段斜移内先检查中间状态，避免测试执行器在两步之间推进延时任务。
fn move_now(cx: &mut VisualTestContext, position: Point<Pixels>) {
    cx.update(|window, cx| {
        window.dispatch_event(gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
            position, ..Default::default()
        }), cx);
    });
}

fn settle(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.executor().advance_clock(std::time::Duration::from_millis(500));
    cx.run_until_parked();
}

#[test]
fn hover_opens_export_without_moving_its_parents() {
    for width in [1280., 640.] {
        let mut app = TestAppContext::single();
        let (view, cx) = compact_menu(&mut app);
        cx.simulate_resize(gpui::size(px(width), px(800.)));
        cx.run_until_parked();
        let file = row(&view, cx, Menu::CompactRoot, Menu::File);
        cx.simulate_mouse_move(file, None, Default::default());
        let export = row(&view, cx, Menu::File, Menu::Export);
        let parents = |chrome: &Chrome| [Menu::CompactRoot, Menu::File].map(|menu| panel(chrome, menu).bounds());
        let before = view.update(cx, |chrome, _| parents(chrome));
        cx.simulate_mouse_move(export, None, Default::default());
        let html = view.update(cx, |chrome, _| {
            assert_eq!(parents(chrome), before);
            let child = panel(chrome, Menu::Export);
            assert!(child.bounds().left() >= before[1].right(), "{before:?} {:?}", child.bounds());
            assert!(child.bounds().right() <= px(width));
            child.bounds_for_item(0).unwrap().center()
        });
        cx.simulate_mouse_move(html, None, Default::default());
        view.update(cx, |chrome, _| assert_eq!(chrome.menus[2].selected, Some(0)));
        cx.simulate_click(html, Default::default());
        assert_path(&view, cx, &[]);
    }
}

#[test]
fn diagonal_moves_protect_both_branches_until_the_child_is_reached() {
    let mut app = TestAppContext::single();
    let (view, cx) = compact_menu(&mut app);
    let file = row(&view, cx, Menu::CompactRoot, Menu::File);
    cx.simulate_mouse_move(file, None, Default::default());
    let edit = row(&view, cx, Menu::CompactRoot, Menu::Edit);
    move_now(cx, point(file.x + px(80.), edit.y));
    assert_path(&view, cx, &[Menu::CompactRoot, Menu::File]);

    let export = row(&view, cx, Menu::File, Menu::Export);
    cx.simulate_mouse_move(export, None, Default::default());
    settle(cx);
    assert_path(&view, cx, &[Menu::CompactRoot, Menu::File, Menu::Export]);
    move_now(cx, export + point(px(80.), px(31.)));
    assert_path(&view, cx, &[Menu::CompactRoot, Menu::File, Menu::Export]);
    let html = view.update(cx, |chrome, _| panel(chrome, Menu::Export).bounds_for_item(0).unwrap().center());
    cx.simulate_mouse_move(html, None, Default::default());
    settle(cx);
    view.update(cx, |chrome, _| assert_eq!(chrome.menus[2].selected, Some(0)));
}

#[test]
fn lingering_switches_rows_and_turning_away_switches_immediately() {
    let mut app = TestAppContext::single();
    let (view, cx) = compact_menu(&mut app);
    let file = row(&view, cx, Menu::CompactRoot, Menu::File);
    let edit = row(&view, cx, Menu::CompactRoot, Menu::Edit);
    for linger in [true, false] {
        cx.simulate_mouse_move(file, None, Default::default());
        move_now(cx, point(file.x + px(80.), edit.y));
        assert_path(&view, cx, &[Menu::CompactRoot, Menu::File]);
        if linger { settle(cx); } else { move_now(cx, point(file.x + px(60.), edit.y)); }
        assert_path(&view, cx, &[Menu::CompactRoot, Menu::Edit]);
    }
}

#[test]
fn keyboard_returns_one_level_at_a_time_and_click_overrides_protection() {
    let mut app = TestAppContext::single();
    let (view, cx) = compact_menu(&mut app);
    cx.simulate_keystrokes("home right");
    assert_path(&view, cx, &[Menu::CompactRoot, Menu::File]);
    let export = row(&view, cx, Menu::File, Menu::Export);
    cx.simulate_mouse_move(export, None, Default::default());
    cx.simulate_keystrokes("left");
    assert_path(&view, cx, &[Menu::CompactRoot, Menu::File]);
    cx.simulate_keystrokes("right");
    assert_path(&view, cx, &[Menu::CompactRoot, Menu::File, Menu::Export]);
    cx.simulate_keystrokes("escape escape");
    assert_path(&view, cx, &[Menu::CompactRoot]);
    let file = row(&view, cx, Menu::CompactRoot, Menu::File);
    cx.simulate_mouse_move(file, None, Default::default());
    let edit = row(&view, cx, Menu::CompactRoot, Menu::Edit) + point(px(80.), px(0.));
    move_now(cx, edit);
    cx.simulate_click(edit, Default::default());
    assert_path(&view, cx, &[Menu::CompactRoot, Menu::Edit]);
    cx.simulate_keystrokes("escape escape");
    settle(cx);
    assert_path(&view, cx, &[]);
}

#[test]
fn scrolling_a_long_parent_dismisses_its_child_and_preserves_the_root() {
    let mut app = TestAppContext::single();
    let (view, cx) = compact_menu(&mut app);
    cx.simulate_resize(gpui::size(px(900.), px(420.)));
    cx.run_until_parked();
    let paragraph = row(&view, cx, Menu::CompactRoot, Menu::Paragraph);
    cx.simulate_mouse_move(paragraph, None, Default::default());
    let heading = row(&view, cx, Menu::Paragraph, Menu::Heading);
    cx.simulate_mouse_move(heading, None, Default::default());
    assert_path(&view, cx, &[Menu::CompactRoot, Menu::Paragraph, Menu::Heading]);
    cx.simulate_event(gpui::ScrollEvent {
        position: heading, delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-150.))), ..Default::default()
    });
    view.update(cx, |chrome, _| assert!(panel(chrome, Menu::Paragraph).offset().y < px(0.)));
    assert_path(&view, cx, &[Menu::CompactRoot, Menu::Paragraph]);
}

#[test]
fn previous_frame_cannot_reopen_a_replaced_branch() {
    let mut app = TestAppContext::single();
    let (view, cx) = compact_menu(&mut app);
    let file = row(&view, cx, Menu::CompactRoot, Menu::File);
    let edit = row(&view, cx, Menu::CompactRoot, Menu::Edit);
    cx.simulate_mouse_move(file, None, Default::default());
    let export = row(&view, cx, Menu::File, Menu::Export);
    cx.simulate_mouse_move(export, None, Default::default());
    let html = view.update(cx, |chrome, _| panel(chrome, Menu::Export).bounds_for_item(0).unwrap().center());
    move_now(cx, edit);
    move_now(cx, export);
    move_now(cx, html);
    assert_path(&view, cx, &[Menu::CompactRoot, Menu::Edit]);
}

#[test]
fn standard_file_menu_keeps_its_submenu_during_a_slow_diagonal_move() {
    let mut app = TestAppContext::single();
    let (view, cx) = compact_menu(&mut app);
    view.update_in(cx, |chrome, window, cx| {
        chrome.state.compact_document = false;
        chrome.open(Menu::File, window, cx);
    });
    cx.run_until_parked();
    let export = row(&view, cx, Menu::File, Menu::Export);
    cx.simulate_mouse_move(export, None, Default::default());
    assert_path(&view, cx, &[Menu::File, Menu::Export]);
    for dx in [70., 90., 110.] {
        move_now(cx, export + point(px(dx), px(31.)));
        cx.run_until_parked();
        cx.executor().advance_clock(std::time::Duration::from_millis(150));
        cx.run_until_parked();
        assert_path(&view, cx, &[Menu::File, Menu::Export]);
    }
    settle(cx);
    assert_path(&view, cx, &[Menu::File]);
}
