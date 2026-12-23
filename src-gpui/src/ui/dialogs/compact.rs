//! 提醒和弹窗共用的尺寸换算。
use gpui::{Pixels, px};

// 只缩放弹窗内部的设计尺寸。屏幕留白、细边框和系统 DPI 仍由各自的布局负责。
pub(crate) fn scaled(base: f32) -> f32 {
    (base * 1.14).round()
}

pub(crate) fn dialog_px(base: f32) -> Pixels {
    px(scaled(base))
}
