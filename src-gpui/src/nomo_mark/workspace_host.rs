//! 正式页面的文档宿主接口。正文和历史只在会话中，UI 只持有状态与有界窗口。
use super::*;
use crate::settings::Settings;
use crate::text_document::markdown_session::MarkdownStatus;
use crate::ui::toolbar_i18n::ToolbarLocale;
use gpui::{App, EventEmitter, FocusHandle};
use std::path::PathBuf;

pub(super) struct Metadata {
    pub reviews: std::sync::Arc<crate::reviews::Book>,
    pub active_review: Option<String>,
    pub review_outline: Option<gpui::Bounds<gpui::Pixels>>,
    pub status: MarkdownStatus,
    pub webdav_save_error: Option<String>,
    webdav_save_queued: bool,
    save_conflict: bool,
    pub save_dialog: super::save_dialog::SaveDialog,
    pub front_matter_entry: Option<(WindowIdentity, bool)>,
}
impl Metadata {
    pub fn new(status: MarkdownStatus) -> Self {
        Self { status, reviews: Default::default(), active_review: None, review_outline: None, webdav_save_error: None, webdav_save_queued: false, save_conflict: false, save_dialog: Default::default(), front_matter_entry: None }
    }
}

#[derive(Clone)]
pub enum DocumentEvent {
    Review(Option<String>),
    Saved,
    FileStateChanged,
    Notice(String),
    Changed,
    Status,
    ToolbarState,
    TocSettled(Option<String>),
    OpenMarkdownLink { path: PathBuf, anchor: Option<String> },
    Failure(String),
}
#[derive(Clone)]
pub(crate) struct EditTarget {
    pub(super) identity:WindowIdentity,
    pub(super) selection:DocumentSelection,
    pub(super) mode:ViewMode,
}
impl EditTarget {
    pub(crate) fn is_semantic(&self) -> bool { self.mode == ViewMode::Semantic }
}
impl EventEmitter<DocumentEvent> for DocumentHost {}
impl Focusable for DocumentHost {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.control.focus_handle(cx)
    }
}

fn read_preview_head(port: &NativeWindowPort, revision: u64, end: u64) -> Option<String> {
    let mut text = port.read_window(revision, 0..end).ok()?.text;
    // 会话向外补全 UTF-8 字符和 CRLF，卡片则向内取整，保持请求的字节上限。
    if text.len() > end as usize {
        let mut cut = text.floor_char_boundary(end as usize);
        if text[..cut].ends_with('\r') && text[cut..].starts_with('\n') { cut -= 1; }
        text.truncate(cut);
    }
    Some(text)
}

