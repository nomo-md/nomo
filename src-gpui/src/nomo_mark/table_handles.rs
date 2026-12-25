//! 表格手柄只记当前窗口内的逻辑行列和布局坐标。悬停不修改宿主的光标和选区。
use super::*;
use super::table_controls::Axis;
use super::table_motion::{TableMotion, Target};
use crate::nomo_mark::table::TableIntent;
use crate::ui::{components::tooltip, toolbar_i18n::ToolbarLocale};
use crate::markdown::render::TABLE_TOOLBAR_SPACE;

#[derive(Default)]
pub(super) struct TableUi {
    pub hover: Option<Hit>,
    pub area: Option<Area>,
    pub drag: Option<Press>,
    pub motion: TableMotion,
    // 淡出期间只保留上一帧的几何，不让旧表格参与命中或编辑。
    pub fading: Option<Box<Area>>,
    paused_at: Option<Point<Pixels>>,
}

impl TableUi {
    pub fn pause(&mut self, position: Point<Pixels>) {
        if self.drag.is_none() {
            self.paused_at = Some(position);
            self.hover = None;
        }
    }

    pub fn paused(&self) -> bool { self.paused_at.is_some() }

    // 只有真实移动能恢复悬停。排版、滚动和同坐标的鼠标事件都不能解除。
    fn resume_on_move(&mut self, position: Point<Pixels>) -> bool {
        if self.paused_at.is_none_or(|at| at == position) { return false; }
        self.paused_at = None;
        self.fading = None;
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Zone { Body, Handle(Axis), Toolbar }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Hit {
    pub zone: Zone,
    pub table: usize,
    pub row: usize,
    pub column: usize,
}

pub(super) struct Area {
    pub source: Range<usize>,
    pub rows: Vec<Range<f32>>,
    pub columns: Vec<Range<f32>>,
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
    pub zoom: f32,
    pub available: f32,
    pub header: bool,
    pub movable: bool,
    pub hit: Hit,
    pub selected: Option<(Axis, usize)>,
}

pub(super) struct Press {
    identity: WindowIdentity,
    axis: Axis,
    from: usize,
    start: Point<Pixels>,
    pub moving: bool,
    to: Option<usize>,
}

impl Axis {
    pub(super) fn delete(self, index: usize) -> TableIntent {
        match self {
            Self::Row => TableIntent::DeleteRow { row: index },
            Self::Column => TableIntent::DeleteColumn { column: index },
        }
    }
    fn index(self, (row, column): (usize, usize)) -> usize {
        match self { Self::Row => row, Self::Column => column }
    }
}

impl Area {
    // 宽度包含按钮、分隔线、间距、内边距和边框，均为未缩放的逻辑像素。
    const FULL_WIDTH: f32 = 383.0;
    const SHORT_WIDTH: f32 = 190.0;
    pub(super) const BAR_HEIGHT: f32 = 38.0;
    const HANDLE_INSET: f32 = 17.0;
    const INSERT_SIZE: f32 = 24.0;

    pub(super) fn insertion_bounds(&self, x: f32, y: f32) -> Bounds<Pixels> {
        let side = px(Self::INSERT_SIZE * self.zoom);
        Bounds::centered_at(point(px(x), px(y)), size(side, side))
    }

    pub(super) fn compact(&self) -> bool {
        self.hit.zone != Zone::Toolbar && self.right - self.left < Self::FULL_WIDTH * self.zoom
    }

    pub(super) fn bar_width_at(&self, expansion: f32) -> f32 {
        let width = Self::SHORT_WIDTH + (Self::FULL_WIDTH - Self::SHORT_WIDTH) * expansion;
        (width * self.zoom).min(self.available)
    }

    // 鼠标可以比展开动画更快到达最右侧，保持范围始终按目标宽度计算。
    fn bar_width(&self) -> f32 {
        self.bar_width_at(if self.compact() { 0.0 } else { 1.0 })
    }

    // 在左下角只显示距离更近的一个手柄。插入位置继续交给原分隔线按钮。
    fn handle_zone(&self, x: f32, y: f32, hit: Hit, snap: impl Fn(Point<Pixels>) -> Point<Pixels>) -> Zone {
        let z = self.zoom;
        let dx = (x - self.left) / z;
        let dy = (self.bottom - y) / z;
        let row = (-30.0..=Self::HANDLE_INSET).contains(&dx) && y >= self.top && y < self.bottom;
        let column = (-27.0..=Self::HANDLE_INSET).contains(&dy) && x >= self.left && x < self.right;
        let (axis, index) = if row && (!column || dx < dy) {
            (Axis::Row, hit.row)
        } else if column {
            (Axis::Column, hit.column)
        } else { return Zone::Body; };
        let bands = self.bands(axis);
        let Some(band) = bands.get(index) else { return Zone::Body; };
        let over_insert = |line| {
            let bounds = match axis {
                Axis::Row => self.insertion_bounds(self.left, line),
                Axis::Column => self.insertion_bounds(line, self.bottom),
            };
            // GPUI 分别将布局的两角对齐物理像素，避免非整数缩放下边缘差一像素。
            Bounds::from_corners(snap(bounds.origin), snap(bounds.bottom_right())).contains(&point(px(x), px(y)))
        };
        if index > 0 && over_insert(band.start) || index + 1 < bands.len() && over_insert(band.end) {
            return Zone::Body;
        }
        Zone::Handle(axis)
    }

    fn bands(&self, axis: Axis) -> &[Range<f32>] {
        match axis { Axis::Row => &self.rows, Axis::Column => &self.columns }
    }

    fn movable(&self, axis: Axis, index: usize) -> bool {
        let first = usize::from(axis == Axis::Row && self.header);
        self.movable && index >= first && self.bands(axis).len() > first + 1
    }

    // 表尾到下段正文只有一行间距。减号与手柄并排，避免向下覆盖下段。
    pub(super) fn column_delete_x(&self, index: usize) -> f32 {
        let band = &self.columns[index];
        let center = (band.start + band.end) / 2.0;
        if index > 0 && self.right-center < 38.0*self.zoom { center-28.0*self.zoom }
        else { center+28.0*self.zoom }
    }

    // 经过表格与按钮之间的空白时保留原目标。工具栏可比表格宽，移动到它时不能改列。
    fn edge_hit_with_snap(&self, x: f32, y: f32, snap: impl Fn(Point<Pixels>) -> Point<Pixels>) -> Option<Hit> {
        let mut hit = Hit { zone: Zone::Body, ..self.hit };
        let z = self.zoom;
        if let Some((Axis::Row, i)) = self.selected
            && let Some(band) = self.rows.get(i).filter(|r| !r.is_empty())
            && x >= self.left-55.0*z && x < self.left-18.0*z
            && (y - (band.start+band.end)/2.0).abs() <= 13.0*z {
            return Some(Hit { row: i, zone: Zone::Handle(Axis::Row), ..hit });
        }
        if let Some((Axis::Column, i)) = self.selected
            && self.columns.get(i).is_some_and(|r| !r.is_empty())
            && (y - self.bottom - 19.0*z).abs() <= 9.0*z && (x - self.column_delete_x(i)).abs() <= 10.0*z {
            return Some(Hit { column: i, zone: Zone::Handle(Axis::Column), ..hit });
        }
        let insert_half = Self::INSERT_SIZE * z / 2.0;
        let bar_top = self.top - TABLE_TOOLBAR_SPACE * z;
        if y < self.top && y >= bar_top {
            if x >= self.left && x < self.left + self.bar_width() && y < bar_top + Self::BAR_HEIGHT*z {
                return Some(Hit { zone: Zone::Toolbar, ..hit });
            }
            // 过渡空隙与表格上沿的加号保留悬停，但不会触发短条展开。
            return (x >= self.left - insert_half && x < self.right + insert_half).then_some(hit);
        }
        if x < self.left - 30.0*z || x >= self.right + insert_half || y < self.top || y > self.bottom + 27.0*z {
            return None;
        }
        if y < self.bottom && !self.rows.get(hit.row).is_some_and(|r| r.contains(&y))
            && let Some(row) = self.rows.iter().position(|r| r.contains(&y)) { hit.row = row; }
        if x >= self.left && x < self.right && !self.columns.get(hit.column).is_some_and(|r| r.contains(&x))
            && let Some(col) = self.columns.iter().position(|r| r.contains(&x)) { hit.column = col; }
        hit.zone = self.handle_zone(x, y, hit, snap);
        Some(hit)
    }

    fn destination(&self, axis: Axis, from: usize, x: f32, y: f32) -> Option<usize> {
        if !self.movable(axis, from) || x < self.left - 40.0*self.zoom || x > self.right + 12.0*self.zoom
            || y < self.top - 12.0*self.zoom || y > self.bottom + 38.0*self.zoom { return None; }
        let pos = if axis == Axis::Row { y } else { x };
        let mut slot = None;
        for (index, band) in self.bands(axis).iter().enumerate() {
            if band.is_empty() { continue; }
            if pos < (band.start + band.end) / 2.0 {
                slot = Some(index);
                break;
            }
            slot = Some(index + 1);
        }
        let slot = slot?.max(usize::from(axis == Axis::Row && self.header));
        let to = if slot > from { slot - 1 } else { slot };
        (to != from && !self.bands(axis).get(to)?.is_empty()).then_some(to)
    }

    pub(super) fn drag_overlay(&self, press: &Press, theme: &Theme) -> gpui::Div {
        let rect = |band: &Range<f32>, color| {
            let (x, y, w, h) = match press.axis {
                Axis::Row => (self.left, band.start, self.right-self.left, band.end-band.start),
                Axis::Column => (band.start, self.top, band.end-band.start, self.bottom-self.top),
            };
            div().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h)).bg(color)
        };
        let bands = self.bands(press.axis);
        let mut overlay = div().absolute().top_0().left_0();
        if let Some(band) = bands.get(press.from) {
            overlay = overlay.child(rect(band, theme.accent.opacity(0.13)));
        }
        if let Some(to) = press.to && let Some(band) = bands.get(to) {
            let pos = if to < press.from { band.start } else { band.end };
            overlay = overlay.child(rect(&(pos-self.zoom..pos+self.zoom), theme.accent_strong));
        }
        overlay
    }

