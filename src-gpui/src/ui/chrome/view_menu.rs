use super::{Menu, MenuAction, MenuItem, ToolbarLocale, action};
use crate::settings::{DocumentNavigationLayout, EditorMode, Settings, ThemeMode};
use gpui::{Action, App, Global};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ViewMenuState {
    pub mode: Option<EditorMode>,
    pub editing_locked: bool,
    pub split_available: bool,
    pub outline_visible: bool,
    outline_layout: DocumentNavigationLayout,
    pub sidebar_visible: bool,
    toolbar_visible: bool,
    pub compact_mode: bool,
    pub focus_mode: bool,
    pub(super) reviews_enabled: bool,
    document_line_numbers: bool,
    code_line_numbers: bool,
    zoom_control_visible: bool,
    stats_visible: bool,
    lint_indicator: Option<bool>,
    edit_lock_button_visible: bool,
    typography: bool,
    follows_system_theme: bool,
}

impl Global for ViewMenuState {}

#[test]
fn document_line_numbers_menu_tracks_settings_separately_from_code() {
    let mut settings = Settings::default();
    let locale = ToolbarLocale::fallback();
    for (document, code) in [(false, true), (true, false)] {
        settings.document_line_numbers = document;
        settings.code_line_numbers = code;
        for mode in [None, Some(EditorMode::Split)] {
            let state = ViewMenuState { mode, ..ViewMenuState::from_settings(&settings) };
            let items = state.items(Menu::ViewText, locale);
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].label.as_ref(), "正文行号");
            assert!(items[0].enabled);
            assert_eq!(items[0].checked, Some(document));
            assert_eq!(items[1].label.as_ref(), locale.app_text("settings.codeBlockLineNumbersVisible.label"));
            assert!(items[1].enabled);
            assert_eq!(items[1].checked, Some(code));
        }
    }
}

impl ViewMenuState {
    pub(crate) fn from_settings(settings: &Settings) -> Self {
        Self {
            outline_layout: settings.document_navigation_layout,
            sidebar_visible: settings.show_sidebar,
            toolbar_visible: settings.show_toolbar && !settings.focus_mode,
            compact_mode: settings.compact_mode,
            focus_mode: settings.focus_mode,
            reviews_enabled: settings.reviews_enabled,
            document_line_numbers: settings.document_line_numbers,
            code_line_numbers: settings.code_line_numbers,
            zoom_control_visible: settings.zoom_control_visible,
            stats_visible: settings.stats_visible,
            lint_indicator: settings.markdown_lint_enabled.then_some(settings.lint_indicator_visible),
            edit_lock_button_visible: settings.edit_lock_button_visible,
            typography: settings.typography,
            follows_system_theme: settings.theme_mode == ThemeMode::System,
            ..Self::default()
        }
    }

    pub(super) fn items(self, menu: Menu, locale: ToolbarLocale) -> Vec<MenuItem> {
        self.build_items(menu, locale, false)
    }