impl DocumentHost {
    pub(crate) fn workspace(
        port: NativeWindowPort,
        mut adapter: WindowHostAdapter,
        status: MarkdownStatus,
        mode: ViewMode,
        open_profile: Option<crate::open_profile::OpenProfile>,
        cx: &mut Context<Self>,
    ) -> Self {
        let base_dir = status
            .path
            .as_ref()
            .and_then(|p| PathBuf::from(p).parent().map(PathBuf::from));
        adapter.set_editing_locked(status.editing_locked);
        let control = cx.new(|cx| {
            let mut view = NomoMark::new(adapter, cx); view.code_view_port = Some(port.clone());
            view.base_dir = base_dir;
            view.recheck_images_after_layout();
            view.mode = mode;
            view.workspace_hosted = true;
            view.windowed_navigation = true;
            view.open_profile = open_profile;
            view
        });
        let subscription = cx.subscribe(&control, Self::event);
        Self::register_resources(cx);
        let mut host = Self {
            total_bytes: status.byte_length,
            metadata: Metadata::new(status),
            port,
            queries: Default::default(),
            embedded: true,
            mini_layout: false,
            mini_paper_padding: None,
            number_gutter: 0.0,
            outline_layout: OutlineLayout::CENTERED,
            closed: false,
            retained_resources: Default::default(),
            control: control.clone(),
            message: String::new(),
            edit_failure_details_expanded: false,
            hidden: false,
            close_prompt: false,
            saving: false,
            deletion_pending: false,
            production: true,
            navigating: false,
            attachment_open: None,
            request: Default::default(),
            panes: vec![window_panes::Pane::new(control.clone(), subscription, mode)],
            active_pane: 0, split_ratio: 0.5, split_dragging: false, split_focus: cx.focus_handle(),
            focus_pending: false, accepts_workspace_focus:true, toolbar_marks: 0,
            selection_motion: None,
            quick: Default::default(),

        };
        host.refresh_reviews(cx);
        host.panes[0].reveal_selection = host.selection(cx).head_byte != 0;
        host.reset_viewport(cx);
        host.schedule_metadata(cx);
        host.schedule_toc(300, false, cx);
        host
    }
    /// 目标窗口只接管一个已加载的片段。正文、历史和修订继续由同一个原生会话持有。
    pub(crate) fn transfer_adapter(&self, byte:u64, cx:&App) -> Result<WindowHostAdapter,ControlError> {
        self.ready(cx)?;
        let view=self.panes[self.active_pane].viewport.mounts.iter().map(|mount|mount.view.read(cx))
            .find(|view|{let id=&view.host.parsed.identity;id.revision==self.status().revision && id.from_byte<=byte && byte<=id.to_byte})
            .unwrap_or_else(||self.control.read(cx));
        let id=&view.host.parsed.identity;
        if id.revision!=self.status().revision {return Err(ControlError::Stale);}
        let input=self.port.read_window(id.revision,id.from_byte..id.to_byte)?;
        static NEXT_TRANSFER:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(1);
        let serial=NEXT_TRANSFER.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
        WindowHostAdapter::new(input,format!("transferred-window-{serial}"),0,WindowContext::Resolved(view.host.parsed.context.clone()))
    }
    pub(crate) fn port(&self) -> NativeWindowPort {
        self.port.clone()
    }
    pub(crate) fn status(&self) -> &MarkdownStatus {
        &self.metadata.status
    }
    pub(crate) fn editing_locked(&self) -> bool {
        self.status().editing_locked || self.deletion_pending
    }
    pub(crate) fn set_editing_locked(&mut self, locked: bool, cx: &mut Context<Self>) -> Result<(), ControlError> {
        if self.deletion_pending {
            return Err(ControlError::Busy);
        }
        if self.editing_locked() == locked {
            return Ok(());
        }
        if locked {
            self.ready(cx)?;
        }
        self.port.set_editing_locked(locked)?;
        self.metadata.status.editing_locked = locked;
        self.update_editing_lock(cx);
        Ok(())
    }
    pub(crate) fn set_deletion_pending(&mut self, pending: bool, cx: &mut Context<Self>) {
        self.deletion_pending = pending;
        self.update_editing_lock(cx);
    }
    fn update_editing_lock(&mut self, cx: &mut Context<Self>) {
        let locked = self.editing_locked();
        for pane in &self.panes {
            for view in std::iter::once(&pane.control).chain(pane.viewport.mounts.iter().map(|mount| &mount.view)) {
                view.update(cx, |view, cx| view.set_editing_locked(locked, cx));
            }
        }
        if locked {
            self.quick.cancel();
            self.metadata.front_matter_entry = None;
            if self.cancel_toc() {
                cx.emit(DocumentEvent::TocSettled(None));
            }
        } else {
            self.schedule_toc(300, false, cx);
        }
        cx.emit(DocumentEvent::Status);
        cx.notify();
    }
    pub(crate) fn path(&self) -> Option<PathBuf> {
        self.status().path.as_ref().map(PathBuf::from)
    }
    /// 只借用已加载且与已保存文档一致的页首。不会调窗、取全文或把草稿存入主页。
    pub(crate) fn loaded_start<'a>(&'a self, cx: &'a App) -> Option<&'a str> {
        let view = self.control.read(cx);
        let parsed = &view.host.parsed;
        if parsed.identity.from_byte != 0 || parsed.identity.revision != self.status().revision
            || self.status().dirty || view.host.pending_count() > 0 { return None; }
        let source: &str = &parsed.source;
        Some(&source[..source.floor_char_boundary(4096.min(source.len()))])
    }
    /// 悬停只借会话端口和修订。待输入确认后再取页首，不提交草稿，也不移动当前编辑窗口。
    pub(crate) fn preview_head(
        &self, limit: usize, cx: &App,
    ) -> Option<impl FnOnce() -> Option<String> + Send + 'static + use<>> {
        self.ready(cx).ok()?;
        let port = self.port.clone();
        let revision = self.status().revision;
        let end = self.status().byte_length.min(limit as u64);
        Some(move || read_preview_head(&port, revision, end))
    }
    pub(crate) fn title(&self) -> String {
        self.path()
            .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "未命名".into())
    }
    pub(crate) fn display_title(&self, cx: &App) -> String {
        if self.status().path.is_none() { ToolbarLocale::current(cx).app_text("document.untitled").into() }
        else { self.title() }
    }
    pub(crate) fn title_message(&self) -> crate::ui::toolbar_i18n::UiMessage {
        if self.status().path.is_none() { crate::ui::toolbar_i18n::UiMessage::new("document.untitled") }
        else { crate::ui::toolbar_i18n::UiMessage::raw(self.title()) }
    }
    pub(crate) fn is_dirty(&self, cx: &App) -> bool {
        self.status().dirty || self.control.read(cx).host.pending_count() > 0 || self.has_failed_input(cx)
    }
    pub(crate) fn has_failed_input(&self, cx: &App) -> bool {
        self.control.read(cx).host.failure().is_some()
            || self.panes.iter().flat_map(|pane| &pane.viewport.mounts)
                .any(|mount| mount.view.read(cx).host.failure().is_some())
    }
    pub(crate) fn selection(&self, cx: &App) -> DocumentSelection {
        self.control.read(cx).host.selection
    }
    pub(crate) fn selected_text(&self, cx: &App) -> String {
        let view = self.control.read(cx);
        let range = view.host.selection.range();
        if range.end.saturating_sub(range.start) > 200 {
            return String::new();
        }
        super::super::mapping::local_range(
            &view.host.parsed.source,
            view.host.parsed.identity.from_byte,
            range,
        )
        .ok()
        .map(|r| view.host.parsed.source[r].to_string())
        .unwrap_or_default()
    }
    pub(crate) fn ready(&self, cx: &App) -> Result<(), ControlError> {
        self.ready_for_close(false, cx)
    }
    pub(crate) fn ready_for_close(&self, discard: bool, cx: &App) -> Result<(), ControlError> {
        if self.closed || self.saving || self.navigating || self.close_prompt || self.deletion_pending {
            return Err(ControlError::Busy);
        }
        for view in std::iter::once(&self.control).chain(self.panes.iter().flat_map(|pane| &pane.viewport.mounts).map(|mount| &mount.view)) {
            let view = view.read(cx);
            // 仅明确放弃时允许释放失败队列；保存、切换及正常待确认输入仍受原门禁保护。
            if !(discard && view.host.failure().is_some()) {
                view.prepare_unmount()?;
            }
        }
        Ok(())
    }
    pub(crate) fn has_composition(&self, cx: &App) -> bool {
        self.control.read(cx).has_composition(cx)
    }
    pub(crate) fn finish_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<bool, ControlError> {
        if self.closed { return Err(ControlError::Detached); }
        if self.saving || self.navigating || self.close_prompt || self.deletion_pending { return Ok(false); }
        self.selection_motion = None;
        if !self.control.update(cx, |view, cx| view.finish_input(window, cx))? { return Ok(false); }
        for mount in self.panes.iter().flat_map(|pane| &pane.viewport.mounts) {
            if mount.view != self.control && !mount.view.update(cx, |view, cx| view.finish_input(window, cx))? {
                return Ok(false);
            }
        }
        self.ready(cx)?;
        Ok(true)
    }
    pub(crate) fn set_active(
        &mut self,
        active: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), ControlError> {
        if active == !self.hidden {
            return Ok(());
        }
        self.ready(cx)?;
        self.toggle_hidden(cx);
        if self.hidden == active {
            return Err(ControlError::Busy);
        }
        if active {
            self.schedule_metadata(cx);
            self.schedule_toc(300, false, cx);
        } else {
            self.cancel_queries(cx);
        }
        Ok(())
    }
    pub(crate) fn begin_save(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<(NativeWindowPort, crate::text_document::markdown_session::SnapshotHandle), ControlError> {
        self.ready(cx)?;
        if !self.editing_locked() {
            let ranges = self.port.manager.empty_template_ranges(&self.port.owner, &self.port.document_id, self.status().revision)
                .map_err(|e| ControlError::HostFailure(e.to_string()))?;
            if !ranges.is_empty() {
                let edits = ranges.into_iter().map(|r| SourceEdit { from_byte: r.start, to_byte: r.end, inserted_text: String::new() }).collect();
                self.apply_save_edits(edits, false, cx)?;
            }
            if let Some(date) = self.updated_date_edit()? {
                self.apply_save_edits(vec![date], true, cx)?;
            }
        }
        let snapshot = self.port.capture_for_save(self.status().revision)?;
        self.saving = true;
        cx.notify();
        Ok((self.port.clone(), snapshot))
    }
    fn apply_save_edits(&mut self, edits: Vec<SourceEdit>, derived_date: bool, cx: &mut Context<Self>) -> Result<(), ControlError> {
        let revision = self.status().revision;
        // 日期的十个 ASCII 字节等长替换，日期内的光标也应保留原位。
        let map = |selection| if derived_date { selection } else { super::super::commands::map_selection(selection, &edits) };
        let selection = self.selection(cx);
        let after = map(selection);
        let id = format!("prepare-save-{}-{revision}", self.port.document_id);
        let transaction = DocumentTransaction { base_revision: revision, operation_id: id.clone(), history_group_id: id,
            edits: edits.clone(), selection_before: selection, selection_after: after, template_update: None };
        let revision = if derived_date { self.port.submit_derived(transaction)? } else { self.port.submit(transaction)? };
        self.refresh_status(cx);
        let install = (|| -> Result<(), ControlError> { for pane in 0..self.panes.len() {
            let control = self.panes[pane].control.clone();
            let parsed = control.read(cx).host.parsed.clone();
            let old = control.read(cx).host.selection;
            let bounds = map(DocumentSelection { anchor_byte: parsed.identity.from_byte, head_byte: parsed.identity.to_byte });
            let input = self.port.read_window(revision, bounds.range())?;
            let selected = map(old);
            control.update(cx, |view, cx| {
                view.update_window(input, parsed.identity.view_generation + 1, WindowContext::Resolved(parsed.context.clone()), cx)?;
                view.restore_selection(selected, cx);
                Ok::<_, ControlError>(())
            })?;
            self.pane_edited(pane, &edits, cx);
        } Ok(()) })();
        if let Err(error) = install {
            self.invalidate_other_panes(cx);
            self.panes[self.active_pane].stale = true;
            self.load_at(after.head_byte, Some(after), cx);
            return Err(error);
        }
        self.refresh_edit_queries(cx);
        Ok(())
    }
    pub(crate) fn save_conflict(&self) -> bool { self.metadata.save_conflict }

    pub(crate) fn clear_save_conflict(&mut self) { self.metadata.save_conflict = false; }

    pub(crate) fn queue_webdav_save_if_busy(&mut self) -> bool {
        if self.saving { self.metadata.webdav_save_queued = true; }
        self.saving
    }

    pub(crate) fn finish_workspace_save(&mut self, result: Result<u64, ControlError>, remote: bool, cx: &mut Context<Self>) -> (bool, bool) {
        if remote {
            self.metadata.webdav_save_error = result.as_ref().err().map(|cause| match cause {
                ControlError::HostFailure(reason) => reason.clone(),
                cause => ToolbarLocale::current(cx).error(cause),
            });
        }
        let queued = std::mem::take(&mut self.metadata.webdav_save_queued);
        (self.finish_save(result, cx), queued)
    }

    pub(crate) fn finish_save(
        &mut self,
        result: Result<u64, ControlError>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.saving = false;
        let success = result.is_ok();
        if success {
            self.metadata.webdav_save_error = None;
            self.clear_save_conflict();
        } else if matches!(result, Err(ControlError::ExternalChange(_))) {
            self.metadata.save_conflict = true;
        }
        if let Err(error) = result {
            self.report(error, cx);
        }
        self.refresh_status(cx);
        let base_dir = self.path().and_then(|p| p.parent().map(PathBuf::from));
        for mount in self.panes.iter().flat_map(|pane|&pane.viewport.mounts) {
            mount.view.update(cx, |view, cx| {
                view.base_dir = base_dir.clone();
                cx.notify();
            });
        }
        self.schedule_viewport(16, cx);
        success
    }
    pub(crate) fn close_document(
        &mut self,
        discard: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), ControlError> {
        self.quick.cancel();
        self.metadata.front_matter_entry = None;
        self.ready_for_close(discard, cx)?;
        self.pause_viewport(cx);
        self.request.cancel();
        self.cancel_toc();
        self.cancel_queries(cx);
        self.port.close(discard)?;
        self.release_closed_view(discard, cx)
    }
    pub(crate) fn set_workspace_focus(&mut self, focused:bool, cx:&mut Context<Self>) {
        if self.accepts_workspace_focus==focused {return;}
        self.accepts_workspace_focus=focused;
        self.focus_pending=false;
        if !focused {
            self.set_outline_enabled(false, cx.global::<Settings>().outline_level, cx);
        }
    }
    pub(crate) fn is_visible(&self) -> bool { !self.hidden && !self.closed }

    /// 会话已由批量事务关闭或移交，只拆除旧控件和任务。
    pub(crate) fn release_closed_view(&mut self, discard: bool, cx: &mut Context<Self>) -> Result<(), ControlError> {
        self.closed = true;
        self.retained_resources = Default::default();
        super::resource_lifecycle::schedule_collection(cx);
        self.attachment_open = None;
        self.quick.cancel();
        self.request.cancel();
        self.pause_viewport(cx);
        self.cancel_toc();
        self.cancel_queries(cx);
        for mount in self.panes.iter().flat_map(|pane|&pane.viewport.mounts) {
            mount.view.update(cx, |view, cx| view.detach(discard, cx))?;
        }
        for pane in &mut self.panes {
            pane.clear_scrollbar();
            pane.viewport.mounts.clear();
        }
        self.update_resident_cost(cx);
        Ok(())
    }
    pub(crate) fn refresh_status(&mut self, cx: &mut Context<Self>) {
        match self.port.status() {
            Ok(status) => {
                let file_state_changed = self.status().dirty != status.dirty
                    || self.status().path != status.path;
                self.total_bytes = status.byte_length;
                let new_revision = self.status().revision != status.revision;
                self.metadata.status = status;
                if new_revision { self.refresh_reviews(cx); }
                cx.emit(if file_state_changed { DocumentEvent::FileStateChanged } else { DocumentEvent::Status });
            }
            Err(error) => self.report(error, cx),
        }
        cx.notify();
    }
    /// 文件树重命名只更新路径和相对资源基准，保留现有窗口、选区和撤销历史。
    pub(crate) fn refresh_renamed_path(&mut self, cx: &mut Context<Self>) -> bool {
        let status = match self.port.status() {
            Ok(status) => status,
            Err(error) => { self.report(error, cx); return false; }
        };
        if status.path == self.metadata.status.path { return false; }
        self.metadata.status = status;
        let base_dir = self.path().and_then(|path| path.parent().map(PathBuf::from));
        let mut controls = Vec::new();
        for pane in &self.panes {
            for view in std::iter::once(&pane.control).chain(pane.viewport.mounts.iter().map(|mount| &mount.view)) {
                if !controls.contains(view) { controls.push(view.clone()); }
            }
        }
        for view in controls {
            view.update(cx, |view, cx| { view.base_dir = base_dir.clone(); cx.notify(); });
        }
        self.schedule_viewport(16, cx);
        cx.emit(DocumentEvent::Status);
        cx.notify();
        true
    }
    pub(super) fn document_changed(&mut self, cx: &mut Context<Self>) {
        let changed = self
            .port
            .status()
            .is_ok_and(|status| status.revision != self.status().revision);
        self.refresh_status(cx);
        if !changed {
            return;
        }
        self.invalidate_other_panes(cx);
        self.refresh_edit_queries(cx);
        self.schedule_toc(300, false, cx);
        cx.emit(DocumentEvent::Changed);
    }
    pub(super) fn refresh_edit_queries(&mut self, cx: &mut Context<Self>) {
        self.schedule_metadata(cx);
        if !self.queries.search.query.is_empty() {
            self.set_search(
                self.queries.search.query.clone(),
                self.queries.search.case_sensitive,
                self.queries.search.whole_word,
                cx,
            );
        }
    }
    pub(crate) fn report(&mut self, error: ControlError, cx: &mut Context<Self>) {
        self.message = crate::ui::toolbar_i18n::ToolbarLocale::current(cx).error(&error);
        cx.emit(DocumentEvent::Failure(self.message.clone()));
        cx.notify();
    }
    /// 光标移动只检查当前已加载片段；状态不变时不刷新整个工作区。
    pub(super) fn refresh_toolbar_marks(&mut self, cx: &mut Context<Self>) {
        let view = self.control.read(cx);
        let parsed = &view.host.parsed;
        let mut bits = 0u8;
        if view.effective_mode() == ViewMode::Semantic {
            if let Ok(range) = super::super::mapping::local_range(&parsed.source, parsed.identity.from_byte, view.host.selection.range()) {
                for span in &parsed.inline {
                    if span.open.start > range.start { break; }
                    if span.open.start <= range.start && range.end <= span.close.end {
                        bits |= match span.format {
                            InlineFormat::Strong => 1,
                            InlineFormat::Emphasis => 2,
                            InlineFormat::Strike => 4,
                            InlineFormat::Underline => 8,
                            InlineFormat::Highlight => 16,
                            InlineFormat::Superscript => 32,
                            InlineFormat::Subscript => 64,
                            _ => 0,
                        };
                    }
                }
            }
        }
        if self.toolbar_marks != bits {
            self.toolbar_marks = bits;
            cx.emit(DocumentEvent::ToolbarState);
        }
    }
    pub(crate) fn toolbar_marks(&self) -> u8 { self.toolbar_marks }

    pub(crate) fn command(&mut self, intent: EditIntent, cx: &mut Context<Self>) {
        self.control.update(cx, |v, cx| v.command(intent, cx));
    }
    pub(crate) fn edit_target(&self,cx:&App)->Result<EditTarget,ControlError> {
        self.ready(cx)?;
        let view=self.control.read(cx);
        if view.host.presentation!=Presentation::Editable {return Err(ControlError::ReadOnly);}
        Ok(EditTarget {identity:view.host.parsed.identity.clone(),selection:view.host.selection,mode:view.effective_mode()})
    }
    pub(crate) fn link_draft(&self,cx:&App)->Result<(EditTarget,crate::nomo_mark::link_edit::LinkDraft),ControlError> {
        let target=self.edit_target(cx)?;
        if target.mode!=ViewMode::Semantic {return Err(ControlError::Unsupported(crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_text("host.linkSemantic").into()));}
        let draft=crate::nomo_mark::link_edit::LinkDraft::begin(&self.control.read(cx).host.parsed,target.selection)?;
        Ok((target,draft))
    }
    pub(crate) fn validate_target(&self,target:&EditTarget,cx:&App)->Result<(),ControlError> {
        if self.editing_locked() { return Err(ControlError::ReadOnly); }
        self.ready(cx)?;
        let view=self.control.read(cx);
        if self.hidden || view.host.parsed.identity!=target.identity || view.host.selection!=target.selection || view.effective_mode()!=target.mode {return Err(ControlError::Stale);}
        Ok(())
    }
    pub(crate) fn command_at_target(&mut self, target: &EditTarget, intent: EditIntent, cx: &mut Context<Self>) -> Result<(), ControlError> {
        self.validate_target(target, cx)?;
        self.command(intent, cx);
        Ok(())
    }
    pub(crate) fn begin_inline_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<(), ControlError> {
        self.ready(cx)?;
        self.control.update(cx, |view, cx| view.begin_inline_comment(window, cx))
    }
    pub(crate) fn begin_block_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<(), ControlError> {
        self.ready(cx)?;
        let parsed = &self.control.read(cx).host.parsed;
        let range = crate::nomo_mark::mapping::local_range(&parsed.source, parsed.identity.from_byte, self.selection(cx).range())?;
        self.control.update(cx, |view, cx| view.begin_quick_object(range, crate::nomo_mark::widgets::ObjectKind::InsertBlockComment, window, cx))
    }
    pub(crate) fn begin_inline_math(&mut self, target: &EditTarget, window: &mut Window, cx: &mut Context<Self>) -> Result<(), ControlError> {
        self.validate_target(target, cx)?;
        self.control.update(cx, |view, cx| view.begin_inline_math(window, cx))
    }
    pub(crate) fn apply_link(&mut self,target:&EditTarget,draft:&crate::nomo_mark::link_edit::LinkDraft,text:&str,href:Option<&str>,cx:&mut Context<Self>)->Result<(),ControlError> {
        self.validate_target(target,cx)?;
        let parsed=&self.control.read(cx).host.parsed;
        let result=draft.edit(parsed,text,href)?;
        crate::nomo_mark::commands::validate_html_edits(parsed,&result.edits)?;
        self.control.update(cx,|view,cx|view.apply_host_edit(result,cx))
    }
    pub(crate) fn insert_table(&mut self,target:&EditTarget,rows:usize,columns:usize,cx:&mut Context<Self>)->Result<(),ControlError> {
        self.validate_target(target,cx)?;
        let view=self.control.read(cx);
        let result=crate::nomo_mark::table_insert::insert(&view.host.parsed,target.selection,rows,columns,view.effective_mode()==ViewMode::Semantic)?;
        self.control.update(cx,|view,cx|view.apply_host_edit(result,cx))
    }
    pub(crate) fn selection_anchor(&self,cx:&App)->Option<gpui::Bounds<gpui::Pixels>> {
        let view=self.control.read(cx);
        view.caret_bounds(view.host.selection.head_byte).map(|(_,bounds)|bounds)
    }
    pub(crate) fn undo_redo(&mut self, redo: bool, cx: &mut Context<Self>) {
        self.history(redo, cx);
    }
    pub(crate) fn set_heading(&mut self, level: u8, cx: &mut Context<Self>) {
        self.command(EditIntent::Heading(level), cx);
    }
    pub(crate) fn toggle_line_prefix(&mut self, prefix: &str, cx: &mut Context<Self>) {
        self.command(EditIntent::LinePrefix(prefix.into()), cx);
    }
    pub(crate) fn insert_block(&mut self, text: &str, caret: usize, cx: &mut Context<Self>) {
        self.command(EditIntent::InsertBlockAt { block: text.into(), caret }, cx);
    }
    pub(crate) fn wrap_selection(&mut self, before: &str, _: &str, cx: &mut Context<Self>) {
        let format = match before {
            "**" => InlineFormat::Strong,
            "*" => InlineFormat::Emphasis,
            "~~" => InlineFormat::Strike,
            "<u>" => InlineFormat::Underline,
            "<mark>" => InlineFormat::Highlight,
            "`" => InlineFormat::Code,
            "[" => {
                self.command(
                    EditIntent::Link {
                        label: self.selected_text(cx),
                        target: "https://".into(),
                    },
                    cx,
                );
                return;
            }
            _ => return,
        };
        self.command(EditIntent::ToggleInline(format), cx);
    }
    pub(crate) fn navigate(
        &mut self,
        byte: u64,
        selection: Option<DocumentSelection>,
        cx: &mut Context<Self>,
    ) {
        self.load_at(byte, selection, cx);
    }
}

