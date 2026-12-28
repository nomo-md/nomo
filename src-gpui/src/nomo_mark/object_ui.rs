//! 控件内部的对象草稿视图。输入只修改草稿，确认后才向宿主提交一个事务。
use super::*;
use crate::nomo_mark::widgets::{BlockFrame, ObjectDraft, ObjectKind};
use crate::nomo_mark::resources::ResourceRequest;
use crate::nomo_mark::{image_gallery::ImageList, session_window::WindowRequest};
use gpui::Subscription;

fn inline_math_preview_origin(input: Bounds<Pixels>, preview: gpui::Size<Pixels>, pane: Bounds<Pixels>) -> Point<Pixels> {
    let gap = px(4.0);
    let below = pane.bottom() - input.bottom() - gap;
    let above = input.top() - pane.top() - gap;
    // 两侧都放不下时让编辑栏裁剪预览，不能把预览推回输入框。
    let top = if preview.height > below && above > below {
        input.top() - gap - preview.height
    } else {
        input.bottom() + gap
    };
    let left = input.left().min(pane.right() - preview.width).max(pane.left());
    point(left, top)
}

enum PreviewMedia {
    Diagram(std::sync::Arc<crate::embeds::EmbedRaster>),
    Image(PathBuf),
}

struct ImageGallery {
    lease: Option<std::sync::Arc<crate::embedded_images::Lease>>,
    list: ImageList,
    selected: usize,
    request: WindowRequest,
}

impl Drop for ImageGallery {
    fn drop(&mut self) {
        self.request.cancel();
    }
}

pub(super) struct ObjectEditor {
    draft: ObjectDraft,
    frame: Option<BlockFrame>,
    exit_paragraph: Option<bool>,
    comment_exit: Option<(bool, bool)>,
    child: Entity<NomoMark>,
    _subscription: Subscription,
    _blur: Subscription,
    _viewer_keys: Subscription,
    child_bytes: usize,
    gallery: Option<Box<ImageGallery>>,
    payload: Option<super::super::html_table::InlineAtom>,
    preview_task: Option<gpui::Task<()>>,
    preview_key: Option<u64>,
    image_preview: bool,
    preview_return: bool,
    // None 随窗口适配，手动缩放后才保存固定比例。
    image_scale: Option<f32>,
    image_offset: Point<Pixels>,
    image_drag: Option<Point<Pixels>>,
}
impl ObjectEditor {
    fn reset_viewer(&mut self) {
        self.image_scale = None;
        self.image_offset = point(px(0.0), px(0.0));
        self.image_drag = None;
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + if self.preview_task.is_some() { self.draft.text.len() + 256 } else { 0 }
            + self.draft.estimated_bytes()
            + self.frame.as_ref().map_or(0, BlockFrame::estimated_bytes)
            + self.child_bytes
            + self.gallery.as_ref().map_or(0, |gallery| std::mem::size_of::<ImageGallery>() + gallery.list.estimated_bytes())
            + self
                .payload
                .as_ref()
                .map_or(0, super::super::html_table::InlineAtom::estimated_bytes)
    }
}

