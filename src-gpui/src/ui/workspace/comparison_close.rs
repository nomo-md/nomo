use super::*;
use crate::ui::toolbar_i18n::ToolbarLocale;

pub(in crate::ui::workspace) struct PendingLastClose {
    // 文件加载可能替换同一个标签的宿主。只认原来确认过的文档和当时的失败输入。
    members: Vec<(gpui::EntityId, bool)>,
    pub(in crate::ui::workspace) close_window: bool,
}

pub(in crate::ui::workspace) struct GroupClose {
    // None 表示整个工作区退出或切换目录，不能按“关闭最后一页”补空白文档。
    item: Option<TabItem>,
    keys: Vec<u64>,
    // 全部决定绑定对应修订。后续取消或保存失败时，已选择保留的草稿仍然打开。
    decisions: Vec<(u64, u64, CloseDisposition)>,
    saving: Option<u64>,
}

// 标签清单还包括按需恢复的文档，不能只按已挂载的宿主数量判断最后一页。
fn sole_blank_tab(items: &[TabItem], key: u64, path: Option<&str>, bytes: u64, dirty: bool) -> bool {
    matches!(items, [TabItem::Single(only)] if *only == key)
        && path.is_none() && bytes == 0 && !dirty
}

impl Workspace {
    fn can_replace_last_item(&self, item: TabItem) -> bool {
        matches!(self.comparison.items.as_slice(), [only] if only.same_members(item))
            && !self.home_visible && !self.closing_window && !self.folder_open_pending()
            && self.services.is_some()
    }

    pub(in crate::ui::workspace) fn prepare_last_tab_close(
        &mut self, key: u64, revision: u64, discard: bool, window: &mut Window, cx: &mut Context<Self>,
    ) -> bool {
        let item = TabItem::Single(key);
        if self.comparison.closing.is_some() || !self.can_replace_last_item(item) { return false; }
        let decision = if discard { CloseDisposition::Discard } else { CloseDisposition::Clean };
        self.comparison.closing = Some(GroupClose {
            item: Some(item), keys: vec![key], decisions: vec![(key, revision, decision)], saving: None,
        });
        self.prepare_blank_after_close(window, cx);
        true
    }