    fn handle_bounds(&self, axis: Axis, center: f32) -> Bounds<Pixels> {
        let z = self.zoom;
        let (x, y, w, h) = match axis {
            Axis::Row => (self.left-20.0*z, center, 18.0, 26.0),
            Axis::Column => (center, self.bottom+19.0*z, 34.0, 16.0),
        };
        Bounds::new(point(px(x-w*z/2.0), px(y-h*z/2.0)), size(px(w*z), px(h*z)))
    }

    // 短条本身不注册鼠标事件，经过其他行列或加号时不挡住它们。
    pub(super) fn handle_visual(&self, visual: (Axis, f32, f32), target: Option<Target>, theme: &Theme) -> impl IntoElement + use<> {
        let (axis, center, opacity) = visual;
        let z = self.zoom;
        let (w,h) = if axis == Axis::Row { (6.0,24.0) } else { (30.0,6.0) };
        let center = self.handle_bounds(axis, center).center();
        let hit = target.map(|t| self.handle_bounds(t.axis, t.center));
        let selected = target.is_some_and(|t| self.selected == Some((t.axis, t.index)));
        let (active, idle) = (theme.accent_strong, theme.muted.opacity(0.48));
        let origin = center - point(px(w*z/2.0), px(h*z/2.0));
        gpui::canvas(|_, _, _| (), move |bounds, _, window, _| {
            let pointer = window.mouse_position() - bounds.origin + origin;
            let hovered = hit.is_some_and(|rect| rect.contains(&pointer));
            let color = if selected || hovered { active } else { idle };
            window.paint_quad(gpui::fill(bounds, color.opacity(opacity)).corner_radii(px(3.0*z)));
        }).absolute().left(origin.x).top(origin.y).w(px(w*z)).h(px(h*z))
    }

