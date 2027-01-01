//! 可独立挂载的 NomoMark 视图。滚动、窗口选择、正文和历史由外部宿主持有。
use super::{
    commands::{self, EditIntent},
    host::WindowHostAdapter,
    mapping::{local_range, utf8_to_utf16, utf16_to_utf8},
    paint::paint_block,
    parse::InlineFormat,
    protocol::*,
    resources::ResourceAdapter,
    table::{CellTarget, ImplicitCell},
};
use crate::{
    editor::{self, ViewMode},
    embeds::EmbedStore,
    images::ImageStore,
    layout::{Caret, layout_text, paint_box},
    markdown::render::{
        BlockLayout, DisplayItem, MapSeg, RenderEnv, layout_parsed,
    },
    settings::Settings,
    theme::{Family, Theme},
};
use gpui::{
    App, AvailableSpace, Bounds, ContentMask, Context, CursorStyle, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    GlobalElementId, IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Render, Style, UTF16Selection, Window, div, point, prelude::*, px,
    relative, size,
};
use std::{cell::RefCell, ops::Range, path::PathBuf, rc::Rc};
#[path = "selection_drag.rs"]
mod selection_drag;
#[path = "gutter_selection.rs"]
mod gutter_selection;
pub(crate) use gutter_selection::GUTTER_CURSOR;
#[path = "object_ui.rs"]
mod object_ui;
#[path = "composition.rs"]
mod composition;
#[path = "search_highlights.rs"]
pub(super) mod search_highlights;
#[path = "spell_check.rs"]
mod spell_check;
#[path = "keyboard.rs"]
mod keyboard;
#[cfg(test)]
#[path = "smart_tab_tests.rs"]
mod smart_tab_tests;
#[path = "quick_insert_view.rs"]
mod quick_insert_view;
#[path = "table_controls.rs"]
mod table_controls;
#[path = "table_handles.rs"]
mod table_handles;
#[path = "table_motion.rs"]
mod table_motion;
#[path = "table_clipboard.rs"]
mod table_clipboard;
#[path = "node_controls.rs"]
mod node_controls;
#[path = "context_menu.rs"]
mod context_menu;
#[path = "context_menu_ui.rs"]
mod context_menu_ui;
#[path = "context_image.rs"]
mod context_image;
#[path = "image_controls.rs"]
mod image_controls;
#[path = "code_ui.rs"]
mod code_ui;

gpui::actions!(nomo_mark, [Dismiss, SoftBreak, DeleteWordRight, SelectPageUp, SelectPageDown, PastePlain, ParagraphBefore, ParagraphAfter,
    MoveParagraphUp, MoveParagraphDown, SelectParagraphUp, SelectParagraphDown, DeleteTableRow]);

#[cfg(target_os = "macos")]
#[derive(Default)]
struct ImeGeometry {
    caret: Option<Bounds<Pixels>>,
    // 重排可能改变标记文字的行首，即使选区光标的矩形相同。
    needs_update: bool,
}

/// 段旁标记只记录本帧可见行的命中范围和批注索引，浮卡使用同一份几何。
pub(super) struct ReviewRow {
    pub bounds: Bounds<Pixels>,
    pub indices: Vec<usize>,
}

// 同一栏的可见片段共享本帧的悬停候选。实际命中还要等浮层完成 prepaint 后确认。
pub(super) type ReviewHover = Rc<std::cell::Cell<Option<(gpui::HitboxId, usize)>>>;

pub(super) struct ReviewMarks {
    pub identity: WindowIdentity,
    pub book: std::sync::Arc<crate::reviews::Book>,
    pub ranges: Vec<Range<u64>>,
    pub active: Option<usize>,
    pub hover: ReviewHover,
    pub rows: RefCell<Vec<ReviewRow>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DiagnosticKind {
    Lint,
    #[allow(dead_code)]
    Spell,
}

pub(super) struct DiagnosticMarks {
    pub identity: WindowIdentity,
    pub revision: u64,
    pub kind: DiagnosticKind,
    /// 单调不重叠的可见区间（UTF-8 全局字节范围），供 `BlockLayout::source_ranges_rects` 二分查询。
    pub ranges: Vec<Range<u64>>,
}

pub struct NomoMark {
    heading_indicator: node_controls::HeadingIndicator,
    line_numbers: Option<super::line_numbers::Numbers>,
    pub(super) line_origin: super::line_numbers::Origin,
    pub(super) table_scrolls: std::rc::Rc<super::table_widths::TableScrolls>,
    table_ui: Option<Box<table_handles::TableUi>>,
    table_size_picker: bool,
    table_size_hover: Option<(usize, usize)>,
    code_language: Option<code_ui::LanguagePicker>,
    code_copy: Option<code_ui::CopyFeedback>,
    code_scroll_drag: Option<(usize, bool, f32, f32)>,
    pub(super) horizontal_code_fragment: bool,
    pub(super) slice_can_expand: bool,
    pub(super) slice_body_skip: f32,
    pub(super) slice_x: f32,
    pub(crate) code_view_port: Option<super::native_port::NativeWindowPort>,
    code_view_identity: Option<WindowIdentity>,
    block_menu_open: bool,
    front_matter_delete: Option<(u64, u64)>,
    context_menu: Option<context_menu::ContextMenu>,
    context_form: Option<context_image::ImageForm>,
    image_width_hover: Option<image_controls::ImageWidthHover>,
    pub(crate) context_history: (bool, bool),
    cell_selection: Option<table_clipboard::CellSelection>,
    table_drag_anchor: Option<(usize, usize, usize)>,
    selection_drag: Option<selection_drag::Drag>,
    gutter_drag: Option<gutter_selection::GutterDrag>,
    implicit_cell: Option<(WindowIdentity, ImplicitCell)>,
    pub(super) search_hit: Option<DocumentSelection>,
    expanded_image: super::source_view::Expanded,
    pub(super) review_marks: Option<ReviewMarks>,
    pub(super) lint_marks: Option<DiagnosticMarks>,
    pub(super) spell_marks: Option<DiagnosticMarks>,
    spell_state: Option<Box<spell_check::ViewSpellState>>,
    pub(super) find_marks: Option<Box<search_highlights::VisibleMatches>>,
    pub host: WindowHostAdapter,
    pub mode: ViewMode,
    pub base_dir: Option<PathBuf>,
    pub(crate) workspace_hosted: bool,
    pub(crate) windowed_navigation: bool,
    pub(super) pane_focused: std::cell::Cell<bool>,
    pub(crate) open_profile: Option<crate::open_profile::OpenProfile>,
    focus: FocusHandle,
    blink: crate::ui::caret::CaretBlink,
    layout: Option<Rc<BlockLayout>>,
    layout_key: Option<(LayoutStamp, ViewMode, Vec<Range<usize>>, u64)>,
    device_scale: f32,
    layout_resources: super::resources::ResourceDependencies,
    recheck_restored_images: bool,
    bounds: Option<Bounds<Pixels>>,
    last_allocated_width: Option<f32>,
    visible_bounds: Option<Bounds<Pixels>>,
    composition_templates: super::template_projection::CompositionTemplates,
    external_composition: Option<composition::ExternalComposition>,
    pub(super) foreign_caret: Option<(u64, Bounds<Pixels>)>,
    #[cfg(target_os = "macos")]
    ime_geometry: ImeGeometry,
    preferred_x: Option<f32>,
    // 同一字节既是软换行行尾又是下一行行首时，保留实际选中的视觉侧。
    upstream_caret: Option<u64>,
    pending_page: Option<(f32, f32, Option<u64>)>,
    height: f32,
    history_serial: u64,
    fresh_code_fence: bool,
    menu_open: bool,
    pub(crate) quick_insert: Option<super::quick_insert::QuickInsertSession>,
    slash_range: Option<Range<usize>>,
    menu_index: usize,
    menu_scroll: gpui::ScrollHandle,
    object: Option<object_ui::ObjectEditor>,
    emoji_catalog: Option<std::sync::Arc<super::emoji::EmojiCatalog>>,
    emoji_mode: bool,
    emoji_requested: bool,
    pub(super) auxiliary_input: bool,
    pub(super) auxiliary_block: bool,
    pub(super) auxiliary_embed: bool,
    pub(super) auxiliary_language: Option<String>,
    pub(super) auxiliary_comment: Option<f32>,
    pub(super) auxiliary_math: bool,
    pending_comment_history: Option<bool>,
    pub(crate) pending_block_entry: Option<bool>,
    pub(super) pending_navigation_caret: bool,
    pub(super) pending_block_navigation: Option<bool>,
    pub(super) table_settle: Option<gpui::Task<()>>,
    last_geometry: Option<ControlEvent>,
    horizontal_drag: Option<(usize, f32, f32)>,
}
impl EventEmitter<ControlEvent> for NomoMark {}
impl Focusable for NomoMark {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl NomoMark {
    pub(crate) fn effective_mode(&self) -> ViewMode {
        if self.host.parsed.context.source_only { ViewMode::Source } else { self.mode }
    }
    pub fn new(host: WindowHostAdapter, cx: &mut Context<Self>) -> Self {
        Self {
            search_hit: None,
            expanded_image: None,
            review_marks: None,
            lint_marks: None,
            spell_marks: None,
            spell_state: None,
            find_marks: None,
            heading_indicator: Default::default(),
            line_numbers: None,
            line_origin: Default::default(),
            table_scrolls: Default::default(),
            table_ui: None,
            table_size_picker: false,
            table_size_hover: None,
            code_language: None,
            code_copy: None,
            code_scroll_drag: None,
            code_view_port: None,
            horizontal_code_fragment: false,
            slice_can_expand: false,
            slice_body_skip: 0.0,
            slice_x: 0.0,
            code_view_identity: None,
            block_menu_open: false,
            front_matter_delete: None,
            context_menu: None,
            context_form: None,
            image_width_hover: None,
            context_history: (false, false),
            cell_selection: None,
            table_drag_anchor: None,
            selection_drag: None,
            gutter_drag: None,
            implicit_cell: None,
            host,
            mode: ViewMode::Semantic,
            base_dir: None,
            focus: cx.focus_handle(),
            blink: Default::default(),
            layout: None,
            layout_key: None,
            device_scale: 1.0,
            layout_resources: Default::default(),
            recheck_restored_images: false,
            bounds: None,
            last_allocated_width: None,
            visible_bounds: None,
            composition_templates: Default::default(),
            external_composition: None,
            foreign_caret: None,
            #[cfg(target_os = "macos")]
            ime_geometry: ImeGeometry::default(),
            preferred_x: None,
            upstream_caret: None,
            pending_page: None,
            height: 32.0,
            history_serial: 0,
            fresh_code_fence: false,
            menu_open: false,
            quick_insert: None,
            slash_range: None,
            menu_index: 0,
            menu_scroll: gpui::ScrollHandle::new(),
            object: None,
            emoji_catalog: None,
            emoji_mode: false,
            emoji_requested: false,
            auxiliary_input: false,
            auxiliary_block: false,
            auxiliary_embed: false,
            auxiliary_language: None,
            auxiliary_comment: None,
            auxiliary_math: false,
            pending_comment_history: None,
            pending_block_entry: None,
            pending_navigation_caret: false,
            pending_block_navigation: None,
            workspace_hosted: false,
            windowed_navigation: false,
            pane_focused: Default::default(),
            open_profile: None,
            table_settle: None,
            last_geometry: None,
            horizontal_drag: None,
        }
    }
    pub(super) fn set_editing_locked(&mut self, locked: bool, cx: &mut Context<Self>) {
        if self.host.editing_locked() == locked {
            return;
        }
        self.host.set_editing_locked(locked);
        self.blink.reset();
        if locked {
            self.context_menu = None;
            self.context_form = None;
            self.code_language = None;
            self.block_menu_open = false;
            self.table_size_picker = false;
            self.dismiss_quick_insert(cx);
            self.slash_range = None;
            self.menu_open = false;
            self.emoji_mode = false;
        }
        cx.notify();
    }
    pub fn set_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) -> Result<(), ControlError> {
        if self.host.interaction.composing || self.host.interaction.draft {
            return Err(ControlError::Busy);
        }
        if self.mode != mode { self.end_drag(); }
        self.mode = mode;
        self.table_ui = None;
        self.blink.reset();
        self.cell_selection = None;
        self.implicit_cell = None;
        self.upstream_caret = None;
        self.pending_navigation_caret = false;
        self.context_menu = None;
        self.context_form = None;
        self.code_language = None;
        self.code_copy = None;
        self.dismiss_quick_insert(cx);
        self.invalidate();
        cx.notify();
        Ok(())
    }
    pub fn update_window(
        &mut self,
        window: DocumentWindow,
        generation: u64,
        context: WindowContext,
        cx: &mut Context<Self>,
    ) -> Result<(), ControlError> {
        self.host.replace_window(window, generation, context)?;
        self.table_ui = None;
        self.blink.reset();
        self.heading_indicator = Default::default();
        self.context_menu = None;
        self.context_form = None;
        self.cell_selection = None;
        self.end_drag();
        self.implicit_cell = None;
        self.table_size_picker = false;
        self.code_language = None;
        self.code_copy = None;
        self.block_menu_open = false;
        self.dismiss_quick_insert(cx);
        self.pending_page = None;
        self.upstream_caret = None;
        self.pending_block_entry = None;
        self.fresh_code_fence = false;
        self.pending_navigation_caret = false;
        self.pending_block_navigation = None;
        self.pending_comment_history = None;
        self.menu_open = false;
        self.slash_range = None;
        self.menu_index = 0;
        self.emoji_mode = false;
        self.emoji_requested = false;
        self.invalidate();
        cx.notify();
        Ok(())
    }
    pub(crate) fn refresh_references(&mut self, context: ParseContext, cx: &mut Context<Self>) -> Result<bool, ControlError> {
        let changed = self.host.refresh_references(context)?;
        if changed {
            self.dismiss_quick_insert(cx);
            self.invalidate();
            cx.notify();
        }
        Ok(changed)
    }
    pub fn acknowledge(
        &mut self,
        operation: &str,
        revision: u64,
        cx: &mut Context<Self>,
    ) -> Result<(), ControlError> {
        let previous = self.host.parsed.identity.clone();
        self.host.acknowledge(operation, revision)?;
        self.rekey_layout_identity(&previous);
        if let Some(session) = &mut self.quick_insert {
            if session.matches(&self.host.parsed, self.host.selection) {
                session.identity = self.host.parsed.identity.clone();
            } else { self.dismiss_quick_insert(cx); }
        }
        self.submit(cx);
        self.flush_block_navigation(cx);
        cx.notify();
        Ok(())
    }
    pub(crate) fn rebase_passive(&mut self, revision: u64, edits: &[SourceEdit], cx: &mut Context<Self>) -> Result<(), ControlError> {
        let previous = self.host.parsed.identity.clone();
        self.host.rebase_passive(revision, edits)?;
        self.rekey_layout_identity(&previous);
        cx.notify();
        Ok(())
    }
    pub(crate) fn advance_review(&mut self, revision: u64, cx: &mut Context<Self>) -> Result<(), ControlError> {
        let previous = self.host.parsed.identity.clone();
        self.host.advance_review(revision)?;
        self.rekey_layout_identity(&previous);
        cx.notify();
        Ok(())
    }
    fn rekey_layout_identity(&mut self, previous: &WindowIdentity) {
        // 确认版本或邻窗位移都不改变局部几何，无需丢弃布局再绘制整段正文。
        if let Some((identity, _)) = &mut self.implicit_cell {
            if identity == previous { *identity = self.host.parsed.identity.clone(); }
        }
        if let Some((stamp, ..)) = &mut self.layout_key {
            if &stamp.identity == previous { stamp.identity = self.host.parsed.identity.clone(); }
        }
        self.last_geometry = None;
    }
    pub fn fail(&mut self, message: String, cx: &mut Context<Self>) {
        self.host.submission_failed(message.clone());
        cx.emit(ControlEvent::Failure(message));
        cx.notify();
    }
    pub fn retry(&mut self, cx: &mut Context<Self>) -> Result<(), ControlError> {
        self.host.retry()?;
        self.submit(cx);
        cx.notify();
        Ok(())
    }
    pub fn hide(&mut self, cx: &mut Context<Self>) -> Result<(), ControlError> {
        self.image_width_hover = None;
        self.code_language = None;
        self.code_copy = None;
        self.context_menu = None;
        self.context_form = None;
        self.dismiss_quick_insert(cx);
        self.host.suspend()?;
        self.blink.reset();
        self.implicit_cell = None;
        // 切换标签后恢复输入时不能继续合并隐藏前的编辑。
        self.history_serial += 1;
        self.layout = None;
        self.line_numbers = None;
        self.layout_key = None;
        self.layout_resources = Default::default();
        self.table_settle = None;
        self.pending_page = None;
        self.bounds = None;
        self.visible_bounds = None;
        #[cfg(target_os = "macos")]
        self.clear_ime_geometry();
        self.last_geometry = None;
        self.horizontal_drag = None;
        self.code_scroll_drag = None;
        self.menu_open = false;
        self.slash_range = None;
        cx.notify();
        Ok(())
    }
    pub(crate) fn collect_visible_resources(&self, into: &mut super::resources::ResourceDependencies, cx: &App) {
        if self.visible_bounds.is_some_and(|bounds| !bounds.is_empty()) { self.retain_resources(into, cx); }
    }

    pub(crate) fn recheck_images_after_layout(&mut self) { self.recheck_restored_images = true; }

