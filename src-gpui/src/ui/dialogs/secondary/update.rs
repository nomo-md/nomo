//! 更新状态和操作始终可见，按需展开发行说明。
use super::*;

// 次要操作靠左，保留业务下标，避免把 Linux 的第三个操作误当作跳过版本。
fn update_action_order(dialog: &SecondaryDialog) -> impl Iterator<Item = usize> + '_ {
    let left = dialog.actions.iter().position(|action| matches!(action.tone, Tone::Quiet));
    left.into_iter().chain((0..dialog.actions.len()).filter(move |&index| Some(index) != left))
}

impl Confirmation {
    // 关闭、展开和链接排在真实响应下标之后，只有展开时链接才可聚焦。
    pub(in crate::ui::dialogs) fn update_controls(&self) -> Vec<usize> {
        let DialogKind::Secondary(dialog) = &self.kind else { return Vec::new(); };
        let close = self.actions.len();
        let mut order = vec![close];
        if !self.release_notes.is_empty() {
            order.push(close + 1);
            if self.release_expanded {
                let links: usize = self.release_notes.iter().map(NoteBlock::link_count).sum();
                order.extend(close + 2..close + 2 + links);
            }
        }
        order.extend(update_action_order(dialog));
        order
    }

    pub(in crate::ui::dialogs) fn activate_update_control(
        &mut self, index: usize, window: &mut Window, cx: &mut Context<Self>,
    ) -> bool {
        let Some(extra) = index.checked_sub(self.actions.len()) else { return false; };
        if self.closing.is_some() { return true; }
        match extra {
            0 => {
                if let Some(cancel) = self.cancel_index() { self.respond(cancel, cx); }
            }
            1 if !self.release_notes.is_empty() => {
                self.release_expanded = !self.release_expanded;
                self.keyboard_choice = Some(index);
                cx.notify();
                window.refresh();
            }
            2.. if self.release_expanded => {
                let mut links = self.release_notes.iter()
                    .flat_map(|block| block.spans.iter().filter_map(|span| span.4.as_deref()));
                if let Some(url) = links.nth(extra - 2) { cx.open_url(url); }
            }
            _ => {}
        }
        true
    }

    fn focused_release_link(&self) -> Option<usize> {
        self.keyboard_choice.filter(|&index| self.release_expanded && self.focus_visible(index))
            .and_then(|index| index.checked_sub(self.actions.len() + 2))
    }

    pub(in crate::ui::dialogs) fn reveal_update_focus(&self) {
        let Some(mut link) = self.focused_release_link() else { return; };
        for (index, block) in self.release_notes.iter().enumerate() {
            let count = block.link_count();
            if link < count {
                self.release_scroll.scroll_to_item(index);
                return;
            }
            link -= count;
        }
    }

    fn expanded_notes(&self, theme: &Theme, height: gpui::Pixels) -> gpui::Stateful<gpui::Div> {
        let focused = self.focused_release_link();
        let mut offset = 0;
        let blocks = self.release_notes.iter().enumerate().map(|(index, block)| {
            let count = block.link_count();
            let within = focused.and_then(|link| link.checked_sub(offset)).filter(|&link| link < count);
            offset += count;
            block.render(index, theme, within)
        });
        div().id("release-notes-scroll").min_h_0().max_h((height - dialog_px(255.)).clamp(dialog_px(75.), dialog_px(390.)))
            .overflow_y_scroll().track_scroll(&self.release_scroll)
            .mt(dialog_px(6.)).pt(dialog_px(8.)).border_t_1().border_color(theme.border)
            .children(blocks)
    }

