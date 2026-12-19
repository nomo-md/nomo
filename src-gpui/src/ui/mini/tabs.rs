//! Mini 的文件名下拉列表。只在展开时保留普通标签的标题、路径和滚动位置。
use super::*;
use crate::ui::{components::floating_card, file_manager::display_path, home::duplicate_path_hints, toolbar_i18n::ToolbarLocale};
use gpui::{AnyElement, ScrollStrategy, UniformListScrollHandle, uniform_list};
use std::path::PathBuf;

const ROW: f32 = 34.0;
const HEADER: f32 = 32.0;
const TOP: f32 = 48.0;

#[derive(PartialEq)]
pub(crate) struct MiniTab {
    key: u64,
    name: SharedString,
    path: Option<PathBuf>,
    dirty: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(key: u64, path: &str) -> MiniTab {
        let path = PathBuf::from(path);
        MiniTab::new(key, path.file_name().unwrap().to_string_lossy().into_owned(), Some(path), false)
    }

    #[test]
    fn mini_menu_keeps_extensions_and_only_disambiguates_matching_titles() {
        let tabs = vec![
            file(7, "京都/行程.md"), file(4, "大阪/行程.md"), file(8, "大阪/行程.markdown"),
            file(3, "a/docs/README.md"), file(1, "b/docs/README.md"),
            MiniTab::new(6, "未命名".into(), None, true),
        ];
        let menu = TabMenu::new(4, tabs);
        assert_eq!(menu.tabs[0].name.as_ref(), "行程.md");
        assert_eq!(menu.hints.iter().map(|h| h.as_deref()).collect::<Vec<_>>(),
            [Some("京都"), Some("大阪"), None, Some("a / docs"), Some("b / docs"), None]);
    }

    #[test]
    fn mini_menu_keeps_tab_order_and_keyboard_selection_across_autosave() {
        let tabs = |dirty| vec![
            MiniTab::new(11, "未命名".into(), None, dirty),
            file(5, "note.md"),
            MiniTab::new(2, "未命名".into(), None, true),
        ];
        let mut menu = TabMenu::new(2, tabs(true));
        assert_eq!(menu.hints[0].as_deref(), Some("#1"));
        assert_eq!(menu.hints[2].as_deref(), Some("#2"));
        menu.step(true);
        assert_eq!(menu.tabs[menu.selected.unwrap()].key, 11);
        assert!(menu.update(2, tabs(false)));
        assert_eq!(menu.selected, Some(0));
        assert!(!menu.tabs[0].dirty);
        assert!(!menu.update(2, tabs(false)));
        menu.step(false);
        assert_eq!(menu.tabs[menu.selected.unwrap()].key, 2);
        let mut changed = tabs(false);
        changed.remove(0);
        assert!(menu.update(2, changed));
        assert_eq!(menu.selected, None);
        assert_eq!(menu.hints[1], None);
    }

    #[test]
    fn mini_menu_fits_small_window_and_anchors_at_the_filename() {
        let menu = TabMenu::new(7, (0..10).map(|i| file(i, &format!("{i}.md"))).collect());
        assert_eq!(menu.geometry(320., 240., true), (42., 270., 4. * ROW));
        assert_eq!(menu.geometry(460., 560., true), (42., 276., 7. * ROW));
        assert_eq!(menu.geometry(320., 240., false), (14., 276., 4. * ROW));
        let short = TabMenu::new(1, vec![file(1, "a.md"), file(2, "b.md")]);
        assert_eq!(short.geometry(460., 560., true).2, 2. * ROW);
    }
}

impl MiniTab {
    pub(crate) fn new(key: u64, title: String, path: Option<PathBuf>, dirty: bool) -> Self {
        Self { key, name: title.into(), path, dirty }
    }
}

fn tab_hints(tabs: &[MiniTab]) -> Vec<Option<SharedString>> {
    let mut hints = duplicate_path_hints(tabs.iter().filter_map(|t| Some((t.path.as_deref()?, t.name.clone()))));
    let multiple_drafts = tabs.iter().filter(|t| t.path.is_none()).nth(1).is_some();
    let mut draft = 0;
    tabs.iter().map(|tab| match &tab.path {
        Some(path) => hints.remove(path).map(Into::into),
        None if multiple_drafts => {
            draft += 1;
            Some(format!("#{draft}").into())
        }
        None => None,
    }).collect()
}

