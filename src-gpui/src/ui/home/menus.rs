//! 主页菜单复用现有弹层定位。清理入口和删除分组都不操作磁盘文件。
use super::views::{Filter, display_path};
use super::*;
use crate::ui::dialogs::{compact::{self, Role, dialog_px, scaled}, focus_ring};
use crate::ui::popup::{PopupAnchor, PopupPlacement, popup};
use crate::ui::text_field::TextField;
use gpui::{Pixels, Point};
use library::Organize;

#[derive(Clone)]
pub(super) enum Menu {
    Open,
    More,
    Filter,
    Item(PathBuf, bool),
    Assign(PathBuf),
}

#[derive(Clone)]
pub(super) enum Overlay {
    Menu(Menu, Point<Pixels>),
    Group(Option<i64>, Option<PathBuf>),
    Delete(i64),
    Clear(bool),
    Missing { message: UiMessage, path: PathBuf, folder: bool, expanded: bool },
}

#[derive(Clone)]
enum Command {
    Emit(HomeEvent),
    Navigate(Page),
    Refresh,
    Filter(Filter),
    Assign(PathBuf),
    Edit(Organize),
    Dialog(Overlay),
    Favorite(PathBuf, bool, bool),
    Open(PathBuf, bool),
    Copy(PathBuf),
    Reveal(PathBuf),
    Remove(PathBuf, bool),
}

struct Choice {
    label: String,
    command: Command,
    checked: bool,
}

// 主页和精简模式使用同一份分组规则，重命名时允许沿用当前组名。
pub(in crate::ui) fn group_name_error(name: &str, id: Option<i64>, groups: &[(i64, String)]) -> Option<&'static str> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 48 || name.chars().any(char::is_control) {
        return Some("home.invalidGroup");
    }
    let key = name.to_lowercase();
    groups.iter().any(|(other, old)| Some(*other) != id && old.to_lowercase() == key)
        .then_some("compact.home.duplicateGroup")
}