    pub(super) fn handle(&self, target: Target, cx: &mut Context<NomoMark>) -> gpui::Stateful<gpui::Div> {
        let Target { axis, index, center } = target;
        let bounds = self.handle_bounds(axis, center);
        let (name, key) = match axis {
            Axis::Row => ("table-row-handle", "selectTableRow"),
            Axis::Column => ("table-column-handle", "selectTableColumn"),
        };
        let movable = self.movable(axis, index);
        let locale = ToolbarLocale::current(cx);
        let mut label = locale.text(key).replace("{index}", &(index+1).to_string());
        if movable { label.push_str(" · "); label.push_str(locale.text("dragTableAxis")); }
        let table = self.source.start;
        div().id((name, index)).absolute().left(bounds.left()).top(bounds.top()).w(bounds.size.width).h(bounds.size.height)
            .tooltip(tooltip(label)).on_hover(|_, window, _| window.refresh())
            .cursor(if movable { CursorStyle::OpenHand } else { CursorStyle::PointingHand })
            .on_mouse_down(MouseButton::Left, cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                if !view.table_ready(table) || view.table_ui.as_ref().is_some_and(|ui| ui.paused()) { return; }
                cx.stop_propagation();
                window.prevent_default();
                window.focus(&view.focus, cx);
                let identity = view.host.parsed.identity.clone();
                if let Some(ui) = &mut view.table_ui {
                    ui.drag = Some(Press { identity, axis, from: index, start: event.position, moving: false, to: None });
                }
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                if !view.table_ready(table) || view.table_ui.as_ref().is_some_and(|ui| ui.paused()) { return; }
                cx.stop_propagation();
                window.prevent_default();
                if view.select_table_axis(axis, index, false, cx) {
                    view.open_table_handle_menu(event.position, window, cx);
                }
            }))
    }
}

