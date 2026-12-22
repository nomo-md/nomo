//! 行菜单只操作主页的本机记录。保存目标本身，避免后台筛选换行后操作错文件。
use super::*;
use crate::ui::{home::library::Organize, popup::reduced_motion};
use gpui::{Pixels, Point};

pub(super) struct Menu {
    item: Option<Item>,
    position: Point<Pixels>,
    focus: FocusHandle,
    page: Page,
    selected: Option<usize>,
    scroll: ScrollHandle,
}

enum Page {
    Launch,
    Actions,
    Filter(GroupFilter),
    Groups,
    Create { name: Entity<TextField>, _input: Subscription },
}

#[derive(Clone, Copy)]
enum Command {
    NewFile,
    OpenFile,
    OpenFolder,
    NewWindow,
    Favorite,
    ToTop,
    Groups,
    Assign(Option<i64>),
    Filter(GroupFilter),
    Create,
    Reveal,
    Copy,
    Archive,
    Remove,
}

fn folder(item: &Item) -> bool {
    matches!(item.target, Target::Folder(_) | Target::FavoriteFolder(_))
}

fn valid_name(name: &str, groups: &[(i64, String)]) -> bool {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 48 || name.chars().any(char::is_control) {
        return false;
    }
    let key = name.to_lowercase();
    !groups.iter().any(|(_, old)| old.to_lowercase() == key)
}

#[test]
fn new_group_validates_trimmed_names_and_unicode_length() {
    let groups = [(1, "Notes".to_owned())];
    for invalid in ["  ", " notes ", "a\nb"] {
        assert!(!valid_name(invalid, &groups));
    }
    assert!(valid_name(&"文".repeat(48), &groups));
    assert!(!valid_name(&"文".repeat(49), &groups));
}

impl Menu {
    fn rows<'a>(&self, locale: ToolbarLocale, groups: &'a [(i64, String)]) -> Vec<(&'a str, Command, bool)> {
        if matches!(self.page, Page::Launch) {
            return vec![
                (locale.app_text("home.newFile"), Command::NewFile, false),
                (locale.app_text("home.openFile"), Command::OpenFile, false),
                (locale.app_text("home.openFolder"), Command::OpenFolder, false),
            ];
        }
        if let Page::Filter(selected) = self.page {
            let choice = |name, filter| (name, Command::Filter(filter), filter == selected);
            let mut rows = vec![
                choice(locale.app_text("home.all"), GroupFilter::All),
                choice(locale.app_text("home.ungrouped"), GroupFilter::Ungrouped),
            ];
            for (id, name) in groups {
                rows.push(choice(name.as_str(), GroupFilter::Group(*id)));
            }
            rows.push((locale.app_text("home.addGroup"), Command::Create, false));
            return rows;
        }
        let Some(item) = self.item.as_ref() else { return Vec::new() };
        if matches!(self.page, Page::Groups) {
            let mut rows = vec![(locale.app_text("home.ungrouped"), Command::Assign(None), item.group.is_none())];
            for (id, name) in groups {
                rows.push((name, Command::Assign(Some(*id)), item.group.as_ref() == Some(name)));
            }
            rows.push((locale.app_text("home.addGroup"), Command::Create, false));
            return rows;
        }
        let mut rows = Vec::new();
        let mut add = |key, command| rows.push((locale.app_text(key), command, false));
        add("home.newWindow", Command::NewWindow);
        let star = match (folder(item), item.favorite) {
            (true, true) => "home.unfavoriteFolder",
            (true, false) => "home.favoriteFolder",
            (false, true) => "home.unfavorite",
            (false, false) => "home.favorite",
        };
        add(star, Command::Favorite);
        if item.favorite { add("home.toTop", Command::ToTop); }
        let root = item.root && folder(item);
        if root { add("home.assign", Command::Groups); }
        if !crate::webdav::is_remote(&item.path) {
            add("tree.reveal", Command::Reveal);
        }
        add("tree.copyPath", Command::Copy);
        if root {
            add(if item.archived { "home.restore" } else { "home.archive" }, Command::Archive);
            if !item.archived { add("home.removeFolder", Command::Remove); }
        } else if !folder(item) && item.recent {
            add("home.removeRecent", Command::Remove);
        }
        rows
    }
}

impl Picker {
    pub(super) fn show_menu(&mut self, item: Option<Item>, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let page = if item.is_some() { Page::Actions } else { Page::Filter(self.group_filter) };
        self.open_menu(page, item, position, window, cx);
    }

