//! GPUI 会话宿主；开发样本和真实文件入口共用事务、保存及窗口生命周期连接。
use super::{
    commands::EditIntent, host::WindowHostAdapter, native_port::NativeWindowPort,
    parse::InlineFormat, protocol::*, resources::ResourceRequest, view::NomoMark,
};
use crate::{editor::ViewMode, theme::Theme};
use gpui::{
    AppContext, Context, Entity, Focusable, IntoElement, Render, Subscription, Window,
    div, prelude::*, px,
};
#[cfg(all(test, windows))]
#[path = "selection_tests.rs"]
mod selection_tests;
#[path = "drag_host.rs"]
mod drag_host;
#[path = "text_transfer.rs"]
mod text_transfer;
#[path = "session_actions.rs"]
mod session_actions;
#[path = "keyboard_session.rs"]
mod keyboard_session;
#[path = "code_viewport_ui.rs"]
mod code_viewport_ui;
#[path = "viewport_ui.rs"]
mod viewport_ui;
#[path = "window_panes.rs"]
mod window_panes;
#[path = "workspace_host.rs"]
mod workspace_host;
#[path = "review_host.rs"]
mod review_host;
#[path = "resource_lifecycle.rs"]
mod resource_lifecycle;
#[path = "save_dialog.rs"]
pub(crate) mod save_dialog;
#[path = "toolbar_commands.rs"]
mod toolbar_commands;
#[path = "metadata_commands.rs"]
mod metadata_commands;
#[path = "toolbar_global.rs"]
mod toolbar_global;
#[path = "toc_update.rs"]
mod toc_update;
#[path = "workspace_queries.rs"]
mod workspace_queries;
#[path = "markdown_lint.rs"]
mod markdown_lint;
#[path = "outline_queries.rs"]
mod outline_queries;
#[path = "quick_insert_host.rs"]
mod quick_insert_host;
#[cfg(feature = "automation")]
#[path = "automation.rs"]
mod automation;
pub use workspace_host::DocumentEvent;
pub(crate) use workspace_host::{DraftTitle, EditTarget};
pub use outline_queries::OutlineHeading;
pub(crate) use outline_queries::OutlineSnapshot;
pub(crate) use window_panes::OutlineLayout;
#[cfg(feature = "nomo-mark-demo")]
#[path = "development_ui.rs"]
mod development_ui;

pub const SAMPLE: &str = "# NomoMark\n\n在 **粗体**、*斜体*、~~删除线~~、<u>下划线</u>、<mark>高亮</mark>、H~2~O 和 x^2^ 中移动光标。文字保留排版，相关语法局部显示。\n\n中文与 Emoji：你好 👨‍👩‍👧‍👦 😀\n\n- [ ] 输入、选择、撤销\n- [x] 原版会话确认\n\n> [!NOTE]\n> 此入口直接复用原版 Rust 会话，加载调度仍属于宿主。\n\n| 名称 | 内容 |\n| --- | ---: |\n| 单元格 | **文字** |\n| 转义 | a\\|b |\n\n```rust\nfn main() { println!(\"Nomo\"); }\n```\n\n行内公式 $x^2+y^2=z^2$。\n";

