//! 文件、主页、设置和更新共用的小型弹窗。业务方决定操作次序和默认动作。
use crate::{theme::Theme, ui::motion};
use gpui::{Div, ElementId, FontWeight, Pixels, SharedString, Stateful, div, px, prelude::*};

// 只缩放弹窗内部的设计尺寸。屏幕留白、细边框和系统 DPI 仍由各自的布局负责。
pub(crate) fn scaled(base: f32) -> f32 {
    (base * 1.14).round()
}

pub(crate) fn dialog_px(base: f32) -> Pixels {
    px(scaled(base))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Normal,
    Primary,
    Danger,
    Disabled,
}

pub(crate) fn panel(theme: &Theme, width: f32) -> Div {
    div().w(dialog_px(width)).flex().flex_col()
        .px(dialog_px(16.)).pt(dialog_px(14.)).pb(dialog_px(10.))
        .rounded(dialog_px(10.)).bg(theme.surface).border_1().border_color(theme.border)
        .shadow(vec![theme.floating_shadow.clone()]).text_color(theme.fg)
        .text_size(dialog_px(13.)).line_height(dialog_px(20.))
}

pub(crate) fn heading(label: impl Into<SharedString>, theme: &Theme) -> Div {
    div().min_w_0().text_size(dialog_px(14.)).line_height(dialog_px(22.))
        .font_weight(FontWeight::SEMIBOLD).text_color(theme.heading).child(label.into())
}

pub(crate) fn body(label: impl Into<SharedString>, theme: &Theme) -> Div {
    div().flex_none().min_w_0().text_size(dialog_px(13.)).line_height(dialog_px(21.))
        .text_color(theme.muted).child(label.into())
}

pub(crate) fn footer() -> Div {
    div().mt(dialog_px(13.)).mx(dialog_px(-7.)).flex_none().flex().items_center()
        .justify_end().flex_wrap().gap(dialog_px(3.))
}

pub(crate) fn action(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    role: Role,
    theme: &Theme,
) -> Stateful<Div> {
    let (ink, hover) = match role {
        Role::Normal | Role::Disabled => (theme.muted, theme.hover),
        Role::Primary => (theme.accent, motion::color(theme.surface, theme.accent, 0.07)),
        Role::Danger => (theme.danger, motion::color(theme.surface, theme.danger, 0.07)),
    };
    let height = dialog_px(28.);
    let padding = dialog_px(5.);
    div().id(id).relative().min_h(height).max_w_full().min_w_0()
        .px(dialog_px(7.)).py(padding).rounded(dialog_px(5.)).flex().items_center().justify_center()
        .gap(dialog_px(4.)).text_size(dialog_px(13.)).line_height(height - padding * 2.).text_color(ink)
        .when(role == Role::Primary, |el| el.font_weight(FontWeight::MEDIUM))
        .when(role != Role::Disabled, |el| el.cursor_pointer().hover(move |s| s.bg(hover)))
        .when(role == Role::Disabled, |el| el.opacity(0.48).cursor(gpui::CursorStyle::OperationNotAllowed))
        .child(div().min_w_0().child(label.into()))
}
