//! 搜索、重命名、设置和批注共用的纯文本控件。坐标仅在系统输入法边界转为 UTF-16。
use super::caret::{self, CaretBlink};
use super::dialogs::compact::scaled;
use crate::{
    text_boundary as boundary,
    theme::{Family, Theme},
};
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, IntoElement, LayoutId, MouseButton,
    MouseDownEvent, Pixels, Point, Render, SharedString, Style, UTF16Selection, Window, actions, div, fill, point,
    prelude::*, px, relative, size,
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

mod gestures;
mod multiline;
mod singleline;
#[cfg(test)]
mod tests;
use gestures::FieldDrag;

struct Preedit {
    replaced: String,
    selection: Range<usize>,
    reversed: bool,
}

actions!(
    text_field,
    [
        FieldBackspace,
        FieldDelete,
        FieldLeft,
        FieldRight,
        FieldExtendLeft,
        FieldExtendRight,
        FieldSelectAll,
        FieldHome,
        FieldEnd,
        FieldPaste,
        FieldCopy,
        FieldCut,
        FieldSubmit,
        FieldSubmitBack,
        FieldCancel,
        WordLeft,
        WordRight,
        ExtendWordLeft,
        ExtendWordRight,
        EraseWordLeft,
        EraseWordRight,
        ExtendHome,
        ExtendEnd,
        DocHome,
        DocEnd,
        ExtendDocHome,
        ExtendDocEnd
    ]
);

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
    original: Option<Preedit>,
    drag: Option<FieldDrag>,
    blink: CaretBlink,
    upstream: bool,
    preferred_x: Option<f32>,
    scroll_x: Pixels,
    last_layout: Option<singleline::Line>,
    last_bounds: Option<Bounds<Pixels>>,
    multiline: Option<Box<multiline::Rows>>,
    popover_style: bool,
    settings_style: bool,
    dialog_style: bool,
    settings_mono: bool,
    search_style: Option<SearchStyle>,
    code_language_style: bool,
    invalid: bool,
    pub(crate) password: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum SearchStyle { Emoji, QuickOpen, Settings }

impl EventEmitter<FieldEvent> for TextField {}

impl Focusable for TextField {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TextField {
    pub fn is_composing(&self) -> bool {
        self.marked.is_some()
    }
    pub fn new(placeholder: &str, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            content: String::new(),
            placeholder: placeholder.to_string().into(),
            selected: 0..0,
            reversed: false,
            marked: None,
            original: None,
            drag: None,
            blink: Default::default(),
            upstream: false,
            preferred_x: None,
            scroll_x: px(0.),
            last_layout: None,
            last_bounds: None,
            multiline: None,
            popover_style: false,
            settings_style: false,
            dialog_style: false,
            settings_mono: false,
            search_style: None,
            code_language_style: false,
            invalid: false,
            password: false,
        }
    }

