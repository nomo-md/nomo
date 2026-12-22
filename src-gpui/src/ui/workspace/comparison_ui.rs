use super::*;
use crate::ui::components::{TOOLTIP_FONT_SIZE, TOOLTIP_HORIZONTAL_PADDING, pane_divider, press_capture_layers, tooltip_body};
use std::collections::{HashMap, HashSet};
use unicode_segmentation::UnicodeSegmentation;

pub(in crate::ui::workspace) struct PaneFocus {
    keys: [u64; 2],
    handles: [FocusHandle; 2],
    _subscriptions: [Subscription; 2],
}
pub(super) struct TabMenu {
    item: TabItem,
    at: gpui::Point<gpui::Pixels>,
    page: MenuPage,
    focus: FocusHandle,
    selected: usize,
}
#[derive(Clone, Copy, PartialEq)]
enum MenuPage {
    Main,
    Combine,
    Copy,
    Reveal,
    Favorites,
}
#[derive(Clone, Copy)]
enum Choice {
    Page(MenuPage),
    Combine(u64),
    Swap,
    Split,
    Move,
    PopOut,
    Close,
    Others,
    Right,
    All,
    Path(u64, bool),
    SetFavorite(u64, bool),
}

pub(in crate::ui::workspace) struct TabRow {
    pub item: TabItem,
    pub tab: Option<usize>,
    title: SharedString,
    right_title: Option<SharedString>,
    pub dirty: bool,
    pub favorite: bool,
    pub show_member_names: bool,
}

fn comparison_name_widths(available: gpui::Pixels, [left, right]: [gpui::Pixels; 2]) -> [gpui::Pixels; 2] {
    let left = left.min((available / 2.).max(available - right));
    [left, right.min(available - left)]
}

#[derive(IntoElement)]
struct ComparisonTabNames {
    members: [(SharedString, gpui::Div); 2],
    separator: gpui::Hsla,
}

impl gpui::RenderOnce for ComparisonTabNames {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let style = window.text_style();
        let height = style.line_height_in_pixels(window.rem_size());
        let font_size = style.font_size.to_pixels(window.rem_size());
        let measure = move |text: &str, window: &Window| {
            let width = window.text_system().layout_line(text, font_size, &[style.to_run(text.len())], None).width;
            px(width.scale(window.scale_factor()).ceil().as_f32() / window.scale_factor())
        };
        let members = self.members.map(|(name, cell)| {
            let name = if name.contains(['\r', '\n']) { name.replace(['\r', '\n'], " ").into() } else { name };
            (name, cell)
        });
        let natural = members.each_ref().map(|(name, _)| measure(name, window));
        let gap = px(4.);
        let rule = px(1.);
        let separator_space = gap * 2. + rule;
        let preferred = natural[0] + natural[1] + separator_space;
        gpui::canvas(move |bounds, window, cx| {
            // 使用父级排完图标、圆点和关闭键后的实际宽度，也适用于溢出菜单。
            let widths = comparison_name_widths((bounds.size.width - separator_space).max(px(0.)), natural);
            let mut row = div().size_full().flex().items_center().gap(gap).overflow_hidden();
            let ellipsis = (widths != natural).then(|| measure("…", window));
            for (index, (name, cell)) in members.into_iter().enumerate() {
                if index == 1 {
                    row = row.child(div().flex_none().w(rule).h(px(10.)).bg(self.separator));
                }
                let width = widths[index];
                let cell = cell.flex_none().w(width).overflow_hidden().whitespace_nowrap();
                row = row.child(if let Some(ellipsis) = ellipsis.filter(|_| width < natural[index]) {
                    let remaining = (width - ellipsis).max(px(0.));
                    let ends: Vec<_> = name.grapheme_indices(true).map(|(start, _)| start).collect();
                    let count = ends.partition_point(|&end| measure(&name[..end], window) <= remaining);
                    let end = ends[count.saturating_sub(1)];
                    cell.flex().items_center()
                        .child(div().flex_1().min_w_0().overflow_hidden().child(name[..end].to_owned()))
                        .child(div().flex_none().w(ellipsis).child("…"))
                } else {
                    cell.child(name)
                });
            }
            let mut row = row.into_any_element();
            row.prepaint_as_root(bounds.origin, bounds.size.map(gpui::AvailableSpace::Definite), window, cx);
            row
        }, |_, mut row, window, cx| row.paint(window, cx))
            .flex_auto().min_w_0().w(preferred).h(height)
    }
}