    pub fn restore(&mut self, cx: &mut Context<Self>) -> Result<(), ControlError> {
        self.host.resume()?;
        self.recheck_restored_images = true;
        cx.notify();
        Ok(())
    }
    pub fn prepare_unmount(&self) -> Result<(), ControlError> {
        self.host
            .interaction
            .prepare_detach(self.host.pending_count(), self.host.presentation)
    }
    pub fn detach(&mut self, discard: bool, cx: &mut Context<Self>) -> Result<(), ControlError> {
        self.image_width_hover = None;
        self.code_language = None;
        self.code_copy = None;
        self.context_menu = None;
        self.context_form = None;
        self.dismiss_quick_insert(cx);
        let identity = self.host.parsed.identity.clone();
        self.host.detach(discard)?;
        self.blink.reset();
        self.last_allocated_width = None;
        self.implicit_cell = None;
        self.layout = None;
        self.line_numbers = None;
        self.layout_key = None;
        self.layout_resources = Default::default();
        self.table_settle = None;
        self.pending_page = None;
        self.bounds = None;
        self.visible_bounds = None;
        self.last_geometry = None;
        self.horizontal_drag = None;
        self.code_scroll_drag = None;
        self.object = None;
        self.pending_comment_history = None;
        self.external_composition = None;
        self.foreign_caret = None;
        #[cfg(target_os = "macos")]
        self.clear_ime_geometry();
        self.menu_open = false;
        self.slash_range = None;
        self.emoji_catalog = None;
        cx.emit(ControlEvent::Released(identity));
        cx.notify();
        Ok(())
    }
    pub fn estimated_bytes(&self) -> usize {
        self.host.parsed.estimated_bytes()
            + self.quick_insert.as_ref().map_or(0,|session|std::mem::size_of_val(session)+session.trigger.capacity()+session.identity.document_id.capacity()+session.identity.window_id.capacity()+session.error.as_ref().map_or(0,String::capacity))
            + self.layout_resources.estimated_bytes()
            + self.line_numbers.as_ref().map_or(0, |numbers| numbers.estimated_bytes())
            + self.host.interaction.table_widths.borrow().estimated_bytes()
            + self.host.pending_bytes()
            + self.composition_templates.estimated_bytes()
            + self.external_composition.as_ref().map_or(0, |composition| composition.estimated_bytes())
            + self
                .layout
                .as_ref()
                .map_or(0, |layout| layout.estimated_bytes())
            + self
                .object
                .as_ref()
                .map_or(0, |object| object.estimated_bytes())
            + self.code_language.as_ref().map_or(0, |picker| picker.estimated_bytes())
            + self.code_copy.as_ref().map_or(0, |feedback| feedback.estimated_bytes())
            + self.host.interaction.code_offsets.len() * 64
            + self.host.interaction.code_wrapped.len() * 32
            + self.code_view_port.as_ref().map_or(0, |port| port.owner.capacity() + port.document_id.capacity())
            + self.code_view_identity.as_ref().map_or(0, |identity| identity.document_id.capacity() + identity.window_id.capacity())
            + self.context_menu.as_ref().map_or(0, |menu| menu.estimated_bytes())
            + self.context_form.as_ref().map_or(0, |form| form.estimated_bytes())
    }
    pub(crate) fn reserve_layout_height(&mut self, height: f32) {
        if self.layout.is_none() && height.is_finite() && height>=1.0 { self.height=height; }
    }
    fn invalidate(&mut self) {
        self.image_width_hover = None;
        self.layout_key = None;
        self.last_geometry = None;
    }
    fn submit(&mut self, cx: &mut Context<Self>) {
        if let Some(event) = self.host.next_submission() {
            cx.emit(event);
        }
    }
    fn input_text(&self) -> &str {
        if let Some(composition) = &self.external_composition { return &composition.text; }
        if local_range(&self.host.parsed.source, self.host.parsed.identity.from_byte, self.host.selection.range()).is_err() {
            return "";
        }
        &self.host.parsed.source
    }
    fn queue_result(&mut self, result: commands::EditResult, group: &str, cx: &mut Context<Self>) -> Result<(), ControlError> {
        self.fresh_code_fence = false;
        self.upstream_caret = None;
        if self.auxiliary_input && self.host.projected_window_bytes(&result.edits)? > super::host::MAX_WINDOW_BYTES {
            return Err(ControlError::Unsupported("对象草稿超过当前窗口预算；请在源码窗口中继续编辑".into()));
        }
        let inserted_details = result.edits.iter().any(|e| e.inserted_text.contains("<details"));
        let previous_selection = self.host.selection;
        self.blink.reset();
        let previous_generation = self.host.parsed.identity.projection_generation;
        if !self.auxiliary_input && !result.edits.is_empty()
            && self.host.projected_window_bytes(&result.edits)? > crate::text_document::MAX_EXTENDED_BYTES {
            self.host.queue_rewindow(result.edits, result.selection, group, result.template_update)?;
        } else {
            self.host.queue_template_edit(result.edits, result.selection, group, result.template_update)?;
        }
        // 编辑后重算目标。保留键入时的悬停抑制和动画，避免退格逐次重播。
        if let Some(ui) = &mut self.table_ui {
            ui.hover = None;
            ui.drag = None;
        }
        self.table_size_picker = false;
        self.code_language = None;
        self.code_copy = None;
        self.block_menu_open = false;
        self.cell_selection = None;
        self.implicit_cell = None;
        let at = self.local_cursor();
        self.context_menu = None;
        self.context_form = None;
        for block in &self.host.parsed.details {
            if block.body.contains(&at) || (inserted_details && block.source.contains(&at)) {
                self.host.interaction.details_open.insert(self.host.parsed.identity.from_byte + block.source.start as u64, true);
            }
        }
        self.invalidate();
        self.submit(cx);
        if self.host.parsed.identity.projection_generation == previous_generation && self.host.selection != previous_selection {
            cx.emit(ControlEvent::SelectionChanged {
                identity: self.host.parsed.identity.clone(),
                selection: self.host.selection,
                reveal: true,
            });
        }
        cx.notify();
        Ok(())
    }
    pub(super) fn queue_derived(&mut self, edits: Vec<SourceEdit>, cx: &mut Context<Self>) -> Result<(), ControlError> {
        self.host.queue_derived(edits)?;
        self.invalidate();
        self.submit(cx);
        cx.notify();
        Ok(())
    }
    fn error(&self, error: ControlError, cx: &mut Context<Self>) {
        match error {
            ControlError::NeedsContext(reason) => cx.emit(ControlEvent::NeedsContext(reason)),
            other => cx.emit(ControlEvent::Failure(other.to_string())),
        }
    }
    pub fn command(&mut self, intent: EditIntent, cx: &mut Context<Self>) {
        if self.host.editing_locked() { return; }
        self.dismiss_quick_insert(cx);
        if matches!(intent, EditIntent::Delete) && self.delete_selected_axis(cx) { return; }
        let implicit_edit = if let Some(cell) = self.active_implicit_cell() {
            let text = match &intent {
                EditIntent::Replace(text) if !text.is_empty() => text,
                EditIntent::Newline | EditIntent::ParagraphBreak | EditIntent::SoftBreak => "<br>",
                EditIntent::Replace(_) | EditIntent::Backspace | EditIntent::Delete => return,
                _ => {
                    self.error(ControlError::Unsupported("请先在空单元格中输入内容".into()), cx);
                    return;
                }
            };
            Some(cell.replace(&self.host.parsed, text))
        } else { None };
        let enter_block = self.effective_mode() == ViewMode::Semantic
            && (matches!(intent, EditIntent::InsertMathBlock)
                || matches!(intent, EditIntent::ParagraphBreak) && self.host.selection.range().is_empty()
                    && super::editing_rules::starts_front_matter(&self.host.parsed, self.local_cursor()));
        let range = self.host.selection.range();
        let identity = &self.host.parsed.identity;
        // 文末图片与虚拟续写行共用一个字节。下方退格只移光标，图右回车只落实已有的续写行。
        let upstream = self.upstream_caret == Some(range.start);
        let image_break = if range.is_empty() && range.start == identity.to_byte
            && matches!((&intent, upstream), (EditIntent::Backspace, false) | (EditIntent::ParagraphBreak, true))
            && self.effective_mode() == ViewMode::Semantic
            && let Some(prefix) = super::editing_rules::shared_image_prefix(&self.host.parsed)
        {
            if !upstream {
                self.select(self.host.selection, cx);
                self.upstream_caret = Some(range.start);
                self.preferred_x = None;
                return;
            }
            Some(prefix)
        } else { None };
        if self.windowed_navigation && matches!(intent, EditIntent::Backspace)
            && self.effective_mode() == ViewMode::Semantic
            && (super::editing_rules::window_edge_heading(&self.host.parsed, self.host.selection).is_some()
                || super::editing_rules::leading_blank_boundary(&self.host.parsed, self.host.selection).is_some())
        {
            cx.emit(ControlEvent::EditOutsideWindow {
                identity: identity.clone(), selection: self.host.selection, intent,
            });
            return;
        }
        let boundary_delete = range.is_empty()
            && ((matches!(intent, EditIntent::Backspace) && range.start == identity.from_byte && identity.from_byte > 0)
                || (matches!(intent, EditIntent::Delete) && range.end == identity.to_byte));
        // 文档末尾的空容器仍可在当前完整窗口删除，不应先交给跨窗口边界的空操作。
        let local_boundary_edit = if boundary_delete && self.effective_mode() == ViewMode::Semantic {
            super::editing_rules::semantic(&self.host.parsed, self.host.selection, &intent)
        } else { None };
        if range.start < identity.from_byte || range.end > identity.to_byte
            || (boundary_delete && local_boundary_edit.is_none()) {
            cx.emit(ControlEvent::EditOutsideWindow {
                identity: identity.clone(),
                selection: self.host.selection,
                intent,
            });
            return;
        }
        if !matches!(intent, EditIntent::Replace(_)) {
            self.history_serial += 1;
        }
        let result = if let Some(result) = implicit_edit { result }
        else if let Some(result) = local_boundary_edit { Ok(result) }
        else if let Some(result) = self.selected_cells_edit(&intent) { result }
        else if let Some(prefix) = image_break {
            commands::apply(&self.host.parsed, self.host.selection, EditIntent::Replace(prefix))
        } else if self.effective_mode() == ViewMode::Semantic {
            commands::apply_semantic(&self.host.parsed, self.host.selection, intent)
        } else {
            commands::apply(&self.host.parsed, self.host.selection, intent)
        };
        match result {
            Ok(result) => {
                let group = format!(
                    "{}:typing:{}",
                    self.host.parsed.identity.window_id, self.history_serial
                );
                match self.queue_result(result, &group, cx) {
                    Ok(()) => {
                        if enter_block { self.pending_block_entry = Some(true); }
                        self.update_completion(cx);
                        self.preferred_x = None;
                    }
                    Err(error) => self.error(error, cx),
                }
            }
            Err(error) => self.error(error, cx),
        }
    }
    fn spanning_table_command(&mut self, intent: Option<super::table::TableIntent>, cx: &mut Context<Self>) {
        let selection = self.host.selection;
        self.with_spanning_table(cx, move |port, revision, range, slice| {
            let html_grid = slice.html;
            let row_offset = slice.first_body_row as usize + usize::from(!slice.html && slice.preceding_bytes != 0);
            let start = range.start;
            let Some(intent) = intent else {
                return Ok(commands::EditResult { edits: vec![SourceEdit { from_byte: start,
                    to_byte: range.end, inserted_text: String::new() }], selection: DocumentSelection::caret(start), template_update: None });
            };
            let semantic = slice.nested || !html_grid && matches!(intent, super::table::TableIntent::Header { enabled: false });
            let parsed = port.table_for_edit(revision, range, semantic)?;
            // 顶层表格的结构操作仅需行与单元格边界，不为全文分配格式事件和布局。
            let range = 0..parsed.source.len();
            let html = html_grid.then(|| super::html_table::HtmlTable::parse(&parsed.source, range.clone())).flatten();
            let markdown = if slice.nested {
                parsed.nodes.iter().find(|node| node.kind == "table").and_then(|node| super::table::Table::at(&parsed, node.source.start))
            } else { (!html_grid).then(|| super::table::Table::from_rows(&parsed.source, range, "", None)).flatten() };
            let (rows, columns) = html.as_ref().map(|t| (t.rows, t.columns))
                .or_else(|| markdown.as_ref().map(|t| (t.rows.len(), t.separator.cells.len()))).ok_or(ControlError::Stale)?;
            use super::table::TableIntent;
            let intent = match intent {
                TableIntent::InsertRow { after: usize::MAX } => TableIntent::InsertRow { after: rows - 1 },
                TableIntent::InsertRowBefore { row: usize::MAX } => TableIntent::InsertRowBefore { row: 0 },
                TableIntent::InsertRow { after } => TableIntent::InsertRow { after: after + row_offset },
                TableIntent::InsertRowBefore { row } => TableIntent::InsertRowBefore { row: row + row_offset },
                TableIntent::DeleteRow { row } => TableIntent::DeleteRow { row: row + row_offset },
                TableIntent::MoveRow { from, to } => TableIntent::MoveRow { from: from + row_offset, to: to + row_offset },
                other => other,
            };
            if intent.would_empty_table(rows, columns) { return Err(ControlError::InvalidRange); }
            if let Some(table) = html { table.edit(&parsed.source, start, intent.html()) }
            else { markdown.ok_or(ControlError::Stale)?.edit(&parsed, selection, intent) }
        });
    }

    fn with_spanning_table(&mut self, cx: &mut Context<Self>, operation: impl FnOnce(
        super::native_port::NativeWindowPort, u64, Range<u64>, crate::text_document::TableSlice
    ) -> Result<commands::EditResult, ControlError> + Send + 'static) {
        let Some(slice) = self.host.parsed.context.table_slice.clone() else { return; };
        let Some(port) = self.code_view_port.clone() else { return; };
        let identity = self.host.parsed.identity.clone();
        let selection = self.host.selection;
        let start = identity.from_byte - slice.preceding_bytes;
        let revision = identity.revision;
        let worker = cx.background_executor().spawn(async move {
            let range = port.segment_range(revision, start, super::session_window::SegmentContent::Table, &super::session_window::WindowRequest::default())?;
            operation(port, revision, range, slice)
        });
        cx.spawn(async move |this, cx| {
            let result = worker.await;
            let _ = this.update(cx, |view, cx| {
                if view.host.parsed.identity != identity || view.host.selection != selection { return; }
                let queued = result.and_then(|result| {
                    view.history_serial += 1;
                    let group = format!("{}:table:{}", identity.window_id, view.history_serial);
                    view.host.queue_rewindow(result.edits, result.selection, &group, result.template_update)
                });
                match queued { Ok(()) => view.submit(cx), Err(error) => view.error(error, cx) }
            });
        }).detach();
    }

    fn tab_across_table(&self, backwards: bool, cx: &mut Context<Self>) -> bool {
        if let Some(slice) = &self.host.parsed.context.table_slice
            && ((backwards && slice.preceding_bytes > 0) || (!backwards && slice.continues))
            && let Some(port) = self.code_view_port.clone()
        {
            let identity = self.host.parsed.identity.clone();
            let start = identity.from_byte - slice.preceding_bytes;
            let byte = if backwards { identity.from_byte - 1 } else { identity.to_byte };
            let revision = identity.revision;
            let task = cx.background_executor().spawn(async move {
                let loaded = port.load_group(revision, byte, None, &super::session_window::WindowRequest::default())?;
                let base = loaded.input.from_byte;
                let parsed = super::parse::ParsedWindow::parse(loaded.input, "table-tab", 0, loaded.context)?;
                if !parsed.context.table_slice.as_ref().is_some_and(|p| base.checked_sub(p.preceding_bytes) == Some(start)) {
                    return Err(ControlError::Stale);
                }
                let at = if let Some(table) = parsed.html_tables.first() {
                    let cell = if backwards { table.cells.last() } else { table.cells.first() };
                    cell.and_then(|cell| cell.runs.first()).map(|run| run.source.start)
                } else {
                    let table = parsed.nodes.iter().find(|node| node.kind == "table").and_then(|node| super::table::Table::at(&parsed, node.source.start)).ok_or(ControlError::InvalidRange)?;
                    let cell = if backwards { table.rows.last().and_then(|row| row.cells.last()) }
                        else { table.rows.first().and_then(|row| row.cells.first()) };
                    cell.map(|cell| cell.start)
                }.ok_or(ControlError::InvalidRange)?;
                Ok::<_,ControlError>(base + at as u64)
            });
            cx.spawn(async move |this,cx| {
                let result=task.await;
                let _=this.update(cx,|view,cx| {
                    if view.host.parsed.identity != identity { return; }
                    match result {
                        Ok(source_byte) => cx.emit(ControlEvent::Navigate { identity, source_byte, focus: true }),
                        Err(error) => view.error(error,cx),
                    }
                });
            }).detach();
            return true;
        }
        false
    }

    pub fn table_command(&mut self, intent: super::table::TableIntent, cx: &mut Context<Self>) {
        let at = self.local_cursor();
        let markdown = super::table::Table::at(&self.host.parsed, at);
        if self.host.parsed.context.table_slice.is_some()
            && !markdown.as_ref().is_some_and(|table| table.can_edit_slice_row(&self.host.parsed, intent))
        {
            self.spanning_table_command(Some(intent), cx);
            return;
        }
        let result = if let Some(table) = self
            .host
            .parsed
            .html_tables
            .iter()
            .find(|table| table.source.contains(&at))
        {
            if intent.would_empty_table(table.rows, table.columns) { return; }
            let intent = intent.html();
            table.edit(
                &self.host.parsed.source,
                self.host.parsed.identity.from_byte,
                intent,
            )
        } else if let Some(table) = markdown {
            if intent.would_empty_table(table.rows.len(), table.separator.cells.len()) { return; }
            table.edit(&self.host.parsed, self.host.selection, intent)
        } else {
            return;
        };
        match result {
            Ok(result) => {
                self.history_serial += 1;
                let group = format!(
                    "{}:table:{}",
                    self.host.parsed.identity.window_id, self.history_serial
                );
                match self.queue_result(result, &group, cx) {
                    Ok(()) => {}
                    Err(error) => self.error(error, cx),
                }
            }
            Err(error) => self.error(error, cx),
        }
    }
    pub fn active_cell(&self) -> Option<(usize, usize)> {
        if let Some(cell) = self
            .host
            .parsed
            .html_tables
            .iter()
            .find_map(|table| table.cell_at(self.local_cursor()))
        {
            return Some((cell.row, cell.column));
        }
        let table = super::table::Table::at(&self.host.parsed, self.local_cursor())?;
        if let Some(cell) = self.active_implicit_cell() {
            return table.implicit_row(cell).map(|row| (row, cell.column));
        }
        table.editing_cell_at(&self.host.parsed, self.local_cursor())
    }
    fn delete_table_row(&mut self, cx: &mut Context<Self>) {
        if self.auxiliary_input || self.effective_mode() != ViewMode::Semantic
            || self.host.presentation != Presentation::Editable || self.host.interaction.protected()
        { return; }
        if let Some(selection) = &self.cell_selection {
            if selection.axis == Some(table_controls::Axis::Row) { self.delete_selected_axis(cx); }
            return;
        }
        let parsed = &self.host.parsed;
        let Ok(range) = local_range(&parsed.source, parsed.identity.from_byte, self.host.selection.range()) else { return; };
        // 跨格选区没有唯一的当前单元格，不能按选区方向误删某一行。
        if !range.is_empty() && !super::table_inline::markdown_cell(parsed, &range)
            && super::table_inline::html_cell(parsed, &range).is_none() { return; }
        if let Some((row, _)) = self.active_cell() {
            self.table_command(super::table::TableIntent::DeleteRow { row }, cx);
        }
    }
    fn insert_paragraph(&mut self, before: bool, cx: &mut Context<Self>) {
        if self.effective_mode() == ViewMode::Semantic {
            if let Some((row, _)) = self.active_cell() {
                let at = self.local_cursor();
                let table_start = self.host.parsed.html_tables.iter().find(|t| t.source.contains(&at)).map(|t| t.source.start)
                    .or_else(|| super::table::Table::at(&self.host.parsed, at).map(|t| t.source.start));
                self.table_command(if before { super::table::TableIntent::InsertRowBefore { row } }
                    else { super::table::TableIntent::InsertRow { after: row } }, cx);
                let target_row = if before { row } else { row + 1 };
                let target = table_start.and_then(|start| {
                    self.host.parsed.html_tables.iter().find(|t| t.source.start == start)
                        .and_then(|t| t.cells.iter().find(|c| c.row == target_row && c.column == 0)).map(|c| c.content.start)
                        .or_else(|| super::table::Table::at(&self.host.parsed, start).and_then(|t| t.rows.get(target_row).and_then(|r| r.cells.first()).cloned()).map(|r| r.start))
                });
                if let Some(at) = target { self.move_to(at, false, cx); }
                return;
            }
        }
        self.command(EditIntent::InsertParagraph { before }, cx);
    }
    pub fn edit_table_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.local_cursor();
        let range = self
            .host
            .parsed
            .html_tables
            .iter()
            .find(|table| table.source.contains(&at))
            .map(|table| table.source.clone())
            .or_else(|| super::table::Table::at(&self.host.parsed, at).map(|table| table.source));
        if let Some(range) = range {
            self.begin_object(range, super::widgets::ObjectKind::TableSize, window, cx);
        }
    }
    // 列表键基于当前视图的最新文本计算，和普通输入一样可以排在尚未确认的按键之后。
    fn apply_list_key(&mut self, result: Result<commands::EditResult, ControlError>, cx: &mut Context<Self>) {
        if self.host.editing_locked() || self.host.interaction.protected() { return; }
        self.history_serial += 1;
        let group = format!("{}:list:{}", self.host.parsed.identity.window_id, self.history_serial);
        if let Err(error) = result.and_then(|edit| self.queue_result(edit, &group, cx)) {
            self.error(error, cx);
        }
    }
    fn tab(&mut self, backwards: bool, cx: &mut Context<Self>) {
        if self.keyboard_protected() { return; }
        if !self.auxiliary_input && self.cell_selection.is_none() && self.active_implicit_cell().is_none()
            && let Some(action) = super::smart_tab::action(&self.host.parsed, self.host.selection, backwards)
        {
            self.preferred_x = None;
            match action {
                super::smart_tab::Action::Move(at) => self.move_to(at, false, cx),
                super::smart_tab::Action::Remove(result) => {
                    self.history_serial += 1;
                    let group = format!("{}:tab:{}", self.host.parsed.identity.window_id, self.history_serial);
                    if let Err(error) = self.queue_result(result, &group, cx) { self.error(error, cx); }
                }
            }
            return;
        }
        if self.effective_mode() == ViewMode::Semantic
            && local_range(&self.host.parsed.source, self.host.parsed.identity.from_byte, self.host.selection.range()).is_err()
        {
            self.command(EditIntent::Indent { outdent: backwards }, cx);
            return;
        }
        if self.effective_mode() == ViewMode::Semantic {
            if let Some(table) = self
                .host
                .parsed
                .html_tables
                .iter()
                .find(|table| table.source.contains(&self.local_cursor()))
            {
                if let Some(cell) = table.next_cell(self.local_cursor(), backwards) {
                    self.move_to(cell.start, false, cx);
                } else if self.tab_across_table(backwards, cx) { return; }
                else if !backwards {
                    if self.host.parsed.context.table_slice.is_some() {
                        let result = super::table::append_slice_row(&self.host.parsed, table.columns, table.source.end);
                        if let Err(error) = result.and_then(|r| self.apply_host_edit(r, cx)) { self.error(error, cx); }
                        return;
                    }
                    let row = table.rows;
                    let source = table.source.start;
                    self.table_command(super::table::TableIntent::InsertRow { after: row - 1 }, cx);
                    if let Some(at) = self
                        .host
                        .parsed
                        .html_tables
                        .iter()
                        .find(|table| table.source.start == source)
                        .and_then(|table| table.cells.iter().find(|cell| cell.row == row))
                        .and_then(|cell| cell.runs.first())
                        .map(|run| run.source.start)
                    {
                        self.move_to(at, false, cx);
                    }
                }
                return;
            }
            if let Some(table) = super::table::Table::at(&self.host.parsed, self.local_cursor()) {
                if let Some(cell) = table.next_cell(&self.host.parsed, self.local_cursor(), self.active_implicit_cell(), backwards) {
                    match cell {
                        CellTarget::Source(at) => self.move_to(at, false, cx),
                        CellTarget::Implicit(cell) => self.select_implicit_cell(cell, cx),
                    }
                    return;
                }
                if self.tab_across_table(backwards, cx) { return; }
                if !backwards {
                    if self.host.parsed.context.table_slice.is_some() {
                        let result = super::table::append_slice_row(&self.host.parsed, table.separator.cells.len(), table.source.end);
                        if let Err(error) = result.and_then(|r| self.apply_host_edit(r, cx)) { self.error(error, cx); }
                        return;
                    }
                    let after = table.rows.len() - 1;
                    let at = table.source.start;
                    self.table_command(super::table::TableIntent::InsertRow { after }, cx);
                    if let Some(table) = super::table::Table::at(&self.host.parsed, at) {
                        if let Some(cell) =
                            table.rows.get(after + 1).and_then(|row| row.cells.first())
                        {
                            self.move_to(cell.start, false, cx);
                        }
                    }
                }
                return;
            }
        }
        let parsed = &self.host.parsed;
        let at = self.local_cursor();
        let code = self.auxiliary_input || parsed.nodes.iter().any(|n| n.kind == "code" && n.source.contains(&at));
        if code || self.effective_mode() == ViewMode::Source {
            self.command(EditIntent::IndentWith { outdent: backwards, unit: cx.global::<Settings>().code_indent.into() }, cx);
        } else if let Some(result) = super::list_commands::tab(parsed, self.host.selection, backwards) {
            self.apply_list_key(result, cx);
        } else if !backwards {
            self.command(EditIntent::Replace("\t".into()), cx);
        } else if self.host.selection.range().is_empty() && at > 0 && parsed.source.as_bytes()[at - 1] == b'\t' {
            self.command(EditIntent::Backspace, cx);
        }
    }
    fn local_cursor(&self) -> usize {
        self.host
            .selection
            .head_byte
            .saturating_sub(self.host.parsed.identity.from_byte)
            .min(self.host.parsed.source.len() as u64) as usize
    }
    pub fn select(&mut self, selection: DocumentSelection, cx: &mut Context<Self>) {
        self.select_with_reveal(selection, true, None, cx);
    }

