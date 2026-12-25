pub(crate) mod caret;
pub(crate) mod text_drag;
pub mod chrome;
pub mod components;
pub(crate) mod dialogs;
pub(crate) mod file_manager;
pub mod editor_popovers;
pub mod emoji_picker;
pub mod file_tree;
pub(crate) mod path_drag;
pub(crate) mod tree_drag;
pub(crate) mod home;
pub mod icon_assets;
mod interface_layout;
mod layout_preview;
pub mod motion;
pub(crate) mod mini;
pub(crate) mod popup;
pub(crate) mod quick_insert;
pub mod settings_schema;
pub mod settings_window;
pub(crate) mod shortcuts;
pub mod text_field;
pub(crate) mod toast;
pub(crate) mod tray;
pub(crate) mod updates;
pub(crate) mod toolbar_i18n;
pub mod window_chrome;
pub mod workspace;
pub mod workspace_surface;
pub(crate) mod webdav_picker;

pub(crate) const ISSUE_URL: &str = "https://github.com/nomo-md/nomo/issues/new/choose";

pub(crate) fn community_url(locale: toolbar_i18n::ToolbarLocale) -> &'static str {
    if locale.is_chinese() {
        "https://nomo-md.pages.dev/community/"
    } else {
        "https://nomo-md.pages.dev/en/community/"
    }
}

/// GPUI 的静态 KeyBinding::new 不再解析 secondary，须根据实际平台加载。
pub(crate) fn key_binding<A: gpui::Action>(
    keys: &str,
    action: A,
    context: Option<&str>,
    cx: &gpui::App,
) -> gpui::KeyBinding {
    let context = context.map(|value| {
        gpui::KeyBindingContextPredicate::parse(value).expect("内置快捷键上下文").into()
    });
    gpui::KeyBinding::load(keys, Box::new(action), context, false, None, cx)
        .expect("内置平台快捷键")
}

/// 设置提交时完整替换应用拥有的键表，旧自定义组合立即失效。
pub(crate) fn reload_key_bindings(cx: &mut gpui::App) {
    cx.clear_key_bindings();
    crate::nomo_mark::view::bind_keys(cx);
    text_field::bind_keys(cx);
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([key_binding("alt-f4", workspace::CloseWorkspace, Some("Workspace"), cx)]);
    shortcuts::bind_keys(cx);
}
