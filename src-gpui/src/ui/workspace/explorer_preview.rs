//! 文件树只保留鼠标当前指向的一个摘要。虚拟行复用、滚动和切换文档时不复用旧结果。
use super::*;
use crate::ui::file_tree::{Entry, Row};
use gpui::{AvailableSpace, Pixels, point, size};
use std::sync::Arc;

pub(super) mod content;

const DWELL: Duration = Duration::from_millis(400);
const SWITCH: Duration = Duration::from_millis(100);
const FADE: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Disk,
    Document { key: u64, revision: u64, dirty: bool },
}

struct Hover {
    index: usize,
    entry: Arc<Entry>,
    scroll: Pixels,
    waiting: bool,
    source: Option<Source>,
    content: Option<content::PreviewContent>,
    // 更换目标时同时释放等待计时器或读任务，后台系统调用返回后不再投递结果。
    task: Task<()>,
}

#[derive(Default)]
pub(super) struct TreePreview {
    current: Option<Hover>,
    last_visible: Option<Instant>,
    dismissed_at: Option<gpui::Point<Pixels>>,
}

impl TreePreview {
    pub(super) fn clear(&mut self) -> bool {
        self.last_visible = None;
        self.dismissed_at = None;
        self.current.take().is_some_and(|hover| hover.content.is_some())
    }

    pub(super) fn dismiss(&mut self, position: gpui::Point<Pixels>) -> bool {
        let visible = self.clear();
        self.dismissed_at = Some(position);
        visible
    }

    // Windows 在按键释放和滚动后还可能上报同一位置的移动事件。
    pub(super) fn moved_since_dismissal(&mut self, position: gpui::Point<Pixels>) -> bool {
        if self.dismissed_at.is_some_and(|p| (p.x - position.x).abs() <= px(2.) && (p.y - position.y).abs() <= px(2.)) {
            return false;
        }
        self.dismissed_at = None;
        true
    }

    pub(super) fn leave(&mut self, path: &Path) {
        if self.current.as_ref().is_some_and(|hover| hover.entry.path == path) {
            self.end_hover(Instant::now());
        }
    }

    fn end_hover(&mut self, now: Instant) -> Duration {
        if self.current.take().is_some_and(|hover| hover.content.is_some()) {
            self.last_visible = Some(now);
        }
        // 行之间有几像素的留白，移过留白不应重新等待 400ms。
        if self.last_visible.is_some_and(|last| now.saturating_duration_since(last) <= SWITCH) {
            SWITCH
        } else {
            DWELL
        }
    }
}

impl Workspace {
    fn preview_blocked(&self, cx: &App) -> bool {
        !self.navigation.tree_visible || self.explorer.drag.active() || cx.has_active_drag()
            || self.explorer.resizing || self.explorer.scroll_dragging || self.explorer.menu.is_some()
            || self.explorer.edit.is_some() || !self.explorer.mutating.is_empty()
    }