    fn active_implicit_cell(&self) -> Option<ImplicitCell> {
        let (identity, cell) = self.implicit_cell.as_ref()?;
        let parsed = &self.host.parsed;
        if self.effective_mode() != ViewMode::Semantic || identity != &parsed.identity { return None; }
        let anchor = identity.from_byte + cell.anchor(&parsed.source) as u64;
        (self.host.selection == DocumentSelection::caret(anchor)).then_some(*cell)
    }

    fn select_implicit_cell(&mut self, cell: ImplicitCell, cx: &mut Context<Self>) {
        let parsed = &self.host.parsed;
        let anchor = parsed.identity.from_byte + cell.anchor(&parsed.source) as u64;
        self.select_with_reveal(DocumentSelection::caret(anchor), true, Some(cell), cx);
        self.preferred_x = None;
    }

    fn select_with_reveal(&mut self, selection: DocumentSelection, reveal: bool, implicit: Option<ImplicitCell>, cx: &mut Context<Self>) {
        self.fresh_code_fence = false;
        self.upstream_caret = None;
        self.context_menu = None;
        self.context_form = None;
        self.code_language = None;
        self.code_copy = None;
        self.block_menu_open = false;
        self.table_size_picker = false;
        self.cell_selection = None;
        self.dismiss_quick_insert(cx);
        if self.finish_external_composition(true, cx) { return; }
        self.implicit_cell = implicit.map(|cell| (self.host.parsed.identity.clone(), cell));
        let selection = if self.effective_mode() == ViewMode::Semantic && implicit.is_none() {
            self.host.parsed.styles.selection(selection, self.host.parsed.identity.from_byte)
        } else { selection };
        self.pending_navigation_caret = implicit.is_none() && selection.range().is_empty();
        self.blink.reset();
        self.host.selection = selection;
        self.ensure_horizontal_caret();
        self.history_serial += 1;
        cx.emit(ControlEvent::SelectionChanged {
            identity: self.host.parsed.identity.clone(),
            selection,
            reveal,
        });
        cx.notify();
    }
    // 被动片段只参与绘制，不能校正活动端、展开语法或让内部滚动条追随屏外光标。
    pub(super) fn mirror_selection(&mut self, selection: DocumentSelection, cx: &mut Context<Self>) {
        self.blink.reset();
        let changed = self.host.selection.highlight_in(&self.host.parsed.identity)
            != selection.highlight_in(&self.host.parsed.identity);
        self.host.selection = selection;
        self.pending_navigation_caret = false;
        self.upstream_caret = None;
        self.implicit_cell = None;
        self.context_menu = None;
        self.context_form = None;
        if self.cell_selection.take().is_some() || changed { cx.notify(); }
    }
    /// 会话装载结束当前历史合并组，但不伪造用户移动光标事件。
    pub(crate) fn restore_session_selection(&mut self, selection:DocumentSelection, cx:&mut Context<Self>) {
        self.restore_selection(selection,cx);
        self.history_serial+=1;
    }
    /// 宿主恢复/同步全局选区，不伪造用户选区事件或切换活动输入视图。
    pub(crate) fn restore_selection(&mut self, selection:DocumentSelection, cx:&mut Context<Self>) {
        self.cell_selection = None;
        if self.host.selection != selection {
            self.upstream_caret = None;
            self.implicit_cell = None;
        }
        if self.host.selection != selection { self.context_menu = None; self.context_form = None; }
        self.dismiss_quick_insert(cx);
        self.pending_navigation_caret = false;
        self.host.selection=selection;
        self.blink.reset();
        if self.layout_key.as_ref().is_some_and(|key| key.0.identity == self.host.parsed.identity) {
            self.resolve_navigation_caret(cx);
        }
        self.ensure_horizontal_caret();
        cx.notify();
    }
    /// 宿主已验证目标身份后提交局部编辑；仍走同一乐观事务和会话确认队列。
    pub(crate) fn apply_host_edit(&mut self, result:commands::EditResult, cx:&mut Context<Self>) -> Result<(),ControlError> {
        self.prepare_unmount()?;
        self.history_serial+=1;
        let group=format!("{}:popover:{}",self.host.parsed.identity.window_id,self.history_serial);
        self.queue_result(result,&group,cx)
    }
    fn move_to(&mut self, at: usize, extend: bool, cx: &mut Context<Self>) {
        let ready = self.layout_key.as_ref().is_some_and(|key| key.0.identity == self.host.parsed.identity);
        let at = if ready && self.effective_mode() == ViewMode::Semantic {
            self.layout.as_ref().and_then(|layout| {
                self.host.parsed.styles.nearest_caret(at, |pos| layout.nearest_caret(pos))
            }).unwrap_or(at)
        } else { at };
        if self.effective_mode() == ViewMode::Source
            && let Some(body) = self.host.parsed.image_bodies.iter().find(|b| b.range.start < at && at < b.range.end) {
            let first = body.range.start;
            let page = first + (at-first) / super::source_view::PAGE * super::source_view::PAGE;
            self.expanded_image = Some((first,page));
        }
        let at = self.host.parsed.identity.from_byte + at as u64;
        self.select(
            DocumentSelection {
                anchor_byte: if extend {
                    self.host.selection.anchor_byte
                } else {
                    at
                },
                head_byte: at,
            },
            cx,
        );
        self.pending_navigation_caret = !ready;
    }
    fn move_to_row(&mut self, at: usize, y: f32, extend: bool, cx: &mut Context<Self>) {
        let upstream = self.layout.as_ref().and_then(|layout| layout.caret_at(at)).is_some_and(|(_, top, _)| y < top);
        self.move_to(at, extend, cx);
        self.upstream_caret = upstream.then_some(self.host.selection.head_byte);
        self.ensure_horizontal_caret();
    }
    fn visual_caret_at(&self, at: usize) -> Option<(f32, f32, f32)> {
        self.locate_caret(at).map(Caret::geometry)
    }
    fn locate_caret(&self, at: usize) -> Option<Caret> {
        let layout = self.layout.as_ref()?;
        if let Some(cell) = self.active_implicit_cell() {
            if at == self.local_cursor() {
                return layout.implicit_table_caret(cell);
            }
        }
        let byte = self.host.parsed.identity.from_byte + at as u64;
        layout.locate_caret(at, self.upstream_caret == Some(byte))
    }
    fn horizontal(&mut self, forward: bool, word: bool, extend: bool, cx: &mut Context<Self>) {
        if self.keyboard_protected() {
            return;
        }
        if self.quick_insert.is_some() && !word && !extend {
            let category=self.quick_insert.as_ref().unwrap().category;
            self.quick_insert_step(Some(category),forward,cx);return;
        }
        let source = &self.host.parsed.source;
        let at = self.local_cursor();
        let selected = self.host.selection.range();
        if !extend && !selected.is_empty() {
            self.preferred_x = None;
            let target = if forward {
                selected.end
            } else {
                selected.start
            };
            let identity = &self.host.parsed.identity;
            if target < identity.from_byte || target > identity.to_byte {
                cx.emit(ControlEvent::Navigate {
                    identity: identity.clone(),
                    source_byte: target,
                    focus: true,
                });
            } else {
                self.move_to((target - identity.from_byte) as usize, false, cx);
            }
            return;
        }
        if self.windowed_navigation && !(self.host.parsed.identity.from_byte..=self.host.parsed.identity.to_byte).contains(&self.host.selection.head_byte) {
            cx.emit(ControlEvent::CursorBoundary {
                forward, identity: self.host.parsed.identity.clone(), extend_selection: extend,
                unit: if word { super::navigation::CursorUnit::Word } else { super::navigation::CursorUnit::Grapheme }, delete: false,
            });
            return;
        }
        let unit = if word { super::navigation::CursorUnit::Word } else { super::navigation::CursorUnit::Grapheme };
        let next = if self.effective_mode() == ViewMode::Semantic {
            if self.layout_key.as_ref().is_none_or(|key| key.0.identity != self.host.parsed.identity) { return; }
            let Some(layout) = &self.layout else { return; };
            layout.horizontal_caret(at, unit, forward).unwrap_or(at)
        } else {
            super::navigation::boundary(source, at, unit, forward)
        };
        if next == at || (word && self.windowed_navigation && self.effective_mode() == ViewMode::Source && (next == 0 || next == source.len())) {
            if !self.windowed_navigation {
                cx.emit(ControlEvent::WindowBoundary { forward, identity: self.host.parsed.identity.clone(), extend_selection: extend });
                return;
            }
            cx.emit(ControlEvent::CursorBoundary {
                forward,
                identity: self.host.parsed.identity.clone(),
                extend_selection: extend,
                unit,
                delete: false,
            });
        } else {
            self.preferred_x = None;
            self.move_to(next, extend, cx);
        }
    }
    fn vertical(&mut self, down: bool, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.auxiliary_block && !extend && self.host.selection.range().is_empty() && !self.keyboard_protected() {
            let source = &self.host.parsed.source;
            let at = self.local_cursor();
            if if down { !source[at..].contains('\n') } else { !source[..at].contains('\n') } {
                cx.emit(ControlEvent::ObjectExit { forward: down });
                return;
            }
        }
        if self.keyboard_protected() { return; }
        if self.quick_insert.is_some() && !extend {self.quick_insert_step(None,down,cx);return;}
        if self.menu_open && !extend {
            let count = self.menu_entries(cx).len();
            if count > 0 {
                self.menu_index = if down {
                    (self.menu_index + 1) % count
                } else {
                    (self.menu_index + count - 1) % count
                };
                self.menu_scroll.scroll_to_item(self.menu_index);
                cx.notify();
            }
            return;
        }
        if self.move_in_code(down, extend, false, cx) { return; }
        let Some(layout) = &self.layout else {
            return;
        };
        let Some((x, y, h)) = self.visual_caret_at(self.local_cursor()) else {
            return;
        };
        let x = self.preferred_x.unwrap_or(x);
        self.preferred_x = Some(x);
        if let Some((at, target)) = layout.adjacent_row(x, if down { y + h } else { y }, down) {
            if !extend && self.enter_block_at(at, !down, window, cx) { return; }
            self.move_to_row(at, target, extend, cx);
        } else if self.windowed_navigation {
            cx.emit(ControlEvent::VerticalNavigation {
                down,
                identity: self.host.parsed.identity.clone(),
                extend_selection: extend,
                page: false,
            });
        } else {
            cx.emit(ControlEvent::WindowBoundary { forward: down, identity: self.host.parsed.identity.clone(), extend_selection: extend });
        }
    }
    fn home_end(&mut self, end: bool, extend: bool, cx: &mut Context<Self>) {
        if self.keyboard_protected() { return; }
        let source = &self.host.parsed.source;
        let at = self.local_cursor();
        let target = self.layout.as_ref().and_then(|layout| layout.line_boundary_with_affinity(at, end, self.upstream_caret == Some(self.host.selection.head_byte))).unwrap_or_else(|| if end {
            source[at..]
                .find(['\r', '\n'])
                .map_or(source.len(), |p| at + p)
        } else {
            commands::line_start(source, at)
        });
        self.preferred_x = None;
        self.move_to(target, extend, cx);
        self.upstream_caret = end.then_some(self.host.selection.head_byte);
        self.ensure_horizontal_caret();
    }
    fn copy(&mut self, cut: bool, markdown: bool, cx: &mut Context<Self>) {
        if cut && self.host.editing_locked() { return; }
        let format = CopyFormat::for_command(markdown, cx.global::<Settings>().copy_markdown);
        if let Some(payload) = self.copy_cells(format != CopyFormat::Readable) {
            match payload.map_err(|e| e.to_string()).and_then(|p| p.write(format, cx)) {
                Ok(()) if cut => self.cut_selection(cx),
                Ok(()) => {}
                Err(error) => cx.emit(ControlEvent::Failure(error)),
            }
            return;
        }
        let selection = self.host.selection;
        let Ok(range) = local_range(
            &self.host.parsed.source,
            self.host.parsed.identity.from_byte,
            selection.range(),
        ) else {
            cx.emit(ControlEvent::ClipboardRequest {
                identity: self.host.parsed.identity.clone(),
                selection,
                cut,
                format,
            });
            return;
        };
        if range.is_empty() {
            return;
        }
        let result = if self.effective_mode() == ViewMode::Semantic {
            super::clipboard_content::selected(&self.host.parsed, range, format)
                .map_err(|e| e.to_string()).and_then(|p| p.write(format, cx))
        } else { crate::clipboard::write_text(&self.host.parsed.source[range], cx) };
        match result {
            Ok(()) if cut => self.cut_selection(cx),
            Ok(()) => {}
            Err(error) => cx.emit(ControlEvent::Failure(error)),
        }
    }
    fn cut_selection(&mut self, cx: &mut Context<Self>) {
        // 剪切是独立撤销步骤，不能与前一次格式操作或后续输入合并。
        self.history_serial += 1;
        self.command(EditIntent::Replace(String::new()), cx);
        self.history_serial += 1;
    }
    fn paste(&mut self, plain: bool, cx: &mut Context<Self>) {
        if self.host.editing_locked() { return; }
        let in_code = self.host.parsed.nodes.iter().any(|node| node.kind == "code" && node.source.contains(&self.local_cursor()));
        let implicit = self.active_implicit_cell().is_some();
        if !plain && !self.auxiliary_input && !in_code && !implicit {
            match crate::clipboard::read_images(cx) {
                Ok(Some(inputs)) => {
                    if let Err(error) = self.prepare_unmount() { self.error(error, cx); return; }
                    cx.emit(ControlEvent::InsertImages { identity: self.host.parsed.identity.clone(), selection: self.host.selection, inputs });
                    return;
                }
                Err(error) => { self.error(ControlError::HostFailure(error), cx); return; }
                Ok(None) => {}
            }
        }
        let text: String = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
        let at = self.local_cursor();
        let semantic = self.effective_mode() == ViewMode::Semantic && !self.auxiliary_input;
        let html = if semantic && !plain { crate::clipboard::read_html() } else { None };
        let literal_context = self.host.parsed.nodes.iter().any(|n| n.kind == "code" && n.source.contains(&at))
            || self.host.parsed.inline.iter().any(|s| s.format == InlineFormat::Code && s.content.start <= at && at <= s.content.end);
        let rich_paste = semantic && !plain && !literal_context && !implicit;
        if rich_paste && self.paste_cells(&text, html.as_deref(), cx) { return; }
        let html_cell = super::table_inline::html_cell(&self.host.parsed, &(at..at)).is_some();
        let mut inserted = if !semantic || literal_context || html_cell { text }
            else if plain { super::clipboard_content::literal_paragraphs(&text) }
            else if let Some(html) = html { super::clipboard_content::from_rich_clipboard(&text, &html) }
            else if (text.starts_with("---\n") || text.starts_with("---\r\n")) && !self.host.parsed.source.trim().is_empty() { super::clipboard_content::literal(&text) }
            else { text };
        if inserted.is_empty() { return; }
        if rich_paste && !html_cell {
            if let Some(url) = super::clipboard_content::single_url(&inserted)
                && let Some(wrapped) = self.wrap_selection_as_link(url)
            {
                inserted = wrapped;
            } else {
                inserted = super::clipboard_content::autolink_urls(&inserted);
            }
        }
        if rich_paste && !html_cell
            && let Some(prefix) = super::list_commands::pasted_item_prefix(&self.host.parsed, self.host.selection, &inserted)
        {
            inserted.drain(..prefix);
        }
        self.command(EditIntent::Replace(inserted), cx);
    }

