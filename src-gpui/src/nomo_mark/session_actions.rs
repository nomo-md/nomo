//! 真实文件宿主的平台连接：后台读取、全局选区/剪贴板、历史、定位和回收门禁。
//! 控件只接收 LoadedWindow；此处是文档服务调用方，不给控件提供反向全文读取能力。
use super::*;
use crate::nomo_mark::commands;
use crate::nomo_mark::parse::{ParsedWindow, PreparedWindow};
use crate::nomo_mark::session_window::{LoadedWindow, WindowRequest};
use crate::nomo_mark::viewport_model::Group;
#[cfg(feature = "nomo-mark-demo")]
use std::path::PathBuf;

pub(super) fn outline_heading_caret(mode: ViewMode, parsed: &ParsedWindow, byte: u64, total: u64) -> Option<DocumentSelection> {
    use pulldown_cmark::{Event, Tag, TagEnd};
    let base = parsed.identity.from_byte;
    let local = usize::try_from(byte.checked_sub(base)?).ok()?;
    let tail = parsed.source.get(local..)?;
    if mode == ViewMode::Semantic {
        let mut events = parsed.events.iter();
        if events.find(|(event, range)| {
            matches!(event, Event::Start(Tag::Heading { .. })) && commands::line_start(&parsed.source, range.start) == local
        }).is_some() {
            // 保留行内格式的结束标记，光标落在 Setext 下划线或 ATX 收尾井号之前。
            if let Some(end) = events.take_while(|(event, _)| !matches!(event, Event::End(TagEnd::Heading(_))))
                .map(|(_, range)| range.end).max() {
                return Some(DocumentSelection::caret(base + end as u64));
            }
        }
    }
    let line_end = tail.find(['\r', '\n']).or_else(|| (parsed.identity.to_byte == total).then_some(tail.len()))?;
    Some(DocumentSelection::caret(byte + line_end as u64))
}

#[derive(Default)]
pub(super) struct HistoryRequests {
    running: bool,
    pub(super) during_save: bool,
    // 只存还没执行的快捷键，不复制正文、选区或历史记录。
    pub(super) pending: std::collections::VecDeque<bool>,
}

impl Drop for DocumentHost {
    fn drop(&mut self) {
        self.request.cancel();
        if !self.closed {
            // 意外释放保留恢复数据；正常关闭由 Workspace 显式 close。
            let _ = self.port.manager.detach(&self.port.owner, &self.port.document_id);
        }
    }
}
impl DocumentHost {
    pub(super) fn ready_for_session_action(&mut self, cx: &mut Context<Self>) -> bool {
        if self.hidden || self.closed || self.navigating || self.saving || self.close_prompt {
            return false;
        }
        if let Err(error) = self.control.read(cx).prepare_unmount() {
            self.message = error.to_string();
            cx.notify();
            return false;
        }
        true
    }
    pub(super) fn begin_session_action(&mut self, cx: &mut Context<Self>) -> WindowRequest {
        self.pause_viewport(cx);
        self.request.cancel();
        self.request = WindowRequest::default();
        self.navigating = true;
        self.control.update(cx, |v, _| v.host.set_readonly(true));
        self.message = "正在准备原版会话窗口…".into();
        cx.notify();
        self.request.clone()
    }
    pub(super) fn install(
        &mut self,
        loaded: LoadedWindow,
        selection: Option<DocumentSelection>,
        cx: &mut Context<Self>,
    ) -> Result<(), ControlError> {
        self.install_window(loaded, selection, false, cx)
    }

