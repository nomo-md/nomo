//! 原生确认框；只持有提示文字，通过 GPUI PromptHandle 返回选择并恢复焦点。
use super::{components::{ButtonKind, IconName, button, icon, tooltip}, motion, popup::reduced_motion, toolbar_i18n::{ToolbarLocale, UiMessage}};
use crate::{settings::Settings, theme::Theme};
use gpui::{
    App, AppContext, Context, EventEmitter, FocusHandle, Focusable, Global,
    IntoElement, KeyDownEvent, MouseButton, PromptButton, PromptLevel, PromptResponse, Render,
    SharedString, Task, Window, div, prelude::*, px, relative,
};
use std::{future::Future, path::Path, time::{Duration, Instant}};
pub(crate) mod compact;
mod secondary;
use compact::{Role, dialog_px, scaled};
// 真实响应沿用原下标。仅在弹窗内部使用的控件不传给 PromptHandle。
const MORE: usize = usize::MAX;
const BACK: usize = usize::MAX - 1;
const REMEMBER_CONTROL: usize = usize::MAX - 2;
pub(crate) use secondary::{ExternalKind, SecondaryDialog, SecondaryKind, SecondaryAction, Tone, choose};

#[derive(Clone, Copy)]
pub(crate) enum SaveChoice { Save, Discard, Cancel }

#[derive(Clone, Copy)]
pub(crate) enum DeleteChoice { Delete, SaveCopies, Cancel }

type LayoutPreview = Box<dyn Fn(&bool, &mut Window, &mut App)>;

enum DialogKind {
    InterfaceLayout(LayoutPreview),
    Unsaved(UiMessage),
    Delete { path: SharedString, directory: bool, dirty: Vec<String> },
    Message { keys: Vec<char>, destructive: bool },
    Secondary(SecondaryDialog),
}

impl DialogKind {
    fn mnemonic(&self, index: usize) -> Option<char> {
        match self {
            Self::InterfaceLayout(_) => None,
            Self::Unsaved(_) => ['s', 'd', 'c'].get(index).copied(),
            Self::Delete { dirty, .. } if dirty.is_empty() => ['d', 'c'].get(index).copied(),
            Self::Delete { .. } => ['d', 's', 'c'].get(index).copied(),
            Self::Message { keys, .. } => keys.get(index).copied(),
            Self::Secondary(dialog) => dialog.actions.get(index)?.mnemonic,
        }
    }
}

pub(super) fn mnemonic_key(event: &KeyDownEvent) -> Option<char> {
    let modifiers = event.keystroke.modifiers;
    if event.is_held || modifiers.control || modifiers.platform || modifiers.function || modifiers.shift {
        return None;
    }
    let [key] = event.keystroke.key.as_bytes() else { return None; };
    key.is_ascii_alphabetic().then_some(char::from(key.to_ascii_lowercase()))
}

pub(super) fn mnemonic_label(label: impl Into<SharedString>, mnemonic: Option<char>) -> SharedString {
    let label = label.into();
    match mnemonic {
        Some(key) => format!("{label} ({})", key.to_ascii_uppercase()).into(),
        None => label,
    }
}

#[derive(Default)]
struct NextPrompt(Option<DialogKind>);
impl Global for NextPrompt {}

pub(crate) fn init(cx: &mut App) {
    cx.set_global(NextPrompt::default());
    cx.set_prompt_builder(|level, title, message, actions, handle, window, cx| {
        // 元数据只在同步构造提示框时存在，不按文案或按钮数量猜测业务类型。
        let kind = cx.global_mut::<NextPrompt>().0.take().unwrap_or_else(|| DialogKind::Message { keys: Vec::new(), destructive: false });
        let view = cx.new(|cx| Confirmation::new(kind, level, title, message, actions, cx));
        handle.with_view(view, window, cx)
    });
}

