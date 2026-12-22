//! 输入框（默认单行，批注可选多行）。基于 gpui `examples/input.rs` 改写：支持输入法组字，
//! 并修正示例中组字新选区误加 `range.end` 导致的越界。

use crate::theme::{Family, Theme, font_for};
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, Hsla, IntoElement, LayoutId,
    MouseButton, MouseDownEvent, PaintQuad, Pixels, Point, Render, ShapedLine, SharedString, Style, TextRun,
    UTF16Selection, UnderlineStyle, Window, actions, div, fill, point, prelude::*, px, relative, size,
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

mod multiline;

actions!(text_field, [FieldBackspace, FieldDelete, FieldLeft, FieldRight, FieldExtendLeft, FieldExtendRight, FieldSelectAll, FieldHome, FieldEnd, FieldPaste, FieldCopy, FieldCut, FieldSubmit, FieldSubmitBack, FieldCancel]);

pub enum FieldEvent {
    Changed,
    Submit { backwards: bool },
    Cancel,
}

pub struct TextField {
    focus: FocusHandle,
    pub content: String,
    placeholder: SharedString,
    selected: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    dragging: bool,
    scroll_x: Pixels,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    multiline: Option<Box<multiline::Rows>>,
    popover_style: bool,
    settings_style: bool,
    settings_mono: bool,
    search_style: Option<SearchStyle>,
    code_language_style: bool,
    invalid: bool,
    pub(crate) password: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum SearchStyle { Emoji, QuickOpen }

impl EventEmitter<FieldEvent> for TextField {}

impl Focusable for TextField {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TextField {
    pub fn is_composing(&self) -> bool { self.marked.is_some() }
    pub fn new(placeholder: &str, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            content: String::new(),
            placeholder: placeholder.to_string().into(),
            selected: 0..0,
            reversed: false,
            marked: None,
            dragging: false,
            scroll_x: px(0.),
            last_layout: None,
            last_bounds: None,
            multiline: None,
            popover_style: false,
            settings_style: false,
            settings_mono: false,
            search_style: None,
            code_language_style: false,
            invalid: false,
            password: false,
        }
    }

    pub fn set_placeholder(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.placeholder.as_ref() != text { self.placeholder = text.to_string().into(); cx.notify(); }
    }
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.reversed = false;
        self.content = text.to_string();
        let end = self.content.len();
        self.selected = if self.multiline.is_some() { end..end } else { 0..end };
        self.marked = None;
        cx.emit(FieldEvent::Changed);
        cx.notify();
    }
    pub fn select_all_text(&mut self, cx: &mut Context<Self>) {
        self.selected = 0..self.content.len();
        self.reversed = false;
        cx.notify();
    }
    pub fn select_file_stem(&mut self, cx: &mut Context<Self>) {
        let end = self.content.rfind('.').filter(|index| *index > 0).unwrap_or(self.content.len());
        self.selected = 0..end;
        self.reversed = false;
        cx.notify();
    }
    pub fn set_tab_stop(&mut self) {
        self.focus = self.focus.clone().tab_index(0).tab_stop(true);
    }
    pub fn set_popover_style(&mut self, cx:&mut Context<Self>) {
        self.popover_style=true;
        cx.notify();
    }
    pub fn set_code_language_style(&mut self) {
        self.code_language_style = true;
        self.settings_mono = true;
    }
    pub fn set_settings_style(&mut self) {
        self.popover_style = true;
        self.settings_style = true;
        self.set_tab_stop();
    }
    pub fn set_settings_monospace(&mut self) {
        self.settings_mono = true;
    }
    pub fn set_emoji_search_style(&mut self, cx: &mut Context<Self>) {
        self.popover_style = true;
        self.search_style = Some(SearchStyle::Emoji);
        cx.notify();
    }
    pub fn set_quick_open_style(&mut self) {
        self.popover_style = true;
        self.search_style = Some(SearchStyle::QuickOpen);
    }
    pub fn set_invalid(&mut self, invalid:bool, cx:&mut Context<Self>) {
        self.invalid=invalid;
        cx.notify();
    }

    fn display_offset(&self, byte: usize) -> usize {
        if self.password { self.content[..byte].chars().count() * '•'.len_utf8() } else { byte }
    }

