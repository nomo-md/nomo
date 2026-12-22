//! 左侧短竖线的单击、从行首拖字和纵向选行共用正文的窗口级拖选。
use super::*;

#[cfg(windows)]
pub(crate) const GUTTER_CURSOR: CursorStyle = gpui_platform_windows::LINE_SELECTION_CURSOR;
#[cfg(not(windows))]
pub(crate) const GUTTER_CURSOR: CursorStyle = CursorStyle::Arrow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gesture {
    Pending,
    Text,
    Lines,
}

pub(super) struct GutterDrag {
    origin: Point<Pixels>,
    projection_generation: u64,
    paragraph: Range<usize>,
    line: Range<usize>,
    gesture: Gesture,
}

impl GutterDrag {
    fn update(&mut self, position: Point<Pixels>, left: Pixels) -> Gesture {
        if self.gesture == Gesture::Pending {
            let dx = position.x - self.origin.x;
            let dy = (position.y - self.origin.y).abs();
            // 允许单击时轻微晃动。横移要到达正文才开始取字，纵移越过阈值就锁定选行。
            if dx >= px(4.0) && dx > dy && position.x >= left {
                self.gesture = Gesture::Text;
            } else if dy >= px(4.0) && dy >= dx {
                self.gesture = Gesture::Lines;
            }
        }
        self.gesture
    }

    fn lines_to(line: &Range<u64>, target: Range<u64>) -> (u64, u64) {
        if target.start < line.start {
            (line.end, target.start)
        } else {
            (line.start, target.end)
        }
    }
}

impl NomoMark {
    pub(super) fn selection_drag_cursor(&self) -> CursorStyle {
        if self.transferring() { return CursorStyle::ClosedHand; }
        match &self.gutter_drag {
            Some(drag) if drag.gesture != Gesture::Text => GUTTER_CURSOR,
            _ => CursorStyle::IBeam,
        }
    }

    // 两端复用正文的视觉行命中，折行边界不必经由有歧义的源码光标反查。
    pub(super) fn gutter_line(&self, y: Pixels) -> Option<Range<usize>> {
        let bounds = self.content_bounds()?;
        let start = self.hit(point(bounds.left() - px(1.0), y))?;
        let end = self.hit(point(bounds.right(), y))?;
        Some(start..end)
    }

    pub(crate) fn start_gutter_selection(
        &mut self, position: Point<Pixels>, paragraph: Range<usize>, window: &mut Window, cx: &mut Context<Self>,
    ) {
        let Some(line) = self.gutter_line(position.y) else { return; };
        window.focus(&self.focus, cx);
        window.prevent_default();
        self.begin_selection_drag(position, None);
        self.gutter_drag = Some(GutterDrag {
            origin: position,
            projection_generation: self.host.parsed.identity.projection_generation,
            paragraph, line, gesture: Gesture::Pending,
        });
        self.preferred_x = None;
        cx.notify();
    }

    pub(super) fn extend_gutter_selection(&mut self, position: Point<Pixels>, hit: &selection_drag::DragHit, cx: &mut Context<Self>) {
        let Some(left) = self.content_bounds().map(|bounds| bounds.left()) else { return; };
        let Some(drag) = self.gutter_drag.as_mut() else { return; };
        if drag.projection_generation != self.host.parsed.identity.projection_generation {
            self.end_drag();
            return;
        }
        let gesture = drag.update(position, left);
        let base = self.host.parsed.identity.from_byte;
        let start = base + drag.line.start as u64;
        let (anchor_byte, head_byte) = match gesture {
            Gesture::Pending => return,
            Gesture::Text => (start, hit.byte),
            Gesture::Lines => {
                let Some(target) = hit.line.clone() else { return; };
                GutterDrag::lines_to(&(start..base + drag.line.end as u64), target)
            }
        };
        let selection = DocumentSelection { anchor_byte, head_byte };
        if self.host.selection != selection || self.cell_selection.is_some() {
            self.select_with_reveal(selection, false, None, cx);
        }
    }