pub(super) fn choose_interface_layout(preview: LayoutPreview, window: &mut Window, cx: &mut App)
    -> impl Future<Output = Option<bool>> + use<>
{
    let response = if window.has_active_prompt() { None } else {
        let locale = ToolbarLocale::current(cx);
        let mut buttons = super::settings_schema::INTERFACE_LAYOUTS.map(|(_, key)| PromptButton::new(locale.app_text(key))).to_vec();
        // Esc 独立于两种选择，取消时不写入任何界面偏好。
        buttons.push(PromptButton::cancel(locale.text("cancel")));
        cx.global_mut::<NextPrompt>().0 = Some(DialogKind::InterfaceLayout(preview));
        Some(window.prompt(PromptLevel::Info, locale.app_text("interfaceLayout.title"), None, &buttons, cx))
    };
    async move {
        let index = response?.await.ok()?;
        super::settings_schema::INTERFACE_LAYOUTS.get(index).map(|&(compact, _)| compact)
    }
}

pub(super) fn message<const N: usize>(
    title: &str,
    detail: &str,
    actions: [(PromptButton, char); N],
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = Option<usize>> + use<N> {
    let response = if window.has_active_prompt() {
        None
    } else {
        let (buttons, keys): (Vec<_>, Vec<_>) = actions.into_iter().unzip();
        cx.global_mut::<NextPrompt>().0 = Some(DialogKind::Message { keys, destructive: true });
        Some(window.prompt(PromptLevel::Warning, title, Some(detail), &buttons, cx))
    };
    async move { response?.await.ok() }
}

fn unsaved_title(document: &UiMessage, locale: ToolbarLocale) -> String {
    locale.app_format("compact.saveTitle", &[("name", &document.render(locale))])
}

pub(crate) fn confirm_save(title: UiMessage, window: &mut Window, cx: &mut App)
    -> impl Future<Output = SaveChoice> + use<>
{
    let response = if window.has_active_prompt() { None } else {
        let locale = ToolbarLocale::current(cx);
        let rendered_title = unsaved_title(&title, locale);
        cx.global_mut::<NextPrompt>().0 = Some(DialogKind::Unsaved(title));
        Some(window.prompt(PromptLevel::Warning, &rendered_title, None, &[
            PromptButton::ok(locale.text("dialog_save")),
            PromptButton::new(locale.app_text("compact.noSave")),
            PromptButton::cancel(locale.text("cancel")),
        ], cx))
    };
    async move {
        match response { Some(response) => match response.await {
            Ok(0) => SaveChoice::Save, Ok(1) => SaveChoice::Discard, _ => SaveChoice::Cancel,
        }, None => SaveChoice::Cancel }
    }
}

pub(crate) fn confirm_document_close(title: UiMessage, failed: bool, window: &mut Window, cx: &mut App)
    -> impl Future<Output = SaveChoice> + use<>
{
    let normal = (!failed).then(|| confirm_save(title.clone(), window, cx));
    let response = failed.then(|| {
        let locale = ToolbarLocale::current(cx);
        message(&locale.app_format("compact.failedTitle", &[("name", &title.render(locale))]), locale.app_text("compact.failedBody"), [
            (PromptButton::cancel(locale.app_text("compact.continueEditing")), 'c'),
            (PromptButton::new(locale.app_text("compact.dropClose")), 'd'),
        ], window, cx)
    });
    async move {
        if let Some(normal) = normal { return normal.await; }
        match response {
            Some(response) => match response.await { Some(1) => SaveChoice::Discard, _ => SaveChoice::Cancel },
            None => SaveChoice::Cancel,
        }
    }
}

pub(crate) fn confirm_delete(path: &Path, directory: bool, dirty: Vec<String>, window: &mut Window, cx: &mut App)
    -> impl Future<Output = DeleteChoice> + use<>
{
    let has_dirty = !dirty.is_empty();
    let response = if window.has_active_prompt() { None } else {
        let locale = ToolbarLocale::current(cx);
        let message = delete_message(directory, has_dirty, locale);
        let mut actions = vec![PromptButton::ok(if has_dirty {
            locale.text("dialog_delete_discard")
        } else { locale.app_text("compact.deleteNow") })];
        if has_dirty { actions.push(PromptButton::new(locale.app_text("compact.saveDelete"))); }
        actions.push(PromptButton::cancel(locale.text("cancel")));
        cx.global_mut::<NextPrompt>().0 = Some(DialogKind::Delete {
            path: path.display().to_string().into(), directory, dirty,
        });
        Some(window.prompt(PromptLevel::Warning, locale.text("dialog_delete_title"), Some(message), &actions, cx))
    };
    async move {
        match response {
            Some(response) => match response.await {
                Ok(0) => DeleteChoice::Delete,
                Ok(1) if has_dirty => DeleteChoice::SaveCopies,
                _ => DeleteChoice::Cancel,
            },
            None => DeleteChoice::Cancel,
        }
    }
}

fn delete_message(directory: bool, dirty: bool, locale: ToolbarLocale) -> &'static str {
    locale.app_text(if directory { "compact.deleteTree" } else if dirty { "compact.deleteDirty" } else { "compact.deleteBody" })
}