    fn wrap_selection_as_link(&self, url: &str) -> Option<String> {
        let range = self.host.selection.range();
        if range.is_empty() { return None; }
        let local = local_range(&self.host.parsed.source, self.host.parsed.identity.from_byte, range).ok()?;
        if local.len() > 512 { return None; }
        let selected = &self.host.parsed.source[local.clone()];
        if selected.trim().is_empty() || selected.contains(['\n', '\r', '[', ']', '`']) {
            return None;
        }
        if self.host.parsed.events.iter().any(|(event, span)| {
            matches!(event, pulldown_cmark::Event::Start(pulldown_cmark::Tag::Link { .. } | pulldown_cmark::Tag::Image { .. }))
                && span.start < local.end && local.start < span.end
        }) {
            return None;
        }
        let escaped = url.replace('(', "%28").replace(')', "%29");
        Some(format!("[{selected}]({escaped})"))
    }
    pub fn open_menu(&mut self, cx: &mut Context<Self>) {
        self.dismiss_quick_insert(cx);
        self.menu_open = !self.menu_open;
        self.slash_range = None;
        self.menu_index = 0;
        self.emoji_mode = false;
        self.menu_scroll.set_offset(point(px(0.0), px(0.0)));
        cx.notify();
    }
    pub fn set_emoji_catalog(
        &mut self,
        catalog: std::sync::Arc<super::emoji::EmojiCatalog>,
        cx: &mut Context<Self>,
    ) -> Result<(), ControlError> {
        if self.host.presentation == Presentation::Detached {
            return Err(ControlError::Detached);
        }
        self.emoji_catalog = Some(catalog);
        self.emoji_requested = false;
        cx.notify();
        Ok(())
    }
    pub fn emoji_catalog_failed(&mut self, cx: &mut Context<Self>) {
        self.emoji_requested = false;
        cx.notify();
    }
    fn menu_entries(&self, cx: &App) -> Vec<super::menu::MenuEntry> {
        let query = self
            .slash_range
            .as_ref()
            .and_then(|r| self.host.parsed.source.get(r.start + 1..r.end))
            .unwrap_or("");
        if !self.menu_open {
            return Vec::new();
        }
        if self.emoji_mode {
            let chinese = crate::ui::toolbar_i18n::ToolbarLocale::current(cx).is_chinese();
            return self
                .emoji_catalog
                .as_ref()
                .map_or_else(Vec::new, |catalog| {
                    catalog
                        .search(query, 8)
                        .iter()
                        .map(|entry| super::menu::MenuEntry {
                            label: format!("{} {}", entry.unicode, if chinese { &entry.zh } else { &entry.en }),
                            keywords: "",
                            intent: EditIntent::Replace(entry.unicode.clone()),
                        })
                        .collect()
                });
        }
        super::menu::search(query)
    }
    fn accept_menu_or_newline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.request_quick_insert(cx) {return;}
        if self.menu_open {
            if let Some(entry) = self.menu_entries(cx).get(self.menu_index) {
                self.choose_menu(entry.intent.clone(), cx);
            }
            return;
        }
        let at = self.local_cursor();
        // 三个反引号已创建空围栏。紧接的第一次回车只确认入口，直接输入仍写在首行。
        if std::mem::take(&mut self.fresh_code_fence) && self.effective_mode() == ViewMode::Semantic
            && self.host.selection.range().is_empty()
            && super::code_blocks::FencedCode::at(&self.host.parsed, at).is_some_and(|code| code.body == (at..at))
        {
            return;
        }
        let start = commands::line_start(&self.host.parsed.source, at);
        if self.effective_mode() == ViewMode::Semantic && self.host.selection.range().is_empty()
            && self.host.parsed.source[start..at] == *"$$"
            && self.host.parsed.source[at..].split('\n').next().is_some_and(|line| line.trim().is_empty())
            && !self.host.parsed.nodes.iter().any(|n| n.kind == "code" && n.source.contains(&at)) {
            let range = start..at;
            if let Err(error) = self.begin_quick_object(range, super::widgets::ObjectKind::InsertBlockMath, window, cx) { self.error(error, cx); }
            return;
        }
        self.command(
            if self.effective_mode() == ViewMode::Semantic {
                EditIntent::ParagraphBreak
            } else {
                EditIntent::Newline
            },
            cx,
        );
    }
    fn choose_menu(&mut self, intent: EditIntent, cx: &mut Context<Self>) {
        let intent = match intent {
            EditIntent::InsertCodeBlock(_) => EditIntent::InsertCodeBlock(cx.global::<Settings>().default_code_language.clone()),
            other => other,
        };
        if let Some(range) = self.slash_range.take() {
            // 先在同一局部投影计算命令，再把斜杠查询与命令折成一笔源码替换。
            let original = self.host.parsed.clone();
            let base = original.identity.from_byte;
            let mut source = original.source.to_string();
            source.replace_range(range.clone(), "");
            let mut identity = original.identity.clone();
            identity.to_byte = base + source.len() as u64;
            let mut context = original.context.clone();
            crate::markdown_templates::map_templates(
                &mut context.inline_templates,
                [(base + range.start as u64, base + range.end as u64, 0)],
                false,
            );
            let parsed = super::parse::ParsedWindow::from_source_with_context(
                identity,
                source.clone().into(),
                context,
            );
            let selected = DocumentSelection::caret(base + range.start as u64);
            let command = if self.effective_mode() == ViewMode::Semantic { commands::apply_semantic(&parsed, selected, intent) } else { commands::apply(&parsed, selected, intent) };
            match command {
                Ok(result) => {
                    for edit in result.edits.into_iter().rev() {
                        source.replace_range(
                            (edit.from_byte - base) as usize..(edit.to_byte - base) as usize,
                            &edit.inserted_text,
                        );
                    }
                    let mut from = 0;
                    let mut to_old = original.source.len();
                    let mut to_new = source.len();
                    while from < to_old
                        && from < to_new
                        && original.source.as_bytes()[from] == source.as_bytes()[from]
                    {
                        from += 1;
                    }
                    while !super::mapping::edit_boundary(&source, from) || !super::mapping::edit_boundary(&original.source, from)
                    {
                        from -= 1;
                    }
                    while to_old > from
                        && to_new > from
                        && original.source.as_bytes()[to_old - 1] == source.as_bytes()[to_new - 1]
                    {
                        to_old -= 1;
                        to_new -= 1;
                    }
                    while !super::mapping::edit_boundary(&source, to_new)
                        || !super::mapping::edit_boundary(&original.source, to_old)
                    {
                        to_new += 1;
                        to_old += 1;
                    }
                    let edit = SourceEdit {
                        from_byte: base + from as u64,
                        to_byte: base + to_old as u64,
                        inserted_text: source[from..to_new].into(),
                    };
                    self.history_serial += 1;
                    let group = format!(
                        "{}:menu:{}",
                        original.identity.window_id, self.history_serial
                    );
                    match self.host.queue_template_edit(
                        vec![edit],
                        result.selection,
                        &group,
                        result.template_update,
                    ) {
                        Ok(()) => {
                            self.invalidate();
                            self.submit(cx);
                        }
                        Err(error) => self.error(error, cx),
                    }
                }
                Err(error) => self.error(error, cx),
            }
        } else {
            self.command(intent, cx);
        }
        self.menu_open = false;
        cx.notify();
    }
    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.host.interaction.dragging { self.end_drag(); }
        if self.finish_external_composition(true, cx) { return; }
        if self.host.interaction.draft {
            let identity = self.host.parsed.identity.clone();
            if self.inline_editing() { self.finish_comment(true, true, window, cx); }
            else if self.block_editing() { self.finish_object(true, window, cx); }
            if self.host.interaction.draft { return; }
            // 提交可能改变后续节点偏移；本次点击只收尾，不能用旧几何修改下方节点。
            if self.host.parsed.identity != identity { cx.notify(); return; }
        }
        window.focus(&self.focus, cx);
        if !matches!(
            self.host.presentation,
            Presentation::Editable | Presentation::ReadOnly
        ) {
            return;
        }
        if self.effective_mode() == ViewMode::Source && !self.host.parsed.image_bodies.is_empty()
            && let (Some(layout), Some(bounds)) = (&self.layout, self.bounds) {
            let x = f32::from(event.position.x - bounds.origin.x);
            let y = f32::from(event.position.y - bounds.origin.y);
            for item in &layout.items {
                let DisplayItem::Text { map, .. } = item else { continue; };
                for seg in map.iter().filter(|m| !m.exact) {
                    if !layout.source_rects_clipped(seg.source..seg.source_end, y..y+1.0).iter()
                        .any(|(l,t,w,h)| x >= *l && x <= l+w && y >= *t && y <= t+h) { continue; }
                    let Some(body) = self.host.parsed.image_bodies.iter().find(|b| b.range.start <= seg.source+1 && b.range.end >= seg.source_end) else { continue; };
                    let start = body.range.start;
                    self.search_hit = None;
                    self.expanded_image = if seg.source < start { None }
                        else if seg.source_end < body.range.end { Some((start, seg.source_end-1)) }
                        else { Some((start, seg.source)) };
                    self.move_to(start, false, cx);
                    self.invalidate();
                    cx.notify();
                    return;
                }
            }
        }
        use selection_drag::Press;
        if self.code_scroll_down(event, cx) { return; }
        if let (Some(layout), Some(bounds)) = (&self.layout, self.bounds) {
            let x = f32::from(event.position.x - bounds.origin.x);
            let y = f32::from(event.position.y - bounds.origin.y);
            for item in &layout.items {
                match item {
                    DisplayItem::BlockControls { x: ix, y: iy, w, h, source, kind, .. }
                        if !matches!(*kind, "toc" | "diagram-toolbar") && x >= *ix && x <= ix + w && y >= *iy && y <= iy + h => {
                        let range = source.clone();
                        if event.modifiers.shift { continue; }
                        let action = (*kind != "rule" && !self.host.editing_locked()).then(|| Press::Object(range.clone(), super::widgets::ObjectKind::Html));
                        self.begin_node_press(event.position, range, action, cx);
                        return;
                    }
                    DisplayItem::TocLink { x: ix, y: iy, w, h, target, .. }
                        if x >= *ix && x <= ix + w && y >= *iy && y <= iy + h => {
                        if event.modifiers.shift { continue; }
                        let rect = Bounds::new(bounds.origin + point(px(*ix), px(*iy)), size(px(*w), px(*h)));
                        let at = self.hit(event.position).unwrap_or(self.local_cursor());
                        self.begin_node_press(event.position, at..at, Some(Press::Link { target: target.clone(), rect, modifier: false }), cx);
                        return;
                    }
                    DisplayItem::Horizontal {
                        x: ix,
                        y: iy,
                        w,
                        h,
                        content_width,
                        source,
                        offset,
                        ..
                    } if x >= *ix && x <= ix + w && y >= iy + h - 8.0 && y <= iy + h => {
                        let ratio = w / content_width;
                        let value =
                            ((x - ix) / ratio - w / 2.0).clamp(0.0, (content_width - w).max(0.0));
                        offset.set(value);
                        self.horizontal_drag = Some((source.start, x, value));
                        self.host.interaction.horizontal_offsets.insert(
                            self.host.parsed.identity.from_byte + source.start as u64,
                            value,
                        );
                        self.host.interaction.dragging = true;
                        cx.notify();
                        return;
                    }
                    DisplayItem::Disclosure {
                        x: ix,
                        y: iy,
                        size,
                        source,
                        open,
                    } if x >= *ix && x <= ix + size && y >= *iy && y <= iy + size => {
                        if event.modifiers.shift { continue; }
                        if self.host.interaction.protected() {
                            self.error(ControlError::Busy, cx);
                            return;
                        }
                        let base = self.host.parsed.identity.from_byte;
                        let at = *source;
                        self.host.interaction.details_open.insert(base + at as u64, !open);
                        if *open {
                            let selected = self.host.selection.range();
                            let hidden = |range: &Range<usize>| selected.start < base + range.end as u64
                                && base + (range.start as u64) < selected.end;
                            let next = self.host.parsed.nodes.iter()
                                .find(|n| n.kind == "code" && n.source.start == at && hidden(&n.source))
                                .map(|n| n.source.end)
                                .or_else(|| self.host.parsed.details.iter().find(|b| b.source.start == at && hidden(&b.body))
                                    .map(|b| b.title(&self.host.parsed.source).start));
                            if let Some(next) = next {
                                self.select_with_reveal(DocumentSelection::caret(base + next as u64), false, None, cx);
                            }
                        }
                        self.invalidate();
                        cx.notify();
                        return;
                    }
                    DisplayItem::Checkbox {
                        x: ix,
                        y: iy,
                        size,
                        checked,
                        source,
                    } if x >= *ix && x <= ix + size && y >= *iy && y <= iy + size => {
                        if event.modifiers.shift || self.host.editing_locked() { continue; }
                        let from = self.host.parsed.identity.from_byte + *source as u64 + 1;
                        let rect = Bounds::new(bounds.origin + point(px(*ix), px(*iy)), gpui::size(px(*size), px(*size)));
                        self.begin_node_press(event.position, *source..*source, Some(Press::Task { from, checked: *checked, rect }), cx);
                        return;
                    }
                    DisplayItem::CopyButton {
                        x: ix,
                        y: iy,
                        size,
                        text,
                    } if x >= *ix && x <= ix + size && y >= *iy && y <= iy + size => {
                        if let Err(error) = crate::clipboard::write_text(text, cx) {
                            cx.emit(ControlEvent::Failure(error));
                        }
                        return;
                    }
                    _ => {}
                }
            }
        }
        if self.try_press_selection(event) { cx.notify(); return; }
        let link_modifier = event.modifiers.control || event.modifiers.platform;
        if !event.modifiers.shift && (link_modifier || (event.click_count == 1 && !event.modifiers.modified())) {
            let mut target = None;
            self.visit_visible_links(link_modifier, |rect, url| {
                if rect.contains(&event.position) { target = Some((rect, url.to_owned())); }
            });
            if let Some((rect, target)) = target && let Some(at) = self.hit(event.position) {
                self.begin_node_press(event.position, at..at, Some(Press::Link { target, rect, modifier: link_modifier }), cx);
                return;
            }
        }
        if !event.modifiers.shift && let Some(cell) = self.implicit_cell_at(event.position) {
            self.select_implicit_cell(cell, cx);
            self.begin_selection_drag(event.position, None);
            return;
        }
        let object_at = (self.effective_mode() == ViewMode::Semantic && event.click_count <= 2 && !event.modifiers.shift)
            .then(|| {
                let bounds = self.content_bounds()?;
                self.layout.as_ref()?.object_source_at(
                    f32::from(event.position.x - bounds.left()),
                    f32::from(event.position.y - bounds.top()),
                )
            }).flatten();
        let Some(at) = object_at.or_else(|| self.hit(event.position)) else {
            return;
        };
        if event.click_count == 1 && !event.modifiers.shift {
            if object_at.is_some() && let Some(range) = self.image_range_at(at) {
                if self.try_press_image_transfer(event.position, range.clone(), cx) {
                    cx.notify();
                    return;
                }
                self.begin_node_press(event.position, range, None, cx);
                return;
            }
            if let Some((range, _)) = self.block_target(at) {
                self.begin_node_press(event.position, range, Some(Press::Enter(at)), cx);
                return;
            }
        }
        if event.click_count == 2 && !event.modifiers.shift && !self.host.editing_locked() && self.effective_mode() == ViewMode::Semantic
            && !self.host.parsed.context.reference_pending(&(at..at))
        {
            // 带链接的图片先按命中的位图定位，避免外层链接截走双击。
            if object_at.is_some() && let Some(range) = self.image_range_at(at) {
                self.begin_node_press(event.position, range.clone(), Some(Press::Object(range, super::widgets::ObjectKind::Image)), cx);
                return;
            }
            if let Some((range, kind)) = super::table_inline::atom_at(&self.host.parsed, at).and_then(|run| {
                    use super::html_table::InlineAtom;
                    let kind = match run.atom.as_ref()? { InlineAtom::Image { .. } => super::widgets::ObjectKind::Image,
                        InlineAtom::Math(_) => super::widgets::ObjectKind::InlineMath,
                        InlineAtom::Comment(_) | InlineAtom::Footnote(_) => super::widgets::ObjectKind::Html };
                    Some((run.source.clone(), kind))
                }) {
                    self.begin_node_press(event.position, range.clone(), Some(Press::Object(range, kind)), cx); return;
                }
            for (node, range) in &self.host.parsed.events {
                if !range.contains(&at) {
                    continue;
                }
                let kind = match node {
                    pulldown_cmark::Event::Html(html) | pulldown_cmark::Event::InlineHtml(html)
                        if html.to_ascii_lowercase().contains("<img") => Some(super::widgets::ObjectKind::Image),
                    pulldown_cmark::Event::Html(html) | pulldown_cmark::Event::InlineHtml(html)
                        if html.starts_with("<!--") || (range.start == 0 && super::nomo_syntax::front_matter_end(html).is_some()) => Some(super::widgets::ObjectKind::Html),
                    pulldown_cmark::Event::InlineMath(_) => {
                        Some(super::widgets::ObjectKind::InlineMath)
                    }
                    pulldown_cmark::Event::DisplayMath(_) => {
                        Some(super::widgets::ObjectKind::BlockMath)
                    }
                    pulldown_cmark::Event::Start(pulldown_cmark::Tag::Image { .. }) => {
                        Some(super::widgets::ObjectKind::Image)
                    }
                    pulldown_cmark::Event::Start(pulldown_cmark::Tag::Link { .. }) => {
                        Some(super::widgets::ObjectKind::Link)
                    }
                    pulldown_cmark::Event::Start(pulldown_cmark::Tag::CodeBlock(pulldown_cmark::CodeBlockKind::Fenced(info)))
                        if info.split_whitespace().next() == Some("mermaid") => Some(super::widgets::ObjectKind::Mermaid),
                    _ => None,
                };
                if let Some(kind) = kind {
                    let range = range.clone();
                    self.begin_node_press(event.position, range.clone(), Some(Press::Object(range, kind)), cx);
                    return;
                }
            }
        }
        if event.click_count >= 2 && !event.modifiers.shift {
            use selection_drag::Granularity;
            let kind = if event.click_count >= 3 { Granularity::Paragraph } else { Granularity::Word };
            let mut unit = self.pointer_unit(event.position, kind, at);
            self.select_with_reveal(unit.selection, false, None, cx);
            unit.selection = self.host.selection;
            self.begin_selection_drag(event.position, Some(at));
            if let Some(drag) = &mut self.selection_drag { drag.set_unit(kind, unit); }
        } else {
            if let Some(bounds) = self.bounds { self.move_to_row(at, f32::from(event.position.y - bounds.top()), event.modifiers.shift, cx); }
            self.begin_selection_drag(event.position, Some(at));
        }
        self.cell_selection = None;
        self.preferred_x = None;
    }
    fn begin_selection_drag(&mut self, position: Point<Pixels>, at: Option<usize>) {
        self.table_drag_anchor = at.filter(|_| self.effective_mode() == ViewMode::Semantic)
            .and_then(|at| self.table_cell_at(at));
        self.host.interaction.table_drag = None;
        self.gutter_drag = None;
        self.selection_drag = Some(selection_drag::Drag::new(position, self.host.selection));
        self.host.interaction.dragging = true;
    }
    fn mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.end_drag();
            cx.notify();
            return;
        }
        if self.code_scroll_move(event, cx) { return; }
        if let Some((source, start, initial)) = self.horizontal_drag {
            if let (Some(bounds), Some(layout)) = (self.bounds, &self.layout) {
                if let Some(DisplayItem::Horizontal{w,content_width,offset,..})=layout.items.iter().find(|item|matches!(item,DisplayItem::Horizontal{source:range,..}if range.start==source)){
                    let x=f32::from(event.position.x-bounds.origin.x);
                    let value=(initial+(x-start)*content_width/w).clamp(0.0,(content_width-w).max(0.0));offset.set(value);
                    self.host.interaction.horizontal_offsets.insert(self.host.parsed.identity.from_byte+source as u64,value);cx.notify();
                }
            }
            return;
        }
        self.extend_drag_selection(event.position, cx);
    }
    fn mouse_up(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        // 补收快速松手的最后一点。同一点不重复命中，避免标记展开后选区跳动。
        self.extend_drag_selection(event.position, cx);
        self.finish_selection_drag(event, window, cx);
    }
    pub(super) fn finish_selection_drag(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.finish_node_press(event, window, cx) { return true; }
        if self.gutter_drag.is_none() && self.host.interaction.dragging && self.horizontal_drag.is_none() && self.code_scroll_drag.is_none()
            && self.host.selection.range().is_empty() && !event.modifiers.modified()
            && self.host.pending_count() == 0 && let Some(marks) = &self.review_marks
            && marks.identity == self.host.parsed.identity {
            let at = self.host.selection.head_byte;
            if let Some(note) = marks.book.items.iter().find(|r| !r.resolved && !r.detached && r.from <= at && at <= r.to &&
                self.search_hit_rects(DocumentSelection { anchor_byte: r.from, head_byte: r.to })
                    .iter().any(|rect| rect.contains(&event.position))) {
                cx.emit(ControlEvent::Review(Some(note.id.clone())));
            }
        }
        self.finish_gutter_click(cx);
        let continuation = self.selection_drag.as_ref().and_then(selection_drag::Drag::completion);
        self.end_drag();
        cx.notify();
        if let Some((before, after)) = continuation {
            cx.emit(ControlEvent::CompleteLogicalLine {
                identity: self.host.parsed.identity.clone(), selection: self.host.selection, before, after,
                include_ending: self.effective_mode() == ViewMode::Source,
            });
        }
        continuation.is_some()
    }
    pub(super) fn end_drag(&mut self) {
        if self.host.interaction.dragging { self.blink.reset(); }
        if let Some(ui) = &mut self.table_ui { ui.drag = None; }
        self.gutter_drag = None;
        self.selection_drag = None;
        self.table_drag_anchor = None;
        self.host.interaction.table_drag = None;
        self.horizontal_drag = None;
        self.code_scroll_drag = None;
        self.host.interaction.dragging = false;
    }
    fn scroll_horizontal(
        &mut self,
        event: &gpui::ScrollEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scroll_code(event, cx) { return; }
        let delta = event.delta.pixel_delta(px(20.0));
        let dx = if f32::from(delta.x).abs() > 0.01 {
            f32::from(delta.x)
        } else if event.modifiers.shift {
            f32::from(delta.y)
        } else {
            return;
        };
        if self.host.interaction.composing || self.host.interaction.draft {
            return;
        }
        let (Some(bounds), Some(layout)) = (self.bounds, &self.layout) else {
            return;
        };
        let x = f32::from(event.position.x - bounds.origin.x);
        let y = f32::from(event.position.y - bounds.origin.y);
        for item in &layout.items {
            if let DisplayItem::Horizontal {
                x: ix,
                y: iy,
                w,
                h,
                content_width,
                source,
                offset,
                ..
            } = item
            {
                if x >= *ix && x <= ix + w && y >= *iy && y <= iy + h {
                    let value = (offset.get() - dx).clamp(0.0, (content_width - w).max(0.0));
                    offset.set(value);
                    self.host.interaction.horizontal_offsets.insert(
                        self.host.parsed.identity.from_byte + source.start as u64,
                        value,
                    );
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
            }
        }
    }
    fn ensure_horizontal_caret(&mut self) {
        let id = &self.host.parsed.identity;
        if self.dragging_selection() || !(id.from_byte..=id.to_byte).contains(&self.host.selection.head_byte) { return; }
        if self
            .layout_key
            .as_ref()
            .is_none_or(|key| key.0.identity != self.host.parsed.identity)
        {
            return;
        }
        let hit = self.search_hit.filter(|hit| *hit == self.host.selection);
        let base = self.host.parsed.identity.from_byte;
        let Some(layout) = &self.layout else { return; };
        let at = self.local_cursor();
        let implicit = self.active_implicit_cell();
        for item in &layout.items {
            if let DisplayItem::CodeBody { source, w, h, body, .. } = item {
                if source.contains(&at) || (hit.is_some() && source.contains(&at.saturating_sub(1))) {
                    if let Some((left, top, right, bottom)) = hit.and_then(|s| search_highlights::match_bounds(&body.code, s, base)) {
                        let (width, height) = body.viewport(*w, *h);
                        let (x, y) = body.offset.get();
                        let next = (search_highlights::centered_offset(x, width, left, right),
                            search_highlights::centered_offset(y, height, top, bottom));
                        body.offset.set(body.clamp_offset(*w, *h, next));
                    } else {
                        body.reveal(at, *w, *h, self.upstream_caret == Some(self.host.selection.head_byte));
                    }
                    if self.host.parsed.context.code_slice.is_some() { body.offset.set((self.slice_x, self.slice_body_skip)); }
                    self.host.interaction.code_offsets.insert(self.host.parsed.identity.from_byte+source.start as u64, body.offset.get());
                }
            }
            if let DisplayItem::Horizontal {
                source,
                w,
                content_width,
                offset,
                layout,
                ..
            } = item
            {
                if source.start <= at && at <= source.end {
                    if let Some((left, _, right, _)) = hit.and_then(|s| search_highlights::match_bounds(layout, s, base)) {
                        let next = search_highlights::centered_offset(offset.get(), *w, left, right).clamp(0.0, (content_width - w).max(0.0));
                        offset.set(next);
                        self.host.interaction.horizontal_offsets.insert(base + source.start as u64, next);
                        continue;
                    }
                    let caret = if let Some(cell) = implicit { layout.implicit_table_caret(cell).map(Caret::geometry) }
                        else { layout.caret_at_with_affinity(at, self.upstream_caret == Some(self.host.selection.head_byte)) };
                    if let Some((x, _, _)) = caret {
                        let current = offset.get();
                        let in_table = self.host.interaction.table_widths.borrow().contains(self.host.selection.head_byte);
                        let (left, right) = if in_table { (0.0, crate::layout::CARET_WIDTH) } else { (4.0, 6.0) };
                        let next = if x < current + left {
                            x - left
                        } else if x > current + w - right {
                            x - w + right
                        } else {
                            current
                        };
                        let next = next.clamp(0.0, (content_width - w).max(0.0));
                        offset.set(next);
                        self.host.interaction.horizontal_offsets.insert(
                            self.host.parsed.identity.from_byte + source.start as u64,
                            next,
                        );
                    }
                }
            }
        }
    }

    fn implicit_cell_at(&self, position: Point<Pixels>) -> Option<ImplicitCell> {
        if self.effective_mode() != ViewMode::Semantic { return None; }
        let bounds = self.content_bounds()?;
        let local = position - bounds.origin;
        self.layout.as_ref()?.implicit_table_cell_at(f32::from(local.x), f32::from(local.y))
    }

    fn hit(&self, position: Point<Pixels>) -> Option<usize> {
        if self.layout_key.as_ref()?.0.identity != self.host.parsed.identity {
            return None;
        }
        let bounds = self.bounds?;
        let layout = self.layout.as_ref()?;
        let y = f32::from(position.y - bounds.origin.y);
        let at = if y < 0.0 {
            layout.line_boundary(0, false)
        } else if y >= layout.height {
            layout.line_boundary(self.host.parsed.source.len(), true)
        } else {
            layout.pointer_source_at(f32::from(position.x - bounds.origin.x), y)
        }?;
        Some(self.snap_edit_boundary(at))
    }

    fn snap_edit_boundary(&self, at: usize) -> usize {
        crate::text_boundary::floor(&self.host.parsed.source, at)
    }
    pub(crate) fn content_bounds(&self) -> Option<Bounds<Pixels>> {
        (self.layout_key.as_ref()?.0.identity == self.host.parsed.identity).then_some(self.bounds).flatten()
    }
    pub(super) fn measured_body_rows(&self) -> Option<u64> {
        let (stamp, mode, ..) = self.layout_key.as_ref()?;
        if stamp.identity != self.host.parsed.identity || *mode != self.mode { return None; }
        Some(self.line_numbers.as_ref()?.body_count(self.host.parsed.context.starts_mid_line))
    }
    pub(super) fn projected_line_breaks(&self) -> u64 {
        if let Some(numbers) = &self.line_numbers
            && self.layout_key.as_ref().is_some_and(|key| key.0.identity == self.host.parsed.identity) {
            numbers.breaks
        } else {
            crate::text_document::line_count(&self.host.parsed.source)
        }
    }
    pub(super) fn visible_review_layout(&self) -> Option<(&BlockLayout, Point<Pixels>, Bounds<Pixels>)> {
        let bounds = self.content_bounds()?;
        let clip = self.visible_bounds?.intersect(&bounds);
        (!clip.is_empty()).then_some((self.layout.as_deref()?, bounds.origin, clip))
    }
    /// 严格命中当前窗口的正文几何，段间空白不吸附到最近段落。
    pub(crate) fn paragraph_at_y(&self, y: Pixels) -> Option<(Range<usize>, Range<Pixels>)> {
        let parsed = &self.host.parsed;
        let source = self.effective_mode() == ViewMode::Source;
        if self.layout_key.as_ref()?.1 != self.mode
            || !matches!(self.host.presentation, Presentation::Editable | Presentation::ReadOnly)
            || !source && !parsed.context.ancestors.is_empty()
        {
            return None;
        }
        let origin = self.content_bounds()?.top();
        let visible = self.visible_bounds?;
        if !(visible.top()..visible.bottom()).contains(&y) { return None; }
        let local_y = f32::from(y - origin);
        self.layout.as_ref()?.items.iter().find_map(|item| {
            let DisplayItem::Text { x, y: top, layout, map } = item else { return None; };
            let bottom = *top + layout.height();
            if !(*top..bottom).contains(&local_y) { return None; }
            let at = map.first()?.source;
            // 源码按整条物理行选取。易读模式的列表只选当前项的文字，不把下级列表一起选中。
            if (source || *x != 0.0) && self.line_origin.gutter > 0.0
                && local_y < *top + layout.line_height
                && self.line_numbers.as_ref()?.has_label(self.line_origin, *top + layout.line_height / 2.0)
                && (source || parsed.nodes.iter().any(|node| node.kind == "item" && node.source.contains(&at))) {
                return Some((at..map.last()?.source_end, (origin + px(*top))..(origin + px(*top + layout.line_height))));
            }
            // 折叠块正文可能在片段解析中没有父节点，仍可通过实际缩进排除。
            if source || *x != 0.0 || layout.max_line_width() <= 0.0 { return None; }
            let node = parsed.nodes.iter().find(|node| node.parent.is_none()
                && matches!(node.kind, "paragraph" | "heading") && node.source.contains(&at))?;
            Some((node.source.clone(), (origin + px(*top))..(origin + px(bottom))))
        })
    }
    fn visit_visible_links(&self, modifier_held: bool, visit: impl FnMut(Bounds<Pixels>, &str)) {
        if self.auxiliary_input || !matches!(self.host.presentation, Presentation::Editable | Presentation::ReadOnly) { return; }
        if let (Some(layout), Some(bounds), Some(clip)) = (&self.layout, self.content_bounds(), self.visible_bounds)
            && !clip.is_empty()
        {
            if modifier_held {
                super::paint::visit_links(&self.host.parsed, layout, bounds.origin, clip, visit);
            } else if self.layout_resources.has_images() && self.effective_mode() == ViewMode::Semantic {
                super::paint::visit_inline_html_image_links(&self.host.parsed, layout, bounds.origin, clip, visit);
            }
        }
    }
    /// 纸面留白沿用正文命中及选区事件，不创建文档补丁或历史记录。
    pub(crate) fn start_paper_selection(&mut self, position: Point<Pixels>, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.place_caret_at(position, extend, window, cx) {
            // 留白不在编辑器的焦点区域内，防止工作区默认聚焦覆盖刚设置的正文焦点。
            window.prevent_default();
            self.begin_selection_drag(position, None);
        }
    }
    fn place_caret_at(&mut self, position: Point<Pixels>, extend: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.host.interaction.protected() || self.host.presentation != Presentation::Editable { return false; }
        if !extend && let Some(cell) = self.implicit_cell_at(position) {
            window.focus(&self.focus, cx);
            self.select_implicit_cell(cell, cx);
        } else if let (Some(at), Some(bounds)) = (self.hit(position), self.bounds) {
            window.focus(&self.focus, cx);
            self.move_to_row(at, f32::from(position.y - bounds.top()), extend, cx);
            self.preferred_x = None;
        } else {
            return false;
        }
        true
    }
    pub(super) fn focus_empty_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.host.presentation != Presentation::Editable
            || self.host.interaction.protected()
            || self.host.parsed.identity.from_byte != 0
            || !self.host.parsed.source.is_empty()
        {
            return;
        }

        window.focus(&self.focus, cx);
        // 纸面点击继续冒泡时，阻止外层工作区的默认聚焦覆盖编辑器焦点。
        window.prevent_default();
        self.select(DocumentSelection::caret(0), cx);
        self.preferred_x = None;
    }
    /// 当前父容器已采用控件的实际布局高度时返回，用于宿主结束滚动定位。
    pub(in crate::nomo_mark) fn code_dimensions(&self) -> Option<(f32,f32,bool)> {
        self.layout.as_ref()?.items.iter().find_map(|item| match item {
            DisplayItem::CodeBody { w, body, .. } => Some((body.content_width+body.gutter, *w, self.horizontal_code_fragment)),
            _ => None,
        })
    }
    /// Geometry in the unscrolled source slice, including a match that is currently clipped.
    pub(in crate::nomo_mark) fn code_reveal_bounds(&self, search:bool) -> Option<(f32,f32,f32,f32)> {
        let id=&self.host.parsed.identity;
        if self.layout_key.as_ref()?.0.identity != *id { return None; }
        let selection=self.host.selection;
        let local=usize::try_from(selection.head_byte.checked_sub(id.from_byte)?).ok()?;
        self.layout.as_ref()?.items.iter().find_map(|item| {
            let DisplayItem::CodeBody { x,y,source,body,.. }=item else {return None;};
            if !source.contains(&local) && !source.contains(&local.saturating_sub(1)) {return None;}
            let left=x+body.gutter;
            if search && let Some((x1,y1,x2,y2))=search_highlights::match_bounds(&body.code,selection,id.from_byte) {
                return Some((left+x1,y+y1,left+x2,y+y2));
            }
            let (cx,cy,h)=body.code.caret_at_with_affinity(local,self.upstream_caret==Some(selection.head_byte))?;
            Some((left+cx,y+cy,left+cx+1.0,y+cy+h))
        })
    }
    pub(crate) fn measured_height(&self) -> Option<f32> {
        if self.layout_key.as_ref()?.0.identity != self.host.parsed.identity { return None; }
        (self.bounds.is_some_and(|bounds| (f32::from(bounds.size.height) - self.height).abs() < 0.5))
            .then_some(self.height)
    }
    /// 模式切换与历史恢复首帧复用正常布局缓存，仅测量已加载片段，不创建额外视图。
    pub(crate) fn prepare_reading_layout(&mut self, width:Option<f32>, byte:u64, window:&mut Window, cx:&mut Context<Self>) -> Option<(LayoutStamp,f32,Option<f32>)> {
        let width=width.or_else(||self.bounds.map(|bounds|f32::from(bounds.size.width)))?;
        if width<=0.0 {return None;}
        self.prepare_layout(width,window,cx);
        let stamp=self.layout_key.as_ref()?.0.clone();
        Some((stamp,self.height,self.caret_line(byte).map(|(_,y,_)|y)))
    }
    /// 返回当前局部布局的光标行；最终可见性还须等待父容器采用实际高度。
    pub(crate) fn caret_line(&self, byte: u64) -> Option<(WindowIdentity, f32, f32)> {
        let identity = &self.host.parsed.identity;
        if self.layout_key.as_ref()?.0.identity != *identity { return None; }
        let local = byte.checked_sub(identity.from_byte)? as usize;
        if local > self.host.parsed.source.len() { return None; }
        let (_, y, height) = self.visual_caret_at(local)?;
        Some((identity.clone(), y, height))
    }
    /// 从当前布局的屏幕位置提取完整文档字节锚点，供宿主保持阅读位置和同步双栏。
    pub(crate) fn source_at_screen_y(&self, y: f32) -> Option<(u64, f32)> {
        if self.layout_key.as_ref()?.0.identity != self.host.parsed.identity { return None; }
        let bounds=self.bounds?;
        let visible=if self.host.parsed.context.code_slice.is_some() { self.visible_bounds? } else { bounds };
        if visible.is_empty() || y<f32::from(visible.top()) || y>=f32::from(visible.bottom()) {return None;}
        let layout=self.layout.as_ref()?;
        let local=layout.source_at(0.0,y-f32::from(bounds.top()))?;
        let (_,line_y,_)=layout.caret_at(local)?;
        Some((self.host.parsed.identity.from_byte+local as u64,f32::from(bounds.top())+line_y))
    }
    pub fn caret_bounds(&self, byte: u64) -> Option<(WindowIdentity, Bounds<Pixels>)> {
        if let Some(composition) = &self.external_composition {
            if byte == self.host.selection.head_byte { return self.external_caret_bounds(composition.selected.end); }
        }
        self.document_caret_bounds(byte)
    }
    fn document_caret_bounds(&self, byte: u64) -> Option<(WindowIdentity, Bounds<Pixels>)> {
        Some((self.host.parsed.identity.clone(), self.document_caret(byte)?.line))
    }
    pub(super) fn document_caret(&self, byte: u64) -> Option<Caret> {
        if self.layout_key.as_ref()?.0.identity != self.host.parsed.identity {
            return None;
        }
        let bounds = self.bounds?;
        let local = byte.checked_sub(self.host.parsed.identity.from_byte)? as usize;
        if local > self.host.parsed.source.len() {
            return None;
        }
        let local = if self.host.parsed.source.as_bytes().get(local) == Some(&b'<')
            && self.effective_mode() == ViewMode::Semantic
        {
            // 大纲定位到开标签，几何应落到标题文字，避免吸附到上一段末尾。
            self.host.parsed.html_fragments.iter()
                .find(|fragment| fragment.source.start == local && fragment.heading_level.is_some())
                .map_or(local, |fragment| {
                    let cell = &fragment.cells[0];
                    cell.runs.first().map_or(cell.content.start, |run| run.source.start)
                })
        } else {
            local
        };
        for item in &self.layout.as_ref()?.items {
            if let DisplayItem::CodeBody { source, w, h, body, .. } = item {
                if source.contains(&local) && !body.caret_visible(local, *w, *h, self.upstream_caret == Some(byte)) { return None; }
            }
        }
        let mut caret = self.locate_caret(local)?;
        let x = f32::from(caret.line.left());
        let width = f32::from(bounds.size.width);
        let caret_width = crate::layout::CARET_WIDTH;
        // 满宽图片的右缘和正文裁切边界重合，保留一整条可见光标。
        if (width - x).abs() < caret_width { caret.line.origin.x = px((width - caret_width).max(0.0)); }
        caret.line.origin += bounds.origin;
        Some(caret)
    }
    #[cfg(target_os = "macos")]
    fn clear_ime_geometry(&mut self) {
        self.ime_geometry = ImeGeometry::default();
    }
    #[cfg(target_os = "macos")]
    fn update_ime_geometry(&mut self, caret: Option<Bounds<Pixels>>, window: &Window) {
        if !self.host.interaction.composing
            || self.host.presentation != Presentation::Editable
            || !self.focus.is_focused(window)
            || !window.is_window_active()
        {
            self.clear_ime_geometry();
            return;
        }
        let Some(caret) = caret else {
            self.ime_geometry.needs_update = true;
            return;
        };
        if self.ime_geometry.needs_update || self.ime_geometry.caret != Some(caret) {
            self.ime_geometry.caret = Some(caret);
            self.ime_geometry.needs_update = false;
            // GPUI 下一轮从输入处理器取坐标，此时本帧的布局与输入处理器已就绪。
            window.invalidate_character_coordinates();
        }
    }
    /// 弹层使用当前可见窗口几何，不能以整段内容顶部为锚点。
    fn popup_position(&self, width: f32, height: f32, above: bool) -> (f32, f32) {
        let Some(bounds) = self.bounds else {
            return (0.0, 0.0);
        };
        let visible = self.visible_bounds.unwrap_or(bounds);
        let left = f32::from(visible.origin.x - bounds.origin.x).max(0.0);
        let top = f32::from(visible.origin.y - bounds.origin.y).max(0.0);
        let right = left + f32::from(visible.size.width);
        let bottom = top + f32::from(visible.size.height);
        let caret = self
            .caret_bounds(self.host.selection.head_byte)
            .map(|(_, bounds)| bounds);
        let x = caret.map_or(left, |caret| f32::from(caret.origin.x - bounds.origin.x));
        let y = caret.map_or(top, |caret| {
            f32::from(caret.origin.y - bounds.origin.y)
                + if above {
                    -height - 4.0
                } else {
                    f32::from(caret.size.height) + 4.0
                }
        });
        (
            x.clamp(left, (right - width).max(left)),
            y.clamp(top, (bottom - height).max(top)),
        )
    }
    fn report_geometry(&mut self, _window: &Window, cx: &mut Context<Self>) {
        let (Some((stamp, ..)), Some(layout), Some(bounds), Some(visible)) = (
            &self.layout_key,
            &self.layout,
            self.bounds,
            self.visible_bounds,
        ) else {
            return;
        };
        if stamp.identity != self.host.parsed.identity {
            return;
        }
        let rect = |bounds: Bounds<Pixels>| GeometryRect {
            x: bounds.origin.x.into(),
            y: bounds.origin.y.into(),
            width: bounds.size.width.into(),
            height: bounds.size.height.into(),
        };
        let base = self.host.parsed.identity.from_byte;
        let top = f32::from(visible.origin.y - bounds.origin.y).max(0.0);
        let anchor = layout.source_at(0.0, top).unwrap_or(0);
        let anchor_y =
            layout.caret_at(anchor).map_or(top, |(_, y, _)| y) + f32::from(bounds.origin.y);
        let selection = layout
            .source_rects_clipped(
                self.host.selection.highlight_in(&stamp.identity).unwrap_or_default(),
                top..top + f32::from(visible.size.height),
            )
            .into_iter()
            .filter_map(|(x, y, w, h)| {
                if y + h < top || y > top + f32::from(visible.size.height) {
                    return None;
                }
                Some(GeometryRect {
                    x: x + f32::from(bounds.origin.x),
                    y: y + f32::from(bounds.origin.y),
                    width: w,
                    height: h,
                })
            })
            .collect();
        let caret = self
            .caret_bounds(self.host.selection.head_byte)
            .map(|(_, bounds)| bounds);
        let event = ControlEvent::Geometry {
            stamp: stamp.clone(),
            viewport: rect(visible),
            anchor_byte: base + anchor as u64,
            anchor_y,
            caret: caret.map(rect),
            selection,
        };
        if self.last_geometry.as_ref() != Some(&event) {
            self.last_geometry = Some(event.clone());
            cx.emit(event);
        }
        #[cfg(target_os = "macos")]
        self.update_ime_geometry(caret, _window);
    }
    fn layout_height_ready(&self, height: Pixels, window: &Window) -> bool {
        let scale = window.scale_factor();
        let expected = self.height * scale;
        let actual = f32::from(height) * scale;
        // 发布高度已按 GPUI 的测量规则向上取整；仅容许设备边缘的半像素误差。
        let precision = expected.abs().max(actual.abs()) * f32::EPSILON * 4.0;
        (actual - expected).abs() <= 0.5 + precision
    }
    fn prepare_layout(&mut self, width: f32, window: &Window, cx: &mut Context<Self>) {
        let scale = window.scale_factor();
        let proposed = (width * scale).round();
        // GPUI 分别对左右边缘取整，最终宽度与单独取整的测量宽度最多相差一个设备像素。
        // 后续测量沿用已分配的像素宽度；prepaint 更新 bounds 后以本帧真实边缘为准。
        // 隐藏标签会清空命中边界；保留实际宽度，避免恢复首帧的 1px 测量差重置列宽。
        let width = self.bounds.map(|bounds| f32::from(bounds.size.width)).or(self.last_allocated_width)
            .map(|width| (width * scale).round())
            .filter(|actual| *actual > 0.0 && proposed > 0.0 && (*actual - proposed).abs() <= 1.0)
            .unwrap_or(proposed) / scale;
        if width <= 0.0
            || matches!(
                self.host.presentation,
                Presentation::Suspended | Presentation::Detached
            )
        {
            return;
        }
        self.layout_external_composition(width, window, cx);
        self.refresh_code_view_state(cx);
        let dpi_changed = self.device_scale != scale;
        self.device_scale = scale;
        if self.object.is_some() && (dpi_changed || self.layout_key.as_ref().is_none_or(|key| key.0.font_generation != crate::layout::generation())) {
            self.request_object_preview(true, cx);
        }
        let settings = cx.global::<Settings>();
        let metrics = settings.metrics();
        let wrap = settings.wrap();
        let resource_generation = self.layout_resources.generation(cx.global::<ImageStore>(), cx.global::<EmbedStore>());
        let mut stamp = LayoutStamp {
            identity: self.host.parsed.identity.clone(),
            width,
            font_generation: crate::layout::generation(),
            resource_generation,
            zoom: metrics.zoom,
        };
        let selection = self.host.selection.range();
        let base = self.host.parsed.identity.from_byte;
        let local = (selection.start.saturating_sub(base) as usize)
            ..(selection.end.saturating_sub(base) as usize);
        let table_spaces = if self.effective_mode() == ViewMode::Semantic && self.cell_selection.is_none() {
            super::table_inline::trailing_cell_spaces(&self.host.parsed, &local)
        } else { None };
        let revealed = if self.effective_mode() == ViewMode::Semantic && self.focus.is_focused(window) {
            // 拖选期间沿用按下时看到的标记几何。松手再按最终两端展开，避免命中反复横跳。
            if self.dragging_selection() && let Some((stamp, mode, visible, _)) = &self.layout_key
                && stamp.identity == self.host.parsed.identity && *mode == self.mode {
                visible.clone()
            } else if self.cell_selection.is_some() {
                // 选整格时不进入行内编辑，避免 ** 等标记撑高选中的行。
                Vec::new()
            } else {
                self.host.interaction.markers(&self.host.parsed, local).to_vec()
            }
        } else {
            Vec::new()
        };
        use std::hash::{Hash, Hasher};
        let mut configuration = std::collections::hash_map::DefaultHasher::new();
        table_spaces.hash(&mut configuration);
        self.host.interaction.composing.hash(&mut configuration);
        metrics.font_size.to_bits().hash(&mut configuration);
        metrics.line_height.to_bits().hash(&mut configuration);
        window.scale_factor().to_bits().hash(&mut configuration);
        settings.wrap().hash(&mut configuration);
        settings.inline_code_rendering.hash(&mut configuration);
        (settings.code_preview_lines, self.slice_can_expand, self.horizontal_code_fragment).hash(&mut configuration);
        settings.code_line_numbers.hash(&mut configuration);
        let numbered = self.line_origin.gutter > 0.0 && !self.auxiliary_input;
        f32::from(window.viewport_size().height).to_bits().hash(&mut configuration);
        cx.global::<Theme>().dark.hash(&mut configuration);
        self.base_dir.hash(&mut configuration);
        if self.effective_mode() == ViewMode::Source && !self.host.parsed.image_bodies.is_empty() {
            let cursor = self.local_cursor();
            if let Some(hit) = self.search_hit.filter(|hit| *hit == self.host.selection) {
                let at = hit.range().start.saturating_sub(self.host.parsed.identity.from_byte) as usize;
                if let Some(body) = self.host.parsed.image_bodies.iter().find(|b| b.range.contains(&at)) {
                    self.expanded_image = Some((body.range.start, at));
                }
            } else if let Some(body) = self.host.parsed.image_bodies.iter().find(|b| b.range.start < cursor && cursor < b.range.end)
                && self.expanded_image.is_none_or(|(start,_)| start != body.range.start) {
                self.expanded_image = Some((body.range.start, cursor));
            }
            self.expanded_image.hash(&mut configuration);
        }
        self.host.interaction.details_open.hash(&mut configuration);
        self.host.interaction.code_wrapped.hash(&mut configuration);
        self.active_code().hash(&mut configuration);
        self.comment_edit().hash(&mut configuration);
        self.math_edit().hash(&mut configuration);
        self.object_edit_height(window, cx).map(f32::to_bits).hash(&mut configuration);
        self.object_range().hash(&mut configuration);
        self.auxiliary_embed.hash(&mut configuration);
        self.auxiliary_math.hash(&mut configuration);
        self.auxiliary_comment.map(f32::to_bits).hash(&mut configuration);
        if self.auxiliary_comment.is_some() { self.host.selection.head_byte.hash(&mut configuration); }
        let locale = crate::ui::toolbar_i18n::ToolbarLocale::current(cx);
        locale.code().hash(&mut configuration);
        let mut key = (
            stamp.clone(),
            self.mode,
            revealed.clone(),
            configuration.finish(),
        );
        if self.layout_key.as_ref() == Some(&key) {
            // 现有留白足够时，切换行号直接复用排版，不打断输入或重排正文。
            if numbered != self.line_numbers.is_some() {
                self.refresh_line_numbers(numbered, metrics.body_line_height(), cx);
            }
            if self.pending_navigation_caret { self.resolve_navigation_caret(cx); }
            return;
        }
        let mut reuse = crate::layout::TextLayoutReuse::default();
        if let Some(layout) = &self.layout { layout.remember_text(&mut reuse); }
        let reuse = RefCell::new(reuse);
        self.layout_resources = Default::default();
        let mut layout = if self.effective_mode() == ViewMode::Source {
            let mut items = Vec::new();
            let mut y = 0.0;
            let source_lines = super::source_view::lines(&self.host.parsed);
            let source_spans = if self.auxiliary_comment.is_some() || self.auxiliary_embed { vec![Vec::new(); source_lines.len()] }
                else { super::source_view::line_spans(&self.host.parsed, &source_lines, self.auxiliary_language.as_deref()) };
            for (line, mut spans) in source_lines.into_iter().zip(source_spans) {
                let projected = super::source_view::project(&self.host.parsed, line.range.clone(), self.expanded_image,
                    (locale.app_text("editor.expandImageData"), locale.app_text("editor.collapseImageData")));
                let text = projected.as_ref().map_or(&self.host.parsed.source[line.range.clone()], |(s,_)| s.as_str());
                if let Some((_, map)) = &projected {
                    spans = map.iter().filter(|m| !m.exact).map(|m| (m.text.clone(), crate::layout::InlineStyle {
                        color: crate::layout::ColorRole::AccentStrong, ..Default::default()
                    })).collect();
                }
                let spec = if !self.auxiliary_input {
                    line.document_spec(text, spans, projected.as_ref().map(|(_, map)| map.as_slice()), metrics)
                } else if let Some(em) = self.auxiliary_comment {
                    crate::layout::ParaSpec::plain(text.into(), crate::layout::InlineStyle { color: if self.auxiliary_math { crate::layout::ColorRole::Fg } else { crate::layout::ColorRole::AccentStrong }, ..Default::default() },
                        Family::Mono, em * metrics.zoom, em * metrics.zoom * 1.15, crate::layout::Wrap::Greedy)
                } else {
                    let (size, height) = if self.auxiliary_embed { (13.0 * metrics.zoom, 19.5 * metrics.zoom) }
                        else { (metrics.source_size(), metrics.source_line_height()) };
                    let mut spec = crate::layout::ParaSpec::plain(text.into(), Default::default(), Family::Mono,
                        size, height, crate::layout::Wrap::Greedy);
                    spec.spans = spans;
                    spec
                };
                let layout = reuse.borrow_mut().layout(&spec, if self.auxiliary_comment.is_some() { 1_000_000.0 } else { width }, window);
                let height = layout.height();
                items.push(DisplayItem::Text {
                    x: 0.0,
                    y,
                    layout,
                    map: projected.map(|(_,map)| map).unwrap_or_else(|| vec![MapSeg {
                        text: 0..line.range.len(),
                        source: line.range.start,
                        source_end: line.range.end,
                        exact: true,
                    }]),
                });
                y += height;
            }
            BlockLayout { height: y, items }
        } else {
            let theme = cx.global::<Theme>();
            let rgba = gpui::Rgba::from(theme.fg);
            let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            let document_font = crate::theme::font_for(Family::Text, false, false).family;
            let resources = ResourceAdapter {
                images: cx.global::<ImageStore>(),
                embeds: cx.global::<EmbedStore>(),
                em_px: metrics.body_size(),
                device_scale: scale,
                font_family: &document_font,
                dark: theme.dark,
                mermaid: theme.mermaid,
                color: [byte(rgba.r), byte(rgba.g), byte(rgba.b)],
                demands: RefCell::new(Vec::new()),
                dependencies: Default::default(),
            };
            let image_size = |path: &std::path::Path| resources.image_size(path);
            let image_failure = |path: &std::path::Path| resources.images.failure_key(path).map(|key| locale.app_text(key));
            let embed = |kind, source: &str| resources.embed(kind, source);
            let mut measure_revision = std::collections::hash_map::DefaultHasher::new();
            (&stamp.identity, resource_generation, key.3).hash(&mut measure_revision);
            let env = RenderEnv {
                metrics,
                wrap: settings.wrap(),
                base_dir: self.base_dir.as_deref(),
                image_size: &image_size,
                image_failure: &image_failure,
                text_layouts: Some(&reuse),
                table_widths: &self.host.interaction.table_widths,
                table_spaces,
                table_composition: self.host.interaction.marked.clone(),
                table_measure_revision: measure_revision.finish(),
                wide_width: width,
                code_line_numbers: settings.code_line_numbers,
                code_preview_lines: settings.code_preview_lines,
                horizontal_code_fragment: self.horizontal_code_fragment,
                slice_can_expand: self.slice_can_expand,
                inline_code: settings.inline_code_rendering,
                block_open: Some(&self.host.interaction.details_open),
                code_wrapped: &self.host.interaction.code_wrapped,
                source_base: self.host.parsed.identity.from_byte,
                active_code: self.active_code(),
                comment_edit: self.comment_edit(),
                math_edit: self.math_edit(),
                object_edit: self.object_edit_height(window, cx).map(|height| (self.object_range().unwrap(), height)),
                locale,
                embed: &embed,
            };
            let layout = layout_parsed(
                &self.host.parsed,
                &revealed,
                &self.host.interaction.details_open,
                width,
                &env,
                window,
            );
            let demands = resources.demands.into_inner();
            self.layout_resources = resources.dependencies.into_inner();
            if !demands.is_empty() {
                cx.emit(ControlEvent::ResourceDemand {
                    identity: self.host.parsed.identity.clone(),
                    requests: demands,
                });
            }
            layout
        };
        let settle = self.host.interaction.table_widths.get_mut().finish_layout();
        if settle.is_none() || self.host.interaction.composing {
            self.table_settle = None;
        } else if self.table_settle.is_none() && let Some(delay) = settle {
            self.table_settle = Some(cx.spawn(async move |view, cx| {
                cx.background_executor().timer(delay).await;
                let _ = view.update(cx, |view, cx| {
                    view.table_settle = None;
                    view.invalidate();
                    cx.notify();
                });
            }));
        }
        // 空文档和仅含空白的片段也必须具有真实行高、命中位置及 IME 光标。
        let trailing = self.effective_mode() == ViewMode::Semantic && super::editing_rules::trailing_prefix(&self.host.parsed).is_some();
        if layout.items.is_empty() || trailing {
            let spec = crate::layout::ParaSpec::plain(
                String::new(),
                Default::default(),
                Family::Text,
                metrics.body_size(),
                metrics.body_line_height(),
                wrap,
            );
            let text = Rc::new(layout_text(&spec, width, window));
            let y = if layout.items.is_empty() { 0.0 } else { layout.height + metrics.paragraph_gap() };
            layout.height = y + text.height();
            layout.items.push(DisplayItem::Text {
                x: 0.0,
                y,
                layout: text,
                map: vec![MapSeg {
                    text: 0..0,
                    source: self.host.parsed.source.len(),
                    source_end: self.host.parsed.source.len(),
                    exact: true,
                }],
            });
        }
        let old = self.height;
        if let Some(slice) = &self.host.parsed.context.table_slice {
            for item in &mut layout.items {
                if let DisplayItem::Horizontal { offset, .. } = item {
                    *offset = self.table_scrolls.offset(base.saturating_sub(slice.preceding_bytes));
                }
            }
        }
        // 状态仅随当前布局内的滚动容器存活，不累积历史段落或已关闭视图。
        let horizontal_sources: std::collections::BTreeSet<_> = layout.items.iter().filter_map(|item| {
            if let DisplayItem::Horizontal { source, .. } = item { Some(base + source.start as u64) } else { None }
        }).collect();
        self.host.interaction.horizontal_offsets.retain(|at, _|
            horizontal_sources.contains(at) || (self.auxiliary_comment.is_some() && *at == 0));
        for item in &layout.items {
            if let DisplayItem::CodeBody { source, w, h, body, .. } = item {
                if let Some(offset) = self.host.interaction.code_offsets.get(&(base+source.start as u64)) {
                    body.offset.set(body.clamp_offset(*w, *h, *offset));
                }
                if self.host.parsed.context.code_slice.is_some() { body.offset.set((self.slice_x, self.slice_body_skip)); }
            }
            if let DisplayItem::Horizontal {
                source,
                offset,
                w,
                content_width,
                ..
            } = item
            {
                if self.host.parsed.context.table_slice.is_none() && let Some(value) = self
                    .host
                    .interaction
                    .horizontal_offsets
                    .get(&(base + source.start as u64))
                {
                    offset.set(value.clamp(0.0, (content_width - w).max(0.0)));
                }
            }
        }
        if self.auxiliary_comment.is_some() {
            if let Some((caret, _, _)) = layout.caret_at(self.local_cursor()) {
                let old = self.host.interaction.horizontal_offsets.get(&0).copied().unwrap_or(0.0);
                let offset = old.min(caret).max(caret - width + 2.0 * metrics.zoom).max(0.0);
                self.host.interaction.horizontal_offsets.insert(0, offset);
                for item in &mut layout.items { if let DisplayItem::Text { x, .. } = item { *x -= offset; } }
            }
        }
        if self.host.parsed.context.code_slice.is_none() || self.effective_mode() == ViewMode::Source {
            layout.height = layout.height.max(self.auxiliary_comment.map_or(metrics.body_line_height(), |em| em * metrics.zoom * 1.15));
        }
        // GPUI 对测量尺寸向上取整；分组高度及就绪判断必须发布同一个设备像素高度。
        self.height = (layout.height * window.scale_factor()).ceil() / window.scale_factor();
        stamp.resource_generation = self.layout_resources.generation(cx.global::<ImageStore>(), cx.global::<EmbedStore>());
        key.0 = stamp.clone();
        self.layout = Some(Rc::new(layout));
        self.layout_key = Some(key);
        #[cfg(target_os = "macos")]
        if self.host.interaction.composing {
            self.ime_geometry.needs_update = true;
        }
        self.resolve_navigation_caret(cx);
        // 标签宽度变化即使不改变整段高度，也要更新同一位置的命中区和输入控件。
        if self.inline_editing() || self.block_editing() || self.layout.as_ref().is_some_and(|layout| !layout.comment_rects().is_empty()
            || layout.items.iter().any(|item| matches!(item, DisplayItem::CodeHeader { .. }))) { cx.notify(); }
        self.resolve_page_cursor(cx);
        self.ensure_horizontal_caret();
        self.refresh_line_numbers(numbered, metrics.body_line_height(), cx);
        if (old - self.height).abs() > 0.1 || self.host.parsed.context.code_slice.is_some() {
            cx.emit(ControlEvent::HeightChanged {
                stamp: stamp.clone(),
                height: self.height,
            });
            cx.notify();
        }
        // 宿主还没提交初始高度前保持 Preparing；下一帧用实际布局验证后开放输入。
        if self
            .bounds
            .is_some_and(|b| self.layout_height_ready(b.size.height, window))
        {
            if let Ok(event) = self.host.mark_layout_ready(stamp, self.height) {
                cx.emit(event);
            }
        }
    }
    fn refresh_line_numbers(&mut self, numbered: bool, height: f32, cx: &mut Context<Self>) {
        let Some(layout) = &self.layout else { return; };
        self.line_numbers = numbered.then(|| super::line_numbers::Numbers::new(&self.host.parsed.source, layout, height));
        cx.emit(ControlEvent::ResourceUsage {
            identity: self.host.parsed.identity.clone(),
            parsed_bytes: self.host.parsed.estimated_bytes(),
            layout_bytes: self.host.interaction.table_widths.borrow().estimated_bytes() + layout.estimated_bytes()
                + self.line_numbers.as_ref().map_or(0, |numbers| numbers.estimated_bytes()),
            pending_bytes: self.host.pending_bytes(),
        });
    }
    fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &App) {
        let animate_theme = Theme::ui_transition_active(cx);
        let Some(layout) = &self.layout else {
            return;
        };
        let mut theme = Theme::ui(cx);
        let focused = self.focus.is_focused(window) || self.windowed_navigation && self.pane_focused.get();
        theme.selection = crate::ui::caret::selection(theme.selection, focused && window.is_window_active());
        let base = self.host.parsed.identity.from_byte;
        let selected = self.host.selection.range();
        let clip = self.visible_bounds.map_or(0.0..f32::from(bounds.size.height), |visible| {
            f32::from(visible.origin.y - bounds.origin.y).max(0.0)..f32::from(visible.origin.y + visible.size.height - bounds.origin.y)
        });
        let lint_marks = self
            .lint_marks
            .as_ref()
            .filter(|marks| marks.identity == self.host.parsed.identity && self.host.pending_count() == 0);
        let spell_marks = self
            .spell_marks
            .as_ref()
            .filter(|marks| marks.identity == self.host.parsed.identity && self.host.pending_count() == 0);
        let mut diagnostics = Vec::new();
        if let Some(marks) = lint_marks {
            diagnostics.push(marks);
        }
        if let Some(marks) = spell_marks {
            diagnostics.push(marks);
        }
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            paint_block(
                layout,
                bounds,
                clip.clone(),
                if self.cell_selection.is_none() { self.host.selection.highlight_in(&self.host.parsed.identity) } else { None },
                &self.host.parsed.source,
                &self.selected_cell_ranges(),
                self.search_hit.filter(|_| self.host.pending_count() == 0).map(|s| s.range()),
                self.find_marks.as_deref().filter(|marks| marks.revision == self.host.parsed.identity.revision && self.host.pending_count() == 0),
                self.review_marks.as_ref().filter(|marks| marks.identity == self.host.parsed.identity && self.host.pending_count() == 0),
                &diagnostics,
                base,
                &theme,
                cx.global::<ImageStore>(),
                window,
                cx,
            );
            if let Some(marked) = &self.host.interaction.marked {
                for (x, y, w, h) in layout.source_rects_clipped(marked.clone(),clip.clone()) {
                    paint_box(
                        Bounds::new(
                            bounds.origin + point(px(x), px(y + h - 1.0)),
                            size(px(w), px(1.0)),
                        ),
                        theme.caret,
                        0.0,
                        None,
                        window,
                    );
                }
            }
            let caret = (self.focus.is_focused(window) && self.host.presentation == Presentation::Editable
                && self.external_composition.is_none() && self.cell_selection.is_none() && selected.is_empty())
                .then(|| self.document_caret(selected.start)).flatten()
                .filter(|caret| self.visible_bounds.is_some_and(|visible| !visible.intersect(&caret.line).is_empty()));
            let steady = self.host.interaction.composing || self.dragging_selection();
            if self.blink.visible(caret.is_some(), steady, window, cx)
                && let Some(caret) = caret
            {
                paint_box(crate::ui::caret::snapped(caret, window), if self.auxiliary_comment.is_some() && !self.auxiliary_math { theme.accent } else { theme.caret }, 0.0, None, window);
            }
            if !self.windowed_navigation { self.paint_external_composition(&theme, window); }
        });
        // 角标位于正文左侧留白，沿用外层编辑区裁切，不能套用正文矩形的裁切。
        if let Some(numbers) = &self.line_numbers {
            let caret = self.focus.is_focused(window).then(|| self.local_cursor());
            numbers.paint(self.line_origin, bounds, caret, &theme, window, cx);
        }
        self.paint_heading_indicator(bounds, &theme, window, cx);
        if animate_theme { window.request_animation_frame(); }
    }
}

