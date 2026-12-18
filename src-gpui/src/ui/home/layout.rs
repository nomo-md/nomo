//! 主页导航、工具栏与轻量列表。卡片仍由原生文档和文件夹组件绘制。
use super::menus::Menu;
use super::views::{Filter, display_path, parent_hint};
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn age(time: u64, locale: ToolbarLocale) -> String {
    if time == 0 {
        return String::new();
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let seconds = now.saturating_sub(time / 1000);
    let (key, count) = match seconds {
        0..60 => return locale.app_text("review.now").into(),
        60..3600 => ("review.minutes", seconds / 60),
        3600..86400 => ("review.hours", seconds / 3600),
        _ => ("review.days", seconds / 86400),
    };
    locale.app_format(key, &[("count", &count.to_string())])
}

impl Home {
    pub(super) fn detail(&self, path: &Path, mut title: String) -> SharedString {
        if let Some(hint) = self.browser.hints.get(path) {
            title.push_str(" · ");
            title.push_str(hint);
        }
        title.into()
    }

    pub(super) fn sidebar(&self, width: f32, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let locale = ToolbarLocale::current(cx);
        let nav = [
            (Page::Recent, "home.title", IconName::Home),
            (Page::Folders, "home.folders", IconName::Folder),
            (Page::Archive, "home.archived", IconName::Archive),
            (Page::Favorites, "home.favorites", IconName::Star),
        ];
        let rows = nav
            .into_iter()
            .map(|(page, label, symbol)| {
                let active = self.page() == page;
                let favorite = page == Page::Favorites;
                let color = if active { theme.accent } else { theme.fg };
                sidebar_row()
                    .id(label)
                    .h(px(35.))
                    .px(px(12.))
                    .gap(px(10.))
                    .cursor_pointer()
                    .flex_none()
                    .text_color(color)
                    .text_size(px(14.))
                    .when(favorite, |row| row.mt(px(16.)))
                    .when(active, |row| row.bg(theme.sidebar_active).font_weight(FontWeight::SEMIBOLD))
                    .when(!active, |row| row.hover(|r| r.bg(theme.hover)))
                    .child(icon(symbol, 16., if active { color } else { theme.muted }))
                    .child(div().flex_1().min_w(px(0.)).truncate().child(locale.app_text(label)))
                    .when(favorite, |row| row.child(icon(IconName::ChevronRight, 14., theme.muted)))
                    .on_click(cx.listener(move |home, _, window, cx| home.navigate(page, window, cx)))
            })
            .collect::<Vec<_>>();
        div()
            .id("home-sections")
            .w(px(width))
            .h_full()
            .overflow_y_scroll()
            .pt(px(10.))
            .flex()
            .flex_col()
            .gap(px(3.))
            .children(rows)
            .children(
                self.views
                    .shortcuts
                    .iter()
                    .map(|entry| div().flex_none().pl(px(8.)).child(self.favorite_row(entry, width - 8., theme, cx))),
            )
            .into_any_element()
    }

    fn switcher(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let locale = ToolbarLocale::current(cx);
        div().flex_none().w(px(80.)).h(px(30.)).flex().p(px(3.)).bg(theme.rail_bg).rounded(px(8.)).children(
            [(false, "home.list", IconName::List), (true, "home.cards", IconName::Grid)].into_iter().map(
                |(cards, key, symbol)| {
                    let active = self.views.cards == cards;
                    div()
                        .id(key)
                        .flex_1()
                        .h_full()
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .when(active, |el| el.bg(theme.surface).shadow_sm())
                        .when(!active, |el| el.hover(|s| s.bg(theme.hover)))
                        .child(icon(symbol, 16., if active { theme.accent } else { theme.muted }))
                        .tooltip(tooltip(locale.app_text(key)))
                        .on_click(cx.listener(move |home, _, _, cx| home.set_cards(cards, cx)))
                },
            ),
        )
    }

    fn resume_path(&self) -> Option<&Path> {
        if self.views.cards || self.page() != Page::Recent {
            return None;
        }
        self.resume.as_ref()?.1.as_deref()
    }

    fn page_title(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let locale = ToolbarLocale::current(cx);
        div().flex().min_w_0().items_center().gap(px(6.))
            .child(
                div()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .opacity(self.title_opacity)
                    .child(locale.app_text(self.page().title())),
            )
            .child(
                small_icon_button("home-more", IconName::More, false, theme)
                    .size(px(26.))
                    .tooltip(tooltip(locale.app_text("shortcuts.more")))
                    .on_click(cx.listener(|home, event: &gpui::ClickEvent, window, cx| {
                        home.show_menu(Menu::More, event.position(), window, cx)
                    })),
            )
    }

    pub(super) fn header(&mut self, width: f32, padding: f32, window: &Window, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let locale = ToolbarLocale::current(cx);
        let focused = self.views.query.read(cx).focus_handle(cx).is_focused(window);
        let search = div()
            .id("home-search")
            .min_w(px(0.))
            .w_full()
            .max_w(px(380.))
            .h(px(34.))
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .rounded(px(8.))
            .bg(theme.rail_bg)
            .border_1()
            .border_color(if focused { theme.accent } else { theme.rail_bg })
            .child(icon(IconName::Search, 16., theme.muted))
            .child(div().flex_1().min_w(px(0.)).child(self.views.query.clone()))
            .when(!self.views.query.read(cx).content.is_empty(), |el| {
                el.child(small_icon_button("clear-home-search", IconName::Close, false, theme).on_click(cx.listener(
                    |home, _, window, cx| {
                        cx.stop_propagation();
                        home.escape(window, cx)
                    },
                )))
            })
            .on_click(cx.listener(|home, _, window, cx| home.views.query.read(cx).focus_handle(cx).focus(window, cx)));
        let open = button("home-open", locale.app_text("home.open"), None, ButtonKind::Ghost, theme)
            .flex_none()
            .child(icon(IconName::ChevronDown, 14., theme.muted))
            .on_click(cx.listener(|home, event: &gpui::ClickEvent, window, cx| {
                home.show_menu(Menu::Open, event.position(), window, cx)
            }));
        let create = button("home-new", locale.app_text("home.new"), Some(IconName::Plus), ButtonKind::Primary, theme)
            .min_w(px(80.))
            .flex_none()
            .on_click(cx.listener(|_, _, _, cx| cx.emit(HomeEvent::NewFile)));
        let top = div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(search)
            .child(div().flex_1())
            .child(open)
            .child(create);
        let page = self.page();
        let compact = width < 650.;
        let resume_in_list =
            self.resume_path().is_some_and(|path| self.browser.grid.iter().any(|node| node.entry.path == path));
        let history = self.history_layout(width - 2. * padding, window);
        let title = if history.is_some() {
            self.history_title(theme, cx).into_any_element()
        } else {
            self.page_title(theme, cx).into_any_element()
        };
        let second =
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(title)
                .when(self.restore_layout, |row| {
                    row.child(
                        button(
                            "home-restore-layout",
                            if compact { "" } else { locale.text("tab_restore_layout") },
                            Some(IconName::Columns),
                            ButtonKind::Ghost,
                            theme,
                        )
                        .tooltip(tooltip(locale.text("tab_restore_layout")))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(HomeEvent::Restore))),
                    )
                })
                .when_some(self.resume.as_ref().filter(|_| !resume_in_list), |row, (title, _)| {
                    row.child(
                        button(
                            "home-resume",
                            if compact { "" } else { locale.app_text("home.resume") },
                            Some(IconName::SquarePen),
                            ButtonKind::Ghost,
                            theme,
                        )
                        .tooltip(tooltip(format!("{} · {title}", locale.app_text("home.resume"))))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(HomeEvent::Resume))),
                    )
                })
                .child(div().flex_1())
                .when(page == Page::Folders, |row| {
                    let label = match self.views.projection.filter {
                        Filter::All => locale.app_text("home.all"),
                        Filter::Ungrouped => locale.app_text("home.ungrouped"),
                        Filter::Group(id) => self
                            .snapshot
                            .catalog
                            .groups
                            .iter()
                            .find(|(key, _)| *key == id)
                            .map_or("", |(_, name)| name.as_str()),
                    };
                    row.child(
                        div()
                            .id("home-group-filter")
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .min_w(px(0.))
                            .max_w(px(154.))
                            .gap(px(6.))
                            .h(px(30.))
                            .px(px(8.))
                            .rounded(px(6.))
                            .text_color(theme.muted)
                            .text_size(px(13.))
                            .hover(|s| s.bg(theme.hover))
                            .child(div().min_w(px(0.)).truncate().child(label.to_owned()))
                            .child(icon(IconName::ChevronDown, 14., theme.muted))
                            .on_click(cx.listener(|home, event: &gpui::ClickEvent, window, cx| {
                                home.show_menu(Menu::Filter, event.position(), window, cx)
                            })),
                    )
                })
                .when(page == Page::Search, |row| {
                    row.child(div().text_size(px(12.)).text_color(theme.muted).mr(px(6.)).child(
                        locale.app_format("home.folderItems", &[("count", &self.browser.grid.len().to_string())]),
                    ))
                })
                .child(self.switcher(theme, cx));
        let toolbar = div().flex_none().w_full().flex().flex_col().gap(px(15.)).child(top).child(second);
        let Some(layout) = history else { return toolbar; };
        div().flex_none().w_full().flex().flex_col()
            .child(toolbar)
            .child(self.folder_history(layout, theme, cx))
            .child(self.page_title(theme, cx).mt(px(4.)))
    }

    pub(super) fn list_row(&self, node: &Node, row_width: f32, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let path = &node.entry.path;
        let open = path.clone();
        let star_path = path.clone();
        let folder = node.directory;
        let active = !folder && self.resume_path() == Some(path);
        let manage = folder && self.page() == Page::Folders;
        let archive = folder && self.page() == Page::Archive;
        let favorite = self.card_favorite(path, folder).active;
        let selected = self.views.selected.as_ref() == Some(path);
        let locale = ToolbarLocale::current(cx);
        let name = if folder {
            entry_name(path)
        } else {
            self.views.projection.titles.get(path).cloned().unwrap_or_else(|| document_name(path))
        };
        let stacked = row_width < STACKED_LIST_WIDTH;
        let width = row_width - 2. * LIST_ROW_INSET;
        let hint = self.browser.hints.get(path).cloned().unwrap_or_else(|| parent_hint(path));
        let group = self.snapshot.catalog.group_name(path).unwrap_or(locale.app_text("home.ungrouped")).to_owned();
        let group_path = path.clone();
        let archive_path = path.clone();
        let time = if self.page() == Page::Archive {
            self.snapshot.catalog.archives.get(path).copied().unwrap_or_default() as u64
        } else {
            node.entry.opened
        };
        let star = div()
            .id((gpui::ElementId::Path(path.as_path().into()), "list-star"))
            .size(px(26.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .rounded(px(6.))
            .hover(|r| r.bg(theme.hover))
            .child(icon(
                if favorite { IconName::StarFilled } else { IconName::Star },
                15.,
                if favorite { theme.accent } else { theme.muted },
            ))
            .when(!favorite, |b| b.invisible().group_hover("home-list-row", |s| s.visible()))
            .tooltip(tooltip(locale.app_text(match (folder, favorite) {
                (true, true) => "home.unfavoriteFolder",
                (true, false) => "home.favoriteFolder",
                (false, true) => "home.unfavorite",
                _ => "home.favorite",
            })))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |home, _, _, cx| {
                cx.stop_propagation();
                home.set_favorite(star_path.clone(), folder, !favorite, cx)
            }));
        let label = div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .justify_center()
            .child(div().w_full().truncate().text_color(theme.fg).text_size(px(14.)).line_height(px(19.)).child(name))
            .when(stacked && !hint.is_empty(), |col| {
                col.child(
                    div()
                        .w_full()
                        .truncate()
                        .text_color(theme.muted)
                        .text_size(px(11.))
                        .line_height(px(15.))
                        .child(hint.clone()),
                )
            });
        let row = div()
            .id((gpui::ElementId::Path(path.as_path().into()), "home-record"))
            .group("home-list-row")
            .w_full()
            .h(px(list_row_height(row_width) - LIST_ROW_GAP))
            .px(px(LIST_ROW_INSET))
            .flex()
            .items_center()
            .gap(px(12.))
            .rounded(px(8.))
            .cursor_pointer()
            .when(selected, |el| el.bg(theme.sidebar_active))
            .when(!selected, |el| el.hover(|s| s.bg(theme.hover)))
            .when(self.dragging.as_ref() == Some(path) && !self.grid_drag.committing, |el| el.opacity(0.0))
            .when(self.still(path), |row| row.tooltip(tooltip(display_path(path))))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(icon(
                        if active { IconName::SquarePen } else { navigation::entry_icon(path, folder) },
                        17.,
                        if folder || active { theme.accent } else { theme.muted },
                    ))
                    .child(label),
            )
            .when(!stacked, |r| {
                r.child(
                    div()
                        .w(px((width * if manage { 0.22 } else { 0.32 }).min(300.)))
                        .min_w(px(0.))
                        .truncate()
                        .text_color(theme.muted)
                        .text_size(px(12.))
                        .child(hint),
                )
            })
            .when(manage, |r| {
                r.child(
                    div()
                        .id((gpui::ElementId::Path(path.as_path().into()), "folder-group"))
                        .w(px(if width > 520. { 136. } else { 90. }))
                        .min_w(px(0.))
                        .flex()
                        .gap(px(5.))
                        .items_center()
                        .justify_end()
                        .text_size(px(12.))
                        .text_color(theme.muted)
                        .rounded(px(5.))
                        .px(px(5.))
                        .h(px(27.))
                        .hover(|s| s.bg(theme.hover))
                        .child(div().min_w(px(0.)).truncate().child(group))
                        .child(icon(IconName::ChevronDown, 13., theme.muted))
                        .tooltip(tooltip(locale.app_text("home.assign")))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |home, event: &gpui::ClickEvent, window, cx| {
                            cx.stop_propagation();
                            home.show_menu(Menu::Assign(group_path.clone()), event.position(), window, cx)
                        })),
                )
            })
            .when(active, |r| {
                r.child(
                    div()
                        .w(px(104.))
                        .min_w(px(0.))
                        .truncate()
                        .text_right()
                        .text_color(theme.accent)
                        .text_size(px(13.))
                        .child(locale.app_text("home.resume")),
                )
            })
            .when(!active && !manage && width > 440., |r| {
                r.child(
                    div()
                        .w(px(104.))
                        .text_right()
                        .truncate()
                        .text_color(theme.muted)
                        .text_size(px(12.))
                        .child(age(time, locale)),
                )
            })
            .child(star)
            .when(manage || archive, |r| {
                r.child(
                    div()
                        .id((gpui::ElementId::Path(path.as_path().into()), "folder-archive"))
                        .h(px(28.))
                        .flex_none()
                        .px(px(7.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .text_size(px(12.))
                        .text_color(theme.accent)
                        .hover(|s| s.bg(theme.sidebar_active))
                        .when(manage, |b| {
                            b.invisible().group_hover("home-list-row", |s| s.visible()).child(icon(
                                IconName::Archive,
                                16.,
                                theme.muted,
                            ))
                        })
                        .when(archive, |b| b.child(locale.app_text("home.restoreShort")))
                        .tooltip(tooltip(locale.app_text(if archive { "home.restore" } else { "home.archive" })))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |home, _, _, cx| {
                            cx.stop_propagation();
                            home.organize(library::Organize::Archive(archive_path.clone(), !archive), cx)
                        })),
                )
            })
            .on_click(cx.listener(move |home, _, _, cx| {
                if active { cx.emit(HomeEvent::Resume) } else { home.open_node(open.clone(), folder, cx) }
            }));
        self.draggable(row, node, None, None, row_width, cx).into_any_element()
    }

    pub(super) fn empty(&self, loading: bool, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let locale = ToolbarLocale::current(cx);
        let (symbol, key) = match self.page() {
            Page::Recent => (IconName::BookOpenText, "home.empty"),
            Page::Folders => (IconName::Folder, "home.noFolders"),
            Page::Favorites => (IconName::Star, "home.noFavorites"),
            Page::Archive => (IconName::Archive, "home.noArchives"),
            Page::Search => (IconName::Search, "home.noResults"),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(14.))
            .child(
                div()
                    .size(px(52.))
                    .rounded(px(14.))
                    .bg(theme.sidebar_active)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(symbol, 24., theme.accent)),
            )
            .child(div().text_size(px(14.)).text_color(theme.muted).child(locale.app_text(if loading {
                "home.loading"
            } else {
                key
            })))
            .when(!loading && self.page() == Page::Recent, |el| {
                el.child(
                    button(
                        "home-first-open",
                        locale.app_text("home.openFile"),
                        Some(IconName::FileText),
                        ButtonKind::Secondary,
                        theme,
                    )
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(HomeEvent::OpenFile))),
                )
            })
            .when(!loading && self.page() == Page::Folders, |el| {
                el.child(
                    button(
                        "home-first-folder",
                        locale.app_text("home.openFolder"),
                        Some(IconName::FolderOpen),
                        ButtonKind::Secondary,
                        theme,
                    )
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(HomeEvent::OpenFolder))),
                )
            })
            .into_any_element()
    }
}