impl Render for DocumentHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.process_quick_insert(window,cx);
        self.open_pending_front_matter(window, cx);
        #[cfg(feature = "nomo-mark-demo")]
        if !self.embedded {
            let body=self.render_development(window,cx).into_any_element();
            let overlay=self.quick_insert_overlay(cx);
            return div().size_full().relative().child(body).children(overlay).into_any_element();
        }
        let body=self.render_panes(window,cx);
        self.render_embedded(body,window,cx)
    }
}

impl DocumentHost {
    /// 编辑器组模式由工作区逐组排版，宿主不再整体作为子视图。调用前先 `sync_panes_frame`。
    /// 焦点组带上错误栏、快捷插入浮层和待处理焦点；其他组只画正文。
    pub(crate) fn render_group(&mut self, group:u64, focused:bool, window:&mut Window, cx:&mut Context<Self>) -> Option<gpui::AnyElement> {
        if focused {
            self.process_quick_insert(window,cx);
            self.open_pending_front_matter(window, cx);
        }
        let body=self.group_pane_body(group,cx)?;
        if focused { return Some(self.render_embedded(body,window,cx)); }
        Some(div().size_full().min_w_0().relative().flex().flex_col().bg(Theme::ui(cx).surface)
            .child(body).into_any_element())
    }