    pub fn set_placeholder(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.placeholder.as_ref() != text {
            self.placeholder = text.to_string().into();
            cx.notify();
        }
    }
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.reversed = false;
        self.activity();
        self.original = None;
        self.drag = None;
        self.content = text.to_string();
        let end = self.content.len();
        self.selected = if self.multiline.is_some() { end..end } else { 0..end };
        self.marked = None;
        cx.emit(FieldEvent::Changed);
        cx.notify();
    }
    pub fn select_all_text(&mut self, cx: &mut Context<Self>) {
        self.activity();
        self.selected = 0..self.content.len();
        self.reversed = false;
        cx.notify();
    }
    pub fn select_file_stem(&mut self, cx: &mut Context<Self>) {
        self.activity();
        let end = self.content.rfind('.').filter(|index| *index > 0).unwrap_or(self.content.len());
        self.selected = 0..end;
        self.reversed = false;
        cx.notify();
    }
    pub fn set_tab_stop(&mut self) {
        self.focus = self.focus.clone().tab_index(0).tab_stop(true);
    }
    pub fn set_popover_style(&mut self, cx: &mut Context<Self>) {
        self.popover_style = true;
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
    pub(super) fn set_dialog_style(&mut self) {
        self.set_settings_style();
        self.dialog_style = true;
    }
    fn single_line_height(&self) -> f32 {
        if self.dialog_style { scaled(20.) } else { 20. }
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
    pub fn set_settings_search_style(&mut self) {
        self.set_settings_style();
        self.search_style = Some(SearchStyle::Settings);
    }
    pub fn set_invalid(&mut self, invalid: bool, cx: &mut Context<Self>) {
        self.invalid = invalid;
        cx.notify();
    }

    fn activity(&mut self) {
        self.blink.reset();
        self.upstream = false;
        self.preferred_x = None;
    }

    fn display_offset(&self, byte: usize) -> usize {
        if self.password { mask_offset(&self.content, byte) } else { byte }
    }

    fn content_offset(&self, display_byte: usize) -> usize {
        if self.password {
            unmask_offset(&self.content, display_byte)
        } else {
            boundary::floor(&self.content, display_byte)
        }
    }

    fn paint_caret(&self, caret: crate::layout::Caret, theme: &Theme, window: &mut Window, cx: &App) {
        let visible = self.selected.is_empty()
            && self.focus.is_focused(window)
            && !window.content_mask().bounds.intersect(&caret.line).is_empty();
        if self.blink.visible(visible, self.drag.is_some() || self.is_composing(), window, cx) {
            window.paint_quad(fill(caret::snapped(caret, window), theme.caret));
        }
    }

    fn cursor(&self) -> usize {
        if self.reversed { self.selected.start } else { self.selected.end }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        self.activity();
        let offset = boundary::floor(&self.content, offset);
        self.selected = offset..offset;
        self.reversed = false;
        cx.notify();
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        boundary::previous(&self.content, offset)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        boundary::next(&self.content, offset)
    }

    fn replace(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        self.activity();
        self.drag = None;
        self.marked = None;
        self.original = None;
        self.content.replace_range(range.clone(), text);
        let end = boundary::ceil(&self.content, range.start + text.len());
        self.selected = end..end;
        self.reversed = false;
        cx.emit(FieldEvent::Changed);
        cx.notify();
    }

    fn on_backspace(&mut self, _: &FieldBackspace, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        if self.selected.is_empty() {
            self.selected.start = self.previous_boundary(self.cursor());
        }
        let range = self.selected.clone();
        self.replace(range, "", cx);
    }

    fn on_delete(&mut self, _: &FieldDelete, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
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
        if !self.is_composing() {
            self.select_all_text(cx);
        }
    }

    fn go(&mut self, target: usize, extend: bool, cx: &mut Context<Self>) {
        if extend {
            self.extend_to(target, cx);
        } else {
            self.move_to(target, cx);
        }
    }

    fn edge(&mut self, end: bool, extend: bool, document: bool, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        let target = if !document
            && let Some(rows) = &self.multiline
            && let Some(layout) = rows.current(&self.content)
        {
            let line = &layout.lines[layout.caret_row(self.cursor(), self.upstream)];
            if end { line.end } else { line.start }
        } else if end {
            self.content.len()
        } else {
            0
        };
        self.go(target, extend, cx);
        self.upstream = end && !document;
    }

    fn word(&mut self, forward: bool, extend: bool, delete: bool, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        let cursor = self.cursor();
        let target = if self.password {
            if forward { self.content.len() } else { 0 }
        } else if !delete && !extend && !self.selected.is_empty() {
            if forward { self.selected.end } else { self.selected.start }
        } else {
            boundary::word_edge(&self.content, cursor, forward)
        };
        if delete {
            let range =
                if self.selected.is_empty() { cursor.min(target)..cursor.max(target) } else { self.selected.clone() };
            if !range.is_empty() {
                self.replace(range, "", cx);
            }
        } else {
            self.go(target, extend, cx);
        }
    }

    fn on_paste(&mut self, _: &FieldPaste, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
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
        if self.password || self.is_composing() || self.selected.is_empty() {
            return;
        }
        let expected = self.content[self.selected.clone()].to_string();
        self.on_copy(&FieldCopy, window, cx);
        if cx.read_from_clipboard().and_then(|item| item.text()) != Some(expected) {
            return;
        }
        let range = self.selected.clone();
        self.replace(range, "", cx);
    }

    fn submit(&mut self, backwards: bool, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        if self.multiline.is_some() {
            self.replace(self.selected.clone(), "\n", cx);
        } else {
            cx.emit(FieldEvent::Submit { backwards });
        }
    }

    fn on_cancel(&mut self, _: &FieldCancel, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        if self.drag.take().is_some() {
            self.blink.reset();
            cx.notify();
            return;
        }
        cx.emit(FieldEvent::Cancel);
    }

    fn extend_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        self.activity();
        let offset = boundary::floor(&self.content, offset);
        let anchor = if self.reversed { self.selected.end } else { self.selected.start };
        self.reversed = offset < anchor;
        self.selected = anchor.min(offset)..anchor.max(offset);
        cx.notify();
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        from_utf16(&self.content, range)
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        boundary::utf8_to_utf16(&self.content, range.start)..boundary::utf8_to_utf16(&self.content, range.end)
    }

    fn cancel_preedit(&mut self, cx: &mut Context<Self>) -> bool {
        let (Some(range), Some(before)) = (self.marked.take(), self.original.take()) else {
            return false;
        };
        self.content.replace_range(range, &before.replaced);
        self.selected = before.selection;
        self.reversed = before.reversed;
        self.activity();
        cx.notify();
        true
    }

    fn mark(
        &mut self,
        requested: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        if text.is_empty() {
            self.cancel_preedit(cx);
            return;
        }
        let range = requested.or_else(|| self.marked.clone()).unwrap_or_else(|| self.selected.clone());
        if self.marked.as_ref() != Some(&range) {
            // 取消时只还原组字替换的部分，保留选区方向。不在组字过程中发出 Changed。
            self.original = Some(Preedit {
                replaced: self.content[range.clone()].to_owned(),
                selection: self.selected.clone(),
                reversed: self.reversed,
            });
        }
        self.activity();
        self.drag = None;
        self.content.replace_range(range.clone(), text);
        self.marked = Some(range.start..range.start + text.len());
        let selected = selected.map_or(text.len()..text.len(), |r| from_utf16(text, &r));
        self.selected = range.start + selected.start..range.start + selected.end;
        self.reversed = false;
        cx.notify();
    }
}

