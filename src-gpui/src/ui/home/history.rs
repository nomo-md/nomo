//! 主页上方只展示实际打开过的目录。下方文档继续使用独立的虚拟列表。
use super::*;
use crate::settings::{HOME_FOLDER_ROWS, Settings};

const ROW_HEIGHT: f32 = 70.;
const MAX_ROWS: usize = 3;
const MAX_COLUMNS: usize = 4;
const MIN_WIDTH: f32 = 164.;
const GAP: f32 = 10.;
// 给标题栏、搜索区、分隔条、文档标题和至少三行文档留出空间。
const RESERVED: f32 = 340.;

pub(super) fn recent_folders(snapshot: &Snapshot) -> Arc<[Entry]> {
    // read_entries 已按打开时间降序排列。未打开的远程根目录时间为 0。
    snapshot.folders.iter()
        .filter(|e| e.opened > 0 && !snapshot.catalog.is_archived(&e.path))
        .take(MAX_COLUMNS * MAX_ROWS)
        .cloned().collect()
}

#[derive(Clone, Copy)]
pub(super) struct Layout {
    columns: usize,
    limit: usize,
}

impl Layout {
    fn new(width: f32, height: f32, count: usize) -> Self {
        let columns = (((width + GAP) / (MIN_WIDTH + GAP)) as usize).clamp(1, MAX_COLUMNS);
        let rows = (((height - RESERVED) / ROW_HEIGHT) as usize).clamp(1, MAX_ROWS);
        Self { columns, limit: rows.min(count.div_ceil(columns)) }
    }
}

struct Drag {
    origin: f32,
    start: f32,
    height: f32,
}

impl Drag {
    fn height_at(&self, y: f32, limit: usize) -> f32 {
        (self.start + (y - self.origin)).clamp(0., limit as f32 * ROW_HEIGHT)
    }
}

fn nearest_rows(height: f32) -> usize {
    (height / ROW_HEIGHT).round() as usize
}

pub(super) struct History {
    folders: Arc<[Entry]>,
    focus: FocusHandle,
    rows: usize,
    expanded: usize,
    limit: usize,
    drag: Option<Drag>,
}

impl History {
    pub fn new(cx: &mut Context<Home>) -> Self {
        let rows = cx.global::<Settings>().number(HOME_FOLDER_ROWS).round().clamp(0., MAX_ROWS as f64) as usize;
        Self { folders: Arc::default(), focus: cx.focus_handle(), rows, expanded: rows.max(1), limit: 0, drag: None }
    }

    pub fn update(&mut self, snapshot: &Snapshot) {
        self.folders = recent_folders(snapshot);
    }

    pub fn cancel(&mut self) {
        self.drag = None;
    }

    fn height(&self) -> f32 {
        let height = self.drag.as_ref().map_or(self.rows as f32 * ROW_HEIGHT, |d| d.height);
        height.min(self.limit as f32 * ROW_HEIGHT)
    }

    fn set_rows(&mut self, rows: usize, cx: &mut Context<Home>) {
        self.cancel();
        if rows > 0 { self.expanded = rows; }
        if self.rows != rows {
            self.rows = rows;
            Settings::set(cx, HOME_FOLDER_ROWS, serde_json::json!(rows));
        }
        cx.notify();
    }

    fn toggle(&mut self, cx: &mut Context<Home>) {
        self.set_rows(if self.rows == 0 { self.expanded } else { 0 }, cx);
    }

    fn track(&mut self, y: f32, released: bool, cx: &mut Context<Home>) {
        let Some(drag) = &mut self.drag else { return; };
        let height = drag.height_at(y, self.limit);
        if released {
            // 直接使用抬起坐标，快速划过时最后一个 move 可能尚未送达。
            if height == drag.start {
                self.cancel();
                cx.notify();
            } else {
                self.set_rows(nearest_rows(height), cx);
            }
        } else if height != drag.height {
            drag.height = height;
            cx.notify();
        }
    }
}

impl Home {
    pub(super) fn history_layout(&mut self, width: f32, window: &Window) -> Option<Layout> {
        if self.page() != Page::Recent { return None; }
        let history = &mut self.views.history;
        let layout = Layout::new(width, f32::from(window.viewport_size().height), history.folders.len());
        history.limit = layout.limit;
        if layout.limit == 0 || !window.is_window_active() { history.cancel(); }
        let count = ((history.height() / ROW_HEIGHT).ceil() as usize * layout.columns).min(history.folders.len());
        let visible = &history.folders[..count];
        self.card_motion.retain(|path, motion| motion.folder.is_none() || visible.iter().any(|e| e.path == path.as_ref()));
        (layout.limit > 0).then_some(layout)
    }