    // 空白会话也要在后台创建磁盘文件。等它就绪再核验旧修订并提交关闭，期间保留原页。
    fn prepare_blank_after_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(close) = &self.comparison.closing else { return; };
        if self.comparison.last_close.is_none() {
            let members = close.keys.iter().filter_map(|&key| self.host_for(key))
                .map(|doc| (doc.entity_id(), doc.read(cx).has_failed_input(cx))).collect();
            self.comparison.last_close = Some(PendingLastClose { members, close_window: false });
        }
        // 已有文件在读时，先等其结果。成功就直接交接给文件，失败或取消才需要空白页。
        if !self.opening.is_empty() { return; }
        self.pending_tree_click.take();
        self.deferred_open = None;
        let generation = self.open_requests.generation;
        self.open_document_from(None, false, None, application_dialogs::OpenSource::BlankAfterClose, generation, window, cx);
    }

    pub(in crate::ui::workspace) fn resume_last_tab_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.comparison.last_close.is_none() || !self.opening.is_empty() { return; }
        if self.comparison.closing.is_some() {
            self.commit_group_close(window, cx);
            if self.comparison.closing.is_some() { return; }
        }
        if self.comparison.last_close.take().is_some_and(|close| close.close_window)
            && self.request_close_window(window, cx)
        {
            window.remove_window();
        }
    }

    pub(in crate::ui::workspace) fn finish_last_tab_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(item) = self.comparison.closing.as_ref().and_then(|close| close.item) else { return false; };
        if !self.can_replace_last_item(item) || !self.release_closing_documents(window, cx) {
            return false;
        }
        self.comparison.items.clear();
        self.comparison.batch.clear();
        self.active = 0;
        // 新页已经就绪，下一帧轮廓直接跟随新标签宽度，避免滑过旁边的加号。
        self.surface.clear();
        self.toast = None;
        self.dismiss_search(cx);
        self.outline_ui.clear_document();
        true
    }

    pub(in crate::ui::workspace) fn can_close_document_tab(&self, cx: &App) -> bool {
        let [tab] = self.tabs.as_slice() else { return true; };
        let host = tab.document.read(cx);
        let status = host.status();
        // 尚未写入会话的输入、批注和组字仍走原来的收尾与保存确认。
        !sole_blank_tab(&self.comparison.items, tab.key, status.path.as_deref(), status.byte_length, host.is_dirty(cx))
            || status.has_reviews || self.review_ui.has_draft(&tab.document) || host.has_composition(cx)
    }

    // 只从成功关闭单标签或组合标签的路径调用。窗口退出、工作区切换和跨窗拖动不补页。
    pub(in crate::ui::workspace) fn refill_after_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() && self.comparison.items.is_empty()
            && !self.home_visible && !self.closing_window && !self.folder_open_pending()
            && self.opening.is_empty() && self.open_requests.pending.is_empty()
        {
            self.new_file(window, cx);
        }
    }

    pub(in crate::ui::workspace) fn close_item(
        &mut self,
        item: TabItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.folder_open_pending() || self.comparison.item(item.first()) != Some(item) {
            return;
        }
        if self.load_to_close(item, window, cx) {
            return;
        }
        if let Some(index) = self.tab_index(item.focused()) {
            if !self.can_close_document_tab(cx) {
                // “关闭全部”按需加载的最后一个空白标签还没有激活。
                if !self.home_visible && !self.tabs[index].document.read(cx).is_visible() {
                    self.activate(index, window, cx);
                }
                return;
            }
            self.close_tab(index, window, cx);
        }
    }
    pub(in crate::ui::workspace) fn next_batch_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        while let Some(key) = self.comparison.batch.pop_front() {
            if let Some(item) = self.comparison.item(key) {
                self.close_item(item, window, cx);
                return;
            }
        }
    }
    pub(in crate::ui::workspace) fn close_pair(
        &mut self,
        pair: Pair,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.comparison.closing.is_some() || window.has_active_prompt() {
            return;
        }
        if !self.prepare_members(
            &[pair.left, pair.right],
            true,
            window,
            cx,
            move |w, win, cx| {
                if w.comparison.item(pair.left) == Some(TabItem::Pair(pair)) {
                    w.close_pair(pair, win, cx);
                }
            },
        ) {
            return;
        }
        self.comparison.closing = Some(GroupClose {
            item: Some(TabItem::Pair(pair)),
            keys: vec![pair.left, pair.right],
            decisions: Vec::new(),
            saving: None,
        });
        self.advance_group_close(window, cx);
    }

    pub(in crate::ui::workspace) fn begin_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if crate::quit_requires_save_confirmation(cx) {
            // 清除使用数据或手动覆盖安装前，让用户逐篇保存、放弃或取消退出。
            self.flush_layout(cx);
            self.closing_window = true;
            self.close_tab(self.active, window, cx);
            return;
        }
        let keys: Vec<_> = self.tabs.iter().map(|tab| tab.key).collect();
        if !self.prepare_members(&keys, true, window, cx, Self::begin_window_close) { return; }
        self.closing_window = true;
        self.close_workspace_documents(keys, window, cx);
    }

    pub(in crate::ui::workspace) fn close_workspace_documents(&mut self, keys: Vec<u64>, window: &mut Window, cx: &mut Context<Self>) {
        self.comparison.closing = Some(GroupClose { item: None, keys, decisions: Vec::new(), saving: None });
        self.advance_group_close(window, cx);
    }

    fn advance_group_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(close) = &self.comparison.closing else {
            return;
        };
        let pair = close.item.and_then(TabItem::pair);
        if pair.is_some_and(|pair| self.comparison.item(pair.left).and_then(TabItem::pair)
            .is_none_or(|p| p.left != pair.left || p.right != pair.right)) {
            self.cancel_close(cx);
            return;
        }
        while let Some(&key) = self.comparison.closing.as_ref().and_then(|c| c.keys.get(c.decisions.len())) {
            let Some(doc) = self.host_for(key) else {
                self.cancel_close(cx);
                return;
            };
            let revision = doc.read(cx).status().revision;
            let host = doc.read(cx);
            let automatic = if !host.is_dirty(cx) { Some(CloseDisposition::Clean) }
                else if pair.is_none() && !host.has_failed_input(cx) { Some(CloseDisposition::KeepDraft) }
                else { None };
            if let Some(decision) = automatic {
                self.comparison.closing.as_mut().unwrap().decisions.push((key, revision, decision));
                continue;
            }
            if self.folder_open_pending() {
                self.failure_notice = Some(ToolbarLocale::current(cx).app_format("layout.folderDraftFailed", &[("name", &host.display_title(cx))]).into());
                self.cancel_close(cx);
                cx.notify();
                return;
            }
            if self.closing_window { self.reveal_window(window, cx); }
            self.close_prompt = true;
            let response = dialogs::confirm_document_close(doc.read(cx).title_message(), doc.read(cx).has_failed_input(cx), window, cx);
            cx.spawn_in(window, async move |this, cx| {
                let choice = response.await;
                let _ = this.update_in(cx, |w, win, cx| {
                    w.close_prompt = false;
                    if w.comparison
                        .closing
                        .as_ref()
                        .is_none_or(|close| close.item.and_then(TabItem::pair) != pair)
                    {
                        return;
                    }
                    match choice {
                        SaveChoice::Cancel => w.cancel_close(cx),
                        SaveChoice::Discard => {
                            w.comparison
                                .closing
                                .as_mut()
                                .unwrap()
                                .decisions
                                .push((key, revision, CloseDisposition::Discard));
                            w.advance_group_close(win, cx);
                        }
                        SaveChoice::Save => {
                            w.comparison.closing.as_mut().unwrap().saving = Some(key);
                            w.save_document(&doc, false, true, win, cx);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let close = self.comparison.closing.as_ref().unwrap();
        if pair.is_none() && (!self.opening.is_empty() || (self.closing_window && !self.open_requests.pending.is_empty())) {
            self.cancel_close(cx);
            self.notice = Some(ToolbarLocale::current(cx).app_text("workspace.openingClose").into());
            self.drain_open_requests(window, cx);
            cx.notify();
            return;
        }
        if pair.is_none() && close.keys.len() != self.tabs.len() {
            self.cancel_close(cx);
            self.failure_notice = Some(ToolbarLocale::current(cx).app_text("draftClose.changed").into());
            cx.notify();
            return;
        }
        self.commit_group_close(window, cx);
    }

    fn commit_group_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(close) = &self.comparison.closing else { return; };
        if let Some(item) = close.item && self.can_replace_last_item(item) {
            self.prepare_blank_after_close(window, cx);
            return;
        }
        let pos = close.item.and_then(|item| self.comparison.position(item.first()));
        if let Some(item) = close.item
            && !self.comparison.item(item.first()).is_some_and(|current| current.same_members(item))
        {
            self.cancel_close(cx);
            return;
        }
        let previous = self.tabs.get(self.active).map(|tab| tab.key);
        if !self.release_closing_documents(window, cx) { return; }
        let Some(pos) = pos else {
            self.comparison.items.clear();
            self.active = 0;
            self.after_tabs_removed(window, cx);
            if self.folder_open_pending() { self.finish_folder_open(window, cx); }
            return;
        };
        self.comparison.items.remove(pos);
        self.popover = None;
        self.finish_tab_removal(previous, pos, window, cx);
    }

    fn release_closing_documents(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(close) = self.comparison.closing.as_ref() else { return false; };
        let mut documents = Vec::new();
        let mut positions = Vec::new();
        for &(key, revision, decision) in &close.decisions {
            let Some(doc) = self.host_for(key) else {
                self.cancel_close(cx);
                return false;
            };
            let host = doc.read(cx);
            if host.status().revision != revision
                || self.comparison.last_close.as_ref().is_some_and(|pending| {
                    !pending.members.contains(&(doc.entity_id(), host.has_failed_input(cx)))
                })
                || self.review_ui.has_draft(&doc)
                || host.ready_for_close(decision == CloseDisposition::Discard, cx).is_err()
                || (decision == CloseDisposition::Clean && host.is_dirty(cx))
            {
                let message = match close.item {
                    Some(TabItem::Pair(_)) => "comparison.changed",
                    Some(TabItem::Single(_)) => "workspace.draftChanged",
                    None => "draftClose.changed",
                };
                self.failure_notice = Some(ToolbarLocale::current(cx).app_text(message).into());
                self.cancel_close(cx);
                cx.notify();
                return false;
            }
            let port = host.port();
            if let Some(position) = Self::file_reading_position(host, cx) { positions.push(position); }
            documents.push((
                crate::text_document::markdown_session::SessionMember {
                    document_id: port.document_id,
                    owner: port.owner,
                    revision: Some(revision),
                },
                decision,
            ));
        }
        let Some(manager) = &self.services else {
            self.cancel_close(cx);
            return false;
        };
        let layout = close.item.is_none().then(|| self.layout_for_close(&close.decisions, manager.process_directory(), cx));
        let kept = match manager.close_documents(documents, || {
            if let Some(layout) = layout { Self::publish_layouts(vec![layout], cx)?; }
            Ok(())
        }) {
            Ok(kept) => kept,
            Err(error) => {
                if self.closing_window { self.reveal_window(window, cx); }
                self.failure_notice = Some(error.to_string().into());
                self.cancel_close(cx);
                cx.notify();
                return false;
            }
        };
        self.remember_positions(positions, cx);
        self.register_kept_drafts(kept, cx);
        let close = self.comparison.closing.take().unwrap();
        for (key, _, decision) in close.decisions {
            if let Some(index) = self.tab_index(key) {
                let tab = self.tabs.remove(index);
                let discard = decision == CloseDisposition::Discard;
                if close.item.is_some() { self.note_closed_layout(key, &tab.document, discard, cx); }
                self.cancel_export_for(&tab.document);
                if let Err(error) = tab
                    .document
                    .update(cx, |host, cx| host.release_closed_view(discard, cx))
                {
                    self.failure_notice = Some(error.to_string().into());
                }
                application_dialogs::clear_external_after_save(self, &tab.document, cx);
                self.forget_document_transition(&tab.document);
                self.review_ui.forget(&tab.document);
                self.pending_saves
                    .retain(|pending| pending.document != tab.document);
            }
        }
        true
    }
    pub(in crate::ui::workspace) fn continue_group_save(
        &mut self,
        doc: &Entity<DocumentHost>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self
            .tabs
            .iter()
            .find(|tab| tab.document == *doc)
            .map(|tab| tab.key)
        else {
            return;
        };
        let Some(close) = self.comparison.closing.as_mut() else {
            return;
        };
        if close.saving != Some(key) {
            return;
        }
        if doc.read(cx).is_dirty(cx) {
            let message = if close.item.is_some() { "comparison.saveChanged" } else { "workspace.saveChanged" };
            self.cancel_close(cx);
            self.failure_notice = Some(ToolbarLocale::current(cx).app_text(message).into());
            cx.notify();
            return;
        }
        close.saving = None;
        close
            .decisions
            .push((key, doc.read(cx).status().revision, CloseDisposition::Clean));
        self.advance_group_close(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protect_only_the_last_empty_untitled_tab() {
        let last = [TabItem::Single(1)];
        assert!(sole_blank_tab(&last, 1, None, 0, false));
        assert!(!sole_blank_tab(&last, 1, Some("empty.md"), 0, false));
        assert!(!sole_blank_tab(&last, 1, None, 1, false));
        assert!(!sole_blank_tab(&last, 1, None, 0, true));
    }

    #[test]
    fn unloaded_tabs_and_comparison_members_still_count_when_closing() {
        let tabs = [TabItem::Single(1), TabItem::Single(2)];
        assert!(!sole_blank_tab(&tabs, 1, None, 0, false));
        let pair = TabItem::Pair(Pair { left: 1, right: 2, focused: 1, ratio: 0.5 });
        assert!(!sole_blank_tab(&[pair], 1, None, 0, false));
    }

    #[test]
    fn late_input_prevents_discard_when_the_replacement_is_ready() {
        use crate::nomo_mark::protocol::{DocumentSelection, DocumentTransaction, SourceEdit};
        use crate::text_document::markdown_session::SessionMember;
        let dir = tempfile::tempdir().unwrap();
        let old = NativeWindowPort::open(dir.path().join("sessions"), "old".into(), None, Some("first".into())).unwrap();
        let approved = old.status().unwrap().revision;
        let blank = NativeWindowPort::open_in(old.manager.clone(), "blank".into(), None, Some(String::new())).unwrap();
        let edited = old.submit(DocumentTransaction {
            base_revision: approved, operation_id: "extra".into(), history_group_id: "extra".into(),
            edits: vec![SourceEdit { from_byte: 5, to_byte: 5, inserted_text: "!".into() }],
            selection_before: DocumentSelection::caret(5), selection_after: DocumentSelection::caret(6),
            template_update: None,
        }).unwrap();
        let member = SessionMember {
            document_id: old.document_id.clone(), owner: old.owner.clone(), revision: Some(approved),
        };
        assert!(old.manager.close_documents(vec![(member, CloseDisposition::Discard)], || Ok(())).is_err());
        blank.release_unmounted().unwrap();
        assert!(blank.status().is_err());
        let status = old.status().unwrap();
        assert_eq!(status.revision, edited);
        assert_eq!(status.byte_length, 6);
        assert!(status.can_undo);
        old.close(true).unwrap();
    }
}
