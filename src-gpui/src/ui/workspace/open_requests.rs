//! 打开意图只持有有界路径与目标身份；批量请求串行收尾，正文仍由原会话加载。
use super::*;
use std::collections::VecDeque;

const MAX_PENDING_OPENS: usize = 64;

// 撤销到零字节的草稿仍可能重做，已有路径的空文件也不是占位页。
pub(super) fn pristine_blank(status: &crate::text_document::markdown_session::MarkdownStatus) -> bool {
    status.path.is_none() && status.byte_length == 0 && !status.dirty && !status.editing_locked
        && !status.can_undo && !status.can_redo && !status.has_reviews && !status.has_derived_edits
}

#[derive(Clone, Default)]
pub(super) struct OpenRequest {
    pub path: Option<PathBuf>,
    pub preview: bool,
    pub anchor: Option<String>,
    pub choose_window: bool,
    pub new_window: bool,
    /// 系统打开请求在确定目标后才唤醒窗口；应用内操作沿用已有焦点。
    pub reveal_target: bool,
    /// 系统指定的文件可以更新自动推导的根目录。窗口选择和唤醒不会改变这个意图。
    pub external: bool,
    /// 主页目录入口必须先遵循窗口偏好，不能被空窗口或已有工作区复用短路。
    pub home_folder: bool,
    /// 从文件树打开上级时，只带上一级子目录名，等目标根路径规范化后再定位。
    pub folder_child: Option<std::ffi::OsString>,
    pub home_file_root: Option<PathBuf>,
    pub newly_created: bool,
    pub document_only: bool,
    /// 只有小窗文件选择器发起的打开请求可在当前 Mini 会话内切换。
    pub mini_file: bool,
    pub favorite_folder: bool,
    pub check_record: Option<home::EntryKind>,
    pub generation: u64,
    pub search_jump: Option<super::global_search::Jump>,
}

fn parent_request(root: &Path, parent: PathBuf) -> Option<OpenRequest> {
    if parent.as_os_str().is_empty()
        || (crate::webdav::is_remote(root) && !parent.ancestors().any(crate::webdav::is_root))
    { return None; }
    let std::path::Component::Normal(child) = root.strip_prefix(&parent).ok()?.components().next()? else { return None; };
    Some(OpenRequest {
        folder_child: Some(child.to_owned()), path: Some(parent), choose_window: true,
        check_record: Some(home::EntryKind::Folder), ..Default::default()
    })
}

#[derive(Clone, Default)]
pub(super) struct AfterOpen {
    pub replace_blank: Option<u64>,
    pub anchor: Option<String>,
    pub selection: Option<crate::nomo_mark::protocol::DocumentSelection>,
    pub save_as: bool,
    pub record_recent: bool,
}

#[derive(Default)]
pub(super) struct OpenRequests {
    pub generation: u64,
    pub pending: VecDeque<OpenRequest>,
    pub fallback_tab: Option<u64>,
    /// 仅当前打开意图的目标可以换根，组合标签的另一侧和失败后的回退项不能代替它。
    pub external_target: Option<PathBuf>,
    pub awaiting_window: bool,
    pub(super) layout_prompt_pending: bool,
    pub checking_record: Option<Task<()>>,
}

impl Workspace {
    pub(super) fn open_parent_folder(&mut self, parent: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.tree.as_ref().and_then(|tree| parent_request(&tree.root, parent)) else { return; };
        self.open_batch([request], window, cx);
    }

    pub(super) fn replaceable_blank(&self, cx: &App) -> Option<u64> {
        let tab = self.tabs.get(self.active)?;
        if self.home_visible && !tab.defer_tab { return None; }
        let host = tab.document.read(cx);
        (pristine_blank(host.status())
            && self.comparison.item(tab.key) == Some(TabItem::Single(tab.key))
            && !self.mini.active() && !self.closing_window && !self.folder_open_pending()
            && self.comparison.closing.is_none() && !self.close_prompt
            && !self.pending_saves.iter().any(|save| save.document == tab.document)
            && !self.review_ui.has_draft(&tab.document)
            && !host.is_dirty(cx) && !host.has_composition(cx) && host.ready(cx).is_ok())
            .then_some(tab.key)
    }

