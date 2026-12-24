//! 鼠标斜穿相邻行去往已开的子菜单时，短暂保留原分支。
use super::{Chrome, Menu};
use gpui::{Bounds, Context, Pixels, Point, Task, Window};
use std::time::{Duration, Instant};

const SWITCH_DELAY: Duration = Duration::from_millis(260);

pub(super) struct MenuAim {
    depth: usize,
    origin: Point<Pixels>,
    last: Point<Pixels>,
    pending: Option<PendingRow>,
}

struct PendingRow {
    index: usize,
    child: Option<Menu>,
    deadline: Instant,
    _task: Task<()>,
}

impl MenuAim {
    pub(super) fn new(depth: usize, position: Point<Pixels>) -> Self {
        Self { depth, origin: position, last: position, pending: None }
    }

    fn approaching(&self, position: Point<Pixels>, child: Bounds<Pixels>) -> bool {
        if child.is_empty() { return false; }
        // 以离开当前行前的最后一点为顶点，取子菜单实际朝向父菜单的那条边。
        let edge = if self.origin.x < child.left() { child.left() }
            else if self.origin.x > child.right() { child.right() }
            else { return false; };
        let progress = (position.x - self.origin.x) / (edge - self.origin.x);
        if progress <= 0. || progress > 1. || (position.x - edge).abs() > (self.last.x - edge).abs() {
            return false;
        }
        let top = self.origin.y + (child.top() - self.origin.y) * progress;
        let bottom = self.origin.y + (child.bottom() - self.origin.y) * progress;
        position.y >= top && position.y <= bottom
    }
}

impl Chrome {
    pub(super) fn hover_row(&mut self, depth: usize, index: usize, child: Option<Menu>,
        position: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        if let Some(aim) = &mut self.menu_aim
            && aim.depth == depth && self.menus[depth].selected != Some(index)
            && let Some(next) = self.menus.get(depth + 1)
            && aim.approaching(position, next.scroll.bounds()) {
            let deadline = cx.background_executor().now() + SWITCH_DELAY;
            let moving = aim.last != position;
            aim.last = position;
            if let Some(pending) = &mut aim.pending {
                pending.index = index;
                pending.child = child;
                if moving { pending.deadline = deadline; }
                return;
            }

            // 整段斜移只用一个任务。进入子菜单、折返、点击或收起时丢弃 Task 即取消。
            let task = cx.spawn_in(window, async move |this, cx| {
                let mut delay = SWITCH_DELAY;
                loop {
                    cx.background_executor().timer(delay).await;
                    let Ok(Some(remaining)) = this.update_in(cx, Self::finish_hover) else { break; };
                    delay = remaining;
                }
            });
            aim.pending = Some(PendingRow { index, child, deadline, _task: task });
            return;
        }
        self.menu_aim = Some(MenuAim::new(depth, position));
        self.select_row(depth, index, child, cx);
    }

    fn finish_hover(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Duration> {
        let aim = self.menu_aim.as_ref()?;
        let pending = aim.pending.as_ref()?;
        let remaining = pending.deadline.saturating_duration_since(cx.background_executor().now());
        if !remaining.is_zero() { return Some(remaining); }

        let (depth, index, child) = (aim.depth, pending.index, pending.child);
        self.menu_aim = None;
        let position = window.mouse_position();
        let scroll = &self.menus.get(depth)?.scroll;
        if scroll.bounds().contains(&position)
            && scroll.bounds_for_item(index)?.contains(&(position - scroll.offset()))
            && !self.menus[depth + 1..].iter().any(|panel| panel.scroll.bounds().contains(&position)) {
            self.menu_aim = Some(MenuAim::new(depth, position));
            self.select_row(depth, index, child, cx);
        }
        None
    }
}

#[test]
fn left_opening_submenu_uses_its_right_edge() {
    use gpui::{point, px, size};
    let child = Bounds::new(point(px(10.), px(40.)), size(px(120.), px(150.)));
    let aim = MenuAim::new(0, point(px(230.), px(100.)));
    assert!(aim.approaching(point(px(180.), px(80.)), child));
    assert!(aim.approaching(point(px(140.), px(165.)), child));
    assert!(!aim.approaching(point(px(180.), px(50.)), child));
    assert!(!aim.approaching(point(px(230.), px(125.)), child));
    assert!(!aim.approaching(point(px(240.), px(110.)), child));
}
