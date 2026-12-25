//! 表格内的操作入口复用当前窗口、表格事务和历史，不挂载另一个编辑器。
use super::*;
use super::table_handles::{Area, Hit, Zone};
use super::table_motion::Target;
use crate::nomo_mark::table::{Alignment, TableIntent};
use crate::ui::components::{icon, tooltip, IconName};
use crate::ui::motion::{self, ScalarMotion};
use crate::ui::toolbar_i18n::ToolbarLocale;
use crate::markdown::render::TABLE_TOOLBAR_SPACE;
use gpui::{AnyElement, BoxShadow, ClickEvent, RenderOnce};
use crate::ui::popup::PopupPlacement;
use super::node_controls::block_popup;
use std::{cell::Cell, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Axis { Row, Column }

#[derive(Clone, Copy)]
enum Action { Edit(TableIntent), Size, Delete }

#[derive(Clone, Copy)]
enum ButtonPosition { Toolbar(usize), Edge }

/// 动效状态仅属于已挂载的按钮，隐藏表格或回收窗口时由 GPUI 一起释放。
#[derive(IntoElement)]
struct TableEdgeButton {
    id: String,
    hitbox: Option<gpui::Stateful<gpui::Div>>,
    zoom: f32,
    font: gpui::SharedString,
}

impl RenderOnce for TableEdgeButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.with_global_id(format!("{}-hover", self.id).into(), |id, window| {
            window.with_element_state(id, |state: Option<Rc<Cell<ScalarMotion>>>, _| {
                let state = state.unwrap_or_default();
                (state.clone(), state)
            })
        });
        let mut animation = state.get();
        animation.retime(crate::ui::popup::reduced_motion(cx), Duration::from_millis(150));
        state.set(animation);
        if animation.running() { window.request_animation_frame(); }
        let progress = animation.value();
        let theme = cx.global::<Theme>();
        let foreground = motion::color(theme.muted, theme.accent_strong, progress);
        let border = motion::color(theme.table_border.opacity(0.86), theme.accent, progress);
        let zoom = self.zoom;
        let visual = div().flex_none().size(px(20.0 * zoom))
            .flex().items_center().justify_center().border(px(zoom)).border_color(border)
            .rounded(px(10.0 * zoom)).bg(theme.surface)
            .font_family(self.font)
            .font_weight(gpui::FontWeight::BOLD).text_size(px(13.0 * zoom))
            .line_height(relative(1.0)).text_color(foreground).opacity(progress)
            .shadow(vec![BoxShadow { color: gpui::rgba(0x0f172a14).into(), offset: point(px(0.0), px(1.0 * zoom)),
                blur_radius: px(3.0 * zoom), spread_radius: px(0.0), inset: false }])
            .child("+");
        let Some(hitbox) = self.hitbox else {
            return div().size_full().flex().items_center().justify_center().child(visual).into_any_element();
        };
        hitbox.child(visual).on_hover(move |hovered, window, cx| {
            let mut animation = state.get();
            animation.set(*hovered, crate::ui::popup::reduced_motion(cx), Duration::from_millis(150));
            state.set(animation);
            window.refresh();
        }).into_any_element()
    }
}

