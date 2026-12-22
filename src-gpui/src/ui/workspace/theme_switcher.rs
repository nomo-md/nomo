//! 右下角配色切换：按亮色 / 暗色列出内置与自定义主题，点击立即生效并记住。
//! 面板只在展开时构建，不常驻任何主题副本。
use super::*;
use crate::settings::ThemeMode;
use crate::theme::catalog::{ColorTheme, ThemeCatalog};
use crate::ui::popup::{PopupAnchor, status_popup};
use gpui::WindowAppearance;
use std::sync::Arc;

impl Workspace {
    fn toggle_theme_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let close = self.status_ui.themes_open;
        self.close_status(cx);
        self.status_ui.themes_open = !close;
        window.focus(if close { &self.status_ui.themes_trigger } else { &self.status_ui.themes_focus }, cx);
        cx.notify();
    }

    fn choose_theme(&mut self, theme: &ColorTheme, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        let settings = cx.global::<Settings>();
        let current = cx.global::<ThemeCatalog>().selected(settings);
        // 同名配色（如共用的 Latte）保留当前主题族，切回另一明暗时仍是原来那套。
        let keep_family = current.supports(dark) && theme.variant(dark).name.is_some()
            && current.variant(dark).name == theme.variant(dark).name;
        let system_dark = matches!(window.appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark);
        // 所选明暗与系统一致时继续跟随系统。
        let keep_mode = settings.theme_mode == ThemeMode::System && dark == system_dark;
        if !keep_family { Settings::set(cx, "colorThemeId", serde_json::json!(theme.id)); }
        if !keep_mode { Settings::set(cx, "themeMode", serde_json::json!(if dark { "dark" } else { "light" })); }
        cx.notify();
    }

    pub(super) fn theme_switcher(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let locale = ToolbarLocale::current(cx);
        let title = locale.app_text("theme.switch");
        let open = self.status_ui.themes_open;
        let anchor = self.status_ui.themes_anchor.clone();
        let trigger = small_icon_button("status-theme", IconName::Palette, open, theme)
            .size(px(28.0)).rounded(px(8.0)).border_1().border_color(theme.border.opacity(0.82))
            .when(!open, |button| button.bg(motion::color(theme.surface, theme.rail_bg, 0.06)))
            .shadow(vec![super::shadow(theme, 0.0, false)])
            .role(gpui::Role::Button).aria_label(title).aria_expanded(open)
            .track_focus(&self.status_ui.themes_trigger).tab_index(0)
            .focus_visible(|style| style.border_color(theme.accent))
            .tooltip(tooltip(title))
            .child(gpui::canvas(move |bounds, _, _| anchor.set(Some(bounds)), |_, _, _, _| {})
                .absolute().top_0().left_0().size_full())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|workspace, _, window, cx| {
                workspace.toggle_theme_switcher(window, cx);
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(|workspace, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    if !event.is_held { workspace.toggle_theme_switcher(window, cx); }
                    cx.stop_propagation();
                }
            }));
        let panel = open.then(|| self.theme_panel(theme, cx));
        div().relative().flex_none().child(trigger).children(panel).into_any_element()
    }

    fn theme_panel(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let locale = ToolbarLocale::current(cx);
        let catalog = cx.global::<ThemeCatalog>();
        let selected = catalog.selected(cx.global::<Settings>());
        let current_dark = cx.global::<Theme>().dark;
        let themes = catalog.themes.clone();
        let selected_name = selected.variant(current_dark).name.clone();
        let selected_id = selected.id.clone();
        let columns = [(false, "theme.group.light"), (true, "theme.group.dark")].map(|(dark, heading)| {
            // 多个主题族共用的配色只列一次。
            let mut seen = std::collections::HashSet::new();
            let entries: Vec<Arc<ColorTheme>> = themes.iter().filter(|entry| entry.supports(dark))
                .filter(|entry| entry.variant(dark).name.as_ref().is_none_or(|name| seen.insert(name.clone())))
                .cloned().collect();
            let rows = entries.into_iter().enumerate().map(|(index, entry)| {
                let variant = entry.variant(dark);
                let active = dark == current_dark && match &variant.name {
                    Some(name) => selected_name.as_ref() == Some(name),
                    None => entry.id == selected_id,
                };
                let label = variant.name.clone().unwrap_or_else(|| entry.name(locale.code()).to_string());
                let (paper, ink) = (variant.color("documentBackground"), variant.color("accent"));
                let hover = theme.hover;
                let choice = entry.clone();
                let key_choice = entry.clone();
                div().id((if dark { "theme-dark" } else { "theme-light" }, index))
                    .h(px(28.0)).flex_none().px(px(7.0)).flex().items_center().gap(px(8.0)).rounded(px(5.0))
                    .border_1().border_color(gpui::transparent_black()).cursor_pointer()
                    .when(active, |row| row.bg(theme.sidebar_active))
                    .hover(move |style| style.bg(hover))
                    .role(gpui::Role::Button).aria_label(label.clone()).aria_selected(active)
                    .tab_index(0).focus_visible(|style| style.border_color(theme.accent))
                    .child(div().size(px(14.0)).flex_none().rounded_full().bg(paper).border_1().border_color(theme.border)
                        .flex().items_center().justify_center()
                        .child(div().size(px(6.0)).rounded_full().bg(ink)))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .when(active, |row| row.child(icon(IconName::Check, 12.0, theme.accent_strong)))
                    .on_click(cx.listener(move |workspace, _, window, cx| {
                        workspace.choose_theme(&choice, dark, window, cx);
                        cx.stop_propagation();
                    }))
                    .on_key_down(cx.listener(move |workspace, event: &KeyDownEvent, window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            workspace.choose_theme(&key_choice, dark, window, cx);
                            cx.stop_propagation();
                        }
                    }))
            }).collect::<Vec<_>>();
            div().flex_1().min_w_0().flex().flex_col().gap(px(1.0))
                .child(div().h(px(24.0)).px(px(8.0)).flex().items_center().text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM).text_color(theme.muted).child(locale.app_text(heading)))
                .children(rows)
        });
        let panel = div().id("theme-switcher-panel").track_focus(&self.status_ui.themes_focus)
            .role(gpui::Role::Dialog).aria_label(locale.app_text("theme.switch"))
            .w(px(380.0)).p(px(6.0)).flex().items_start().gap(px(6.0))
            .rounded(px(8.0)).border_1().border_color(theme.border.opacity(0.82))
            .bg(motion::color(theme.surface, theme.rail_bg, 0.03))
            .shadow(vec![super::shadow(theme, 0.0, true)]).text_color(theme.fg).text_size(px(13.0)).occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|workspace, event: &gpui::MouseDownEvent, _, cx| {
                // 点在触发按钮上交给按钮自己开合。
                if !workspace.status_ui.themes_anchor.get().is_some_and(|bounds| bounds.contains(&event.position)) {
                    workspace.status_ui.themes_open = false;
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|workspace, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    workspace.toggle_theme_switcher(window, cx);
                    cx.stop_propagation();
                }
            }))
            .children(columns);
        status_popup("theme-switcher", PopupAnchor::Parent, panel, self.explorer.reduce_motion).into_any_element()
    }
}