// 鼠标也可以从正文侧边直接进入手柄。优先命中真实格子，未命中时才用外侧留白。
fn cell_at(layout: &BlockLayout, x: f32, y: f32, zoom: f32) -> Option<Hit> {
    let mut nearby = None;
    let inside = |l: f32, t: f32, w: f32, h: f32| x >= l && x < l+w && y >= t && y < t+h;
    let gutter = |l: f32, t: f32, w: f32, h: f32| {
        if x >= l-30.0*zoom && x < l && y >= t && y < t+h { Some(Axis::Row) }
        else if y >= t+h && y <= t+h+27.0*zoom && x >= l && x < l+w { Some(Axis::Column) }
        else { None }
    };
    for item in &layout.items {
        let (l, t, w, h, table, row, column) = match item {
            DisplayItem::TableCell { x, y, w, h, table, row, column, .. } => (*x, *y, *w, *h, *table, *row, *column),
            DisplayItem::ImplicitTableCell { x, y, w, h, table, row, cell, .. } => (*x, *y, *w, *h, *table, *row, cell.column),
            DisplayItem::Horizontal { x: l, y: t, w, h, layout, offset, .. } => {
                if (inside(*l,*t,*w,*h) || gutter(*l,*t,*w,*h).is_some())
                    && let Some(hit) = cell_at(layout, (x-l).max(0.0)+offset.get(), y-t, zoom) {
                    if inside(*l,*t,*w,*h) { return Some(hit); }
                    nearby = Some(hit);
                }
                continue;
            }
            _ => continue,
        };
        if inside(l,t,w,h) { return Some(Hit { zone: Zone::Body, table, row, column }); }
        if let Some(axis) = gutter(l,t,w,h) {
            nearby = Some(Hit { zone: Zone::Handle(axis), table, row, column });
        }
    }
    nearby
}