struct Confirmation {
    kind: DialogKind,
    level: PromptLevel,
    title: SharedString,
    message: Option<SharedString>,
    actions: Vec<PromptButton>,
    focus: FocusHandle,
    keyboard_choice: Option<usize>,
    show_focus: bool,
    expanded: bool,
    confirming: Option<usize>,
    release_expanded: bool,
    list_scroll: gpui::ScrollHandle,
    opened: Instant,
    closing: Option<Instant>,
    completion: Option<Task<()>>,
    remember: bool,
    release_notes: Vec<secondary::NoteBlock>,
    release_scroll: gpui::ScrollHandle,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    update_phase: Option<super::updates::PanelPhase>,
}

impl Confirmation {
    fn new(kind: DialogKind, level: PromptLevel, title: &str, message: Option<&str>, actions: &[PromptButton], cx: &mut Context<Self>) -> Self {
        let release_notes=match &kind {DialogKind::Secondary(dialog)=>dialog.notes.as_deref().map(secondary::parse_notes).unwrap_or_default(),_=>Vec::new()};
        let keyboard_choice = Some(match &kind {
            DialogKind::Secondary(dialog) => dialog.default_control(),
            DialogKind::InterfaceLayout(_) => usize::from(cx.global::<Settings>().compact_mode),
            DialogKind::Delete { .. } => actions.iter().position(PromptButton::is_cancel).unwrap_or(0),
            _ => 0,
        });
        Self { kind, level, title: title.to_owned().into(), message: message.map(|text| text.to_owned().into()),
            actions: actions.to_vec(), focus: cx.focus_handle(), keyboard_choice,
            show_focus: false, expanded: false, confirming: None,
            release_expanded: false, list_scroll: gpui::ScrollHandle::new(),
            opened: Instant::now(), closing: None, completion: None, remember: false, release_notes, release_scroll: gpui::ScrollHandle::new(),
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            update_phase: None }
    }

    fn cancel_index(&self) -> Option<usize> {
        if let DialogKind::Secondary(dialog)=&self.kind {return Some(dialog.cancel);}
        self.actions.iter().position(PromptButton::is_cancel).or_else(|| self.actions.len().checked_sub(1))
    }

