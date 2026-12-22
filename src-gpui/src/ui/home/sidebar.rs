//! 主页侧栏、卡片和列表共用一条可逆时间线。只计算可见行，不保留前一帧的视图。
use super::{GridLayout, Home, motion::SidebarFrame, views::Sections};
use std::{ops::Range, time::{Duration, Instant}};

const DURATION: Duration = Duration::from_millis(420);

pub(in crate::ui) struct SidebarSlide {
    phase: Duration,
    last: Instant,
    visible: bool,
}

impl SidebarSlide {
    pub(in crate::ui) fn new(visible: bool, now: Instant) -> Self {
        Self { phase: if visible { DURATION } else { Duration::ZERO }, last: now, visible }
    }

    pub(in crate::ui) fn advance(&mut self, visible: bool, full_width: f32, reduced: bool, now: Instant) -> SidebarFrame {
        let elapsed = now.saturating_duration_since(std::mem::replace(&mut self.last, now));
        if reduced {
            self.phase = if visible { DURATION } else { Duration::ZERO };
        } else if visible == self.visible {
            // 切换方向的第一帧保留上次绘制的位置，静止期间的时间不计入动画。
            self.phase = if visible { (self.phase + elapsed).min(DURATION) } else { self.phase.saturating_sub(elapsed) };
        }
        self.visible = visible;
        let t = self.phase.as_secs_f32() / DURATION.as_secs_f32();
        SidebarFrame { full_width, progress: t * t * (3.0 - 2.0 * t), target_visible: visible }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Slide {
    pub progress: f32,
    pub closed_columns: usize,
    pub open_width: f32,
    pub closed_width: f32,
    // 虚拟列表沿用展开时的行号，按视口顶部的条目对齐收起时的行号。
    pub shift: usize,
}

impl Slide {
    pub fn mix(self, closed: f32, open: f32) -> f32 {
        closed + (open - closed) * self.progress
    }
}

impl Home {
    pub(super) fn follow_sidebar(
        &mut self, layout: &mut GridLayout, previous: GridLayout, sections: Sections,
        closed: Option<Sections>, scale: f32,
    ) {
        let handle = self.grid_scroll.clone();
        let scroll = handle.0.borrow();
        let offset = scroll.base_handle.offset();
        let viewport = scroll.last_item_size.map_or(0., |size| f32::from(size.item.height));
        // UniformList 的实测行高会取整，按理论行高累乘会漏判底部。交给控件在本帧
        // 测量后贴底，避免窄窗口换列或列表换行时把最后一条推到视口外。
        let pinned = scroll.last_item_size.is_some_and(|size| {
            at_end(-f32::from(offset.y), f32::from(size.contents.height), viewport)
        });
        if pinned && sections.rows() > 0 && scroll.deferred_scroll_to_item.is_none() && self.dragging.is_none() {
            if let (Some(slide), Some(closed)) = (&mut layout.slide, closed) {
                slide.shift = sections.rows().saturating_sub(closed.rows());
            }
            drop(scroll);
            handle.scroll_to_item_strict(sections.rows() - 1, gpui::ScrollStrategy::Bottom);
            return;
        }
        let old_height = snapped_height(sections.layout_height(previous), scale);
        let row_height = snapped_height(sections.layout_height(*layout), scale);
        let mut top = -f32::from(offset.y) / old_height;
        if let (Some(slide), Some(closed)) = (&mut layout.slide, closed) {
            let was_closed = previous.slide.is_none() && previous.columns == slide.closed_columns;
            let source = if was_closed { closed } else { sections };
            let max_shift = sections.rows().saturating_sub(closed.rows());
            slide.shift = if let Some(old) = previous.slide {
                old.shift.min(max_shift)
            } else {
                let row = (top.round() as usize).min(source.rows().saturating_sub(1));
                let anchor = self.sidebar_anchor(source, row);
                sections.row(anchor).saturating_sub(closed.row(anchor)).min(max_shift)
            };
            if was_closed { top += slide.shift as f32; }
            let visible = viewport / row_height;
            let end = slide.mix((closed.rows() as f32 - visible).max(0.) + slide.shift as f32,
                (sections.rows() as f32 - visible).max(0.));
            top = top.min(end);
        } else if let Some(old) = previous.slide && layout.columns == old.closed_columns {
            top -= old.shift as f32;
        }
        scroll.base_handle.set_offset(gpui::point(offset.x, gpui::px(-top.max(0.0) * row_height)));
    }
}

// 与 GPUI 根布局的物理像素取整一致，避免滚动多行后每一帧的取整偏差累积。
fn snapped_height(height: f32, scale: f32) -> f32 {
    (height * scale - 0.5).ceil() / scale
}

fn at_end(offset: f32, content: f32, viewport: f32) -> bool {
    offset > 0. && (content - viewport - offset).abs() <= 1.0
}

pub(super) struct CardRow {
    open: Range<usize>,
    closed: Range<usize>,
    progress: f32,
    pub heading: f32,
}

impl CardRow {
    pub fn new(row: usize, sections: Sections, transition: Option<(Slide, Sections)>) -> Self {
        let open = sections.index(row)..sections.index(row + 1);
        let heading = f32::from(sections.heading(row));
        let Some((slide, closed)) = transition else {
            return Self { open, closed: 0..0, progress: 1.0, heading };
        };
        let other = row.checked_sub(slide.shift);
        let range = other.map_or(0..0, |r| closed.index(r)..closed.index(r + 1));
        let heading = slide.mix(f32::from(other.is_some_and(|r| closed.heading(r))), heading);
        Self { open, closed: range, progress: slide.progress, heading }
    }

    /// 同行卡片连续滑动。换行卡片在原行边缘淡出、在新行边缘淡入，不穿过其他行。
    pub fn items(&self) -> impl Iterator<Item = (usize, f32, f32)> + '_ {
        let p = self.progress;
        let overlap = self.open.start < self.closed.end && self.closed.start < self.open.end;
        let indices = self.open.clone().chain(self.closed.clone().filter(|i| !self.open.contains(i)));
        indices.filter_map(move |i| {
            let in_open = self.open.contains(&i);
            let in_closed = self.closed.contains(&i);
            let opacity = if in_open && in_closed { 1.0 }
                else { ((if in_open { p } else { 1.0 - p }) * 1.5 - 0.5).clamp(0.0, 1.0) };
            let column = if overlap {
                (i as f32 - self.open.start as f32) + (self.open.start as f32 - self.closed.start as f32) * (1.0 - p)
            } else if in_open {
                (i - self.open.start) as f32
            } else {
                (i - self.closed.start) as f32
            };
            (opacity > 0.0).then_some((i, column, opacity))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reversing_retraces_the_same_frames_and_reduced_motion_stops_immediately() {
        let start = Instant::now();
        let mut slide = SidebarSlide::new(true, start);
        let mut frame = |ms, visible, reduced| slide.advance(visible, 250., reduced, start + Duration::from_millis(ms)).progress;
        assert_eq!(frame(1000, false, false), 1.);
        let first = frame(1105, false, false);
        assert_eq!(first, 0.84375);
        assert_eq!(frame(1210, false, false), 0.5);
        assert_eq!(frame(1220, true, false), 0.5);
        assert_eq!(frame(1325, true, false), first);
        assert_eq!(frame(1430, true, false), 1.);
        assert_eq!(frame(1500, false, true), 0.);
        assert_eq!(frame(1600, true, true), 1.);
    }

    #[test]
    fn list_height_is_snapped_in_device_pixels_before_scaling_scroll_offset() {
        assert_eq!(snapped_height(42.5, 1.), 42.);
        assert_eq!(snapped_height(42.5, 2.), 42.5);
        assert_eq!(snapped_height(42.5, 1.25), 42.4);
    }

    #[test]
    fn last_row_stays_aligned_when_two_columns_become_three() {
        // 三列时每行 296.71 像素，GPUI 实际测得 297。12 行累计相差超过 3 像素。
        assert!(at_end(3026., 12. * 297., 538.));
        assert!(at_end(950., 36. * 42., 562.));
        assert!(!at_end(0., 300., 538.));
        assert!(!at_end(3000., 12. * 297., 538.));
        let last = CardRow { open: 34..36, closed: 33..36, progress: 0.5, heading: 0. };
        assert_eq!(last.items().find(|item| item.0 == 35), Some((35, 1.5, 1.)));
    }

    #[test]
    fn fifth_card_changes_rows_while_sixth_slides_left_without_a_jump() {
        let second = CardRow { open: 4..8, closed: 5..10, progress: 0.5, heading: 0. };
        let first = CardRow { open: 0..4, closed: 0..5, progress: 0.5, heading: 0. };
        assert_eq!(second.items().next(), Some((4, -0.5, 0.25)));
        assert_eq!(first.items().last(), Some((4, 4.0, 0.25)));
        assert_eq!(second.items().nth(1), Some((5, 0.5, 1.)));
    }
}
