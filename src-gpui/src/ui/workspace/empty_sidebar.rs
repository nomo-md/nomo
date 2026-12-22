//! 精简模式无目录时，移入文件区或键盘聚焦才显示目录快捷入口。
use super::*;
use crate::ui::{file_manager::display_path, home::library::Snapshot};
use std::{collections::HashSet, sync::{Arc, Weak}};

const ROW: f32 = 30.;
const RECENT: usize = 4;
const REVEAL: Duration = Duration::from_millis(280);
const SLIDE: f32 = 9.;

// 一条可逆的时间线。先淡出原文案，再在相同的行里显示按钮，避免两个字符串叠在一起。
struct Frame {
    button: bool,
    text: f32,
    list: f32,
}

impl Frame {
    fn at(progress: f32) -> Self {
        Self {
            button: progress >= 0.5,
            text: (2. * progress - 1.).abs(),
            list: ((progress - 0.25) / 0.75).clamp(0., 1.),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Folder {
    Favorite(usize),
    Recent(usize),
}

// 记录已按收藏顺序、最近打开时间排列。仅保存快照内的索引，不复制路径或保留旧快照。
fn folders(snapshot: &Snapshot) -> Vec<Folder> {
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for (index, entry) in snapshot.favorites.iter().enumerate() {
        if entry.directory && !snapshot.catalog.is_archived(&entry.path) && seen.insert(&entry.path) {
            rows.push(Folder::Favorite(index));
        }
    }
    let limit = rows.len() + RECENT;
    for (index, entry) in snapshot.folders.iter().enumerate() {
        // 从未打开的 WebDAV 根不算最近目录。
        if entry.opened > 0 && !snapshot.catalog.is_archived(&entry.path) && seen.insert(&entry.path) {
            rows.push(Folder::Recent(index));
            if rows.len() == limit { break; }
        }
    }
    rows
}

#[derive(Default)]
pub(super) struct EmptySidebar {
    snapshot: Weak<Snapshot>,
    folders: Vec<Folder>,
    focus: Option<FocusHandle>,
    hovered: bool,
    reveal: ScalarMotion,
}

impl EmptySidebar {
    pub(super) fn reset(&mut self) { *self = Self::default(); }

    fn row(&self, index: usize, snapshot: &Snapshot, interactive: bool, theme: &Theme, cx: &Context<Workspace>) -> AnyElement {
        let button = div().id(("empty-folder", index)).w_full().h(px(28.)).flex().items_center()
            .px(px(8.)).gap(px(8.)).rounded(px(6.))
            .text_size(px(12.)).text_color(theme.muted)
            .when(interactive, |el| el.cursor_pointer().tab_index(0)
                .hover(|s| s.bg(theme.hover).text_color(theme.fg))
                .focus_visible(|s| s.bg(theme.sidebar_active).text_color(theme.fg)));
        let button = if let Some(&source) = self.folders.get(index) {
            let path = match source {
                Folder::Favorite(i) => &snapshot.favorites[i].path,
                Folder::Recent(i) => &snapshot.folders[i].path,
            };
            button
                .child(icon(IconName::Folder, 15., theme.muted))
                .child(div().flex_1().min_w_0().truncate().child(home::entry_name(path)))
                .when(matches!(source, Folder::Favorite(_)), |el| el.child(icon(IconName::StarFilled, 12., theme.accent)))
                .when(interactive, |el| {
                    let open = path.clone();
                    el.tooltip(tooltip(display_path(path)))
                        .on_click(cx.listener(move |workspace, _, window, cx| workspace.open_sidebar_folder(open.clone(), window, cx)))
                })
        } else {
            button.child(icon(IconName::More, 15., theme.muted))
                .child(div().flex_1().min_w_0().truncate().child(ToolbarLocale::current(cx).app_text("chrome.moreFolders")))
                .when(interactive, |el| el.on_click(cx.listener(|workspace, _, window, cx| workspace.open_quick_folders(window, cx))))
        };
        div().w_full().h(px(ROW)).child(button).into_any_element()
    }
}

impl Workspace {
    pub(super) fn render_empty_sidebar(
        &mut self, width: f32, theme: &Theme, window: &mut Window, cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = ToolbarLocale::current(cx);
        let state = &mut self.empty_sidebar;
        let snapshot = &self.library.read(cx).snapshot;
        if state.snapshot.as_ptr() != Arc::as_ptr(snapshot) {
            state.folders = folders(snapshot);
            state.snapshot = Arc::downgrade(snapshot);
        }
        let focus = state.focus.get_or_insert_with(|| cx.focus_handle()).clone();
        let show = state.hovered || (window.last_input_was_keyboard() && focus.contains_focused(window, cx));
        if self.explorer.reduce_motion {
            state.reveal = ScalarMotion::settled(show);
        } else {
            state.reveal.set(show, false, REVEAL);
            if state.reveal.running() { window.request_animation_frame(); }
        }
        let frame = Frame::at(state.reveal.value());
        let label = if frame.button { "menu.openFolder" } else { "chrome.noOpenFolder" };
        let offset = (if frame.button { 4. } else { -4. }) * (1. - frame.text);
        let action = div().id("compact-open-folder").relative().top(px(offset)).h(px(ROW))
            .flex_none().max_w(px((width - 32.).max(0.))).rounded(px(6.)).tab_index(0)
            .flex().items_center().justify_center().opacity(frame.text)
            .when(frame.button, |el| el.px(px(13.)).bg(theme.hover).text_color(theme.fg))
            .when(show && frame.button && frame.text >= 0.4, |el| el.cursor_pointer()
                .hover(|s| s.bg(theme.sidebar_active)).focus_visible(|s| s.bg(theme.sidebar_active))
                .on_click(cx.listener(|workspace, _, window, cx| workspace.prompt_open(true, window, cx))))
            .child(div().min_w_0().truncate().child(locale.app_text(label)));
        // 隐藏时也为列表留出位置，避免移入时图标上下跳。窄分区只缩短列表视口。
        let list = (!state.folders.is_empty()).then(|| {
            let count = state.folders.len() + 1;
            let area = div().relative().top(px(SLIDE * (1. - frame.list)))
                .w_full().max_w(px(184.)).mt(px(4.)).h(px(ROW * count as f32))
                .min_h(px(ROW)).max_h(px(ROW * 9.)).overflow_hidden().opacity(frame.list);
            if frame.list == 0. { return area; }
            let interactive = show && frame.list >= 0.5;
            let theme = theme.clone();
            area.child(uniform_list("empty-folder-list", count, cx.processor(move |workspace, range: std::ops::Range<usize>, _, cx| {
                let sidebar = &workspace.empty_sidebar;
                let Some(snapshot) = sidebar.snapshot.upgrade() else { return Vec::new(); };
                range.map(|i| sidebar.row(i, &snapshot, interactive, &theme, cx)).collect()
            })).size_full())
        });
        div().id("tree-viewport").w(px(width)).h_full().min_h_0().flex_none().overflow_hidden()
            .bg(theme.rail_bg).text_color(theme.muted).text_size(px(12.))
            .flex().flex_col().items_center().justify_center().px(px(16.)).track_focus(&focus)
            .hover_listener_mode(gpui::HoverListenerMode::InputModalityIndependent)
            .on_hover(cx.listener(|workspace, entered: &bool, _, cx| {
                if workspace.empty_sidebar.hovered != *entered {
                    workspace.empty_sidebar.hovered = *entered;
                    cx.notify();
                }
            }))
            .child(div().h(px(24.)).min_h_0())
            .child(div().size(px(40.)).flex_none().mb(px(12.)).rounded(px(6.))
                .border_1().border_color(theme.border).bg(theme.surface.opacity(0.72))
                .flex().items_center().justify_center().child(icon(IconName::Folder, 21., theme.muted.opacity(0.75))))
            .child(action).children(list)
            .child(div().h(px(64.)).min_h_0())
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::home::library::{Entry, FavoriteEntry};

    #[test]
    fn label_switches_at_zero_opacity_and_list_fades_without_layout_changes() {
        let hidden = Frame::at(0.);
        let mid = Frame::at(0.5);
        let shown = Frame::at(1.);
        assert!(!hidden.button && hidden.text == 1. && hidden.list == 0.);
        assert_eq!(mid.text, 0.);
        assert!(0. < mid.list && mid.list < 1.);
        assert!(shown.button && shown.text == 1. && shown.list == 1.);
    }

    #[test]
    fn pinned_folders_come_first_without_reducing_the_four_recent_slots() {
        let mut snapshot = Snapshot::default();
        snapshot.favorites = ["a.md", "work", "old/sub", "work/notes"].map(|path| FavoriteEntry {
            path: path.into(), directory: path != "a.md", added: 1,
        }).into();
        snapshot.folders = ["remote", "old", "work", "a", "b", "c", "d", "e"].map(|path| Entry {
            path: path.into(), opened: u64::from(path != "remote"), revision: 0,
        }).into();
        snapshot.catalog.roots.insert("old".into());
        snapshot.catalog.archives.insert("old".into(), 1);
        assert_eq!(folders(&snapshot), [
            Folder::Favorite(1), Folder::Favorite(3),
            Folder::Recent(3), Folder::Recent(4), Folder::Recent(5), Folder::Recent(6),
        ]);
    }
}