impl EntityInputHandler for NomoMark {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.input_text();
        let range = utf16_to_utf8(text, range.start)..utf16_to_utf8(text, range.end);
        if range.start > range.end {
            return None;
        }
        *actual = Some(utf8_to_utf16(text, range.start)..utf8_to_utf16(text, range.end));
        Some(text[range].into())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if let Some(composition) = &self.external_composition {
            return Some(UTF16Selection { range: utf8_to_utf16(&composition.text, composition.selected.start)..utf8_to_utf16(&composition.text, composition.selected.end), reversed: false });
        }
        let text = &self.host.parsed.source;
        let selected = match local_range(
            text,
            self.host.parsed.identity.from_byte,
            self.host.selection.range(),
        ) {
            Ok(range) => range,
            Err(_) => return Some(UTF16Selection { range: 0..0, reversed: false }),
        };
        Some(UTF16Selection {
            range: utf8_to_utf16(text, selected.start)..utf8_to_utf16(text, selected.end),
            reversed: self.host.selection.head_byte < self.host.selection.anchor_byte,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        if let Some(composition) = &self.external_composition { return Some(0..composition.text.encode_utf16().count()); }
        let marked = self.host.interaction.marked.as_ref()?;
        let text = &self.host.parsed.source;
        Some(utf8_to_utf16(text, marked.start)..utf8_to_utf16(text, marked.end))
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.blink.reset();
        if self.finish_external_composition(true, cx) { return; }
        self.composition_templates.clear();
        self.host.interaction.end_composition();
        #[cfg(target_os = "macos")]
        self.clear_ime_geometry();
        self.history_serial += 1;
        cx.emit(ControlEvent::CompositionChanged {
            identity: self.host.parsed.identity.clone(),
            active: false,
        });
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(feature = "automation")]
        crate::frame_profile::input();
        if let Some(ui) = &mut self.table_ui { ui.pause(window.mouse_position()); }
        self.replace_ime(range, text, None, false, cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(feature = "automation")]
        crate::frame_profile::input();
        if let Some(ui) = &mut self.table_ui { ui.pause(window.mouse_position()); }
        self.replace_ime(range, text, selected, true, cx);
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let caret = if let Some(composition) = &self.external_composition {
            self.external_caret_bounds(utf16_to_utf8(&composition.text, range.start))
        } else if local_range(
            &self.host.parsed.source,
            self.host.parsed.identity.from_byte,
            self.host.selection.range(),
        )
        .is_err()
        {
            let identity = &self.host.parsed.identity;
            self.replacement_start().map(|rect| (identity.clone(), rect)).or_else(|| self.document_caret_bounds(
                self.host.selection.range().start.clamp(identity.from_byte, identity.to_byte),
            ))
        } else {
            self.document_caret_bounds(
                self.host.parsed.identity.from_byte
                    + utf16_to_utf8(&self.host.parsed.source, range.start) as u64,
            )
        };
        #[cfg(target_os = "macos")]
        if caret.is_none()
            && self.host.interaction.composing
            && self.host.presentation == Presentation::Editable
            && self.focus.is_focused(_window)
        {
            // AppKit 可能在组字回调之后、绘制之前立即取坐标。
            return Some(self.ime_geometry.caret.unwrap_or_else(|| {
                let area = self.visible_bounds.unwrap_or(_bounds);
                let height = _cx.global::<Settings>().metrics().body_line_height();
                Bounds::new(area.origin, size(px(1.5), px(height)))
            }));
        }
        caret.map(|(_, bounds)| bounds)
    }
    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        if self.external_composition.is_some()
            || local_range(&self.host.parsed.source, self.host.parsed.identity.from_byte, self.host.selection.range()).is_err()
        { return None; }
        Some(utf8_to_utf16(&self.host.parsed.source, self.hit(position)?))
    }
}
impl NomoMark {
    fn update_completion(&mut self, cx: &mut Context<Self>) {
        if self.auxiliary_input || self.host.interaction.composing {
            return;
        }
        let literal = self
            .host
            .parsed
            .nodes
            .iter()
            .any(|node| node.kind == "code" && node.source.contains(&self.local_cursor()));
        if literal {
            self.menu_open = false;
            self.slash_range = None;
            self.emoji_mode = false;
            return;
        }
        let at = self.local_cursor();
        if let Some(query) = super::emoji::query(&self.host.parsed, at) {
            self.slash_range = Some(query.range);
            self.menu_open = true;
            self.menu_index = 0;
            self.emoji_mode = true;
            if self.emoji_catalog.is_none() && !self.emoji_requested {
                self.emoji_requested = true;
                cx.emit(ControlEvent::EmojiCatalogRequested {
                    identity: self.host.parsed.identity.clone(),
                });
            }
        } else {
            self.slash_range = None;
            self.menu_open = false;
            self.emoji_mode = false;
        }
    }
    fn replace_ime(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        mark: bool,
        cx: &mut Context<Self>,
    ) {
        if self.host.editing_locked() { return; }
        self.blink.reset();
        self.fresh_code_fence = false;
        if self.active_implicit_cell().is_some() {
            if mark || self.external_composition.is_some() {
                self.replace_external_composition(range, text, selected, mark, cx);
            } else if !text.is_empty() {
                self.command(EditIntent::Replace(text.into()), cx);
            }
            return;
        }
        if !mark && text == " " && range.is_none() && !self.keyboard_protected() && self.external_composition.is_none()
            && self.effective_mode() == ViewMode::Semantic && !self.auxiliary_input
        {
            if let Some(result) = super::list_commands::complete_prefix(&self.host.parsed, self.host.selection) {
                self.apply_list_key(result, cx);
                return;
            }
        }
        if self.effective_mode() == ViewMode::Semantic && self.host.selection.range().is_empty()
            && self.local_cursor() == self.host.parsed.source.len() && super::editing_rules::trailing_prefix(&self.host.parsed).is_some() {
            if mark || self.external_composition.is_some() { self.replace_external_composition(range, text, selected, mark, cx); }
            else { self.command(EditIntent::Replace(text.into()), cx); }
            return;
        }
        if self.cell_selection.is_some() && !mark && self.external_composition.is_none() {
            self.command(EditIntent::Replace(text.into()), cx);
            return;
        }
        if mark && text.is_empty() && !self.host.interaction.composing { return; }
        if self.external_composition.is_some()
            || (mark && self.host.interaction.marked.is_none() && !self.host.selection.range().is_empty())
            || local_range(&self.host.parsed.source, self.host.parsed.identity.from_byte, self.host.selection.range()).is_err()
        {
            self.replace_external_composition(range, text, selected, mark, cx);
            return;
        }
        let source = &self.host.parsed.source;
        let base = self.host.parsed.identity.from_byte;
        let selected_range = match local_range(source, base, self.host.selection.range()) {
            Ok(range) => range,
            Err(_) if !mark && range.is_none() && !self.host.interaction.composing => {
                cx.emit(ControlEvent::EditOutsideWindow { identity: self.host.parsed.identity.clone(), selection: self.host.selection, intent: EditIntent::Replace(text.into()) });
                return;
            }
            Err(error) => {
                self.error(error, cx);
                return;
            }
        };
        let range = range
            .map(|range| utf16_to_utf8(source, range.start)..utf16_to_utf8(source, range.end))
            .or(self.host.interaction.marked.clone())
            .unwrap_or(selected_range);
        if text == "`" && !mark && !self.keyboard_protected() && !self.auxiliary_input
            && self.effective_mode() == ViewMode::Semantic && range.is_empty()
            && self.host.selection == DocumentSelection::caret(base + range.start as u64)
            && let Some(result) = super::code_blocks::complete_opening(
                &self.host.parsed, range.start, &cx.global::<Settings>().default_code_language,
            )
        {
            self.dismiss_quick_insert(cx);
            self.history_serial += 1;
            let group = format!("{}:code-block:{}", self.host.parsed.identity.window_id, self.history_serial);
            match self.queue_result(result, &group, cx) {
                Ok(()) => self.fresh_code_fence = true,
                Err(error) => self.error(error, cx),
            }
            return;
        }
        #[cfg(target_os = "macos")]
        let initial_ime_caret = if mark && !self.host.interaction.composing && !text.is_empty() {
            self.document_caret_bounds(base + range.start as u64)
                .map(|(_, bounds)| bounds)
        } else {
            None
        };
        let styles = &self.host.parsed.styles;
        let range = if self.effective_mode() == ViewMode::Semantic && !styles.is_empty()
            && !self.host.interaction.composing {
            styles.input_range(range)
        } else { range };
        let mut start = range.start;
        let open_quick = self.quick_insert_input(&range,text,mark,cx);
        self.dismiss_quick_insert(cx);
        if mark && !text.is_empty() && self.host.interaction.marked.is_none() {
            self.composition_templates.begin(&self.host.parsed, &range);
        }
        let template_update = if self.host.interaction.marked.as_ref() == Some(&range) {
            self.composition_templates.cancelled(base, &range, text)
        } else {
            None
        };
        let html_input = self.effective_mode() == ViewMode::Semantic
            && super::table_inline::html_cell(&self.host.parsed, &range).is_some();
        let markdown_cell_input = self.effective_mode() == ViewMode::Semantic
            && super::table_inline::markdown_cell(&self.host.parsed, &range);
        let code_prefix = if self.effective_mode() == ViewMode::Semantic { super::code_blocks::input_prefix(&self.host.parsed, &range) } else { "" };
        let inserted = if html_input {
            match commands::html_replacement(&self.host.parsed, range.clone(), text) {
                Ok((text, _)) => text,
                Err(error) => {
                    self.error(error, cx);
                    return;
                }
            }
        } else if markdown_cell_input {
            super::table_inline::markdown_input(&self.host.parsed.source, start, text)
        } else if !code_prefix.is_empty() && text.contains('\n') {
            text.replace('\n', &format!("\n{code_prefix}"))
        } else {
            text.to_owned()
        };
        let offset = |units| {
            let bytes = utf16_to_utf8(text, units);
            if html_input {
                html_escape::encode_text(&text[..bytes]).len()
            } else if markdown_cell_input {
                super::table_inline::markdown_input(&self.host.parsed.source, start, &text[..bytes]).len()
            } else {
                bytes + text[..bytes].bytes().filter(|byte| *byte == b'\n').count() * code_prefix.len()
            }
        };
        let mut end = start
            + if html_input {
                html_escape::encode_text(text).len()
            } else {
                inserted.len()
            };
        let after = selected
            .map(|r| DocumentSelection {
                anchor_byte: base + (start + offset(r.start)) as u64,
                head_byte: base + (start + offset(r.end)) as u64,
            })
            .unwrap_or(DocumentSelection::caret(base + end as u64));
        let mut edit = SourceEdit {
            from_byte: base + range.start as u64,
            to_byte: base + range.end as u64,
            inserted_text: inserted,
        };
        if self.effective_mode() == ViewMode::Semantic && !range.is_empty() && !self.host.interaction.composing {
            self.host.parsed.styles.balance(&self.host.parsed.source, range.clone(), &mut edit.inserted_text, false);
        }
        if html_input && text.len() <= super::session_window::policy().group_bytes as usize {
            if let Err(error) =
                commands::validate_html_edits(&self.host.parsed, std::slice::from_ref(&edit))
            {
                self.error(error, cx);
                return;
            }
        }
        // 预编辑的每次更新和最终上屏合并，前后的普通输入各自独立。
        if mark && !self.host.interaction.composing { self.history_serial += 1; }
        let group = format!(
            "{}:typing:{}",
            self.host.parsed.identity.window_id, self.history_serial
        );
        let mut result = commands::EditResult { edits: vec![edit], selection: after, template_update };
        if self.effective_mode() == ViewMode::Semantic {
            if !mark && !self.host.interaction.composing && !range.is_empty() && result.template_update.is_none() {
                super::semantic_selection::balance_cut(&self.host.parsed, &mut result.edits[0], &mut result.selection);
            }
            let shift = super::code_blocks::protect_input(&self.host.parsed, &mut result);
            start += shift;
            end += shift;
        }
        let commands::EditResult { edits, selection: after, template_update } = result;
        let queued = if !self.auxiliary_input && !mark && self.host.projected_window_bytes(&edits)
            .is_ok_and(|bytes| bytes > crate::text_document::MAX_EXTENDED_BYTES)
        {
            self.host.queue_rewindow(edits, after, &group, template_update)
        } else {
            self.host.queue_template_edit(edits, after, &group, template_update)
        };
        match queued {
            Ok(()) => {
                let was_composing = self.host.interaction.composing;
                if mark {
                    self.host.interaction.mark_text(start..end);
                    self.menu_open = false;
                    self.slash_range = None;
                } else {
                    self.host.interaction.end_composition();
                }
                if was_composing != self.host.interaction.composing {
                    if was_composing { self.history_serial += 1; }
                    cx.emit(ControlEvent::CompositionChanged {
                        identity: self.host.parsed.identity.clone(),
                        active: self.host.interaction.composing,
                    });
                }
                if !self.host.interaction.composing {
                    #[cfg(target_os = "macos")]
                    self.clear_ime_geometry();
                    self.composition_templates.clear();
                    self.update_completion(cx);
                    if open_quick {self.open_quick_insert(start..end,text,cx);}
                }
                #[cfg(target_os = "macos")]
                if self.host.interaction.composing && !was_composing {
                    self.ime_geometry.caret = initial_ime_caret;
                }
                self.invalidate();
                self.submit(cx);
                cx.notify();
            }
            Err(error) => self.error(error, cx),
        }
    }
}