fn mask_offset(content: &str, byte: usize) -> usize {
    content[..boundary::floor(content, byte)].graphemes(true).count() * '•'.len_utf8()
}
fn unmask_offset(content: &str, byte: usize) -> usize {
    content.grapheme_indices(true).nth(byte / '•'.len_utf8()).map_or(content.len(), |(i, _)| i)
}

fn from_utf16(text: &str, range: &Range<usize>) -> Range<usize> {
    let left = boundary::utf16_to_utf8(text, range.start.min(range.end));
    let right = boundary::utf16_to_utf8(text, range.start.max(range.end));
    let start = boundary::floor(text, left);
    if range.start == range.end {
        return start..start;
    }
    let end = if right < text.len() && boundary::utf8_to_utf16(text, right) < range.start.max(range.end) {
        boundary::next(text, right)
    } else {
        boundary::ceil(text, right)
    };
    start..end
}

impl EntityInputHandler for TextField {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual.replace(self.range_to_utf16(&range));
        Some(if self.password {
            "*".repeat(self.content[range].encode_utf16().count())
        } else {
            self.content[range].to_string()
        })
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.range_to_utf16(&self.selected), reversed: self.reversed })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.take().is_some() {
            self.original = None;
            self.activity();
            self.selected =
                boundary::floor(&self.content, self.selected.start)..boundary::ceil(&self.content, self.selected.end);
            cx.emit(FieldEvent::Changed);
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if text.is_empty() && self.is_composing() && range_utf16.is_none() && self.cancel_preedit(cx) {
            return;
        }
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selected.clone());
        self.replace(range, text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        selected_utf16: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mark(range_utf16.as_ref().map(|r| self.range_from_utf16(r)), text, selected_utf16, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let bounds = self.last_bounds.unwrap_or(bounds);
        if let Some(rows) = &self.multiline {
            return Some(rows.ime_bounds(self, self.range_from_utf16(&range_utf16), bounds, window));
        }
        if self.content.is_empty() {
            return Some(Bounds::new(bounds.origin, size(px(0.), bounds.size.height)));
        }
        Some(singleline::ime_bounds(self, self.range_from_utf16(&range_utf16), bounds, window))
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        if self.content.is_empty() {
            return Some(0);
        }
        let (offset, _) = self.mouse_offset(position)?;
        Some(boundary::utf8_to_utf16(&self.content, offset))
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let animate_theme = Theme::ui_transition_active(cx);
        let theme = Theme::ui(cx);
        let search_bg = self.search_style.map(|style| match style {
            SearchStyle::Emoji => theme.rail_bg,
            SearchStyle::QuickOpen => theme.surface,
            SearchStyle::Settings => gpui::transparent_black(),
        });
        let focused = self.focus.is_focused(window);
        let settings_input = self.settings_style && self.search_style.is_none() && !self.dialog_style;
        let border = if self.invalid {
            theme.danger
        } else if let Some(bg) = search_bg {
            bg
        } else if self.popover_style && focused {
            theme.accent
        } else {
            theme.border
        };
        let focus_halo = if self.invalid && settings_input {
            Some(theme.danger.opacity(0.18))
        } else if settings_input && focused {
            Some(theme.accent.opacity(0.18))
        } else {
            None
        };
        div()
            .relative()
            .children(animate_theme.then(crate::ui::motion::theme_frame))
            .flex_1()
            .min_w_0()
            .key_context("TextField")
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .when(self.multiline.is_none(), |field| {
                field
                    .h(px(if self.code_language_style {
                        30.0
                    } else if self.search_style == Some(SearchStyle::Settings) {
                        28.0
                    } else if self.dialog_style {
                        scaled(34.)
                    } else if settings_input {
                        32.0
                    } else if self.popover_style {
                        34.0
                    } else {
                        26.0
                    }))
                    .px(px(if self.search_style.is_some() {
                        0.0
                    } else if self.dialog_style {
                        scaled(10.)
                    } else if self.popover_style || self.code_language_style {
                        10.0
                    } else {
                        8.0
                    }))
                    .rounded(px(if settings_input {
                        6.0
                    } else if self.popover_style {
                        4.0
                    } else {
                        6.0
                    }))
                    .bg(if let Some(bg) = search_bg {
                        bg
                    } else if settings_input {
                        if focused {
                            theme.surface
                        } else {
                            crate::ui::motion::color(theme.app_bg, theme.surface, 0.72)
                        }
                    } else if self.popover_style && !self.settings_style {
                        theme.app_bg
                    } else {
                        theme.surface
                    })
                    .when(self.search_style != Some(SearchStyle::Settings), |field| {
                        field.border_1().border_color(border)
                    })
                    .when_some(focus_halo, |field, halo| {
                        field.shadow(vec![gpui::BoxShadow {
                            inset: false,
                            color: halo,
                            offset: point(px(0.0), px(0.0)),
                            blur_radius: px(0.0),
                            spread_radius: px(2.0),
                        }])
                    })
                    .when(self.code_language_style, |field| field.border_0().rounded_none().bg(theme.surface))
            })
            .flex()
            .items_center()
            .overflow_hidden()
            .on_action(cx.listener(Self::on_backspace))
            .on_action(cx.listener(Self::on_delete))
            .on_action(cx.listener(|field, _: &FieldExtendLeft, _, cx| {
                field.extend_to(field.previous_boundary(field.cursor()), cx)
            }))
            .on_action(cx.listener(|field, _: &FieldExtendRight, _, cx| {
                field.extend_to(field.next_boundary(field.cursor()), cx)
            }))
            .on_action(cx.listener(Self::on_left))
            .on_action(cx.listener(Self::on_right))
            .on_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(|f, _: &FieldHome, _, cx| f.edge(false, false, false, cx)))
            .on_action(cx.listener(|f, _: &FieldEnd, _, cx| f.edge(true, false, false, cx)))
            .on_action(cx.listener(|f, _: &ExtendHome, _, cx| f.edge(false, true, false, cx)))
            .on_action(cx.listener(|f, _: &ExtendEnd, _, cx| f.edge(true, true, false, cx)))
            .on_action(cx.listener(|f, _: &DocHome, _, cx| f.edge(false, false, true, cx)))
            .on_action(cx.listener(|f, _: &DocEnd, _, cx| f.edge(true, false, true, cx)))
            .on_action(cx.listener(|f, _: &ExtendDocHome, _, cx| f.edge(false, true, true, cx)))
            .on_action(cx.listener(|f, _: &ExtendDocEnd, _, cx| f.edge(true, true, true, cx)))
            .on_action(cx.listener(|f, _: &WordLeft, _, cx| f.word(false, false, false, cx)))
            .on_action(cx.listener(|f, _: &WordRight, _, cx| f.word(true, false, false, cx)))
            .on_action(cx.listener(|f, _: &ExtendWordLeft, _, cx| f.word(false, true, false, cx)))
            .on_action(cx.listener(|f, _: &ExtendWordRight, _, cx| f.word(true, true, false, cx)))
            .on_action(cx.listener(|f, _: &EraseWordLeft, _, cx| f.word(false, false, true, cx)))
            .on_action(cx.listener(|f, _: &EraseWordRight, _, cx| f.word(true, false, true, cx)))
            .on_action(cx.listener(Self::on_paste))
            .on_action(cx.listener(Self::on_copy))
            .on_action(cx.listener(Self::on_cut))
            .on_action(cx.listener(|field, _: &FieldSubmit, _, cx| field.submit(false, cx)))
            .on_action(cx.listener(|field, _: &FieldSubmitBack, _, cx| field.submit(true, cx)))
            .on_action(cx.listener(Self::on_cancel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .when(self.multiline.is_some(), |el| {
                el.on_scroll(cx.listener(Self::scroll_rows)).on_key_down(cx.listener(Self::vertical))
            })
            .child(FieldElement { field: cx.entity() })
    }
}

fn paste_text(text: &str, multiline: bool) -> String {
    if multiline {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.replace("\r\n", " ").replace(['\r', '\n'], " ")
    }
}

struct FieldElement {
    field: Entity<TextField>,
}

impl Element for FieldElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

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
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        if self.field.read(cx).multiline.is_some() {
            return (multiline::request_layout(self.field.clone(), style, window), ());
        }
        style.size.height = px(self.field.read(cx).single_line_height()).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.field.read(cx).focus.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.field.clone()), cx);
        gestures::capture(&self.field, window, cx);
        if self.field.read(cx).multiline.is_some() {
            multiline::paint(&self.field, bounds, window, cx);
        } else {
            singleline::paint(&self.field, bounds, window, cx);
        }
    }
}

