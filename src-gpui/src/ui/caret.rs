//! 只为可见插入点预约下一次重绘。任务不持有文档或视图，重置、隐藏和释放均取消。
use crate::layout::Caret;
use gpui::{App, Bounds, Pixels, Task, Window};
use std::cell::RefCell;
use std::time::{Duration, Instant};

const DEFAULT_MS: u32 = 500;

/// 仅将绘制的插入线对齐到物理像素，IME 和命中仍使用原有的浮点坐标。
pub(crate) fn snapped(caret: Caret, window: &Window) -> Bounds<Pixels> {
    snap_bar(caret.text_bounds(window), window.scale_factor())
}

fn snap_bar(rect: Bounds<Pixels>, scale: f32) -> Bounds<Pixels> {
    use gpui::{Bounds, point, px, size};
    let align = |n| (f32::from(n) * scale).round();
    let left = align(rect.left());
    let top = align(rect.top());
    // 浏览器的竖线宽度为 1 个逻辑像素。独立取整尺寸，避免随行顶的小数部分忽长忽短。
    let width = scale.round().max(1.);
    let height = align(rect.size.height).max(1.);
    Bounds::new(point(px(left / scale), px(top / scale)), size(px(width / scale), px(height / scale)))
}

pub(crate) fn selection(color: gpui::Hsla, focused: bool) -> gpui::Hsla {
    if focused { color } else { color.opacity(0.57) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Interval {
    on: Duration,
    off: Duration,
}

impl Interval {
    fn new(on: u32, off: u32) -> Option<Self> {
        if on == 0 || off == 0 || on == u32::MAX || off == u32::MAX {
            return None;
        }
        Some(Self { on: Duration::from_millis(on.into()), off: Duration::from_millis(off.into()) })
    }
}

#[cfg(windows)]
fn system_interval() -> Option<Interval> {
    // 返回一次显隐的间隔。INFINITE 表示常亮，0 才是读取失败。
    let ms = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCaretBlinkTime() };
    let ms = if ms == 0 { DEFAULT_MS } else { ms };
    Interval::new(ms, ms)
}

#[cfg(target_os = "macos")]
fn system_interval() -> Option<Interval> {
    use objc2_foundation::{NSString, NSUserDefaults};
    let prefs = NSUserDefaults::standardUserDefaults();
    let period = |name: &str| {
        let key = NSString::from_str(name);
        if prefs.objectForKey(&key).is_none() { DEFAULT_MS } else { prefs.doubleForKey(&key) as u32 }
    };
    Interval::new(period("NSTextInsertionPointBlinkPeriodOn"), period("NSTextInsertionPointBlinkPeriodOff"))
}

#[cfg(target_os = "linux")]
static HALF_PERIOD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(DEFAULT_MS);

#[cfg(target_os = "linux")]
pub(super) async fn refresh_linux(settings: &ashpd::desktop::settings::Settings<'_>) {
    use std::sync::atomic::Ordering;
    let schema = "org.gnome.desktop.interface";
    // GTK 的 cursor-blink-time 是完整的亮暗周期。复用激活窗口时的异步桌面偏好查询。
    let ms = if matches!(settings.read::<bool>(schema, "cursor-blink").await, Ok(false)) {
        0
    } else {
        settings
            .read::<i32>(schema, "cursor-blink-time")
            .await
            .ok()
            .filter(|ms| *ms > 0)
            .map_or(DEFAULT_MS, |ms| (ms as u32 / 2).max(1))
    };
    HALF_PERIOD.store(ms, Ordering::Relaxed);
}

#[cfg(target_os = "linux")]
fn system_interval() -> Option<Interval> {
    let ms = HALF_PERIOD.load(std::sync::atomic::Ordering::Relaxed);
    Interval::new(ms, ms)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn system_interval() -> Option<Interval> {
    Interval::new(DEFAULT_MS, DEFAULT_MS)
}

#[derive(Clone, Copy)]
struct Phase {
    lit: bool,
    deadline: Instant,
}

impl Phase {
    fn next(previous: Option<Self>, now: Instant, interval: Interval) -> Self {
        let lit = previous.is_none_or(|phase| !phase.lit);
        Self { lit, deadline: now + if lit { interval.on } else { interval.off } }
    }
}

#[derive(Default)]
pub(crate) struct CaretBlink {
    pulse: RefCell<Option<(Phase, Task<()>)>>,
}

impl CaretBlink {
    pub(crate) fn reset(&self) {
        self.pulse.borrow_mut().take();
    }

    /// 只控制插入线，不影响选区、文字布局、输入法候选位置或滚动定位。
    pub(crate) fn visible(&self, eligible: bool, steady: bool, window: &Window, cx: &App) -> bool {
        if !eligible || !window.is_visible() || !window.is_window_active() {
            self.reset();
            return false;
        }
        if steady {
            self.reset();
            return true;
        }
        let now = Instant::now();
        let mut pulse = self.pulse.borrow_mut();
        let previous = pulse.as_ref().map(|(phase, _)| *phase);
        if let Some(phase) = previous
            && phase.deadline > now
        {
            return phase.lit;
        }
        let Some(interval) = system_interval() else {
            pulse.take();
            return true;
        };
        let phase = Phase::next(previous, now, interval);
        let view = window.current_view();
        let task = window.spawn(cx, async move |cx| {
            while let Some(remaining) = phase.deadline.checked_duration_since(Instant::now()) {
                cx.background_executor().timer(remaining.max(Duration::from_millis(1))).await;
            }
            let _ = cx.update(|window, cx| {
                if window.is_window_active() && window.is_visible() {
                    cx.notify(view);
                }
            });
        });
        *pulse = Some((phase, task));
        phase.lit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caret_and_selection_follow_scale_and_focus() {
        use gpui::{Bounds, point, px, size};
        for scale in [1., 1.25, 1.5, 1.75, 2., 3.] {
            let rect = snap_bar(Bounds::new(point(px(17.17), px(8.23)), size(px(1.5), px(21.33))), scale);
            for n in [rect.left(), rect.top(), rect.right(), rect.bottom()] {
                let x = f32::from(n) * scale;
                assert!((x - x.round()).abs() < 0.0001);
            }
            assert!(f32::from(rect.size.width) * scale >= 1.);
            assert_eq!(f32::from(rect.size.width) * scale, scale.round());
            assert_eq!(f32::from(rect.size.height) * scale, (21.33 * scale).round());
        }
        for theme in [crate::theme::Theme::light(), crate::theme::Theme::dark()] {
            let active = selection(theme.selection, true);
            let idle = selection(theme.selection, false);
            assert!(idle.a > 0.08 && idle.a < active.a && active.a >= 0.17);
            assert_ne!(active, theme.callout_warning);
        }
    }

    #[test]
    fn caret_input_and_focus_restart_with_a_full_visible_interval() {
        let t = Instant::now();
        let rate = Interval::new(500, 350).unwrap();
        let lit = Phase::next(None, t, rate);
        assert!(lit.lit);
        assert_eq!(lit.deadline - t, rate.on);
        let dark = Phase::next(Some(lit), lit.deadline, rate);
        assert!(!dark.lit);
        assert_eq!(dark.deadline - lit.deadline, rate.off);
        assert!(Phase::next(Some(dark), dark.deadline, rate).lit);
        let reset = Phase::next(None, lit.deadline, rate);
        assert!(reset.lit);
        assert_eq!(reset.deadline - lit.deadline, rate.on);
    }

    #[test]
    fn caret_disabled_by_system_never_arms_a_timer() {
        assert_eq!(Interval::new(u32::MAX, u32::MAX), None);
        assert_eq!(Interval::new(500, 0), None);
        assert_eq!(Interval::new(0, 0), None);
    }
}