    fn build_items(self, menu: Menu, locale: ToolbarLocale, keep_hidden: bool) -> Vec<MenuItem> {
        let document = self.mode.is_some();
        let action = |key, shortcut, action: fn() -> Box<dyn Action>, enabled| {
            MenuItem::new(locale.app_text(key), shortcut, MenuAction::Dispatch(action), enabled)
        };
        let separator = MenuItem::separator;
        match menu {
            Menu::View => [
                action("menu.modeSemantic", "", || Box::new(action::ModeSemantic), document)
                    .checked(self.mode == Some(EditorMode::Semantic)),
                action("menu.modeSource", "", || Box::new(action::ModeSource), document)
                    .checked(self.mode == Some(EditorMode::Source)),
                action("menu.modeSplit", "", || Box::new(action::ModeSplit), document && self.split_available)
                    .checked(self.mode == Some(EditorMode::Split)),
                separator(),
                action("menu.toggleSidebar", "", || Box::new(action::ToggleSidebar), true).checked(self.sidebar_visible),
                action("menu.toggleToolbar", "", || Box::new(action::ToggleToolbar), true).checked(self.toolbar_visible),
                action("menu.toggleOutline", "Ctrl + Alt + O", || Box::new(action::ToggleOutline), document).checked(self.outline_visible),
                MenuItem::submenu(Menu::ViewOutlineLayout, locale),
                separator(),
                action("menu.imageManager", "", || Box::new(action::OpenImageManager), true),
                separator(),
                action("menu.compactMode", "", || Box::new(action::ToggleCompactMode), true).checked(self.compact_mode),
                action("menu.focusMode", "", || Box::new(action::ToggleFocusMode), true).checked(self.focus_mode),
            ].into_iter().chain(self.reviews_enabled.then(|| MenuItem::submenu(Menu::ViewReviews, locale))).chain([
                MenuItem::submenu(Menu::ViewText, locale),
                MenuItem::submenu(Menu::ViewCorner, locale),
                separator(),
                MenuItem::submenu(Menu::ViewAppearance, locale),
            ]).collect(),
            Menu::ViewOutlineLayout => {
                use DocumentNavigationLayout::*;
                let mut items = vec![
                    action("settings.documentNavigationLayout.choice.right-outline", "", || Box::new(action::OutlineRight), true)
                        .checked(self.outline_layout == RightOutline),
                    action("settings.documentNavigationLayout.choice.left-tabs", "", || Box::new(action::OutlineLeftTabs), true)
                        .checked(self.outline_layout == LeftTabs),
                    action("settings.documentNavigationLayout.choice.left-split", "", || Box::new(action::OutlineLeftSplit), true)
                        .checked(self.outline_layout == LeftSplit),
                ];
                if keep_hidden || self.outline_layout == RightOutline {
                    items.push(separator());
                    items.push(action("outline.resetPosition", "", || Box::new(action::ResetOutlinePosition), true));
                }
                items
            }
            Menu::ViewReviews if !self.reviews_enabled => Vec::new(),
            Menu::ViewReviews => vec![
                action("review.open", "", || Box::new(action::BrowseOpenReviews), document),
                action("review.resolved", "", || Box::new(action::BrowseResolvedReviews), document),
                action("review.detached", "", || Box::new(action::BrowseDetachedReviews), document),
            ],
            Menu::ViewText => vec![
                action("settings.documentLineNumbersVisible.label", "", || Box::new(action::ToggleDocumentLineNumbers), true)
                    .checked(self.document_line_numbers),
                action("settings.codeBlockLineNumbersVisible.label", "", || Box::new(action::ToggleCodeLineNumbers), true)
                    .checked(self.code_line_numbers),
            ],
            Menu::ViewCorner => vec![
                action("menu.zoomControl", "", || Box::new(action::ToggleZoomControl), true).checked(self.zoom_control_visible),
                action("menu.writingStats", "", || Box::new(action::ToggleWritingStats), true).checked(self.stats_visible),
                action("menu.lintIndicator", "", || Box::new(action::ToggleLintIndicator), self.lint_indicator.is_some())
                    .checked(self.lint_indicator.unwrap_or(false)),
                action("menu.editLockButton", "", || Box::new(action::ToggleEditLockButton), true).checked(self.edit_lock_button_visible),
            ],
            Menu::ViewAppearance => vec![
                action("menu.zoomIn", "", || Box::new(action::ZoomIn), true),
                action("menu.zoomOut", "", || Box::new(action::ZoomOut), true),
                action("menu.zoomReset", "", || Box::new(action::ZoomReset), true),
                separator(),
                action("chrome.switchTheme", "", || Box::new(action::ToggleTheme), true),
                action("menu.followSystemTheme", "", || Box::new(action::FollowSystemTheme), true).checked(self.follows_system_theme),
                action("menu.toggleTypography", "", || Box::new(action::ToggleTypography), true).checked(self.typography),
            ],
            _ => unreachable!("only display menus use this item list"),
        }
    }

    pub(super) fn edit_lock_item(self, locale: ToolbarLocale) -> MenuItem {
        MenuItem::new(locale.app_text("documentLock.lock"), "",
            MenuAction::Dispatch(|| Box::new(action::ToggleEditLock)), self.mode.is_some())
            .checked(self.editing_locked)
    }

    fn native_item(self, entry: MenuItem, locale: ToolbarLocale) -> gpui::MenuItem {
        if entry.separator { return gpui::MenuItem::separator(); }
        match entry.action {
            MenuAction::Dispatch(action) => gpui::MenuItem::Action {
                name: entry.label,
                action: action(),
                os_action: None,
                checked: entry.checked.unwrap_or(false),
                disabled: !entry.enabled,
            },
            MenuAction::Submenu(menu) => gpui::MenuItem::submenu(self.native_menu(menu, locale)),
            _ => unreachable!("native display menus dispatch workspace actions"),
        }
    }