    fn respond(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.closing.is_some() || (index >= self.actions.len() && self.cancel_index()!=Some(index)) { return; }
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        if self.update_phase.is_some() { super::updates::panel_closing(cx); }
        self.closing = Some(Instant::now());
        let index = index | if self.remember { secondary::REMEMBER } else { 0 };
        let duration = Duration::from_millis(if reduced_motion(cx) { 90 } else { 120 });
        self.completion = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update(cx, |_, cx| cx.emit(PromptResponse(index)));
        }));
        cx.notify();
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing.is_some() || index >= self.actions.len() { return; }
        if let DialogKind::Secondary(dialog) = &self.kind
            && dialog.consequence(index).is_some() && self.confirming != Some(index)
        {
            self.confirming = Some(index);
            self.keyboard_choice = Some(BACK);
            window.refresh();
            cx.notify();
            return;
        }
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        if let Some(phase) = self.update_phase {
            if super::updates::panel_action(phase, index, window, cx) {
                cx.notify();
                window.refresh();
                return;
            }
        }
        self.respond(index, cx);
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    fn refresh_update_panel(&mut self, cx: &App) {
        let DialogKind::Secondary(dialog) = &mut self.kind else { return; };
        if dialog.kind != SecondaryKind::UpdateFlow || self.closing.is_some() { return; }
        let phase = super::updates::panel_phase(cx);
        let (title, detail, actions) = super::updates::panel_controls(phase, cx);
        if self.update_phase.is_none_or(|previous| !previous.same_controls(phase)) || actions.len() != self.actions.len() {
            let locale = ToolbarLocale::current(cx);
            self.actions = actions.iter().enumerate().map(|(index, action)| {
                if index == dialog.cancel { PromptButton::cancel(action.label.render(locale)) }
                else { PromptButton::new(action.label.render(locale)) }
            }).collect();
            self.show_focus = false;
            self.keyboard_choice = Some(actions.len());
        }
        dialog.title = title;
        dialog.detail = detail;
        dialog.actions = actions;
        self.update_phase = Some(phase);
    }

    fn has_details(&self) -> bool {
        matches!(&self.kind, DialogKind::Delete { dirty, directory, .. } if !dirty.is_empty() && (*directory || dirty.len() > 1))
    }

    fn controls(&self) -> Vec<usize> {
        if let Some(index) = self.confirming { return vec![BACK, index]; }
        match &self.kind {
            DialogKind::Unsaved(_) => vec![1, 2, 0],
            DialogKind::Delete { .. } => {
                let mut order = Vec::new();
                if self.has_details() { order.push(MORE); }
                order.extend((0..self.actions.len()).rev());
                order
            }
            DialogKind::Secondary(dialog) => self.secondary_controls(dialog),
            DialogKind::InterfaceLayout(_) => (0..super::settings_schema::INTERFACE_LAYOUTS.len()).collect(),
            DialogKind::Message { .. } => (0..self.actions.len()).collect(),
        }
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirming.is_some() {
            self.activate(BACK, window, cx);
        } else if self.expanded {
            self.activate(MORE, window, cx);
        } else if let Some(index) = self.cancel_index() {
            self.respond(index, cx);
        }
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing.is_some() { return; }
        match index {
            BACK => {
                // 助记键也能直接进入确认页，返回时原操作可能仍折叠在菜单中。
                let previous = self.confirming.take();
                self.keyboard_choice = previous.map(|index| {
                    if self.controls().contains(&index) { index } else { MORE }
                });
            }
            MORE => {
                self.expanded = !self.expanded;
                self.keyboard_choice = Some(MORE);
            }
            _ => {
                if !self.activate_secondary_control(index, window, cx) {
                    self.select(index, window, cx);
                }
                return;
            }
        }
        window.refresh();
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !event.is_held && self.closing.is_none() {
            match event.keystroke.key.as_str() {
                "escape" => self.dismiss(window, cx),
                "enter" | "space" => {
                    if let Some(index) = self.keyboard_choice {
                        self.activate(index, window, cx);
                    }
                }
                "tab" | "left" | "right" | "up" | "down" => {
                    let order = self.controls();
                    if !order.is_empty() {
                        let backwards = event.keystroke.modifiers.shift || matches!(event.keystroke.key.as_str(), "left" | "up");
                        let current = self.keyboard_choice.and_then(|choice| order.iter().position(|&index| index == choice));
                        let next = match current {
                            Some(current) if backwards => (current + order.len() - 1) % order.len(),
                            Some(current) => (current + 1) % order.len(),
                            None if backwards => order.len() - 1,
                            None => 0,
                        };
                        self.show_focus = true;
                        self.highlight(order[next], window, cx);
                        self.reveal_secondary_focus();
                        cx.notify();
                        // PromptHandle 中的独立提示视图需同时使窗口失效，空闲时 Tab 也要立即显示焦点。
                        window.refresh();
                    }
                }
                _ => {
                    if self.confirming.is_none() && let Some(key) = mnemonic_key(event)
                        && let Some(index) = (0..self.actions.len()).find(|&index| self.kind.mnemonic(index) == Some(key))
                    {
                        self.select(index, window, cx);
                    }
                }
            }
        }
        // 提示框独占键盘，快捷键和普通字符都不能继续送往背后的编辑器。
        window.prevent_default();
        cx.stop_propagation();
    }

    fn highlight(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.keyboard_choice == Some(index) { return; }
        self.keyboard_choice = Some(index);
        if let DialogKind::InterfaceLayout(preview) = &self.kind {
            preview(&super::settings_schema::INTERFACE_LAYOUTS[index].0, window, cx);
        }
    }

    fn interface_panel(&self, theme: &Theme, available: f32, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let locale = ToolbarLocale::current(cx);
        let width = (available - 54.0).clamp(0.0, super::interface_layout::WIDTH);
        // 鼠标和方向键共用预览，只有确认才结束弹窗。
        let select = cx.listener(|dialog, compact: &bool, window, cx| {
            if dialog.closing.is_some() { return; }
            dialog.highlight(usize::from(*compact), window, cx);
            window.refresh();
            cx.notify();
        });
        let start = button("interface-layout-start", locale.app_text("interfaceLayout.start"), None, ButtonKind::Primary, theme)
            .flex_none().min_w(px(96.)).h(px(34.)).justify_center()
            .on_click(cx.listener(|dialog, _, window, cx| {
                cx.stop_propagation();
                if let Some(index) = dialog.keyboard_choice { dialog.select(index, window, cx); }
            }));
        div().id("interface-layout-panel").w(px(width + 54.0)).flex().flex_col().items_center()
            .px(px(26.0)).pt(px(25.0)).pb(px(20.0)).gap(px(20.0))
            .bg(theme.surface).rounded(px(16.0)).border_1().border_color(theme.border)
            .shadow(vec![theme.floating_shadow.clone()]).overflow_y_scroll()
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(div().flex_none().text_size(px(20.0)).line_height(px(28.0))
                .text_color(theme.heading).font_weight(gpui::FontWeight::SEMIBOLD).child(self.title.clone()))
            .child(super::interface_layout::choices(self.keyboard_choice == Some(1), width, theme, cx,
                move |compact, window, cx| select(&compact, window, cx)))
            .child(div().flex_none().flex().w_full().items_center().justify_between().gap(px(12.0))
                .child(div().min_w_0().text_size(px(12.0)).line_height(px(19.0)).text_color(theme.muted)
                    .child(locale.app_text("interfaceLayout.hint")))
                .child(start))
    }

    fn basic_panel(&self, theme: &Theme, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let locale = ToolbarLocale::current(cx);
        let mut panel = compact::panel(theme, 344.).id("confirmation-panel")
            .overflow_y_scroll().on_click(|_, _, cx| cx.stop_propagation());
        let mut footer = compact::footer();
        match &self.kind {
            DialogKind::Unsaved(document) => {
                panel = panel.child(compact::heading(unsaved_title(document, locale), theme).flex_none());
                footer = footer.child(self.basic_action(1, Role::Normal, theme, cx))
                    .child(div().flex_1())
                    .child(self.basic_action(2, Role::Normal, theme, cx))
                    .child(self.basic_action(0, Role::Primary, theme, cx));
            }
            DialogKind::Delete { path, directory, dirty } => {
                let name = Path::new(path.as_ref()).file_name().unwrap_or_default().to_string_lossy();
                let title = locale.app_format(if *directory { "compact.deleteFolder" } else { "compact.deleteTitle" }, &[("name", &name)]);
                panel = panel.child(compact::heading(title, theme).flex_none().id("delete-title").tooltip(tooltip(path.clone())))
                    .child(compact::body(delete_message(*directory, !dirty.is_empty(), locale), theme).mt(dialog_px(4.)));
                if self.has_details() {
                    let count = dirty.len().to_string();
                    panel = panel.child(div().flex_none().flex().mt(dialog_px(4.)).ml(dialog_px(-7.))
                        .child(self.more_button(locale.app_format("compact.dirtyCount", &[("count", &count)]), theme, cx)));
                    if self.expanded {
                        // 只展开受影响文档的前几项，避免大目录撑满对话框。
                        const VISIBLE: usize = 6;
                        let mut list = div().flex_none().flex().flex_col().text_color(theme.muted).text_size(dialog_px(12.));
                        for (index, entry) in dirty.iter().take(VISIBLE).enumerate() {
                            list = list.child(div().id(("dirty-name", index)).truncate()
                                .tooltip(tooltip(entry.clone())).child(entry.clone()));
                        }
                        if dirty.len() > VISIBLE {
                            list = list.child(locale.text("dialog_delete_more").replace("{count}", &(dirty.len() - VISIBLE).to_string()));
                        }
                        panel = panel.child(list);
                    }
                }
                footer = footer.child(self.basic_action(self.actions.len() - 1, Role::Normal, theme, cx));
                if !dirty.is_empty() {
                    footer = footer.child(div().flex_1()).child(self.basic_action(1, Role::Normal, theme, cx));
                }
                footer = footer.child(self.basic_action(0, Role::Danger, theme, cx));
            }
            DialogKind::Message { destructive, .. } => {
                panel = panel.child(compact::heading(self.title.clone(), theme).flex_none());
                if let Some(message) = &self.message {
                    panel = panel.child(compact::body(message.clone(), theme).mt(dialog_px(4.)));
                }
                for (index, action) in self.actions.iter().enumerate() {
                    let role = if self.actions.len() == 1 { Role::Primary }
                        else if !action.is_cancel() && (*destructive || matches!(self.level, PromptLevel::Critical)) { Role::Danger }
                        else { Role::Normal };
                    footer = footer.child(self.basic_action(index, role, theme, cx));
                }
            }
            DialogKind::InterfaceLayout(_) | DialogKind::Secondary(_) => unreachable!(),
        }
        panel.child(footer)
    }

    fn basic_action(&self, index: usize, role: Role, theme: &Theme, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        self.action_button(index, self.actions[index].label().clone(), role, theme, cx)
    }

    fn action_button(&self, index: usize, label: SharedString, role: Role, theme: &Theme, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let hint = mnemonic_label(label.clone(), self.kind.mnemonic(index));
        compact::action(("confirmation-action", index), label, role, theme)
            .tooltip(tooltip(hint))
            .when(self.focus_visible(index), |el| el.child(focus_ring(theme)))
            .on_click(cx.listener(move |dialog, event: &gpui::ClickEvent, window, cx| {
                cx.stop_propagation();
                // 二次确认可能出现在刚点过的位置，不能让同一次双击直接通过。
                if dialog.confirming.is_some() && event.click_count() > 1 { return; }
                dialog.select(index, window, cx);
            }))
    }

    fn focus_visible(&self, index: usize) -> bool {
        self.show_focus && self.keyboard_choice == Some(index)
    }

    fn more_button(&self, label: String, theme: &Theme, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        compact::action("dialog-more", label, Role::Normal, theme).text_size(dialog_px(12.))
            .child(icon(if self.expanded { IconName::ChevronUp } else { IconName::ChevronDown }, scaled(14.), theme.muted))
            .when(self.focus_visible(MORE), |el| el.child(focus_ring(theme)))
            .on_click(cx.listener(|dialog, _, window, cx| {
                dialog.activate(MORE, window, cx);
                cx.stop_propagation();
            }))
    }
}