pub(super) struct TabMenu {
    tabs: Vec<MiniTab>,
    hints: Vec<Option<SharedString>>,
    active: u64,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
}

impl TabMenu {
    fn new(active: u64, tabs: Vec<MiniTab>) -> Self {
        let scroll = UniformListScrollHandle::new();
        if let Some(index) = tabs.iter().position(|tab| tab.key == active) {
            scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        }
        Self { hints: tab_hints(&tabs), tabs, active, selected: None, scroll }
    }

    pub fn update(&mut self, active: u64, tabs: Vec<MiniTab>) -> bool {
        if self.active == active && self.tabs == tabs { return false; }
        // 自动保存只会更新圆点，别把键盘选项和已滚动的列表拉回当前文档。
        if self.active == active && self.tabs.len() == tabs.len() && self.tabs.iter().zip(&tabs)
            .all(|(a,b)| a.key == b.key && a.name == b.name && a.path == b.path)
        {
            self.tabs = tabs;
        } else {
            *self = Self::new(active, tabs);
        }
        true
    }

    fn step(&mut self, forward: bool) {
        let n = self.tabs.len();
        let index = self.selected.or_else(|| self.tabs.iter().position(|tab| tab.key == self.active)).unwrap_or(0);
        let next = (index + if forward { 1 } else { n - 1 }) % n;
        self.selected = Some(next);
        self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
    }

    fn geometry(&self, width: f32, height: f32, folder: bool) -> (f32, f32, f32) {
        let left = if folder { 42.0 } else { 14.0 };
        // 顶栏、列表标题、内边距与边框、底部空隙均不占文档行。
        let rows = ((height - TOP - HEADER - 12.0 - 10.0) / ROW).floor().clamp(1.0, 7.0);
        (left, (width - left - 8.0).clamp(0.0, 276.0), (self.tabs.len() as f32).min(rows) * ROW)
    }
}

impl MiniBar {
    pub(crate) fn open_tabs(&mut self, active: u64, tabs: Vec<MiniTab>, window: &mut Window, cx: &mut Context<Self>) {
        if tabs.len() < 2 { return; }
        self.menu = Some(TabMenu::new(active, tabs));
        window.focus(&self.tab_button, cx);
        cx.notify();
    }

    // 只有焦点还在文件名上才交还正文。Tab 离开或其他弹窗接管时不抢焦点。
    pub(crate) fn dismiss_tabs(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        if self.menu.take().is_none() { return false; }
        cx.notify();
        self.tab_button.is_focused(window)
    }