    // 到这里文件与视图都已就绪。加载期间若切过标签或有新输入，保留旧页和历史。
    pub(super) fn replace_blank_after_open(&mut self, blank: u64, key: u64, cx: &mut Context<Self>) {
        if self.replaceable_blank(cx) != Some(blank) || blank == key
            || self.comparison.item(key) != Some(TabItem::Single(key)) { return; }
        let Some(document) = self.host_for(blank) else { return; };
        self.cancel_export_for(&document);
        if let Err(error) = document.update(cx, |host, cx| host.close_document(false, cx)) {
            self.failure_notice = Some(error.to_string().into());
            return;
        }
        if let Some(pos) = self.remove_closed_tab(&document, false, cx) {
            move_into_blank_slot(&mut self.comparison.items, key, pos);
        }
        if let Some(index) = self.tab_index(key) {
            self.surface.clear();
            self.tabs[index].enter_started = None;
            self.tabs[index].active_color = ScalarMotion::settled(true);
        }
    }

    pub(super) fn open_record(&mut self, path: &Path, directory: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.open_batch([OpenRequest {
            path: Some(path.to_path_buf()),
            choose_window: true,
            home_folder: directory && self.home_visible,
            document_only: !directory,
            check_record: Some(if directory { home::EntryKind::Folder } else { home::EntryKind::File }),
            ..Default::default()
        }], window, cx);
    }

    pub(super) fn next_open_intent(&mut self) -> u64 {
        self.search_destination = None;
        self.open_requests.external_target = None;
        self.explorer.clear_folder_reveal();
        self.open_requests.generation = self.open_requests.generation.wrapping_add(1);
        self.open_requests.generation
    }

    pub fn open_paths(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_prompt() {
            // 当前对话框阻塞打开队列，需要先让用户能处理它。
            self.reveal_window(window, cx);
        }
        let requests = paths.into_iter().map(|path| OpenRequest {
            path: Some(path),
            choose_window: true,
            reveal_target: true,
            external: true,
            ..Default::default()
        });
        self.open_batch(requests, window, cx);
    }

