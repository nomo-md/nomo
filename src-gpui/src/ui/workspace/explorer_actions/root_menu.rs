//! 固定根目录行的导航菜单。右键和行内按钮仍使用原有的文件树操作。
use super::{TreeAction, TreeMenu, ancestors::ancestors, display_tree_path};
use super::super::*;
use crate::ui::components::{tooltip_body, TOOLTIP_FONT_SIZE, TOOLTIP_HORIZONTAL_PADDING};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Item { Copy, Reveal, Parents, Browse, Parent(usize) }

pub(in crate::ui::workspace) struct RootMenu {
    focus: FocusHandle,
    restore: Option<FocusHandle>,
    trigger: Rc<Cell<gpui::Bounds<gpui::Pixels>>>,
    root: Rc<Path>,
    path_label: SharedString,
    parents: Vec<SharedString>,
    scroll: ScrollHandle,
    selected: Option<Item>,
}

impl RootMenu {
    fn new(root: &Path, window: &Window, cx: &mut Context<Workspace>) -> Self {
        let path = display_tree_path(root).replace(char::is_control, " ");
        // 只存每层的名称，避免为深目录反复复制相同的路径前缀。
        let parents = ancestors(root).map(|parent| {
            if parent.file_name().is_none() { display_tree_path(parent).into() } else { home::entry_name(parent) }
        }).collect();
        Self {
            focus: cx.focus_handle(), restore: window.focused(cx), trigger: Default::default(),
            root: root.into(), path_label: path.into(), parents, scroll: ScrollHandle::new(), selected: None,
        }
    }

    fn items(&self) -> &'static [Item] {
        if self.parents.is_empty() { &[Item::Copy, Item::Reveal, Item::Browse] }
        else { &[Item::Copy, Item::Reveal, Item::Parents, Item::Browse] }
    }

    fn expanded(&self) -> bool { matches!(self.selected, Some(Item::Parents | Item::Parent(_))) }

    fn step(&mut self, up: bool) {
        let next = |index: Option<usize>, len: usize| match (index, up) {
            (None, true) | (Some(0), true) => len - 1,
            (Some(i), true) => i - 1,
            (Some(i), false) => (i + 1) % len,
            (None, false) => 0,
        };
        self.selected = Some(if let Some(Item::Parent(index)) = self.selected {
            let index = next(Some(index), self.parents.len());
            self.scroll.scroll_to_item(index);
            Item::Parent(index)
        } else {
            let items = self.items();
            items[next(items.iter().position(|item| Some(*item) == self.selected), items.len())]
        });
    }
}

impl Workspace {
    fn root_menu(&self) -> Option<&RootMenu> {
        match &self.explorer.menu { Some(TreeMenu::Root(menu)) => Some(menu), _ => None }
    }

    pub(in crate::ui::workspace) fn sync_root_menu(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.root_menu().is_some_and(|menu| !visible || !window.is_window_active() || !menu.focus.is_focused(window)) {
            self.dismiss_root_menu(window, cx);
        }
    }