impl NomoMark {
    pub(super) fn table_ready(&self, table: usize) -> bool {
        self.host.presentation == Presentation::Editable && !self.host.editing_locked()
            && !self.host.interaction.protected() && self.object.is_none()
            && self.table_ui.as_ref().and_then(|ui| ui.area.as_ref()).is_some_and(|area| area.source.start == table)
    }

    pub(super) fn table_handle_pressed(&self) -> bool {
        self.table_ui.as_ref().is_some_and(|ui| ui.drag.is_some())
    }

    pub(super) fn watch_table_pointer(&self, view: gpui::WeakEntity<Self>, window: &mut Window) {
        let owner = view.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != gpui::DispatchPhase::Capture { return; }
            let _ = owner.update(cx, |v, cx| {
                if v.table_handle_pressed() {
                    v.track_table_drag(event.position, cx);
                    cx.stop_propagation();
                } else if event.pressed_button.is_none() {
                    if v.table_ui.as_mut().is_some_and(|ui| ui.resume_on_move(event.position)) {
                        cx.notify();
                    }
                    v.update_table_hover(event.position, window, cx);
                }
            });
        });
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase != gpui::DispatchPhase::Capture || event.button != MouseButton::Left { return; }
            let _ = view.update(cx, |v, cx| {
                if v.table_handle_pressed() {
                    cx.stop_propagation();
                    v.track_table_drag(event.position, cx);
                    v.finish_table_drag(cx);
                }
            });
        });
    }

    pub(super) fn update_table_hover(&mut self, position: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let Some(ui) = &self.table_ui else { return; };
        if ui.drag.is_some() {
            if !window.is_window_active() { self.end_drag(); cx.notify(); }
            return;
        }
        if ui.paused() || self.table_size_picker || self.context_menu.is_some() { return; }
        let hit = self.content_bounds().and_then(|bounds| {
            if !window.is_window_hovered() || !window.is_window_active() { return None; }
            let x = f32::from(position.x - bounds.left());
            let y = f32::from(position.y - bounds.top());
            if let Some(area) = &ui.area
                && let Some(next) = area.edge_hit_with_snap(x, y, |p| window.pixel_snap_point(p)) {
                return Some(next);
            }
            let zoom = cx.global::<Settings>().metrics().zoom;
            let visible = self.visible_bounds?;
            if visible.size.width <= px(0.0) || visible.size.height <= px(0.0)
                || position.x < visible.left()-px(30.0*zoom) || position.x > visible.right()
                || position.y < visible.top() || position.y > visible.bottom()+px(27.0*zoom) { return None; }
            cell_at(self.layout.as_ref()?, x, y, zoom)
        });
        if hit != ui.hover && let Some(ui) = &mut self.table_ui {
            ui.hover = hit;
            cx.notify();
        }
    }

    fn track_table_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(bounds) = self.content_bounds() else { return; };
        let Some(ui) = &mut self.table_ui else { return; };
        let (Some(press), Some(area)) = (&mut ui.drag, &ui.area) else { return; };
        if !press.moving && f32::from(position.x - press.start.x).hypot(f32::from(position.y - press.start.y)) < 5.0*area.zoom { return; }
        let to = area.destination(press.axis, press.from, f32::from(position.x - bounds.left()), f32::from(position.y - bounds.top()));
        if !press.moving || press.to != to {
            press.moving = true;
            press.to = to;
            cx.notify();
        }
    }

    fn finish_table_drag(&mut self, cx: &mut Context<Self>) {
        let Some(ui) = &mut self.table_ui else { return; };
        let Some(press) = ui.drag.take() else { return; };
        cx.notify();
        let Some(area) = &ui.area else { return; };
        let source = area.source.clone();
        let cell = (area.hit.row, area.hit.column);
        if press.identity != self.host.parsed.identity || !self.table_ready(source.start) { return; }
        let from = press.from;
        if !press.moving {
            self.select_table_axis(press.axis, from, true, cx);
        } else if let Some(to) = press.to && self.focus_table(&source, cell, cx) {
            self.table_command(match press.axis {
                Axis::Row => TableIntent::MoveRow { from, to },
                Axis::Column => TableIntent::MoveColumn { from, to },
            }, cx);
        }
    }

    // 只有实际操作才接管光标。鼠标移到另一张表时，原选区和滚动位置均保持不变。
    pub(super) fn focus_table(&mut self, source: &Range<usize>, cell: (usize, usize), cx: &mut Context<Self>) -> bool {
        let Some(at) = self.context_table_cell(source, cell.0, cell.1) else { return false; };
        let byte = self.host.parsed.identity.from_byte + at as u64;
        self.select_with_reveal(DocumentSelection::caret(byte), false, None, cx);
        self.host.selection.head_byte == byte
    }

    pub(super) fn selected_axis(&self, table: usize) -> Option<(Axis, usize)> {
        let s = self.cell_selection.as_ref()?;
        let axis = s.axis?;
        (s.table == table && s.identity == self.host.parsed.identity).then_some((axis, axis.index(s.anchor)))
    }

    fn select_table_axis(&mut self, axis: Axis, index: usize, toggle: bool, cx: &mut Context<Self>) -> bool {
        let Some(area) = self.table_ui.as_ref().and_then(|ui| ui.area.as_ref()) else { return false; };
        let source = area.source.clone();
        if toggle && self.selected_axis(source.start) == Some((axis, index)) {
            self.cell_selection = None;
            cx.notify();
            return false;
        }
        let (anchor, head) = match axis {
            Axis::Row => ((index, 0), (index, area.columns.len()-1)),
            Axis::Column => ((0, index), (area.rows.len()-1, index)),
        };
        if !self.focus_table(&source, anchor, cx) { return false; }
        self.cell_selection = Some(table_clipboard::CellSelection {
            identity: self.host.parsed.identity.clone(), table: source.start, axis: Some(axis), anchor, head,
        });
        cx.notify();
        true
    }

    pub(super) fn delete_selected_axis(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(s) = self.cell_selection.as_ref() else { return false; };
        let Some((axis, index)) = self.selected_axis(s.table) else { return false; };
        if !self.host.interaction.protected() { self.table_command(axis.delete(index), cx); }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Area {
        fn edge_hit(&self, x: f32, y: f32) -> Option<Hit> {
            self.edge_hit_with_snap(x, y, std::convert::identity)
        }
    }

    fn area() -> Area {
        Area {
            source: 10..180, left: 100.0, right: 320.0, top: 70.0, bottom: 200.0,
            rows: vec![70.0..110.0, 110.0..160.0, 160.0..200.0],
            columns: vec![100.0..160.0, 160.0..245.0, 245.0..320.0],
            zoom: 1.0, available: 500.0, header: true, movable: true, selected: None,
            hit: Hit { table: 10, row: 2, column: 1, zone: Zone::Body },
        }
    }

    #[test]
    fn table_hover_waits_for_a_real_pointer_move_after_typing() {
        let pointer = point(px(110.0), px(120.0));
        let mut ui = TableUi { hover: Some(area().hit), ..Default::default() };
        ui.pause(pointer);
        assert!(ui.hover.is_none());
        assert!(ui.paused());
        ui.pause(pointer);
        assert!(!ui.resume_on_move(pointer));
        assert!(ui.paused());
        assert!(ui.resume_on_move(pointer + point(px(1.0), px(0.0))));
        assert!(!ui.paused());
    }

    #[test]
    fn table_hover_keeps_target_across_toolbar_and_handle_gaps() {
        let mut area = area();
        let hit = area.hit;
        assert_eq!(area.edge_hit(474.0, 44.0), None);
        area.hit = area.edge_hit(180.0, 44.0).unwrap();
        assert_eq!(area.edge_hit(474.0, 44.0), Some(Hit { zone: Zone::Toolbar, ..hit }));
        assert_eq!(area.edge_hit(220.0, 68.0), Some(hit));
        assert_eq!(area.edge_hit(80.0, 140.0), Some(Hit { row: 1, zone: Zone::Handle(Axis::Row), ..hit }));
        assert_eq!(area.edge_hit(305.0, 219.0), Some(Hit { column: 2, zone: Zone::Handle(Axis::Column), ..hit }));
        assert_eq!(area.edge_hit(480.0, 130.0), None);
        assert_eq!(area.edge_hit(180.0, 245.0), None);
    }

    #[test]
    fn table_toolbar_fits_by_rendered_width_including_zoom_and_available_space() {
        let mut a = area();
        assert!(a.compact());
        assert_eq!(a.bar_width(), 190.0);
        assert_eq!(a.bar_width_at(0.5), 286.5);
        a.hit = a.edge_hit(210.0, 42.0).unwrap();
        assert!(!a.compact());
        assert_eq!(a.bar_width(), 383.0);
        a.hit = a.edge_hit(470.0, 42.0).unwrap();
        assert_eq!(a.hit.zone, Zone::Toolbar);
        a.hit = a.edge_hit(210.0, 130.0).unwrap();
        assert!(a.compact());
        a.right = a.left + 383.0;
        assert!(!a.compact());
        a.zoom = 1.5;
        assert!(a.compact());
        assert_eq!(a.bar_width(), 285.0);
        a.right = a.left + 383.0*a.zoom;
        assert!(!a.compact());
        assert_eq!(a.bar_width(), a.available);
    }

    #[test]
    fn table_hover_in_same_cell_only_reveals_nearest_handle_and_spares_insertions() {
        let a = area();
        let zone = |x,y| a.edge_hit(x,y).unwrap().zone;
        assert_eq!(zone(135.0, 130.0), Zone::Body);
        assert_eq!(zone(112.0, 130.0), Zone::Handle(Axis::Row));
        assert_eq!(zone(80.0, 130.0), Zone::Handle(Axis::Row));
        assert_eq!(zone(135.0, 180.0), Zone::Body);
        assert_eq!(zone(135.0, 190.0), Zone::Handle(Axis::Column));
        assert_eq!(zone(135.0, 219.0), Zone::Handle(Axis::Column));
        assert_eq!(zone(104.0, 187.0), Zone::Handle(Axis::Row));
        assert_eq!(zone(113.0, 196.0), Zone::Handle(Axis::Column));
        for (x,y) in [(100.0,110.0),(320.0,160.0),(160.0,70.0),(245.0,200.0)] {
            assert_eq!(zone(x,y), Zone::Body);
        }
    }

    #[test]
    fn table_insert_hitboxes_and_handles_share_the_same_boundary_at_each_zoom() {
        let mut a = area();
        for zoom in [1.0, 1.25, 1.5] {
            a.zoom = zoom;
            let half = 12.0 * zoom;
            for (x, y) in [(a.left, 110.0), (a.right, 110.0), (160.0, a.top), (160.0, a.bottom)] {
                let bounds = a.insertion_bounds(x, y);
                assert_eq!(bounds.origin, point(px(x - half), px(y - half)));
                assert_eq!(bounds.bottom_right(), point(px(x + half), px(y + half)));
            }
            // 与 GPUI 的矩形一致，左上边界算在加号内，右下边界交还手柄。
            let zone = |x, y| a.edge_hit(x, y).unwrap().zone;
            for offset in [-half, half - 1.0] {
                assert_eq!(zone(a.left, 110.0 + offset), Zone::Body);
                assert_eq!(zone(160.0 + offset, a.bottom), Zone::Body);
                assert_eq!(zone(a.left + offset, 110.0), Zone::Body);
                assert_eq!(zone(160.0, a.bottom + offset), Zone::Body);
            }
            for offset in [-half - 1.0, half] {
                assert_eq!(zone(a.left, 110.0 + offset), Zone::Handle(Axis::Row));
                assert_eq!(zone(160.0 + offset, a.bottom), Zone::Handle(Axis::Column));
                assert_eq!(zone(a.left + offset, 110.0), Zone::Handle(Axis::Row));
                assert_eq!(zone(160.0, a.bottom + offset), Zone::Handle(Axis::Column));
            }
        }
    }

    #[test]
    fn table_insert_avoidance_follows_the_rendered_pixel_edges() {
        let mut a = area();
        a.left = 100.25;
        let zone = |x| a.edge_hit_with_snap(x, 110.0, |p| p.map(|v| px(f32::from(v).round()))).unwrap().zone;
        assert_eq!(zone(88.0), Zone::Body);
        assert_eq!(zone(112.0), Zone::Handle(Axis::Row));
    }

    #[test]
    fn table_hover_can_enter_directly_from_left_or_below_without_stealing_a_real_cell() {
        let layout = BlockLayout { height: 160.0, items: (0..2).map(|row| DisplayItem::TableCell {
            x: 0.0, y: row as f32 * 40.0, w: 80.0, h: 40.0, table: 5, row, column: 0,
            rowspan: 1, colspan: 1, source: 7..10,
        }).collect() };
        let at = |x,y| cell_at(&layout, x, y, 1.0).map(|h| (h.zone,h.row));
        assert_eq!(at(-20.0,20.0), Some((Zone::Handle(Axis::Row),0)));
        assert_eq!(at(40.0,59.0), Some((Zone::Body,1)));
        assert_eq!(at(40.0,99.0), Some((Zone::Handle(Axis::Column),1)));
        assert_eq!(at(40.0,115.0), None);
    }

    #[test]
    fn table_handle_delete_stays_with_selected_column_and_clear_of_next_paragraph() {
        let mut a = area();
        a.selected = Some((Axis::Column, 2));
        a.columns[1].end = 280.0;
        a.columns[2].start = 280.0;
        let x = a.column_delete_x(2);
        assert!(x < 280.0);
        assert_eq!(a.edge_hit(x, 219.0).unwrap().column, 2);
        assert_eq!(a.edge_hit(x, 234.0), None);
    }

    #[test]
    fn table_handle_drop_uses_midpoints_and_excludes_header_and_outside() {
        let a = area();
        assert_eq!(a.destination(Axis::Row, 0, 80.0, 185.0), None);
        assert_eq!(a.destination(Axis::Row, 2, 80.0, 90.0), Some(1));
        assert_eq!(a.destination(Axis::Row, 1, 80.0, 175.0), None);
        assert_eq!(a.destination(Axis::Row, 1, 80.0, 185.0), Some(2));
        assert_eq!(a.destination(Axis::Row, 2, 15.0, 90.0), None);
        assert_eq!(a.destination(Axis::Column, 0, 305.0, 219.0), Some(2));
        assert_eq!(a.destination(Axis::Column, 2, 112.0, 219.0), Some(0));
        assert_eq!(a.destination(Axis::Column, 2, 112.0, 275.0), None);
    }

    #[test]
    fn table_handle_drop_cannot_skip_into_clipped_columns_or_merged_grid() {
        let mut a = area();
        a.columns[0] = 0.0..0.0;
        assert_eq!(a.destination(Axis::Column, 2, 102.0, 219.0), Some(1));
        a.movable = false;
        assert_eq!(a.destination(Axis::Column, 2, 102.0, 219.0), None);
        assert_eq!(a.destination(Axis::Row, 1, 80.0, 185.0), None);
    }
}