    fn tab_key(&mut self, event: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() { return; }
        let Some(menu) = &mut self.menu else { return; };
        match event.keystroke.key.as_str() {
            "up" | "down" => {
                menu.step(event.keystroke.key == "down");
                cx.notify();
            }
            "enter" => {
                let key = menu.selected.map_or(menu.active, |i| menu.tabs[i].key);
                cx.emit(MiniEvent::Select(key));
            }
            "escape" => cx.emit(MiniEvent::DismissMenu),
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn document_title(&self, theme: &Theme, window: &Window, cx: &Context<Self>) -> AnyElement {
        let locale = ToolbarLocale::current(cx);
        let open = self.showing_tabs();
        let identity = div().relative().min_w_0().flex_shrink(1.0).h(px(26.0)).flex().items_center().gap(px(6.0))
            .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(theme.fg)
                .child(self.title.name.clone()))
            .when(self.title.dirty, |el| el.child(div().size(px(7.0)).flex_none().rounded_full().bg(theme.accent)))
            .when(self.title.external, |el| el.child(div().id("mini-external-change").size(px(7.0)).flex_none().rounded_full()
                .bg(theme.warning).tooltip(tooltip(locale.app_text("mini.external")))));
        if !self.title.tabs { return identity.into_any_element(); }
        let arrow = if open { IconName::ChevronUp } else { IconName::ChevronDown };
        let button = identity.id("mini-document-title").occlude().cursor_pointer().rounded(px(5.0)).px(px(6.0))
            .track_focus(&self.tab_button).tab_index(0)
            .when(open, |el| el.bg(theme.hover))
            .when(!open, |el| el.hover(|s| s.bg(theme.hover)).tooltip(tooltip(locale.app_text("mini.openTabs"))))
            .when(!open && self.tab_button.is_focused(window), |el| el.border_1().border_color(theme.accent))
            .child(icon(arrow, 13.0, theme.muted));
        self.menu_button(button, MiniEvent::Tabs, open, cx)
            .capture_key_down(cx.listener(Self::tab_key))
            .on_action(cx.listener(move |_, _: &crate::nomo_mark::view::Dismiss, _, cx| {
                if open { cx.emit(MiniEvent::DismissMenu); } else { cx.propagate(); }
            })).into_any_element()
    }

    fn tab_row(&self, index: usize, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let Some(menu) = &self.menu else { return div().into_any_element(); };
        let Some(tab) = menu.tabs.get(index) else { return div().into_any_element(); };
        let key = tab.key;
        let active = key == menu.active;
        let hint = menu.hints[index].clone();
        let fg = if active { theme.accent } else { theme.fg };
        div().w_full().h(px(ROW)).px(px(5.0)).child(
            div().id(("mini-tab", key)).size_full().px(px(9.0)).flex().items_center().gap(px(8.0))
                .rounded(px(6.0)).cursor_pointer().text_size(px(13.0)).text_color(fg)
                .when(active, |el| el.bg(theme.accent.opacity(0.10)))
                .when(!active, |el| el.hover(|s| s.bg(theme.hover)))
                .when(menu.selected == Some(index), |el| el.border_1().border_color(theme.accent))
                .child(icon(IconName::FileText, 15.0, if active { fg } else { theme.muted }))
                .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(tab.name.clone()))
                .when(tab.dirty, |el| el.child(div().flex_none().size(px(6.0)).rounded_full().bg(theme.accent)))
                .child(div().flex_1())
                .when_some(hint, |el, text| el.child(div().max_w(px(94.0)).flex_none().overflow_hidden()
                    .text_ellipsis().whitespace_nowrap().text_size(px(12.0)).text_color(theme.muted).child(text)))
                .when(active, |el| el.child(icon(IconName::Check, 15.0, theme.accent)))
                .when_some(tab.path.as_deref(), |el, path| el.tooltip(tooltip(display_path(path))))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |_, _, _, cx| { cx.stop_propagation(); cx.emit(MiniEvent::Select(key)); }))
        ).into_any_element()
    }

    pub(super) fn render_tabs(&self, theme: &Theme, window: &Window, cx: &Context<Self>) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        let size = window.viewport_size();
        let (left, width, height) = menu.geometry(size.width.into(), size.height.into(), self.title.has_project);
        let count = menu.tabs.len();
        let list = uniform_list("mini-open-tabs", count, {
            let theme = theme.clone();
            cx.processor(move |bar, range: std::ops::Range<usize>, _, cx| {
                range.map(|index| bar.tab_row(index, &theme, cx)).collect()
            })
        }).track_scroll(&menu.scroll).size_full();
        let total = count as f32 * ROW;
        let thumb = (total > height).then(|| {
            let length = (height * height / total).max(16.0);
            let offset = -f32::from(menu.scroll.0.borrow().base_handle.offset().y);
            let y = (offset / (total - height)).clamp(0.0, 1.0) * (height - length);
            div().absolute().top(px(y)).right(px(2.0)).w(px(3.0)).h(px(length)).rounded_full().bg(theme.scrollbar)
        });
        let title = ToolbarLocale::current(cx).app_text("mini.openTabs");
        let card = floating_card("mini-tabs", theme).top(px(TOP)).left(px(left)).w(px(width))
            .flex().flex_col().overflow_hidden().occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().w_full().h(px(HEADER)).px(px(15.0)).flex().items_center().justify_between()
                .text_size(px(12.0)).text_color(theme.muted).child(title).child(count.to_string()))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(self.areas.panel.measure())
            .child(div().py(px(5.0)).child(div().relative().w_full().h(px(height)).child(list).children(thumb)));
        Some(card.into_any_element())
    }
}