    fn content_offset(&self, display_byte: usize) -> usize {
        if self.password {
            self.content.char_indices().nth(display_byte / '•'.len_utf8()).map_or(self.content.len(), |(i, _)| i)
        } else { display_byte }
    }

    fn layout_matches(&self, layout: &ShapedLine) -> bool {
        if self.password {
            layout.text.chars().all(|c| c == '•') && layout.text.len() == self.display_offset(self.content.len())
        } else { layout.text.as_ref() == self.content.as_str() }
    }

    fn cursor(&self) -> usize {
        if self.reversed { self.selected.start } else { self.selected.end }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected = offset..offset;
        cx.notify();
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content.grapheme_indices(true).rev().find_map(|(index, _)| (index < offset).then_some(index)).unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content.grapheme_indices(true).find_map(|(index, _)| (index > offset).then_some(index)).unwrap_or(self.content.len())
    }

    fn replace(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        self.content.replace_range(range.clone(), text);
        self.selected = range.start + text.len()..range.start + text.len();
        cx.emit(FieldEvent::Changed);
        cx.notify();
    }

    fn on_backspace(&mut self, _: &FieldBackspace, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_empty() {
            self.selected.start = self.previous_boundary(self.cursor());
        }
        let range = self.selected.clone();
        self.replace(range, "", cx);
    }

    fn on_delete(&mut self, _: &FieldDelete, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_empty() {
            self.selected.end = self.next_boundary(self.cursor());
        }
        let range = self.selected.clone();
        self.replace(range, "", cx);
    }

    fn on_left(&mut self, _: &FieldLeft, _: &mut Window, cx: &mut Context<Self>) {
        let target = if self.selected.is_empty() { self.previous_boundary(self.cursor()) } else { self.selected.start };
        self.move_to(target, cx);
    }

    fn on_right(&mut self, _: &FieldRight, _: &mut Window, cx: &mut Context<Self>) {
        let target = if self.selected.is_empty() { self.next_boundary(self.cursor()) } else { self.selected.end };
        self.move_to(target, cx);
    }

    fn on_select_all(&mut self, _: &FieldSelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.selected = 0..self.content.len();
        cx.notify();
    }

    fn on_home(&mut self, _: &FieldHome, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn on_end(&mut self, _: &FieldEnd, _: &mut Window, cx: &mut Context<Self>) {
        let end = self.content.len();
        self.move_to(end, cx);
    }

    fn on_paste(&mut self, _: &FieldPaste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let range = self.selected.clone();
            self.replace(range, &paste_text(&text, self.multiline.is_some()), cx);
        }
    }

    fn on_copy(&mut self, _: &FieldCopy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.password && !self.selected.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.content[self.selected.clone()].to_string()));
        }
    }

    fn on_cut(&mut self, _: &FieldCut, window: &mut Window, cx: &mut Context<Self>) {
        if self.password { return; }
        let expected = self.content[self.selected.clone()].to_string();
        self.on_copy(&FieldCopy, window, cx);
        if cx.read_from_clipboard().and_then(|item| item.text()) != Some(expected) { return; }
        let range = self.selected.clone();
        self.replace(range, "", cx);
    }

    fn submit(&mut self, backwards: bool, cx: &mut Context<Self>) {
        if self.is_composing() { return; }
        if self.multiline.is_some() {
            self.replace(self.selected.clone(), "\n", cx);
        } else {
            cx.emit(FieldEvent::Submit { backwards });
        }
    }

    fn on_cancel(&mut self, _: &FieldCancel, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() { return; }
        cx.emit(FieldEvent::Cancel);
    }

    fn extend_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let anchor = if self.reversed { self.selected.end } else { self.selected.start };
        self.reversed = offset < anchor;
        self.selected = anchor.min(offset)..anchor.max(offset);
        cx.notify();
    }

    fn mouse_offset(&self, position: Point<Pixels>) -> usize {
        if let Some(rows) = &self.multiline {
            return self.last_bounds.and_then(|b| rows.offset_at(&self.content, b, position)).unwrap_or(self.content.len());
        }
        match (&self.last_layout, self.last_bounds) {
            (Some(layout), Some(bounds)) if self.layout_matches(layout) =>
                self.content_offset(layout.closest_index_for_x(position.x - bounds.left() + self.scroll_x)),
            _ => self.content.len(),
        }
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let offset = self.mouse_offset(event.position);
        self.dragging = event.click_count == 1;
        if event.click_count >= 3 {
            self.on_select_all(&FieldSelectAll, window, cx);
        } else if event.click_count == 2 {
            if let Some((start, word)) = self.content.split_word_bound_indices()
                .find(|(start, word)| offset < start + word.len() || start + word.len() == self.content.len()) {
                self.selected = start..start + word.len();
                self.reversed = false;
                cx.notify();
            }
        } else if event.modifiers.shift {
            self.extend_to(offset, cx);
        } else {
            self.move_to(offset, cx);
        }
    }

    fn utf16_to_utf8(&self, utf16: usize) -> usize {
        let mut units = 0;
        for (index, ch) in self.content.char_indices() {
            if units >= utf16 {
                return index;
            }
            units += ch.len_utf16();
        }
        self.content.len()
    }

    fn utf8_to_utf16(&self, utf8: usize) -> usize {
        self.content[..utf8.min(self.content.len())].chars().map(char::len_utf16).sum()
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.utf16_to_utf8(range.start)..self.utf16_to_utf8(range.end)
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.utf8_to_utf16(range.start)..self.utf8_to_utf16(range.end)
    }
}

