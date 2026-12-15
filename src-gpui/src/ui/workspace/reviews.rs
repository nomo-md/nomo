//! 段旁浮卡和浮动列表共用一个活动批注、草稿、文档修订和保存流程。
use super::*;
use crate::reviews::{Change, Review, Target};
#[path = "review_list.rs"]
mod review_list;
#[path = "review_popup.rs"]
mod review_popup;
use review_popup::ReviewPopup;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Filter {
    Open,
    Resolved,
    Detached,
}

impl Filter {
    fn matches(self, review: &Review) -> bool {
        match self {
            Self::Open => !review.resolved,
            Self::Resolved => review.resolved,
            Self::Detached => review.detached,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Open => "review.open",
            Self::Resolved => "review.resolved",
            Self::Detached => "review.detached",
        }
    }
}

enum DraftTarget {
    Add(Target),
    Edit { id: String, original: String },
}

impl DraftTarget {
    fn existing(item: &Review, locked: bool) -> Option<Self> {
        (!locked).then(|| Self::Edit { id: item.id.clone(), original: item.body.clone() })
    }

    fn matches_item(&self, item: &Review) -> bool {
        matches!(self, Self::Edit { id, original } if item.id == *id && item.body == *original)
    }

    fn modified(&self, body: &str) -> bool {
        match self {
            Self::Add(_) => !body.trim().is_empty(),
            Self::Edit { original, .. } => body != original,
        }
    }

    fn change(&self, body: &str, items: &[Review]) -> Result<Option<Change>, &'static str> {
        if body.len() > crate::reviews::MAX_BODY_BYTES { return Err("review.tooLong"); }
        if !self.modified(body) { return Ok(None); }
        match self {
            Self::Add(target) => Ok(Some(Change::Add(target.clone(), body.to_owned()))),
            Self::Edit { .. } if body.trim().is_empty() => Err("review.emptyDraft"),
            Self::Edit { id, .. } => {
                // 标识仍然存在时，撤销或重载也可能已经更换了批注内容。
                if items.iter().any(|item| self.matches_item(item)) {
                    Ok(Some(Change::Edit(id.clone(), body.to_owned())))
                } else {
                    Err("review.changed")
                }
            }
        }
    }
}

struct Draft {
    document: gpui::WeakEntity<DocumentHost>,
    target: DraftTarget,
    field: Entity<TextField>,
    _events: Subscription,
}

#[derive(Default)]
pub(super) struct ReviewUi {
    popup: Option<ReviewPopup>,
    draft: Option<Draft>,
    list: Option<review_list::ReviewList>,
}

impl ReviewUi {
    pub(super) fn choosing_target(&self) -> bool {
        self.popup.as_ref().is_some_and(|p| matches!(p.kind, PopupKind::Reattach { .. }))
    }

    pub(super) fn has_draft(&self, document: &Entity<DocumentHost>) -> bool {
        self.draft.as_ref().is_some_and(|draft| draft.document.upgrade().as_ref() == Some(document))
    }

