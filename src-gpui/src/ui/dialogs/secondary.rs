//! 文件、恢复和更新的模态布局。各页面保留业务层的响应下标。
use super::*;
mod update;
use crate::ui::toolbar_i18n::UiMessage;
use std::sync::Arc;

pub(super) const REMEMBER: usize = 1 << 16;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExternalKind { Clean, Conflict, Missing }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SecondaryKind {
    External(ExternalKind),
    Folder,
    Close,
    RecoveryList,
    Recovery { named: bool },
    DiscardRecovery,
    Update,
    UpdateSuccess,
    UpdateFlow,
    #[cfg(any(not(windows), test))]
    Export,
}

pub(super) struct Consequence {
    title: &'static str,
    body: &'static str,
    accept: &'static str,
}

impl SecondaryKind {
    pub(super) fn is_update(self) -> bool { matches!(self, Self::Update | Self::UpdateSuccess | Self::UpdateFlow) }
}
#[derive(Clone, Copy)]
pub(crate) enum Tone { Normal, Primary, Quiet, Danger }
pub(crate) struct SecondaryAction {
    pub label: UiMessage,
    pub icon: IconName,
    pub tone: Tone,
    pub detail: Option<UiMessage>,
    pub(super) mnemonic: Option<char>,
}
impl SecondaryAction {
    pub(crate) fn new(label: impl Into<UiMessage>, icon: IconName, tone: Tone) -> Self {
        Self { label: label.into(), icon, tone, detail: None, mnemonic: None }
    }

    pub(crate) fn with_mnemonic(mut self, key: char) -> Self {
        self.mnemonic = Some(key);
        self
    }

    pub(crate) fn with_detail(mut self, detail: UiMessage) -> Self {
        self.detail = Some(detail);
        self
    }
}
pub(crate) struct SecondaryDialog {
    pub kind: SecondaryKind,
    pub title: UiMessage,
    pub message: UiMessage,
    pub detail: Option<UiMessage>,
    pub notes: Option<String>,
    pub actions: Vec<SecondaryAction>,
    pub cancel: usize,
    pub remember: Option<UiMessage>,
    pub leading: Vec<UiMessage>,
}
impl SecondaryDialog {
    // 对应业务响应下标，展示顺序与工作区处理结果解耦。
    fn footer_order(&self) -> Vec<usize> {
        match self.kind {
            SecondaryKind::Folder => vec![self.leading.len() + 1, self.leading.len()],
            SecondaryKind::Close => (0..self.actions.len()).rev().collect(),
            SecondaryKind::External(ExternalKind::Conflict) => vec![3, 1],
            SecondaryKind::External(_) => vec![3, 0],
            SecondaryKind::RecoveryList => vec![self.cancel],
            SecondaryKind::Recovery { .. } => vec![2, 0, 1],
            SecondaryKind::DiscardRecovery => vec![0, 1],
            #[cfg(any(not(windows), test))]
            SecondaryKind::Export => vec![1, 0],
            _ => (0..self.actions.len()).collect(),
        }
    }