impl EntityInputHandler for TextField {
    fn text_for_range(&mut self, range_utf16: Range<usize>, actual: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual.replace(self.range_to_utf16(&range));
        Some(if self.password { "*".repeat(self.content[range].encode_utf16().count()) } else { self.content[range].to_string() })
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.range_to_utf16(&self.selected), reversed: self.reversed })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.take().is_some() { cx.emit(FieldEvent::Changed); cx.notify(); }
    }

    fn replace_text_in_range(&mut self, range_utf16: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        let range = range_utf16.as_ref().map(|range| self.range_from_utf16(range)).or(self.marked.clone()).unwrap_or(self.selected.clone());
        self.marked = None;
        self.replace(range, text, cx);
    }

    fn replace_and_mark_text_in_range(&mut self, range_utf16: Option<Range<usize>>, text: &str, selected_utf16: Option<Range<usize>>, _: &mut Window, cx: &mut Context<Self>) {
        let range = range_utf16.as_ref().map(|range| self.range_from_utf16(range)).or(self.marked.clone()).unwrap_or(self.selected.clone());
        self.content.replace_range(range.clone(), text);
        self.marked = (!text.is_empty()).then(|| range.start..range.start + text.len());
        self.selected = match selected_utf16 {
            Some(selected) => {
                let to_utf8 = |utf16: usize| {
                    let mut units = 0;
                    for (index, ch) in text.char_indices() {
                        if units >= utf16 {
                            return index;
                        }
                        units += ch.len_utf16();
                    }
                    text.len()
                };
                range.start + to_utf8(selected.start)..range.start + to_utf8(selected.end)
            }
            None => range.start + text.len()..range.start + text.len(),
        };
        cx.notify();
    }

    fn bounds_for_range(&mut self, range_utf16: Range<usize>, bounds: Bounds<Pixels>, window: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let bounds = self.last_bounds.unwrap_or(bounds);
        if let Some(rows) = &self.multiline {
            return Some(rows.ime_bounds(self, self.range_from_utf16(&range_utf16), bounds, window));
        }
        if self.content.is_empty() { return Some(Bounds::new(bounds.origin, size(px(0.), bounds.size.height))); }
        let layout = self.last_layout.as_ref().filter(|line| self.layout_matches(line))?;
        let range = self.range_from_utf16(&range_utf16);
        Some(Bounds::from_corners(
            point(bounds.left() - self.scroll_x + layout.x_for_index(self.display_offset(range.start)), bounds.top()),
            point(bounds.left() - self.scroll_x + layout.x_for_index(self.display_offset(range.end)), bounds.bottom()),
        ))
    }

    fn character_index_for_point(&mut self, position: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        if self.content.is_empty() { return Some(0); }
        let bounds = self.last_bounds?;
        if let Some(rows) = &self.multiline {
            return rows.offset_at(&self.content, bounds, position).map(|index| self.utf8_to_utf16(index));
        }
        let layout = self.last_layout.as_ref().filter(|layout| self.layout_matches(layout))?;
        let index = layout.index_for_x(position.x - bounds.left() + self.scroll_x)?;
        Some(self.utf8_to_utf16(self.content_offset(index)))
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let animate_theme = Theme::ui_transition_active(cx);
        let theme = Theme::ui(cx);
        let search_bg = self.search_style.map(|style| if style == SearchStyle::Emoji { theme.rail_bg } else { theme.surface });
        let border=if self.invalid {gpui::rgb(0xef4444).into()}else if let Some(bg) = search_bg {bg}else if self.popover_style && self.focus.is_focused(window) {theme.accent}else{theme.border};
        div()
            .relative().children(animate_theme.then(crate::ui::motion::theme_frame))
            .flex_1().min_w_0()
            .key_context("TextField")
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .when(self.multiline.is_none(), |field| field
                .h(px(if self.code_language_style {30.0}else if self.popover_style {34.0}else{26.0}))
                .px(px(if self.search_style.is_some() {0.0}else if self.popover_style || self.code_language_style {10.0}else{8.0}))
                .rounded(px(if self.popover_style {4.0}else{6.0}))
                .bg(search_bg.unwrap_or(if self.popover_style && !self.settings_style {theme.app_bg}else{theme.surface}))
                .border_1()
                .border_color(border)
                .when(self.code_language_style, |field| field.border_0().rounded_none().bg(theme.surface)))
            .flex()
            .items_center()
            .overflow_hidden()
            .on_action(cx.listener(Self::on_backspace))
            .on_action(cx.listener(Self::on_delete))
            .on_action(cx.listener(|field, _: &FieldExtendLeft, _, cx| field.extend_to(field.previous_boundary(field.cursor()), cx)))
            .on_action(cx.listener(|field, _: &FieldExtendRight, _, cx| field.extend_to(field.next_boundary(field.cursor()), cx)))
            .on_action(cx.listener(Self::on_left))
            .on_action(cx.listener(Self::on_right))
            .on_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(Self::on_home))
            .on_action(cx.listener(Self::on_end))
            .on_action(cx.listener(Self::on_paste))
            .on_action(cx.listener(Self::on_copy))
            .on_action(cx.listener(Self::on_cut))
            .on_action(cx.listener(|field, _: &FieldSubmit, _, cx| field.submit(false, cx)))
            .on_action(cx.listener(|field, _: &FieldSubmitBack, _, cx| field.submit(true, cx)))
            .on_action(cx.listener(Self::on_cancel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(|field, event: &gpui::MouseMoveEvent, _, cx| {
                if field.dragging && event.pressed_button == Some(MouseButton::Left) {
                    field.extend_to(field.mouse_offset(event.position), cx);
                } else { field.dragging = false; }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|field, _, _, _| field.dragging = false))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|field, _, _, _| field.dragging = false))
            .when(self.multiline.is_some(), |el| el
                .on_scroll(cx.listener(Self::scroll_rows))
                .on_key_down(cx.listener(Self::vertical)))
            .child(FieldElement { field: cx.entity() })
    }
}