impl TabRow {
    pub(in crate::ui::workspace) fn label(
        &self,
        preview: bool,
        show_tooltips: bool,
        separator: gpui::Hsla,
        member_label: impl Fn(gpui::Div, u64) -> gpui::Div,
    ) -> gpui::Div {
        let label = div()
            .flex_1()
            .min_w(px(0.0))
            .when(preview, |el| el.italic().opacity(0.85));
        if let (Some(pair), Some(right)) = (self.item.pair(), &self.right_title) {
            return label.flex_auto().flex().items_center().font_weight(FontWeight::NORMAL).child(ComparisonTabNames {
                members: [
                    (self.title.clone(), member_label(div(), pair.left)),
                    (right.clone(), member_label(div(), pair.right)),
                ],
                separator,
            });
        }

        let label = label.truncate();
        let title = self.title.clone();
        if !show_tooltips || self.show_member_names {
            return label.child(title);
        }

        // 用实际排版结果判断是否省略，避免按字符数推测不同字体的显示宽度。
        let text = gpui::StyledText::new(title.clone());
        let layout = text.layout().clone();
        label.child(
            gpui::InteractiveText::new("untitled-tab-label", text).tooltip(move |_, _, cx| {
                (layout.text() != title.as_ref()).then(|| cx.new(|_| DocumentTabTooltip::Title(title.clone())).into())
            }),
        )
    }
}

enum DocumentTabTooltip {
    Title(SharedString),
    Files { workspace: gpui::WeakEntity<Workspace>, key: u64 },
}

impl Render for DocumentTabTooltip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // GPUI 在窗口边缘会翻转提示，上下留白都计入测量，确保翻转后也能避开指针。
        let frame = div().py(px(24.0));
        let (workspace, key) = match self {
            Self::Title(title) => return frame.child(tooltip_body(cx).child(title.clone())),
            Self::Files { workspace, key } => (workspace, *key),
        };
        let Some(workspace) = workspace.upgrade() else {
            return div();
        };
        let workspace = workspace.read(cx);
        let Some(item) = workspace.comparison.item(key) else {
            return div();
        };
        let max_width = (window.viewport_size().width - px(12.0)).clamp(px(0.0), px(440.0));
        // GPUI 分别对外框和两侧内边距做像素对齐，换行判断要使用对齐后的净宽。
        let padding_width = window.pixel_snap(TOOLTIP_HORIZONTAL_PADDING) * 2.0;
        let max_content_width = window.pixel_snap(max_width) - padding_width;
        let text_style = window.text_style();
        let text_system = window.text_system();
        let name_width = |text: &str| {
            text.split('\n')
                .map(|line| {
                    let mut run = text_style.to_run(line.len());
                    run.font.weight = FontWeight::SEMIBOLD;
                    text_system.layout_line(line, TOOLTIP_FONT_SIZE, &[run], None).width
                })
                .fold(px(0.0), gpui::Pixels::max)
        };

        let mut content_width = px(0.0);
        let mut body = tooltip_body(cx)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .whitespace_normal();
        for key in item.keys() {
            let name = if let Some(index) = workspace.tab_index(key) {
                workspace.tabs[index].document.read(cx).display_title(cx)
            } else if let Some(saved) = workspace.comparison.layout.pending.get(&key) {
                saved.display_title(cx)
            } else {
                continue;
            };

            let width = name_width(&name);
            content_width = content_width.max(width);
            body = body.child(
                div()
                    .min_w(px(0.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(width <= max_content_width, |row| row.whitespace_nowrap())
                    .child(name),
            );
        }

        let scale = window.scale_factor();
        let content_width = px(content_width.scale(scale).ceil().as_f32() / scale);
        frame.child(body.w((content_width + padding_width).min(max_width)))
    }
}

impl Workspace {
    pub(in crate::ui::workspace) fn tab_tooltips_enabled(&self) -> bool {
        self.comparison.ghost.is_none() && self.comparison.menu.is_none()
    }