    pub(super) fn update_panel(
        &self, dialog: &SecondaryDialog, theme: &Theme, viewport: gpui::Size<gpui::Pixels>, cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let locale = ToolbarLocale::current(cx);
        let expanded = self.release_expanded && !self.release_notes.is_empty();
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        let (summary, progress, detail) = {
            use crate::ui::updates::PanelPhase;
            match self.update_phase {
                None => (!expanded, None, true),
                Some(PanelPhase::Available) => (!expanded, None, expanded || cfg!(target_os = "linux")),
                Some(PanelPhase::Downloading(percent)) => (false, Some(percent), matches!(percent, 0 | 100)),
                _ => (false, None, true),
            }
        };
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        let (summary, progress, detail) = (!expanded, None::<u8>, true);
        let header = div().flex_none().flex().items_center().gap(dialog_px(8.))
            .child(compact::heading(dialog.title.render(locale), theme).flex_1())
            .when_some(progress.filter(|p| (1..100).contains(p)), |el, percent| {
                el.child(div().flex_none().text_size(dialog_px(12.)).text_color(theme.muted).child(format!("{percent}%")))
            })
            .child(self.close_button(theme, cx));
        let mut panel = compact::panel(theme, if expanded { 536. } else { 344. }).id("confirmation-panel")
            .overflow_y_scroll().on_click(|_, _, cx| cx.stop_propagation()).child(header);
        if let Some(percent) = progress {
            panel = panel.child(div().id("update-download-progress").flex_none().mt(dialog_px(12.))
                .h(dialog_px(4.)).w_full().rounded_full().overflow_hidden().bg(theme.hover)
                .child(div().h_full().w(relative(f32::from(percent) / 100.)).rounded_full().bg(theme.accent_fill)));
        }
        if summary {
            panel = panel.child(compact::body(dialog.message.render(locale), theme).mt(dialog_px(4.)));
        }
        if detail && let Some(hint) = &dialog.detail {
            panel = panel.child(compact::body(hint.render(locale), theme).mt(dialog_px(4.)));
        }
        if !self.release_notes.is_empty() {
            let key = if expanded { "compact.update.hide" } else { "compact.update.show" };
            let toggle = self.actions.len() + 1;
            let button = compact::action("update-notes-toggle", locale.app_text(key), Role::Normal, theme)
                .text_size(dialog_px(12.)).px(dialog_px(5.)).ml(dialog_px(-5.))
                .child(icon(if expanded { IconName::ChevronUp } else { IconName::ChevronDown }, scaled(14.), theme.muted))
                .when(self.focus_visible(toggle), |el| el.child(focus_ring(theme)))
                .on_click(cx.listener(move |dialog, _, window, cx| {
                    dialog.activate_update_control(toggle, window, cx);
                    cx.stop_propagation();
                }));
            panel = panel.child(div().flex_none().flex().items_center().mt(dialog_px(4.)).child(button));
        }
        if expanded { panel = panel.child(self.expanded_notes(theme, viewport.height)); }
        let mut footer = compact::footer();
        for index in update_action_order(dialog) {
            let action = self.secondary_action(dialog, index, theme, cx);
            footer = if matches!(dialog.actions[index].tone, Tone::Quiet) {
                footer.child(action.text_size(dialog_px(12.))).child(div().flex_1())
            } else {
                footer.child(action)
            };
        }
        panel.child(footer)
    }
}

#[cfg(all(test, any(windows, target_os = "macos")))]
#[test]
fn update_panel_tab_order_exposes_only_expanded_https_links() {
    gpui::TestAppContext::single().update(|cx| {
        let dialog = SecondaryDialog {
            kind: SecondaryKind::Update,
            title: UiMessage::raw("Nomo"),
            message: UiMessage::raw("Summary"),
            detail: None,
            notes: Some("[Item](https://example.org) [Unsafe](file:///tmp/test)\n\n[More](https://example.com)".into()),
            actions: vec![
                SecondaryAction::new("Later", IconName::Close, Tone::Normal),
                SecondaryAction::new("Download", IconName::Download, Tone::Primary),
                SecondaryAction::new("Skip", IconName::Close, Tone::Quiet),
            ],
            cancel: 0,
            remember: None,
            leading: Vec::new(),
        };
        let actions = [PromptButton::cancel("Later"), PromptButton::new("Download"), PromptButton::new("Skip")];
        let panel = cx.new(|cx| Confirmation::new(DialogKind::Secondary(dialog), PromptLevel::Info, "Nomo", None, &actions, cx));
        panel.update(cx, |panel, _| {
            assert_eq!(panel.keyboard_choice, Some(3));
            assert_eq!(panel.controls(), [3, 4, 2, 0, 1]);
            panel.release_expanded = true;
            assert_eq!(panel.controls(), [3, 4, 5, 6, 2, 0, 1]);
        });
    });
}