pub(super) fn focus_ring(theme: &Theme) -> gpui::Div {
    div().absolute().inset(px(-1.)).rounded(dialog_px(6.)).border_2().border_color(theme.accent)
}

impl EventEmitter<PromptResponse> for Confirmation {}
impl Focusable for Confirmation {
    fn focus_handle(&self, _: &App) -> FocusHandle { self.focus.clone() }
}

impl Render for Confirmation {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        self.refresh_update_panel(cx);
        if !self.focus.is_focused(window) { window.focus(&self.focus, cx); }
        let theme = Theme::ui(cx);
        let reduced = reduced_motion(cx);
        let viewport = window.viewport_size();
        let inset = window.client_inset().unwrap_or(px(0.0));
        let available_width = (viewport.width - inset * 2.0 - px(32.0)).max(px(0.0));
        let duration = if reduced { 90.0 } else { 160.0 };
        let (panel_alpha, backdrop_alpha, animating) = if let Some(closing) = self.closing {
            let progress = (closing.elapsed().as_secs_f32() * 1000.0 / if reduced { 90.0 } else { 120.0 }).min(1.0);
            let alpha = 1.0 - motion::ease(progress);
            (alpha, alpha, progress < 1.0)
        } else {
            let elapsed = self.opened.elapsed().as_secs_f32() * 1000.0;
            (motion::ease((elapsed / duration).min(1.0)), motion::ease((elapsed / if reduced { 90.0 } else { 120.0 }).min(1.0)), elapsed < duration)
        };
        if animating || Theme::ui_transition_active(cx) { window.request_animation_frame(); }
        let ui_font = cx.global::<Settings>().string("uiFontFamily");
        let ui_font = if ui_font.trim().is_empty() { crate::theme::ui_font_family().to_owned() } else { ui_font };
        let panel = match &self.kind {
            DialogKind::InterfaceLayout(_) => self.interface_panel(&theme, available_width.into(), cx),
            DialogKind::Secondary(dialog) => self.secondary_panel(dialog, &theme, viewport, cx),
            _ => self.basic_panel(&theme, cx),
        }.max_w(available_width)
            .max_h((viewport.height - inset * 2.0 - px(32.0)).max(px(0.0))).opacity(panel_alpha);
        div().id("confirmation-backdrop").key_context("ConfirmationDialog").track_focus(&self.focus)
            .size_full().absolute().top_0().left_0().p(inset + px(16.0)).flex().items_center().justify_center()
            .font_family(ui_font).bg(gpui::black().opacity(0.20 * backdrop_alpha)).occlude()
            .capture_key_down(cx.listener(Self::on_key))
            .capture_action(|_: &super::workspace::Quit, _, cx| cx.stop_propagation())
            .capture_action(|_: &super::workspace::OpenSettings, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|dialog, _, window, cx| {
                if !matches!(dialog.kind, DialogKind::InterfaceLayout(_)) { dialog.dismiss(window, cx); }
                cx.stop_propagation();
            }))
            .child(panel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(stroke: &'static str) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: gpui::Keystroke::parse(stroke).unwrap(),
            is_held: false,
            prefer_character_input: false,
        }
    }

    #[test]
    fn dialog_mnemonic_accepts_plain_letters_and_alt_only() {
        for (plain, alt, letter) in [("s", "alt-s", 's'), ("d", "alt-d", 'd'), ("c", "alt-c", 'c')] {
            assert_eq!(mnemonic_key(&key(plain)), Some(letter));
            let mut event = key(alt);
            assert_eq!(mnemonic_key(&event), Some(letter));
            event.is_held = true;
            assert_eq!(mnemonic_key(&event), None);
        }
        let mut caps_lock = key("d");
        caps_lock.keystroke.key = "D".to_owned();
        assert_eq!(mnemonic_key(&caps_lock), Some('d'));

        for stroke in ["ctrl-s", "ctrl-alt-d", "cmd-c", "shift-d", "enter", "1"] {
            assert_eq!(mnemonic_key(&key(stroke)), None, "{stroke}");
        }
    }

    #[test]
    fn dialog_mnemonic_follows_response_indexes() {
        let save = DialogKind::Unsaved(UiMessage::raw("draft.md"));
        assert_eq!([0, 1, 2].map(|index| save.mnemonic(index)), [Some('s'), Some('d'), Some('c')]);

        let delete = DialogKind::Delete { path: "draft.md".into(), directory: false, dirty: Vec::new() };
        assert_eq!([0, 1, 2].map(|index| delete.mnemonic(index)), [Some('d'), Some('c'), None]);

        let delete_dirty = DialogKind::Delete { path: "draft.md".into(), directory: false, dirty: vec!["draft.md".into()] };
        assert_eq!([0, 1, 2].map(|index| delete_dirty.mnemonic(index)), [Some('d'), Some('s'), Some('c')]);
        assert_eq!(mnemonic_label("放弃修改", save.mnemonic(1)).as_ref(), "放弃修改 (D)");
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn interface_layout_cards_wait_for_confirmation_and_escape_discards_the_preview() {
        struct Host;
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full()
            }
        }
        let mut app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(Theme::light());
            cx.set_global(Settings::default());
            cx.set_global(motion::MotionPreference { reduced: true });
            init(cx);
        });
        let (_, cx) = app.add_window_view(|_, _| Host);
        for (saved, clicks, input, expected) in [
            (false, &[true][..], "start", Some(true)),
            (false, &[true, false], "start", Some(false)),
            (true, &[false, true, false], "start", Some(false)),
            (true, &[false], "escape", None),
            (false, &[true], "escape", None),
            (true, &[false], "enter", Some(false)),
            (false, &[], "right enter", Some(true)),
            (true, &[], "left enter", Some(false)),
            (true, &[], "enter", Some(true)),
            (false, &[], "enter", Some(false)),
        ] {
            let choice = std::rc::Rc::new(std::cell::Cell::new(None));
            let size = cx.update(|window, cx| {
                Settings::set_with(cx, "compactMode", saved.into(), false);
                let response = choose_interface_layout(Box::new(|_, _, _| {}), window, cx);
                let result = choice.clone();
                cx.spawn(async move |_| result.set(Some(response.await))).detach();
                window.viewport_size()
            });
            cx.run_until_parked();
            cx.simulate_click(gpui::point(px(3.), px(3.)), Default::default());
            assert!(cx.update(|window, _| window.has_active_prompt()));
            if clicks.is_empty() && input == "enter" {
                // 检查两张缩略图底部的提示背景，忽略弹窗淡入带来的透明度变化。
                let center = size.width / 2.0;
                let visible_hints = |window: &mut Window, cx: &mut App| {
                    let hint_bg = Theme::ui(cx).heading;
                    let quads = window.painted_quads();
                    [-133., 133.].map(|dx| {
                        let at = gpui::point(center + px(dx), size.height / 2.0 + px(32.)).scale(window.scale_factor());
                        quads.iter().any(|q| q.bounds.contains(&at) && q.content_mask.bounds.contains(&at)
                            && q.background.as_solid().is_some_and(|bg| bg.a > 0. && bg == hint_bg.opacity(bg.a)))
                    })
                };
                assert_eq!(cx.update(visible_hints), [false, false]);
                let x = center + px(if saved { -133. } else { 133. });
                cx.simulate_mouse_move(gpui::point(x, size.height / 2.0), None, Default::default());
                cx.run_until_parked();
                assert_eq!(cx.update(visible_hints), [saved, !saved]);
                cx.simulate_mouse_move(gpui::point(px(3.), px(3.)), None, Default::default());
                cx.run_until_parked();
                assert_eq!(cx.update(visible_hints), [false, false]);
                assert_eq!(choice.get(), None);
            }
            for &compact in clicks {
                let x = size.width / 2.0 + px(if compact { 133. } else { -133. });
                cx.simulate_click(gpui::point(x, size.height / 2.0), Default::default());
                cx.run_until_parked();
                // 等过弹窗退出动画，防止把已经开始关闭的弹窗误判为仍可切换。
                cx.executor().advance_clock(Duration::from_millis(200));
                cx.run_until_parked();
                assert!(cx.update(|window, cx| window.has_active_prompt() && cx.global::<Settings>().compact_mode == saved));
                assert_eq!(choice.get(), None);
            }
            if input == "start" {
                cx.simulate_click(gpui::point(size.width / 2.0 + px(209.), size.height / 2.0 + px(125.)), Default::default());
            } else {
                cx.simulate_keystrokes(input);
            }
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(200));
            cx.run_until_parked();
            assert_eq!(choice.get(), Some(expected), "{clicks:?} {input}");
            assert!(!cx.update(|window, _| window.has_active_prompt()));
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn dialog_delete_starts_on_cancel_and_discloses_affected_files() {
        let mut app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(Theme::light());
            cx.set_global(Settings::default());
        });
        for (directory, dirty) in [(false, vec![]), (false, vec!["a.md".into()]), (true, vec!["a.md".into(), "b.md".into()])] {
            let mut buttons = vec![PromptButton::ok("delete")];
            if !dirty.is_empty() { buttons.push(PromptButton::new("save copies")); }
            let cancel = buttons.len();
            buttons.push(PromptButton::cancel("cancel"));
            let (dialog, cx) = app.add_window_view(|_, cx| {
                let kind = DialogKind::Delete { path: "sample".into(), directory, dirty };
                Confirmation::new(kind, PromptLevel::Warning, "delete", None, &buttons, cx)
            });
            cx.update(|_, cx| {
                let d = dialog.read(cx);
                assert_eq!(d.keyboard_choice, Some(cancel));
                assert_eq!(d.controls().contains(&MORE), directory);
            });
            if directory {
                cx.simulate_keystrokes("shift-tab enter");
                cx.update(|_, cx| assert!(dialog.read(cx).expanded));
                cx.simulate_keystrokes("escape");
                cx.update(|_, cx| {
                    let d = dialog.read(cx);
                    assert!(!d.expanded && d.closing.is_none());
                });
            }
        }
    }
}