fn paste_text(text: &str, multiline: bool) -> String {
    if multiline { text.replace("\r\n", "\n").replace('\r', "\n") }
    else { text.replace("\r\n", " ").replace(['\r', '\n'], " ") }
}

struct FieldElement {
    field: Entity<TextField>,
}

impl IntoElement for FieldElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

struct FieldPrepaint {
    line: ShapedLine,
    scroll_x: Pixels,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
}

impl Element for FieldElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<FieldPrepaint>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&gpui::InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        if self.field.read(cx).multiline.is_some() {
            return (multiline::request_layout(self.field.clone(), style, window), ());
        }
        style.size.height = px(20.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&gpui::InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) -> Self::PrepaintState {
        let field = self.field.read(cx);
        if field.multiline.is_some() { return None; }
        let theme = Theme::ui(cx);
        let (text, color): (SharedString, Hsla) = if field.content.is_empty() {
            (field.placeholder.clone(), theme.muted)
        } else {
            let text = if field.password { "•".repeat(field.content.chars().count()) } else { field.content.clone() };
            (text.into(), theme.fg)
        };
        let font = if field.settings_mono {font_for(Family::Mono, false, false)}
            else if field.settings_style {gpui::font(window.text_style().font_family.clone())}
            else if field.popover_style {gpui::font(crate::theme::ui_font_family())}else{font_for(Family::Text, false, false)};
        let base = TextRun { len: text.len(), font, color, background_color: None, underline: None, strikethrough: None };
        let runs = match field.marked.as_ref().filter(|_| !field.content.is_empty()).map(|r| field.display_offset(r.start)..field.display_offset(r.end)) {
            Some(marked) => vec![
                TextRun { len: marked.start, ..base.clone() },
                TextRun { len: marked.end - marked.start, underline: Some(UnderlineStyle { color: Some(color), thickness: px(1.0), wavy: false }), ..base.clone() },
                TextRun { len: text.len() - marked.end, ..base },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect(),
            None => vec![base],
        };
        let font_size = if field.search_style == Some(SearchStyle::QuickOpen) { 15. }
            else if field.code_language_style { 12. } else if field.popover_style { 14. } else { 13. };
        let line = window.text_system().shape_line(text, px(font_size), &runs, None);
        let caret_x = line.x_for_index(field.display_offset(field.cursor()));
        let width = (bounds.size.width - px(2.)).max(px(0.));
        let scroll_x = if field.content.is_empty() { px(0.) } else {
            field.scroll_x.min(caret_x).max(caret_x - width).clamp(px(0.), (line.width - width).max(px(0.)))
        };
        let origin_x = bounds.left() - scroll_x;
        let selected = field.display_offset(field.selected.start)..field.display_offset(field.selected.end);
        let (selection, cursor) = if selected.is_empty() || field.content.is_empty() {
            let x = if field.content.is_empty() { px(0.0) } else { line.x_for_index(field.display_offset(field.cursor())) };
            (None, Some(fill(Bounds::new(point(origin_x + x, bounds.top() + px(2.0)), size(px(1.5), bounds.size.height - px(4.0))), theme.caret)))
        } else {
            (
                Some(fill(
                    Bounds::from_corners(point(origin_x + line.x_for_index(selected.start), bounds.top()), point(origin_x + line.x_for_index(selected.end), bounds.bottom())),
                    theme.selection,
                )),
                None,
            )
        };
        Some(FieldPrepaint { line, scroll_x, cursor, selection })
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&gpui::InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), prepaint: &mut Self::PrepaintState, window: &mut Window, cx: &mut App) {
        let focus = self.field.read(cx).focus.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.field.clone()), cx);
        let Some(prepaint) = prepaint.take() else {
            return multiline::paint(&self.field, bounds, window, cx);
        };
        if let Some(selection) = prepaint.selection {
            window.paint_quad(selection);
        }
        let line = prepaint.line;
        let _ = line.paint(bounds.origin - point(prepaint.scroll_x, px(0.)), px(20.0), gpui::TextAlign::Left, None, window, cx);
        if focus.is_focused(window) {
            if let Some(cursor) = prepaint.cursor {
                window.paint_quad(cursor);
            }
        }
        self.field.update(cx, |field, _| {
            field.scroll_x = prepaint.scroll_x;
            field.last_layout = Some(line);
            field.last_bounds = Some(bounds);
        });
    }
}