    fn extra_order(&self) -> &'static [usize] {
        match self.kind {
            SecondaryKind::External(ExternalKind::Conflict) => &[2, 0],
            SecondaryKind::External(_) => &[1, 2],
            _ => &[],
        }
    }

    fn has_close_button(&self) -> bool {
        matches!(self.kind, SecondaryKind::Folder | SecondaryKind::Close | SecondaryKind::Recovery { .. })
    }

    pub(super) fn default_control(&self) -> usize {
        match self.kind {
            SecondaryKind::External(ExternalKind::Conflict) | SecondaryKind::Recovery { .. } => 1,
            SecondaryKind::Folder => self.leading.len(),
            SecondaryKind::RecoveryList => 0,
            kind if kind.is_update() => self.actions.len(),
            _ => 0,
        }
    }

    pub(super) fn consequence(&self, index: usize) -> Option<Consequence> {
        let (title, body, accept) = match (self.kind, index) {
            (SecondaryKind::External(ExternalKind::Conflict), 0) =>
                ("compact.reloadTitle", "compact.reloadBody", "compact.reload"),
            (SecondaryKind::External(ExternalKind::Clean | ExternalKind::Conflict), 2) =>
                ("compact.overwriteTitle", "compact.overwriteBody", "compact.overwrite"),
            (SecondaryKind::External(ExternalKind::Missing), 2) =>
                ("compact.closeLost", "compact.lostBody", "compact.dropClose"),
            (SecondaryKind::Recovery { named: true }, 2) =>
                ("compact.useDiskTitle", "compact.useDiskBody", "compact.useDiskGo"),
            _ => return None,
        };
        Some(Consequence { title, body, accept })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Selection { pub index: usize, pub remember: bool }

pub(crate) fn choose(dialog: SecondaryDialog, window: &mut Window, cx: &mut App) -> impl Future<Output=Selection> + use<> {
    let cancel = dialog.cancel;
    let response = if window.has_active_prompt() { None } else {
        let locale = ToolbarLocale::current(cx);
        let actions: Vec<_> = dialog.actions.iter().enumerate().map(|(index, action)| if index == cancel { PromptButton::cancel(action.label.render(locale)) } else { PromptButton::new(action.label.render(locale)) }).collect();
        let title = dialog.title.render(locale);
        cx.global_mut::<NextPrompt>().0 = Some(DialogKind::Secondary(dialog));
        Some(window.prompt(PromptLevel::Info, &title, None, &actions, cx))
    };
    async move { let value = match response { Some(response) => response.await.unwrap_or(cancel), None => cancel }; Selection { index: value & !REMEMBER, remember: value & REMEMBER != 0 } }
}

impl Confirmation {
    pub(super) fn reveal_secondary_focus(&self) {
        let DialogKind::Secondary(dialog) = &self.kind else { return; };
        if dialog.kind.is_update() {
            self.reveal_update_focus();
        } else if let Some(index) = self.keyboard_choice.filter(|index| *index < dialog.leading.len()) {
            self.list_scroll.scroll_to_item(index);
        }
    }

    pub(super) fn secondary_controls(&self, dialog: &SecondaryDialog) -> Vec<usize> {
        if dialog.kind.is_update() { return self.update_controls(); }
        let mut order = Vec::new();
        if dialog.has_close_button() { order.push(self.actions.len()); }
        order.extend(0..dialog.leading.len());
        if dialog.remember.is_some() { order.push(REMEMBER_CONTROL); }
        if !dialog.extra_order().is_empty() { order.push(MORE); }
        order.extend(dialog.footer_order());
        if self.expanded { order.extend(dialog.extra_order()); }
        order
    }

    pub(super) fn activate_secondary_control(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let DialogKind::Secondary(dialog) = &self.kind else { return false; };
        if dialog.kind.is_update() {
            return self.activate_update_control(index, window, cx);
        }
        if index == REMEMBER_CONTROL && dialog.remember.is_some() {
            self.remember = !self.remember;
            cx.notify();
            window.refresh();
            return true;
        }
        if index == self.actions.len() && dialog.has_close_button() {
            self.respond(dialog.cancel, cx);
            return true;
        }
        false
    }

    fn close_button(&self, theme: &Theme, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        div().id("application-dialog-close").relative().flex_none().size(dialog_px(28.))
            .mr(dialog_px(-7.)).my(dialog_px(-3.)).cursor_pointer().flex().items_center().justify_center()
            .rounded(dialog_px(5.)).hover(|s| s.bg(theme.hover)).tooltip(tooltip("Esc"))
            .when(self.focus_visible(self.actions.len()), |el| el.child(focus_ring(theme)))
            .child(icon(IconName::Close, scaled(15.), theme.muted))
            .on_click(cx.listener(|dialog, _, _, cx| {
                if let Some(cancel) = dialog.cancel_index() { dialog.respond(cancel, cx); }
                cx.stop_propagation();
            }))
    }

    fn secondary_action(&self, dialog: &SecondaryDialog, index: usize, theme: &Theme, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let action = &dialog.actions[index];
        let role = match action.tone {
            Tone::Primary => Role::Primary,
            Tone::Danger => Role::Danger,
            Tone::Normal | Tone::Quiet => Role::Normal,
        };
        self.action_button(index, action.label.render(ToolbarLocale::current(cx)).into(), role, theme, cx)
    }

    fn remember_choice(&self, label: &UiMessage, theme: &Theme, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        div().id("dialog-remember").relative().min_h(dialog_px(28.)).px(dialog_px(7.)).flex().items_center()
            .gap(dialog_px(6.)).text_size(dialog_px(12.)).text_color(theme.muted).cursor_pointer()
            .when(self.focus_visible(REMEMBER_CONTROL), |el| el.child(focus_ring(theme)))
            .child(div().size(dialog_px(13.)).flex_none().flex().items_center().justify_center()
                .rounded(dialog_px(3.)).border_1().border_color(if self.remember { theme.accent_fill } else { theme.muted })
                .when(self.remember, |el| el.bg(theme.accent_fill).child(icon(IconName::Check, scaled(11.), theme.on_accent))))
            .child(label.render(ToolbarLocale::current(cx)))
            .on_click(cx.listener(|dialog, _, window, cx| {
                dialog.activate(REMEMBER_CONTROL, window, cx);
                cx.stop_propagation();
            }))
    }

    fn leading_row(&self, dialog: &SecondaryDialog, index: usize, theme: &Theme, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let action = &dialog.actions[index];
        let locale = ToolbarLocale::current(cx);
        let name = action.label.render(locale);
        let path = dialog.leading[index].render(locale);
        let detail = action.detail.as_ref().map(|text| text.render(locale));
        let hint = if path.is_empty() { name.clone() } else { path.clone() };
        div().id(("confirmation-action", index)).relative().flex().items_center().flex_none().gap(dialog_px(9.))
            .px(dialog_px(7.)).py(dialog_px(7.)).min_h(dialog_px(33.)).rounded(dialog_px(5.)).cursor_pointer()
            .hover(|s| s.bg(theme.hover)).text_color(theme.fg).tooltip(tooltip(hint))
            .when(self.focus_visible(index), |el| el.child(focus_ring(theme)))
            .child(icon(action.icon, scaled(15.), theme.muted))
            .child(div().flex_1().min_w_0().flex().flex_col()
                .child(div().truncate().child(name))
                .when(!path.is_empty() && detail.is_none(), |el| el.child(div().truncate().text_size(dialog_px(12.)).text_color(theme.muted).child(path))))
            .when_some(detail, |el, text| el.child(div().max_w(relative(0.48)).truncate().text_size(dialog_px(12.)).text_color(theme.muted).child(text)))
            .child(icon(IconName::ChevronRight, scaled(13.), theme.muted))
            .on_click(cx.listener(move |dialog, _, window, cx| {
                dialog.select(index, window, cx);
                cx.stop_propagation();
            }))
    }

    pub(super) fn secondary_panel(&self, dialog: &SecondaryDialog, theme: &Theme, viewport: gpui::Size<gpui::Pixels>, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        if dialog.kind.is_update() { return self.update_panel(dialog, theme, viewport, cx); }
        let locale = ToolbarLocale::current(cx);
        let width = if dialog.leading.is_empty() { 344. } else { 378. };
        let mut panel = compact::panel(theme, width).id("confirmation-panel")
            .overflow_y_scroll().on_click(|_, _, cx| cx.stop_propagation());
        if let Some(index) = self.confirming && let Some(step) = dialog.consequence(index) {
            let back = compact::action("dialog-back", locale.app_text("compact.back"), Role::Normal, theme)
                .when(self.focus_visible(BACK), |el| el.child(focus_ring(theme)))
                .on_click(cx.listener(|dialog, _, window, cx| {
                    dialog.activate(BACK, window, cx);
                    cx.stop_propagation();
                }));
            return panel.child(compact::heading(locale.app_text(step.title), theme).flex_none())
                .child(compact::body(locale.app_text(step.body), theme).mt(dialog_px(4.)))
                .child(compact::footer().child(back)
                    .child(self.action_button(index, locale.app_text(step.accept).into(), Role::Danger, theme, cx)));
        }
        let message = dialog.message.render(locale);
        let is_list = dialog.kind == SecondaryKind::RecoveryList;
        let heading = compact::heading(dialog.title.render(locale), theme).flex_1()
            .id("dialog-title")
            .when(dialog.kind == SecondaryKind::Folder, |el| el.tooltip(tooltip(message.clone())));
        panel = panel.child(div().flex_none().flex().items_center().gap(dialog_px(8.))
            .child(heading)
            .when(is_list, |el| el.child(div().text_size(dialog_px(12.)).text_color(theme.muted).child(message.clone())))
            .when(dialog.has_close_button(), |el| el.child(self.close_button(theme, cx))));
        if !message.is_empty() && !is_list && dialog.kind != SecondaryKind::Folder {
            panel = panel.child(compact::body(message, theme).mt(dialog_px(4.)));
        }
        if let Some(detail) = &dialog.detail {
            panel = panel.child(compact::body(detail.render(locale), theme).mt(dialog_px(4.)));
        }
        if !dialog.leading.is_empty() {
            panel = panel.child(div().id("choice-list").flex().flex_col().flex_none()
                .mt(dialog_px(9.)).mx(dialog_px(-7.)).max_h((viewport.height - dialog_px(158.)).clamp(dialog_px(65.), dialog_px(350.)))
                .overflow_y_scroll().track_scroll(&self.list_scroll)
                .children((0..dialog.leading.len()).map(|i| self.leading_row(dialog, i, theme, cx))));
        }
        let mut footer = compact::footer();
        if let Some(remember) = &dialog.remember {
            footer = footer.child(self.remember_choice(remember, theme, cx)).child(div().flex_1());
        }
        if !dialog.extra_order().is_empty() {
            let key = if dialog.kind == SecondaryKind::External(ExternalKind::Conflict) { "compact.onlyOne" } else { "compact.more" };
            footer = footer.child(self.more_button(locale.app_text(key).into(), theme, cx)).child(div().flex_1());
        }
        for index in dialog.footer_order() {
            footer = footer.child(self.secondary_action(dialog, index, theme, cx));
            if index == 2 && matches!(dialog.kind, SecondaryKind::Recovery { .. }) {
                footer = footer.child(div().flex_1());
            }
        }
        panel = if dialog.leading.is_empty() { panel.child(footer) } else {
            panel.child(div().flex_none().mt(dialog_px(8.)).border_t_1().border_color(theme.border).child(footer.mt(dialog_px(7.))))
        };
        if self.expanded && !dialog.extra_order().is_empty() {
            let mut more = div().flex_none().flex().flex_col().mt(dialog_px(7.)).pt(dialog_px(6.)).border_t_1().border_color(theme.border);
            for &index in dialog.extra_order() {
                let action = self.secondary_action(dialog, index, theme, cx)
                    .mx(dialog_px(-7.)).justify_between().min_h(dialog_px(31.)).text_color(theme.fg)
                    .when(dialog.consequence(index).is_some(), |el| el.child(icon(IconName::ChevronRight, scaled(13.), theme.muted)));
                more = more.child(action);
            }
            panel = panel.child(more);
        }
        panel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(kind: SecondaryKind, actions: usize, leading: usize) -> SecondaryDialog {
        SecondaryDialog {
            kind, title: UiMessage::raw("draft.md"), message: UiMessage::raw("test"),
            detail: None, notes: None, cancel: actions - 1, remember: None,
            actions: (0..actions).map(|_| SecondaryAction::new("action", IconName::FileText, Tone::Normal)).collect(),
            leading: vec![UiMessage::raw("path"); leading],
        }
    }

    #[test]
    fn dialog_order_keeps_response_indexes_and_protects_overwrites() {
        for (kind, primary, guarded) in [
            (ExternalKind::Clean, 0, vec![2]),
            (ExternalKind::Conflict, 1, vec![0, 2]),
            (ExternalKind::Missing, 0, vec![2]),
        ] {
            let spec = sample(SecondaryKind::External(kind), 4, 0);
            assert_eq!(spec.footer_order(), [3, primary]);
            assert_eq!(spec.default_control(), primary);
            assert_eq!((0..4).filter(|&i| spec.consequence(i).is_some()).collect::<Vec<_>>(), guarded);
            let mut visible = spec.footer_order();
            visible.extend_from_slice(spec.extra_order());
            visible.sort_unstable();
            assert_eq!(visible, [0, 1, 2, 3]);
        }
        for count in [0, 1, 3] {
            let open = sample(SecondaryKind::Folder, count + 3, count);
            assert_eq!(open.default_control(), count);
            assert_eq!(open.footer_order(), [count + 1, count]);
        }
        assert!(sample(SecondaryKind::Recovery { named: true }, 4, 0).consequence(2).is_some());
        assert!(sample(SecondaryKind::Recovery { named: false }, 4, 0).consequence(2).is_none());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn dialog_conflict_shortcut_and_click_require_explicit_confirmation() {
        let mut app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(Theme::light());
            cx.set_global(Settings::default());
        });
        let (dialog, cx) = app.add_window_view(|_, cx| {
            let mut spec = sample(SecondaryKind::External(ExternalKind::Conflict), 4, 0);
            spec.actions[2].mnemonic = Some('o');
            let buttons = [PromptButton::new("reload"), PromptButton::new("save"),
                PromptButton::new("overwrite"), PromptButton::cancel("ignore")];
            Confirmation::new(DialogKind::Secondary(spec), PromptLevel::Info, "file", None, &buttons, cx)
        });
        cx.simulate_keystrokes("o");
        cx.update(|_, cx| {
            let dialog = dialog.read(cx);
            assert_eq!(dialog.confirming, Some(2));
            assert_eq!(dialog.keyboard_choice, Some(BACK));
        });
        cx.simulate_keystrokes("enter");
        cx.update(|_, cx| {
            assert!(dialog.read(cx).confirming.is_none());
            assert_eq!(dialog.read(cx).keyboard_choice, Some(MORE));
        });
        cx.update(|window, cx| dialog.update(cx, |dialog, cx| {
            dialog.activate(MORE, window, cx);
            dialog.select(0, window, cx);
            assert_eq!(dialog.controls(), [BACK, 0]);
            assert!(dialog.closing.is_none());
        }));
        cx.simulate_keystrokes("escape escape");
        cx.update(|_, cx| {
            let dialog = dialog.read(cx);
            assert!(!dialog.expanded && dialog.confirming.is_none() && dialog.closing.is_none());
        });
    }
}

pub(super) struct NoteBlock {text:String,heading:bool,code:bool,spans:Vec<(std::ops::Range<usize>,bool,bool,bool,Option<Arc<str>>)>}
impl NoteBlock {
    fn empty()->Self{Self{text:String::new(),heading:false,code:false,spans:Vec::new()}}
    fn link_count(&self)->usize{self.spans.iter().filter(|span|span.4.is_some()).count()}
    fn render(&self,index:usize,theme:&Theme,focused:Option<usize>)->gpui::AnyElement {
        let mut links=Vec::new();let mut ranges=Vec::new();
        let highlights=self.spans.iter().map(|(range,bold,italic,code,link)| {
            let focus=link.is_some()&&focused==Some(links.len());
            if let Some(link)=link{ranges.push(range.clone());links.push(link.clone());}
            (range.clone(),gpui::HighlightStyle {font_weight:bold.then_some(gpui::FontWeight::SEMIBOLD),font_style:italic.then_some(gpui::FontStyle::Italic),background_color:if focus{Some(theme.accent.opacity(0.18))}else{code.then_some(theme.rail_bg)},color:link.as_ref().map(|_|theme.accent),..Default::default()})
        }).collect::<Vec<_>>();
        let text=gpui::InteractiveText::new(("release-note",index),gpui::StyledText::new(self.text.clone()).with_highlights(highlights)).on_click(ranges,move |index,_,cx|{if let Some(link)=links.get(index){cx.open_url(link);}});
        div().mb(dialog_px(10.0)).text_size(dialog_px(if self.heading{14.0}else{13.0})).line_height(relative(1.65)).text_color(theme.fg)
            .font_weight(if self.heading{gpui::FontWeight::SEMIBOLD}else{gpui::FontWeight::NORMAL})
            .when(self.code,|el|el.p(dialog_px(10.0)).rounded(dialog_px(4.0)).bg(theme.rail_bg).font_family(crate::theme::font_for(crate::theme::Family::Mono,false,false).family))
            .child(text).into_any_element()
    }
}
pub(super) fn parse_notes(source:&str)->Vec<NoteBlock> {
    use pulldown_cmark::{Event,Tag,TagEnd};
    let mut blocks=Vec::new();let mut block=NoteBlock::empty();let mut bold=0usize;let mut italic=0usize;let mut link=None;
    for event in pulldown_cmark::Parser::new(source).take(8192) {
        match event {
            Event::Start(Tag::Heading{..})=>block.heading=true,
            Event::Start(Tag::CodeBlock(_))=>block.code=true,
            Event::Start(Tag::Item)=>block.text.push_str("• "),
            Event::Start(Tag::Strong)=>bold+=1,
            Event::End(TagEnd::Strong)=>bold=bold.saturating_sub(1),
            Event::Start(Tag::Emphasis)=>italic+=1,
            Event::End(TagEnd::Emphasis)=>italic=italic.saturating_sub(1),
            // 一个链接中的强调片段共享地址，避免长地址按片段重复分配。
            Event::Start(Tag::Link{dest_url,..})=>link=url::Url::parse(&dest_url).ok().filter(|url|url.scheme()=="https").map(|url|Arc::<str>::from(url.as_str())),
            Event::End(TagEnd::Link)=>link=None,
            Event::Code(text)=>{
                let start=block.text.len();block.text.push_str(&text);
                if block.spans.len()<4096{block.spans.push((start..block.text.len(),bold>0,italic>0,true,link.clone()));}
            }
            Event::Text(text)=>{
                let start=block.text.len();block.text.push_str(&text);
                if block.spans.len()<4096{block.spans.push((start..block.text.len(),bold>0,italic>0,false,link.clone()));}
            }
            Event::SoftBreak|Event::HardBreak=>block.text.push('\n'),
            Event::End(TagEnd::Heading(_)|TagEnd::Paragraph|TagEnd::CodeBlock|TagEnd::Item)=>{
                if !block.text.is_empty(){blocks.push(block);block=NoteBlock::empty();}
                if blocks.len()==512{break;}
            }
            _=>{}
        }
    }
    if !block.text.is_empty()&&blocks.len()<512{blocks.push(block);}
    blocks
}
