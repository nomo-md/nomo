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
fn sole_blank_tab(items: &[TabItem], key: u64, defer_tab: bool) -> bool {
    defer_tab && matches!(items, [TabItem::Single(only)] if *only == key)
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
        self.open_document_from(None, false, None, application_dialogs::OpenSource::BlankPage, generation, window, cx);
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
        // 新页没有标签，清掉旧标签的轮廓和切换动画。
        self.surface.clear();
        self.toast = None;
        self.dismiss_search(cx);
        self.outline_ui.clear_document();
        true
    }

    pub(in crate::ui::workspace) fn awaiting_first_title(&self, cx: &App) -> Option<&Tab> {
        let [tab] = self.tabs.as_slice() else { return None; };
        if !sole_blank_tab(&self.comparison.items, tab.key, tab.defer_tab) { return None; }
        let host = tab.document.read(cx);
        (!host.has_tab_title() && !host.status().has_reviews && !self.review_ui.has_draft(&tab.document)
            && !host.has_failed_input(cx) && !host.editing_locked()).then_some(tab)
    }

    pub(in crate::ui::workspace) fn is_blank_page(&self, cx: &App) -> bool {
        let Some(tab) = self.awaiting_first_title(cx) else { return false; };
        let host = tab.document.read(cx);
        // 首段尚未取名时也可能有输入、撤销历史或未保存内容，仍按草稿处理。
        open_requests::pristine_blank(host.status()) && !host.is_dirty(cx) && !host.has_composition(cx)
    }

    pub(in crate::ui::workspace) fn can_close_document_tab(&self, cx: &App) -> bool {
        !self.is_blank_page(cx)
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
            if decision == CloseDisposition::KeepDraft && host.status().path.is_none() {
                doc.update(cx, |host, cx| { host.try_finish_draft_title(cx); });
            }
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
        assert!(sole_blank_tab(&last, 1, true));
        assert!(!sole_blank_tab(&last, 1, false), "主动新建的空标签可以关闭");
        assert!(!sole_blank_tab(&last, 2, true));
    }

    #[test]
    fn unloaded_tabs_and_comparison_members_still_count_when_closing() {
        let tabs = [TabItem::Single(1), TabItem::Single(2)];
        assert!(!sole_blank_tab(&tabs, 1, true));
        let pair = TabItem::Pair(Pair { left: 1, right: 2, focused: 1, ratio: 0.5 });
        assert!(!sole_blank_tab(&[pair], 1, true));
    }

    fn isolated_workspace_app() -> Option<gpui::TestAppContext> {
        // 工作区启动会读写会话、布局和主页，独立进程避免修改其他并行测试或真实用户的数据目录。
        if std::env::var_os("NOMO_BLANK_PAGE_TEST").is_none() {
            let dir = tempfile::tempdir().unwrap();
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env("NOMO_BLANK_PAGE_TEST", "1")
                .env("NOMO_DATA_DIR", dir.path())
                .status().unwrap();
            assert!(result.success());
            return None;
        }
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(Theme::light());
            cx.set_global(MotionPreference::default());
            cx.set_global(Settings::default());
            Settings::set_with(cx, "softwareUpdateAutoCheckEnabled", false.into(), false);
            cx.set_global(crate::images::ImageStore::default());
            cx.set_global(crate::embeds::EmbedStore::default());
            crate::ui::reload_key_bindings(cx);
        });
        Some(app)
    }

    fn check_inline_comment(width: f32, insert: impl FnOnce(&Entity<Workspace>, &mut gpui::VisualTestContext) -> String) {
        let Some(mut app) = isolated_workspace_app() else { return; };
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(Vec::new()), window.bounds(), window, cx)
        });
        cx.update(|window, _| window.activate_window());
        cx.simulate_resize(gpui::size(px(width), px(800.)));
        cx.run_until_parked();
        cx.dispatch_action(NewFile);
        cx.run_until_parked();
        let expected = insert(&view, cx);
        cx.run_until_parked();
        view.update(cx, |w, cx| {
            assert!(w.toolbar_popup.is_none());
            let doc = w.document().unwrap();
            let host = doc.read(cx);
            let status = host.status();
            assert_eq!(host.port().read_window(status.revision, 0..status.byte_length).unwrap().text, expected);
            assert!(host.reviews().is_empty());
        });
    }

    #[test]
    fn inline_comment_toolbar_inserts_at_caret_after_the_link_button() {
        check_inline_comment(1440., |view, cx| {
            cx.simulate_keystrokes("a");
            let (link, placeholder) = view.update(cx, |w, cx| {
                assert!(w.toolbar_visible_tools > 9);
                (w.toolbar_anchor(toolbar::LINK_ANCHOR).get().unwrap(), ToolbarLocale::current(cx).text("comment_insert"))
            });
            cx.simulate_click(link.center() + gpui::point(link.size.width + px(4.), px(0.)), Default::default());
            format!("a<!-- {placeholder} -->")
        });
    }

    #[test]
    fn inline_comment_toolbar_more_preserves_selection() {
        check_inline_comment(640., |view, cx| {
            cx.simulate_keystrokes("a b c shift-left shift-left");
            // 窄窗中链接已折叠，其锚点指向「更多」。行内注释紧随链接，是第十项。
            let (more, visible) = view.update(cx, |w, _| {
                assert!(w.toolbar_visible_tools <= 8);
                (w.toolbar_anchor(toolbar::LINK_ANCHOR).get().unwrap(), w.toolbar_visible_tools)
            });
            cx.simulate_click(more.center(), Default::default());
            view.update(cx, |w, _| assert!(w.toolbar_popup.is_some()));
            cx.simulate_keystrokes(&format!("{}enter", "down ".repeat(9 - visible)));
            "a<!-- bc -->".into()
        });
    }

    #[test]
    fn inline_comment_from_selection_context_menu() {
        check_inline_comment(1200., |view, cx| {
            cx.simulate_keystrokes("a b c shift-left shift-left");
            let pos = view.update(cx, |w, cx| w.document().unwrap().read(cx).selection_anchor(cx).unwrap().center());
            cx.simulate_mouse_move(pos, None, Default::default());
            cx.simulate_mouse_down(pos, MouseButton::Right, Default::default());
            cx.simulate_mouse_up(pos, MouseButton::Right, Default::default());
            cx.run_until_parked();
            view.update(cx, |w, cx| assert_eq!(w.document().unwrap().read(cx).selected_text(cx), "bc"));
            // 搜索栏以下有七个操作项和一条分隔线，点击下一行的「插入行内注释」。
            let item = pos + gpui::point(px(66.), px(43. + 7. * 30. + 9. + 15.));
            cx.simulate_mouse_move(item, None, Default::default());
            cx.simulate_click(item, Default::default());
            "a<!-- bc -->".into()
        });
    }

    #[test]
    fn inline_comment_from_quick_insert_replaces_the_trigger() {
        check_inline_comment(1200., |_, cx| {
            cx.simulate_keystrokes("/");
            let index = crate::nomo_mark::quick_insert::CATEGORIES.iter()
                .position(|category| category.key == "quick_comment").unwrap();
            cx.simulate_keystrokes(&format!("{}enter", "down ".repeat(index)));
            "<!--  -->".into()
        });
    }

    #[test]
    fn issue225_external_files_follow_the_active_target_without_switching_workspaces() {
        let Some(mut app) = isolated_workspace_app() else { return; };
        app.update(|cx| Settings::set_with(cx, "openDefaultBehavior", "current-window".into(), false));
        let files = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let path = files.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, name).unwrap();
            path.canonicalize().unwrap()
        };
        let a = file("A/111.md");
        let b = file("B/222.md");
        let child = file("B/sub/note.md");
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(vec![a.clone()]), window.bounds(), window, cx)
        });
        cx.run_until_parked();
        view.update(cx, |w, _| assert_eq!(w.tree.as_ref().unwrap().root, a.parent().unwrap()));
        cx.dispatch_action(NewFile);
        cx.simulate_keystrokes("x");
        let draft = view.update(cx, |w, _| w.document().unwrap());
        let mut open = |path: &Path, root: &Path| {
            cx.update(|win, cx| view.update(cx, |w, cx| w.open_paths(vec![path.to_owned()], win, cx)));
            cx.run_until_parked();
            view.update(cx, |w, cx| {
                assert_eq!(w.document().unwrap().read(cx).path().as_deref(), Some(path));
                let tree = w.tree.as_ref().unwrap();
                assert_eq!(tree.root, root);
                assert!(tree.inferred_from_file);
            });
        };
        open(&b, b.parent().unwrap());
        open(&child, b.parent().unwrap());
        open(&a, a.parent().unwrap());
        cx.update(|win, cx| view.update(cx, |w, cx| {
            let index = w.tabs.iter().position(|t| t.document.read(cx).path().as_ref() == Some(&b)).unwrap();
            w.activate(index, win, cx);
            assert_eq!(w.tree.as_ref().unwrap().root, a.parent().unwrap());
            w.open_paths(vec![a.parent().unwrap().to_owned()], win, cx);
        }));
        cx.run_until_parked();
        cx.update(|win, cx| view.update(cx, |w, cx| w.open_paths(vec![b.clone()], win, cx)));
        cx.run_until_parked();
        view.update(cx, |w, cx| {
            assert_eq!(w.document().unwrap().read(cx).path().as_ref(), Some(&b));
            assert_eq!(w.tree.as_ref().unwrap().root, a.parent().unwrap());
            assert!(!w.tree.as_ref().unwrap().inferred_from_file);
            assert_eq!(w.comparison.items.len(), 4);
            assert!(w.tabs.iter().any(|t| t.document == draft));
            assert!(draft.read(cx).is_dirty(cx));
            assert_eq!(draft.read(cx).status().byte_length, 1);
        });
    }

    #[test]
    fn root_menu_name_toggles_the_menu_and_blank_space_still_focuses_search() {
        let Some(mut app) = isolated_workspace_app() else { return; };
        let files = tempfile::tempdir().unwrap();
        let root = files.path().join("abc");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("example.md"), "example").unwrap();
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(vec![root]), window.bounds(), window, cx)
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let list = view.update(cx, |w, _| w.tree_scroll.0.borrow().base_handle.bounds());
        let y = list.top() - px(TREE_ROW_HEIGHT / 2.);
        let name = gpui::point(list.left() + px(TREE_ROW_PADDING + TREE_ROW_INDENT + 2.), y);
        cx.simulate_mouse_move(name, None, Default::default());
        cx.simulate_click(name, Default::default());
        view.update(cx, |w, _| assert!(matches!(w.explorer.menu, Some(explorer_actions::TreeMenu::Root(_)))));
        cx.simulate_click(name, Default::default());
        view.update(cx, |w, _| assert!(w.explorer.menu.is_none()));
        cx.simulate_click(gpui::point(list.left() + px(100.), y), Default::default());
        cx.simulate_keystrokes("e");
        view.update(cx, |w, _| {
            assert!(w.explorer.menu.is_none());
            assert_eq!(w.explorer.search_query, "e");
        });
    }

    #[test]
    fn file_tree_sort_requeues_a_cached_refresh_when_quickly_switched_back() {
        use crate::settings::FileTreeSort;
        let Some(mut app) = isolated_workspace_app() else { return; };
        let files = tempfile::tempdir().unwrap();
        let root = files.path().to_path_buf();
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(vec![root.clone()]), window.bounds(), window, cx)
        });
        cx.run_until_parked();
        view.update(cx, |w, cx| {
            let mut settings = cx.global::<Settings>().clone();
            settings.file_tree_sort = FileTreeSort::ModifiedAscending;
            w.sync_tree_sort(&settings, cx);
            std::fs::write(root.join("added.md"), "new").unwrap();
            settings.file_tree_sort = FileTreeSort::Name;
            w.sync_tree_sort(&settings, cx);
        });
        cx.run_until_parked();
        view.update(cx, |w, _| {
            let tree = w.tree.as_ref().unwrap();
            assert_eq!(tree.sort(), FileTreeSort::Name);
            assert_eq!(tree.rows()[0].entry.name, "added.md");
        });
    }

    #[test]
    fn root_menu_time_sort_moves_a_file_without_overwriting_manual_order() {
        use crate::settings::FileTreeSort;
        let Some(mut app) = isolated_workspace_app() else { return; };
        let files = tempfile::tempdir().unwrap();
        let root = files.path().join("notes");
        std::fs::create_dir_all(root.join("dest")).unwrap();
        for (name, seconds) in [("a.md", 10u64), ("dest/b.md", 30), ("dest/c.md", 20)] {
            let time = std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000 + seconds);
            std::fs::File::create(root.join(name)).unwrap().set_modified(time).unwrap();
        }
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(vec![root.clone()]), window.bounds(), window, cx)
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let list = view.update(cx, |w, cx| {
            // 保留普通动画。时间排序换位后，下一次拖动就应命中新行。
            w.apply_system_motion(false, cx);
            let root = w.tree.as_ref().unwrap().root.clone();
            let dest = root.join("dest");
            let b = dest.join("b.md");
            let c = dest.join("c.md");
            let placement = crate::ui::tree_drag::Placement {
                root, parent: dest.clone(), before: Some(b.clone()), after: None, siblings: vec![b],
            };
            w.library.update(cx, |library, cx| library.change(LibraryChange::Place { placement, path: c }, cx));
            w.toggle_tree_folder(&dest, cx);
            w.tree_scroll.0.borrow().base_handle.bounds()
        });
        cx.run_until_parked();
        let names = |w: &Workspace| w.tree.as_ref().unwrap().rows().iter()
            .map(|row| row.entry.name.clone()).collect::<Vec<_>>();
        view.update(cx, |w, _| assert_eq!(names(w), ["dest", "c.md", "b.md", "a.md"]));
        let name = gpui::point(list.left() + px(TREE_ROW_PADDING + TREE_ROW_INDENT + 2.), list.top() - px(TREE_ROW_HEIGHT / 2.));
        cx.simulate_click(name, Default::default());
        cx.simulate_keystrokes("down down down right down enter");
        cx.run_until_parked();
        view.update(cx, |w, _| {
            assert!(w.explorer.menu.is_none());
            assert_eq!(w.tree.as_ref().unwrap().sort(), FileTreeSort::ModifiedDescending);
            assert_eq!(names(w), ["dest", "b.md", "c.md", "a.md"]);
        });
        assert_eq!(Settings::load().file_tree_sort, FileTreeSort::ModifiedDescending);

        // 拖到目标目录中央。实际落在目录末尾，不应等待插在 b.md 之前。
        let row = |n: f32| gpui::point(list.left() + px(80.), list.top() + px((n + 0.5) * TREE_ROW_HEIGHT));
        cx.simulate_mouse_move(row(3.), None, Default::default());
        view.update(cx, |w, _| assert_eq!(w.explorer.hovered.as_deref(), Some(w.tree.as_ref().unwrap().root.join("a.md").as_path())));
        cx.simulate_mouse_down(row(3.), MouseButton::Left, Default::default());
        cx.simulate_mouse_move(row(2.8), MouseButton::Left, Default::default());
        cx.simulate_mouse_move(row(0.), MouseButton::Left, Default::default());
        view.update(cx, |w, _| {
            assert!(w.explorer.drag.active());
            assert!(w.explorer.drag.is_target(&w.tree.as_ref().unwrap().root.join("dest")));
        });
        cx.simulate_mouse_up(row(0.), MouseButton::Left, Default::default());
        cx.run_until_parked();
        view.update(cx, |w, _| assert!(w.notice.is_none(), "{:?}", w.notice));
        assert!(!root.join("a.md").exists());
        assert!(root.join("dest/a.md").exists());
        view.update(cx, |w, _| {
            assert!(!w.explorer.drag.active() && !w.explorer.drag.committing);
            assert!(w.explorer.drag_rows.is_none());
            assert_eq!(names(w), ["dest", "b.md", "c.md", "a.md"]);
            assert_eq!(w.tree.as_ref().unwrap().rows()[3].depth, 2);
        });
        cx.simulate_click(name, Default::default());
        cx.simulate_keystrokes("down down down right up enter");
        cx.run_until_parked();
        view.update(cx, |w, _| {
            assert_eq!(w.tree.as_ref().unwrap().sort(), FileTreeSort::Name);
            assert_eq!(names(w), ["dest", "c.md", "b.md", "a.md"]);
        });
    }

    #[test]
    fn time_sort_quick_folder_drop_uses_the_release_position() {
        quick_folder_drop(crate::settings::FileTreeSort::ModifiedDescending);
    }

    #[test]
    fn default_sort_quick_folder_drop_uses_the_release_position() {
        quick_folder_drop(crate::settings::FileTreeSort::Name);
    }

    fn quick_folder_drop(sort: crate::settings::FileTreeSort) {
        let Some(mut app) = isolated_workspace_app() else { return; };
        app.update(|cx| Settings::set_with(cx, "fileTreeSort", sort.setting_value().into(), false));
        let files = tempfile::tempdir().unwrap();
        let root = files.path().join("notes");
        for name in ["a", "b"] { std::fs::create_dir_all(root.join(name)).unwrap(); }
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(vec![root.clone()]), window.bounds(), window, cx)
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let (list, source, dest) = view.update(cx, |w, cx| {
            w.apply_system_motion(false, cx);
            let tree = w.tree.as_ref().unwrap();
            assert_eq!(tree.sort(), sort);
            let rows = tree.rows();
            (w.tree_scroll.0.borrow().base_handle.bounds(), rows[0].entry.path.clone(), rows[1].entry.path.clone())
        });
        let row = |n: f32| gpui::point(list.left() + px(80.), list.top() + px((n + 0.5) * TREE_ROW_HEIGHT));
        // 唯一一次移动就跨过了拖动阈值，松手前没有额外的悬停事件。
        cx.simulate_mouse_move(row(0.), None, Default::default());
        cx.simulate_mouse_down(row(0.), MouseButton::Left, Default::default());
        cx.simulate_mouse_move(row(1.), MouseButton::Left, Default::default());
        view.update(cx, |w, _| assert!(w.explorer.drag.active()));
        cx.simulate_mouse_up(row(1.), MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(dest.join(source.file_name().unwrap()).is_dir());
        assert!(!source.exists());
        view.update(cx, |w, _| {
            assert!(!w.explorer.drag.active() && !w.explorer.drag.committing);
            assert_eq!(w.tree.as_ref().unwrap().rows()[1].depth, 2);
        });
    }

    #[test]
    fn parent_folder_switch_preserves_the_draft_and_reveals_the_first_child() {
        let Some(mut app) = isolated_workspace_app() else { return; };
        app.update(|cx| Settings::set_with(cx, "openDefaultBehavior", "current-window".into(), false));
        let files = tempfile::tempdir().unwrap();
        let parent = files.path().canonicalize().unwrap();
        let child = parent.join("随笔");
        let root = child.join("旅行手记");
        std::fs::create_dir_all(&root).unwrap();
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(vec![root]), window.bounds(), window, cx)
        });
        cx.run_until_parked();
        cx.dispatch_action(NewFile);
        cx.simulate_keystrokes("x");
        cx.update(|win, cx| view.update(cx, |w, cx| w.open_parent_folder(parent.clone(), win, cx)));
        cx.run_until_parked();
        view.update(cx, |w, cx| {
            assert_eq!(w.tree.as_ref().unwrap().root, parent);
            assert_eq!(w.explorer.located_folder(), Some(child.as_path()));
            let draft = w.document().unwrap();
            assert_eq!(draft.read(cx).tab_title(cx), "x");
            assert!(draft.read(cx).is_dirty(cx));
            assert_eq!(draft.read(cx).status().byte_length, 1);
        });
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn interface_layout_previews_home_and_paper_without_opening_a_document() {
        let Some(mut app) = isolated_workspace_app() else { return; };
        app.update(|cx| {
            dialogs::init(cx);
            Settings::set_with(cx, "restoreSessionOnStartup", false.into(), false);
        });
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(Vec::new()), window.bounds(), window, cx)
        });
        cx.run_until_parked();
        let path = crate::settings::config_path().unwrap();
        for saved in [false, true] {
            // 第二轮从已创建的精简白纸开始，检查专注模式只影响写作页。
            cx.update(|_, cx| Settings::set_with(cx, "focusMode", saved.into(), false));
            for confirm in [false, true] {
                let original = view.update(cx, |w, _| w.document());
                let size = cx.update(|win, cx| {
                    view.update(cx, |w, cx| w.request_interface_layout(win, cx));
                    win.viewport_size()
                });
                cx.run_until_parked();
                let config = std::fs::read(&path).unwrap();
                for compact in [!saved, saved, !saved] {
                    let x = size.width / 2.0 + px(if compact { 133. } else { -133. });
                    cx.simulate_click(gpui::point(x, size.height / 2.0), Default::default());
                    cx.run_until_parked();
                    cx.update(|window, cx| view.update(cx, |w, cx| {
                        assert!(window.has_active_prompt());
                        assert_eq!(w.rendered_home_visible, !compact);
                        assert_eq!(w.home_visible, !saved);
                        assert_eq!(w.document(), original);
                        assert_eq!(w.tabs.len(), usize::from(saved));
                        let settings = cx.global::<Settings>().clone();
                        assert_eq!(settings.compact_mode, saved);
                        assert_eq!(w.focus_frame(&settings, window, cx).active, compact && settings.focus_mode);
                    }));
                    assert_eq!(std::fs::read(&path).unwrap(), config);
                }
                if confirm {
                    cx.simulate_click(gpui::point(size.width / 2.0 + px(209.), size.height / 2.0 + px(125.)), Default::default());
                } else {
                    cx.simulate_keystrokes("escape");
                }
                cx.run_until_parked();
                cx.executor().advance_clock(Duration::from_millis(200));
                cx.run_until_parked();
                assert!(!cx.update(|window, _| window.has_active_prompt()));
                let compact = if confirm { !saved } else { saved };
                view.update(cx, |w, cx| {
                    assert_eq!(w.layout_preview, None);
                    assert_eq!(w.home_visible, !compact);
                    assert_eq!(w.rendered_home_visible, !compact);
                    assert_eq!(cx.global::<Settings>().compact_mode, compact);
                    if compact { assert!(w.is_blank_page(cx)); }
                    if !confirm { assert_eq!(w.document(), original); }
                });
                if !confirm { assert_eq!(std::fs::read(&path).unwrap(), config); }
                assert_eq!(Settings::load().compact_mode, compact);
            }
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn interface_layout_preserves_an_empty_folder_during_preview_and_confirmation() {
        let Some(mut app) = isolated_workspace_app() else { return; };
        app.update(dialogs::init);
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().canonicalize().unwrap();
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(vec![path.clone()]), window.bounds(), window, cx)
        });
        cx.run_until_parked();
        cx.update(|win, cx| view.update(cx, |w, cx| w.request_interface_layout(win, cx)));
        cx.run_until_parked();
        for key in ["right", "enter"] {
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(200));
            cx.run_until_parked();
            view.update(cx, |w, cx| {
                assert_eq!(w.tree.as_ref().unwrap().root, path);
                assert_eq!(w.displayed_page(cx), WorkspacePage::Empty);
                assert!(w.tabs.is_empty() && !w.preparing_blank());
                assert!(w.compact_layout(cx.global::<Settings>()));
                assert_eq!(cx.global::<Settings>().compact_mode, key == "enter");
            });
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn interface_layout_previews_the_same_draft_and_restores_its_position_on_escape() {
        let Some(mut app) = isolated_workspace_app() else { return; };
        app.update(|cx| {
            dialogs::init(cx);
            Settings::set_with(cx, "compactMode", true.into(), false);
            Settings::set_with(cx, "restoreSessionOnStartup", false.into(), false);
        });
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(Vec::new()), window.bounds(), window, cx)
        });
        cx.simulate_keystrokes("a");
        let (draft, top) = view.update(cx, |w, _| (w.document().unwrap(), w.outline_ui.bounds.get().unwrap().top()));
        cx.update(|win, cx| view.update(cx, |w, cx| w.request_interface_layout(win, cx)));
        cx.run_until_parked();
        for (key, compact) in [("left", false), ("right", true), ("left", false), ("escape", true)] {
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(200));
            cx.run_until_parked();
            view.update(cx, |w, cx| {
                assert!(!w.rendered_home_visible);
                assert_eq!(w.document().unwrap(), draft);
                assert_eq!(draft.read(cx).status().byte_length, 1);
                assert!(cx.global::<Settings>().compact_mode);
                let y = w.outline_ui.bounds.get().unwrap().top();
                if compact { assert_eq!(y, top); } else { assert!(y > top); }
            });
        }
        cx.simulate_keystrokes("b");
        view.update(cx, |_, cx| assert_eq!(draft.read(cx).status().byte_length, 2));
    }

    #[test]
    fn compact_start_without_restore_waits_for_the_first_paragraph() {
        let Some(mut app) = isolated_workspace_app() else { return; };
        app.update(|cx| {
            Settings::set_with(cx, "compactMode", true.into(), false);
            Settings::set_with(cx, "restoreSessionOnStartup", false.into(), false);
        });
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(Vec::new()), window.bounds(), window, cx)
        });
        let top = view.update(cx, |w, cx| {
            assert!(w.tree.is_none());
            assert!(w.is_blank_page(cx));
            assert!(w.comparison.rail.get().is_none());
            assert!(w.layout_snapshot(cx).documents[&w.tab().unwrap().key].is_placeholder());
            w.outline_ui.bounds.get().unwrap().top()
        });
        cx.simulate_keystrokes("a");
        view.update(cx, |w, cx| {
            assert_eq!(w.tab().unwrap().document.read(cx).status().byte_length, 1);
            assert!(w.comparison.rail.get().is_none());
            assert!(w.replaceable_blank(cx).is_none());
            assert!(!w.layout_snapshot(cx).documents[&w.tab().unwrap().key].is_placeholder());
        });
        cx.simulate_keystrokes("enter");
        view.update(cx, |w, cx| {
            assert!(w.comparison.rail.get().is_some());
            assert_eq!(w.tab().unwrap().document.read(cx).tab_title(cx), "a");
            assert_eq!(w.outline_ui.bounds.get().unwrap().top(), top);
        });
    }

    #[test]
    fn blank_page_after_close_keeps_the_editor_and_reuses_the_single_slot() {
        let Some(mut app) = isolated_workspace_app() else { return; };
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(Vec::new()), window.bounds(), window, cx)
        });
        cx.run_until_parked();
        cx.dispatch_action(NewFile);
        view.update(cx, |w, cx| {
            assert!(w.can_close_document_tab(cx));
            assert!(w.comparison.rail.get().is_some());
        });
        cx.dispatch_action(CloseTab);
        let (blank, top) = view.update(cx, |w, cx| {
            assert!(w.is_blank_page(cx));
            assert!(w.comparison.rail.get().is_none());
            (w.tab().unwrap().key, w.outline_ui.bounds.get().unwrap().top())
        });
        cx.dispatch_action(NewFile);
        view.update(cx, |w, cx| {
            assert_eq!(w.tabs.len(), 1);
            assert_eq!(w.tab().unwrap().key, blank);
            assert!(w.can_close_document_tab(cx));
            assert!(w.comparison.rail.get().is_some());
        });
        cx.dispatch_action(CloseTab);
        let files = tempfile::tempdir().unwrap();
        let file = files.path().join("empty.md");
        std::fs::write(&file, "").unwrap();
        let file = file.canonicalize().unwrap();
        cx.update(|win, cx| view.update(cx, |w, cx| w.open_path_with_anchor(&file, false, None, win, cx)));
        cx.run_until_parked();
        view.update(cx, |w, cx| {
            assert_eq!(w.comparison.items.len(), 1);
            assert_eq!(w.document().unwrap().read(cx).path().as_deref(), Some(file.as_path()));
            assert!(w.comparison.rail.get().is_some());
        });
        cx.dispatch_action(CloseTab);
        view.update(cx, |w, cx| assert!(w.is_blank_page(cx)));
        let other = files.path().join("next.md");
        std::fs::write(&other, "next").unwrap();
        let other = other.canonicalize().unwrap();
        cx.update(|win, cx| view.update(cx, |w, cx| {
            let requests = [&file, &other].map(|path| OpenRequest { path: Some(path.clone()), ..Default::default() });
            w.open_batch(requests, win, cx);
        }));
        cx.run_until_parked();
        view.update(cx, |w, cx| {
            let paths: Vec<_> = w.comparison.items.iter()
                .map(|item| w.host_for(item.first()).unwrap().read(cx).path().unwrap()).collect();
            assert_eq!(paths, [file.clone(), other.clone()]);
            assert_eq!(w.document().unwrap().read(cx).path(), Some(other));
        });
        cx.dispatch_action(CloseTab);
        cx.dispatch_action(CloseTab);
        view.update(cx, |w, cx| assert!(w.is_blank_page(cx)));
        cx.simulate_keystrokes("a");
        let draft = view.update(cx, |w, cx| {
            assert_eq!(w.document().unwrap().read(cx).status().byte_length, 1);
            assert!(w.comparison.rail.get().is_none());
            assert_eq!(w.outline_ui.bounds.get().unwrap().top(), top);
            assert!(w.can_close_document_tab(cx));
            assert!(w.replaceable_blank(cx).is_none());
            w.document().unwrap()
        });
        // 首段尚未换段，打开文件也不能覆盖这一字草稿。
        cx.update(|win, cx| view.update(cx, |w, cx| w.open_path_with_anchor(&file, false, None, win, cx)));
        cx.run_until_parked();
        view.update(cx, |w, cx| {
            assert_eq!(w.comparison.items.len(), 2);
            assert_eq!(w.document().unwrap().read(cx).path().as_deref(), Some(file.as_path()));
            assert!(w.comparison.rail.get().is_some());
        });
        cx.dispatch_action(CloseTab);
        view.update(cx, |w, cx| {
            assert_eq!(w.document().unwrap(), draft);
            assert_eq!(draft.read(cx).status().byte_length, 1);
            assert!(draft.read(cx).is_dirty(cx));
        });
        cx.dispatch_action(crate::editor::Undo);
        view.update(cx, |w, cx| {
            let status = w.tab().unwrap().document.read(cx).status();
            assert_eq!(status.byte_length, 0);
            assert!(status.can_redo);
            assert!(w.can_close_document_tab(cx));
            assert!(w.comparison.rail.get().is_some());
        });
        cx.update(|_, cx| Settings::set_with(cx, "compactMode", true.into(), false));
        cx.dispatch_action(CloseTab);
        let compact_top = view.update(cx, |w, cx| {
            assert!(w.is_blank_page(cx));
            assert!(w.comparison.rail.get().is_none());
            w.outline_ui.bounds.get().unwrap().top()
        });
        for key in ["b", "c", "shift-enter", "d"] {
            cx.simulate_keystrokes(key);
            view.update(cx, |w, cx| {
                assert!(w.comparison.rail.get().is_none(), "首段输入 {key} 后不显示标签和加号");
                assert!(!w.tab().unwrap().document.read(cx).has_tab_title());
            });
        }
        cx.simulate_keystrokes("enter");
        view.update(cx, |w, cx| {
            assert!(w.comparison.rail.get().is_some());
            assert_eq!(w.outline_ui.bounds.get().unwrap().top(), compact_top);
            assert_eq!(w.tab().unwrap().document.read(cx).tab_title(cx), "bc");
        });
        cx.dispatch_action(crate::editor::Undo);
        view.update(cx, |w, _| assert!(w.comparison.rail.get().is_some()));
    }

    #[test]
    fn backspace_at_document_start_does_not_show_a_notice() {
        let Some(mut app) = isolated_workspace_app() else { return; };
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(Vec::new()), window.bounds(), window, cx)
        });
        cx.run_until_parked();
        cx.dispatch_action(NewFile);
        cx.simulate_keystrokes("a backspace");
        let revision = view.update(cx, |w, cx| {
            let status = w.tab().unwrap().document.read(cx).status();
            assert_eq!(status.byte_length, 0);
            status.revision
        });
        cx.simulate_keystrokes("backspace");
        view.update(cx, |w, cx| {
            assert_eq!(w.tab().unwrap().document.read(cx).status().revision, revision);
            assert!(w.failure_notice.is_none() && w.toast.is_none(), "{:?}", w.last_notice);
        });
    }

    #[test]
    fn draft_tab_title_updates_when_switching_away_without_enter() {
        let Some(mut app) = isolated_workspace_app() else { return; };
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(Vec::new()), window.bounds(), window, cx)
        });
        cx.run_until_parked();
        cx.dispatch_action(NewFile);
        cx.dispatch_action(NewFile);
        cx.simulate_keystrokes("a");
        let (draft, key, revision) = view.update(cx, |w, cx| {
            assert_eq!(w.tabs.len(), 2);
            let tab = w.tab().unwrap();
            assert!(!tab.document.read(cx).has_tab_title());
            (tab.document.clone(), tab.key, tab.document.read(cx).status().revision)
        });
        cx.dispatch_action(PrevTab);
        view.update(cx, |w, cx| {
            assert_ne!(w.tab().unwrap().key, key);
            assert!(!w.document().unwrap().read(cx).has_tab_title());
            assert_eq!(draft.read(cx).tab_title(cx), "a");
            assert_eq!(draft.read(cx).status().revision, revision);
            assert!(draft.read(cx).path().is_none());
            assert_eq!(w.layout_snapshot(cx).documents[&key].tab_title(cx), "a");
        });
        cx.dispatch_action(NextTab);
        cx.simulate_keystrokes("b");
        view.update(cx, |_, cx| assert_eq!(draft.read(cx).tab_title(cx), "a"));
        cx.dispatch_action(NewFile);
        view.update(cx, |_, cx| assert_eq!(draft.read(cx).tab_title(cx), "ab"));
    }

    #[test]
    fn draft_tab_title_updates_on_return_to_home() {
        let Some(mut app) = isolated_workspace_app() else { return; };
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(Vec::new()), window.bounds(), window, cx)
        });
        cx.run_until_parked();
        cx.dispatch_action(NewFile);
        cx.simulate_keystrokes("a");
        let draft = view.update(cx, |w, cx| {
            let doc = w.document().unwrap();
            assert!(!doc.read(cx).has_tab_title());
            doc
        });
        cx.dispatch_action(ShowHome);
        view.update(cx, |w, cx| {
            assert!(w.home_visible);
            assert_eq!(draft.read(cx).tab_title(cx), "a");
            assert!(draft.read(cx).is_dirty(cx));
        });
    }

    #[test]
    fn draft_tab_title_survives_quit_and_recovers_old_empty_cache() {
        let Some(mut app) = isolated_workspace_app() else { return; };
        // 前一进程完全退出并释放会话后，再从同一个隔离目录启动。
        let writing = std::env::var_os("NOMO_DRAFT_TITLE_WRITER").is_some();
        if !writing {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env("NOMO_DRAFT_TITLE_WRITER", "1").status().unwrap();
            assert!(result.success());
            let path = crate::settings::config_path().unwrap().with_file_name("gpui-tab-layouts-v1.json");
            let mut book: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let docs = book["windows"][0]["documents"].as_object_mut().unwrap();
            assert_eq!(docs.len(), 2);
            let mut titles = Vec::new();
            for doc in docs.values_mut() {
                let cache = &mut doc["draft_title"];
                titles.push(cache["title"]["text"].as_str().unwrap().to_owned());
                // 旧版可能把没换段的单行草稿记为“已查过，无标题”。
                cache["title"] = serde_json::Value::Null;
            }
            titles.sort();
            assert_eq!(titles, ["a", "b"]);
            std::fs::write(&path, serde_json::to_vec(&book).unwrap()).unwrap();
        }
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(Vec::new()), window.bounds(), window, cx)
        });
        cx.run_until_parked();
        if writing {
            for key in ["a", "b"] {
                cx.dispatch_action(NewFile);
                cx.simulate_keystrokes(key);
            }
            cx.update(|win, cx| view.update(cx, |w, cx| { w.request_quit(win, cx); }));
            return;
        }
        view.update(cx, |w, cx| {
            assert_eq!(w.tabs.len(), 1);
            assert_eq!(w.unloaded_tabs().count(), 1);
            assert_eq!(w.document().unwrap().read(cx).tab_title(cx), "b");
            let layout = w.layout_snapshot(cx);
            let titles: Vec<_> = layout.items.iter().map(|item| layout.documents[&item.first()].tab_title(cx)).collect();
            assert_eq!(titles, ["a", "b"]);
        });
        cx.dispatch_action(PrevTab);
        view.update(cx, |w, cx| {
            let draft = w.document().unwrap();
            let host = draft.read(cx);
            assert_eq!(host.tab_title(cx), "a");
            assert_eq!(host.status().byte_length, 1);
            assert_eq!(host.port().read_window(host.status().revision, 0..1).unwrap().text, "a");
            // 恢复以当前正文为起点。补取标题本身不能产生一笔可撤销的编辑。
            assert!(!host.status().can_undo && !host.status().can_redo);
        });
        cx.simulate_keystrokes("c");
        view.update(cx, |w, cx| assert!(w.document().unwrap().read(cx).status().can_undo));
        cx.dispatch_action(crate::editor::Undo);
        view.update(cx, |w, cx| {
            let draft = w.document().unwrap();
            let host = draft.read(cx);
            assert_eq!(host.status().byte_length, 1);
            assert_eq!(host.port().read_window(host.status().revision, 0..1).unwrap().text, "a");
            assert!(host.status().can_redo);
        });
    }

    #[test]
    fn issue239_restores_old_draft_titles_before_loading_background_tabs() {
        let Some(mut app) = isolated_workspace_app() else { return; };
        let root = std::path::PathBuf::from(std::env::var_os("NOMO_DATA_DIR").unwrap());
        std::fs::create_dir(root.join("drafts")).unwrap();
        std::fs::write(root.join("drafts/file.md"), format!("# 文件草稿\n\n{}", "字".repeat(4096))).unwrap();
        let config = serde_json::json!({"workspace":{"settings":{"main":{
            "activeTabId":"active", "tabs":[
                {"id":"inline", "markdown":"**内嵌**草稿\n\n正文", "dirty":true},
                {"id":"file", "draftId":"file", "dirty":true},
                {"id":"single", "markdown":"# **单行**草稿", "dirty":true},
                {"id":"active", "markdown":"活动草稿\n\n正文", "dirty":true}
            ]
        }}}});
        std::fs::write(root.join("config.json"), config.to_string()).unwrap();
        let (view, cx) = app.add_window_view(|window, cx| {
            Workspace::new(WindowStart::Open(Vec::new()), window.bounds(), window, cx)
        });
        cx.run_until_parked();
        view.update(cx, |w, cx| {
            assert_eq!(w.tabs.len(), 1);
            assert_eq!(w.tab().unwrap().document.read(cx).tab_title(cx), "活动草稿");
            assert_eq!(w.unloaded_tabs().count(), 3);
            let saved = w.layout_snapshot(cx);
            let encoded = serde_json::to_vec(&saved).unwrap();
            let restored: super::super::layout::SavedLayout = serde_json::from_slice(&encoded).unwrap();
            let titles: Vec<_> = restored.items.iter().map(|item| restored.documents[&item.first()].tab_title(cx)).collect();
            assert_eq!(titles, ["内嵌草稿", "文件草稿", "单行草稿", "活动草稿"]);
        });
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