pub fn bind_keys(cx: &mut App) {
    use gpui::KeyBinding;
    let context = Some("TextField");
    cx.bind_keys([
        KeyBinding::new("backspace", FieldBackspace, context),
        KeyBinding::new("shift-backspace", FieldBackspace, context),
        KeyBinding::new("delete", FieldDelete, context),
        KeyBinding::new("left", FieldLeft, context),
        KeyBinding::new("shift-left", FieldExtendLeft, context),
        KeyBinding::new("shift-right", FieldExtendRight, context),
        KeyBinding::new("right", FieldRight, context),
        crate::ui::key_binding("secondary-a", FieldSelectAll, context, cx),
        KeyBinding::new("home", FieldHome, context),
        KeyBinding::new("end", FieldEnd, context),
        KeyBinding::new("shift-home", ExtendHome, context),
        KeyBinding::new("shift-end", ExtendEnd, context),
        crate::ui::key_binding("secondary-v", FieldPaste, context, cx),
        crate::ui::key_binding("secondary-c", FieldCopy, context, cx),
        crate::ui::key_binding("secondary-x", FieldCut, context, cx),
        KeyBinding::new("enter", FieldSubmit, context),
        KeyBinding::new("shift-enter", FieldSubmitBack, context),
        KeyBinding::new("escape", FieldCancel, context),
    ]);
    if cfg!(target_os = "macos") {
        cx.bind_keys([
            KeyBinding::new("alt-left", WordLeft, context),
            KeyBinding::new("alt-right", WordRight, context),
            KeyBinding::new("alt-shift-left", ExtendWordLeft, context),
            KeyBinding::new("alt-shift-right", ExtendWordRight, context),
            KeyBinding::new("alt-backspace", EraseWordLeft, context),
            KeyBinding::new("alt-delete", EraseWordRight, context),
            KeyBinding::new("cmd-left", FieldHome, context),
            KeyBinding::new("cmd-right", FieldEnd, context),
            KeyBinding::new("cmd-shift-left", ExtendHome, context),
            KeyBinding::new("cmd-shift-right", ExtendEnd, context),
            KeyBinding::new("cmd-up", DocHome, context),
            KeyBinding::new("cmd-down", DocEnd, context),
            KeyBinding::new("cmd-shift-up", ExtendDocHome, context),
            KeyBinding::new("cmd-shift-down", ExtendDocEnd, context),
        ]);
    } else {
        cx.bind_keys([
            KeyBinding::new("ctrl-left", WordLeft, context),
            KeyBinding::new("ctrl-right", WordRight, context),
            KeyBinding::new("ctrl-shift-left", ExtendWordLeft, context),
            KeyBinding::new("ctrl-shift-right", ExtendWordRight, context),
            KeyBinding::new("ctrl-backspace", EraseWordLeft, context),
            KeyBinding::new("ctrl-delete", EraseWordRight, context),
            KeyBinding::new("ctrl-home", DocHome, context),
            KeyBinding::new("ctrl-end", DocEnd, context),
            KeyBinding::new("ctrl-shift-home", ExtendDocHome, context),
            KeyBinding::new("ctrl-shift-end", ExtendDocEnd, context),
        ]);
    }
}