impl NomoMark {
    pub(crate) fn retain_resources(&self, into: &mut crate::nomo_mark::resources::ResourceDependencies, cx: &App) {
        into.extend(&self.layout_resources);
        if let Some(object) = &self.object {
            if let Some(key) = object.preview_key { into.embed(key); }
            if let Some((key, _)) = self.object_preview(cx) { into.embed(key); }
            if let Some(path) = self.preview_image_path() { into.image(&path); }
            object.child.read(cx).retain_resources(into, cx);
        }
    }
    pub(super) fn inline_editing(&self) -> bool {
        self.object.as_ref().is_some_and(|object| matches!(object.draft.kind, ObjectKind::InlineComment | ObjectKind::InlineMath))
    }
    pub(super) fn math_edit(&self) -> Option<(Range<usize>, &str)> {
        self.object.as_ref().filter(|object| object.draft.kind == ObjectKind::InlineMath)
            .map(|object| (object.draft.range.clone(), object.draft.text.as_str()))
    }
    pub(super) fn object_range(&self) -> Option<Range<usize>> { self.object.as_ref().map(|object| object.draft.range.clone()) }
    pub(in crate::nomo_mark) fn editing_embed(&self) -> bool {
        self.object.as_ref().is_some_and(|object| matches!(object.draft.kind, ObjectKind::Mermaid | ObjectKind::BlockMath))
    }
    fn block_editor_rect(&self) -> Option<(f32, f32, f32, f32)> {
        if !self.block_editing() { return None; }
        let object = self.object.as_ref()?;
        self.layout.as_ref()?.items.iter().find_map(|item| match item {
            DisplayItem::BlockControls { x, y, w, h, source, kind: "object-edit" } if *source == object.draft.range => Some((*x, *y, *w, *h)),
            _ => None,
        })
    }
    pub(in crate::nomo_mark) fn block_editor_vertical_bounds(&self) -> Option<(f32, f32)> {
        let (_, y, _, height) = self.block_editor_rect()?;
        Some((f32::from(self.bounds?.top()) + y, height))
    }
    pub(super) fn object_edit_height(&self, window: &Window, cx: &App) -> Option<f32> {
        if !self.block_editing() { return None; }
        let object = self.object.as_ref()?;
        let metrics = cx.global::<Settings>().metrics();
        if let Some((input, preview)) = self.embed_edit_heights(window, cx) {
            let spacing = if object.draft.kind == ObjectKind::Mermaid { 54.0 } else { 8.0 };
            return Some(input + preview + (spacing + 4.0) * metrics.zoom + 2.0);
        }
        let input = (object.draft.text.lines().count().max(2).min(8) as f32 * metrics.source_line_height()).clamp(64.0, 220.0);
        Some(input + 112.0 + if object.preview_key.is_some() { 190.0 } else { 0.0 })
    }
    fn embed_edit_heights(&self, window: &Window, cx: &App) -> Option<(f32, f32)> {
        let object = self.object.as_ref().filter(|object| matches!(object.draft.kind, ObjectKind::BlockMath | ObjectKind::Mermaid))?;
        let diagram = object.draft.kind == ObjectKind::Mermaid;
        let zoom = cx.global::<Settings>().metrics().zoom;
        let viewport = f32::from(window.viewport_size().height);
        let rows = object.draft.text.split('\n').take(16).count().max(if diagram { 4 } else { 2 });
        let minimum = if diagram { 96.0 } else { 48.0 } * zoom;
        let maximum = (260.0 * zoom).min(viewport * 0.34).max(minimum);
        let input = (rows as f32 * 19.5 * zoom + if diagram { 22.0 } else { 18.0 } * zoom).clamp(minimum, maximum);
        let minimum = if diagram { 96.0 } else { 40.0 } * zoom;
        let maximum = (420.0 * zoom).min(viewport * 0.52).max(160.0 * zoom);
        let preview = match self.object_preview(cx) {
            Some((_, crate::embeds::EmbedState::Ready(info))) => info.height + if diagram { 24.0 } else { 16.0 } * zoom,
            Some((_, crate::embeds::EmbedState::Failed(_))) => 96.0 * zoom,
            _ => minimum,
        }.clamp(minimum, maximum);
        Some((input, preview))
    }
    pub(super) fn comment_editing(&self) -> bool {
        self.object.as_ref().is_some_and(|object| object.draft.kind == ObjectKind::InlineComment)
    }
    pub(super) fn comment_edit(&self) -> Option<(Range<usize>, &str)> {
        self.object.as_ref().filter(|object| object.draft.kind == ObjectKind::InlineComment)
            .map(|object| (object.draft.range.clone(), object.draft.text.as_str()))
    }
    pub(super) fn finish_comment(&mut self, confirm: bool, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(object) = self.object.as_mut().filter(|object| matches!(object.draft.kind, ObjectKind::InlineComment | ObjectKind::InlineMath)) else { return; };
        object.comment_exit = Some((confirm, forward));
        // 失焦和保存必须等候 IME 最终输入；compositionend 后的下一帧再提交。
        if object.child.read(cx).has_composition(cx) { return; }
        self.finish_object(confirm, window, cx);
    }
    fn comment_key(&mut self, keys: &gpui::Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(object) = self.object.as_ref().filter(|object| matches!(object.draft.kind, ObjectKind::InlineComment | ObjectKind::InlineMath)) else { return false; };
        let child = object.child.read(cx);
        if child.has_composition(cx) { cx.stop_propagation(); return true; }
        let selection = child.host.selection.range();
        let unmodified = !keys.modifiers.control && !keys.modifiers.platform && !keys.modifiers.alt;
        let plain = unmodified && !keys.modifiers.shift;
        let exit = match keys.key.as_str() {
            "tab" if unmodified && selection.is_empty() => Some((true, !keys.modifiers.shift)),
            "enter" if !keys.modifiers.shift => Some((true, true)),
            "escape" => Some((false, true)),
            "left" if plain && selection.is_empty() && selection.start == 0 => Some((true, false)),
            "right" if plain && selection.is_empty() && selection.end == child.host.parsed.source.len() as u64 => Some((true, true)),
            _ => None,
        };
        let Some((confirm, forward)) = exit else { return false; };
        self.finish_comment(confirm, forward, window, cx);
        cx.stop_propagation();
        true
    }
    pub(super) fn comment_controls(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if self.effective_mode() != ViewMode::Semantic || self.auxiliary_input { return None; }
        let layout = self.layout.as_ref()?;
        let zoom = cx.global::<Settings>().metrics().zoom;
        let width = self.bounds.map_or(f32::INFINITY, |bounds| f32::from(bounds.size.width));
        let visible = self.visible_bounds.zip(self.bounds).map(|(visible, bounds)|
            f32::from(visible.top() - bounds.top())..f32::from(visible.bottom() - bounds.top()));
        let locale = crate::ui::toolbar_i18n::ToolbarLocale::current(cx);
        let mut overlay = div().absolute().top_0().left_0().w_full().h(px(0.0));
        for (range, x, y, w, h, _, clip) in layout.comment_rects() {
            if visible.as_ref().is_some_and(|clip| y + h < clip.start || y > clip.end) { continue; }
            let left = clip.start.max(0.0);
            let right = clip.end.min(width);
            if right <= left { continue; }
            let mut chip = div().id(("inline-comment", range.start)).absolute().left(px(left)).top(px(y))
                .w(px(right - left)).h(px(h)).overflow_hidden();
            if let Some(object) = self.object.as_ref().filter(|object| object.draft.kind == ObjectKind::InlineComment && object.draft.range == range) {
                chip = chip.cursor_text().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(div().relative().left(px(x - left + 10.0 * zoom)).top(px(4.0 * zoom))
                        .w(px((w - 20.0 * zoom).max(1.0))).h(px((h - 8.0 * zoom).max(1.0))).overflow_hidden().child(object.child.clone()));
            } else {
                let title = super::super::comments::at(&self.host.parsed, range.start).map(|(_, text)| text).unwrap_or_default();
                let title = if title.trim().is_empty() { locale.text("empty_comment").to_owned() } else { title };
                let identity = self.host.parsed.identity.clone();
                chip = chip.cursor_pointer().tooltip(crate::ui::components::tooltip(title))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                        if event.modifiers.shift { return; }
                        cx.stop_propagation();
                        if view.host.parsed.identity != identity { return; }
                        let old_length = view.host.parsed.source.len();
                        let follows_edit = view.object.as_ref().is_some_and(|object| object.draft.range.end <= range.start);
                        if view.comment_editing() { view.finish_comment(true, true, window, cx); }
                        let delta = if follows_edit { view.host.parsed.source.len() as i128 - old_length as i128 } else { 0 };
                        if view.object.is_none() { view.enter_block_at((range.start as i128 + delta) as usize, true, window, cx); }
                    }));
            }
            overlay = overlay.child(chip);
        }
        Some(overlay.into_any_element())
    }
    pub(crate) fn begin_quick_object(&mut self,range:Range<usize>,kind:ObjectKind,window:&mut Window,cx:&mut Context<Self>)->Result<(),ControlError> {
        if kind == ObjectKind::InsertInlineComment { return self.insert_comment(range, Some(String::new()), window, cx); }
        self.prepare_unmount()?;
        super::super::table_inline::validate_insertion(&self.host.parsed,&range)?;
        if matches!(kind,ObjectKind::InsertBlockMath|ObjectKind::InsertBlockComment)
            && (super::super::table_inline::markdown_cell(&self.host.parsed,&range) || super::super::table_inline::html_cell(&self.host.parsed,&range).is_some()) {
            return Err(ControlError::Unsupported("当前表格单元格内不能插入块级对象；原文已保留".into()));
        }
        if matches!(kind,ObjectKind::InsertBlockMath|ObjectKind::InsertBlockComment) {
            let result = super::super::quick_insert::apply_with(&self.host.parsed,range.clone(),|parsed,selection| {
                let intent = EditIntent::InsertBlockAt { block:"$$\n$$".into(), caret:3 };
                let mut result = super::super::quick_insert::apply_block(parsed,selection,intent.clone(),true)?;
                if kind == ObjectKind::InsertBlockMath {
                    // 保留块后段落，但焦点进入公式正文；两次计算都只作用于当前有界片段。
                    result.selection = super::super::quick_insert::apply_block(parsed,selection,intent,false)?.selection;
                }
                Ok(result)
            })?;
            if kind == ObjectKind::InsertBlockMath {
                // $$ 输入规则和快捷插入也先建立真实公式块，再进入同一个块内编辑器。
                self.history_serial += 1;
                let group = format!("{}:math:{}", self.host.parsed.identity.window_id, self.history_serial);
                self.queue_result(result, &group, cx)?;
                self.pending_block_entry = Some(true);
                window.focus(&self.focus, cx);
                return Ok(());
            }
        }
        self.begin_object_with_text(range,kind,Some(String::new()),window,cx);
        if self.object.is_some(){Ok(())}else{Err(ControlError::Busy)}
    }
    pub(crate) fn begin_inline_math(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<(), ControlError> {
        if self.effective_mode() != ViewMode::Semantic { return Err(ControlError::Unsupported("请先切换到语义编辑区再插入行内公式".into())); }
        let parsed = &self.host.parsed;
        let range = super::super::mapping::local_range(&parsed.source, parsed.identity.from_byte, self.host.selection.range())?;
        if parsed.nodes.iter().any(|node| node.kind == "code" && node.source.contains(&range.start)) {
            return Err(ControlError::Unsupported("当前代码块内不能插入行内公式；原文已保留".into()));
        }
        super::super::table_inline::validate_insertion(parsed, &range)?;
        self.begin_object(range, ObjectKind::InsertInlineMath, window, cx);
        Ok(())
    }
    pub(crate) fn begin_inline_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<(), ControlError> {
        if self.host.presentation != Presentation::Editable { return Err(ControlError::ReadOnly); }
        let parsed = &self.host.parsed;
        let range = super::super::mapping::local_range(&parsed.source, parsed.identity.from_byte, self.host.selection.range())?;
        if parsed.nodes.iter().any(|node| node.kind == "code" && node.source.contains(&range.start)) {
            return Err(ControlError::Unsupported("当前代码块内不能插入行内注释；原文已保留".into()));
        }
        super::super::table_inline::validate_insertion(parsed, &range)?;
        self.insert_comment(range, None, window, cx)
    }
    fn insert_comment(&mut self, range: Range<usize>, initial: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Result<(), ControlError> {
        self.prepare_unmount()?;
        if self.effective_mode() != ViewMode::Semantic { return Err(ControlError::Unsupported("请先切换到语义编辑区再插入行内注释".into())); }
        super::super::table_inline::validate_insertion(&self.host.parsed, &range)?;
        let text = match initial {
            Some(text) => text,
            None if range.is_empty() => crate::ui::toolbar_i18n::ToolbarLocale::current(cx).text("comment_insert").into(),
            None => super::super::clipboard_content::selected(&self.host.parsed, range.clone(), CopyFormat::Readable)?.text,
        }.replace("-->", "-- >");
        let markup = if super::super::table_inline::markdown_cell(&self.host.parsed, &range) || super::super::table_inline::html_cell(&self.host.parsed, &range).is_some() {
            let html = super::super::html_table::InlineAtom::Comment(text.clone()).with_text(&text).unwrap();
            super::super::table_inline::markup(&self.host.parsed, &range, &html)?
        } else if text.contains(['\r', '\n']) { super::super::comments::html(&text) }
        else { format!("<!-- {text} -->") };
        let draft = ObjectDraft::begin(&self.host.parsed, range.clone(), ObjectKind::InlineComment)?;
        let mut result = draft.confirm_text(&self.host.parsed, &markup)?;
        result.selection = DocumentSelection::caret(self.host.parsed.identity.from_byte + range.start as u64);
        self.history_serial += 1;
        let group = format!("{}:comment:{}", self.host.parsed.identity.window_id, self.history_serial);
        self.queue_result(result, &group, cx)?;
        // 先让主会话确认插入，再创建局部输入控件；不绕过窗口事务或宿主确认。
        self.pending_block_entry = Some(false);
        window.focus(&self.focus, cx);
        Ok(())
    }
    pub(crate) fn begin_front_matter(&mut self, select_title: bool, window: &mut Window, cx: &mut Context<Self>) -> Result<(), ControlError> {
        self.prepare_unmount()?;
        if self.host.parsed.identity.from_byte != 0 { return Err(ControlError::InvalidRange); }
        let end = super::super::nomo_syntax::front_matter_end(&self.host.parsed.source)
            .ok_or_else(|| ControlError::NeedsContext("文档属性未完整载入；原文已保留".into()))?;
        self.begin_object(0..end, ObjectKind::FrontMatter, window, cx);
        let object = self.object.as_ref().ok_or(ControlError::Busy)?;
        let text = &object.draft.text;
        let selection = if select_title && text.starts_with("title: ") {
            DocumentSelection { anchor_byte: 7, head_byte: text.find(['\r', '\n']).unwrap_or(text.len()) as u64 }
        } else { DocumentSelection::caret(text.len() as u64) };
        object.child.update(cx, |view, cx| view.select(selection, cx));
        Ok(())
    }

    pub(super) fn begin_object(
        &mut self,
        range: Range<usize>,
        kind: ObjectKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if kind == ObjectKind::TableSize && let Some(slice) = &self.host.parsed.context.table_slice
            && let Some(port) = self.code_view_port.clone() {
            let id = self.host.parsed.identity.clone();
            let selection = self.host.selection;
            let revision = id.revision;
            let start = id.from_byte - slice.preceding_bytes;
            let task = cx.background_executor().spawn(async move {
                use crate::nomo_mark::session_window::{SegmentContent, WindowRequest};
                let request = WindowRequest::default();
                let logical = port.segment_range(revision, start, SegmentContent::Table, &request)?;
                let last = port.load_group(revision, logical.end - 1, None, &request)?;
                let parsed = crate::nomo_mark::parse::ParsedWindow::parse(last.input, "table-size", 0, last.context)?;
                let slice = parsed.context.table_slice.as_ref().ok_or(ControlError::Stale)?;
                let (rows, columns) = if let Some(t) = parsed.html_tables.first() { (t.rows, t.columns) }
                    else {
                        let node = parsed.nodes.iter().find(|n| n.kind == "table").ok_or(ControlError::Stale)?;
                        let table = crate::nomo_mark::table::Table::at(&parsed, node.source.start).ok_or(ControlError::Stale)?;
                        (table.rows.len() + usize::from(slice.preceding_bytes > 0), table.separator.cells.len())
                    };
                Ok::<_, ControlError>(format!("{} {columns}", slice.first_body_row + rows as u64))
            });
            cx.spawn_in(window, async move |this, cx| {
                let result = task.await;
                let _ = this.update_in(cx, |view, window, cx| {
                    if view.host.parsed.identity != id || view.host.selection != selection || view.object.is_some() { return; }
                    match result { Ok(text) => view.begin_object_with_text(range, kind, Some(text), window, cx),
                        Err(error) => view.error(error, cx) }
                });
            }).detach();
            return;
        }
        self.begin_object_with_text(range,kind,None,window,cx);
    }
    fn begin_object_with_text(
        &mut self, mut range:Range<usize>, mut kind:ObjectKind, initial:Option<String>,
        window:&mut Window,cx:&mut Context<Self>,
    ) {
        if self.host.presentation != Presentation::Editable {
            return;
        }
        if kind == ObjectKind::Html {
            let raw = &self.host.parsed.source[range.clone()];
            if range.start == 0 && self.host.parsed.identity.from_byte == 0 && super::super::nomo_syntax::front_matter_end(raw).is_some() { kind = ObjectKind::FrontMatter; }
            else if raw.trim().starts_with("<!--") && raw.trim().ends_with("-->") && raw.trim().contains('\n') { kind = ObjectKind::BlockComment; }
        }
        let comment = matches!(kind, ObjectKind::Html | ObjectKind::InlineComment)
            .then(|| super::super::comments::at(&self.host.parsed, range.start)).flatten()
            .filter(|(target, _)| target.start == range.start && target.end <= range.end);
        if comment.is_some() && kind == ObjectKind::Html { kind = ObjectKind::InlineComment; }
        if kind == ObjectKind::InlineComment {
            let Some((target, _)) = &comment else { return; };
            range = target.clone();
        }
        // 普通代码直接使用主编辑会话，不能再创建对象草稿和“编辑代码”弹层。
        if kind == ObjectKind::Code {
            let at = super::super::code_blocks::FencedCode::at(&self.host.parsed, range.start)
                .map_or(range.start, |code| self.local_cursor().clamp(code.body.start, code.body.end));
            self.move_to(at, false, cx);
            window.focus(&self.focus, cx);
            return;
        }
        if matches!(kind, ObjectKind::Link | ObjectKind::Image) && self.host.parsed.context.reference_pending(&range) {
            self.error(ControlError::NeedsContext("引用目标仍在准备，暂不能编辑目标属性".into()), cx);
            return;
        }
        if let Err(error) = self.prepare_unmount() {
            self.error(error, cx);
            return;
        }
        if kind == ObjectKind::Image && self.host.parsed.source[range.end..].starts_with(['{', ' ', '\t'])
            && let Some(image) = self.image_range_at(range.start)
        {
            range = image;
        }
        let mut draft = match ObjectDraft::begin(&self.host.parsed, range, kind) {
            Ok(draft) => draft,
            Err(error) => {
                self.error(error, cx);
                return;
            }
        };
        if kind == ObjectKind::InsertInlineComment && draft.text.is_empty() {
            draft.text = crate::ui::toolbar_i18n::ToolbarLocale::current(cx).text("comment").into();
        }
        if let Some(initial)=initial {draft.text=initial;}
        let payload = super::super::table_inline::atom_at(&self.host.parsed, draft.range.start)
            .filter(|run| run.source == draft.range).and_then(|run| run.atom).filter(|atom| atom.text().is_some());
        if let Some(text) = payload.as_ref().and_then(|a| a.text()) {
            draft.text = text.into();
        }
        if kind == ObjectKind::InlineComment { draft.text = comment.as_ref().unwrap().1.clone(); }
        if kind == ObjectKind::TableSize && self.host.parsed.context.table_slice.is_none() {
            let shape = self
                .host
                .parsed
                .html_tables
                .iter()
                .find(|table| table.source.start == draft.range.start)
                .map(|table| (table.rows, table.columns))
                .or_else(|| {
                    super::super::table::Table::at(&self.host.parsed, draft.range.start)
                        .map(|table| (table.rows.len(), table.separator.cells.len()))
                });
            let Some((rows, columns)) = shape else {
                return;
            };
            draft.text = format!("{rows} {columns}");
        }
        let frame = payload.is_none().then(|| BlockFrame::split(&draft.text, kind)).flatten().map(|(frame, body)| {
            draft.text = body;
            frame
        });
        let input = DocumentWindow {
            inline_templates: Vec::new(),
            document_id: "object-draft".into(),
            revision: 0,
            from_byte: 0,
            to_byte: draft.text.len() as u64,
            text: draft.text.clone(),
        };
        let host = match WindowHostAdapter::new(input, "object-draft", 0, WindowContext::Complete) {
            Ok(host) => host,
            Err(error) => {
                self.error(error, cx);
                return;
            }
        };
        let child = cx.new(|cx| {
            let mut view = NomoMark::new(host, cx);
            view.mode = ViewMode::Source;
            view.auxiliary_input = true;
            if matches!(kind, ObjectKind::InlineComment | ObjectKind::InlineMath) {
                let zoom = cx.global::<Settings>().metrics().zoom;
                let em = self.layout.as_ref().and_then(|layout| layout.comment_rects().into_iter().find(|(range, ..)| *range == draft.range))
                    .map_or(cx.global::<Settings>().metrics().body_size() * 0.9, |(_, _, _, _, _, em, _)| em);
                view.auxiliary_comment = Some(em / zoom);
                view.auxiliary_math = kind == ObjectKind::InlineMath;
                view.host.selection = DocumentSelection::caret(draft.text.len() as u64);
            }
            view.auxiliary_block = matches!(kind, ObjectKind::Code | ObjectKind::Mermaid | ObjectKind::BlockMath | ObjectKind::BlockComment | ObjectKind::FrontMatter);
            view.auxiliary_embed = matches!(kind, ObjectKind::Mermaid | ObjectKind::BlockMath);
            view.auxiliary_language = frame.as_ref().filter(|_| matches!(kind, ObjectKind::Code | ObjectKind::Mermaid)).map(|frame| frame.language().to_string());
            view
        });
        let subscription = cx.subscribe_in(&child, window, |parent, child, event: &ControlEvent, window, cx| {
            match event {
                ControlEvent::ObjectExit { forward } => parent.exit_block(*forward, window, cx),
                ControlEvent::Submit(tx) => {
                    if let Some(object) = &mut parent.object {
                        object.draft.text = child.read(cx).host.parsed.source.to_string();
                        object.child_bytes = child.read(cx).estimated_bytes();
                    }
                    child.update(cx, |view, cx| {
                        let revision = view.host.parsed.identity.revision + 1;
                        if let Err(error) = view.acknowledge(&tx.operation_id, revision, cx) {
                            view.error(error, cx);
                        }
                    });
                    parent.request_object_preview(false, cx);
                    if parent.inline_editing() || parent.block_editing() { parent.invalidate(); }
                    cx.emit(ControlEvent::DraftChanged {
                        identity: parent.host.parsed.identity.clone(), active: true,
                    });
                }
                ControlEvent::SelectAll => child.update(cx, |view, cx| {
                    view.select(
                        DocumentSelection {
                            anchor_byte: 0,
                            head_byte: view.host.parsed.source.len() as u64,
                        },
                        cx,
                    );
                }),
                // 草稿不创建第二份历史。撤销请求要先确认/取消对象，避免错误作用于宿主正文。
                ControlEvent::Undo | ControlEvent::Redo => {
                    if parent.inline_editing() {
                        parent.finish_comment(true, true, window, cx);
                        if parent.object.is_none() { parent.pending_comment_history = Some(matches!(event, ControlEvent::Redo)); }
                    } else {
                        parent.error(ControlError::NeedsContext("请先确认或取消对象草稿，再操作文档历史".into()), cx);
                    }
                }
                ControlEvent::CompositionChanged { active: false, .. } if parent.inline_editing() || parent.block_editing() => {
                    let owner = cx.entity().downgrade();
                    let child_id = child.entity_id();
                    window.on_next_frame(move |window, cx| {
                        let _ = owner.update(cx, |parent, cx| {
                            let exit = parent.object.as_ref().filter(|object| object.child.entity_id() == child_id).and_then(|object| object.comment_exit);
                            if let Some((confirm, forward)) = exit {
                                if parent.inline_editing() { parent.finish_comment(confirm, forward, window, cx); }
                                else { parent.finish_object(confirm, window, cx); }
                            }
                        });
                    });
                }
                ControlEvent::Failure(message) | ControlEvent::NeedsContext(message) => cx.emit(ControlEvent::Failure(message.clone())),
                _ => {}
            }
            cx.notify();
        });
        let gallery = if kind == ObjectKind::Image {
            let parsed = &self.host.parsed;
            let html = parsed.source[draft.range.clone()].trim_start().starts_with('<')
                .then(|| crate::nomo_mark::image_properties::html_image_tag(&parsed.source, draft.range.clone())).flatten();
            let target = if let Some((span, tag)) = html {
                Some((span.start, html_escape::decode_html_entities(&tag.attrs["src"]).into_owned()))
            } else {
                self.context_image_properties(&draft.range).map(|image| (draft.range.start, image.src))
            };
            target.map(|(at, src)| Box::new(ImageGallery {
                lease: None,
                list: ImageList::single(parsed.identity.from_byte + at as u64, src),
                selected: 0,
                request: WindowRequest::default(),
            }))
        } else { None };
        self.host.interaction.draft = true;
        self.host.set_readonly(true);
        let blur = cx.on_focus_out(&self.focus.clone(), window, |view, _, window, cx| {
            if (view.block_editing() || view.inline_editing()) && !view.object.as_ref().is_some_and(|object| object.child.focus_handle(cx).contains_focused(window, cx)) {
                // 离开当前编辑器才保存，子控件之间切换焦点不结束草稿。
                if view.inline_editing() { view.finish_comment(true, true, window, cx); }
                else { view.finish_object(true, window, cx); }
            }
        });
        let owner = cx.entity().downgrade();
        let viewer_keys = cx.intercept_keystrokes(move |event, window, cx| {
            let _ = owner.update(cx, |view, cx| {
                if view.focus.contains_focused(window, cx) {
                    if !view.comment_key(&event.keystroke, window, cx) { view.viewer_key(&event.keystroke, window, cx); }
                }
            });
        });
        window.focus(&if gallery.is_some() { self.focus.clone() } else { child.focus_handle(cx) }, cx);
        self.object = Some(ObjectEditor {
            image_preview: gallery.is_some(),
            preview_return: false,
            image_scale: None,
            image_offset: point(px(0.0), px(0.0)),
            image_drag: None,
            draft,
            frame,
            exit_paragraph: None,
            comment_exit: None,
            child_bytes: child.read(cx).estimated_bytes(),
            child,
            _subscription: subscription,
            _blur: blur,
            _viewer_keys: viewer_keys,
            gallery,
            payload,
            preview_task: None,
            preview_key: None,
        });
        self.request_object_preview(true, cx);
        if self.inline_editing() || self.block_editing() { self.invalidate(); }
        self.load_gallery(cx);
        cx.emit(ControlEvent::DraftChanged {
            identity: self.host.parsed.identity.clone(),
            active: true,
        });
        cx.notify();
    }

    pub(crate) fn has_composition(&self, cx: &App) -> bool {
        self.host.interaction.composing || self.external_composition.is_some()
            || self.object.as_ref().is_some_and(|object| object.child.read(cx).has_composition(cx))
    }

    /// 用户离开编辑区时提交当前输入；异步确认尚未完成时由宿主接续原操作。
    pub(crate) fn finish_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<bool, ControlError> {
        if let Some(error) = self.host.failure() {
            return Err(ControlError::HostFailure(error.into()));
        }
        if self.host.presentation == Presentation::Detached { return Err(ControlError::Detached); }
        if self.external_composition.is_some() {
            self.try_finish_external_composition(true, cx)?;
            window.notify_text_input_changed(&self.focus);
        } else if self.host.interaction.composing {
            self.unmark_text(window, cx);
            window.notify_text_input_changed(&self.focus);
        }
        self.end_drag();
        if let Some(object) = &self.object {
            if !object.child.update(cx, |child, cx| child.finish_input(window, cx))? { return Ok(false); }
            self.try_finish_object(true, window, cx)?;
        }
        Ok(self.host.pending_count() == 0)
    }

    pub(super) fn finish_object(
        &mut self,
        confirm: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(object) = self.object.as_mut().filter(|object| object.child.read(cx).has_composition(cx)) {
            object.comment_exit = Some((confirm, true));
            return;
        }
        if let Err(error) = self.try_finish_object(confirm, window, cx) {
            self.error(error, cx);
        }
    }
    pub(super) fn try_finish_object(
        &mut self,
        confirm: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), ControlError> {
        let refocus = self.focus.contains_focused(window, cx);
        let Some(object) = &self.object else {
            return Ok(());
        };
        // 浏览图片始终保留打开时的正文选区，即使由切换标签触发关闭。
        let confirm = confirm && object.gallery.is_none();
        object.child.read(cx).prepare_unmount()?;
        let mut spanning_resize = None;
        let result = if confirm && matches!(object.draft.kind,ObjectKind::InsertBlockMath|ObjectKind::InsertBlockComment) {
            (||{
                if object.draft.identity!=self.host.parsed.identity {return Err(ControlError::Stale);}
                let value=&object.draft.text;
                let (block,caret)=if object.draft.kind==ObjectKind::InsertBlockMath {
                    if value.contains("$$"){return Err(ControlError::Unsupported("公式内容不能包含块围栏".into()));}
                    (format!("$$\n{value}\n$$"),3)
                }else{
                    if value.contains("-->"){return Err(ControlError::Unsupported("注释内容不能包含 -->".into()));}
                    (format!("<!--\n{value}\n-->"),5)
                };
                super::super::quick_insert::apply_with(&self.host.parsed,object.draft.range.clone(),|parsed,selection|
                    super::super::quick_insert::apply_block(parsed,selection,EditIntent::InsertBlockAt{block,caret},true))
            })()
        } else if confirm && object.draft.kind == ObjectKind::TableSize {
            (|| {
                if object.draft.identity != self.host.parsed.identity {
                    return Err(ControlError::Stale);
                }
                let values = object
                    .draft
                    .text
                    .split_whitespace()
                    .map(str::parse::<usize>)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| ControlError::InvalidRange)?;
                let [rows, columns] = values.as_slice() else {
                    return Err(ControlError::InvalidRange);
                };
                if self.host.parsed.context.table_slice.is_some() {
                    spanning_resize = Some(super::super::table::TableIntent::Resize { rows: *rows, columns: *columns });
                    return Ok(commands::EditResult { edits: Vec::new(), selection: self.host.selection, template_update: None });
                }
                if let Some(table) = self
                    .host
                    .parsed
                    .html_tables
                    .iter()
                    .find(|table| table.source.start == object.draft.range.start)
                {
                    table.edit(
                        &self.host.parsed.source,
                        self.host.parsed.identity.from_byte,
                        super::super::html_table::HtmlTableIntent::Resize {
                            rows: *rows,
                            columns: *columns,
                        },
                    )
                } else {
                    super::super::table::Table::at(&self.host.parsed, object.draft.range.start)
                        .ok_or(ControlError::InvalidRange)?
                        .edit(
                            &self.host.parsed,
                            self.host.selection,
                            super::super::table::TableIntent::Resize {
                                rows: *rows,
                                columns: *columns,
                            },
                        )
                }
            })()
        } else if confirm && object.draft.kind == ObjectKind::InlineComment {
            let value = object.draft.text.replace("-->", "-- >");
            let original = super::super::comments::at(&self.host.parsed, object.draft.range.start).ok_or(ControlError::Stale)?;
            if value == original.1 { object.draft.confirm_text(&self.host.parsed, &self.host.parsed.source[object.draft.range.clone()]) }
            else if let Some(payload) = &object.payload {
                let html = payload.with_text(&value).ok_or(ControlError::InvalidRange)?;
                let text = super::super::table_inline::markup(&self.host.parsed, &object.draft.range, &html)?;
                object.draft.confirm_text(&self.host.parsed, &text)
            } else {
                let markup = if value.contains(['\r', '\n']) || super::super::comments::span_at(&self.host.parsed.source, object.draft.range.start).is_some() {
                    super::super::comments::html(&value)
                } else { format!("<!-- {value} -->") };
                object.draft.confirm_text(&self.host.parsed, &markup)
            }
        } else if confirm && object.draft.kind == ObjectKind::InsertInlineComment {
            let value = &object.draft.text;
            if super::super::table_inline::markdown_cell(&self.host.parsed, &object.draft.range) || super::super::table_inline::html_cell(&self.host.parsed, &object.draft.range).is_some() {
                let text = super::super::html_table::InlineAtom::Comment(value.clone()).with_text(value).unwrap();
                super::super::table_inline::markup(&self.host.parsed, &object.draft.range, &text).and_then(|text| object.draft.confirm_text(&self.host.parsed, &text))
            } else if value.contains("-->") { Err(ControlError::Unsupported("注释内容不能包含 -->".into())) }
            else { object.draft.confirm_text(&self.host.parsed, &format!("<!-- {value} -->")) }
        } else if confirm && object.draft.kind == ObjectKind::InsertInlineMath {
            let value = &object.draft.text;
            if value.trim().is_empty() || value.contains(['\r', '\n']) {
                Err(ControlError::Unsupported("请输入非空单行公式".into()))
            } else {
                let mut tex = String::with_capacity(value.len());
                let mut slashes = 0usize;
                for ch in value.chars() {
                    if ch == '$' && slashes % 2 == 0 { tex.push('\\'); }
                    tex.push(ch);
                    if ch == '\\' { slashes += 1; } else { slashes = 0; }
                }
                let text = if super::super::table_inline::markdown_cell(&self.host.parsed, &object.draft.range) || super::super::table_inline::html_cell(&self.host.parsed, &object.draft.range).is_some() {
                    let text = super::super::html_table::InlineAtom::Math(value.clone()).with_text(value).unwrap();
                    super::super::table_inline::markup(&self.host.parsed, &object.draft.range, &text)
                } else { Ok(format!("${tex}$")) };
                text.and_then(|text| object.draft.confirm_text(&self.host.parsed, &text))
            }
        } else if confirm {
            if let Some(payload) = &object.payload {
                let text = if payload.text() != Some(object.draft.text.as_str()) {
                    let text = payload.with_text(&object.draft.text).expect("text atom");
                    if super::super::table_inline::markdown_cell(&self.host.parsed, &object.draft.range) { super::super::table_inline::escape_html_in_markdown(&text) } else { text }
                } else {
                    self.host.parsed.source[object.draft.range.clone()].to_string()
                };
                object.draft.confirm_text(&self.host.parsed, &text)
            } else if let Some(frame) = &object.frame {
                frame.join(&object.draft.text).and_then(|text| object.draft.confirm_text(&self.host.parsed, &text))
            } else {
                object.draft.confirm(&self.host.parsed)
            }
        } else {
            Ok(commands::EditResult {
                template_update: None,
                edits: Vec::new(),
                selection: self.host.selection,
            })
        };
        let mut result = result?;
        if matches!(object.draft.kind, ObjectKind::InlineComment | ObjectKind::InlineMath) {
            let start = self.host.parsed.identity.from_byte + object.draft.range.start as u64;
            let forward = object.comment_exit.is_none_or(|(_, forward)| forward);
            let length = result.edits.first().map_or(object.draft.range.len(), |edit| edit.inserted_text.len());
            result.selection = DocumentSelection::caret(start + if forward { length as u64 } else { 0 });
        }
        if confirm {
            // 新建公式、图表或属性时已有块后空段。复用其真实位置，避免退出时重复插段。
            let parsed = &self.host.parsed;
            let end = object.draft.range.end;
            if object.exit_paragraph == Some(false)
                && let Some(&after) = parsed.blank_paragraphs.iter().find(|&&pos| pos >= end)
                && parsed.source[end..after].bytes().all(|b| matches!(b, b'\r' | b'\n'))
            {
                let new_end = result.edits.first().map_or(end, |edit| object.draft.range.start + edit.inserted_text.len());
                result.selection = DocumentSelection::caret(parsed.identity.from_byte + (new_end + (after - end)) as u64);
            } else if let Some(before) = object.exit_paragraph {
                let at = self.host.parsed.identity.from_byte + object.draft.range.start as u64;
                let paragraph = commands::apply(&self.host.parsed, DocumentSelection::caret(at), EditIntent::InsertParagraph { before })?;
                let insertion = paragraph.edits.into_iter().next().expect("paragraph insertion");
                let mut caret = paragraph.selection.head_byte;
                if let Some(edit) = result.edits.first_mut() {
                    if insertion.from_byte >= edit.to_byte {
                        caret = (caret as i128 + edit.inserted_text.len() as i128 - (edit.to_byte - edit.from_byte) as i128) as u64;
                    }
                    if insertion.from_byte == edit.from_byte {
                        edit.inserted_text.insert_str(0, &insertion.inserted_text);
                    } else if insertion.from_byte == edit.to_byte {
                        edit.inserted_text.push_str(&insertion.inserted_text);
                    } else {
                        result.edits.push(insertion);
                        result.edits.sort_by_key(|edit| edit.from_byte);
                    }
                } else { result.edits.push(insertion); }
                result.selection = DocumentSelection::caret(caret);
            }
        }
        if confirm {
            commands::validate_html_edits(&self.host.parsed, &result.edits)?;
        }
        self.host.interaction.draft = false;
        self.host.set_readonly(false);
        self.history_serial += 1;
        let group = format!(
            "{}:object:{}",
            self.host.parsed.identity.window_id, self.history_serial
        );
        let unchanged = result.edits.is_empty();
        let selection = result.selection;
        if let Err(error) = self.queue_result(result, &group, cx) {
            self.host.interaction.draft = true;
            self.host.set_readonly(true);
            return Err(error);
        }
        if unchanged { self.host.selection = selection; }
        self.object = None;
        self.invalidate();
        if let Some(intent) = spanning_resize { self.table_command(intent, cx); } else { self.submit(cx); }
        if refocus { window.focus(&self.focus, cx); }
        cx.emit(ControlEvent::DraftChanged {
            identity: self.host.parsed.identity.clone(),
            active: false,
        });
        cx.notify();
        Ok(())
    }

    pub(super) fn block_editing(&self) -> bool {
        self.object.as_ref().is_some_and(|o| (!o.image_preview || o.preview_return) && matches!(o.draft.kind, ObjectKind::Code | ObjectKind::Mermaid | ObjectKind::BlockMath | ObjectKind::BlockComment | ObjectKind::FrontMatter))
    }
    pub(super) fn finish_block_paragraph(&mut self, before: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(object) = &mut self.object { object.exit_paragraph = Some(before); }
        self.finish_object(true, window, cx);
    }
    pub(super) fn horizontal_block(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.keyboard_protected() && self.host.selection.range().is_empty() && self.quick_insert.is_none() {
            let at = self.local_cursor();
            let target = if forward { at } else { at.saturating_sub(1) };
            if let Some((range, _)) = super::super::comments::at(&self.host.parsed, target) {
                if (forward && at == range.start || !forward && at == range.end) && self.enter_block_at(target, !forward, window, cx) { return; }
            }
            if let Some(at) = self.layout.as_ref().and_then(|layout| layout.horizontal_caret(self.local_cursor(), super::super::navigation::CursorUnit::Grapheme, forward)) {
                if self.enter_block_at(at, !forward, window, cx) { return; }
            }
        }
        self.horizontal(forward, false, false, cx);
    }
    pub(super) fn block_target(&self, at: usize) -> Option<(Range<usize>, ObjectKind)> {
        if self.effective_mode() != ViewMode::Semantic || self.auxiliary_input || self.object.is_some() || self.host.editing_locked() { return None; }
        super::super::comments::at(&self.host.parsed, at).map(|(range, _)| (range, ObjectKind::InlineComment))
            .or_else(|| super::super::table_inline::atom_at(&self.host.parsed, at).filter(|run| matches!(run.atom, Some(super::super::html_table::InlineAtom::Math(_)))).map(|run| (run.source, ObjectKind::InlineMath)))
            .or_else(|| self.host.parsed.events.iter().find_map(|(event, range)| {
            if !range.contains(&at) { return None; }
            let kind = match event {
                pulldown_cmark::Event::Start(pulldown_cmark::Tag::CodeBlock(pulldown_cmark::CodeBlockKind::Fenced(info)))
                    if info.split_whitespace().next() == Some("mermaid") => ObjectKind::Mermaid,
                pulldown_cmark::Event::Start(pulldown_cmark::Tag::HtmlBlock)
                    if range.start == 0 && self.host.parsed.identity.from_byte == 0
                        && super::super::nomo_syntax::front_matter_end(&self.host.parsed.source) == Some(range.end)
                    => ObjectKind::FrontMatter,
                pulldown_cmark::Event::DisplayMath(_) => ObjectKind::BlockMath,
                pulldown_cmark::Event::InlineMath(_) => ObjectKind::InlineMath,
                _ => return None,
            };
            Some((range.clone(), kind))
        }))
    }
    pub(super) fn enter_block_at(&mut self, at: usize, last: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((range, kind)) = self.block_target(at) else { return false; };
        let start = range.start;
        self.move_to(at, false, cx);
        if self.host.pending_count() != 0 || self.host.presentation == Presentation::Preparing {
            self.pending_block_entry = Some(!last);
            cx.notify();
            return true;
        }
        self.begin_object(range, kind, window, cx);
        if let Some(object) = &self.object {
            let body_start = start + object.frame.as_ref().map_or(0, BlockFrame::body_start);
            let cursor = if last { object.draft.text.len() } else if kind == ObjectKind::InlineComment { 0 } else { at.saturating_sub(body_start).min(object.draft.text.len()) };
            object.child.update(cx, |view, cx| view.select(DocumentSelection::caret(cursor as u64), cx));
        }
        self.object.is_some()
    }
    fn exit_block(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(object) = &self.object else { return; };
        let start = object.draft.range.start;
        let old_end = object.draft.range.end;
        let target = self.layout.as_ref().and_then(|layout| layout.horizontal_caret(
            if forward { old_end.saturating_sub(1) } else { start },
            super::super::navigation::CursorUnit::Grapheme, forward));
        self.finish_object(true, window, cx);
        if self.object.is_some() { return; }
        if let Some(target) = target.filter(|target| if forward { *target >= old_end } else { *target < start }) {
            let target = if forward { self.local_cursor() + target.saturating_sub(old_end) } else { target };
            self.move_to(target, false, cx);
            return;
        }
        if forward && !self.host.parsed.context.has_following_block { return; }
        if !forward { self.move_to(start, false, cx); }
        self.pending_block_navigation = Some(forward);
        self.flush_block_navigation(cx);
    }
    pub(super) fn flush_block_navigation(&mut self, cx: &mut Context<Self>) {
        if self.host.pending_count() != 0 { return; }
        let Some(forward) = self.pending_block_navigation.take() else { return; };
        if self.windowed_navigation {
            cx.emit(ControlEvent::CursorBoundary { identity: self.host.parsed.identity.clone(),
                unit: super::super::navigation::CursorUnit::Grapheme, forward, extend_selection: false, delete: false });
        } else { self.horizontal(forward, false, false, cx); }
    }
    fn object_preview_spec(&self, cx: &App) -> Option<crate::embeds::EmbedSpec> {
        use crate::embeds::{EmbedKind, EmbedSpec};
        let object = self.object.as_ref()?;
        let text = object.draft.text.trim();
        let (kind, source) = match object.draft.kind {
            ObjectKind::InlineMath | ObjectKind::InsertInlineMath =>
                (EmbedKind::Math { display: false }, text.strip_prefix('$').and_then(|s| s.strip_suffix('$')).unwrap_or(text)),
            ObjectKind::BlockMath | ObjectKind::InsertBlockMath =>
                (EmbedKind::Math { display: true }, text.strip_prefix("$$").and_then(|s| s.strip_suffix("$$")).unwrap_or(text)),
            ObjectKind::Mermaid => {
                if object.frame.is_some() {
                    (EmbedKind::Mermaid, text)
                } else {
                    let source = text.split_once('\n').map(|(_, body)| body).unwrap_or(text);
                    let source = source.rsplit_once('\n').filter(|(_, last)| last.trim().starts_with("```") || last.trim().starts_with("~~~")).map_or(source, |(body, _)| body);
                    (EmbedKind::Mermaid, source)
                }
            }
            _ => return None,
        };
        if source.trim().is_empty() { return None; }
        let theme = cx.global::<Theme>();
        let color: gpui::Rgba = theme.fg.into();
        let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        let magnification = if object.image_preview && kind == EmbedKind::Mermaid {
            // 放大时按分辨率档位请求，交互期间可以继续使用已有位图。
            object.image_scale.unwrap_or(1.0).max(1.0).ceil()
        } else { 1.0 };
        Some(EmbedSpec { kind: kind.with_palette(theme.mermaid), source: source.to_string(), font_family: crate::theme::font_for(crate::theme::Family::Text, false, false).family.to_string(), em_px: cx.global::<Settings>().metrics().body_size(),
            device_scale: self.device_scale * magnification,
            color: [byte(color.r), byte(color.g), byte(color.b)], dark: theme.dark })
    }
    fn object_preview(&self, cx: &App) -> Option<(u64, crate::embeds::EmbedState)> {
        use crate::embeds::EmbedState;
        let object = self.object.as_ref()?;
        let key = object.preview_key?;
        let store = cx.global::<EmbedStore>();
        let state = store.state(key).unwrap_or(EmbedState::Pending);
        if matches!(state, EmbedState::Pending) {
            if let Some((fallback, info)) = self.object_preview_spec(cx).and_then(|spec| store.scaled_fallback(&spec)) {
                return Some((fallback, EmbedState::Ready(info)));
            }
        }
        Some((key, state))
    }
    pub(super) fn request_object_preview(&mut self, immediate: bool, cx: &mut Context<Self>) {
        let spec = self.object_preview_spec(cx);
        let identity = self.host.parsed.identity.clone();
        let Some(object) = &mut self.object else { return; };
        if spec.as_ref().map(|spec| spec.key()) == object.preview_key
            && (object.preview_task.is_some() || object.preview_key.is_some_and(|key| cx.global::<EmbedStore>().state(key).is_some())) { return; }
        object.preview_task = None;
        object.preview_key = spec.as_ref().map(|s| s.key());
        let Some(spec) = spec else { return; };
        let key = spec.key();
        if cx.global::<EmbedStore>().state(key).is_some() { return; }
        if immediate {
            cx.emit(ControlEvent::ResourceDemand { identity, requests: vec![ResourceRequest::Embed(spec)] });
            return;
        }
        let child_id = object.child.entity_id();
        object.preview_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
            let _ = this.update(cx, |view, cx| {
                if view.host.parsed.identity != identity || !view.object.as_ref().is_some_and(|o| o.preview_key == Some(key) && o.child.entity_id() == child_id) { return; }
                if let Some(object) = &mut view.object { object.preview_task = None; }
                cx.emit(ControlEvent::ResourceDemand { identity, requests: vec![ResourceRequest::Embed(spec)] });
            });
        }));
    }
    fn preview_image_path(&self) -> Option<PathBuf> {
        let gallery = self.object.as_ref()?.gallery.as_ref()?;
        let image = gallery.list.images.get(gallery.selected)?;
        if let Some(key) = &image.embedded {
            return crate::embedded_images::lookup(key).map(|_| key.clone());
        }
        crate::images::resolve_source(&image.src, self.base_dir.as_deref())
    }

    fn load_gallery(&self, cx: &mut Context<Self>) {
        let Some(object) = &self.object else { return; };
        let Some(gallery) = &object.gallery else { return; };
        let request = gallery.request.clone();
        let opened = self.host.parsed.clone();
        let port = self.code_view_port.clone();
        let child = object.child.entity_id();
        let task = cx.background_executor().spawn(async move {
            ImageList::collect(port.as_ref(), &opened, &request)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                let Some(object) = view.object.as_mut().filter(|o| o.child.entity_id() == child && o.draft.identity == view.host.parsed.identity) else { return; };
                let Some(gallery) = &mut object.gallery else { return; };
                match result {
                    Ok(list) => {
                        let byte = gallery.list.images[gallery.selected].byte;
                        if let Ok(selected) = list.images.binary_search_by_key(&byte, |image| image.byte) {
                            gallery.selected = selected;
                            gallery.list = list;
                            cx.notify();
                        } else { view.error(ControlError::NeedsContext("无法定位当前预览图片".into()), cx); }
                    }
                    Err(ControlError::Stale) => {}
                    Err(error) => view.error(error, cx),
                }
            });
        }).detach();
    }

    fn step_gallery(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(object) = &mut self.object else { return; };
        let Some(gallery) = &mut object.gallery else { return; };
        let next = if forward { gallery.selected + 1 } else { gallery.selected.saturating_sub(1) };
        if next == gallery.selected || next >= gallery.list.images.len() { return; }
        gallery.selected = next;
        gallery.lease = None;
        let image = &gallery.list.images[next];
        if let Some(key) = image.embedded.clone() {
            gallery.lease = crate::embedded_images::lookup(&key);
            if gallery.lease.is_none() && let Some(port) = self.code_view_port.clone() {
                let byte = image.byte;
                let revision = self.host.parsed.identity.revision;
                let request = gallery.request.clone();
                let child = object.child.entity_id();
                let task = cx.background_executor().spawn(async move {
                    let group = port.load_group(revision, byte, None, &request)?;
                    let _parsed = crate::nomo_mark::parse::ParsedWindow::parse(group.input, "preview-image", 0, group.context)?;
                    request.check()?;
                    crate::embedded_images::lookup(&key).ok_or(ControlError::InvalidRange)
                });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |view, cx| {
                        let Some(gallery) = view.object.as_mut().filter(|o| o.child.entity_id() == child)
                            .and_then(|o| o.gallery.as_mut()).filter(|g| g.selected == next) else { return; };
                        match result {
                            Ok(data) => gallery.lease = Some(data),
                            Err(error) => view.error(error, cx),
                        }
                        cx.notify();
                    });
                }).detach();
            }
        }
        object.reset_viewer();
        cx.notify();
    }

    pub(super) fn open_diagram_viewer(&mut self, range: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let returning = self.object.is_some();
        if !returning { self.begin_object(range, ObjectKind::Mermaid, window, cx); }
        if let Some(object) = &mut self.object {
            object.image_preview = true;
            object.preview_return = returning;
            object.reset_viewer();
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }
    pub(super) fn close_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(object) = self.object.as_mut().filter(|o| o.image_preview) else { return false; };
        if object.preview_return {
            object.image_preview = false;
            object.image_drag = None;
            window.focus(&object.child.focus_handle(cx), cx);
            self.request_object_preview(true, cx);
            cx.notify();
        } else { self.finish_object(false, window, cx); }
        true
    }
    fn preview_media(&self, cx: &App) -> Option<(PreviewMedia, (f32, f32))> {
        let object = self.object.as_ref()?;
        if object.draft.kind == ObjectKind::Mermaid {
            let (key, state) = self.object_preview(cx)?;
            let store = cx.global::<EmbedStore>();
            let crate::embeds::EmbedState::Ready(info) = state else { return None; };
            Some((PreviewMedia::Diagram(store.visible_raster(key, cx)?), (info.width, info.height)))
        } else {
            let path = self.preview_image_path()?;
            let store = cx.global::<ImageStore>();
            let (width, height) = store.size(&path)?;
            store.image(&path)?;
            Some((PreviewMedia::Image(path), (width as f32, height as f32)))
        }
    }
    fn preview_scale(&self, window: &Window, cx: &App) -> f32 {
        let Some(object) = &self.object else { return 1.0; };
        if let Some(scale) = object.image_scale { return scale; }
        let Some((_, (width, height))) = self.preview_media(cx) else { return 1.0; };
        let viewport = window.viewport_size();
        let available = ((f32::from(viewport.width) - 80.0).max(1.0), (f32::from(viewport.height) - 120.0).max(1.0));
        (available.0 / width.max(1.0)).min(available.1 / height.max(1.0)).min(1.0).max(0.01)
    }
    pub(super) fn viewer_key(&mut self, keys: &gpui::Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.object.as_ref().is_some_and(|o| o.image_preview) { return false; }
        match keys.key.as_str() {
            "escape" => { self.close_viewer(window, cx); }
            "+" | "=" => self.zoom_viewer(0.1, None, window, cx),
            "-" => self.zoom_viewer(-0.1, None, window, cx),
            "left" | "right" if keys.modifiers == Default::default() => self.step_gallery(keys.key == "right", cx),
            "up" | "down" if keys.modifiers == Default::default() && self.object.as_ref().is_some_and(|o| o.gallery.is_some()) => {
                self.zoom_viewer(if keys.key == "up" { 0.1 } else { -0.1 }, None, window, cx);
            }
            "0" => if let Some(object) = &mut self.object {
                object.reset_viewer();
                self.request_object_preview(true, cx);
                cx.notify();
            },
            _ => {}
        }
        cx.stop_propagation();
        true
    }
    pub(super) fn zoom_viewer(&mut self, delta: f32, pivot: Option<Point<Pixels>>, window: &Window, cx: &mut Context<Self>) {
        let old = self.preview_scale(window, cx).max(0.01);
        let viewport = window.viewport_size();
        let center = point(viewport.width / 2.0, viewport.height / 2.0);
        if let Some(object) = &mut self.object {
            // 适应长图时可能低于 10%；缩小不能被旧下限反向放大。
            let next = (old + delta).clamp(0.01, 3.0);
            let pivot = pivot.unwrap_or(center) - center;
            object.image_offset = pivot - (pivot - object.image_offset) * (next / old);
            object.image_scale = Some(next);
        }
        self.request_object_preview(false, cx);
        cx.notify();
    }
    fn image_preview_panel(&self, window: &Window, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        use crate::ui::components::{icon, IconName, tooltip};
        let object = self.object.as_ref().filter(|object| object.image_preview)?;
        let locale = crate::ui::toolbar_i18n::ToolbarLocale::current(cx);
        let theme = cx.global::<Theme>().clone();
        let viewport = window.viewport_size();
        let path = self.preview_image_path();
        let store = cx.global::<ImageStore>();
        let loaded = self.preview_media(cx);
        let scale = self.preview_scale(window, cx);
        let mut contents = div().absolute().inset_0().overflow_hidden().flex().items_center().justify_center();
        if let Some((media, (width, height))) = loaded {
            let preview = match media {
                PreviewMedia::Image(path) => gpui::canvas(|_, _, _| (), move |bounds, _, window, cx| {
                    if bounds.intersect(&window.content_mask().bounds).is_empty() { return; }
                    let store = cx.global::<ImageStore>();
                    if let Some(image) = store.image(&path) {
                        store.paint_frame(&path, image, bounds, gpui::Corners::default(), window, cx);
                        crate::nomo_mark::paint::paint_image_notice(store, &path, bounds, cx.global::<Theme>(), window, cx);
                    }
                }).w(px(width * scale)).h(px(height * scale)).into_any_element(),
                PreviewMedia::Diagram(raster) => raster.element(width * scale, height * scale),
            };
            contents = contents.child(div().relative().left(object.image_offset.x).top(object.image_offset.y)
                .child(preview));
        } else {
            let embed_failure = object.preview_key.and_then(|key| cx.global::<EmbedStore>().state(key)).and_then(|state| match state {
                crate::embeds::EmbedState::Failed(message) => Some(message), _ => None });
            let message = embed_failure.as_deref().or_else(|| path.as_deref().and_then(|path| store.failure_key(path).map(|key| locale.app_text(key))))
                .or_else(|| object.preview_key.map(|key| locale.app_text(cx.global::<EmbedStore>().notice_key(key))))
                .unwrap_or_else(|| locale.app_text(if object.gallery.is_some() && path.is_none() { "preview.inaccessible" } else { "preview.loading" }));
            let source = object.gallery.as_ref().and_then(|gallery| gallery.list.images.get(gallery.selected));
            if let (Some(entry), Some(path)) = (source, path.as_ref().filter(|p| store.failure_key(p).is_some())) {
                let target = path.clone();
                contents = contents.flex_col().gap(px(8.0))
                    .child(if crate::images::is_http_image(path) || crate::embedded_images::is_key(path) { message.to_owned() } else {
                        locale.app_format("editor.imageStatus", &[("status", message), ("detail", &entry.src)])
                    })
                    .child(crate::ui::components::button("retry-preview-image", locale.context_text("reloadImage"), None,
                        crate::ui::components::ButtonKind::Ghost, &theme)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            crate::images::invalidate(&target, cx);
                            crate::images::request(vec![target.clone()], cx);
                            cx.stop_propagation();
                        })));
            } else { contents = contents.child(message.to_string()); }
            // 队列满或位图已淘汰时，下一次解码完成会刷新窗口，再为仍在看的图片排队。
            if let Some(path) = path.filter(|path| !store.is_pending_or_known(path)) {
                cx.emit(ControlEvent::ResourceDemand { identity: self.host.parsed.identity.clone(), requests: vec![ResourceRequest::Image(path)] });
            }
        }
        if let Some(gallery) = object.gallery.as_ref().filter(|gallery| gallery.list.images.len() > 1) {
            let total = gallery.list.images.len();
            contents = contents.child(div().absolute().left(px(16.0)).top(px(16.0)).rounded(px(8.0))
                .px(px(10.0)).py(px(6.0)).bg(theme.surface.opacity(0.92)).text_color(theme.muted)
                .child(format!("{} / {total}", gallery.selected + 1)));
            for forward in [false, true] {
                let enabled = if forward { gallery.selected + 1 < total } else { gallery.selected > 0 };
                let glyph = icon(IconName::ChevronRight, 20.0, theme.fg)
                    .when(!forward, |s| s.with_transformation(gpui::Transformation::rotate(gpui::radians(std::f32::consts::PI))));
                let label = locale.app_text(if forward { "preview.nextImage" } else { "preview.previousImage" });
                let button = div().id(("gallery-arrow", usize::from(forward))).absolute()
                    .top((viewport.height / 2.0 - px(20.0)).max(px(0.0)))
                    .when(forward, |s| s.right(px(12.0))).when(!forward, |s| s.left(px(12.0)))
                    .size(px(40.0)).rounded_full().flex().items_center().justify_center()
                    .bg(theme.surface).border_1().border_color(theme.border).opacity(if enabled { 0.72 } else { 0.32 })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(enabled, |s| s.cursor_pointer().hover(|s| s.opacity(1.0).bg(theme.hover))
                        .tooltip(tooltip(label)).on_click(cx.listener(move |view, _, _, cx| view.step_gallery(forward, cx))))
                    .child(glyph);
                contents = contents.child(button);
            }
        }
        let mut controls = div().relative().occlude().flex().gap(px(6.0)).items_center().p(px(5.0)).rounded(px(8.0)).bg(theme.surface)
            .child(format!("{}%", (scale * 100.0).round() as u32));
        for (id, label, glyph) in [(0, locale.app_text("shortcuts.zoomOut"), IconName::ZoomOut), (1, locale.app_text("preview.fit"), IconName::RotateCcw), (2, locale.app_text("shortcuts.zoomIn"), IconName::ZoomIn), (3, locale.app_text("window.close"), IconName::Close)] {
            controls = controls.child(div().id(("image-preview-control", id as usize)).size(px(30.0)).flex().items_center().justify_center().cursor_pointer()
                .rounded(px(4.0)).hover(|s| s.bg(theme.hover)).tooltip(tooltip(label)).child(icon(glyph, 16.0, theme.fg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _, window, cx| {
                    if id == 3 { view.close_viewer(window, cx); return; }
                    if id != 1 { view.zoom_viewer(if id == 0 { -0.1 } else { 0.1 }, None, window, cx); return; }
                    if let Some(object) = &mut view.object {
                        object.reset_viewer();
                    }
                    view.request_object_preview(true, cx);
                    cx.notify();
                })));
        }
        let toolbar = div().absolute().top_0().left_0().right_0().pt(px(16.0)).pr(px(16.0)).flex().justify_end();
        #[cfg(target_os = "windows")]
        let toolbar = toolbar.when(!window.is_fullscreen(), |bar| {
            bar.child(crate::ui::window_chrome::drag_surface("image-preview-titlebar"))
        });
        let toolbar = toolbar.child(controls.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()));

        let contents = contents.id("image-preview-canvas")
            .cursor(gpui::CursorStyle::OpenHand)
            .on_mouse_down(MouseButton::Left, cx.listener(|view, event: &MouseDownEvent, _, cx| {
                if let Some(object) = &mut view.object { object.image_drag = Some(event.position); cx.notify(); } cx.stop_propagation();
            }))
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
                if let Some(object) = &mut view.object {
                    if let Some(from) = object.image_drag.take() {
                        if event.pressed_button == Some(MouseButton::Left) {
                            object.image_offset += event.position - from;
                            object.image_drag = Some(event.position);
                        }
                        cx.notify();
                    }
                }
                cx.stop_propagation();
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|view, _, _, cx| { if view.object.as_mut().and_then(|object| object.image_drag.take()).is_some() { cx.notify(); } cx.stop_propagation(); }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|view, _, _, cx| {
                if view.object.as_mut().and_then(|object| object.image_drag.take()).is_some() {
                    cx.notify();
                    cx.stop_propagation();
                }
            }));
        let dragging = object.image_drag.is_some();
        let background = if object.draft.kind == ObjectKind::Mermaid { theme.surface.opacity(0.9) } else { theme.surface };
        let panel = div().id("image-preview").w(viewport.width).h(viewport.height).relative().bg(background).text_color(theme.fg).occlude()
            .on_scroll(cx.listener(|view, event: &gpui::ScrollEvent, window, cx| {
                let delta = event.delta.pixel_delta(px(16.0));
                if event.modifiers.control || event.modifiers.platform {
                    view.zoom_viewer(if delta.y > px(0.0) { 0.1 } else { -0.1 }, Some(event.position), window, cx);
                } else if let Some(object) = &mut view.object { object.image_offset += delta; cx.notify(); }
                cx.stop_propagation();
            }))
            .child(contents).child(toolbar);
        #[cfg(target_os = "windows")]
        let panel = panel.when(!window.is_maximized() && !window.is_fullscreen(), |panel| {
            panel.child(crate::ui::window_chrome::top_resize_guard(window))
        });
        let mut panel = panel.into_any_element();
        Some(gpui::deferred(gpui::canvas(move |_, window, cx| {
            panel.layout_as_root(size(gpui::AvailableSpace::Definite(viewport.width), gpui::AvailableSpace::Definite(viewport.height)), window, cx);
            panel.prepaint_at(point(px(0.0), px(0.0)), window, cx);
            panel
        }, move |_, mut panel: gpui::AnyElement, window, cx| {
            window.with_content_mask(None, |window| panel.paint(window, cx));
            if dragging { window.set_window_cursor_style(gpui::CursorStyle::ClosedHand); }
        }).absolute().inset_0()).with_priority(10).into_any_element())
    }
    pub(super) fn image_range_at(&self, at: usize) -> Option<Range<usize>> {
        crate::nomo_mark::image_properties::image_range_at(&self.host.parsed, at)
    }
    fn embed_editor_panel(&self, rect: (f32, f32, f32, f32), window: &Window, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        use crate::embeds::EmbedState;
        use crate::ui::components::tooltip;
        let object = self.object.as_ref()?;
        let (input_height, preview_height) = self.embed_edit_heights(window, cx)?;
        let locale = crate::ui::toolbar_i18n::ToolbarLocale::current(cx);
        let (left, top, width, height) = rect;
        let diagram = object.draft.kind == ObjectKind::Mermaid;
        let zoom = cx.global::<Settings>().metrics().zoom;
        let theme = cx.global::<Theme>().clone();
        let inset = 1.0 + 2.0 * zoom;
        let input_padding = if diagram { 12.0 } else { 10.0 } * zoom;
        let content_width = (width - inset * 2.0).max(1.0);
        object.child.update(cx, |view, cx| view.prepare_layout((content_width - input_padding * 2.0).max(1.0), window, cx));
        let input = div().id("embed-source-scroll").h(px(input_height)).flex_shrink_0()
            .px(px(input_padding)).py(px(if diagram { 10.0 } else { 8.0 } * zoom))
            .overflow_y_scroll().bg(theme.surface).rounded(px(3.0 * zoom))
            .child(object.child.clone());
        let mut panel = div().id("embed-editor").absolute().left(px(left)).top(px(top)).w(px(width)).h(px(height))
            .flex().flex_col().p(px(2.0 * zoom)).border_1().border_color(theme.accent).rounded(px(3.0 * zoom))
            .bg(theme.hover).text_color(theme.fg)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(input);
        if diagram {
            let range = object.draft.range.clone();
            panel = panel.child(div().h(px(40.0 * zoom)).mt(px(14.0 * zoom)).pb(px(8.0 * zoom)).flex_shrink_0()
                .flex().justify_end()
                .child(div().id("draft-diagram-fullscreen").size(px(32.0 * zoom)).flex().items_center().justify_center()
                    .rounded(px(3.0 * zoom)).hover(|s| s.bg(theme.surface)).cursor_pointer()
                    .tooltip(tooltip(locale.app_text("preview.enlarge"))).child(gpui::svg().path("icons/maximize.svg").size(px(16.0 * zoom)).text_color(theme.muted))
                    .on_click(cx.listener(move |view, _, window, cx| view.open_diagram_viewer(range.clone(), window, cx)))));
        }
        let pad = if diagram { 12.0 } else { 8.0 } * zoom;
        let mut preview = div().id("embed-preview-scroll").h(px(preview_height)).flex_shrink_0().p(px(pad))
            .overflow_x_scroll().overflow_y_scroll().text_size(px(12.0 * zoom))
            .when(!diagram, |s| s.mt(px(8.0 * zoom)));
        if let Some((key, state)) = self.object_preview(cx) {
            match state {
                EmbedState::Ready(info) => if let Some(raster) = cx.global::<EmbedStore>().visible_raster(key, cx) {
                    let available_width = (content_width - pad * 2.0).max(1.0);
                    let available_height = (preview_height - pad * 2.0).max(1.0);
                    // 维持正常阅读尺寸；宽图／公式在块内滚动，不能为了固定预览框把内容缩成缩略图。
                    preview = preview.child(div().w(px(info.width.max(available_width))).min_h(px(available_height))
                        .flex().items_center().justify_center()
                        .child(raster.element(info.width, info.height)));
                } else { preview = preview.text_color(theme.muted).child(locale.app_text(cx.global::<EmbedStore>().notice_key(key))); },
                EmbedState::Failed(message) => preview = preview.text_color(theme.warning).child(message.to_string()),
                EmbedState::Pending => preview = preview.text_color(theme.muted).child(locale.app_text("preview.generating")),
            }
        }
        Some(panel.child(preview).into_any_element())
    }
    pub(super) fn object_panel(&self, window: &Window, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if self.comment_editing() { return None; }
        if let Some(preview) = self.image_preview_panel(window, cx) { return Some(preview); }
        let object = self.object.as_ref()?;
        let locale = crate::ui::toolbar_i18n::ToolbarLocale::current(cx);
        let theme = cx.global::<Theme>();
        let local = self.block_editor_rect();
        // 块内编辑没有临时弹窗回退：首帧几何尚未就绪时等待布局，不显示错位的通用面板。
        if self.block_editing() && local.is_none() { return None; }
        if matches!(object.draft.kind, ObjectKind::BlockMath | ObjectKind::Mermaid) {
            return self.embed_editor_panel(local?, window, cx);
        }
        if object.draft.kind == ObjectKind::InlineMath {
            let (x, y, w, h) = self.layout.as_ref()?.math_input_rect()?;
            let zoom = cx.global::<Settings>().metrics().zoom;
            let mut overlay = div().absolute().top_0().left_0().w_full().h(px(0.0))
                .child(div().absolute().left(px(x + 6.0 * zoom)).top(px(y + 3.0 * zoom))
                    .w(px((w - 12.0 * zoom).max(1.0))).h(px((h - 6.0 * zoom).max(1.0))).overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(object.child.clone()));
            if let Some((key, state)) = self.object_preview(cx) {
                let store = cx.global::<EmbedStore>();
                let mut preview = div().id("inline-math-preview").p(px(10.0 * zoom)).max_w(px(360.0 * zoom))
                    .bg(theme.surface).border_1().border_color(theme.border).rounded(px(6.0 * zoom)).shadow_md().text_size(px(12.0 * zoom));
                match state {
                    crate::embeds::EmbedState::Ready(info) => if let Some(image) = store.visible_image(key, cx) {
                        let scale = (320.0 * zoom / info.width.max(1.0)).min(100.0 * zoom / info.height.max(1.0)).min(1.0);
                        preview = preview.child(gpui::img(image).w(px(info.width * scale)).h(px(info.height * scale)));
                    } else { preview = preview.child(locale.app_text(store.notice_key(key))); },
                    crate::embeds::EmbedState::Failed(message) => preview = preview.child(message.to_string()),
                    _ => preview = preview.child(locale.app_text("preview.generating")),
                }
                // 短文的正文边界可能仅一行。用本帧编辑栏的裁剪范围和预览实际尺寸决定上下位置。
                overlay = overlay.child(gpui::canvas(move |input, window, cx| {
                    let pane = window.content_mask().bounds;
                    if !pane.intersects(&input) { return None; }
                    let mut preview = preview.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).into_any_element();
                    let measured = preview.layout_as_root(size(AvailableSpace::MaxContent, AvailableSpace::MaxContent), window, cx);
                    preview.prepaint_at(inline_math_preview_origin(input, measured, pane), window, cx);
                    Some(preview)
                }, |_, preview, window, cx| {
                    if let Some(mut preview) = preview { preview.paint(window, cx); }
                }).absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h)));
            }
            return Some(overlay.into_any_element());
        }
        let width = local.map(|(_, _, w, _)| w).unwrap_or_else(|| self
            .bounds
            .map_or(600.0, |bounds| f32::from(bounds.size.width) - 48.0));
        let (_, top) = self.popup_position(width, 500.0, false);
        let (left, top, _, panel_height) = local.unwrap_or((24.0, top, width, 500.0));
        let name = match object.payload.as_ref() {
            Some(super::super::html_table::InlineAtom::Math(_)) => locale.text("formula"),
            Some(super::super::html_table::InlineAtom::Comment(_)) => locale.text("comment"),
            Some(super::super::html_table::InlineAtom::Footnote(_)) => locale.text("object_footnote"),
            _ => match object.draft.kind {
                ObjectKind::Code => locale.text("object_code"),
                ObjectKind::BlockComment => locale.text("comment"),
                ObjectKind::FrontMatter => "Front Matter",
                ObjectKind::InlineMath | ObjectKind::InsertInlineMath | ObjectKind::BlockMath | ObjectKind::InsertBlockMath => locale.text("formula"),
            ObjectKind::InlineComment | ObjectKind::InsertInlineComment | ObjectKind::InsertBlockComment => locale.text("comment_insert"),
                ObjectKind::Mermaid => "Mermaid",
                ObjectKind::Image => locale.text("object_image"),
                ObjectKind::Link => locale.text("object_link"),
                ObjectKind::Details => locale.text("object_details"),
                ObjectKind::Html => "HTML",
                ObjectKind::TableSize => locale.text("object_table"),
            },
        };
        let preview = object.preview_key.map(|key| {
            let store = cx.global::<EmbedStore>();
            let mut panel = div().id("object-preview").mt(px(10.0)).h(px(180.0)).overflow_y_scroll()
                .flex().items_center().justify_center().bg(theme.code_bg).rounded(px(6.0)).text_size(px(12.0));
            match store.state(key) {
                Some(crate::embeds::EmbedState::Ready(info)) => if let Some(raster) = store.visible_raster(key, cx) {
                    let scale = ((width - 40.0).max(20.0) / info.width.max(1.0)).min(164.0 / info.height.max(1.0)).min(1.0);
                    panel = panel.child(raster.element(info.width * scale, info.height * scale));
                } else { panel = panel.child(locale.app_text(store.notice_key(key))); },
                Some(crate::embeds::EmbedState::Failed(message)) => panel = panel.child(message.to_string()),
                _ => panel = panel.child(locale.app_text("preview.generating")),
            }
            if object.draft.kind == ObjectKind::Mermaid {
                let range = object.draft.range.clone();
                panel = panel.relative().child(div().id("draft-diagram-fullscreen").absolute().top(px(8.0)).right(px(8.0))
                    .size(px(28.0)).cursor_pointer().tooltip(crate::ui::components::tooltip(locale.app_text("preview.enlarge")))
                    .child(gpui::svg().path("icons/maximize.svg").size(px(16.0)).text_color(theme.muted)).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |view, _, window, cx| view.open_diagram_viewer(range.clone(), window, cx))));
            }
            panel
        });
        let mut input = div()
            .id("object-scroll")
            .h(px(if local.is_some() { (panel_height - 112.0 - if preview.is_some() { 190.0 } else { 0.0 }).max(32.0) }
                else if preview.is_some() { 190.0 } else { 280.0 }))
            .overflow_y_scroll();
        input = input.child(object.child.clone());
        Some(
            div()
                .absolute()
                .top(px(top))
                .left(px(left))
                .w(px(width))
                .max_h(px(panel_height))
                .bg(theme.surface)
                .text_color(theme.fg)
                .border_1()
                .border_color(theme.border)
                .rounded_lg()
                .shadow_lg()
                .p_4()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(locale.text("edit_object").replace("{name}", name))
                .child(input)
                .children(preview)
                .child(
                    div()
                        .flex()
                        .gap_3()
                        .pt_3()
                        .child(
                            div()
                                .id("object-confirm")
                                .px_3()
                                .py_1()
                                .cursor_pointer()
                                .child(locale.text("confirm"))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.finish_object(true, window, cx)
                                })),
                        )
                        .child(
                            div()
                                .id("object-cancel")
                                .px_3()
                                .py_1()
                                .cursor_pointer()
                                .child(locale.text("cancel"))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.finish_object(false, window, cx)
                                })),
                        ),
                ).into_any_element(),
        )
    }
}