    fn render_embedded(&mut self, body:gpui::AnyElement, window:&mut Window, cx:&mut Context<Self>) -> gpui::AnyElement {
        if self.focus_pending && self.accepts_workspace_focus && !self.hidden && !window.has_active_prompt() {
            self.focus_pending = false;
            window.focus(&self.control.focus_handle(cx), cx);
        }
        let animate_theme = Theme::ui_transition_active(cx);
        let failed = self.control.read(cx).host.failure().is_some();
        if !failed { self.edit_failure_details_expanded = false; }
        let save_error = self.metadata.webdav_save_error.as_ref().map(|message| {
            let theme = Theme::ui(cx);
            let text = ToolbarLocale::current(cx).app_format("dav.saveFailed", &[("reason", message)]);
            div().w_full().flex_none().px_4().py_2().bg(theme.sidebar_active).text_color(theme.fg)
                .whitespace_normal().child(text)
        });
        let error_bar = failed.then(|| {
            let theme = Theme::ui(cx);
            let locale = ToolbarLocale::current(cx);
            // 只在展开时准备错误文本；操作区始终置于有高度限制的详情区之前。
            let details = self.edit_failure_details_expanded.then(|| {
                self.control.read(cx).host.failure().unwrap_or_default().to_owned()
            });
            div()
                .w_full().min_w_0().flex_none()
                .flex().flex_col().items_start().gap_2()
                .px_4().py_2().border_b_1().border_color(theme.border)
                .child(div().w_full().min_w_0().whitespace_normal().text_color(theme.fg)
                    .child(locale.app_text("host.editPending")))
                .child(div().w_full().min_w_0().flex().flex_wrap().gap_2()
                    .child(crate::ui::components::button(
                        "retry-document-edit", locale.app_text("host.retryEdit"), None,
                        crate::ui::components::ButtonKind::Secondary, &theme,
                    ).flex_none().on_click(cx.listener(|host, _, _, cx| {
                        host.edit_failure_details_expanded = false;
                        if let Err(error) = host.control.update(cx, |view, cx| view.retry(cx)) {
                            host.report(error, cx);
                        }
                        cx.notify();
                    })))
                    .child(crate::ui::components::button(
                        "document-edit-details",
                        locale.app_text(if self.edit_failure_details_expanded { "host.hideEditDetails" } else { "host.showEditDetails" }),
                        None, crate::ui::components::ButtonKind::Ghost, &theme,
                    ).flex_none().on_click(cx.listener(|host, _, _, cx| {
                        host.edit_failure_details_expanded = !host.edit_failure_details_expanded;
                        cx.notify();
                    }))))
                .children(details.map(|details| div().id("document-edit-error-details")
                    .w_full().min_w_0().max_h((window.viewport_size().height * 0.25).min(px(120.0)))
                    .overflow_y_scroll().text_size(px(12.0)).text_color(theme.muted)
                    .child(div().w_full().min_w_0().whitespace_normal().child(details))))
        });
        let overlay=self.quick_insert_overlay(cx);
        div().size_full().min_w_0().relative().flex().flex_col().bg(Theme::ui(cx).surface)
            .children(animate_theme.then(crate::ui::motion::theme_frame))
            .children(save_error).children(error_bar).child(body).children(overlay).into_any_element()
    }
}