    pub(crate) fn open_dropped_documents(
        paths: &gpui::ExternalPaths,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Some(workspace) = window.root::<Self>().flatten() else { return false; };
        let documents: Vec<_> = paths.paths().iter()
            .filter(|path| path.is_absolute() && crate::ui::file_tree::supported_document(path))
            .take(MAX_PENDING_OPENS + 1)
            .cloned()
            .collect();
        if documents.is_empty() { return false; }

        // 编辑器也处理外部落点，打开前先释放其事件回调的可变借用。
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                let requests = documents.into_iter().map(|path| OpenRequest {
                    path: Some(path),
                    document_only: true,
                    ..Default::default()
                });
                workspace.open_batch(requests, window, cx);
            });
        });
        true
    }

    pub(super) fn open_batch(
        &mut self,
        requests: impl IntoIterator<Item = OpenRequest>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_tree_click.take();
        self.deferred_open = None;
        for request in requests {
            self.enqueue_open_request(request, cx);
        }
        self.drain_open_requests(window, cx);
    }

    pub(super) fn enqueue_open(&mut self, path: Option<PathBuf>, preview: bool, anchor: Option<String>, choose_window: bool, cx: &mut Context<Self>) {
        self.enqueue_open_request(OpenRequest { path, preview, anchor, choose_window, ..Default::default() }, cx);
    }

    pub(super) fn enqueue_open_request(&mut self, mut request: OpenRequest, cx: &mut Context<Self>) {
        if self.open_requests.pending.len() >= MAX_PENDING_OPENS
            || request.path.as_ref().is_some_and(|path| path.as_os_str().len() > 32 * 1024)
            || request.anchor.as_ref().is_some_and(|anchor| anchor.len() > 8192)
        {
            self.failure_notice = Some(crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_text("open.queueFull").into());
            cx.notify();
            return;
        }
        if self.waiting_library_close { self.waiting_library_close = false; self.cancel_close(cx); }
        if request.preview && !cx.global::<Settings>().bool("filePreviewEnabled") {
            request.preview = false;
        }
        // 第二击可能晚于单击计时器。队列要等加载结束才会继续，先将同一路径的请求升级为固定打开。
        if !request.preview && let Some(path) = &request.path
            && let Some(opening) = self.opening.iter_mut().find(|open| open.path.as_ref() == Some(path)) {
            opening.preview = false;
        }
        self.cancel_preview_opens(request.path.as_deref());
        // 连续单击预览可合并；显式多选、新建和固定打开都必须保留。
        self.open_requests.pending.retain(|request| !request.preview);
        request.generation = self.next_open_intent();
        if request.mini_file { self.mini.mark_open(request.generation); }
        self.open_requests.pending.push_back(request);
    }

    pub(super) fn drain_open_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.startup == Startup::WaitingForLayout {
            if self.startup_layout_loading(cx) || self.tab_interaction_busy(window) { return; }
            self.startup = Startup::Opening;
            self.restore_startup_layout(window, cx);
        }
        // 副窗登记保存的文档后，系统打开请求才能正确复用原窗口。
        if self.open_requests.awaiting_window { return; }
        if self.open_requests.checking_record.is_some() || !self.opening.is_empty() || self.pending_document_transition.is_some()
            || self.application_dialogs.busy || window.has_active_prompt() || self.closing_window
            || self.folder_open_pending()
        { return; }
        while let Some(next) = self.open_requests.pending.front() {
            if let (Some(kind), Some(path)) = (next.check_record, &next.path) {
                self.check_record_access(kind, path.clone(), next.generation, window, cx);
                return;
            }
            if let Some(document)=self.document() {
                if !self.prepare_document_transition(&document,false,window,cx,|workspace,window,cx|workspace.drain_open_requests(window,cx)) {
                    if self.pending_document_transition.is_none() {self.open_requests.pending.pop_front();}
                    return;
                }
            }
            let request=self.open_requests.pending.pop_front().expect("pending open");
            if request.mini_file && request.generation != self.open_requests.generation { continue; }
            self.route_open_request(request, window, cx);
            if self.open_requests.awaiting_window { return; }
            if !self.opening.is_empty() || self.pending_document_transition.is_some()
                || self.application_dialogs.busy || window.has_active_prompt() || self.folder_open_pending() { break; }
        }
        if self.open_requests.pending.is_empty() && self.opening.is_empty() && !self.application_dialogs.busy
            && let Some(key) = self.open_requests.fallback_tab.take()
            && self.tabs.is_empty() && let Some(item) = self.comparison.item(key)
        {
            self.load_saved_item(item, window, cx);
        }
        self.finish_startup(cx);
        // 先恢复原来的标签与编辑焦点，避免弹窗结束后把焦点还给空工作区。
        if self.open_requests.layout_prompt_pending && self.startup == Startup::Ready
            && self.opening.is_empty() && self.open_requests.pending.is_empty()
            && self.pending_document_transition.is_none() && !self.tab_interaction_busy(window)
        {
            self.open_requests.layout_prompt_pending = false;
            self.choose_initial_layout(window, cx);
        }
    }

    fn check_record_access(&mut self, kind: home::EntryKind, path: PathBuf, generation: u64, window: &mut Window, cx: &mut Context<Self>) {
        let check = cx.background_executor().spawn(async move {
            let result = kind.check_access(&path);
            (path, result)
        });
        self.open_requests.checking_record = Some(cx.spawn_in(window, async move |this, cx| {
            let (path, result) = check.await;
            let _ = this.update_in(cx, |workspace, window, cx| {
                workspace.open_requests.checking_record = None;
                // 排队期间入口可能被移动、移除或由另一个请求替代。
                if let Some(next) = workspace.open_requests.pending.front_mut().filter(|next|
                    next.generation == generation && next.path.as_ref() == Some(&path)) {
                    match result {
                        Ok(()) => {
                            next.check_record = None;
                            if workspace.home_visible && kind == home::EntryKind::File {
                                next.home_file_root = workspace.home.read(cx).root_for_file(&path);
                            }
                        }
                        Err(message) => {
                            workspace.open_requests.pending.pop_front();
                            if workspace.home_visible && !crate::webdav::is_remote(&path) {
                                workspace.home.update(cx, |home, cx| home.missing(message, path, kind == home::EntryKind::Folder, window, cx));
                            } else {
                                workspace.failure_notice = Some(message.render(ToolbarLocale::current(cx)).into());
                            }
                            cx.notify();
                        }
                    }
                }
                workspace.drain_open_requests(window, cx);
            });
        }));
    }

    /// 独立小窗只承载已移交的文档。新文件交给普通工作区，沿用打开队列和窗口偏好。
    pub(super) fn forward_mini_open(&mut self, origin: mini::MiniOrigin, request: OpenRequest, window: &Window, cx: &mut Context<Self>) {
        let current = window.window_handle();
        let target = std::iter::once(gpui::AnyWindowHandle::from(origin.window)).chain(cx.windows())
            .filter(|handle| *handle != current)
            .filter_map(|handle| handle.downcast::<Workspace>())
            .find(|handle| handle.read(cx).is_ok_and(|w| w.mini.origin().is_none() && !w.closing_window));
        let Some(target) = target else {
            // 仅剩独立 Mini 时，后续请求排队复用同一个普通窗口。
            self.open_requests.awaiting_window = true;
            let opening = crate::open_workspace_window(WindowStart::Restored, None, true, cx);
            cx.spawn_in(window, async move |this, cx| {
                let result = match opening.await {
                    Ok(target) => target.update(cx, |w, win, cx| {
                        w.reveal_window(win, cx);
                        w.open_batch([request], win, cx);
                    }),
                    Err(error) => Err(error),
                };
                let _ = this.update_in(cx, |w, window, cx| {
                    w.open_requests.awaiting_window = false;
                    if let Err(error) = result {
                        w.failure_notice = Some(error.to_string().into());
                        cx.notify();
                    }
                    w.drain_open_requests(window, cx);
                });
            }).detach();
            return;
        };
        if let Err(error) = target.update(cx, |w, win, cx| {
            w.reveal_window(win, cx);
            w.open_batch([request], win, cx);
        }) {
            self.failure_notice = Some(error.to_string().into());
            cx.notify();
        }
    }

    pub(super) fn open_request_here(&mut self, mut request: OpenRequest, window: &mut Window, cx: &mut Context<Self>) {
        if request.reveal_target && request.generation == self.open_requests.generation {
            self.reveal_window(window, cx);
        }
        if let Some(root) = request.home_file_root.take()
            && self.tree.as_ref().is_none_or(|tree| tree.root != root)
        {
            request.choose_window = false;
            self.open_folder_workspace(root, None, Some(request), window, cx);
            return;
        }
        if request.path.is_some() {
            self.open_path_now(request, window, cx);
        } else if self.is_blank_page(cx) && self.replaceable_blank(cx).is_some() {
            // 主动新建只把当前白纸变为一张可关闭的标签，连续新建仍逐张添加。
            self.tabs[self.active].defer_tab = false;
            self.activate_after_open(self.active, request.generation, AfterOpen::default(), window, cx);
        } else {
            self.open_document_from(None, false, None, application_dialogs::OpenSource::File, request.generation, window, cx);
        }
    }

    /// 跨窗口复用同时覆盖已挂载标签和正在加载的文件，防止第二个 owner 竞争同一会话。
    pub(super) fn reuse_open_document(&mut self, request: &OpenRequest, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(path) = &request.path else { return false; };
        let foreground=request.generation==self.open_requests.generation;
        let current = window.window_handle();
        for handle in cx.windows().into_iter().filter_map(|handle| handle.downcast::<Workspace>()) {
            if gpui::AnyWindowHandle::from(handle) == current { continue; }
            let request = request.clone();
            let reused = handle.update(cx, |target, target_window, cx| {
                let index = target.tabs.iter().position(|tab| tab.document.read(cx).path().as_ref() == Some(path));
                let loading = target.opening.iter().any(|opening| opening.path.as_ref() == Some(path));
                let saved=target.saved_path_key(path);
                if index.is_none() && !loading && saved.is_none() { return false; }
                if !foreground {return true;}
                let generation = target.next_open_intent();
                if let Some(jump) = &request.search_jump { target.search_destination = Some((generation, jump.clone())); }
                if request.external { target.open_requests.external_target = Some(path.clone()); }
                if let Some(key) = saved {
                    target.open_saved_member_at(key, generation, request.anchor, request.search_jump, target_window, cx);
                } else if let Some(index) = index {
                    if !request.preview { target.tabs[index].preview = false; }
                    target.activate_after_open(index, generation, AfterOpen { anchor: request.anchor, record_recent: true, ..Default::default() }, target_window, cx);
                } else if let Some(opening) = target.opening.iter_mut().find(|opening| opening.path.as_ref() == Some(path) && opening.request.check().is_ok()) {
                    opening.generation = generation;
                    opening.preview &= request.preview;
                    if request.anchor.is_some() { opening.anchor = request.anchor; }
                } else {
                    target.enqueue_open_request(OpenRequest { choose_window: false, reveal_target: false, ..request }, cx);
                }
                target.reveal_window(target_window, cx);
                true
            }).unwrap_or(false);
            if reused { return true; }
        }
        false
    }
}

