//! 只在多行草稿启用。折行、点击、选区和输入法共用同一份字节坐标布局。
use super::*;
use crate::layout::{ColorRole, InlineStyle, ParaSpec, TextLayout, Wrap, generation, layout_text};
use std::{cell::RefCell, rc::Rc};

const LINE: f32 = 22.0;

struct Measurement {
    width: Pixels,
    generation: u64,
    placeholder: bool,
    marked: Option<Range<usize>>,
    layout: Rc<TextLayout>,
}

pub(super) struct Rows {
    limit: usize,
    pub(super) scroll: f32,
    cursor: usize,
    upstream: bool,
    // 点击、上下键使用上次实际绘制的布局。测量时只保留最后一次宽度的结果。
    layout: Option<Rc<TextLayout>>,
    measured: RefCell<Option<Measurement>>,
}

fn row_height(lines: usize, limit: usize) -> f32 {
    lines.clamp(1, limit.max(1)) as f32 * LINE
}

fn scroll_top(old: f32, content: f32, height: f32, caret: Option<f32>) -> f32 {
    let top = caret.map_or(old, |y| old.min(y).max(y + LINE - height));
    top.clamp(0.0, (content - height).max(0.0))
}

impl Rows {
    fn measure(&self, field: &TextField, width: Pixels, window: &Window) -> Rc<TextLayout> {
        let empty = field.content.is_empty();
        let text = if empty { field.placeholder.as_ref() } else { field.content.as_str() };
        let generation = generation();
        let scale = window.scale_factor();
        let width = px((f32::from(width) * scale).round() / scale);
        if let Some(old) = self.measured.borrow().as_ref()
            && old.width == width
            && old.generation == generation
            && old.placeholder == empty
            && old.marked == field.marked
            && old.layout.text == text
        {
            return old.layout.clone();
        }
        let base = InlineStyle {
            color: if empty { ColorRole::Muted } else { ColorRole::Fg },
            font_family: Some(crate::theme::ui_font_family().into()),
            ..Default::default()
        };
        // 只使用代码区的逐字素折行规则，保留空行及空格，仍按界面字体显示。
        let mut spec = ParaSpec::plain(text.to_owned(), base, Family::Text, 14.0, LINE, Wrap::Code);
        if let Some(range) = &field.marked {
            spec.spans.push((range.clone(), InlineStyle { underline: true, ..spec.base.clone() }));
        }
        let layout = Rc::new(layout_text(&spec, (f32::from(width) - 2.0).max(1.0), window));
        self.measured.replace(Some(Measurement {
            width,
            generation,
            placeholder: empty,
            marked: field.marked.clone(),
            layout: layout.clone(),
        }));
        layout
    }

    fn frame(&self, field: &TextField, bounds: Bounds<Pixels>, window: &Window) -> (Rc<TextLayout>, f32) {
        let layout = self.measure(field, bounds.size.width, window);
        // 滚轮可单独浏览。只在移动光标、修改文本或重新折行后将光标滚回视口。
        let reveal = !field.panning()
            && (self.cursor != field.cursor()
                || self.upstream != field.upstream
                || self.layout.as_ref().is_none_or(|old| !Rc::ptr_eq(old, &layout)));
        let caret = reveal.then(|| layout.caret_row(field.cursor(), field.upstream) as f32 * LINE);
        let scroll = scroll_top(self.scroll, layout.height(), bounds.size.height.into(), caret);
        (layout, scroll)
    }

    pub(super) fn current(&self, content: &str) -> Option<&TextLayout> {
        self.layout.as_deref().filter(|l| l.text == content)
    }

    pub(super) fn ime_bounds(
        &self,
        field: &TextField,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &Window,
    ) -> Bounds<Pixels> {
        // 输入法可能在下一帧绘制前请求新组字位置。
        let (layout, scroll) = self.frame(field, bounds, window);
        let row = layout.caret_row(range.start, field.upstream && range.start == field.cursor());
        let x = layout.x_in_line(&layout.lines[row], range.start);
        let line = &layout.lines[row];
        let right = layout.x_in_line(line, range.end.min(line.end));
        let origin = bounds.origin + point(px(x.min(right)), px(row as f32 * LINE - scroll));
        Bounds::new(origin, size(px((right - x).abs()), px(LINE)))
    }
}

impl TextField {
    /// 批注正文按实际视觉行撑开，达到上限后在卡内滚动。留白由卡片提供。
    pub(crate) fn set_multiline(&mut self, limit: usize) {
        self.multiline = Some(Box::new(Rows {
            limit,
            scroll: 0.0,
            cursor: 0,
            upstream: false,
            layout: None,
            measured: RefCell::new(None),
        }));
    }