pub fn bind_keys(cx: &mut App) {
    use gpui::KeyBinding;
    let context = Some("TextField");
    cx.bind_keys([
        KeyBinding::new("backspace", FieldBackspace, context),
        KeyBinding::new("delete", FieldDelete, context),
        KeyBinding::new("left", FieldLeft, context),
        KeyBinding::new("shift-left", FieldExtendLeft, context),
        KeyBinding::new("shift-right", FieldExtendRight, context),
        KeyBinding::new("right", FieldRight, context),
        crate::ui::key_binding("secondary-a", FieldSelectAll, context, cx),
        KeyBinding::new("home", FieldHome, context),
        KeyBinding::new("end", FieldEnd, context),
        crate::ui::key_binding("secondary-left", FieldHome, context, cx),
        crate::ui::key_binding("secondary-right", FieldEnd, context, cx),
        crate::ui::key_binding("secondary-v", FieldPaste, context, cx),
        crate::ui::key_binding("secondary-c", FieldCopy, context, cx),
        crate::ui::key_binding("secondary-x", FieldCut, context, cx),
        KeyBinding::new("enter", FieldSubmit, context),
        KeyBinding::new("shift-enter", FieldSubmitBack, context),
        KeyBinding::new("escape", FieldCancel, context),
    ]);
}
