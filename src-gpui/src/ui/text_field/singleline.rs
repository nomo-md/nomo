//! 单行使用与批注相同的纯文本排版。只保留最近一次布局；密码布局不含原文。
use super::*;
use crate::layout::{ColorRole, InlineStyle, ParaSpec, TextLayout, Wrap, generation, layout_text};
use std::rc::Rc;

#[derive(Clone)]
pub(super) struct Line {
    pub layout: Rc<TextLayout>,
    generation: u64,
    marked: Option<Range<usize>>,
    family: Option<SharedString>,
    mono: bool,
    size: f32,
    placeholder: bool,
    masked: bool,
}

impl Line {
    pub(super) fn matches(&self, field: &TextField) -> bool {
        if self.placeholder != field.content.is_empty() || self.masked != field.password {
            return false;
        }
        if self.placeholder {
            return self.layout.text == field.placeholder.as_ref();
        }
        if self.masked {
            return self.layout.text.len() == field.display_offset(field.content.len());
        }
        self.layout.text == field.content
            || self
                .layout
                .text
                .bytes()
                .eq(field.content.bytes().map(|b| if matches!(b, b'\r' | b'\n') { b' ' } else { b }))
    }

    fn measure(field: &TextField, window: &Window) -> Self {
        let empty = field.content.is_empty();
        let family = if field.settings_mono {
            None
        } else if field.settings_style {
            Some(window.text_style().font_family.clone())
        } else if field.popover_style {
            Some(crate::theme::ui_font_family().into())
        } else {
            None
        };
        let size = if field.search_style == Some(SearchStyle::QuickOpen) {
            15.
        } else if field.code_language_style {
            12.
        } else if field.dialog_style {
            scaled(14.)
        } else if field.settings_style {
            13.
        } else if field.popover_style {
            14.
        } else {
            13.
        };
        let generation = generation();
        if let Some(cache) = &field.last_layout
            && cache.generation == generation
            && cache.size == size
            && cache.family == family
            && cache.mono == field.settings_mono
            && cache.marked == field.marked
            && cache.matches(field)
        {
            return cache.clone();
        }
        let text = if empty {
            field.placeholder.to_string()
        } else if field.password {
            "•".repeat(field.content.graphemes(true).count())
        } else {
            field.content.replace(['\r', '\n'], " ")
        };
        let style = InlineStyle {
            color: if empty { ColorRole::Muted } else { ColorRole::Fg },
            font_family: family.clone(),
            ..Default::default()
        };
        let face = if field.settings_mono { Family::Mono } else { Family::Text };
        let mut spec = ParaSpec::plain(text, style, face, size, field.single_line_height(), Wrap::None);
        if !empty && let Some(r) = &field.marked {
            spec.spans.push((
                field.display_offset(r.start)..field.display_offset(r.end),
                InlineStyle { underline: true, ..spec.base.clone() },
            ));
        }
        let layout = Rc::new(layout_text(&spec, 1_000_000., window));
        Self {
            layout,
            generation,
            marked: field.marked.clone(),
            family,
            mono: field.settings_mono,
            size,
            placeholder: empty,
            masked: field.password,
        }
    }

    fn frame(&self, field: &TextField, bounds: Bounds<Pixels>) -> (Pixels, Pixels) {
        if self.placeholder {
            return (px(0.), px(0.));
        }
        let x = px(self.layout.caret(field.display_offset(field.cursor())).1);
        let width = (bounds.size.width - px(2.)).max(px(0.));
        if field.panning() {
            return (x, field.scroll_x);
        }
        let scroll =
            field.scroll_x.min(x).max(x - width).clamp(px(0.), (px(self.layout.max_hit_width()) - width).max(px(0.)));
        (x, scroll)
    }
}

pub(super) fn ime_bounds(
    field: &TextField,
    range: Range<usize>,
    bounds: Bounds<Pixels>,
    window: &Window,
) -> Bounds<Pixels> {
    let line = Line::measure(field, window);
    let (_, scroll) = line.frame(field, bounds);
    let left = line.layout.caret(field.display_offset(range.start)).1;
    let right = line.layout.caret(field.display_offset(range.end)).1;
    Bounds::new(
        point(bounds.left() - scroll + px(left.min(right)), bounds.top()),
        size(px((right - left).abs()), bounds.size.height),
    )
}

pub(super) fn paint(entity: &Entity<TextField>, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let field = entity.read(cx);
    let line = Line::measure(field, window);
    let theme = Theme::ui(cx);
    let (x, scroll) = line.frame(field, bounds);
    let origin = bounds.origin - point(scroll, px(0.));
    let active = field.focus.is_focused(window) && window.is_window_active();
    let selected = field.display_offset(field.selected.start)..field.display_offset(field.selected.end);
    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
        if !selected.is_empty() {
            for (_, x0, x1) in line.layout.range_rects(selected) {
                let pos = origin + point(px(x0), px(0.));
                window.paint_quad(fill(
                    Bounds::new(pos, size(px(x1 - x0), bounds.size.height)),
                    caret::selection(theme.selection, active),
                ));
            }
        }
        let dy = (bounds.size.height - px(line.layout.line_height)) * 0.5;
        line.layout.paint(origin + point(px(0.), dy), 0.0..line.layout.line_height, &theme, window);
        let cursor = field.display_offset(field.cursor());
        let caret = line.layout.caret_box((origin.x + x).into(), (origin.y + dy).into(), 0, cursor);
        field.paint_caret(caret, &theme, window, cx);
    });
    entity.update(cx, |field, _| {
        field.scroll_x = scroll;
        field.last_layout = Some(line);
        field.last_bounds = Some(bounds);
    });
}
