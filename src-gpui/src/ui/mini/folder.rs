use super::*;

impl MiniBar {
    pub(super) fn folder_button(&self, theme: &Theme, window: &Window, cx: &Context<Self>) -> impl IntoElement + use<> {
        let open = self.title.files_open;
        let button = div().id("mini-files").relative().flex_none().size(px(26.0))
            .rounded(px(5.0)).flex().items_center().justify_center().occlude().cursor_pointer()
            .track_focus(&self.buttons[3]).tab_index(0)
            .when(self.buttons[3].is_focused(window), |el| el.border_1().border_color(theme.accent))
            .when(open, |el| el.bg(theme.accent.opacity(0.10)))
            .when(!open, |el| {
                let label = crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_text("mini.files");
                let keys = crate::ui::shortcuts::current("toggle-focus", cx);
                el.hover(|s| s.bg(theme.hover)).tooltip(tooltip(format!("{label}  {keys}")))
            })
            .child(icon(IconName::FolderOpen, 14.0, theme.accent));
        self.menu_button(button, MiniEvent::Files, open, cx)
    }
}