fn move_into_blank_slot(items: &mut Vec<TabItem>, key: u64, pos: usize) {
    if let Some(from) = items.iter().position(|item| *item == TabItem::Single(key)) {
        let item = items.remove(from);
        items.insert(pos.min(items.len()), item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nomo_mark::protocol::{DocumentSelection, DocumentTransaction, SourceEdit};

    #[test]
    fn parent_folder_request_reveals_only_the_first_child() {
        let parent = PathBuf::from("文稿");
        let root = parent.join("随笔").join("旅行手记");
        let request = parent_request(&root, parent.clone()).unwrap();
        assert_eq!(request.path.as_deref(), Some(parent.as_path()));
        assert_eq!(request.folder_child.as_deref(), Some(std::ffi::OsStr::new("随笔")));
        assert!(request.choose_window && !request.home_folder);
        assert!(matches!(request.check_record, Some(home::EntryKind::Folder)));
        assert!(parent_request(&root, root.clone()).is_none());
        assert!(parent_request(&root, parent.join("其他")).is_none());
    }

    #[test]
    fn parent_folder_request_stops_at_the_webdav_mount() {
        let mount = crate::webdav::Config {
            address: "https://example.invalid/dav/".into(), root: "文稿".into(), ..Default::default()
        }.workspace().unwrap();
        let root = mount.join("随笔").join("旅行手记");
        assert!(parent_request(&root, mount.clone()).is_some());
        assert!(parent_request(&root, mount.parent().unwrap().to_owned()).is_none());
    }

    #[test]
    fn file_replaces_only_a_pristine_untitled_document() {
        let dir = tempfile::tempdir().unwrap();
        let port = NativeWindowPort::open(dir.path().join("sessions"), "draft".into(), None, Some(String::new())).unwrap();
        let clean = port.status().unwrap();
        assert!(pristine_blank(&clean));
        let mut changed = clean.clone();
        changed.path = Some("empty.md".into());
        assert!(!pristine_blank(&changed));
        changed = clean.clone();
        changed.has_reviews = true;
        assert!(!pristine_blank(&changed));
        changed = clean.clone();
        changed.dirty = true;
        assert!(!pristine_blank(&changed));
        changed = clean.clone();
        changed.byte_length = 1;
        assert!(!pristine_blank(&changed));
        let revision = port.submit(DocumentTransaction {
            base_revision: clean.revision, operation_id: "type".into(), history_group_id: "type".into(),
            edits: vec![SourceEdit { from_byte: 0, to_byte: 0, inserted_text: " ".into() }],
            selection_before: DocumentSelection::caret(0), selection_after: DocumentSelection::caret(1),
            template_update: None,
        }).unwrap();
        assert!(!pristine_blank(&port.status().unwrap()));
        let (revision, _) = port.history(revision, false).unwrap();
        let undone = port.status().unwrap();
        assert_eq!(undone.byte_length, 0);
        assert!(undone.can_redo);
        assert!(!pristine_blank(&undone));
        port.history(revision, true).unwrap();
        assert_eq!(port.status().unwrap().byte_length, 1);
        port.close(true).unwrap();
    }

    #[test]
    fn replacement_occupies_the_same_tab_slot_without_reordering_neighbours() {
        use TabItem::Single;
        let mut items = vec![Single(1), Single(3), Single(4)];
        move_into_blank_slot(&mut items, 4, 1);
        assert_eq!(items, [Single(1), Single(4), Single(3)]);
        let mut only = vec![Single(4)];
        move_into_blank_slot(&mut only, 4, 0);
        assert_eq!(only, [Single(4)]);
    }
}