fn library_panel(theme: &Theme, window: &Window) -> gpui::Stateful<gpui::Div> {
    let size = window.viewport_size();
    compact::panel(theme, 344.).id("home-panel").occlude()
        .max_w((size.width - px(24.)).max(px(0.))).max_h((size.height - px(24.)).max(px(0.)))
        .overflow_y_scroll()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

pub(in crate::ui) fn group_form(
    name: &Entity<TextField>, id: Option<i64>, groups: &[(i64, String)], theme: &Theme, window: &Window, cx: &App,
) -> (gpui::Stateful<gpui::Div>, Role) {
    let field = name.read(cx);
    let locale = ToolbarLocale::current(cx);
    let error = group_name_error(&field.content, id, groups);
    let role = if field.is_composing() || error.is_some() { Role::Disabled } else { Role::Primary };
    let title = locale.app_text(if id.is_some() { "home.renameGroup" } else { "home.addGroup" });
    let panel = library_panel(theme, window)
        .child(compact::heading(title, theme))
        .child(div().mt(dialog_px(10.)).flex_none().flex().child(name.clone()))
        .when_some(error.filter(|_| !field.is_composing() && !field.content.trim().is_empty()), |el, key| {
            el.child(div().mt(dialog_px(4.)).text_size(dialog_px(12.)).line_height(dialog_px(18.))
                .text_color(theme.danger).child(locale.app_text(key)))
        });
    (panel, role)
}

impl Home {
    pub(super) fn organize(&mut self, edit: Organize, cx: &mut Context<Self>) {
        self.library.update(cx, |library, cx| library.change(Change::Organize(edit), cx));
    }

    pub(super) fn show_menu(
        &mut self,
        menu: Menu,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.views.overlay = Some(Overlay::Menu(menu, position));
        self.focus.focus(window, cx);
        cx.notify()
    }

    pub(super) fn item_menu(
        &mut self,
        path: PathBuf,
        folder: bool,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        self.show_menu(Menu::Item(path, folder), position, window, cx);
    }

    pub(crate) fn missing(&mut self, message: UiMessage, path: PathBuf, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.views.overlay = Some(Overlay::Missing { message, path, folder, expanded: false });
        self.focus.focus(window, cx);
        cx.notify()
    }

    fn choices(&self, menu: &Menu, locale: ToolbarLocale) -> Vec<Choice> {
        use Command::*;
        let catalog = &self.snapshot.catalog;
        let mut rows = Vec::new();
        let mut add =
            |key, command| rows.push(Choice { label: locale.app_text(key).to_owned(), command, checked: false });
        match menu {
            Menu::Open => {
                add("home.openFile", Emit(HomeEvent::OpenFile));
                add("home.openFolder", Emit(HomeEvent::OpenFolder));
            }
            Menu::More => {
                if !self.sidebar_frame.target_visible {
                    for page in [Page::Recent, Page::Folders, Page::Archive, Page::Favorites] {
                        if self.page() != page {
                            add(page.title(), Navigate(page))
                        }
                    }
                }
                add("home.refresh", Refresh);
                match self.page() {
                    Page::Recent if !self.snapshot.recent.is_empty() => {
                        add("chrome.clearRecentFiles", Dialog(Overlay::Clear(false)))
                    }
                    Page::Folders => {
                        add("home.addGroup", Dialog(Overlay::Group(None, None)));
                        if self.snapshot.folders.iter().any(|e| !catalog.is_archived(&e.path)) {
                            add("home.clearFolders", Dialog(Overlay::Clear(true)))
                        }
                    }
                    _ => {}
                }
            }
            Menu::Filter | Menu::Assign(_) => {
                let mut group = |label: &str, filter: views::Filter| {
                    let (command, checked) = if let Menu::Assign(path) = menu {
                        let id = match filter {
                            views::Filter::Group(id) => Some(id),
                            _ => None,
                        };
                        (Edit(Organize::Assign(path.clone(), id)), catalog.members.get(path).copied() == id)
                    } else {
                        (Filter(filter), self.views.projection.filter == filter)
                    };
                    rows.push(Choice { label: label.into(), command, checked });
                };
                if matches!(menu, Menu::Filter) {
                    group(locale.app_text("home.all"), views::Filter::All)
                }
                group(locale.app_text("home.ungrouped"), views::Filter::Ungrouped);
                for (id, name) in &catalog.groups {
                    group(name, views::Filter::Group(*id))
                }
                let mut edit =
                    |key, command| rows.push(Choice { label: locale.app_text(key).into(), command, checked: false });
                let target = if let Menu::Assign(path) = menu { Some(path.clone()) } else { None };
                edit("home.addGroup", Dialog(Overlay::Group(None, target)));
                if matches!(menu, Menu::Filter)
                    && let views::Filter::Group(id) = self.views.projection.filter
                {
                    edit("home.renameGroup", Dialog(Overlay::Group(Some(id), None)));
                    if catalog.groups.first().is_some_and(|g| g.0 != id) {
                        edit("home.up", Edit(Organize::ShiftGroup(id, true)))
                    }
                    if catalog.groups.last().is_some_and(|g| g.0 != id) {
                        edit("home.down", Edit(Organize::ShiftGroup(id, false)))
                    }
                    edit("home.deleteGroup", Dialog(Overlay::Delete(id)));
                }
            }
            Menu::Item(path, folder) => {
                let folder = *folder;
                let root = folder && catalog.roots.contains(path);
                let favorite = self.card_favorite(path, folder).active;
                add("home.open", Open(path.clone(), folder));
                add("home.newWindow", Emit(HomeEvent::OpenWindow(path.clone(), folder)));
                let key = match (folder, favorite) {
                    (true, true) => "home.unfavoriteFolder",
                    (true, false) => "home.favoriteFolder",
                    (false, true) => "home.unfavorite",
                    _ => "home.favorite",
                };
                add(key, Favorite(path.clone(), folder, !favorite));
                if favorite {
                    add("home.toTop", Edit(Organize::Favorite { path: path.clone(), before: None, after: None }))
                }
                if root {
                    add("home.assign", Assign(path.clone()))
                }
                if !crate::webdav::is_remote(path) {
                    add("tree.reveal", Reveal(path.clone()))
                }
                add("tree.copyPath", Copy(path.clone()));
                if root {
                    let archived = catalog.is_archived(path);
                    add(
                        if archived { "home.restore" } else { "home.archive" },
                        Edit(Organize::Archive(path.clone(), !archived)),
                    );
                    if !archived {
                        add("home.removeFolder", Remove(path.clone(), true))
                    }
                } else if !folder && self.snapshot.recent.iter().any(|entry| entry.path == *path) {
                    add("home.removeRecent", Remove(path.clone(), false))
                }
            }
        }
        rows
    }

    fn execute(&mut self, command: Command, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.views.overlay = None;
        match command {
            Command::Navigate(page) => self.navigate(page, window, cx),
            Command::Emit(event) => cx.emit(event),
            Command::Open(path, folder) => self.open_node(path, folder, cx),
            Command::Edit(edit) => self.organize(edit, cx),
            Command::Refresh => self.refresh(cx),
            Command::Filter(filter) => self.filter(filter, cx),
            Command::Assign(path) => self.show_menu(Menu::Assign(path), position, window, cx),
            Command::Favorite(path, folder, active) => self.set_favorite(path, folder, active, cx),
            Command::Copy(path) => cx.write_to_clipboard(gpui::ClipboardItem::new_string(display_path(&path))),
            Command::Reveal(path) => crate::ui::file_manager::reveal(path, cx, |home, message, cx| {
                home.browser.error = Some(message.into());
                cx.notify()
            }),
            Command::Remove(path, folder) => {
                self.library.update(cx, |library, cx| library.change(Change::Remove { path, folder }, cx))
            }
            Command::Dialog(dialog) => {
                self.views.removal_focus = None;
                if let Overlay::Group(id, _) = dialog {
                    let name =
                        self.snapshot.catalog.groups.iter().find(|g| Some(g.0) == id).map_or("", |g| g.1.as_str());
                    self.views.name.update(cx, |input, cx| input.set_text(name, cx));
                    self.views.name.read(cx).focus_handle(cx).focus(window, cx);
                }
                self.views.overlay = Some(dialog)
            }
        }
        cx.notify();
    }

    pub(super) fn accept_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.views.overlay.clone() {
            Some(Overlay::Group(id, assign)) => {
                let field = self.views.name.read(cx);
                if field.is_composing() || group_name_error(&field.content, id, &self.snapshot.catalog.groups).is_some() {
                    return;
                }
                let name = field.content.trim().to_owned();
                self.organize(Organize::Group { id, name, assign }, cx)
            }
            Some(Overlay::Delete(id)) => self.organize(Organize::DeleteGroup(id), cx),
            Some(Overlay::Clear(folder)) => self.library.update(cx, |library, cx| {
                library.change(if folder { Change::ClearFolders } else { Change::ClearRecent }, cx)
            }),
            Some(Overlay::Missing { folder, .. }) => {
                cx.emit(if folder { HomeEvent::OpenFolder } else { HomeEvent::OpenFile })
            }
            _ => return,
        }
        self.escape(window, cx)
    }

    pub(super) fn overlay(&self, window: &Window, theme: &Theme, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let locale = ToolbarLocale::current(cx);
        let overlay = self.views.overlay.as_ref()?;
        let layer = div()
            .id("home-overlay")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|home, _, window, cx| {
                    cx.stop_propagation();
                    home.escape(window, cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|home, _, window, cx| {
                    cx.stop_propagation();
                    home.escape(window, cx)
                }),
            );
        let mut footer = compact::footer();
        let mut location = None;
        let confirm = |title: String, message: String| library_panel(theme, window)
            .child(compact::heading(title, theme))
            .child(compact::body(message, theme).mt(dialog_px(4.)));
        let (panel, ok, role) = match overlay {
            Overlay::Menu(menu, pos) => {
                let position = *pos;
                let choices = self.choices(menu, locale);
                let panel = div().id("home-panel").occlude().flex().flex_col().rounded(px(10.))
                    .bg(theme.dropdown_bg).shadow(vec![theme.floating_shadow.clone()])
                    .border_1().border_color(theme.dropdown_border).text_size(px(13.)).text_color(theme.fg)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
                let panel = panel.w(px(if matches!(menu, Menu::Open) { 166. } else { 246. })).p(px(5.)).children(
                    choices.into_iter().enumerate().map(|(i, choice)| {
                        div()
                            .id(("home-action", i))
                            .cursor_pointer()
                            .h(px(32.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .px(px(10.))
                            .rounded(px(6.))
                            .hover(|s| s.bg(theme.hover))
                            .child(div().flex_1().min_w(px(0.)).truncate().child(choice.label))
                            .when(choice.checked, |row| row.child(icon(IconName::Check, 15., theme.accent)))
                            .on_click(cx.listener(move |home, _, window, cx| {
                                cx.stop_propagation();
                                home.execute(choice.command.clone(), position, window, cx)
                            }))
                    }),
                );
                let anchor = PopupAnchor::Bounds(gpui::Bounds::new(position, gpui::size(px(0.), px(0.))));
                let placement = if matches!(menu, Menu::Open | Menu::Filter) {
                    PopupPlacement::BelowRight
                } else {
                    PopupPlacement::BelowLeft
                };
                return Some(
                    layer.child(popup("home-menu", anchor, placement, panel, reduced_motion(cx))).into_any_element(),
                );
            }
            Overlay::Group(id, _) => {
                let (form, role) = group_form(&self.views.name, *id, &self.snapshot.catalog.groups, theme, window, cx);
                (form, if id.is_some() { "shortcuts.save" } else { "home.new" }, role)
            }
            Overlay::Delete(id) => {
                let name = self.snapshot.catalog.groups.iter().find(|g| g.0 == *id).map_or("", |g| g.1.as_str());
                let title = locale.app_format("compact.home.deleteGroup", &[("name", name)]);
                (confirm(title, locale.app_text("compact.home.deleteGroupHint").into()), "home.deleteGroup", Role::Danger)
            }
            Overlay::Clear(folder) => {
                let (title, hint) = if *folder {
                    ("compact.home.clearFolders", "compact.home.clearFoldersHint")
                } else {
                    ("compact.home.clearRecent", "compact.home.clearRecentHint")
                };
                (confirm(locale.app_text(title).into(), locale.app_text(hint).into()), "compact.home.clear", Role::Danger)
            }
            Overlay::Missing { message, path, folder, expanded } => {
                let (title, hint) = if matches!(message.key(), "home.fileMissing" | "home.folderMissing") {
                    let title = locale.app_format("compact.missingTitle", &[("name", &entry_name(path))]);
                    let hint = if *folder { "compact.home.folderMissing" } else { "compact.home.fileMissing" };
                    (title, locale.app_text(hint).into())
                } else {
                    (locale.app_text("home.unavailable").into(), message.render(locale))
                };
                let arrow = if *expanded { IconName::ChevronUp } else { IconName::ChevronDown };
                footer = footer.child(compact::action("home-location", locale.app_text("compact.home.location"), Role::Normal, theme)
                    .mr_auto().text_size(dialog_px(12.)).gap(dialog_px(4.)).child(icon(arrow, scaled(14.), theme.muted))
                    .on_click(cx.listener(|home, _, _, cx| {
                        if let Some(Overlay::Missing { expanded, .. }) = &mut home.views.overlay {
                            *expanded = !*expanded;
                            cx.notify();
                        }
                    })));
                if *expanded { location = Some(display_path(path)); }
                (confirm(title, hint), "compact.home.choose", Role::Primary)
            }
        };
        let cancel = locale.app_text("shortcuts.cancel");
        let accept = locale.app_text(ok);
        let focus = self.views.removal_focus.filter(|_| role == Role::Danger);
        let cancel_default = role == Role::Danger && focus != Some(true);
        let cancel_hint = if cancel_default { format!("{cancel}  Esc / Enter") } else { format!("{cancel}  Esc") };
        let panel = panel
            .child(footer
                .child(compact::action("home-dismiss", cancel, Role::Normal, theme).tooltip(tooltip(cancel_hint))
                    .when(focus == Some(false), |el| el.child(focus_ring(theme)))
                    .on_click(cx.listener(|home, _, window, cx| home.escape(window, cx))))
                .child(compact::action("home-accept", accept, role, theme)
                    .when(!cancel_default && role != Role::Disabled, |el| el.tooltip(tooltip(format!("{accept}  Enter"))))
                    .when(focus == Some(true), |el| el.child(focus_ring(theme)))
                    .on_click(cx.listener(|home, _, window, cx| home.accept_dialog(window, cx)))))
            .when_some(location, |el, path| el.child(compact::body(path, theme)
                .mt(dialog_px(4.)).text_size(dialog_px(12.)).line_height(dialog_px(20.))));
        Some(layer.flex().items_center().justify_center().bg(gpui::rgba(0x00000033)).child(panel).into_any_element())
    }
}
