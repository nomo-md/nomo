//! 仅保存当前表格的过渡。命中区域直接使用最新布局，不跟随动画延迟。
use super::table_controls::Axis;
use crate::ui::motion::{self, ScalarMotion};
use std::time::{Duration, Instant};

const BAR: Duration = Duration::from_millis(180);
const SLIDE: Duration = Duration::from_millis(125);
const FADE: Duration = Duration::from_millis(90);

#[derive(Default)]
pub(super) struct TableMotion {
    anchor: Option<(usize, f32)>,
    visibility: ScalarMotion,
    edges: ScalarMotion,
    expansion: ScalarMotion,
    grip: Option<Grip>,
}

#[derive(Clone, Copy)]
pub(super) struct Target {
    pub axis: Axis,
    pub index: usize,
    pub center: f32,
}

struct Grip {
    target: Target,
    start: f32,
    since: Instant,
    visibility: ScalarMotion,
}

impl Grip {
    fn position(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed >= SLIDE || self.start == self.target.center { return self.target.center; }
        let t = motion::ease(elapsed.as_secs_f32() / SLIDE.as_secs_f32());
        self.start + (self.target.center - self.start) * t
    }

    fn retarget(&mut self, next: Target, now: Instant, snap: bool) {
        // 同一行的布局变化立即跟随。跨行中途转向从当前显示位置接续。
        let same_axis = next.axis == self.target.axis;
        let same_item = same_axis && next.index == self.target.index;
        if !snap && same_item && next.center == self.target.center { return; }
        self.start = if snap || !same_axis || same_item { next.center } else { self.position(now) };
        self.since = now;
        self.target = next;
    }
}

impl TableMotion {
    // 只有从隐藏变成可见时才播放入场。表格在原文中的字节位置不是入场标志。
    pub fn visibility(&mut self, visible: bool, paused: bool, reduced: bool) -> (f32, f32) {
        if reduced {
            self.visibility = ScalarMotion::settled(visible);
        } else {
            self.visibility.set(visible, false, if visible { Duration::from_millis(150) } else { FADE });
        }
        if paused && !reduced {
            self.edges.set(false, false, FADE);
        } else {
            self.edges = ScalarMotion::settled(!paused);
        }
        (self.visibility.value(), self.edges.value())
    }

    pub fn toolbar(&mut self, table: usize, zoom: f32, expanded: bool, reduced: bool) -> f32 {
        if self.anchor != Some((table, zoom)) || reduced {
            self.anchor = Some((table, zoom));
            self.grip = None;
            self.expansion = ScalarMotion::settled(expanded);
        } else {
            self.expansion.set(expanded, false, BAR);
        }
        self.expansion.value()
    }

    // 穿过分隔线的加号时仅保留淡出的短条，不保留上一格的热区。
    pub fn handle(&mut self, target: Option<Target>, snap: bool) -> Option<(Axis, f32, f32)> {
        let now = Instant::now();
        if let Some(next) = target {
            let grip = self.grip.get_or_insert_with(|| Grip {
                target: next, start: next.center, since: now, visibility: ScalarMotion::default(),
            });
            let hidden = !grip.visibility.running() && grip.visibility.value() == 0.0;
            grip.retarget(next, now, snap || hidden);
        }
        let grip = self.grip.as_mut()?;
        if snap {
            grip.visibility = ScalarMotion::settled(target.is_some());
        } else {
            grip.visibility.set(target.is_some(), false, FADE);
        }
        let opacity = grip.visibility.value();
        if target.is_none() && opacity == 0.0 {
            self.grip = None;
            return None;
        }
        Some((grip.target.axis, grip.position(now), opacity))
    }

    pub fn running(&self) -> bool {
        self.visibility.running() || self.edges.running() || self.expansion.running() || self.grip.as_ref().is_some_and(|g|
            g.visibility.running() || g.start != g.target.center && g.since.elapsed() < SLIDE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(index: usize) -> Target {
        Target { axis: Axis::Row, index, center: 20.0 + 40.0 * index as f32 }
    }

    #[test]
    fn table_handle_slides_from_current_position_and_reverses_without_jumping() {
        let t = Instant::now();
        let mut g = Grip { target: row(0), start: 20.0, since: t, visibility: ScalarMotion::settled(true) };
        g.retarget(row(1), t, false);
        assert_eq!(g.target.index, 1);
        assert_eq!(g.position(t), 20.0);
        let mid = t + SLIDE / 3;
        let y = g.position(mid);
        assert!(y > 20.0 && y < 60.0);
        g.retarget(row(1), mid, false);
        assert_eq!(g.since, t);
        g.retarget(row(0), mid, false);
        assert_eq!(g.position(mid), y);
        assert_eq!(g.position(mid + SLIDE), 20.0);
        g.retarget(row(3), mid, true);
        assert_eq!(g.position(mid), 140.0);
    }

    #[test]
    fn table_toolbar_does_not_reenter_when_a_source_offset_changes() {
        let mut m = TableMotion::default();
        m.toolbar(10, 1.0, false, false);
        assert_eq!(m.visibility(true, false, true), (1.0, 1.0));
        m.toolbar(11, 1.0, false, false);
        assert_eq!(m.visibility(true, false, false), (1.0, 1.0));
        assert!(!m.running());
        assert_eq!(m.visibility(true, true, true), (1.0, 0.0));
        assert_eq!(m.visibility(false, true, true), (0.0, 0.0));
        assert!(!m.running());
    }

    #[test]
    fn table_motion_is_local_to_one_table_and_respects_reduced_motion() {
        let mut m = TableMotion::default();
        assert_eq!(m.toolbar(10, 1.0, false, false), 0.0);
        assert_eq!(m.handle(Some(row(1)), true), Some((Axis::Row, 60.0, 1.0)));
        assert_eq!(m.toolbar(20, 1.0, true, false), 1.0);
        assert!(m.handle(None, false).is_none());
        assert_eq!(m.toolbar(20, 1.0, false, true), 0.0);
        assert!(m.handle(None, true).is_none());
        assert!(!m.running());
    }
}