    pub(super) fn forget(&mut self, document: &Entity<DocumentHost>) {
        if self.list.as_ref().is_some_and(|list| list.owner == document.entity_id()) {
            self.list = None;
        }
        if self.has_draft(document) {
            self.draft = None;
        }
        if self.popup.as_ref().is_some_and(|p| p.document.upgrade().as_ref() == Some(document)) {
            self.popup = None;
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum PopupKind {
    Add,
    Reattach { id: String },
    Note { id: String },
    Listed { id: String },
}

impl PopupKind {
    fn id(&self) -> Option<&str> {
        match self { Self::Note { id } | Self::Listed { id } | Self::Reattach { id } => Some(id), Self::Add => None }
    }

    fn at_corner(&self) -> bool {
        matches!(self, Self::Reattach { .. } | Self::Listed { .. })
    }

    fn toggles(&self, current: &Self) -> bool {
        matches!(self, Self::Note { .. }) && self == current
    }
}

#[derive(Clone, Copy)]
enum Action {
    Resolve(bool),
    Reattach,
}

fn elapsed_label(created: u64, now: u64, locale: ToolbarLocale) -> String {
    let seconds = now.saturating_sub(created);
    let (key, count) = match seconds {
        0..60 => return locale.app_text("review.now").to_string(),
        60..3600 => ("review.minutes", seconds / 60),
        3600..86400 => ("review.hours", seconds / 3600),
        _ => ("review.days", seconds / 86400),
    };
    locale.app_format(key, &[("count", &count.to_string())])
}

impl Workspace {
    // 设置作用于所有窗口。先按离开文档时的规则确认草稿，失败时让输入框和开关保持原状。
    pub(crate) fn prepare_disable_reviews(cx: &mut App) -> bool {
        for handle in cx.windows().into_iter().filter_map(|handle| handle.downcast::<Workspace>()) {
            let ready = handle.update(cx, |workspace, window, cx| {
                if let Some(doc) = workspace.review_ui.draft.as_ref().and_then(|draft| draft.document.upgrade())
                    && !workspace.finish_review_draft(&doc, window, cx) {
                    window.activate_window();
                    return false;
                }
                workspace.dismiss_review_popup(window, cx);
                workspace.review_ui.list = None;
                true
            });
            if !matches!(ready, Ok(true)) { return false; }
        }
        true
    }

    pub(super) fn open_review(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        // 重新关联时允许选中已有批注的文字，不跳转到那条批注。
        if id.is_some() && self.review_ui.choosing_target() { return; }
        let kind = match id {
            Some(id) if self.review_list_open(cx) => PopupKind::Listed { id },
            Some(id) => PopupKind::Note { id },
            None => PopupKind::Add,
        };
        self.show_review_popup(kind, window, cx);
    }

    fn show_review_popup(&mut self, kind: PopupKind, window: &mut Window, cx: &mut Context<Self>) {
        if !cx.global::<Settings>().reviews_enabled { return; }
        let Some(document) = self.document() else { return; };
        if self.mini.active() {
            self.notice = Some(ToolbarLocale::current(cx).app_text("review.fullWindow").into());
            cx.notify();
            return;
        }
        let weak = document.downgrade();
        // 先判断是否再次点击已展开的气泡。确认草稿会关闭浮卡，事后判断会把它重新打开。
        let closing = self.review_ui.popup.as_ref().is_some_and(|p| kind.toggles(&p.kind) && p.document.upgrade().as_ref() == Some(&document));
        // 确认上一条会更新修订号，当前帧的气泡坐标要在此前读取。
        let margin = match &kind {
            PopupKind::Note { id } => document.read(cx).review_anchor(id, cx),
            _ => None,
        };
        let retry = kind.clone();
        if !self.prepare_document_transition(&document, false, window, cx, move |w, window, cx| {
            if let Some(doc) = weak.upgrade().filter(|doc| w.document().as_ref() == Some(doc)) {
                if closing {
                    w.dismiss_review_popup(window, cx);
                    window.focus(&doc.focus_handle(cx), cx);
                } else {
                    w.show_review_popup(retry, window, cx);
                }
            }
        }) { return; }
        if closing {
            self.dismiss_review_popup(window, cx);
            window.focus(&document.focus_handle(cx), cx);
            return;
        }
        let host = document.read(cx);
        let target = match &kind {
            PopupKind::Reattach { id } => {
                if host.editing_locked() || !host.reviews().iter().any(|item| item.id == *id) { return; }
                None
            }
            PopupKind::Add if host.editing_locked() => return,
            PopupKind::Add => match host.review_target(cx) {
                Ok(target) => Some(DraftTarget::Add(target)),
                Err(error) => { self.notice = Some(error.into()); cx.notify(); return; }
            },
            PopupKind::Note { id } | PopupKind::Listed { id } => {
                let Some(item) = host.reviews().iter().find(|item| item.id == *id) else { return; };
                if matches!(kind, PopupKind::Note { .. }) && (item.detached || item.resolved) { return; }
                DraftTarget::existing(item, host.editing_locked())
            }
        };
        if let PopupKind::Listed { id } = &kind {
            let Some(list) = self.review_ui.list.as_mut().filter(|list| list.owner == document.entity_id()) else { return; };
            let Some(attached) = list.reveal(host.reviews(), id) else { return; };
            if attached {
                let result = document.update(cx, |host, cx| {
                    host.set_active_review(Some(id), cx);
                    host.reveal_review_in_list(id, cx)
                });
                if let Err(error) = result { self.notice = Some(error.into()); }
            }
        }
        self.position_review_popup(&document, kind, margin, window, cx);
        if let Some(target) = target {
            self.start_review_draft(&document, target, window, cx);
        }
    }

    fn start_review_draft(&mut self, document: &Entity<DocumentHost>, target: DraftTarget, window: &mut Window, cx: &mut Context<Self>) {
        let hint = ToolbarLocale::current(cx).app_text("review.placeholder");
        let listed = self.review_ui.popup.as_ref().is_some_and(|p| matches!(p.kind, PopupKind::Listed { .. }));
        let field = cx.new(|cx| {
            let mut input = TextField::new(hint, cx);
            input.set_tab_stop();
            input.set_multiline(if listed { 2 } else { 5 });
            if let DraftTarget::Edit { original, .. } = &target { input.set_text(original, cx); }
            input
        });
        let events = cx.subscribe_in(&field, window, |w, field, event, window, cx| {
            if w.review_ui.draft.as_ref().is_none_or(|draft| draft.field != *field) { return; }
            match event {
                FieldEvent::Submit { .. } => {
                    if let Some(document) = w.document() { w.finish_review_draft(&document, window, cx); }
                }
                FieldEvent::Cancel => { w.cancel_review_popup(window, cx); }
                FieldEvent::Changed => cx.notify(),
            }
        });
        window.focus(&field.focus_handle(cx), cx);
        self.review_ui.draft = Some(Draft { document: document.downgrade(), target, field, _events: events });
        cx.notify();
    }

    fn update_review_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.document() else { return; };
        let Some(draft) = self.review_ui.draft.as_mut().filter(|draft| draft.document.upgrade().as_ref() == Some(&document)) else { return; };
        let DraftTarget::Add(target) = &mut draft.target else { return; };
        match document.read(cx).review_target(cx) {
            Ok(new_target) => {
                *target = new_target;
                window.focus(&draft.field.focus_handle(cx), cx);
                self.position_review_popup(&document, PopupKind::Add, None, window, cx);
            }
            Err(error) => self.notice = Some(error.into()),
        }
        cx.notify();
    }

    // 编辑时由输入框收 Esc，只读及重新关联时由正文接收。
    pub(super) fn cancel_review_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(document) = self.document() else { return false; };
        let Some(popup) = self.review_ui.popup.as_mut().filter(|p| p.document.upgrade().as_ref() == Some(&document)) else { return false; };
        if popup.more {
            popup.more = false;
            cx.notify();
        } else if !self.review_ui.draft.as_ref().is_some_and(|d| d.field.read(cx).is_composing()) {
            self.dismiss_review_popup(window, cx);
        }
        true
    }

    pub(super) fn finish_review_draft(&mut self, document: &Entity<DocumentHost>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(draft) = self.review_ui.draft.as_ref().filter(|draft| draft.document.upgrade().as_ref() == Some(document)) else { return true; };
        let locale = ToolbarLocale::current(cx);
        let field = draft.field.read(cx);
        let action = if field.is_composing() {
            Err(locale.app_text("review.composing"))
        } else {
            draft.target.change(&field.content, document.read(cx).reviews()).map_err(|key| locale.app_text(key))
        };
        let focus = draft.field.focus_handle(cx);
        let result = match action {
            Ok(Some(Change::Add(target, _))) if target.revision != document.read(cx).status().revision => {
                Err(locale.app_text("review.newTarget").to_owned())
            }
            Ok(Some(change)) => document.update(cx, |host, cx| host.change_review(change, cx)),
            Ok(None) => Ok(()),
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = result {
            self.notice = Some(error.into());
            if self.document().as_ref() == Some(document) {
                // 列表可在编辑时滚动。校验失败时要把输入框重新滚回可见区，才能继续修改。
                if let Some(list) = self.review_ui.list.as_mut().filter(|list| list.owner == document.entity_id())
                    && let Some(PopupKind::Listed { id }) = self.review_ui.popup.as_ref().map(|p| &p.kind) {
                    list.reveal(document.read(cx).reviews(), id);
                }
                if !window.has_active_prompt() { window.focus(&focus, cx); }
            }
            cx.notify();
            return false;
        }
        self.dismiss_review_popup(window, cx);
        true
    }

    // 显式删除不先提交草稿。清空输入框后仍可删除，撤销时还原上次保存的批注。
    fn delete_review(&mut self, owner: gpui::EntityId, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.document().filter(|doc| doc.entity_id() == owner) else { return; };
        let Some(draft) = self.review_ui.draft.as_ref().filter(|draft| draft.document.upgrade().as_ref() == Some(&document)) else { return; };
        let locale = ToolbarLocale::current(cx);
        let result = if draft.field.read(cx).is_composing() {
            Err(locale.app_text("review.composing").to_owned())
        } else if !document.read(cx).reviews().iter().any(|r| r.id == id && draft.target.matches_item(r)) {
            Err(locale.app_text("review.changed").to_owned())
        } else {
            document.update(cx, |host, cx| host.change_review(Change::Delete(id.into()), cx))
        };
        match result {
            Ok(()) => self.dismiss_review_popup(window, cx),
            Err(error) => { self.notice = Some(error.into()); cx.notify(); }
        }
    }

    fn review_action(&mut self, owner: gpui::EntityId, id: &str, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.document().filter(|doc| doc.entity_id() == owner) else { return; };
        let retry = id.to_owned();
        if !self.prepare_document_transition(&document, false, window, cx, move |w, window, cx| {
            w.review_action(owner, &retry, action, window, cx);
        }) { return; }
        if !document.read(cx).reviews().iter().any(|item| item.id == id) { return; }
        let result = document.update(cx, |host, cx| {
            let change = match action {
                Action::Resolve(value) => Change::Resolve(id.into(), value),
                Action::Reattach => Change::Reattach(id.into(), host.review_target(cx)?),
            };
            host.change_review(change, cx)
        });
        match result {
            Err(error) => self.notice = Some(error.into()),
            Ok(()) => {
                self.dismiss_review_popup(window, cx);
                window.focus(&document.focus_handle(cx), cx);
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_popup_toggles_same_bubble_but_allows_consecutive_adds() {
        let note = PopupKind::Note { id: "1".into() };
        assert!(note.toggles(&note));
        let listed = PopupKind::Listed { id: "1".into() };
        assert!(!listed.toggles(&listed));
        assert!(listed.at_corner());
        assert!(!note.at_corner());
        assert!(!PopupKind::Add.toggles(&PopupKind::Add));
        assert!(!note.toggles(&PopupKind::Note { id: "2".into() }));
        assert!(!note.toggles(&listed));
    }

    #[test]
    fn review_bubble_opens_existing_text_for_edit_without_an_initial_change() {
        let item = Review { id: "note".into(), body: "保留空行\n\n原批注".into(), ..Default::default() };
        let draft = DraftTarget::existing(&item, false).unwrap();
        assert!(draft.matches_item(&item));
        assert!(matches!(draft.change(&item.body, std::slice::from_ref(&item)), Ok(None)));
        assert!(matches!(draft.change("直接修改", std::slice::from_ref(&item)),
            Ok(Some(Change::Edit(id, text))) if id == "note" && text == "直接修改"));
        assert!(DraftTarget::existing(&item, true).is_none());
        assert!(!draft.matches_item(&Review { body: "文档已更新".into(), ..item }));
    }

    #[test]
    fn review_draft_never_overwrites_reloaded_or_deleted_text() {
        let target = DraftTarget::Edit { id: "a".into(), original: "保留".into() };
        let mut item = Review { id: "a".into(), body: "保留".into(), ..Default::default() };
        assert!(matches!(target.change("已修改", std::slice::from_ref(&item)), Ok(Some(Change::Edit(id, text))) if id == "a" && text == "已修改"));
        item.body = "其他内容".into();
        assert!(matches!(target.change("新批注", &[item]), Err("review.changed")));
        assert!(matches!(target.change("新批注", &[]), Err("review.changed")));
        assert!(matches!(target.change("保留", &[]), Ok(None)));
        assert!(matches!(target.change("  ", &[]), Err("review.emptyDraft")));
    }

    #[test]
    fn review_draft_limits_bytes_and_ignores_blank_insertions() {
        let draft = DraftTarget::Add(Target { document: "doc".into(), revision: 4, range: 1..7, paragraph: false });
        assert!(matches!(draft.change(" ", &[]), Ok(None)));
        assert!(matches!(draft.change("想法", &[]), Ok(Some(Change::Add(target, text))) if target.range == (1..7) && target.revision == 4 && text == "想法"));
        assert!(matches!(draft.change(&"文".repeat(crate::reviews::MAX_BODY_BYTES / 3 + 1), &[]), Err("review.tooLong")));
    }

    #[test]
    fn review_outside_commit_skips_untouched_drafts_and_preserves_line_breaks() {
        let add = DraftTarget::Add(Target { document: "doc".into(), revision: 7, range: 3..6, paragraph: false });
        assert!(!add.modified("  \n"));
        assert!(add.modified("第一行\n第二行"));
        let edit = DraftTarget::Edit { id: "a".into(), original: "原文\n注解".into() };
        assert!(!edit.modified("原文\n注解"));
        assert!(edit.modified(""));
        assert!(edit.modified("原文\n注解\n"));
        let item = Review { id: "a".into(), body: "原文\n注解".into(), ..Default::default() };
        assert!(matches!(edit.change("第一行\n\n第二行", &[item]), Ok(Some(Change::Edit(_, text))) if text == "第一行\n\n第二行"));
    }

    #[test]
    fn review_detachment_is_independent_of_resolution() {
        let item = Review { detached: true, resolved: true, ..Default::default() };
        assert!(Filter::Detached.matches(&item));
        assert!(Filter::Resolved.matches(&item));
        assert!(!Filter::Open.matches(&item));
    }

    #[test]
    fn review_age_handles_future_clocks_and_unit_boundaries() {
        let locale = ToolbarLocale::fallback();
        assert_eq!(elapsed_label(500, 0, locale), "刚刚");
        assert_eq!(elapsed_label(0, 60, locale), "1 分钟前");
        assert_eq!(elapsed_label(0, 3600, locale), "1 小时前");
        assert_eq!(elapsed_label(0, 86400, locale), "1 天前");
    }
}