    pub(super) fn launch_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.open_menu(Page::Launch, None, position, window, cx);
    }

    fn open_menu(&mut self, page: Page, item: Option<Item>, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.preview.clear();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.menu = Some(Menu {
            item, position, focus, page, selected: None, scroll: ScrollHandle::new(),
        });
        cx.notify();
    }

    pub(super) fn dismiss_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            window.focus(&self.field.focus_handle(cx), cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_favorite(&mut self, item: &Item, cx: &mut Context<Self>) {
        let path = item.path.clone();
        let favorite = !item.favorite;
        let change = if folder(item) {
            LibraryChange::SetFolderFavorite { path, favorite }
        } else {
            LibraryChange::SetFavorite { path, favorite }
        };
        self.library.update(cx, |library, cx| library.change(change, cx));
    }

    fn run_menu(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::NewFile => return cx.emit(Choice::New),
            Command::OpenFile => return cx.emit(Choice::Browse(false)),
            Command::OpenFolder => return cx.emit(Choice::Browse(true)),
            _ => {}
        }
        if let Command::Filter(group) = command {
            self.group_filter = group;
            self.dismiss_menu(window, cx);
            self.refresh(None, cx);
            return;
        }
        let Some(menu) = &mut self.menu else { return; };
        if matches!(command, Command::Groups) {
            menu.page = Page::Groups;
            menu.selected = None;
            menu.scroll = ScrollHandle::new();
            cx.notify();
            return;
        }
        if matches!(command, Command::Create) {
            let locale = ToolbarLocale::current(cx);
            let name = cx.new(|cx| {
                let mut field = TextField::new(locale.app_text("home.groupName"), cx);
                field.set_settings_style();
                field
            });
            let input = cx.subscribe_in(&name, window, |picker, field, event, window, cx| {
                if field.read(cx).is_composing() { return; }
                match event {
                    FieldEvent::Changed => cx.notify(),
                    FieldEvent::Cancel => picker.dismiss_menu(window, cx),
                    FieldEvent::Submit { .. } => picker.save_group(window, cx),
                }
            });
            window.focus(&name.focus_handle(cx), cx);
            menu.page = Page::Create { name, _input: input };
            cx.notify();
            return;
        }
        let Some(item) = menu.item.clone() else { return };
        self.dismiss_menu(window, cx);
        let path = item.path.clone();
        let change = match command {
            Command::NewWindow => return cx.emit(Choice::OpenWindow(path, folder(&item))),
            Command::Favorite => return self.toggle_favorite(&item, cx),
            Command::ToTop => LibraryChange::Organize(Organize::Favorite { path, before: None, after: None }),
            Command::Assign(id) => LibraryChange::Organize(Organize::Assign(path, id)),
            Command::Reveal => return crate::ui::file_manager::reveal(path, cx, |_, message, cx| {
                cx.emit(Choice::RevealError(message));
            }),
            Command::Copy => return cx.write_to_clipboard(gpui::ClipboardItem::new_string(display_path(&path))),
            Command::Archive => LibraryChange::Organize(Organize::Archive(path, !item.archived)),
            Command::Remove => LibraryChange::Remove { path, folder: folder(&item) },
            Command::Groups | Command::Create | Command::Filter(_) |
            Command::NewFile | Command::OpenFile | Command::OpenFolder => unreachable!(),
        };
        self.library.update(cx, |library, cx| library.change(change, cx));
    }

    fn save_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Menu { item, page: Page::Create { name, .. }, .. }) = &self.menu else { return; };
        let field = name.read(cx);
        if field.is_composing() || !valid_name(&field.content, &self.library.read(cx).snapshot.catalog.groups) {
            return;
        }
        let assign = item.as_ref().map(|item| item.path.clone());
        let edit = Organize::Group { id: None, name: field.content.trim().to_owned(), assign };
        self.dismiss_menu(window, cx);
        self.library.update(cx, |library, cx| library.change(LibraryChange::Organize(edit), cx));
    }

    pub(super) fn menu_key(&mut self, event: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.menu else { return; };
        // 新建分组时只让名字输入框处理组字、回车和退出。
        if matches!(menu.page, Page::Create { .. }) { return; }
        cx.stop_propagation();
        let key = event.keystroke.key.as_str();
        let rows = menu.rows(ToolbarLocale::current(cx), &self.library.read(cx).snapshot.catalog.groups);
        match key {
            "escape" | "tab" => self.dismiss_menu(window, cx),
            "up" | "down" => {
                let n = rows.len();
                let index = if key == "up" { menu.selected.map_or(n - 1, |i| (i + n - 1) % n) }
                    else { menu.selected.map_or(0, |i| (i + 1) % n) };
                menu.selected = Some(index);
                menu.scroll.scroll_to_item(index);
                cx.notify();
            }
            "enter" | "space" | "right" => {
                if let Some(&(_, command, _)) = menu.selected.and_then(|i| rows.get(i))
                    && (key != "right" || matches!(command, Command::Groups)) {
                    self.run_menu(command, window, cx);
                }
            }
            "left" if matches!(menu.page, Page::Groups) => {
                menu.page = Page::Actions;
                menu.selected = None;
                menu.scroll = ScrollHandle::new();
                cx.notify();
            }
            _ => {}
        }
    }

    pub(super) fn menu_overlay(
        &self, window: &mut Window, theme: &Theme, locale: ToolbarLocale, cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        let groups = &self.library.read(cx).snapshot.catalog.groups;
        let layer = div().id("quick-menu-layer").absolute().inset_0().occlude().track_focus(&menu.focus)
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Left, cx.listener(|picker, _, window, cx| {
                cx.stop_propagation();
                picker.dismiss_menu(window, cx);
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(|picker, _, window, cx| {
                cx.stop_propagation();
                picker.dismiss_menu(window, cx);
            }));
        let panel = div().id("quick-menu-panel").occlude().flex().flex_col().rounded(px(9.))
            .bg(theme.dropdown_bg).border_1().border_color(theme.dropdown_border)
            .shadow(vec![theme.floating_shadow.clone()]).text_size(px(13.)).text_color(theme.fg)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
        if let Page::Create { name, .. } = &menu.page {
            let field = name.read(cx);
            let valid = !field.is_composing() && valid_name(&field.content, groups);
            let kind = if valid { ButtonKind::Primary } else { ButtonKind::Disabled };
            let size = window.viewport_size();
            let dialog = panel.w(px(336.)).max_w(size.width - px(24.)).max_h(size.height - px(24.))
                .overflow_y_scroll().p(px(16.)).gap(px(12.))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(locale.app_text("home.addGroup")))
                .child(name.clone())
                .when(!valid && !field.is_composing() && !field.content.is_empty(), |el| {
                    el.child(div().text_color(theme.muted).child(locale.app_text("home.invalidGroup")))
                })
                .child(div().flex().justify_end().gap(px(8.))
                    .child(button("quick-group-cancel", locale.app_text("shortcuts.cancel"), None, ButtonKind::Ghost, theme)
                        .on_click(cx.listener(|picker, _, window, cx| picker.dismiss_menu(window, cx))))
                    .child(button("quick-group-save", locale.app_text("shortcuts.save"), None, kind, theme)
                        .on_click(cx.listener(|picker, _, window, cx| picker.save_group(window, cx)))));
            return Some(layer.flex().items_center().justify_center().child(dialog).into_any_element());
        }
        let rows = menu.rows(locale, groups);
        let launch = matches!(menu.page, Page::Launch);
        let panel = panel.w(px(if launch { 216. } else { 248. })).p(px(5.)).track_scroll(&menu.scroll)
            .children(rows.into_iter().enumerate().map(|(i, (label, command, checked))| {
                let shortcut = match command {
                    Command::NewFile => Some(("new-file", IconName::FilePlus)),
                    Command::OpenFile => Some(("open-file", IconName::FolderOpen)),
                    Command::OpenFolder => Some(("open-folder", IconName::FolderPlus)),
                    _ => None,
                };
                div().id(("quick-menu-action", i)).cursor_pointer().h(px(30.)).flex_none().flex()
                    .items_center().px(px(9.)).rounded(px(6.))
                    .when(menu.selected == Some(i), |el| el.bg(theme.hover))
                    .hover(|s| s.bg(theme.hover))
                    .when_some(shortcut, |row, (_, symbol)| row.gap(px(7.)).child(icon(symbol, 15., theme.muted)))
                    .child(div().flex_1().min_w_0().truncate().child(label.to_owned()))
                    .when_some(shortcut, |row, (key, _)| row.child(div().text_size(px(11.)).text_color(theme.muted)
                        .child(crate::ui::shortcuts::current(key, cx))))
                    .when(label.chars().count() > 18, |row| row.tooltip(tooltip(label.to_owned())))
                    .when(checked, |row| row.child(icon(IconName::Check, 15., theme.accent)))
                    .when(matches!(command, Command::Groups), |row| row.child(icon(IconName::ChevronRight, 14., theme.muted)))
                    .on_click(cx.listener(move |picker, _, window, cx| {
                        cx.stop_propagation();
                        picker.run_menu(command, window, cx);
                    }))
            }));
        let anchor = PopupAnchor::Bounds(gpui::Bounds::new(menu.position, gpui::size(px(0.), px(0.))));
        Some(layer.child(popup("quick-menu", anchor, PopupPlacement::BelowLeft, panel, reduced_motion(cx))).into_any_element())
    }
}