#[test]
fn explorer_preview_reads_unsaved_head_without_splitting_characters_or_saving() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("preview.md");
    std::fs::write(&path, "old").unwrap();
    let port = NativeWindowPort::open(dir.path().join("sessions"), "preview".into(), Some(path.clone()), None).unwrap();
    let before = port.status().unwrap().revision;
    let extra = "新🌊\r\n";
    let revision = port.submit(DocumentTransaction {
        base_revision: before, operation_id: "insert".into(), history_group_id: "insert".into(),
        edits: vec![SourceEdit { from_byte: 0, to_byte: 0, inserted_text: extra.into() }],
        selection_before: DocumentSelection::caret(0), selection_after: DocumentSelection::caret(extra.len() as u64),
        template_update: None,
    }).unwrap();
    assert!(read_preview_head(&port, before, 3).is_none());
    assert_eq!(read_preview_head(&port, revision, 5).as_deref(), Some("新"));
    assert_eq!(read_preview_head(&port, revision, 8).as_deref(), Some("新🌊"));
    assert_eq!(read_preview_head(&port, revision, 9).as_deref(), Some(extra));
    assert!(port.status().unwrap().dirty);
    assert_eq!(std::fs::read_to_string(path).unwrap(), "old");
    port.close(true).unwrap();
}
