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
    draft_title: Option<DraftTitle>,
    draft_title_task: Option<gpui::Task<()>>,
    pub webdav_save_error: Option<String>,
    webdav_save_queued: bool,
    save_conflict: bool,
    pub save_dialog: super::save_dialog::SaveDialog,
    pub front_matter_entry: Option<(WindowIdentity, bool)>,
}
impl Metadata {
    pub fn new(status: MarkdownStatus) -> Self {
        Self { status, draft_title: None, draft_title_task: None, reviews: Default::default(), active_review: None, review_outline: None, webdav_save_error: None, webdav_save_queued: false, save_conflict: false, save_dialog: Default::default(), front_matter_entry: None }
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

const DRAFT_HEAD_BYTES: usize = 4096;
const DRAFT_TITLE_CHARS: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct DraftTitle {
    pub(crate) text: String,
    break_at: u64,
    #[serde(skip)]
    stale: bool,
}

impl DraftTitle {
    pub(crate) const HEAD_BYTES: usize = DRAFT_HEAD_BYTES;

    pub(crate) fn from_prefix(bytes: &[u8]) -> Option<Self> {
        // 旧草稿的字节前缀可能截在多字节字符中间。
        let head = match std::str::from_utf8(bytes) {
            Ok(text) => text,
            Err(error) if error.error_len().is_none() => std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()?,
            Err(_) => return None,
        };
        // 前缀可能截在长首段中间。0 表示暂时不知道文末位置，挂载时用实际长度补齐。
        draft_title_from_head(head, Some(0))
    }
}

/// 正文修改不碰标题。改写首段时只跟踪边界位置，等再次换段或离开文档才取文字。
fn draft_title_needs_refresh(title: &mut Option<DraftTitle>, edits: &[SourceEdit]) -> bool {
    let boundary = title.as_ref().map_or(u64::MAX, |title| title.break_at);
    let mut touches_first = false;
    for edit in edits {
        if edit.from_byte > boundary { continue; }
        touches_first = true;
        if edit.to_byte > boundary || first_draft_break(&edit.inserted_text, 0).is_some() {
            return true;
        }
    }
    if touches_first && let Some(title) = title {
        // 改写尚未换段时保留当前显示，但不能把旧文字当作新修订的标题写入布局。
        title.stale = true;
        title.break_at = super::super::commands::map_selection(DocumentSelection::caret(boundary), edits).head_byte;
        return title.break_at == 0;
    }
    false
}

fn first_draft_break(source: &str, mut start: usize) -> Option<u64> {
    // 语义模式 Shift+Enter 写入两个空格和换行，仍处在同一段。
    let end = source.floor_char_boundary(source.len().min(DRAFT_HEAD_BYTES));
    for line in source.get(start..end)?.split_inclusive('\n') {
        let body = line.strip_suffix('\n')?;
        let body = body.strip_suffix('\r').unwrap_or(body);
        if !body.ends_with("  ") && !body.ends_with('\\') {
            return Some((start + body.len()) as u64);
        }
        start += line.len();
    }
    None
}

/// 借用首段的可见文字。链接、标题和强调标记都不进入标签，也不持有正文片段。
fn draft_title<'a, E: std::borrow::Borrow<pulldown_cmark::Event<'a>>>(
    source: &str, events: impl IntoIterator<Item = (E, usize)>, outside_break: Option<u64>,
) -> Option<DraftTitle> {
    use pulldown_cmark::{Event, TagEnd};
    use unicode_segmentation::UnicodeSegmentation;

    let mut title = String::new();
    let mut break_at = None;
    let mut space = false;
    let mut left = DRAFT_TITLE_CHARS;
    'events: for (event, start) in events {
        if start >= DRAFT_HEAD_BYTES { break; }
        match event.borrow() {
            Event::Text(text) | Event::Code(text) | Event::InlineMath(text) => {
                let end = text.floor_char_boundary(text.len().min(DRAFT_HEAD_BYTES - start));
                for ch in text[..end].graphemes(true) {
                    if ch.trim().is_empty() {
                        space = !title.is_empty();
                        continue;
                    }
                    if break_at.is_none() {
                        break_at = Some(first_draft_break(source, start).or(outside_break)?);
                    }
                    if space {
                        if left < 2 { break 'events; }
                        title.push(' ');
                        left -= 1;
                        space = false;
                    }
                    title.push_str(ch);
                    left -= 1;
                    if left == 0 { break 'events; }
                }
            }
            Event::SoftBreak | Event::HardBreak | Event::End(TagEnd::Paragraph | TagEnd::Heading(_)
                | TagEnd::CodeBlock | TagEnd::Item | TagEnd::TableCell) if !title.is_empty() => break,
            _ => {}
        }
    }
    Some(DraftTitle { text: title, break_at: break_at?, stale: false })
}

fn draft_title_from_head(source: &str, outside_break: Option<u64>) -> Option<DraftTitle> {
    use pulldown_cmark::{Options, Parser};

    let end = source.floor_char_boundary(source.len().min(DRAFT_HEAD_BYTES));
    let head = &source[..end];
    let start = super::super::nomo_syntax::front_matter_end(head).unwrap_or(0);
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH | Options::ENABLE_GFM | Options::ENABLE_SUPERSCRIPT | Options::ENABLE_SUBSCRIPT;
    let events = Parser::new_ext(&head[start..], options).into_offset_iter();
    draft_title(head, events.map(|(event, range)| (event, start + range.start)), outside_break)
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
            history_requests: Default::default(),
            attachment_open: None,
            request: Default::default(),
            panes: vec![window_panes::Pane::new(control.clone(), subscription, mode)],
            active_pane: 0, split_ratio: 0.5, split_dragging: false, split_focus: cx.focus_handle(),
            focus_pending: false, accepts_workspace_focus:true, toolbar_marks: 0,
            selection_motion: None,
            quick: Default::default(),

        };
        // 新建文档为空。恢复的草稿即使还没有换段，也应在首次显示时有标题。
        host.finish_draft_title(cx);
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
    /// 首段换段或离开文档后才有草稿标题，后台取名完成前不显示“未命名”。
    pub(crate) fn has_tab_title(&self) -> bool {
        self.status().path.is_some() || self.metadata.draft_title.is_some()
    }
    pub(crate) fn saved_draft_title(&self) -> Option<DraftTitle> {
        if self.status().path.is_some() || self.metadata.draft_title_task.is_some() { return None; }
        self.metadata.draft_title.as_ref().filter(|title| !title.stale).cloned()
    }

    /// 仅在原会话和修订一致时恢复。未换段就切走的草稿以文末作为首段边界。
    pub(crate) fn restore_draft_title(&mut self, mut title: DraftTitle, session: &str, revision: u64) {
        let status = self.status();
        if title.break_at == 0 { title.break_at = status.byte_length; }
        if status.path.is_none() && status.document_id == session && status.revision == revision
            && (1..=status.byte_length).contains(&title.break_at) && !title.text.is_empty() && title.text.len() <= DRAFT_HEAD_BYTES
        {
            self.metadata.draft_title_task = None;
            self.metadata.draft_title = Some(title);
        }
    }

    /// 只改变标签显示，文件名、窗口标题和保存建议名保持各自原有规则。
    pub(crate) fn tab_title(&self, cx: &App) -> String {
        if self.status().path.is_none() && let Some(title) = &self.metadata.draft_title {
            return title.text.clone();
        }
        self.display_title(cx)
    }

    pub(crate) fn finish_draft_title(&mut self, cx: &mut Context<Self>) {
        if !self.try_finish_draft_title(cx) {
            self.load_draft_title(Some(self.total_bytes), cx);
        }
    }

    /// 关窗和换工作区只借用已加载的页首。缺页时由恢复流程补取，不为即将释放的视图启动任务。
    pub(crate) fn try_finish_draft_title(&mut self, cx: &App) -> bool {
        if self.closed || self.status().path.is_some() || self.total_bytes == 0 { return true; }
        if self.metadata.draft_title_task.is_none() && self.metadata.draft_title.as_ref().is_some_and(|title| !title.stale) {
            return true;
        }
        let view = self.control.read(cx);
        if view.host.pending_count() != 0 || view.host.parsed.identity.revision != self.status().revision { return false; }
        self.try_draft_title_from_view(Some(self.total_bytes), cx)
    }

    fn refresh_draft_title(&mut self, edits: Option<&[SourceEdit]>, cx: &mut Context<Self>) {
        if self.closed || self.status().path.is_some() || self.total_bytes == 0 {
            self.metadata.draft_title_task = None;
            self.metadata.draft_title = None;
            return;
        }
        if let Some(edits) = edits && !draft_title_needs_refresh(&mut self.metadata.draft_title, edits) {
            return;
        }
        // 长首段的末尾可能超出页首预算。单笔 Enter 已给出换段位置，无需读取中间正文。
        let outside_break = match edits {
            Some([edit]) if edit.from_byte >= DRAFT_HEAD_BYTES as u64 =>
                first_draft_break(&edit.inserted_text, 0).map(|at| edit.from_byte + at),
            _ => None,
        };
        // 已确认普通输入时，当前控件仍持有这次提交。
        if edits.is_some() && self.control.read(cx).host.pending_count() == 1
            && self.try_draft_title_from_view(outside_break, cx) { return; }
        self.load_draft_title(outside_break, cx);
    }

    fn try_draft_title_from_view(&mut self, outside_break: Option<u64>, cx: &App) -> bool {
        let parsed = &self.control.read(cx).host.parsed;
        if parsed.identity.from_byte != 0 || parsed.context.source_only { return false; }
        let events = parsed.events.iter().map(|(event, range)| (event, range.start));
        let title = draft_title(&parsed.source, events, outside_break);
        if title.is_none() && parsed.identity.to_byte < self.total_bytes.min(DRAFT_HEAD_BYTES as u64) { return false; }
        self.metadata.draft_title_task = None;
        self.metadata.draft_title = title;
        true
    }

    fn load_draft_title(&mut self, outside_break: Option<u64>, cx: &mut Context<Self>) {
        // 恢复、撤销和跨窗口编辑可能没有最新页首。只读当前修订的前 4 KiB。
        let revision = self.status().revision;
        let end = self.total_bytes.min(DRAFT_HEAD_BYTES as u64);
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            read_preview_head(&port, revision, end).map(|head| draft_title_from_head(&head, outside_break))
        });
        self.metadata.draft_title_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                host.metadata.draft_title_task = None;
                if host.closed || host.status().path.is_some() { return; }
                if host.status().revision != revision {
                    host.refresh_draft_title(None, cx);
                    return;
                }
                if let Some(title) = result && title != host.metadata.draft_title {
                    host.metadata.draft_title = title;
                    cx.notify();
                }
            });
        }));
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
    pub(crate) fn begin_workspace_save(
        &mut self, in_place: bool, cx: &mut Context<Self>,
    ) -> Result<(NativeWindowPort, crate::text_document::markdown_session::SnapshotHandle), ControlError> {
        let captured = self.begin_save(cx)?;
        // 普通保存写的是这一刻的不可变快照。关闭、冲突处理和另存为仍保持原有门禁。
        self.history_requests.during_save = in_place;
        Ok(captured)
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
        self.history_requests.during_save = false;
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
        // 撤销或输入的提交可能先于其 UI 回调到达，仍须通知另一栏、目录和搜索。
        self.document_changed(cx);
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
        self.metadata.draft_title_task = None;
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
        self.refresh_status_with_edits(None, cx);
    }
    fn refresh_status_with_edits(&mut self, edits: Option<&[SourceEdit]>, cx: &mut Context<Self>) {
        match self.port.status() {
            Ok(status) => {
                let file_state_changed = self.status().dirty != status.dirty
                    || self.status().path != status.path;
                self.total_bytes = status.byte_length;
                let new_revision = self.status().revision != status.revision;
                self.metadata.status = status;
                if new_revision || file_state_changed { self.refresh_draft_title(edits, cx); }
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
        self.document_edited(None, cx);
    }
    pub(super) fn document_edited(&mut self, edits: Option<&[SourceEdit]>, cx: &mut Context<Self>) {
        let revision = self.status().revision;
        self.refresh_status_with_edits(edits, cx);
        if self.status().revision == revision {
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
            .children(save_error).children(error_bar).child(self.render_panes(window,cx)).children(overlay).into_any_element()
    }
}

#[test]
fn draft_tab_title_uses_first_visible_line_and_keeps_inline_text() {
    for (source, expected) in [
        ("今天的计划", None),
        ("# **今天的计划**", None),
        ("\n\n尚未写完", None),
        ("段内  \n换行", None),
        ("段内  \n换行\n\n", Some("段内")),
        ("# 今天的 **计划**\n\n第一段", Some("今天的 计划")),
        ("\n\n第一段   [链接](https://example.org)\n下一行\n\n# 后面的标题", Some("第一段 链接")),
        ("- [x] 读书\n- 写作", Some("读书")),
        ("标题\n====\n\n正文", Some("标题")),
        ("段落\r\n\r\n", Some("段落")),
        ("源码\n", Some("源码")),
        ("\n \t\n", None),
    ] {
        let parsed = super::super::parse::fixture(source);
        let from_view = draft_title(source, parsed.events.iter().map(|(event, range)| (event, range.start)), None);
        let from_head = draft_title_from_head(source, None);
        assert_eq!(from_view, from_head, "{source:?}");
        assert_eq!(from_head.as_ref().map(|title| title.text.as_str()), expected, "{source:?}");
    }
    assert_eq!(draft_title_from_head("---\ntitle: meta\n---\n\n# 正文标题", None), None);
    assert_eq!(draft_title_from_head("---\ntitle: meta\n---\n\n# 正文标题\n", None).unwrap().text, "正文标题");
}

#[test]
fn draft_tab_title_waits_for_completion_and_skips_later_paragraphs() {
    let edit = |from_byte, to_byte, text: &str| SourceEdit { from_byte, to_byte, inserted_text: text.into() };
    let mut title = None;
    assert!(!draft_title_needs_refresh(&mut title, &[edit(0, 0, "one")]));
    assert!(draft_title_needs_refresh(&mut title, &[edit(3, 3, "\n\n")]));
    assert!(!draft_title_needs_refresh(&mut title, &[edit(3, 3, "  \n")]));
    title = draft_title_from_head("one\n\n", None);
    assert_eq!(title.as_ref().unwrap().break_at, 3);
    assert!(!draft_title_needs_refresh(&mut title, &[edit(5, 5, "正文\n\n更多")]));
    assert!(!draft_title_needs_refresh(&mut title, &[edit(0, 3, "改写")]));
    assert_eq!(title.as_ref().unwrap().text, "one");
    assert!(title.as_ref().unwrap().stale);
    assert_eq!(title.as_ref().unwrap().break_at, 6);
    assert!(draft_title_needs_refresh(&mut title, &[edit(6, 6, "\n\n")]));
    title = draft_title_from_head("改写\n\n\n\n正文", None);
    assert_eq!(title.as_ref().unwrap().text, "改写");
    assert!(draft_title_needs_refresh(&mut title, &[edit(0, 16, "")]));
    assert!(draft_title_needs_refresh(&mut None, &[edit(0, 0, "粘贴\n\n正文")]));
}

#[test]
fn draft_tab_title_bounds_work_and_preserves_graphemes() {
    let title = "👩‍💻".repeat(DRAFT_TITLE_CHARS);
    assert_eq!(draft_title_from_head(&format!("{title}后文\n\n"), None).unwrap().text, title);
    assert_eq!(draft_title_from_head(&format!("{}后文\n\n", "\n".repeat(DRAFT_HEAD_BYTES)), None), None);
    let long = "字".repeat(DRAFT_HEAD_BYTES);
    assert_eq!(draft_title_from_head(&long, None), None);
    let completed = draft_title_from_head(&long, Some(long.len() as u64)).unwrap();
    assert_eq!(completed.text, "字".repeat(DRAFT_TITLE_CHARS));
    assert_eq!(completed.break_at, long.len() as u64);
}

#[test]
fn draft_tab_title_reads_only_the_current_revision_without_naming_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let port = NativeWindowPort::open(dir.path().join("sessions"), "draft".into(), None, Some(String::new())).unwrap();
    let mut before = port.status().unwrap().revision;
    for (id, text, expected) in [
        ("typing", "草稿", None),
        ("first", "草稿\n\n正文", Some("草稿")),
        ("rewrite", "# 新标题", None),
        ("finish", "# 新标题\n\n", Some("新标题")),
        ("clear", "  ", None),
    ] {
        let revision = port.submit(DocumentTransaction {
            base_revision: before, operation_id: id.into(), history_group_id: id.into(),
            edits: vec![SourceEdit { from_byte: 0, to_byte: port.status().unwrap().byte_length, inserted_text: text.into() }],
            selection_before: DocumentSelection::caret(0), selection_after: DocumentSelection::caret(0),
            template_update: None,
        }).unwrap();
        let status = port.status().unwrap();
        assert!(read_preview_head(&port, before, 1).is_none());
        let head = read_preview_head(&port, revision, status.byte_length.min(DRAFT_HEAD_BYTES as u64)).unwrap();
        let title = draft_title_from_head(&head, None);
        assert_eq!(title.as_ref().map(|title| title.text.as_str()), expected);
        assert!(status.path.is_none());
        before = revision;
    }
    for (redo, expected) in [(false, Some("新标题")), (true, None)] {
        let (revision, _) = port.history(before, redo).unwrap();
        let status = port.status().unwrap();
        let head = read_preview_head(&port, revision, status.byte_length).unwrap();
        let title = draft_title_from_head(&head, None);
        assert_eq!(title.as_ref().map(|title| title.text.as_str()), expected);
        assert!(status.path.is_none());
        before = revision;
    }
    port.close(true).unwrap();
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