    pub(super) fn history_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.page() != Page::Recent { return false; }
        let h = &mut self.views.history;
        if h.folders.is_empty() || !h.focus.is_focused(window) { return false; }
        let current = h.rows.min(h.limit);
        match key {
            "up" => h.set_rows(current.saturating_sub(1), cx),
            "down" => h.set_rows((current + 1).min(h.limit), cx),
            "home" => h.set_rows(0, cx),
            "end" => h.set_rows(h.limit, cx),
            "enter" => h.toggle(cx),
            "escape" => {
                h.cancel();
                self.focus.focus(window, cx);
                cx.notify();
            }
            _ => return false,
        }
        true
    }

    pub(super) fn history_title(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let folded = self.views.history.rows == 0;
        div().id("recent-folders").flex().items_center().min_w_0().gap(px(8.)).h(px(30.)).cursor_pointer()
            .text_size(px(17.)).font_weight(FontWeight::SEMIBOLD).opacity(self.title_opacity)
            .child(div().min_w_0().truncate().child(ToolbarLocale::current(cx).app_text("home.recentFolders")))
            .child(icon(if folded { IconName::ChevronRight } else { IconName::ChevronDown }, 14., theme.muted))
            .on_click(cx.listener(|home, _, _, cx| home.views.history.toggle(cx)))
    }

    fn history_item(&mut self, entry: &Entry, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let (tile, pose, star) = self.folder_button(&entry.path, theme, cx);
        let label = div().min_w_0().flex().flex_col().gap(px(2.))
            .child(div().truncate().text_size(px(14.)).line_height(px(20.)).font_weight(FontWeight::SEMIBOLD)
                .child(entry_name(&entry.path)))
            .child(div().truncate().text_size(px(12.)).line_height(px(17.)).text_color(theme.muted)
                .child(layout::age(entry.opened, ToolbarLocale::current(cx))));
        tile.flex_1().min_w_0().h(px(ROW_HEIGHT - 6.)).rounded(px(8.))
            .flex().items_center().gap(px(12.)).pl(px(7.)).pr(px(document_card::FAVORITE_SIZE))
            .hover(|style| style.bg(theme.hover))
            .child(div().flex_none().child(folder_card::FolderCover::miniature(pose, theme)))
            .child(div().relative().min_w_0().child(label).children(star.map(|s| s.right(px(-document_card::FAVORITE_SIZE)).top(px(-4.)))))
            .into_any_element()
    }

    pub(super) fn folder_history(&mut self, layout: Layout, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let height = self.views.history.height();
        let entries = self.views.history.folders.clone();
        let visible = (height / ROW_HEIGHT).ceil() as usize;
        let rows = entries.chunks(layout.columns).take(visible).map(|chunk| {
            div().flex_none().w_full().h(px(ROW_HEIGHT)).flex().items_center().gap(px(GAP))
                .children(chunk.iter().map(|entry| self.history_item(entry, theme, cx)))
                .children((chunk.len()..layout.columns).map(|_| div().flex_1().min_w_0()))
        });
        div().w_full().mt(px(6.)).flex().flex_col().flex_none()
            .child(div().w_full().flex_none().h(px(height)).overflow_hidden().flex().flex_col().children(rows))
            .child(self.history_divider(theme, cx))
    }

    fn history_divider(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let h = &self.views.history;
        let resizing = h.drag.is_some();
        let locale = ToolbarLocale::current(cx);
        // 在按下前就注册捕获监听。跨过卡片、列表或原始热区时不丢失移动与抬起事件。
        let weak = cx.entity().downgrade();
        let tracking = gpui::canvas(|_, _, _| (), move |_, _, window, _| {
            if resizing { window.set_window_cursor_style(gpui::CursorStyle::ResizeUpDown); }
            let moving = weak.clone();
            window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _, cx| {
                if phase != gpui::DispatchPhase::Capture { return; }
                let Some(home) = moving.upgrade() else { return; };
                if home.read(cx).views.history.drag.is_none() { return; }
                home.update(cx, |home, cx| {
                    if event.pressed_button == Some(MouseButton::Left) {
                        home.views.history.track(f32::from(event.position.y), false, cx);
                    } else {
                        home.views.history.cancel();
                        cx.notify();
                    }
                });
                cx.stop_propagation();
            });
            window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, _, cx| {
                if phase != gpui::DispatchPhase::Capture || event.button != MouseButton::Left { return; }
                let _ = weak.update(cx, |home, cx| home.views.history.track(f32::from(event.position.y), true, cx));
            });
        }).absolute().inset_0();
        let hint = h.drag.as_ref().filter(|d| d.start != d.height).map(|_| {
            let rows = nearest_rows(h.height());
            let text = if rows == 0 { locale.app_text("home.foldFolders").to_owned() }
                else { locale.app_format("home.folderRows", &[("count", &rows.to_string())]) };
            div().absolute().right(px(4.)).bg(theme.surface).px(px(6.)).text_size(px(12.)).text_color(theme.accent).child(text)
        });
        let accent = theme.accent;
        div().id("folder-height").group("folder-height").w_full().h(px(26.)).flex_none().relative()
            .flex().items_center().justify_center().cursor_row_resize()
            .track_focus(&h.focus).tab_index(0)
            .when(!resizing, |el| el.tooltip(tooltip(locale.app_text("home.resizeFolders"))))
            .child(div().absolute().w_full().h(px(1.)).bg(if resizing { accent } else { theme.workspace_edge })
                .group_hover("folder-height", move |s| s.bg(accent)))
            .child(div().relative().px(px(4.)).bg(theme.surface)
                .child(div().w(px(32.)).h(px(4.)).rounded_full()
                    .bg(if resizing { accent } else { theme.muted.opacity(0.4) })
                    .group_hover("folder-height", move |s| s.bg(accent))))
            .children(hint).child(tracking)
            .on_mouse_down(MouseButton::Left, cx.listener(|home, event: &gpui::MouseDownEvent, window, cx| {
                let h = &mut home.views.history;
                window.focus(&h.focus, cx);
                if event.click_count == 2 {
                    h.set_rows(1, cx);
                } else {
                    let start = h.height();
                    h.drag = Some(Drag { origin: f32::from(event.position.y), start, height: start });
                    cx.notify();
                }
                cx.stop_propagation();
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_excludes_archives_and_unopened_roots_and_stops_after_twelve() {
        let mut snapshot = Snapshot::default();
        let entry = |i: u64| Entry { path: format!("folder-{i}").into(), opened: i, revision: 0 };
        snapshot.folders = std::iter::once(entry(0)).chain((1..=16).rev().map(entry)).collect();
        snapshot.catalog.roots.extend(snapshot.folders.iter().map(|e| e.path.clone()));
        snapshot.catalog.archives.insert(entry(16).path, 10);
        let history = recent_folders(&snapshot);
        assert_eq!(history.len(), 12);
        assert_eq!(history[0].opened, 15);
        assert_eq!(history[11].opened, 4);
        snapshot.folders.truncate(2);
        assert!(recent_folders(&snapshot).is_empty());
    }

    #[test]
    fn four_across_with_no_extra_empty_rows_or_squeezed_documents() {
        for (width, columns) in [(958., 4), (715., 4), (650., 3), (410., 2), (294., 1)] {
            assert_eq!(Layout::new(width, 820., 12).columns, columns);
        }
        assert_eq!(Layout::new(958., 820., 0).limit, 0);
        assert_eq!(Layout::new(958., 820., 4).limit, 1);
        assert_eq!(Layout::new(958., 820., 5).limit, 2);
        assert_eq!(Layout::new(958., 820., 12).limit, 3);
        assert_eq!(Layout::new(958., 510., 12).limit, 2);
        assert_eq!(Layout::new(958., 420., 12).limit, 1);
    }

    #[test]
    fn drag_preserves_grab_offset_until_release_and_recovers_after_hitting_limits() {
        let d = Drag { origin: 231.5, start: 70., height: 70. };
        for (y, height) in [(230.5, 69.), (249., 87.5), (271., 109.5), (450., 210.), (12., 0.), (234., 72.5)] {
            assert_eq!(d.height_at(y, 3), height);
        }
        assert_eq!(nearest_rows(d.height_at(196., 3)), 0);
        assert_eq!(nearest_rows(d.height_at(266., 3)), 1);
        assert_eq!(nearest_rows(d.height_at(266.5, 3)), 2);
        assert_eq!(nearest_rows(d.height_at(500., 2)), 2);
    }
}