    fn dismiss_root_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.root_menu() else { return; };
        if menu.focus.is_focused(window) && !window.has_active_prompt() {
            let previous = menu.restore.as_ref().filter(|focus| focus.is_rendered(window));
            window.focus(previous.unwrap_or(&self.focus), cx);
        }
        self.explorer.menu = None;
        cx.notify();
    }

    pub(in crate::ui::workspace) fn root_menu_button(&self, name: gpui::Div, theme: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let label = ToolbarLocale::current(cx).app_text("tree.rootMenu");
        // 内边距向左扩展命中区，名称仍和拖放时的文字对齐。
        div().id("tree-root-menu-button").relative().min_w_0().h(px(24.)).ml(px(-6.)).px(px(6.))
            .flex().items_center().gap(px(6.)).rounded(px(5.)).cursor_pointer()
            .aria_label(label).hover(|s| s.bg(theme.fg.opacity(0.08)))
            .child(name)
            .when_some(self.root_menu(), |el, menu| {
                let trigger = menu.trigger.clone();
                el.bg(theme.fg.opacity(0.12)).child(gpui::canvas(move |bounds, _, _| trigger.set(bounds), |_, _, _, _| {})
                    .absolute().inset_0())
            })
            .child(icon(IconName::ChevronsUpDown, 14., theme.muted))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|w, _, window, cx| {
                cx.stop_propagation();
                if w.root_menu().is_some() { w.dismiss_root_menu(window, cx); return; }
                let Some(tree) = &w.tree else { return; };
                let menu = RootMenu::new(&tree.root, window, cx);
                window.focus(&menu.focus, cx);
                w.pending_tree_click.take();
                w.explorer.preview.clear();
                w.explorer.menu = Some(TreeMenu::Root(Box::new(menu)));
                cx.notify();
            }))
    }

    fn choose_root_item(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        let Some(TreeMenu::Root(menu)) = &mut self.explorer.menu else { return; };
        match item {
            Item::Parents => {
                menu.selected = Some(Item::Parent(0));
                menu.scroll.scroll_to_item(0);
                cx.notify();
            }
            Item::Parent(index) => {
                let Some(parent) = menu.root.ancestors().nth(index + 1).map(Path::to_owned) else { return; };
                self.dismiss_root_menu(window, cx);
                self.open_parent_folder(parent, window, cx);
            }
            Item::Copy | Item::Reveal => {
                let root = menu.root.to_path_buf();
                self.dismiss_root_menu(window, cx);
                let action = if item == Item::Copy { TreeAction::CopyPath } else { TreeAction::Reveal };
                self.run_tree_action(action, root, window, cx);
            }
            Item::Browse => {
                self.dismiss_root_menu(window, cx);
                self.prompt_open(true, window, cx);
            }
        }
    }

    fn root_menu_key(&mut self, event: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(TreeMenu::Root(menu)) = &mut self.explorer.menu else { return; };
        match event.keystroke.key.as_str() {
            "escape" | "tab" => self.dismiss_root_menu(window, cx),
            "up" | "down" => menu.step(event.keystroke.key == "up"),
            "left" if menu.expanded() => menu.selected = None,
            "right" if menu.selected == Some(Item::Parents) => self.choose_root_item(Item::Parents, window, cx),
            "enter" | "space" => if let Some(item) = menu.selected { self.choose_root_item(item, window, cx); },
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(in crate::ui::workspace) fn render_root_menu(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.root_menu()?;
        let locale = ToolbarLocale::current(cx);
        let mut panel = panel("root-menu", theme).w(px(if locale.is_chinese() { 265. } else { 300. }))
            .track_focus(&menu.focus).on_key_down(cx.listener(Self::root_menu_key))
            .on_mouse_down_out(cx.listener(|w, event: &gpui::MouseDownEvent, window, cx| {
                // 子菜单和开关在主面板以外。捕获阶段不能先于它们的点击关闭菜单。
                if let Some(menu) = w.root_menu()
                    && ((event.button == MouseButton::Left && menu.trigger.get().contains(&event.position))
                        || (menu.expanded() && menu.scroll.bounds().contains(&event.position))) { return; }
                w.dismiss_root_menu(window, cx);
            }))
            .child(div().id("root-menu-path").flex().flex_none().items_center().gap(px(9.)).px(px(9.)).py(px(6.))
                .text_color(theme.muted).text_size(px(12.)).line_height(px(18.))
                .child(icon(IconName::Folder, 15., theme.muted))
                .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap()
                    .text_ellipsis_middle().child(menu.path_label.clone()))
                .tooltip({
                    let path = menu.path_label.clone();
                    move |_, cx| cx.new(|_| PathHint(path.clone())).into()
                }));
        for (index, &item) in menu.items().iter().enumerate() {
            let (name, label) = match item {
                Item::Copy => (IconName::Copy, "tree.copyPath"),
                Item::Reveal => (IconName::FolderOpen, "tree.reveal"),
                Item::Parents => (IconName::ArrowUp, "tree.openParent"),
                Item::Browse => (IconName::Folder, "menu.openFolder"),
                Item::Parent(_) => unreachable!(),
            };
            if index == 2 {
                panel = panel.child(div().flex_none().h(px(1.)).mx(px(4.)).my(px(4.)).bg(theme.border));
            }
            let mut row = menu.row(item, index, name, locale.app_text(label).into(), theme, cx);
            if item == Item::Parents {
                row = row.child(icon(IconName::ChevronRight, 13., theme.muted));
                if menu.expanded() {
                    let mut sub = self::panel("root-parents", theme).w(px(196.)).track_scroll(&menu.scroll);
                    for (i, label) in menu.parents.iter().enumerate() {
                        let root = menu.root.clone();
                        sub = sub.child(menu.row(Item::Parent(i), i, IconName::Folder, label.clone(), theme, cx)
                            .tooltip(move |_, cx| {
                                let parent = root.ancestors().nth(i + 1).unwrap_or(&root);
                                cx.new(|_| PathHint(display_tree_path(parent).replace(char::is_control, " ").into())).into()
                            }));
                    }
                    row = row.child(gpui::deferred(popup("root-parents-enter", PopupAnchor::Parent,
                        PopupPlacement::Right, sub, self.explorer.reduce_motion)).with_priority(4));
                }
            }
            panel = panel.child(row);
        }
        Some(gpui::deferred(popup("root-menu-enter", PopupAnchor::Parent,
            PopupPlacement::BelowLeft, panel, self.explorer.reduce_motion)).with_priority(3).into_any_element())
    }
}

struct PathHint(SharedString);

impl Render for PathHint {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // GPUI 按最小内容宽度布局提示框。悬停时才测量完整路径并约束超长路径的换行宽度。
        let run = window.text_style().to_run(self.0.len());
        let width = window.text_system().layout_line(&self.0, TOOLTIP_FONT_SIZE, &[run], None).width;
        let limit = (window.viewport_size().width - px(16.)).min(px(440.));
        let width = (width + TOOLTIP_HORIZONTAL_PADDING * 2. + px(1.)).min(limit);
        let path = self.0.replace('\\', "\\\u{200b}");
        tooltip_body(cx).w(width).whitespace_normal().child(path)
    }
}

fn panel(id: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    div().id(id).p(px(5.)).flex().flex_col().rounded(px(9.)).bg(theme.surface)
        .font_weight(FontWeight::NORMAL).text_size(px(13.)).text_color(theme.fg)
        .border_1().border_color(theme.border).shadow_lg().occlude().cursor_default()
        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
}

impl RootMenu {
    fn row(&self, item: Item, index: usize, name: IconName, label: SharedString, theme: &Theme,
        cx: &mut Context<Workspace>) -> gpui::Stateful<gpui::Div> {
        let active = self.selected == Some(item) || (item == Item::Parents && self.expanded());
        div().id(("root-menu-row", index)).relative().flex().flex_none().h(px(31.)).items_center()
            .px(px(9.)).gap(px(10.)).rounded(px(5.)).cursor_pointer().when(active, |el| el.bg(theme.hover))
            .child(icon(name, 15., theme.muted)).child(div().flex_1().min_w_0().truncate().child(label))
            .on_hover(cx.listener(move |w, entered, _, cx| {
                if *entered && let Some(TreeMenu::Root(menu)) = &mut w.explorer.menu {
                    menu.selected = Some(item);
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |w, _, window, cx| {
                cx.stop_propagation();
                w.choose_root_item(item, window, cx);
            }))
    }
}