#[test]
fn inline_math_preview_prefers_space_below_the_first_line_and_flips_near_the_bottom() {
    let pane = Bounds::new(point(px(250.), px(110.)), size(px(600.), px(500.)));
    let preview = size(px(80.), px(40.));
    let input = |x, y| Bounds::new(point(px(x), px(y)), size(px(72.), px(24.)));
    for y in [150., 350., 542.] {
        let line = input(457., y);
        assert_eq!(inline_math_preview_origin(line, preview, pane), point(line.left(), line.bottom() + px(4.)));
    }
    let last = input(778., 570.);
    let origin = inline_math_preview_origin(last, preview, pane);
    assert_eq!(origin.y + preview.height, last.top() - px(4.));
    assert_eq!(origin.x + preview.width, pane.right());
}

#[test]
fn inline_math_preview_never_covers_input_in_a_short_pane() {
    let pane = Bounds::new(point(px(0.), px(100.)), size(px(200.), px(80.)));
    let preview = size(px(120.), px(100.));
    for y in [100., 128., 156.] {
        let input = Bounds::new(point(px(0.), px(y)), size(px(72.), px(24.)));
        let origin = inline_math_preview_origin(input, preview, pane);
        assert!(!Bounds::new(origin, preview).intersects(&input));
    }
}