    pub(in crate::ui::workspace) fn tab_tooltip(
        key: u64,
        workspace: gpui::WeakEntity<Self>,
    ) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
        move |_, cx| cx.new(|_| DocumentTabTooltip::Files { workspace: workspace.clone(), key }).into()
    }

    pub(in crate::ui::workspace) fn tab_rows(&self, cx: &App) -> Vec<TabRow> {
        let indices: HashMap<_, _> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| (tab.key, index))
            .collect();
        let favorites: HashSet<_> = self
            .library
            .read(cx)
            .snapshot
            .favorites
            .iter()
            .map(|entry| entry.path.as_path())
            .collect();
        self.visible_tab_items()
            .into_iter()
            .map(|item| {
                let key = item.first();
                let tab = indices.get(&key).copied();
                let mut title = SharedString::default();
                let mut right_title = None;
                let mut dirty = false;
                let mut favorite = false;
                let mut show_member_names = item.pair().is_some();
                for key in item.keys() {
                    let (name, path, member_dirty) = if let Some(&index) = indices.get(&key) {
                        let doc = self.tabs[index].document.read(cx);
                        (
                            doc.display_title(cx),
                            doc.status().path.as_deref().map(Path::new),
                            doc.is_dirty(cx),
                        )
                    } else if let Some(saved) = self.comparison.layout.pending.get(&key) {
                        (saved.display_title(cx), saved.path.as_deref(), saved.dirty)
                    } else {
                        continue;
                    };
                    if key == item.first() {
                        title = name.into();
                    } else {
                        right_title = Some(name.into());
                    }
                    dirty |= member_dirty;
                    if let Some(path) = path {
                        show_member_names = true;
                        favorite = matches!(item, TabItem::Single(_)) && favorites.contains(path);
                    }
                }
                TabRow {
                    item,
                    tab,
                    title,
                    right_title,
                    dirty,
                    favorite,
                    show_member_names,
                }
            })
            .collect()
    }
    pub(in crate::ui::workspace) fn render_comparison(
        &mut self,
        pair: Pair,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let keys = [pair.left, pair.right];
        if self
            .comparison
            .pane_focus
            .as_ref()
            .is_none_or(|focus| focus.keys != keys)
        {
            let handles = [cx.focus_handle(), cx.focus_handle()];
            let subscriptions = std::array::from_fn(|index| {
                let key = keys[index];
                cx.on_focus_in(&handles[index], window, move |w, window, cx| {
                    if w.active_pair()
                        .is_some_and(|p| p.contains_key(key) && p.focused != key)
                    {
                        let child = window.focused(cx);
                        w.activate_key(key, window, cx);
                        if w.tab().is_some_and(|tab| tab.key == key) {
                            if let Some(child) = child {
                                window.focus(&child, cx);
                            }
                        } else if let Some(doc) = w.document() {
                            window.focus(&doc.focus_handle(cx), cx);
                        }
                    }
                })
            });
            self.comparison.pane_focus = Some(PaneFocus {
                keys,
                handles,
                _subscriptions: subscriptions,
            });
        }
        let handles = self.comparison.pane_focus.as_ref().unwrap().handles.clone();
        let mode = self
            .tab()
            .map(|tab| tab.mode)
            .unwrap_or(EditorMode::Semantic);
        let mut panes = Vec::with_capacity(2);
        for (side, key) in keys.into_iter().enumerate() {
            let Some(document) = self.host_for(key) else {
                continue;
            };
            document.update(cx, |host, _| {
                host.set_save_directory(self.tree.as_ref().map(|tree| tree.root.as_path()))
            });
            let focused = key == pair.focused;
            document.update(cx, |host, cx| host.set_workspace_focus(focused, cx));
            let mut body = div().relative().flex_1().min_h_0().child(document);
            if focused {
                let measured = self.outline_ui.bounds.clone();
                let weak = cx.entity().downgrade();
                body = body.child(
                    gpui::canvas(
                        move |bounds, win, _| {
                            if measured.replace(Some(bounds)) != Some(bounds) {
                                let weak = weak.clone();
                                win.on_next_frame(move |_, cx| {
                                    let _ = weak.update(cx, |_, cx| cx.notify());
                                });
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                );
                body = body.children(self.render_outline_panel(theme, mode, window, cx));
            }
            let (press_listener, press_area) = press_capture_layers(cx.listener(move |w, _, win, cx| {
                if w.tab().is_some_and(|tab| tab.key != key) {
                    w.activate_key(key, win, cx);
                    if w.tab().is_none_or(|tab| tab.key != key) {
                        cx.stop_propagation();
                    }
                }
            }));
            let pane = div()
                .id(("comparison-pane", key))
                .relative()
                .track_focus(&handles[side])
                .flex()
                .flex_col()
                .h_full()
                .min_w_0()
                .min_h_0()
                .when(key == pair.left, |el| el.w(gpui::relative(pair.ratio)))
                .when(key != pair.left, |el| el.flex_1())
                .child(press_listener)
                .child(body)
                .child(press_area);
            panes.push(pane.into_any_element());
        }
        let bounds = self.comparison.bounds.clone();
        let divider = pane_divider(
            "comparison-divider", &self.comparison.divider_focus, self.comparison.resizing, false, theme, window,
        )
            .tab_index(0)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|w, _, win, cx| {
                    w.comparison.resizing = true;
                    win.focus(&w.comparison.divider_focus, cx);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(|w, e: &gpui::KeyDownEvent, _, cx| {
                let Some(pair) = w.active_pair() else {
                    return;
                };
                let step = if e.keystroke.modifiers.shift {
                    0.10
                } else {
                    0.02
                };
                let ratio = match e.keystroke.key.as_str() {
                    "left" => pair.ratio - step,
                    "right" => pair.ratio + step,
                    "home" => 0.20,
                    "end" => 0.80,
                    _ => return,
                };
                w.resize_comparison(pair.focused, ratio, true, cx);
                cx.stop_propagation();
            }));
        let mut panes = panes.into_iter();
        div()
            .relative()
            .size_full()
            .min_w_0()
            .flex()
            .child(
                gpui::canvas(move |rect, _, _| bounds.set(Some(rect)), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .children(panes.next())
            .child(divider)
            .children(panes.next())
            .into_any_element()
    }
    fn resize_comparison(&mut self, key: u64, ratio: f32, persist: bool, cx: &mut Context<Self>) {
        if let Some(TabItem::Pair(pair)) = self.comparison.item_mut(key) {
            pair.ratio = ratio.clamp(0.2, 0.8);
            if persist {
                self.record_layout(cx);
            }
            cx.notify();
        }
    }
    pub(in crate::ui::workspace) fn comparison_mouse_move(
        &mut self,
        event: &gpui::MouseMoveEvent,
        cx: &mut Context<Self>,
    ) {
        if !self.comparison.resizing {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.finish_comparison_resize(cx);
            return;
        }
        if let (Some(pair), Some(bounds)) = (self.active_pair(), self.comparison.bounds.get()) {
            let width = f32::from(bounds.size.width).max(1.);
            self.resize_comparison(
                pair.focused,
                f32::from(event.position.x - bounds.left()) / width,
                false,
                cx,
            );
        }
    }
    pub(in crate::ui::workspace) fn finish_comparison_resize(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.comparison.resizing) {
            self.record_layout(cx);
            cx.notify();
        }
    }
    pub(in crate::ui::workspace) fn open_tab_context(
        &mut self,
        item: TabItem,
        at: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tab_interaction_busy(window) {
            return;
        }
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.comparison.menu = Some(TabMenu {
            item,
            at,
            page: MenuPage::Main,
            focus,
            selected: 0,
        });
        cx.stop_propagation();
        cx.notify();
    }
    fn tab_favorite_path(&self, key: u64, cx: &App) -> Option<PathBuf> {
        if let Some(doc) = self.host_for(key) {
            doc.read(cx).path()
        } else {
            self.comparison.layout.pending.get(&key)?.path.clone()
        }
    }

    fn tab_favorite_choice(&self, key: u64, show_name: bool, cx: &App) -> Option<(String, Choice, bool)> {
        let path = self.tab_favorite_path(key, cx)?;
        let library = self.library.read(cx);
        let favorite = !library.snapshot.is_favorite(&path);
        let locale = crate::ui::toolbar_i18n::ToolbarLocale::current(cx);
        let action = locale.app_text(if favorite { "home.favorite" } else { "home.unfavorite" });
        let label = if show_name {
            format!("{} · {}", action, path.file_name()?.to_string_lossy())
        } else {
            action.to_owned()
        };
        Some((label, Choice::SetFavorite(key, favorite), library.loaded))
    }

    fn tab_choices(&self, menu: &TabMenu, cx: &App) -> Vec<(String, Choice, bool)> {
        use Choice::*;
        let locale = crate::ui::toolbar_i18n::ToolbarLocale::current(cx);
        let item = menu.item;
        let key = item.focused();
        match menu.page {
            MenuPage::Main => {
                let mut choices = Vec::new();
                if item.pair().is_some() {
                    choices.push((locale.text("tab_swap").into(), Swap, true));
                    choices.push((locale.text("tab_ungroup").into(), Split, true));
                } else if self.markdown_tab(key, cx) && self.groups.is_none() {
                    choices.push((
                        format!("{}  ›", locale.text("tab_combine")),
                        Page(MenuPage::Combine),
                        self.comparison
                            .items
                            .iter()
                            .any(|i| self.can_combine(key, i.first(), cx)),
                    ));
                }
                if self.markdown_tab(key, cx) {
                    choices.push((locale.text("tab_move_window").into(), Move, true));
                    if item.pair().is_none() {
                        choices.push((locale.app_text("mini.popOut").into(), PopOut, true));
                    }
                }
                choices.push((locale.text("tab_close").into(), Close, true));
                let items = self.visible_tab_items();
                choices.push((
                    locale.text("tab_close_others").into(),
                    Others,
                    items.len() > 1,
                ));
                choices.push((
                    locale.text("tab_close_right").into(),
                    Right,
                    items.iter().position(|item| item.contains(key)).is_some_and(|p| p + 1 < items.len()),
                ));
                choices.push((locale.text("tab_close_all").into(), All, true));
                if item.pair().is_some() {
                    if item.keys().iter().any(|&key| self.tab_favorite_path(key, cx).is_some()) {
                        choices.push((format!("{}  ›", locale.app_text("tab.favorites")), Page(MenuPage::Favorites), true));
                    }
                } else {
                    choices.extend(self.tab_favorite_choice(key, false, cx));
                }
                if item.keys().iter().any(|k| {
                    self.host_for(*k)
                        .is_some_and(|doc| doc.read(cx).path().is_some())
                }) {
                    choices.push((
                        locale.text("tab_copy_path").into(),
                        if item.pair().is_some() {
                            Page(MenuPage::Copy)
                        } else {
                            Path(key, false)
                        },
                        true,
                    ));
                    choices.push((
                        locale.text("tab_reveal").into(),
                        if item.pair().is_some() {
                            Page(MenuPage::Reveal)
                        } else {
                            Path(key, true)
                        },
                        true,
                    ));
                }
                choices
            }
            MenuPage::Combine => self
                .comparison
                .items
                .iter()
                .filter_map(|item| {
                    let other = item.first();
                    self.can_combine(key, other, cx).then(|| {
                        (
                            self.host_for(other)
                                .map(|doc| doc.read(cx).display_title(cx))
                                .or_else(|| {
                                    self.comparison
                                        .layout
                                        .pending
                                        .get(&other)
                                        .map(|doc| doc.display_title(cx))
                                })
                                .unwrap_or_default(),
                            Combine(other),
                            true,
                        )
                    })
                })
                .collect(),
            MenuPage::Favorites => item
                .keys()
                .into_iter()
                .filter_map(|key| self.tab_favorite_choice(key, true, cx))
                .collect(),
            page @ (MenuPage::Copy | MenuPage::Reveal) => item
                .keys()
                .into_iter()
                .filter_map(|k| {
                    let doc = self.host_for(k)?;
                    doc.read(cx).path().map(|_| {
                        (
                            doc.read(cx).display_title(cx),
                            Path(k, page == MenuPage::Reveal),
                            true,
                        )
                    })
                })
                .collect(),
        }
    }
    fn choose_tab_action(&mut self, action: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.comparison.menu.as_mut() else {
            return;
        };
        if let Choice::Page(page) = action {
            menu.page = page;
            menu.selected = 0;
            cx.notify();
            return;
        }
        let item = menu.item;
        self.dismiss_tab_menu(window, cx);
        if self.comparison.item(item.first()) != Some(item) {
            return;
        }
        match action {
            Choice::Combine(k) => self.group_tabs(item.first(), k, window, cx),
            Choice::Swap | Choice::Split => {
                self.split_or_swap(item.focused(), matches!(action, Choice::Swap), window, cx)
            }
            Choice::Move => self.transfer_item(item, None, drag::Destination::NewWindow, drag::Placement::End, window, cx),
            Choice::PopOut => self.transfer_item(item, None, drag::Destination::Mini, drag::Placement::End, window, cx),
            Choice::SetFavorite(key, favorite) => {
                if let Some(path) = self.tab_favorite_path(key, cx) {
                    self.library.update(cx, |library, cx| {
                        library.change(LibraryChange::SetFavorite { path, favorite }, cx);
                    });
                }
            }
            Choice::Path(key, reveal) => {
                if let Some(path) = self.host_for(key).and_then(|doc| doc.read(cx).path()) {
                    if reveal {
                        Self::reveal_in_file_manager(path, cx);
                    } else {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                            super::explorer_actions::display_tree_path(&path),
                        ));
                    }
                }
            }
            Choice::Close => self.close_item(item, window, cx),
            Choice::Others | Choice::Right | Choice::All => {
                let items = self.visible_tab_items();
                let pos = items.iter().position(|tab| tab.contains(item.first())).unwrap_or(0);
                let keys = items
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| match action {
                        Choice::Others => *i != pos,
                        Choice::Right => *i > pos,
                        _ => true,
                    })
                    .map(|(_, item)| item.first())
                    .collect();
                // 别的组还开着的文档只移出当前组，其余照常关闭。
                let keys = self.take_shared_from_group(keys, window, cx);
                self.comparison.batch = keys.into_iter().collect();
                self.next_batch_close(window, cx);
            }
            Choice::Page(_) => {}
        }
    }
    fn dismiss_tab_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.comparison.menu.take().is_some() {
            if let Some(doc) = self.document() {
                window.focus(&doc.focus_handle(cx), cx);
            }
            cx.notify();
        }
    }
    pub(in crate::ui::workspace) fn render_tab_context(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.comparison.menu.as_ref()?;
        let choices = self.tab_choices(menu, cx);
        let at = menu.at;
        let selected = menu.selected;
        let page = menu.page;
        let panel = div()
            .id("comparison-tab-context")
            .track_focus(&menu.focus)
            .w(px(218.))
            .max_h(px(360.))
            .p_1()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .occlude()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|w, _, win, cx| w.dismiss_tab_menu(win, cx)))
            .on_key_down(cx.listener(|w, e: &gpui::KeyDownEvent, win, cx| {
                let Some(menu) = w.comparison.menu.as_ref() else {
                    return;
                };
                let choices = w.tab_choices(menu, cx);
                match e.keystroke.key.as_str() {
                    "escape" => w.dismiss_tab_menu(win, cx),
                    "left" => {
                        w.choose_tab_action(Choice::Page(MenuPage::Main), win, cx);
                    }
                    "enter" | "right" => {
                        if let Some((_, action, true)) = choices.get(menu.selected) {
                            w.choose_tab_action(*action, win, cx);
                        }
                    }
                    "up" | "down" if !choices.is_empty() => {
                        let menu = w.comparison.menu.as_mut().unwrap();
                        menu.selected = (menu.selected
                            + if e.keystroke.key == "up" {
                                choices.len() - 1
                            } else {
                                1
                            })
                            % choices.len();
                        cx.notify();
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .when(page != MenuPage::Main, |p| {
                p.child(
                    div()
                        .id("comparison-menu-back")
                        .p_1()
                        .child(format!(
                            "‹ {}",
                            crate::ui::toolbar_i18n::ToolbarLocale::current(cx)
                                .text("tab_menu_back")
                        ))
                        .cursor_pointer()
                        .on_click(cx.listener(|w, _, win, cx| {
                            w.choose_tab_action(Choice::Page(MenuPage::Main), win, cx)
                        })),
                )
            })
            .children(
                choices
                    .into_iter()
                    .enumerate()
                    .map(|(i, (label, action, enabled))| {
                        div()
                            .id(("comparison-action", i))
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .truncate()
                            .text_size(px(13.))
                            .when(i == selected, |row| row.bg(theme.hover))
                            .when(!enabled, |row| row.opacity(0.45))
                            .when(enabled, |row| {
                                row.cursor_pointer().hover(|s| s.bg(theme.hover)).on_click(
                                    cx.listener(move |w, _, win, cx| {
                                        w.choose_tab_action(action, win, cx)
                                    }),
                                )
                            })
                            .child(label)
                    }),
            );
        Some(
            gpui::deferred(popup(
                "comparison-menu-popup",
                PopupAnchor::Bounds(gpui::Bounds::new(at, gpui::size(px(0.), px(0.)))),
                PopupPlacement::BelowLeft,
                panel,
                self.explorer.reduce_motion,
            ))
            .with_priority(6)
            .into_any_element(),
        )
    }
}