pub struct DocumentHost {
    port: NativeWindowPort,
    embedded: bool,
    mini_layout: bool,
    number_gutter: f32,
    mini_paper_padding: Option<gpui::Edges<gpui::Pixels>>,
    outline_layout: OutlineLayout,
    closed: bool,
    retained_resources: super::resources::ResourceDependencies,
    metadata: workspace_host::Metadata,
    queries: workspace_queries::Queries,
    control: Entity<NomoMark>,
    message: String,
    edit_failure_details_expanded: bool,
    hidden: bool,
    close_prompt: bool,
    saving: bool,
    deletion_pending: bool,
    production: bool,
    navigating: bool,
    history_requests: session_actions::HistoryRequests,
    attachment_open: Option<gpui::Task<()>>,
    request: super::session_window::WindowRequest,
    total_bytes: u64,
    panes: Vec<window_panes::Pane>,
    active_pane: usize,
    split_ratio: f32,
    split_dragging: bool,
    split_focus: gpui::FocusHandle,
    selection_motion: Option<drag_host::Motion>,
    focus_pending: bool,
    accepts_workspace_focus: bool,
    toolbar_marks: u8,
    quick: quick_insert_host::QuickInsertUi,

}
impl DocumentHost {
    #[cfg(feature = "nomo-mark-demo")]
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_content(SAMPLE, false, window, cx)
    }
    #[cfg(feature = "nomo-mark-demo")]
    pub fn file(
        path: Option<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut host = Self::with_content("", true, window, cx);
        if let Some(path) = path {
            host.open_path(path, cx);
        }
        host
    }
    #[cfg(feature = "nomo-mark-demo")]
    fn with_content(
        text: &str,
        production: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // 沿用更名前的开发会话目录与 owner，保留已有恢复数据。
        let root = std::env::temp_dir().join("nomo-gpui-control-sessions");
        let port =
            NativeWindowPort::open(root, "gpui-control-demo".into(), None, Some(text.into()))
                .expect("create original session");
        let status = port.status().expect("session status");
        let input = port
            .read_window(status.revision, 0..status.byte_length)
            .expect("read supplied sample");
        let host = WindowHostAdapter::new(input, "demo-window", 0, WindowContext::Complete)
            .expect("valid sample");
        let control = cx.new(|cx| { let mut view = NomoMark::new(host, cx); view.code_view_port = Some(port.clone()); view.windowed_navigation = production; view });
        let subscription = cx.subscribe(&control, Self::event);
        Self::register_resources(cx);
        let this = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |view, cx| view.request_close(window, cx))
                .unwrap_or(true)
        });
        window.focus(&control.focus_handle(cx), cx);
        Self {
            metadata: workspace_host::Metadata::new(status.clone()),
            queries: Default::default(),
            embedded: false,
            mini_layout: false,
            mini_paper_padding: None,
            number_gutter: 0.0,
            outline_layout: OutlineLayout::CENTERED,
            closed: false,
            retained_resources: Default::default(),
            port,
            control: control.clone(),
            message: crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_text("host.connected").into(),
            edit_failure_details_expanded: false,
            hidden: false,
            close_prompt: false,
            saving: false,
            deletion_pending: false,
            production,
            navigating: false,
            history_requests: Default::default(),
            attachment_open: None,
            request: Default::default(),
            total_bytes: status.byte_length,
            panes: vec![window_panes::Pane::new(control.clone(), subscription, ViewMode::Semantic)],
            active_pane: 0, split_ratio: 0.5, split_dragging: false, split_focus: cx.focus_handle(),
            focus_pending: false, accepts_workspace_focus:true, toolbar_marks: 0,
            selection_motion: None,
            quick: Default::default(),

        }
    }
    fn event(&mut self, source: Entity<NomoMark>, event: &ControlEvent, cx: &mut Context<Self>) {
        if matches!(event, ControlEvent::CodeViewStateChanged) {
            for pane in &mut self.panes {
                pane.viewport.code.dirty = true;
                for mount in &pane.viewport.mounts {
                    if mount.view != source { mount.view.update(cx, |view, cx| view.code_view_state_changed(cx)); }
                }
            }
            cx.notify();
            return;
        }
        if matches!(event, ControlEvent::ContextMenuOpened) {
            if !self.promote(&source, cx) { return; }
            let history = (self.status().can_undo, self.status().can_redo);
            source.update(cx, |view, cx| { view.context_history = history; cx.notify(); });
            return;
        }
        if let ControlEvent::FootnotePreview { identity, label, tooltip } = event {
            self.preview_footnote(&source, identity, label, tooltip, cx);
            return;
        }
        if let ControlEvent::InsertImages { identity, selection, inputs } = event {
            if self.editing_locked() { return; }
            if source.read(cx).host.parsed.identity != *identity || !self.promote(&source, cx) { return; }
            let mode = source.read(cx).effective_mode();
            self.quick.images = Some((EditTarget { identity: identity.clone(), selection: *selection, mode }, inputs.clone()));
            cx.notify();
            return;
        }
        if let ControlEvent::LayoutReady { stamp, height } | ControlEvent::HeightChanged { stamp, height } = event {
            self.viewport_height(&source, stamp, *height, cx);
            return;
        }
        if source != self.control && !matches!(event, ControlEvent::ResourceDemand { .. } | ControlEvent::ResourceUsage { .. } | ControlEvent::Geometry { .. } | ControlEvent::Released(_)) { return; }
        match event {
            ControlEvent::CodeViewStateChanged => unreachable!(),
            ControlEvent::ContextMenuOpened => unreachable!(),
            ControlEvent::FootnotePreview { .. } => unreachable!(),
            ControlEvent::InsertImages { .. } => unreachable!(),
            ControlEvent::QuickInsertChanged => {cx.notify();return;}
            ControlEvent::QuickInsertChoose(action) => {self.quick.action=Some(*action);cx.notify();return;}
            ControlEvent::SubmitRewindow(transaction) => {
                self.submit_rewindow(source, transaction.clone(), cx);
                return;
            }
            ControlEvent::CompositionChanged { active, .. } => {
                if *active { self.outline_follow_input(); self.panes[self.active_pane].reveal_selection = true; }
                else { self.rewindow_if_needed(cx); }
            }
            ControlEvent::Geometry { stamp, .. } => {
                if (self.panes[self.active_pane].reveal_selection || self.control.read(cx).quick_insert.is_some()) && source == self.control && stamp.identity == source.read(cx).host.parsed.identity { cx.notify(); }
                return;
            }
            ControlEvent::SelectionChanged { reveal, .. } => self.selection_changed(*reveal, cx),
            ControlEvent::ResourceUsage { .. } => {
                if !self.closed { source.read(cx).retain_resources(&mut self.retained_resources, cx); }
                self.update_resident_cost(cx); self.schedule_viewport(16,cx);
            }
            ControlEvent::Submit(tx) | ControlEvent::SubmitDerived(tx) => {
                let derived = matches!(event, ControlEvent::SubmitDerived(_));
                self.refresh_toolbar_marks(cx);
                if !derived {
                    self.cancel_pane_follow(self.active_pane,cx);
                    // 任务勾选保留原选区；它不是输入或导航，不能滚向屏外的旧光标。
                    self.panes[self.active_pane].reveal_selection = tx.history_group_id != "task-toggle";
                    if self.panes[self.active_pane].reveal_selection { self.outline_follow_input(); }
                }
                let port = self.port.clone();
                let tx = tx.clone();
                let edits = tx.edits.clone();
                let operation = tx.operation_id.clone();
                let task = cx
                    .background_executor()
                    .spawn(async move { if derived { port.submit_derived(tx) } else { port.submit(tx) } });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |host, cx| {
                        match result {
                            Ok(revision) => {
                                host.document_edited(Some(&edits), cx);
                                if let Ok(status) = host.port.status() {
                                    host.total_bytes = status.byte_length;
                                }
                                host.viewport_edited(&edits, cx);
                                if let Err(error) = source
                                    .update(cx, |v, cx| v.acknowledge(&operation, revision, cx))
                                {
                                    host.message = error.to_string();
                                }
                                if source.read(cx).host.pending_count() == 0 {
                                    host.sync_selection_projections(cx);
                                    if host.resume_history(cx) || host.rewindow_if_needed(cx) { cx.notify(); return; }
                                    let identity = &source.read(cx).host.parsed.identity;
                                    match host
                                        .port
                                        .read_window(revision, identity.from_byte..identity.to_byte)
                                    {
                                        Ok(window) => {
                                            host.message = match source.update(cx, |v, _| {
                                                v.host.verify_authoritative(&window)
                                            }) {
                                                Ok(()) => {
                                                    crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_format("host.acknowledged", &[("revision", &revision.to_string())])
                                                }
                                                Err(error) => error.to_string(),
                                            };
                                        }
                                        Err(error) => {
                                            // 事务已确认；回读失败不能伪装成仍有待重试的提交。
                                            host.panes[host.active_pane].stale = true;
                                            host.action_failed(error, cx);
                                        }
                                    }
                                }
                            }
                            Err(error) => {
                                let message = error.to_string();
                                host.history_requests.pending.clear();
                                source.update(cx, |v, cx| v.fail(message.clone(), cx));
                                if derived { host.finish_toc_check(host.status().revision, Some(message), cx); }
                            },
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            ControlEvent::Undo | ControlEvent::Redo => {
                self.history(matches!(event, ControlEvent::Redo), cx)
            }
            ControlEvent::Navigate {
                identity,
                source_byte,
                ..
            } if self.production => {
                if self.control.read(cx).host.parsed.identity == *identity {
                    self.load_at(
                        *source_byte,
                        Some(DocumentSelection::caret(*source_byte)),
                        cx,
                    );
                }
            }
            ControlEvent::EditOutsideWindow {
                identity,
                selection,
                intent,
            } if self.production => {
                if self.control.read(cx).host.parsed.identity == *identity {
                    self.global_edit(*selection, intent.clone(), cx);
                }
            }
            ControlEvent::ClipboardRequest {
                identity,
                selection,
                cut,
                format,
            } if self.production => {
                if self.control.read(cx).host.parsed.identity == *identity {
                    self.clipboard(*selection, *cut, *format, cx);
                }
            }
            ControlEvent::Review(id) => {
                if self.embedded { cx.emit(DocumentEvent::Review(id.clone())); }
            }
            ControlEvent::SelectAll => {
                self.control.update(cx, |view, cx| {
                    let body = if view.effective_mode() == ViewMode::Semantic {
                        super::code_blocks::body_selection(&view.host.parsed, view.host.selection)
                    } else { None };
                    view.select(body.unwrap_or_else(|| DocumentSelection {
                        anchor_byte: 0,
                        head_byte: view.host.projected_document_length(self.total_bytes),
                    }), cx);
                });
            }
            ControlEvent::EmojiCatalogRequested { identity } => {
                if self.control.read(cx).host.parsed.identity.document_id != identity.document_id {
                    return;
                }
                let identity = identity.clone();
                self.message = crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_text("host.emojiLoading").into();
                let task = cx.background_executor().spawn(async move {
                    // 复用原版经过哈希校验、有大小与超时限制的加载器。
                    // 运行时仅属于本次宿主资源任务，不成为每个控件的常驻线程。
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|e| e.to_string())?;
                    runtime.block_on(shared_emoji_catalog())
                });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |host, cx| {
                        let current = &host.control.read(cx).host.parsed.identity;
                        if current.document_id != identity.document_id
                            || current.window_id != identity.window_id
                        {
                            return;
                        }
                        match result {
                            Ok(catalog) => {
                                host.message =
                                    crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_format("host.emojiReady", &[("count", &catalog.entries.len().to_string())]);
                                let _ = host
                                    .control
                                    .update(cx, |view, cx| view.set_emoji_catalog(catalog, cx));
                            }
                            Err(error) => {
                                host.message = crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_format("host.emojiFailed", &[("error", &error.to_string())]);
                                host.control
                                    .update(cx, |view, cx| view.emoji_catalog_failed(cx));
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            ControlEvent::DraftChanged { active: true, .. } if source.read(cx).editing_embed() => {
                self.panes[self.active_pane].reveal_selection = true;
            }
            ControlEvent::DraftChanged { active: false, .. } => {
                self.message = crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_text("host.objectFinished").into()
            }
            ControlEvent::ResourceDemand {
                identity,
                requests: demands,
            } => {
                if self.closed || &source.read(cx).host.parsed.identity != identity {
                    return;
                }
                let mut images = Vec::new();
                let mut embeds = Vec::new();
                for demand in demands {
                    match demand {
                        ResourceRequest::Image(path) => { self.retained_resources.image(path); images.push(path.clone()); }
                        ResourceRequest::Embed(spec) => { self.retained_resources.embed(spec.key()); embeds.push(spec.clone()); }
                    }
                }
                crate::images::request(images, cx);
                crate::embeds::request(embeds, cx);
            }
            ControlEvent::Failure(message) | ControlEvent::NeedsContext(message) => {
                self.message = message.clone();
                // 正式页面的提交失败已有可展开横幅，避免 Toast 再次暴露原始错误。
                if matches!(event, ControlEvent::NeedsContext(_)) || !self.embedded || self.control.read(cx).host.failure().is_none() {
                    cx.emit(DocumentEvent::Failure(message.clone()));
                }
            }
            ControlEvent::OpenLink(url) => {
                use super::link_target::{self, LinkTarget};
                match link_target::resolve(url, self.path().as_deref()) {
                    Ok(LinkTarget::External(url)) => cx.open_url(&url),
                    Ok(LinkTarget::Attachment(path)) => self.open_attachment(path, cx),
                    Ok(LinkTarget::Anchor(anchor)) if self.production => self.anchor(anchor, cx),
                    Ok(LinkTarget::Markdown { path, anchor }) if self.embedded => {
                        cx.emit(DocumentEvent::OpenMarkdownLink { path, anchor });
                    }
                    Ok(_) => self.message = crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_text("host.localLinkWorkspace").into(),
                    Err(error) => {
                        self.message = error.to_string();
                        cx.emit(DocumentEvent::Failure(self.message.clone()));
                    }
                }
            }
            ControlEvent::WindowBoundary {
                identity,
                forward,
                extend_selection,
            } => {
                if self.production && self.control.read(cx).host.parsed.identity == *identity {
                    self.adjacent(*forward, *extend_selection, cx);
                } else {
                    self.message = crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_text("host.demoBoundary").into();
                }
            }
            ControlEvent::DocumentBoundary { identity, end, extend_selection } if self.production => {
                if self.control.read(cx).host.parsed.identity == *identity {
                    let byte = if *end { self.total_bytes } else { 0 };
                    let anchor_byte = if *extend_selection { self.control.read(cx).host.selection.anchor_byte } else { byte };
                    self.load_at(byte, Some(DocumentSelection { anchor_byte, head_byte: byte }), cx);
                }
            }
            ControlEvent::CursorBoundary { identity, unit, forward, extend_selection, delete } if self.production => {
                if self.control.read(cx).host.parsed.identity == *identity { self.keyboard_boundary(*unit, *forward, *extend_selection, *delete, cx); }
            }
            ControlEvent::CompleteLogicalLine { identity, selection, before, after, include_ending } if self.production => {
                if self.control.read(cx).host.parsed.identity == *identity {
                    self.complete_line_selection(*selection, *before, *after, *include_ending, cx);
                }
            }
            ControlEvent::VerticalNavigation { identity, down, extend_selection, page } if self.production => {
                if self.control.read(cx).host.parsed.identity == *identity { self.keyboard_page(*down, *extend_selection, *page, cx); }
            }
            _ => {}
        }
        cx.notify();
    }
    fn open_attachment(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        if self.closed || self.attachment_open.is_some() { return; }
        let check = cx.background_executor().spawn(async move { super::link_target::prepare_attachment(&path) });
        self.attachment_open = Some(cx.spawn(async move |this, cx| {
            let result = check.await;
            let _ = this.update(cx, |host, cx| {
                host.attachment_open = None;
                if host.closed { return; }
                match result {
                    Ok(path) => cx.open_with_system(&path),
                    Err(message) => {
                        host.message = message.clone();
                        cx.emit(DocumentEvent::Failure(message));
                        cx.notify();
                    }
                }
            });
        }));
    }
    pub(super) fn selection_changed(&mut self, reveal: bool, cx:&mut Context<Self>) {
        self.outline_follow_input();
        if self.queries.search.hit.is_some_and(|(_, hit)| hit != self.control.read(cx).host.selection) {
            self.queries.search.hit = None;
        }
        self.panes[self.active_pane].reveal_selection=reveal;
        self.sync_selection(cx);
        self.refresh_toolbar_marks(cx);
        self.toc_selection_changed(cx);
        self.schedule_stats(cx);
        cx.emit(DocumentEvent::Status);
    }
    fn history(&mut self, redo: bool, cx: &mut Context<Self>) {
        if self.production {
            self.session_history(redo, cx);
            return;
        }
        if let Err(error) = self.control.read(cx).prepare_unmount() {
            self.message = error.to_string();
            return;
        }
        let result = (|| {
            let revision = self.port.status()?.revision;
            let (revision, selection) = self.port.history(revision, redo)?;
            let status = self.port.status()?;
            let input = self.port.read_window(revision, 0..status.byte_length)?;
            self.control.update(cx, |view, cx| {
                let generation = view.host.parsed.identity.view_generation + 1;
                view.update_window(input, generation, WindowContext::Complete, cx)?;
                if let Some(selection) = selection {
                    view.select(selection, cx);
                }
                Ok::<_, ControlError>(())
            })
        })();
        self.message = match result {
            Ok(()) => if redo {
                crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_text("host.redone")
            } else {
                crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_text("host.undone")
            }
            .into(),
            Err(error) => error.to_string(),
        };
    }
    fn toggle_hidden(&mut self, cx: &mut Context<Self>) {
        if let Err(error)=self.ready(cx) { self.report(error,cx); return; }
        self.remember_resources(cx);
        if !self.hidden {
            // hide 会释放排版几何；关闭后台标签时仍需知道最后看见的正文位置。
            self.panes[self.active_pane].last_visible_position = self.workspace_reading_position(cx);
        }
        self.hidden=!self.hidden;
        if self.hidden {self.quick.cancel();self.metadata.front_matter_entry=None;}
        for pane in 0..self.panes.len() {
            if self.hidden {
                self.panes[pane].viewport.saved_scroll=self.panes[pane].scroll.offset();
                self.panes[pane].clear_scrollbar();
                self.pause_pane(pane,cx);
            }
            for mount in &self.panes[pane].viewport.mounts {
                let result=mount.view.update(cx,|view,cx| if self.hidden {view.hide(cx)} else {view.restore(cx)});
                if let Err(error)=result {self.message=error.to_string();}
            }
            if !self.hidden {
                self.panes[pane].scroll.set_offset(self.panes[pane].viewport.saved_scroll);
                self.schedule_pane(pane,16,cx);
            }
        }
        cx.notify();
    }

    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.close_prompt || self.saving || self.navigating || window.has_active_prompt() {
            return false;
        }
        let failed = self.has_failed_input(cx);
        if let Err(error) = self.ready_for_close(failed, cx) {
            self.message = error.to_string();
            cx.notify();
            return false;
        }
        let status = match self.port.status() {
            Ok(status) => status,
            Err(error) => {
                self.message = error.to_string();
                cx.notify();
                return false;
            }
        };
        if !status.dirty && !failed {
            match self.port.close(false) {
                Ok(()) => {
                    let _ = self.control.update(cx, |view, cx| view.detach(false, cx));
                    return true;
                }
                Err(error) => {
                    self.message = error.to_string();
                    cx.notify();
                    return false;
                }
            }
        }
        self.close_prompt = true;
        self.control
            .update(cx, |view, _| view.host.set_readonly(true));
        let response = crate::ui::dialogs::confirm_document_close(self.title_message(), failed, window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let choice = response.await;
            let _ = this.update_in(cx, |host, window, cx| {
                host.close_prompt = false;
                host.control
                    .update(cx, |view, _| view.host.set_readonly(false));
                match choice {
                    crate::ui::dialogs::SaveChoice::Save => host.save(true, window, cx),
                    crate::ui::dialogs::SaveChoice::Discard => match host.port.close(true) {
                        Ok(()) => {
                            let _ = host.control.update(cx, |view, cx| view.detach(true, cx));
                            window.remove_window();
                        }
                        Err(error) => host.message = error.to_string(),
                    },
                    crate::ui::dialogs::SaveChoice::Cancel => {}
                }
                cx.notify();
            });
        })
        .detach();
        false
    }
    fn save(&mut self, close_after: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving || self.navigating {
            return;
        }
        if let Err(error) = self.control.read(cx).prepare_unmount() {
            self.message = error.to_string();
            cx.notify();
            return;
        }
        let status = match self.port.status() {
            Ok(status) => status,
            Err(error) => {
                self.message = error.to_string();
                cx.notify();
                return;
            }
        };
        if let Some(path) = status.path {
            self.save_path(path.into(), close_after, window, cx);
            return;
        }
        let response = match self.prompt_save_path(window, cx) {
            Ok(response) => response,
            Err(error) => { self.report(error, cx); return; }
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = response.await;
            let _ = this.update_in(cx, |host, window, cx| {
                match result {
                    Ok(Some(path)) => host.save_path(path, close_after, window, cx),
                    Ok(None) => {},
                    Err(error) => host.report(error, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn save_path(
        &mut self,
        path: std::path::PathBuf,
        close_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (port, snapshot) = match self.begin_save(cx) {
            Ok(captured) => captured,
            Err(error) => { self.report(error, cx); return; }
        };
        if close_after {
            self.control
                .update(cx, |view, _| view.host.set_readonly(true));
        }
        let task = cx
            .background_executor()
            .spawn(async move { port.save_captured(snapshot, Some(path), false) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |host, window, cx| {
                host.saving = false;
                host.control
                    .update(cx, |view, _| view.host.set_readonly(false));
                match result {
                    Ok(revision) => {
                        host.refresh_status(cx);
                        host.message = crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_format("host.saved", &[("revision", &revision.to_string())]);
                        if close_after {
                            match host.port.close(false) {
                                Ok(()) => {
                                    let _ =
                                        host.control.update(cx, |view, cx| view.detach(false, cx));
                                    window.remove_window();
                                }
                                Err(error) => host.message = error.to_string(),
                            }
                        }
                    }
                    Err(error) => host.message = error.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

pub(crate) async fn shared_emoji_catalog() -> Result<std::sync::Arc<super::emoji::EmojiCatalog>, String> {
    use std::sync::{Arc, OnceLock, Weak};
    // 只保留弱引用：最后一个使用者释放后，元数据索引可回收；并发需求合并。
    static CATALOG: OnceLock<tokio::sync::Mutex<Weak<super::emoji::EmojiCatalog>>> =
        OnceLock::new();
    let mut cache = CATALOG
        .get_or_init(|| tokio::sync::Mutex::new(Weak::new()))
        .lock()
        .await;
    if let Some(catalog) = cache.upgrade() {
        return Ok(catalog);
    }
    let path = std::env::temp_dir()
        .join("nomo-gpui-control-resources")
        .join("emoji")
        .join("catalog-v1.json");
    let payload = super::native_emoji::load_at(path).await?;
    let catalog = Arc::new(super::emoji::EmojiCatalog::from_payload(
        payload.version.into(),
        payload.en,
        payload.zh,
        payload.shortcodes,
    )?);
    *cache = Arc::downgrade(&catalog);
    Ok(catalog)
}