impl NomoMark {
    fn table_area(&self, at: usize, hover: Option<Hit>, active: Option<(usize, usize)>, zoom: f32) -> Option<Area> {
        let parsed = &self.host.parsed;
        let (source, rows, columns, header, movable) = if let Some(table) = parsed.html_tables.iter().find(|t| t.source.contains(&at)) {
            (table.source.clone(), table.rows, table.columns, table.cells.iter().filter(|c| c.row == 0).all(|c| c.header), table.can_reorder())
        } else {
            let table = crate::nomo_mark::table::Table::at(parsed, at)?;
            let slice = parsed.context.table_slice.as_ref();
            (table.source, table.rows.len(), table.separator.cells.len(), slice.is_none_or(|s| s.preceding_bytes == 0),
                slice.is_none_or(|s| s.column_offset.is_none()))
        };
        if rows == 0 || columns == 0 { return None; }
        let active = active.filter(|_| source.contains(&self.local_cursor()));
        let selected = self.selected_axis(source.start);
        let cell = hover.map(|h| (h.row, h.column)).or(active).unwrap_or((0, 0));
        let geometry = self.layout.as_ref()?.table_cells(source.start);
        if geometry.is_empty() { return None; }
        let left = geometry.iter().map(|c| c.4).fold(f32::INFINITY, f32::min);
        let top = geometry.iter().map(|c| c.5).fold(f32::INFINITY, f32::min);
        let bottom = geometry.iter().map(|c| c.5 + c.7).fold(0.0, f32::max);
        let right = geometry.iter().map(|c| c.4 + c.6).fold(0.0, f32::max);
        // 一次建立可见行列的范围。遇到合并格时优先采用跨度最小的格子。
        let bands = |count: usize, axis: Axis| {
            let mut spans = vec![usize::MAX; count];
            let mut bands = vec![0.0..0.0; count];
            for c in &geometry {
                let (start, span, pos, length) = match axis {
                    Axis::Row => (c.0, c.2, c.5, c.7),
                    Axis::Column => (c.1, c.3, c.4, c.6),
                };
                for i in start..(start+span).min(count) {
                    if spans[i] <= span { continue; }
                    spans[i] = span;
                    let a = pos + length * (i-start) as f32 / span as f32;
                    bands[i] = a..a + length / span as f32;
                }
            }
            bands
        };
        let zone = if self.table_size_picker { Zone::Toolbar } else { hover.map_or(Zone::Body, |h| h.zone) };
        let available = (f32::from(self.bounds?.size.width) - left).max(0.0);
        let hit = Hit { table: source.start, row: cell.0, column: cell.1, zone };
        Some(Area { source, rows: bands(rows, Axis::Row), columns: bands(columns, Axis::Column),
            left, right, top, bottom, zoom, header, movable, selected, available, hit })
    }