    pub(super) fn finish_gutter_click(&mut self, cx: &mut Context<Self>) {
        // 松手前不选整段，避免用户向右拖动时先闪过一次整段高亮。
        let Some(drag) = self.gutter_drag.take() else { return; };
        let parsed = &self.host.parsed;
        // 按住时键盘输入可能改写正文，不能使用旧段落的字节范围。
        if drag.gesture != Gesture::Pending || drag.projection_generation != parsed.identity.projection_generation {
            return;
        }
        let Some(range) = click_range(parsed, drag.paragraph, self.effective_mode()) else { return; };
        let base = parsed.identity.from_byte;
        self.select_with_reveal(
            DocumentSelection { anchor_byte: base + range.start as u64, head_byte: base + range.end as u64 }, false, None, cx,
        );
    }
}

fn click_range(parsed: &crate::nomo_mark::parse::ParsedWindow, target: Range<usize>, mode: ViewMode) -> Option<Range<usize>> {
    // 源码行的映射已经剔除了行尾，保留 Markdown 标记。点击空行时只放置光标。
    if mode == ViewMode::Source { return Some(target); }
    let range = crate::nomo_mark::editing_rules::text_block_selection(parsed, &target);
    let end = range.start + parsed.source[range.clone()].trim_end_matches(['\r', '\n']).len();
    (end > range.start).then_some(range.start..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_numbers_select_source_markers_but_keep_readable_selection() {
        let parsed = crate::nomo_mark::parse::fixture("# 海边\r\n\r\n- 码头");
        let line = 0.."# 海边".len();
        assert_eq!(click_range(&parsed, line.clone(), ViewMode::Source), Some(line.clone()));
        assert_eq!(click_range(&parsed, line.clone(), ViewMode::Semantic), Some(2..line.end));
        let blank = line.end + 2;
        assert_eq!(click_range(&parsed, blank..blank, ViewMode::Source), Some(blank..blank));
        let start = parsed.source.find("码头").unwrap();
        let end = parsed.source.len();
        assert_eq!(click_range(&parsed, start..end, ViewMode::Semantic), Some(start..end));
    }

    fn pressed() -> GutterDrag {
        GutterDrag {
            origin: point(px(88.0), px(50.0)),
            projection_generation: 0,
            line: 16..32,
            paragraph: 0..48,
            gesture: Gesture::Pending,
        }
    }

    #[test]
    fn jitter_and_horizontal_motion_inside_margin_preserve_click() {
        let mut drag = pressed();
        for (x, y) in [(90., 53.), (97., 50.), (86., 48.)] {
            assert_eq!(drag.update(point(px(x), px(y)), px(100.)), Gesture::Pending);
        }
    }

    #[test]
    fn first_direction_locks_even_when_crossing_the_margin_again() {
        let mut text = pressed();
        assert_eq!(text.update(point(px(112.), px(56.)), px(100.)), Gesture::Text);
        assert_eq!(text.update(point(px(42.), px(100.)), px(100.)), Gesture::Text);
        let mut lines = pressed();
        assert_eq!(lines.update(point(px(90.), px(44.)), px(100.)), Gesture::Lines);
        assert_eq!(lines.update(point(px(163.), px(51.)), px(100.)), Gesture::Lines);
    }

    #[test]
    fn reversing_across_wrapped_start_keeps_the_whole_starting_row() {
        let line = pressed().line;
        let line = line.start as u64..line.end as u64;
        assert_eq!(GutterDrag::lines_to(&line, 32..48), (16, 48));
        assert_eq!(GutterDrag::lines_to(&line, 16..32), (16, 32));
        assert_eq!(GutterDrag::lines_to(&line, 0..16), (32, 0));
        assert_eq!(GutterDrag::lines_to(&line, 50..60), (16, 60));
    }
}