    fn native_menu(self, menu: Menu, locale: ToolbarLocale) -> gpui::Menu {
        // macOS 先注册完整的菜单，之后只更新勾选和显隐，避免反复注册 GPUI 动作。
        let items = self.build_items(menu, locale, cfg!(target_os = "macos"));
        gpui::Menu::new(menu.label(locale))
            .items(items.into_iter().map(|item| self.native_item(item, locale)))
    }
}

fn native_state(cx: &App) -> ViewMenuState {
    // 设置窗口重建系统菜单时，当前文档可能还没有收到下一帧。
    let settings = cx.global::<Settings>();
    let mut state = cx.try_global::<ViewMenuState>().copied().unwrap_or_else(|| ViewMenuState::from_settings(settings));
    state.reviews_enabled = settings.reviews_enabled;
    state.outline_layout = settings.document_navigation_layout;
    state
}

pub(crate) fn native_view_menu(cx: &App) -> gpui::Menu {
    native_state(cx).native_menu(Menu::View, ToolbarLocale::current(cx))
}

pub(crate) fn native_edit_lock_item(cx: &App) -> gpui::MenuItem {
    let locale = ToolbarLocale::current(cx);
    let state = native_state(cx);
    state.native_item(state.edit_lock_item(locale), locale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outline_layout_menu_keeps_visibility_separate_and_limits_reset_to_the_right() {
        use DocumentNavigationLayout::*;
        let locale = ToolbarLocale::fallback();
        let choices = [
            (RightOutline, "右侧大纲", action::OutlineRight.name()),
            (LeftTabs, "左侧标签", action::OutlineLeftTabs.name()),
            (LeftSplit, "左侧上下分区", action::OutlineLeftSplit.name()),
        ];
        for (layout, _, _) in choices {
            let mut settings = Settings::default();
            settings.document_navigation_layout = layout;
            let state = ViewMenuState { mode: Some(EditorMode::Semantic), ..ViewMenuState::from_settings(&settings) };
            let view = state.items(Menu::View, locale);
            let toggle = view.iter().position(|item| item.label.as_ref() == "大纲").unwrap();
            assert!(matches!(view[toggle].action, MenuAction::Dispatch(f) if f().name() == action::ToggleOutline.name()));
            assert_eq!(view[toggle].checked, Some(false));
            assert_eq!(view[toggle + 1].label.as_ref(), "大纲布局");
            assert!(matches!(view[toggle + 1].action, MenuAction::Submenu(Menu::ViewOutlineLayout)));
            assert!(view[toggle + 2].separator);
            assert!(!view.iter().any(|item| item.label.as_ref() == "重置大纲位置"));

            let items = state.items(Menu::ViewOutlineLayout, locale);
            assert_eq!(items.len(), if layout == RightOutline { 5 } else { 3 });
            for (item, (choice, label, command)) in items.iter().zip(choices) {
                assert_eq!(item.label.as_ref(), label);
                assert!(item.enabled);
                assert_eq!(item.checked, Some(layout == choice));
                assert!(matches!(item.action, MenuAction::Dispatch(f) if f().name() == command));
            }
            let registered = state.build_items(Menu::ViewOutlineLayout, locale, true);
            assert_eq!(registered.len(), 5);
            assert!(registered[3].separator);
            assert!(matches!(registered[4].action, MenuAction::Dispatch(f) if f().name() == action::ResetOutlinePosition.name()));
        }
    }

    #[test]
    fn compact_and_focus_are_independent_actions_in_the_view_menu() {
        let locale = ToolbarLocale::fallback();
        for (compact_mode, focus_mode) in [(true, false), (false, true)] {
            let mut settings = Settings::default();
            settings.compact_mode = compact_mode;
            settings.focus_mode = focus_mode;
            let items = ViewMenuState::from_settings(&settings).items(Menu::View, locale);
            for (key, action, checked) in [
                ("menu.compactMode", action::ToggleCompactMode.name(), compact_mode),
                ("menu.focusMode", action::ToggleFocusMode.name(), focus_mode),
            ] {
                let item = items.iter().find(|item| item.label.as_ref() == locale.app_text(key)).unwrap();
                assert!(item.enabled);
                assert_eq!(item.checked, Some(checked));
                assert!(matches!(item.action, MenuAction::Dispatch(dispatch) if dispatch().name() == action));
            }
        }
    }

    #[test]
    fn review_menu_requires_a_document_but_allows_read_only_browsing() {
        let locale = ToolbarLocale::fallback();
        for mode in [None, Some(EditorMode::Semantic)] {
            let mut settings = Settings::default();
            let off = ViewMenuState { mode, ..ViewMenuState::from_settings(&settings) };
            assert!(off.items(Menu::ViewReviews, locale).is_empty());
            assert!(!off.native_menu(Menu::View, locale).items.iter().any(|entry|
                matches!(entry, gpui::MenuItem::Submenu(menu) if menu.name.as_ref() == locale.app_text("review.title"))));
            settings.reviews_enabled = true;
            let state = ViewMenuState { mode, editing_locked: true, ..ViewMenuState::from_settings(&settings) };
            let view = state.native_menu(Menu::View, locale);
            let reviews = view.items.into_iter().find_map(|entry| match entry {
                gpui::MenuItem::Submenu(menu) if menu.name.as_ref() == locale.app_text("review.title") => Some(menu),
                _ => None,
            }).expect("review submenu");
            let expected = [
                ("review.open", action::BrowseOpenReviews.name()),
                ("review.resolved", action::BrowseResolvedReviews.name()),
                ("review.detached", action::BrowseDetachedReviews.name()),
            ];
            assert_eq!(reviews.items.len(), expected.len());
            for (entry, (key, command)) in reviews.items.into_iter().zip(expected) {
                let gpui::MenuItem::Action { name, action, disabled, .. } = entry else { panic!("review action") };
                assert_eq!(name.as_ref(), locale.app_text(key));
                assert_eq!(action.name(), command);
                assert_eq!(disabled, mode.is_none());
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl ViewMenuState {
    pub(crate) fn native_menu_installed(cx: &mut App) {
        native_state(cx).apply_native(cx);
    }

    pub(crate) fn sync_native(self, cx: &mut App) {
        if cx.try_global::<Self>() != Some(&self) { self.apply_native(cx); }
    }

    fn apply_native(self, cx: &mut App) {
        use objc2_app_kit::NSApplication;
        use objc2_foundation::{MainThreadMarker, NSString};

        let Some(mtm) = MainThreadMarker::new() else { return; };
        let Some(menu) = NSApplication::sharedApplication(mtm).mainMenu() else { return; };
        let locale = ToolbarLocale::current(cx);
        if let Some(view) = menu.itemWithTitle(&NSString::from_str(Menu::View.label(locale))).and_then(|item| item.submenu()) {
            self.sync_native_checks(Menu::View, &view, locale);
        }
        if let Some(item) = menu.itemWithTitle(&NSString::from_str(Menu::Edit.label(locale)))
            .and_then(|item| item.submenu())
            .and_then(|edit| edit.itemWithTitle(&NSString::from_str(locale.app_text("documentLock.lock"))))
        {
            item.setState(isize::from(self.editing_locked));
        }
        cx.set_global(self);
    }

    fn sync_native_checks(self, menu: Menu, native: &objc2_app_kit::NSMenu, locale: ToolbarLocale) {
        use objc2_foundation::NSString;

        if menu == Menu::ViewOutlineLayout {
            let hidden = self.outline_layout != DocumentNavigationLayout::RightOutline;
            let reset = native.indexOfItemWithTitle(&NSString::from_str(locale.app_text("outline.resetPosition")));
            if reset > 0 {
                if let Some(item) = native.itemAtIndex(reset) { item.setHidden(hidden); }
                if let Some(separator) = native.itemAtIndex(reset - 1).filter(|item| item.isSeparatorItem()) {
                    separator.setHidden(hidden);
                }
            }
        }
        for entry in self.items(menu, locale) {
            if entry.checked.is_none() && !matches!(entry.action, MenuAction::Submenu(_)) { continue; }
            let Some(item) = native.itemWithTitle(&NSString::from_str(entry.label.as_ref())) else { continue; };
            if let Some(checked) = entry.checked {
                item.setState(isize::from(checked));
            } else if let MenuAction::Submenu(group) = entry.action && let Some(submenu) = item.submenu() {
                self.sync_native_checks(group, &submenu, locale);
            }
        }
    }
}
