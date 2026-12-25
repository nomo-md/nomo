//! 首次打开与「设置 → 通用」共用同一组界面选项，沿用 compactMode 的布尔值。
use super::{
    components::{IconName, icon, tooltip_body},
    layout_preview::illustration,
    settings_schema::INTERFACE_LAYOUTS,
    toolbar_i18n::ToolbarLocale,
};
use crate::theme::Theme;
use gpui::{App, Div, FontWeight, Window, div, prelude::*, px};
use std::rc::Rc;

pub(super) const WIDTH: f32 = 514.0;

pub(super) fn choices(
    selected: bool,
    width: f32,
    theme: &Theme,
    cx: &App,
    on_select: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> Div {
    let locale = ToolbarLocale::current(cx);
    let width = width.min(WIDTH);
    let gap = if width < 460.0 { 12.0 } else { 18.0 };
    let card = ((width - gap) / 2.0).max(0.0);
    let accent = theme.accent;
    let on_select = Rc::new(on_select);
    let mut row = div().flex_none().flex().w(px(width)).gap(px(gap));
    for &(compact, key) in INTERFACE_LAYOUTS {
        let active = selected == compact;
        let select = on_select.clone();
        let label = locale.app_text(key);
        // GPUI 显示 prompt 时不绘制普通 tooltip，提示跟随卡片悬停，在缩略图内浮出。
        let hint = locale.app_text(if compact { "settings.interfaceLayout.compactHint" } else { "settings.interfaceLayout.classicHint" });
        let hover_hint = div().absolute().left(px(6.0)).right(px(6.0)).bottom(px(8.0))
            .flex().justify_center().invisible().group_hover(key, |s| s.visible())
            .child(tooltip_body(cx).max_w_full().whitespace_normal().text_center().line_height(px(17.0)).child(hint));
        let preview = div().relative().w_full().h(px(card * 144.0 / 248.0)).flex_none()
            .border_1().border_color(theme.border).rounded(px(10.0)).overflow_hidden()
            .group_hover(key, move |s| s.border_color(accent))
            .when(active, |el| el.border_2().border_color(accent))
            .child(illustration(compact, theme)).child(hover_hint);
        let caption = div().flex().items_center().justify_center().gap(px(6.0))
            .text_size(px(15.0)).line_height(px(22.0)).font_weight(FontWeight::MEDIUM)
            .text_color(if active { accent } else { theme.fg })
            .group_hover(key, move |s| s.text_color(accent))
            .child(label)
            .when(active, |el| el.child(div().size(px(15.0)).rounded_full().bg(accent)
                .flex().items_center().justify_center().child(icon(IconName::Check, 12.0, theme.on_accent))));
        row = row.child(div().id(key).group(key).w(px(card)).flex_none().flex().flex_col()
            .gap(px(11.0)).cursor_pointer().child(preview).child(caption)
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                select(compact, window, cx);
            }));
    }
    row
}