    pub(super) fn table_controls(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let parsed = &self.host.parsed;
        if self.effective_mode() != ViewMode::Semantic || self.host.editing_locked()
            || !(self.host.presentation == Presentation::Editable || self.workspace_hosted && self.host.presentation == Presentation::ReadOnly)
            || self.host.interaction.dragging || self.host.interaction.draft || self.object.is_some() || self.auxiliary_input
            || (parsed.html_tables.is_empty() && !parsed.nodes.iter().any(|n| n.kind == "table")) {
            self.table_ui = None;
            return None;
        }
        let composing = self.host.interaction.composing;
        let ui = self.table_ui.get_or_insert_with(Default::default);
        // 键盘操作也可能来自同一窗口的其他正文片段。输入法没有 KeyDown 时由文本入口补上。
        if window.last_input_was_keyboard() || composing { ui.pause(window.mouse_position()); }
        let paused = ui.paused();
        let hover = ui.hover;
        let active = (self.host.presentation == Presentation::Editable
            && self.host.selection.head_byte >= parsed.identity.from_byte
            && self.host.selection.head_byte < parsed.identity.from_byte + parsed.source.len() as u64)
            .then(|| self.active_cell()).flatten();
        let zoom = cx.global::<Settings>().metrics().zoom;
        let at = hover.map(|h| h.table).or_else(|| active.map(|_| self.local_cursor()));
        let next = at.and_then(|at| self.table_area(at, hover, active, zoom));
        let reduced = crate::ui::popup::reduced_motion(cx);
        let cursor = self.local_cursor();
        let ui = self.table_ui.as_mut()?;
        let visible = next.is_some();
        if !visible && paused {
            if let Some(old) = ui.area.take() { ui.fading = Some(Box::new(old)); }
        } else {
            ui.fading = None;
            ui.area = next;
        }
        let (opacity, edge_opacity) = ui.motion.visibility(visible, paused, reduced);
        if !visible && (opacity == 0.0 || ui.fading.is_none()) {
            ui.fading = None;
            ui.motion = Default::default();
            return None;
        }
        let area = ui.area.as_ref().or(ui.fading.as_deref())?;
        let (left, right, top, bottom, zoom) = (area.left, area.right, area.top, area.bottom, area.zoom);
        let (rows, columns, header) = (area.rows.len(), area.columns.len(), area.header);
        let source = &area.source;
        let active = active.filter(|_| source.contains(&cursor));
        let selected = area.selected;
        let cell = (area.hit.row, area.hit.column);
        let column = match selected {
            Some((Axis::Column, index)) => index,
            _ => active.map_or(cell.1, |c| c.1),
        };
        let zone = if paused { Zone::Body } else { area.hit.zone };
        let interactive = visible && !composing;
        let theme = cx.global::<Theme>().clone();
        if let Some(press) = ui.drag.as_ref().filter(|p| p.moving) {
            return Some(area.drag_overlay(press, &theme).into_any_element());
        }
        let expansion = ui.motion.toolbar(source.start, zoom, !area.compact(), reduced);
        let mono = crate::theme::font_for(Family::Mono, true, false).family;
        let locale = ToolbarLocale::current(cx);
        let identity = parsed.identity.clone();
        let button = |id: String, label: String, position: ButtonPosition, action: Action, cx: &mut Context<Self>| {
            let identity = identity.clone(); let source = source.clone();
            let utility = match position { ButtonPosition::Toolbar(index) => Some(index), _ => None };
            let symbol = if utility.is_none() {
                div().into_any_element()
            } else if utility.is_some_and(|index| index < 4) {
                let mut grid = div().absolute().left(px(1.0 * zoom)).top(px(2.0 * zoom)).size(px(13.0 * zoom)).border(px(zoom)).border_color(theme.accent.opacity(0.56)).rounded(px(2.0 * zoom))
                    .child(div().absolute().left(px(5.0 * zoom)).top_0().w(px(zoom)).h_full().bg(theme.accent.opacity(0.28)))
                    .child(div().absolute().left_0().top(px(5.0 * zoom)).h(px(zoom)).w_full().bg(theme.accent.opacity(0.28)));
                let edge = div().absolute().bg(theme.accent_strong);
                grid = grid.child(match utility {
                    Some(0) => edge.left_0().top_0().w_full().h(px(2.0 * zoom)),
                    Some(1) => edge.left_0().top_0().h_full().w(px(2.0 * zoom)),
                    Some(2) => edge.left_0().bottom_0().w_full().h(px(2.0 * zoom)),
                    _ => edge.right_0().top_0().h_full().w(px(2.0 * zoom)),
                });
                div().relative().size(px(18.0 * zoom)).child(grid)
                    .child(div().absolute().right_0().top_0().size(px(7.0 * zoom)).bg(theme.surface)
                        .child(div().absolute().left(px(3.0 * zoom)).w(px(zoom)).h_full().bg(theme.accent_strong))
                        .child(div().absolute().top(px(3.0 * zoom)).h(px(zoom)).w_full().bg(theme.accent_strong))).into_any_element()
            } else if utility.is_some_and(|index| (4..=6).contains(&index)) {
                let mut lines = div().w(px(18.0 * zoom)).flex().flex_col().gap(px(3.0 * zoom));
                for i in 0..4 {
                    let short = i % 2 == 1;
                    let offset = if !short || utility == Some(4) { 0.0 } else if utility == Some(5) { 3.0 } else { 6.0 };
                    lines = lines.child(div().ml(px(offset * zoom)).w(px(if short { 10.0 } else { 16.0 } * zoom)).h(px(2.0 * zoom)).rounded(px(zoom)).bg(theme.muted)
                        .group_hover("table-utility", |s| s.bg(theme.accent_strong)));
                }
                lines.into_any_element()
            } else if utility == Some(7) {
                div().relative().size(px(18.0 * zoom)).flex().items_center().justify_center().text_size(px(14.0 * zoom)).font_weight(gpui::FontWeight::EXTRA_BOLD).text_color(theme.muted)
                    .group_hover("table-utility", |s| s.text_color(theme.accent_strong)).child("H")
                    .child(div().absolute().left(px(zoom)).right(px(zoom)).top(px(zoom)).h(px(2.0 * zoom)).bg(theme.muted.opacity(0.62))
                        .group_hover("table-utility", |s| s.bg(theme.accent_strong.opacity(0.62)))).into_any_element()
            } else if utility == Some(8) {
                div().relative().size(px(18.0 * zoom))
                    .child(div().absolute().left(px(zoom)).top(px(zoom)).size(px(15.0 * zoom)).border(px(1.5 * zoom)).rounded(px(2.0 * zoom)).border_color(theme.muted)
                        .group_hover("table-utility", |s| s.border_color(theme.accent_strong))
                        .child(div().absolute().left(px(6.0 * zoom)).h_full().w(px(zoom)).bg(theme.muted).group_hover("table-utility", |s| s.bg(theme.accent_strong)))
                        .child(div().absolute().top(px(6.0 * zoom)).w_full().h(px(zoom)).bg(theme.muted).group_hover("table-utility", |s| s.bg(theme.accent_strong))))
                    .child(div().absolute().right_0().bottom_0().size(px(7.0 * zoom)).border_b(px(2.0 * zoom)).border_r(px(2.0 * zoom)).border_color(theme.muted)
                        .group_hover("table-utility", |s| s.border_color(theme.accent_strong))).into_any_element()
            } else { icon(IconName::Trash2, 16.0 * zoom, theme.muted).group_hover("table-utility", |s| s.text_color(theme.danger)).into_any_element() };
            let delete = matches!(action, Action::Edit(TableIntent::DeleteRow { .. } | TableIntent::DeleteColumn { .. }));
            // 淡出或组字时只保留图标，不能让透明按钮拦截正文的点击。
            let base = div().flex().flex_none().items_center().justify_center();
            if let Some(index) = utility {
                if !interactive {
                    return base.w(px(if index < 4 { 32.0 } else { 34.0 } * zoom)).h(px(30.0 * zoom))
                        .when(index >= 4, |el| el.opacity(expansion)).child(symbol).into_any_element();
                }
            } else if paused {
                return TableEdgeButton { id, hitbox: None, zoom, font: mono.clone() }.into_any_element();
            }
            let hitbox = base.id(id.clone()).cursor_pointer()
                .tooltip(tooltip(label))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    if view.host.parsed.identity != identity || !view.table_ready(source.start) { return; }
                    if active.is_none() && !view.focus_table(&source, cell, cx) { return; }
                    match action {
                        Action::Edit(intent) => {
                            let intent = if view.host.parsed.context.table_slice.is_some() {
                                match utility {
                                    Some(0) => TableIntent::InsertRowBefore { row: usize::MAX },
                                    Some(2) => TableIntent::InsertRow { after: usize::MAX },
                                    _ => intent,
                                }
                            } else { intent };
                            view.table_command(intent, cx);
                        }
                        Action::Size => { view.table_size_picker = !view.table_size_picker; view.table_size_hover = None; cx.notify(); }
                        Action::Delete if view.host.parsed.context.table_slice.is_some() => view.spanning_table_command(None, cx),
                        Action::Delete => {
                            let base = identity.from_byte;
                            view.select(DocumentSelection { anchor_byte: base + source.start as u64, head_byte: base + source.end as u64 }, cx);
                            view.command(EditIntent::Replace(String::new()), cx);
                        }
                    }
                    if view.object.is_none() { window.focus(&view.focus, cx); }
                }));
            if let Some(index) = utility {
                hitbox.group("table-utility").w(px(if index < 4 { 32.0 } else { 34.0 } * zoom)).h(px(30.0 * zoom))
                    .when(index >= 4, |el| el.opacity(expansion))
                    .border(px(zoom)).border_color(gpui::transparent_black()).rounded(px(5.0 * zoom))
                    .hover(|s| if index == 9 { s.bg(theme.danger.opacity(0.1)).border_color(theme.danger) } else { s.bg(theme.accent.opacity(0.1)) })
                    .child(symbol).into_any_element()
            } else if delete {
                hitbox.w(px(18.0*zoom)).h(px(16.0*zoom)).rounded(px(4.0*zoom))
                    .bg(theme.surface).border(px(zoom)).border_color(theme.danger.opacity(0.54))
                    .hover(|s| s.border_color(theme.danger).bg(theme.danger.opacity(0.10)))
                    .child(div().w(px(9.0*zoom)).h(px(1.5*zoom)).bg(theme.danger)).into_any_element()
            } else {
                // 悬停和点击都填满分隔线上的插入区域，内部圆按钮仍为 20 px。
                let hitbox = hitbox.size_full();
                TableEdgeButton { id, hitbox: Some(hitbox), zoom, font: mono.clone() }.into_any_element()
            }
        };
        let mut overlay = div().id(("table-controls", source.start)).absolute().top_0().left_0().w_full().h(px(0.0));
        // 按钮宽度固定，只改变右侧裁剪边界。收放结束后再启用窄窗口横向滚动。
        let mut bar = div().id("table-toolbar").w(px(area.bar_width_at(expansion))).h(px(Area::BAR_HEIGHT * zoom))
            .flex().items_center().gap(px(3.0 * zoom))
            .when_else(!interactive || expansion > 0.0 && expansion < 1.0, |el| el.overflow_hidden(), |el| el.overflow_x_scroll())
            .px(px(4.0 * zoom)).py(px(3.0 * zoom)).rounded(px(8.0 * zoom)).border(px(zoom))
            .border_color(theme.table_border.opacity(0.58)).bg(theme.surface.opacity(0.98))
            .shadow(vec![BoxShadow { color: gpui::rgba(0x0f172a14).into(), offset: point(px(0.0), px(3.0 * zoom)),
                blur_radius: px(10.0 * zoom), spread_radius: px(0.0), inset: false }]);
        for (index, (label, action)) in [
            ("insertRowBeforeFirst", Action::Edit(TableIntent::InsertRowBefore { row: 0 })),
            ("insertColumnBeforeFirst", Action::Edit(TableIntent::InsertColumn { at: 0 })),
            ("insertRowAfterLast", Action::Edit(TableIntent::InsertRow { after: rows - 1 })),
            ("insertColumnAfterLast", Action::Edit(TableIntent::InsertColumn { at: columns })),
            ("alignLeft", Action::Edit(TableIntent::Align { column, alignment: Alignment::Left })),
            ("alignCenterTable", Action::Edit(TableIntent::Align { column, alignment: Alignment::Center })),
            ("alignRight", Action::Edit(TableIntent::Align { column, alignment: Alignment::Right })),
            ("toggleHeaderRow", Action::Edit(TableIntent::Header { enabled: !header })),
            ("resizeTable", Action::Size),
            ("deleteTable", Action::Delete),
        ].into_iter().enumerate() {
            if index == 4 {
                bar = bar.child(div().flex_none().mx(px(5.0 * zoom)).w(px(zoom)).h(px(16.0 * zoom)).bg(theme.table_border.opacity(0.54)));
                if expansion <= 0.05 {
                    bar = bar.child(div().id("table-more-tools").flex_none().flex().items_center().justify_center()
                        .w(px(26.0*zoom)).h(px(30.0*zoom)).text_color(theme.muted)
                        .when(interactive, |el| el.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()))
                        .child(icon(IconName::ChevronRight, 15.0*zoom, theme.muted))
                        .child(div().ml(px(-8.0*zoom)).child(icon(IconName::ChevronRight, 15.0*zoom, theme.muted))));
                    break;
                }
            }
            bar = bar.child(button(format!("table-util-{index}"), locale.text(label).into(), ButtonPosition::Toolbar(index), action, cx));
        }
        let lift = if visible && !reduced { 4.0 * zoom * (1.0 - opacity) } else { 0.0 };
        let toolbar = div().absolute().left(px(left)).top(px(top - TABLE_TOOLBAR_SPACE * zoom + lift))
            .child(bar.opacity(opacity));
        if self.table_size_picker && interactive {
            let (pr, pc) = self.table_size_hover.unwrap_or((rows, columns));
            let mut grid = div().id("table-size-grid").w_full().max_h(px(260.0)).min_w_0()
                .overflow_y_scroll().overflow_x_scroll().flex().flex_col().gap(px(3.0));
            for r in 1..=rows.clamp(5, 32) {
                let mut line = div().flex().flex_none().gap(px(3.0));
                for c in 1..=columns.clamp(6, 32) {
                    let identity = identity.clone();
                    line = line.child(div().id(("table-size-cell", r * 33 + c)).w(px(28.0)).h(px(28.0)).flex_none().border_1().border_color(theme.border)
                        .when(r <= pr && c <= pc, |el| el.bg(theme.selection))
                        .cursor_pointer().tooltip(tooltip(locale.text("resizeTableSize").replace("{rows}", &r.to_string()).replace("{columns}", &c.to_string())))
                        .on_mouse_move(cx.listener(move |view, _, _, cx| { if view.table_size_hover != Some((r, c)) { view.table_size_hover = Some((r, c)); cx.notify(); } }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if view.host.parsed.identity != identity { return; }
                            view.table_size_picker = false;
                            view.table_command(TableIntent::Resize { rows: r, columns: c }, cx);
                            window.focus(&view.focus, cx);
                        })));
                }
                grid = grid.child(line);
            }
            let picker = div().id("table-size-picker").w(px(((columns + 3).clamp(6, 32) as f32 * 31.0 + 16.0).min(540.0)))
                .flex().flex_col().gap(px(6.0)).p(px(8.0)).bg(theme.surface).border_1().border_color(theme.border).rounded(px(6.0))
                .child(div().text_size(px(12.0)).child(format!("{}    {pr} × {pc}", locale.text("resizeTable")))).child(grid);
            overlay = overlay.child(block_popup("table-size-open", left, top, picker, PopupPlacement::BelowLeft, 4, cx));
        }
        if edge_opacity > 0.0 {
            let pointer = window.mouse_position() - self.bounds?.origin;
            let insertion = |x, y| {
                let bounds = area.insertion_bounds(x, y);
                (!paused || bounds.contains(&pointer)).then(|| div().absolute().left(bounds.left()).top(bounds.top())
                    .w(bounds.size.width).h(bounds.size.height).opacity(edge_opacity))
            };
            let mut insertions = Vec::new();
            for (row, band) in area.rows.iter().enumerate().skip(1) {
                if band.is_empty() { continue; }
                for (side, x) in [left, right].into_iter().enumerate() {
                    let Some(slot) = insertion(x, band.start) else { continue; };
                    insertions.push(slot.child(button(format!("table-row-add-{row}-{side}"),
                        locale.text("insertRowBetween").replace("{from}", &row.to_string()).replace("{to}", &(row+1).to_string()),
                        ButtonPosition::Edge, Action::Edit(TableIntent::InsertRowBefore { row }), cx)));
                }
            }
            for (column, band) in area.columns.iter().enumerate().skip(1) {
                if band.is_empty() { continue; }
                for (side, y) in [top, bottom].into_iter().enumerate() {
                    let Some(slot) = insertion(band.start, y) else { continue; };
                    insertions.push(slot.child(button(format!("table-col-add-{column}-{side}"),
                        locale.text("insertColumnBetween").replace("{from}", &column.to_string()).replace("{to}", &(column+1).to_string()),
                        ButtonPosition::Edge, Action::Edit(TableIntent::InsertColumn { at: column }), cx)));
                }
            }
            // 顶栏最后绘制，列插入按钮的扩展命中区不能挡住它。
            overlay = overlay.children(insertions);
        }
        let mut target = None;
        if let Zone::Handle(axis) = zone {
            let row = axis == Axis::Row;
            let bands = if row { &area.rows } else { &area.columns };
            let i = if row { cell.0 } else { cell.1 };
            let chosen = selected == Some((axis, i));
            // 矩形选区只覆盖本片。整列或断开的行不能让复制、剪切和删除指向不同范围。
            let complete = parsed.context.table_slice.as_ref().is_none_or(|s| {
                if !row { return !s.continues && s.preceding_bytes == 0; }
                !(i == 0 && s.column_offset.is_some()
                    || i+1 == rows && s.continues && !parsed.source.ends_with(['\r', '\n']))
            });
            if complete && let Some(band) = bands.get(i).filter(|r| !r.is_empty()) {
                let center = (band.start+band.end)/2.0;
                let handle = Target { axis, index: i, center };
                target = Some(handle);
                overlay = overlay.child(area.handle(handle, cx));
                if chosen && !axis.delete(i).would_empty_table(rows, columns) {
                    let (key, x, y) = if row { ("deleteTableRow", left-45.0*zoom, center) }
                        else { ("deleteTableColumn", area.column_delete_x(i), bottom+19.0*zoom) };
                    overlay = overlay.child(div().absolute().left(px(x-9.0*zoom)).top(px(y-8.0*zoom))
                        .child(button(format!("table-delete-{axis:?}-{i}"), locale.text(key).replace("{index}", &(i+1).to_string()),
                            ButtonPosition::Edge, Action::Edit(axis.delete(i)), cx)));
                }
            }
        }
        if let Some(visual) = ui.motion.handle(target, reduced || ui.drag.is_some()) {
            overlay = overlay.child(area.handle_visual(visual, target, &theme));
        }
        if ui.motion.running() { window.request_animation_frame(); }
        Some(overlay.child(toolbar).into_any_element())
    }
}