    pub(super) fn scroll_rows(&mut self, event: &gpui::ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(rows) = self.multiline.as_mut() else {
            return;
        };
        let Some(layout) = &rows.layout else {
            return;
        };
        let delta = f32::from(event.delta.pixel_delta(px(LINE)).y);
        let scroll = scroll_top(rows.scroll - delta, layout.height(), row_height(layout.lines.len(), rows.limit), None);
        if scroll == rows.scroll {
            return;
        }
        rows.scroll = scroll;
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn vertical(&mut self, event: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let modifiers = &key.modifiers;
        if self.is_composing() || modifiers.control || modifiers.platform || modifiers.alt {
            return;
        }
        let step = match key.key.as_str() {
            "up" => -1,
            "down" => 1,
            _ => return,
        };
        let Some(layout) =
            self.multiline.as_ref().and_then(|rows| rows.layout.as_ref()).filter(|layout| layout.text == self.content)
        else {
            return;
        };
        let row = layout.caret_row(self.cursor(), self.upstream);
        let x = self.preferred_x.unwrap_or_else(|| layout.x_in_line(&layout.lines[row], self.cursor()));
        let target = row.saturating_add_signed(step).min(layout.lines.len() - 1);
        let offset = if target == row {
            if step < 0 { 0 } else { self.content.len() }
        } else {
            layout.offset_at(x, target as f32 * layout.line_height)
        };
        let upstream = layout.line_for_offset(offset) > target;
        self.go(offset, modifiers.shift, cx);
        self.upstream = upstream;
        self.preferred_x = Some(x);
        window.prevent_default();
        cx.stop_propagation();
    }
}

pub(super) fn request_layout(entity: Entity<TextField>, mut style: Style, window: &mut Window) -> LayoutId {
    style.flex_shrink = 0.0;
    window.request_measured_layout(style, move |known, available, window, cx| {
        let width = known.width.or(match available.width {
            gpui::AvailableSpace::Definite(width) => Some(width),
            _ => None,
        });
        // 直接参与本帧布局，宽度未确定时只报最小高度，不在绘制后通知父视图重排。
        let height = known.height.unwrap_or_else(|| {
            let field = entity.read(cx);
            let Some(rows) = &field.multiline else {
                return px(LINE);
            };
            let Some(width) = width.filter(|w| *w > px(0.) && f32::from(*w).is_finite()) else {
                return px(LINE);
            };
            if field.content.is_empty() {
                return px(LINE);
            }
            let layout = rows.measure(field, width, window);
            px(row_height(layout.lines.len(), rows.limit))
        });
        size(width.unwrap_or(px(0.)), height)
    })
}

pub(super) fn paint(entity: &Entity<TextField>, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let field = entity.read(cx);
    let Some(rows) = &field.multiline else {
        return;
    };
    let (layout, scroll) = rows.frame(field, bounds, window);
    let cursor = field.cursor();
    let theme = Theme::ui(cx);
    let origin = bounds.origin - point(px(0.0), px(scroll));
    let bottom = scroll + f32::from(bounds.size.height);
    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
        let visible = (scroll / LINE) as usize..(bottom / LINE).ceil() as usize;
        let color = caret::selection(theme.selection, field.focus.is_focused(window) && window.is_window_active());
        if !field.selected.is_empty() {
            for (row, x0, x1) in layout.range_rects_in(field.selected.clone(), visible) {
                let at = origin + point(px(x0), px(row as f32 * LINE));
                window.paint_quad(fill(Bounds::new(at, size(px(x1 - x0), px(LINE))), color));
            }
        }
        layout.paint(origin, scroll..bottom, &theme, window);
        let row = layout.caret_row(cursor, field.upstream);
        let x = layout.x_in_line(&layout.lines[row], cursor);
        let at = origin + point(px(x), px(row as f32 * LINE + 2.0));
        field.paint_caret(Bounds::new(at, size(px(crate::layout::CARET_WIDTH), px(LINE - 4.))), &theme, window, cx);
    });
    entity.update(cx, |field, _| {
        if let Some(rows) = &mut field.multiline {
            rows.scroll = scroll;
            rows.cursor = cursor;
            rows.upstream = field.upstream;
            rows.layout = Some(layout);
            field.last_bounds = Some(bounds);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_multiline_paste_preserves_empty_lines_and_single_line_keeps_spaces() {
        let sample = "中文\r\n\r\n🙂\r尾\n";
        assert_eq!(paste_text(sample, true), "中文\n\n🙂\n尾\n");
        assert_eq!(paste_text(sample, false), "中文  🙂 尾 ");
    }

    #[test]
    fn review_multiline_height_grows_and_shrinks_by_visual_rows() {
        assert_eq!([0, 1, 2, 5, 11, 3, 1].map(|n| row_height(n, 5)), [22., 22., 44., 110., 110., 66., 22.]);
        assert_eq!(row_height(2, 0), 22.);
    }

    #[test]
    fn review_multiline_scroll_follows_edits_but_allows_reading_earlier_lines() {
        assert_eq!(scroll_top(0.0, 180.0, 60.0, Some(160.0)), 120.0);
        assert_eq!(scroll_top(0.0, 198.0, 66.0, Some(176.0)), 132.0);
        assert_eq!(scroll_top(0.0, 132.0, row_height(6, 5), Some(110.0)), 22.0);
        assert_eq!(scroll_top(22.0, 110.0, row_height(5, 5), Some(88.0)), 0.0);
        assert_eq!(scroll_top(45.0, 180.0, 60.0, None), 45.0);
        assert_eq!(scroll_top(45.0, 180.0, 60.0, Some(20.0)), 20.0);
        assert_eq!(scroll_top(120.0, 40.0, 60.0, Some(20.0)), 0.0);
    }
}