    // 只由鼠标移动启动。列表滚动或刷新会触发静止指针下的 on_hover，此时不应弹出卡片。
    pub(super) fn request_tree_preview(&mut self, index: usize, entry: &Arc<Entry>, position: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        if self.explorer.preview.current.as_ref().is_some_and(|h| h.index == index && h.entry.path == entry.path)
            || self.preview_blocked(cx) || !self.explorer.preview.moved_since_dismissal(position) { return; }
        let delay = self.explorer.preview.end_hover(Instant::now());
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |workspace, cx| {
                if let Some(hover) = workspace.explorer.preview.current.as_mut() {
                    hover.waiting = false;
                    cx.notify();
                }
            });
        });
        self.explorer.preview.current = Some(Hover {
            index, entry: entry.clone(), scroll: self.tree_scroll.0.borrow().base_handle.offset().y,
            waiting: true, source: None, content: None, task,
        });
    }

    pub(super) fn sync_tree_preview(&mut self, rows: &[Row], cx: &mut Context<Self>) {
        let Some(hover) = &self.explorer.preview.current else { return; };
        if self.preview_blocked(cx) || self.tree_scroll.0.borrow().base_handle.offset().y != hover.scroll
            || !rows.get(hover.index).is_some_and(|row| row.entry == hover.entry) {
            self.explorer.preview.clear();
            return;
        }
        if hover.waiting { return; }
        let entry = hover.entry.clone();
        let tab = self.tabs.iter().find(|tab| {
            tab.document.read(cx).status().path.as_deref().map(Path::new)
                .is_some_and(|path| path == entry.path || Some(path) == entry.resolved_path.as_deref())
        });
        let source = tab.map_or(Source::Disk, |tab| {
            let status = tab.document.read(cx).status();
            Source::Document { key: tab.key, revision: status.revision, dirty: status.dirty }
        });
        if hover.source == Some(source) { return; }
        let live = if let Some(tab) = tab {
            // 输入尚未提交时等下一次文档通知，绝不用磁盘文字盖过草稿。
            let Some(read) = tab.document.read(cx).preview_head(content::LIMIT, cx) else { return; };
            Some(read)
        } else { None };
        let Some(hover) = &mut self.explorer.preview.current else { return; };
        let refreshing = hover.content.is_some();
        hover.source = Some(source);
        hover.task = cx.spawn(async move |this, cx| {
            // 指针停在当前文档上连续写作时，等输入稍停再刷新，不逐键读盘。
            if refreshing { cx.background_executor().timer(SWITCH).await; }
            let path = entry.path.clone();
            let result = cx.background_executor().spawn(async move {
                let text = match live { Some(read) => Some(read()?), None => None };
                content::load(&path, text.as_deref())
            }).await;
            let _ = this.update(cx, |workspace, cx| {
                if let Some(hover) = &mut workspace.explorer.preview.current
                    && hover.entry.path == entry.path && hover.source == Some(source) {
                    hover.content = result;
                    cx.notify();
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hovered(index: usize, visible: bool) -> Hover {
        let name = format!("{index}.md");
        Hover {
            index,
            entry: Arc::new(Entry {
                path: name.clone().into(), resolved_path: None, search_name: name.clone(), name,
                is_dir: false, has_children: false, pending_download: false,
            }),
            scroll: px(0.), waiting: !visible, source: visible.then_some(Source::Disk),
            content: visible.then(|| content::PreviewContent { excerpt: index.to_string(), modified: None, size: None }),
            task: Task::ready(()),
        }
    }

    #[test]
    fn stationary_pointer_does_not_reopen_after_click_or_scroll() {
        let mut preview = TreePreview::default();
        let position = point(px(87.), px(311.));
        preview.current = Some(hovered(1, true));
        assert!(preview.dismiss(position));
        assert!(preview.current.is_none());
        assert!(!preview.moved_since_dismissal(position));
        assert!(!preview.moved_since_dismissal(point(px(88.), px(312.))));
        assert!(preview.moved_since_dismissal(point(px(87.), px(341.))));
        assert!(preview.moved_since_dismissal(position));
    }

    #[test]
    fn sweeping_pending_rows_does_not_unlock_fast_switching() {
        let mut preview = TreePreview::default();
        let now = Instant::now();
        for index in 0..256 {
            preview.current = Some(hovered(index, false));
            assert_eq!(preview.end_hover(now + Duration::from_millis(index as u64)), Duration::from_millis(400));
        }
        assert!(preview.current.is_none());
    }

    #[test]
    fn fast_switch_survives_row_gap_but_not_scroll_or_late_leave() {
        let mut preview = TreePreview::default();
        let now = Instant::now();
        preview.current = Some(hovered(1, true));
        preview.end_hover(now);
        assert_eq!(preview.end_hover(now + Duration::from_millis(40)), Duration::from_millis(100));
        assert_eq!(preview.end_hover(now + Duration::from_millis(200)), DWELL);
        preview.current = Some(hovered(2, true));
        preview.leave(Path::new("1.md"));
        assert_eq!(preview.current.as_ref().unwrap().index, 2);
        assert!(preview.clear());
        assert_eq!(preview.end_hover(now), DWELL);
    }
}

impl TreePreview {
    pub(super) fn card(&self, index: usize, theme: &Theme, reduced: bool, cx: &App) -> Option<AnyElement> {
        let hover = self.current.as_ref().filter(|hover| hover.index == index)?;
        let content = hover.content.as_ref()?;
        let locale = ToolbarLocale::current(cx);
        let modified = content.modified.map(|time| content::format_time(time, locale));
        let bytes = content.size.map(content::format_size);
        let excerpt = if content.excerpt.is_empty() { locale.app_text("preview.empty").to_owned() }
            else { content.excerpt.clone() };
        let panel = floating_card("tree-preview", theme).relative().flex().flex_col().overflow_hidden()
            .px(px(13.)).py(px(10.)).text_color(theme.fg).font_weight(FontWeight::NORMAL)
            .child(div().text_size(px(14.)).line_height(px(20.)).text_color(theme.heading)
                .font_weight(FontWeight::SEMIBOLD).child(hover.entry.name.clone()))
            .child(div().mt(px(4.)).text_size(px(13.)).line_height(px(19.)).text_color(theme.fg.opacity(0.85))
                .line_clamp(5).text_ellipsis().child(excerpt))
            .when(modified.is_some() || bytes.is_some(), |panel| panel.child(
                div().mt(px(8.)).pt(px(7.)).border_t_1().border_color(theme.border)
                    .flex().items_center().justify_between().gap(px(8.))
                    .text_size(px(11.)).line_height(px(16.)).text_color(theme.muted)
                    .child(div().min_w_0().truncate().children(modified))
                    .child(div().flex_none().children(bytes))));
        // 延后绘制以越过侧栏的裁剪区域，锚点仍由本帧的实际行边界提供。
        Some(gpui::deferred(gpui::canvas(move |bounds, window, cx| {
            let margin = px(8.) + window.client_inset().unwrap_or_default();
            let viewport = window.viewport_size();
            let x = bounds.right() + px(TREE_ROW_PADDING + 8.);
            let width = (viewport.width - margin - x).clamp(px(0.), px(320.));
            let panel = panel.w(width).max_h((viewport.height - margin * 2.).max(px(0.)));
            let mut panel = if reduced { panel.into_any_element() } else {
                panel.with_animation("tree-preview-fade", Animation::new(FADE),
                    |panel, progress| panel.opacity(progress)).into_any_element()
            };
            let measured = panel.layout_as_root(size(AvailableSpace::Definite(width), AvailableSpace::MaxContent), window, cx);
            let y = bounds.top().clamp(margin, (viewport.height - margin - measured.height).max(margin));
            panel.prepaint_at(point(x.round(), y.round()), window, cx);
            panel
        }, |_, mut panel: AnyElement, window, cx| panel.paint(window, cx)).absolute().inset_0()).into_any_element())
    }
}
