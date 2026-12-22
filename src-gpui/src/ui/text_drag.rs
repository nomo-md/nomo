//! 只在指针越界时滚动。按实际帧间隔积分，避免暂停后跨越多屏。
pub(crate) fn travel(at: f32, start: f32, end: f32, seconds: f32) -> f32 {
    if start >= end || !at.is_finite() { return 0.0; }
    let distance = at - at.clamp(start, end);
    if distance == 0.0 { return 0.0; }
    let speed = (45.0 + 8.0 * distance.abs() + 0.035 * distance.powi(2)).min(1800.0);
    speed.copysign(distance) * seconds.clamp(0.0, 0.05)
}

#[test]
fn drag_scroll_is_symmetric_frame_independent_and_bounded() {
    let step = |at, fps| travel(at, 0., 300., 1. / fps) * fps;
    assert_eq!(step(40., 120.), 0.);
    assert_eq!(step(300., 30.), 0.);
    assert_eq!(step(305., 60.), -step(-5., 60.));
    assert!(step(305., 60.) < step(380., 60.));
    assert!((step(305., 30.) - step(305., 144.)).abs() < 0.01);
    assert!(travel(1e8, 0., 300., 5.) <= 90.);
}