    pub(super) fn install_window(
        &mut self, loaded: LoadedWindow, selection: Option<DocumentSelection>, keep_groups: bool, cx: &mut Context<Self>,
    ) -> Result<(), ControlError> {
        let generation = self.control.read(cx).host.parsed.identity.view_generation + 1;
        let at = loaded.input.from_byte;
        let selection = selection.map(|mut selection| {
            // 全选的两个端点已知，撤销整篇替换时允许文末仍在尚未装载的片段。
            if loaded.total_bytes > 0 && selection.range() == (0..loaded.total_bytes) {
                return selection;
            }
            // 其他全局锚点可留在屏外；活动端必须在新窗口的真实 UTF-8 / CRLF 边界。
            let raw = selection.head_byte.clamp(at, loaded.input.to_byte).saturating_sub(at) as usize;
            let head = crate::text_boundary::floor(&loaded.input.text, raw);
            if selection.anchor_byte == selection.head_byte {
                selection.anchor_byte = at + head as u64;
            }
            selection.head_byte = at + head as u64;
            selection
        });
        self.total_bytes = loaded.total_bytes;
        let windowed = self.production;
        self.control.update(cx, |v, cx| {
            v.update_window(loaded.input, generation, loaded.context, cx)?;
            v.windowed_navigation = windowed;
            v.host.set_readonly(false);
            v.restore_session_selection(selection.unwrap_or(DocumentSelection::caret(at)), cx);
            Ok::<_, ControlError>(())
        })?;
        self.panes[self.active_pane].stale = false;
        self.panes[self.active_pane].load_error = None;
        if keep_groups {
            self.pause_pane(self.active_pane, cx);
            self.schedule_pane(self.active_pane, 16, cx);
        } else {
            self.panes[self.active_pane].scroll.set_offset(gpui::point(px(0.0), px(0.0)));
            self.reset_viewport(cx);
        }
        self.focus_pending = true;
        self.panes[self.active_pane].reveal_selection = true;
        self.message = format!("原版窗口会话 · 索引代数 {}", loaded.index.index_generation);
        self.document_changed(cx);
        self.selection_changed(true, cx);
        Ok(())
    }
    pub(super) fn action_failed(&mut self, error: ControlError, cx: &mut Context<Self>) {
        if error == ControlError::Stale && self.closed { return; }
        // 历史/全局编辑可能已提交、但后续片段尚不可提供。旧视图必须继续只读。
        let status = self.port.status().ok();
        let current = status.as_ref().map(|s| s.revision);
        let stale = self.panes[self.active_pane].stale
            || current != Some(self.control.read(cx).host.parsed.identity.revision);
        self.panes[self.active_pane].stale = stale;
        self.control.update(cx, |v, _| {
            v.host.set_readonly(stale)
        });
        self.document_changed(cx);
        if self.production && (error == ControlError::Stale || stale && error == ControlError::IndexPending) {
            if let Some(status) = status {
                self.total_bytes = status.byte_length;
                self.panes[self.active_pane].load_error = None;
                self.panes[self.active_pane].viewport.dirty = true;
                if stale {
                    // 提交可能已成功，只重取窗口；恢复会话中的落点，不重复执行编辑。
                    if let Some(selection) = status.selection {
                        self.control.update(cx, |view, cx| view.restore_selection(DocumentSelection {
                            anchor_byte: selection.anchor_byte, head_byte: selection.head_byte,
                        }, cx));
                    }
                    self.panes[self.active_pane].reveal_selection = true;
                }
                self.schedule_viewport(crate::nomo_mark::session_window::policy().quiet_ms, cx);
                cx.notify();
                return;
            }
        }
        self.panes[self.active_pane].load_error = Some(error.to_string());
        self.report(error, cx);
        self.schedule_viewport(16,cx);
    }
    pub(super) fn rewindow_if_needed(&mut self, cx: &mut Context<Self>) -> bool {
        let view = self.control.read(cx);
        if view.host.parsed.context.embedded_line || view.host.parsed.source.len() <= crate::text_document::MAX_EXTENDED_BYTES
            || view.prepare_unmount().is_err() || self.navigating || self.saving || self.hidden
        { return false; }
        let selection = view.host.selection;
        self.load_at(selection.head_byte, Some(selection), cx);
        true
    }
    /// 确认队列中的大编辑只写会话；正文提交与后续窗口加载分别处理失败。
    pub(super) fn submit_rewindow(&mut self, source: Entity<NomoMark>, transaction: DocumentTransaction, cx: &mut Context<Self>) {
        // 固定片段样本变大时按需使用同一会话的连续窗口，仍保留开发外壳。
        self.production = true;
        let request = self.begin_session_action(cx);
        let operation = transaction.operation_id.clone();
        let view = source.read(cx);
        let id = &view.host.parsed.identity;
        let range = transaction.selection_before.range();
        let repair = view.effective_mode() == ViewMode::Semantic && transaction.template_update.is_none()
            && (range.start < id.from_byte || range.end > id.to_byte);
        let total = self.total_bytes;
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            let mut tx = transaction;
            if repair && let [edit] = tx.edits.as_mut_slice() && edit.from_byte == range.start && edit.to_byte == range.end {
                super::super::semantic_selection::balance_session_cut(&port, tx.base_revision, total, &request, edit, &mut tx.selection_after)?;
            }
            let selection = tx.selection_after;
            let revision = port.submit(tx)?;
            let loaded = port.load_nearby_group(revision, selection.head_byte, &request);
            Ok::<_, ControlError>((revision, selection, loaded))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                host.navigating = false;
                match result {
                    Ok((revision, selection, loaded)) => {
                        if let Err(error) = source.update(cx, |view, cx| view.acknowledge(&operation, revision, cx)) {
                            source.update(cx, |view, cx| view.fail(error.to_string(), cx));
                            return;
                        }
                        host.document_changed(cx);
                        host.panes[host.active_pane].stale = true;
                        if let Err(error) = loaded.and_then(|loaded| host.install(loaded, Some(selection), cx)) {
                            host.action_failed(error, cx);
                        }
                    }
                    Err(error) => source.update(cx, |view, cx| view.fail(error.to_string(), cx)),
                }
                cx.notify();
            });
        }).detach();
    }
    pub(super) fn load_at(
        &mut self,
        byte: u64,
        selection: Option<DocumentSelection>,
        cx: &mut Context<Self>,
    ) {
        self.load_at_focused(byte, selection, true, cx);
    }
    pub(super) fn navigate_outline_window(&mut self, byte: u64, revision: u64, cx: &mut Context<Self>) {
        if self.status().revision != revision || !self.ready_for_session_action(cx) { return; }
        let mode = self.panes[self.active_pane].mode;
        let request = self.begin_session_action(cx);
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            let mut loaded = port.load_group(revision, byte, None, &request)?;
            let parsed = ParsedWindow::parse(loaded.input.clone(), "outline-heading", 0, loaded.context)?;
            let selection = outline_heading_caret(mode, &parsed, byte, loaded.total_bytes)
                .ok_or_else(|| ControlError::NeedsContext("标题行超出当前窗口，无法安全定位行末。".into()))?;
            loaded.context = WindowContext::Prepared(PreparedWindow(std::sync::Arc::new(parsed)));
            let groups=port.window_groups(revision,&[(loaded.input.from_byte,loaded.input.to_byte)],&request)?;
            Ok::<_, ControlError>((loaded, selection, groups))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                host.navigating = false;
                if host.status().revision != revision { host.action_failed(ControlError::Stale, cx); return; }
                match result.and_then(|(loaded, selection, groups)| {
                    host.install(loaded, Some(selection), cx)?;
                    host.replace_pane_groups(host.active_pane,groups,cx);
                    host.position_outline_heading(byte,revision,false,cx);
                    Ok(())
                }) {
                    Ok(()) => {}, Err(error) => host.action_failed(error, cx),
                }
                cx.notify();
            });
        }).detach();
    }
    pub(super) fn load_at_focused(
        &mut self,
        byte: u64,
        selection: Option<DocumentSelection>,
        focus: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.ready_for_session_action(cx) {
            return;
        }
        let origin = super::keyboard_session::NavigationOrigin::capture(self, cx);
        let request = self.begin_session_action(cx);
        let pending = request.clone();
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            let revision = port.status()?.revision;
            port.load_nearby_group(revision, byte, &request)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                if !origin.accept(host, &pending, cx) { return; }
                match result.and_then(|loaded| host.install(loaded, selection, cx)) {
                    Ok(()) => {
                        host.focus_pending = focus;
                        host.control.update(cx, |view, cx| view.defer_navigation_caret(cx));
                    }
                    Err(error) => host.action_failed(error, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn adjacent(&mut self, forward: bool, extend: bool, cx: &mut Context<Self>) {
        let view = self.control.read(cx);
        let id = &view.host.parsed.identity;
        let byte = if forward {
            if id.to_byte >= self.total_bytes {
                return;
            }
            id.to_byte
        } else {
            if id.from_byte == 0 {
                return;
            }
            id.from_byte - 1
        };
        let selection = if extend {
            DocumentSelection {
                anchor_byte: view.host.selection.anchor_byte,
                head_byte: byte,
            }
        } else {
            DocumentSelection::caret(byte)
        };
        self.load_at(byte, Some(selection), cx);
    }
    #[cfg(feature = "nomo-mark-demo")]
    pub(super) fn choose_file(&mut self, cx: &mut Context<Self>) {
        if !self.ready_for_session_action(cx) {
            return;
        }
        if self.port.status().map_or(true, |s| s.dirty) {
            self.message = "请先保存当前文档，再打开另一份文件。".into();
            cx.notify();
            return;
        }
        let response = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("打开 Markdown".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = response.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |host, cx| host.open_path(path, cx));
                }
            }
        })
        .detach();
    }
    #[cfg(feature = "nomo-mark-demo")]
    pub(super) fn open_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.ready_for_session_action(cx) {
            return;
        }
        if self.port.status().map_or(true, |s| s.dirty) {
            self.message = "当前文档尚未保存。".into();
            cx.notify();
            return;
        }
        let request = self.begin_session_action(cx);
        let task = cx.background_executor().spawn(async move {
            let port = NativeWindowPort::open(
                std::env::temp_dir().join("nomo-gpui-control-sessions"),
                "gpui-native-editor".into(),
                Some(path),
                None,
            )?;
            match port.load_first_line_end(port.status()?.revision, &request) {
                Ok(loaded) => Ok((port, loaded)),
                Err(error) => {
                    let _ = port.close(false);
                    Err(error)
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                host.navigating = false;
                match result {
                    Ok((port, (loaded, first_line_end))) => {
                        let total = loaded.total_bytes;
                        let adapter = match WindowHostAdapter::new(
                            loaded.input,
                            "native-window",
                            0,
                            loaded.context,
                        ) {
                            Ok(adapter) => adapter,
                            Err(error) => {
                                let _ = port.close(false);
                                host.action_failed(error, cx);
                                cx.notify();
                                return;
                            }
                        };
                        // 新会话全部准备成功才释放原视图；失败时原文档仍可保存/操作。
                        match host.port.close(false) {
                            Ok(()) => {
                                let _ = host.control.update(cx, |v, cx| v.detach(false, cx));
                                host.total_bytes = total;
                                {
                                        host.port = port;
                                        let base_dir = host
                                            .port
                                            .status()
                                            .ok()
                                            .and_then(|s| s.path)
                                            .and_then(|p| {
                                                PathBuf::from(p).parent().map(|p| p.to_path_buf())
                                            });
                                        host.control = cx.new(|cx| {
                                            let mut v = NomoMark::new(adapter, cx); v.code_view_port = Some(host.port.clone());
                                            v.windowed_navigation = host.production;
                                            v.base_dir = base_dir;
                                            v.host.selection = DocumentSelection::caret(first_line_end);
                                            v
                                        });
                                        host.reset_viewport(cx);
                                        host.panes[host.active_pane].reveal_selection = true;
                                        host.focus_pending = true;
                                        host.panes[host.active_pane].scroll.set_offset(gpui::point(px(0.0), px(0.0)));
                                        host.message = "真实文件已连接原版窗口会话".into();
                                }
                            }
                            Err(error) => {
                                let _ = port.close(false);
                                host.action_failed(error, cx);
                            }
                        }
                    }
                    Err(error) => host.action_failed(error, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn install_edit_group(
        &mut self,
        loaded: LoadedWindow,
        selection: Option<DocumentSelection>,
        groups: Vec<Group>,
        anchor: Option<window_panes::ReadingAnchor>,
        cx: &mut Context<Self>,
    ) -> Result<(), ControlError> {
        let pane = self.active_pane;
        let scroll = self.panes[pane].scroll.offset();
        // 移交现有元数据所有权，保留未改动窗口的实测高度，不复制正文或新建缓存。
        let viewport = &mut self.panes[pane].viewport;
        let previous_groups = std::mem::take(&mut viewport.groups);
        let previous_heights = std::mem::take(&mut viewport.heights);
        let previous_code = std::mem::take(&mut viewport.code);
        let mut previous_mounts = std::mem::take(&mut viewport.mounts);
        // 每个范围最多暂留一份已就绪的旧显示，未完成交互仍受原门禁保护。
        let mut kept = std::collections::BTreeSet::new();
        previous_mounts.reverse();
        previous_mounts.retain(|mount| {
            if mount.view == self.control { return true; }
            let view = mount.view.read(cx);
            if view.measured_height().is_some() && kept.insert(view.host.parsed.identity.from_byte) { return true; }
            mount.view.update(cx, |view, cx| view.detach(false, cx)).is_err()
        });
        previous_mounts.reverse();
        let installed = self.install(loaded, selection, cx);
        let viewport = &mut self.panes[pane].viewport;
        viewport.groups = previous_groups;
        viewport.heights = previous_heights;
        viewport.code = previous_code;
        // 邻窗在当前修订排版就绪前继续只读显示，旧修订不能被提升为输入控件。
        viewport.mounts = previous_mounts;
        installed?;
        self.replace_group_prefix(pane, groups, cx);
        self.sync_selection_projections(cx);
        self.update_pane_cost(pane, cx);
        if let Some(anchor) = anchor {
            self.panes[pane].scroll.set_offset(scroll);
            self.restore_edit_reading(anchor);
        }
        Ok(())
    }

    pub(super) fn session_history(&mut self, redo: bool, cx: &mut Context<Self>) {
        if self.hidden || self.closed || self.close_prompt || self.deletion_pending || self.editing_locked()
            || self.saving && !self.history_requests.during_save || self.navigating && !self.history_requests.running
            || self.has_failed_input(cx) { return; }
        self.history_requests.pending.push_back(redo);
        self.resume_history(cx);
    }

    pub(super) fn resume_history(&mut self, cx: &mut Context<Self>) -> bool {
        if self.history_requests.running { return true; }
        if self.history_requests.pending.is_empty() { return false; }
        if self.hidden || self.closed || self.close_prompt || self.deletion_pending || self.editing_locked()
            || self.navigating || self.saving && !self.history_requests.during_save || self.has_failed_input(cx)
            || self.panes[self.active_pane].stale
        {
            self.history_requests.pending.clear();
            return false;
        }
        let view = self.control.read(cx);
        if view.host.pending_count() > 0 && !view.host.interaction.protected() { return false; }
        if let Err(error) = view.prepare_unmount() {
            self.history_requests.pending.clear();
            self.message = error.to_string();
            cx.notify();
            return false;
        }
        let redo = loop {
            let Some(redo) = self.history_requests.pending.pop_front() else { return false; };
            if (redo && self.status().can_redo) || (!redo && self.status().can_undo) { break redo; }
        };
        self.history_requests.running = true;
        let fallback=view.host.selection.head_byte;
        let retained=view.host.parsed.identity.from_byte..view.host.parsed.identity.to_byte;
        let includes_end = retained.end == self.total_bytes;
        // 同一活动窗口内的历史切换先借用屏幕上方的实测高度，稍后再核对前缀结构。
        let prefix_end = self.panes[self.active_pane].viewport.groups.iter()
            .find(|group| group.to == retained.start && !group.is_pending()).map_or(0, |group| group.to);
        let request = self.begin_session_action(cx);
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            let (revision, selection) = port.history(port.status()?.revision, redo)?;
            // 全选替换后仍在首屏时，撤销只等首屏。和 Ctrl+A 一样，后续窗口按需投影全文选区。
            if retained.start == 0 && let Some(range) = selection.map(DocumentSelection::range)
                && range.start == 0 && range.end > crate::nomo_mark::session_window::policy().group_bytes
                && range.end == port.status()?.byte_length
            {
                let loaded = port.load_initial_group(revision, &request)?;
                return Ok((loaded, selection, None));
            }
            let byte = selection.map_or(fallback, |s| s.head_byte);
            // 撤销仍落在当前窗口时先保留原结构起点；直接从光标加载会裁掉前面的可见内容。
            // 重做文末输入或撤销末尾删除时，恢复的光标可能已经超过旧文末。
            let at = if byte >= retained.start && (byte <= retained.end || includes_end) { retained.start } else { byte };
            let (loaded, groups) = port.load_edit_group(revision, at, byte, prefix_end, &request)?;
            Ok::<_, ControlError>((loaded, selection, Some(groups)))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                host.navigating = false;
                host.history_requests.running = false;
                let result=result.and_then(|(loaded, selection, groups)| {
                    let Some(groups) = groups else {
                        host.install(loaded, selection, cx)?;
                        host.panes[host.active_pane].reveal_selection = false;
                        return Ok(());
                    };
                    let anchor=host.history_reading_anchor(&loaded,selection,cx);
                    host.install_edit_group(loaded, selection, groups, anchor, cx)
                });
                if let Err(error) = result {
                    host.history_requests.pending.clear();
                    host.action_failed(error, cx);
                } else {
                    host.resume_history(cx);
                }
                cx.notify();
            });
        })
        .detach();
        true
    }
    pub(super) fn global_edit(
        &mut self,
        selection: DocumentSelection,
        intent: EditIntent,
        cx: &mut Context<Self>,
    ) {
        self.global_edit_follow(selection, intent, None, cx);
    }

    pub(super) fn global_edit_follow(&mut self, selection: DocumentSelection, intent: EditIntent,
        search_follow: Option<(u64, bool)>, cx: &mut Context<Self>) {
        if self.editing_locked() || !self.ready_for_session_action(cx) {
            return;
        }
        if selection.range().is_empty() && matches!(intent, EditIntent::Backspace | EditIntent::Delete) {
            self.delete_at_boundary(selection, matches!(intent, EditIntent::Backspace), cx);
            return;
        }
        if self.control.read(cx).effective_mode() == ViewMode::Semantic {
            match &intent {
                EditIntent::ToggleInline(format) => { self.format_global_selection(selection, Some(*format), cx); return; }
                EditIntent::ClearFormatting => { self.format_global_selection(selection, None, cx); return; }
                _ => {}
            }
        }
        if matches!(&intent, EditIntent::InsertCodeBlock(_) | EditIntent::InsertMathBlock | EditIntent::InsertDiagram(_)) {
            let semantic = self.control.read(cx).effective_mode() == ViewMode::Semantic;
            self.wrap_global_selection(selection, intent, semantic, cx);
            return;
        }
        let text = match intent {
            EditIntent::Replace(text) => text,
            EditIntent::Backspace | EditIntent::Delete if !selection.range().is_empty() => {
                String::new()
            }
            _ => {
                self.message = "此跨窗口结构命令需要宿主提供完整可编辑结构；选区已保留。".into();
                cx.notify();
                return;
            }
        };
        let revision = self.control.read(cx).host.parsed.identity.revision;
        let range = selection.range();
        let after = DocumentSelection::caret(range.start + text.len() as u64);
        let operation = format!(
            "gpui-global-{}-{}",
            self.port.document_id,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let tx = DocumentTransaction {
            base_revision: revision,
            operation_id: operation.clone(),
            history_group_id: operation,
            edits: vec![SourceEdit {
                from_byte: range.start,
                to_byte: range.end,
                inserted_text: text,
            }],
            selection_before: selection,
            selection_after: after,
            template_update: None,
        };
        if search_follow.is_some() {
            self.queries.search.replacing = true;
            cx.emit(DocumentEvent::Status);
        }
        let repair = search_follow.is_none() && self.control.read(cx).effective_mode() == ViewMode::Semantic;
        let total = self.total_bytes;
        let request = self.begin_session_action(cx);
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            let mut tx = tx;
            if repair {
                super::super::semantic_selection::balance_session_cut(&port, revision, total, &request, &mut tx.edits[0], &mut tx.selection_after)?;
            }
            let after = tx.selection_after;
            let revision = port.submit(tx)?;
            port.load_nearby_group(revision, after.head_byte, &request).map(|loaded| (loaded, after))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                host.navigating = false;
                if let Some((serial, wrap)) = search_follow {
                    host.queries.search.replacing = false;
                    if serial == host.queries.search.serial && result.is_ok() {
                        host.queries.search.after_replace = Some((selection.range().start, after.head_byte, wrap));
                    }
                }
                match result.and_then(|(loaded, after)| host.install(loaded, Some(after), cx)) {
                    Ok(()) if search_follow.is_some() => host.focus_pending = false,
                    Ok(()) => {}
                    Err(e) => host.action_failed(e, cx),
                }
                host.queries.search.after_replace = None;
                if search_follow.is_some() { cx.emit(DocumentEvent::Status); }
                cx.notify();
            });
        })
        .detach();
    }
    fn delete_at_boundary(&mut self, selection: DocumentSelection, backward: bool, cx: &mut Context<Self>) {
        let at = selection.head_byte;
        let view = self.control.read(cx);
        let semantic = view.effective_mode() == ViewMode::Semantic;
        let revision = view.host.parsed.identity.revision;
        let heading = if backward && semantic {
            crate::nomo_mark::editing_rules::window_edge_heading(&view.host.parsed, selection)
        } else { None };
        let blank_boundary = if backward && semantic {
            crate::nomo_mark::editing_rules::leading_blank_boundary(&view.host.parsed, selection)
        } else { None };
        let total = self.total_bytes;
        if (backward && at == 0 && heading.is_none()) || (!backward && at >= total) { return; }
        let request = self.begin_session_action(cx);
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            if let Some(boundary) = blank_boundary
                && let Some(target) = port.image_before_blank_window(revision, boundary, at, &request)?
            {
                return Ok(target);
            }
            let edge_edit = if let Some(heading) = &heading {
                port.delete_edge_heading(revision, heading.clone(), total)?
            } else { None };
            let edit = if let Some(edit) = edge_edit { edit } else {
                let loaded = port.load_nearby_group(revision, if backward { at.saturating_sub(1) } else { at }, &request)?;
                let source_only = matches!(&loaded.context, WindowContext::Resolved(context) if context.source_only);
                let parsed = crate::nomo_mark::parse::ParsedWindow::parse(loaded.input, "boundary-edit", 0, loaded.context)?;
                let intent = if backward { EditIntent::Backspace } else { EditIntent::Delete };
                if semantic && !source_only && heading.is_none() { crate::nomo_mark::commands::apply_semantic(&parsed, selection, intent)? }
                else { crate::nomo_mark::commands::apply(&parsed, selection, intent)? }
            };
            let operation = format!("boundary-{}-{}", port.document_id,
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
            let revision = port.submit(DocumentTransaction {
                base_revision: revision, operation_id: operation.clone(), history_group_id: operation,
                edits: edit.edits, selection_before: selection, selection_after: edit.selection,
                template_update: edit.template_update,
            })?;
            Ok::<_, ControlError>((port.load_nearby_group(revision, edit.selection.head_byte, &request)?, edit.selection))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                host.navigating = false;
                if let Err(error) = result.and_then(|(loaded, selection)| host.install(loaded, Some(selection), cx)) {
                    host.action_failed(error, cx);
                }
                cx.notify();
            });
        }).detach();
    }
    fn clipboard_failure(&mut self, message: String, cx: &mut Context<Self>) {
        // 复制被拒绝不影响文档读取，不能把当前片段标成加载失败。
        self.message = message;
        cx.emit(DocumentEvent::Failure(self.message.clone()));
        cx.notify();
    }
    pub(super) fn clipboard(
        &mut self,
        selection: DocumentSelection,
        cut: bool,
        format: CopyFormat,
        cx: &mut Context<Self>,
    ) {
        if (cut && self.editing_locked()) || !self.ready_for_session_action(cx) {
            return;
        }
        let view = self.control.read(cx);
        let revision = view.host.parsed.identity.revision;
        let semantic = view.mode == ViewMode::Semantic && !view.host.parsed.context.source_only;
        if super::super::clipboard_content::exceeds_budget_before_read(selection.range(), semantic, self.total_bytes) {
            let locale = crate::ui::toolbar_i18n::ToolbarLocale::current(cx);
            self.clipboard_failure(locale.app_text("host.clipboardLimit").into(), cx);
            return;
        }
        let port = self.port.clone();
        let origin = keyboard_session::NavigationOrigin::capture(self, cx);
        let request = self.begin_session_action(cx);
        let pending = request.clone();
        let task = cx
            .background_executor()
            .spawn(async move {
                if semantic { super::super::clipboard_content::from_session(&port, revision, selection.range(), format, &request) }
                else { port.copy_range(revision, selection.range()).map(|text| super::super::clipboard_content::Payload { text, html: String::new(), source: String::new() }) }
            });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                if !origin.accept(host, &pending, cx) { return; }
                host.control.update(cx, |v, _| v.host.set_readonly(false));
                // begin_session_action 暂停了两栏的增量加载。复制不换窗，需在此恢复。
                host.schedule_viewport(0, cx);
                match result {
                    Ok(payload) => {
                        let written = if semantic { payload.write(format, cx) }
                            else { crate::clipboard::write_text(&payload.text, cx) };
                        match written {
                            Ok(()) if cut => host.global_edit(selection, EditIntent::Replace(String::new()), cx),
                            Ok(()) => host.message = "完整选区已复制".into(),
                            Err(error) => host.clipboard_failure(error, cx),
                        }
                    }
                    Err(ControlError::Unsupported(message)) => host.clipboard_failure(message, cx),
                    Err(error) => host.action_failed(error, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub(crate) fn anchor(&mut self, anchor: String, cx: &mut Context<Self>) {
        if !self.ready_for_session_action(cx) {
            return;
        }
        let revision = self.status().revision;
        let request = self.begin_session_action(cx);
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            let target = port.resolve_anchor(revision, &anchor, &request)?;
            // 标题由大纲定位逻辑复用已测量的正文窗口，只有文首和脚注直接加载光标位置。
            let loaded = if target.is_heading { None } else {
                Some(port.load_group(revision, target.byte, None, &request)?)
            };
            Ok::<_, ControlError>((target.byte, loaded))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                host.navigating = false;
                if host.closed { return; }
                if host.status().revision != revision { host.action_failed(ControlError::Stale, cx); return; }
                match result {
                    Ok((byte, None)) => {
                        host.control.update(cx, |v, _| v.host.set_readonly(false));
                        host.message.clear();
                        host.reveal_outline_heading(byte, revision, cx);
                    }
                    Ok((byte, Some(loaded))) => {
                        if let Err(error) = host.install(loaded, Some(DocumentSelection::caret(byte)), cx) {
                            host.action_failed(error, cx);
                        }
                    }
                    Err(error) => host.action_failed(error, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