impl Render for NomoMark {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.context_menu.as_ref().is_some_and(|menu| menu.identity != self.host.parsed.identity || menu.selection != self.host.selection) {
            self.dismiss_context_menu(window, cx);
        }
        if self.code_language.as_ref().is_some_and(|picker| picker.is_stale(&self.host.parsed.identity)) {
            self.code_language = None;
            window.focus(&self.focus, cx);
        }
        if self.code_copy.as_ref().is_some_and(|feedback| feedback.is_stale(&self.host.parsed.identity)) { self.code_copy = None; }
        if let Some(menu) = &self.context_menu {
            // 留白入口可能同时提升另一个正文窗口；选区同步完成后，仍由模态菜单接收按键。
            if !menu.focus.is_focused(window) { window.focus(&menu.focus, cx); }
        }
        if self.pending_page.is_none() && self.host.pending_count() == 0 && self.host.presentation == Presentation::Editable {
            if let Some(redo) = self.pending_comment_history.take() { cx.emit(if redo { ControlEvent::Redo } else { ControlEvent::Undo }); }
            if let Some(forward) = self.pending_block_entry.take() {
                self.enter_block_at(self.local_cursor(), !forward, window, cx);
            }
        }
        // 块内控件依赖当前布局；不能先用上一帧的几何定位，再在 prepaint 中搬回原位。
        if self.object.is_some() || self.layout_key.is_none() || self.layout.as_ref().is_some_and(|layout|
            layout.items.iter().any(|item| matches!(item, DisplayItem::BlockControls { kind: "diagram-toolbar", .. }))) {
            if let Some(bounds) = self.bounds {
                self.prepare_layout(f32::from(bounds.size.width), window, cx);
            }
        }
        let theme = cx.global::<Theme>().clone();
        let entries = self.menu_entries(cx);
        let (menu_x, menu_y) = self.popup_position(
            220.0,
            (entries.len().max(1) as f32 * 38.0).min(350.0),
            false,
        );
        let mut menu = div()
            .id("command-menu")
            .absolute()
            .top(px(menu_y))
            .left(px(menu_x))
            .w(px(220.0))
            .max_h(px(350.0))
            .overflow_y_scroll()
            .track_scroll(&self.menu_scroll)
            .bg(theme.document_bg)
            .border_1()
            .border_color(theme.border)
            .rounded_md()
            .shadow_lg();
        if self.emoji_mode && self.emoji_catalog.is_none() {
            menu = menu.child(div().p_3().child(crate::ui::toolbar_i18n::ToolbarLocale::current(cx).text("emoji_loading")));
        } else if entries.is_empty() {
            menu = menu.child(div().p_3().text_color(theme.muted).child(crate::ui::toolbar_i18n::ToolbarLocale::current(cx).text("no_results")));
        }
        for (index, entry) in entries.into_iter().enumerate() {
            menu = menu.child(
                div()
                    .id(("command", index))
                    .px_3()
                    .py_2()
                    .cursor_pointer()
                    .when(index == self.menu_index, |s| s.bg(theme.hover))
                    .hover(|s| s.bg(theme.hover))
                    .child(entry.label)
                    .on_click(cx.listener(move |v, _, window, cx| {
                        v.choose_menu(entry.intent.clone(), cx);
                        window.focus(&v.focus, cx);
                    })),
            );
        }
        div()
            .relative()
            .w_full()
            .key_context("NomoMark")
            .track_focus(&self.focus)
            .on_modifiers_changed(cx.listener(|view, _, _, cx| { if !view.workspace_hosted { cx.notify(); } }))
            .on_key_down(cx.listener(|view,event:&gpui::KeyDownEvent,window,cx|{
                if view.viewer_key(&event.keystroke, window, cx) { return; }
                let keys=&event.keystroke;
                if view.quick_insert.is_some() && (keys.modifiers.control || keys.modifiers.platform || keys.modifiers.alt || keys.modifiers.shift
                    || !matches!(keys.key.as_str(),"up"|"down"|"left"|"right"|"enter"|"escape")) {
                    view.dismiss_quick_insert(cx);
                }
            }))
            .cursor(CursorStyle::Arrow)
            .on_action(
                cx.listener(|v, _: &editor::MoveLeft, window, cx| v.horizontal_block(false, window, cx)),
            )
            .on_action(
                cx.listener(|v, _: &editor::MoveRight, window, cx| v.horizontal_block(true, window, cx)),
            )
            .on_action(
                cx.listener(|v, _: &editor::SelectLeft, _, cx| {
                    v.horizontal(false, false, true, cx)
                }),
            )
            .on_action(
                cx.listener(|v, _: &editor::SelectRight, _, cx| {
                    v.horizontal(true, false, true, cx)
                }),
            )
            .on_action(cx.listener(|v, _: &editor::MoveWordLeft, _, cx| {
                v.horizontal(false, true, false, cx)
            }))
            .on_action(cx.listener(|v, _: &editor::MoveWordRight, _, cx| {
                v.horizontal(true, true, false, cx)
            }))
            .on_action(cx.listener(|v, _: &editor::SelectWordLeft, _, cx| v.horizontal(false, true, true, cx)))
            .on_action(cx.listener(|v, _: &editor::SelectWordRight, _, cx| v.horizontal(true, true, true, cx)))
            .on_action(cx.listener(|v, _: &MoveParagraphUp, window, cx| v.paragraph(false, false, window, cx)))
            .on_action(cx.listener(|v, _: &MoveParagraphDown, window, cx| v.paragraph(true, false, window, cx)))
            .on_action(cx.listener(|v, _: &SelectParagraphUp, window, cx| v.paragraph(false, true, window, cx)))
            .on_action(cx.listener(|v, _: &SelectParagraphDown, window, cx| v.paragraph(true, true, window, cx)))
            .on_action(cx.listener(|v, _: &editor::MoveDocStart, _, cx| v.document_edge(false, false, cx)))
            .on_action(cx.listener(|v, _: &editor::MoveDocEnd, _, cx| v.document_edge(true, false, cx)))
            .on_action(cx.listener(|v, _: &editor::SelectDocStart, _, cx| v.document_edge(false, true, cx)))
            .on_action(cx.listener(|v, _: &editor::SelectDocEnd, _, cx| v.document_edge(true, true, cx)))
            .on_action(cx.listener(|v, _: &editor::PageUp, window, cx| v.page(false, false, window, cx)))
            .on_action(cx.listener(|v, _: &editor::PageDown, window, cx| v.page(true, false, window, cx)))
            .on_action(cx.listener(|v, _: &SelectPageUp, window, cx| v.page(false, true, window, cx)))
            .on_action(cx.listener(|v, _: &SelectPageDown, window, cx| v.page(true, true, window, cx)))
            .on_action(cx.listener(|v, _: &editor::DeleteWordLeft, _, cx| v.delete_boundary(false, super::navigation::CursorUnit::Word, cx)))
            .on_action(cx.listener(|v, _: &DeleteWordRight, _, cx| v.delete_boundary(true, super::navigation::CursorUnit::Word, cx)))
            .on_action(cx.listener(|v, _: &editor::DeleteLineLeft, _, cx| v.delete_boundary(false, super::navigation::CursorUnit::Line, cx)))
            .on_action(cx.listener(|v, _: &editor::MoveUp, window, cx| v.vertical(false, false, window, cx)))
            .on_action(cx.listener(|v, _: &editor::MoveDown, window, cx| v.vertical(true, false, window, cx)))
            .on_action(cx.listener(|v, _: &editor::SelectUp, window, cx| v.vertical(false, true, window, cx)))
            .on_action(cx.listener(|v, _: &editor::SelectDown, window, cx| v.vertical(true, true, window, cx)))
            .on_action(
                cx.listener(|v, _: &editor::MoveLineStart, _, cx| v.home_end(false, false, cx)),
            )
            .on_action(cx.listener(|v, _: &editor::MoveLineEnd, _, cx| v.home_end(true, false, cx)))
            .on_action(
                cx.listener(|v, _: &editor::SelectLineStart, _, cx| v.home_end(false, true, cx)),
            )
            .on_action(
                cx.listener(|v, _: &editor::SelectLineEnd, _, cx| v.home_end(true, true, cx)),
            )
            .on_action(
                cx.listener(|v, _: &editor::Backspace, _, cx| v.command(EditIntent::Backspace, cx)),
            )
            .on_action(
                cx.listener(|v, _: &editor::Delete, _, cx| v.command(EditIntent::Delete, cx)),
            )
            .on_action(cx.listener(|v, _: &editor::Newline, window, cx| v.accept_menu_or_newline(window, cx)))
            .on_action(cx.listener(|v, _: &DeleteTableRow, _, cx| v.delete_table_row(cx)))
            .on_action(cx.listener(|v, _: &ParagraphBefore, window, cx| {
                if v.auxiliary_input { cx.propagate(); }
                else if v.block_editing() { v.finish_block_paragraph(true, window, cx); }
                else { v.insert_paragraph(true, cx); }
            }))
            .on_action(cx.listener(|v, _: &ParagraphAfter, window, cx| {
                if v.auxiliary_input { cx.propagate(); }
                else if v.block_editing() { v.finish_block_paragraph(false, window, cx); }
                else if v.object.is_some() { v.finish_object(true, window, cx); }
                else { v.insert_paragraph(false, cx); }
            }))
            .on_action(cx.listener(|v, _: &SoftBreak, _, cx| {
                v.command(
                    if v.effective_mode() == ViewMode::Semantic {
                        EditIntent::SoftBreak
                    } else {
                        EditIntent::Newline
                    },
                    cx,
                )
            }))
            .on_action(cx.listener(|v, _: &Dismiss, window, cx| {
                if v.dragging_selection() || v.table_handle_pressed() { v.end_drag(); cx.notify(); return; }
                if v.finish_external_composition(false, cx) { return; }
                if v.object.is_some() {
                    if v.close_viewer(window, cx) { return; }
                    v.finish_object(false, window, cx);
                } else if v.context_menu.is_some() {
                    v.dismiss_context_menu(window, cx);
                } else if v.code_language.is_some() || v.block_menu_open || v.table_size_picker || v.context_form.is_some() {
                    v.code_language = None; v.block_menu_open = false; v.table_size_picker = false; v.context_form = None; cx.notify();
                } else if v.cell_selection.as_ref().is_some_and(|s| s.axis.is_some()) {
                    v.cell_selection = None;
                    cx.notify();
                } else if v.quick_insert.is_some() {
                    v.dismiss_quick_insert(cx);
                } else if v.menu_open {
                    v.menu_open = false;
                    v.slash_range = None;
                    cx.notify();
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|v, _: &editor::Indent, _, cx| v.tab(false, cx)))
            .on_action(cx.listener(|v, _: &editor::Outdent, _, cx| v.tab(true, cx)))
            .on_action(cx.listener(|_, _: &editor::Undo, _, cx| cx.emit(ControlEvent::Undo)))
            .on_action(cx.listener(|_, _: &editor::Redo, _, cx| cx.emit(ControlEvent::Redo)))
            .on_action(
                cx.listener(|_, _: &editor::SelectAll, _, cx| cx.emit(ControlEvent::SelectAll)),
            )
            .on_action(cx.listener(|v, _: &editor::Copy, _, cx| v.copy(false, false, cx)))
            .on_action(cx.listener(|v, _: &editor::CopyMarkdown, _, cx| v.copy(false, true, cx)))
            .on_action(cx.listener(|v, _: &editor::Cut, _, cx| v.copy(true, false, cx)))
            .on_action(cx.listener(|v, _: &editor::Paste, _, cx| v.paste(false, cx)))
            .on_drop(cx.listener(|v, paths: &gpui::ExternalPaths, window, cx| {
                // GPUI 在回调前已取走拖放载荷，文档不能靠冒泡交给工作区。
                if crate::ui::workspace::Workspace::open_dropped_documents(paths, window, cx) {
                    return;
                }
                if v.auxiliary_input { cx.propagate(); return; }
                let inputs: Vec<_> = paths.0.iter().filter(|p| crate::image_import::supported(p)).cloned()
                    .take(crate::image_import::MAX_BATCH_FILES + 1)
                    .map(crate::image_import::ImageInput::File).collect();
                if inputs.is_empty() { cx.propagate(); return; }
                if let Err(error) = v.prepare_unmount() { v.error(error, cx); return; }
                v.place_caret_at(window.mouse_position(), false, window, cx);
                cx.emit(ControlEvent::InsertImages { identity: v.host.parsed.identity.clone(), selection: v.host.selection, inputs });
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|v, _: &PastePlain, _, cx| v.paste(true, cx)))
            .on_action(cx.listener(|v, _: &crate::ui::workspace::Bold, _, cx| {
                v.command(EditIntent::ToggleInline(InlineFormat::Strong), cx)
            }))
            .on_action(cx.listener(|v, _: &crate::ui::workspace::Italic, _, cx| {
                v.command(EditIntent::ToggleInline(InlineFormat::Emphasis), cx)
            }))
            .on_action(cx.listener(|v, _: &crate::ui::workspace::Strike, _, cx| {
                v.command(EditIntent::ToggleInline(InlineFormat::Strike), cx)
            }))
            .on_action(
                cx.listener(|v, _: &crate::ui::workspace::InlineCode, _, cx| {
                    v.command(EditIntent::ToggleInline(InlineFormat::Code), cx)
                }),
            )
            .on_action(cx.listener(|v, _: &crate::ui::workspace::Heading1, _, cx| {
                v.command(EditIntent::Heading(1), cx)
            }))
            .on_action(cx.listener(|v, _: &crate::ui::workspace::Heading2, _, cx| {
                v.command(EditIntent::Heading(2), cx)
            }))
            .on_action(cx.listener(|v, _: &crate::ui::workspace::Heading3, _, cx| {
                v.command(EditIntent::Heading(3), cx)
            }))
            .on_action(
                cx.listener(|v, _: &crate::ui::workspace::Paragraph, _, cx| {
                    v.command(EditIntent::Heading(0), cx)
                }),
            )
            .on_action(cx.listener(|v, _: &crate::ui::workspace::Quote, _, cx| {
                v.command(EditIntent::LinePrefix("> ".into()), cx)
            }))
            .on_action(
                cx.listener(|v, _: &crate::ui::workspace::BulletList, _, cx| {
                    v.command(EditIntent::LinePrefix("- ".into()), cx)
                }),
            )
            .on_action(
                cx.listener(|v, _: &crate::ui::workspace::OrderedList, _, cx| {
                    v.command(EditIntent::LinePrefix("1. ".into()), cx)
                }),
            )
            .on_action(cx.listener(|v, _: &crate::ui::workspace::TaskList, _, cx| {
                v.command(EditIntent::LinePrefix("- [ ] ".into()), cx)
            }))
            .on_action(
                cx.listener(|v, _: &crate::ui::workspace::CodeBlock, _, cx| {
                    if v.workspace_hosted {cx.propagate();return;}
                    v.command(EditIntent::InsertCodeBlock(cx.global::<Settings>().default_code_language.clone()), cx)
                }),
            )
            .on_action(cx.listener(|v, _: &crate::ui::workspace::Table, _, cx| {
                if v.workspace_hosted {cx.propagate();return;}
                v.command(
                    EditIntent::InsertBlockAt { block: "|  |  |\n| --- | --- |\n|  |  |".into(), caret: 2 },
                    cx,
                )
            }))
            .on_action(
                cx.listener(|v, _: &crate::ui::workspace::MathBlock, _, cx| {
                    v.command(EditIntent::InsertMathBlock, cx)
                }),
            )
            .on_action(cx.listener(|v, _: &crate::ui::workspace::Rule, _, cx| {
                v.command(EditIntent::ToggleRule, cx)
            }))
            .on_action(cx.listener(|v, _: &crate::ui::workspace::Link, _, cx| {
                if v.workspace_hosted {cx.propagate();return;}
                v.command(
                    EditIntent::Link {
                        label: "链接文字".into(),
                        target: "https://".into(),
                    },
                    cx,
                )
            }))
            // 模式是宿主级状态，交给 Workspace 同步标签、全部挂载窗口与滚动锚点。
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(|v, event: &MouseDownEvent, window, cx| {
                v.open_context_menu(event.position, window, cx);
                cx.stop_propagation();
            }))
            .on_scroll(cx.listener(Self::scroll_horizontal))
            .child(ControlElement {
                control: cx.entity(),
            })
            .when(self.menu_open, |view| view.child(menu))
            .children(self.table_controls(window, cx))
            .children(self.node_controls(cx))
            .children(self.code_language_controls(cx))
            .children(self.code_header_controls(cx))
            .children(self.comment_controls(cx))
            .children(self.image_width_controls(cx))
            .children(self.context_menu_overlay(window, cx))
            .children(self.context_image_form(window, cx))
            .children(self.object_panel(window, cx))
    }
}

pub fn bind_keys(cx: &mut App) {
    use editor::*;
    use gpui::KeyBinding;
    let context = Some("NomoMark");
    cx.bind_keys([
        KeyBinding::new("left", MoveLeft, context),
        KeyBinding::new("right", MoveRight, context),
        KeyBinding::new("shift-left", SelectLeft, context),
        KeyBinding::new("shift-right", SelectRight, context),
        KeyBinding::new("up", MoveUp, context),
        KeyBinding::new("down", MoveDown, context),
        KeyBinding::new("shift-up", SelectUp, context),
        KeyBinding::new("shift-down", SelectDown, context),
        KeyBinding::new("home", MoveLineStart, context),
        KeyBinding::new("end", MoveLineEnd, context),
        KeyBinding::new("shift-home", SelectLineStart, context),
        KeyBinding::new("shift-end", SelectLineEnd, context),
        KeyBinding::new("pageup", PageUp, context),
        KeyBinding::new("pagedown", PageDown, context),
        KeyBinding::new("shift-pageup", SelectPageUp, context),
        KeyBinding::new("shift-pagedown", SelectPageDown, context),
        KeyBinding::new("backspace", Backspace, context),
        KeyBinding::new("shift-backspace", Backspace, context),
        KeyBinding::new("delete", Delete, context),
        KeyBinding::new("enter", Newline, context),
        KeyBinding::new("shift-enter", SoftBreak, context),
        KeyBinding::new("tab", Indent, context),
        KeyBinding::new("shift-tab", Outdent, context),
        KeyBinding::new("escape", Dismiss, context),
    ]);
    if cfg!(target_os = "macos") {
        cx.bind_keys([
            KeyBinding::new("alt-up", MoveParagraphUp, context), KeyBinding::new("alt-down", MoveParagraphDown, context),
            KeyBinding::new("alt-shift-up", SelectParagraphUp, context), KeyBinding::new("alt-shift-down", SelectParagraphDown, context),
            KeyBinding::new("alt-left", MoveWordLeft, context), KeyBinding::new("alt-right", MoveWordRight, context),
            KeyBinding::new("alt-shift-left", SelectWordLeft, context), KeyBinding::new("alt-shift-right", SelectWordRight, context),
            KeyBinding::new("cmd-left", MoveLineStart, context), KeyBinding::new("cmd-right", MoveLineEnd, context),
            KeyBinding::new("cmd-shift-left", SelectLineStart, context), KeyBinding::new("cmd-shift-right", SelectLineEnd, context),
            KeyBinding::new("cmd-up", MoveDocStart, context), KeyBinding::new("cmd-down", MoveDocEnd, context),
            KeyBinding::new("cmd-shift-up", SelectDocStart, context), KeyBinding::new("cmd-shift-down", SelectDocEnd, context),
            KeyBinding::new("alt-backspace", DeleteWordLeft, context), KeyBinding::new("alt-delete", DeleteWordRight, context),
            KeyBinding::new("cmd-backspace", DeleteLineLeft, context),
        ]);
    } else {
        cx.bind_keys([
            KeyBinding::new("ctrl-up", MoveParagraphUp, context), KeyBinding::new("ctrl-down", MoveParagraphDown, context),
            KeyBinding::new("ctrl-shift-up", SelectParagraphUp, context), KeyBinding::new("ctrl-shift-down", SelectParagraphDown, context),
            KeyBinding::new("ctrl-left", MoveWordLeft, context), KeyBinding::new("ctrl-right", MoveWordRight, context),
            KeyBinding::new("ctrl-shift-left", SelectWordLeft, context), KeyBinding::new("ctrl-shift-right", SelectWordRight, context),
            KeyBinding::new("ctrl-home", MoveDocStart, context), KeyBinding::new("ctrl-end", MoveDocEnd, context),
            KeyBinding::new("ctrl-shift-home", SelectDocStart, context), KeyBinding::new("ctrl-shift-end", SelectDocEnd, context),
            KeyBinding::new("ctrl-backspace", DeleteWordLeft, context), KeyBinding::new("ctrl-delete", DeleteWordRight, context),
        ]);
    }
}
struct ControlElement {
    control: Entity<NomoMark>,
}
impl Element for ControlElement {
    type RequestLayoutState = ();
    type PrepaintState = Vec<(gpui::Hitbox, CursorStyle)>;
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.flex_shrink = 0.0;
        let control = self.control.clone();
        let layout = window.request_measured_layout(style, move |known, available, window, cx| {
            let width = known.width.or(match available.width {
                AvailableSpace::Definite(width) => Some(width),
                _ => None,
            });
            let height = control.update(cx, |view, cx| {
                // 先按本帧的实际宽度排版，再把高度交给父布局；不能等绘制时才改变行数。
                if let Some(width) = width.filter(|width| f32::from(*width).is_finite() && *width > px(0.0)) {
                    view.prepare_layout(f32::from(width), window, cx);
                }
                // 返回原始内在高度，由 GPUI 取整一次；不能将已取整的逻辑高度再次取整。
                px(view.layout.as_ref().map_or(view.height, |layout| layout.height))
            });
            size(width.unwrap_or(px(0.0)), known.height.unwrap_or(height))
        });
        (layout, ())
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.control.update(cx, |v, cx| {
            v.bounds = Some(bounds);
            v.last_allocated_width = Some(f32::from(bounds.size.width));
            let mask = window.content_mask().bounds;
            let left = bounds.origin.x.max(mask.origin.x);
            let top = bounds.origin.y.max(mask.origin.y);
            let right = (bounds.origin.x + bounds.size.width).min(mask.origin.x + mask.size.width);
            let bottom =
                (bounds.origin.y + bounds.size.height).min(mask.origin.y + mask.size.height);
            v.visible_bounds = Some(Bounds::new(
                point(left, top),
                size((right - left).max(px(0.0)), (bottom - top).max(px(0.0))),
            ));
            v.prepare_layout(f32::from(bounds.size.width), window, cx);
            if v.recheck_restored_images && right > left && bottom > top {
                v.recheck_restored_images = false;
                crate::images::check_files(v.layout_resources.image_paths(), cx);
            }
            if let Some((stamp, _, _, _)) = &v.layout_key {
                if v.layout_height_ready(bounds.size.height, window)
                    && v.host.presentation == Presentation::Preparing
                {
                    if let Ok(event) = v.host.mark_layout_ready(stamp.clone(), v.height) {
                        cx.emit(event);
                    }
                }
            }
            v.prepare_heading_indicator(bounds, window, cx);
            if v.table_ui.is_some() { v.update_table_hover(window.mouse_position(), window, cx); }
            v.update_visible_matches(cx);
            v.sync_spell_check(cx);
            v.report_geometry(window, cx);
        });
        let mut cursors = Vec::new();
        let control = self.control.read(cx);
        if let Some(layout) = &control.layout {
            let modifiers = window.modifiers();
            let dragging = control.horizontal_drag.is_some() || control.code_scroll_drag.is_some();
            let scrollbar_cursor = if dragging { CursorStyle::ClosedHand } else { CursorStyle::OpenHand };
            super::paint::prepaint_cursors(layout, bounds.origin, bounds.intersect(&window.content_mask().bounds), window, &mut cursors, scrollbar_cursor);
            let link_modifier = modifiers.control || modifiers.platform;
            if link_modifier || (!modifiers.modified() && !dragging && !control.dragging_selection()) {
                control.visit_visible_links(link_modifier, |rect, _| {
                    cursors.push((window.insert_hitbox(rect, gpui::HitboxBehavior::Normal), CursorStyle::PointingHand));
                });
            }
        }
        cursors
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        cursors: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let control = self.control.read(cx);
        // 按下和首次移出可能在同一帧。按事件发生时的拖动状态分发，跨过留白、
        // 分栏正文拖选由宿主接管，独立控件、滚动条和链接保留本地捕获。
        let view = self.control.downgrade();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
            if phase == gpui::DispatchPhase::Capture && let Some(view) = view.upgrade()
                && view.read(cx).host.interaction.dragging && !view.read(cx).pane_dragging()
            {
                view.update(cx, |view, cx| view.mouse_move(event, cx));
            }
        });
        let view = self.control.downgrade();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase == gpui::DispatchPhase::Capture && event.button == MouseButton::Left
                && let Some(view) = view.upgrade()
                && view.read(cx).host.interaction.dragging && !view.read(cx).pane_dragging()
            {
                view.update(cx, |view, cx| view.mouse_up(event, window, cx));
            }
        });
        if control.table_ui.is_some() {
            control.watch_table_pointer(self.control.downgrade(), window);
        }
        if control.host.presentation == Presentation::Editable {
            window.handle_input(
                &control.focus,
                ElementInputHandler::new(bounds, self.control.clone()),
                cx,
            );
        }
        control.paint(bounds, window, cx);
        for (hitbox, cursor) in cursors {
            window.set_cursor_style(*cursor, hitbox);
        }
        if control.horizontal_drag.is_some() || control.code_scroll_drag.is_some() || control.table_handle_pressed() { window.set_window_cursor_style(CursorStyle::ClosedHand); }
        else if control.dragging_selection() { window.set_window_cursor_style(control.selection_drag_cursor()); }
        if control.open_profile.is_some() && control.host.presentation != Presentation::Preparing {
            let bytes = control.host.parsed.source.len();
            let source = control.host.parsed.context.source_only;
            let frame = control.open_profile.as_ref().and_then(|profile| profile.frame(source));
            if let Some(stage) = frame {
                let profile = if source && control.mode == ViewMode::Semantic {
                    control.open_profile.clone()
                } else {
                    self.control.update(cx, |control, _| control.open_profile.take())
                };
                if let Some(profile) = profile {
                    window.on_next_frame(move |window, cx| profile.finish(stage, bytes, source, window, cx));
                }
            }
        }
    }
}
