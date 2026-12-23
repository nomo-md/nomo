use super::*;
use overview::Line;

const ROW: f32 = 35.;
const SCOPES: [Scope; 5] = [
    Scope::All, Scope::Favorites, Scope::Folders, Scope::Recent, Scope::Archive,
];

impl Scope {
    fn name(self, locale: ToolbarLocale) -> &'static str {
        locale.app_text(match self {
            Self::All => "quickOpen.all",
            Self::Recent => "quickOpen.recent",
            Self::Folders => "home.folders",
            Self::Favorites => "home.favorites",
            Self::Archive => "home.archived",
        })
    }

    fn description(self, locale: ToolbarLocale) -> &'static str {
        match self {
            Self::Recent => locale.app_text("home.recentDocuments"),
            _ => self.name(locale),
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::All => IconName::Grid,
            Self::Recent => IconName::Clock3,
            Self::Folders => IconName::Folder,
            Self::Favorites => IconName::Star,
            Self::Archive => IconName::Archive,
        }
    }
}

impl Picker {
    pub(super) fn set_scope(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        self.scope = scope;
        let locale = ToolbarLocale::current(cx);
        let hint = match scope {
            Scope::All => locale.app_text("quickOpen.placeholder"),
            _ => scope.description(locale),
        };
        self.field.update(cx, |field, cx| field.set_placeholder(hint, cx));
        window.focus(&self.field.focus_handle(cx), cx);
        self.refresh(None, cx);
    }

    fn key(&mut self, event: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() { return self.menu_key(event, window, cx); }
        if self.preview.clear() { cx.notify(); }
        let mods = event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform || self.field.read(cx).is_composing() { return; }
        let last = self.rows.len().saturating_sub(1);
        match event.keystroke.key.as_str() {
            "tab" => {
                let index = SCOPES.iter().position(|s| *s == self.scope).unwrap_or(0);
                let delta = if mods.shift { SCOPES.len() - 1 } else { 1 };
                self.set_scope(SCOPES[(index + delta) % SCOPES.len()], window, cx);
            }
            "up" | "down" => {
                self.selected = match event.keystroke.key.as_str() {
                    "up" if self.selected == 0 => last,
                    "up" => self.selected - 1,
                    _ if self.selected >= last => 0,
                    _ => self.selected + 1,
                };
                if !self.rows.is_empty() {
                    let line = if self.selected == 0 { 0 } else { self.overview.line(self.selected) };
                    self.scroll.scroll_to_item(line, ScrollStrategy::Nearest);
                }
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn empty_message(&self, locale: ToolbarLocale) -> &'static str {
        if !self.query.is_empty() { return locale.app_text("quickOpen.empty"); }
        locale.app_text(match self.scope {
            Scope::All => "home.start",
            Scope::Favorites => "home.noFavorites",
            Scope::Folders => "home.noFolders",
            Scope::Archive => "home.noArchives",
            Scope::Recent => "home.empty",
        })
    }

    fn section(&self, scope: Scope, theme: &Theme, locale: ToolbarLocale, cx: &Context<Self>) -> AnyElement {
        div().w_full().h(px(ROW)).pl(px(15.)).flex().items_center()
            .child(div().id(("quick-section", scope as usize)).px(px(6.)).h(px(24.)).rounded(px(5.))
                .flex().items_center().gap(px(4.)).text_size(px(12.)).font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted).cursor_pointer().hover(|s| s.bg(theme.hover).text_color(theme.fg))
                .child(scope.description(locale)).child(icon(IconName::ChevronRight, 12., theme.muted))
                .on_click(cx.listener(move |picker, _, window, cx| picker.set_scope(scope, window, cx))))
            .into_any_element()
    }

    fn row(&self, line: usize, theme: &Theme, locale: ToolbarLocale, cx: &Context<Self>) -> AnyElement {
        let index = match self.overview.at(line) {
            Line::Header(scope) => return self.section(scope, theme, locale, cx),
            Line::Entry(index) => index,
        };
        let Some(mut item) = self.rows.get(index).and_then(|&i| self.items.get(i)).cloned() else {
            return div().h(px(ROW)).into_any_element();
        };
        let selected = index == self.selected;
        let folder = matches!(item.target, Target::Folder(_) | Target::FavoriteFolder(_));
        let symbol = if !folder { IconName::FileText }
            else if crate::webdav::is_remote(&item.path) { IconName::Cloud }
            else { IconName::Folder };
        let color = if selected || folder { theme.accent_strong } else { theme.muted };
        let mark = div().flex_none().w(px(18.)).flex().items_center().justify_center().text_color(color)
            .child(icon(symbol, 16., color));
        let target = item.target.clone();
        let path = &item.path;
        if !self.query.is_empty()
            && matches!(item.target, Target::File(_) | Target::Tab(_))
            && home::document_name(path).as_ref() != item.label
            && home::entry_name(path).as_ref() != item.label
        {
            let filename = home::entry_name(path);
            item.detail = if item.detail.is_empty() { filename.to_string() }
                else { format!("{} / {filename}", item.detail) };
        }
        let folder_hint: Option<SharedString> = if folder && item.current {
            Some(locale.app_text("quickOpen.current").into())
        } else if item.restore_tabs > 1 {
            Some(locale.app_format("quickOpen.restoreTabs", &[("count", &item.restore_tabs.to_string())]).into())
        } else { None };
        // 提示紧跟文件夹名，给右侧的悬停预览和路径留出空间。
        let detail_width = if folder_hint.is_some() { 0.28 } else { 0.43 };
        let name = div().min_w_0().truncate().text_size(px(14.)).child(item.label.clone());
        let title = if let Some(hint) = folder_hint {
            div().min_w_0().flex_1().flex().items_center().gap(px(7.)).child(name)
                .child(div().flex_none().max_w(gpui::relative(0.65)).truncate()
                    .text_size(px(11.)).text_color(theme.accent_strong).child(hint))
        } else { name.flex_1() };
        let row = div().id(("quick-row", index)).group("quick-entry").size_full().rounded(px(7.))
            .flex().items_center().gap(px(9.)).pl(px(10.)).pr(px(12.)).cursor_pointer()
            .border_1().border_color(gpui::transparent_black())
            .when(selected, |el| el.bg(theme.surface).border_color(theme.border))
            .when(!selected, |el| el.hover(|s| s.bg(theme.hover)))
            .child(mark)
            .child(title)
            .when(item.dirty, |el| el.child(div().size(px(6.)).flex_none().rounded_full().bg(theme.accent)))
            .when((!folder && item.current) || (item.archived && self.scope != Scope::Archive), |el| el.child(div().flex_none().text_size(px(11.)).text_color(theme.accent_strong)
                .child(locale.app_text(if item.archived { "home.archived" } else { "quickOpen.current" }))))
            .when(!item.detail.is_empty() || item.group.is_some(), |el| {
                let hint = match &item.group {
                    Some(group) if !item.detail.is_empty() => format!("{}  ·  {}", group, item.detail),
                    Some(group) => group.clone(),
                    None => item.detail.clone(),
                };
                el.child(div().min_w_0().max_w(gpui::relative(detail_width)).text_size(px(12.)).text_color(theme.muted)
                    .whitespace_nowrap().overflow_hidden().text_ellipsis_start().child(hint))
            })
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Choice::Select(target.clone()))))
            .hover_listener_mode(gpui::HoverListenerMode::InputModalityIndependent)
            .on_mouse_move(cx.listener(move |picker, event: &gpui::MouseMoveEvent, window, cx| {
                if event.pressed_button.is_none() && window.is_window_active() {
                    picker.request_preview(index, cx);
                }
            }))
            .on_hover(cx.listener(move |picker, entered: &bool, _, cx| {
                if !*entered && picker.preview.leave(index) { cx.notify(); }
            }));
        let star = item.clone();
        let more = item.clone();
        let label = locale.app_text(match (folder, item.favorite) {
            (true, true) => "home.unfavoriteFolder",
            (true, false) => "home.favoriteFolder",
            (false, true) => "home.unfavorite",
            _ => "home.favorite",
        });
        let row = row
            .child(div().flex_none().flex().items_center().gap(px(2.))
                // 预览覆盖列表右侧，移入操作栏时让出收藏和更多按钮。
                .on_mouse_move(cx.listener(move |picker, _: &gpui::MouseMoveEvent, _, cx| {
                    if picker.preview.leave(index) { cx.notify(); }
                    cx.stop_propagation();
                }))
                .child(div().id(("quick-star", index)).size(px(24.)).rounded(px(5.))
                    .flex().items_center().justify_center().hover(|s| s.bg(theme.hover))
                    .when(!selected && !item.favorite, |b| b.invisible().group_hover("quick-entry", |s| s.visible()))
                    .child(if item.favorite { icon(IconName::StarFilled, 15., theme.accent) }
                        else { icon(IconName::Star, 15., theme.muted) })
                    .tooltip(tooltip(label))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |picker, _, _, cx| {
                        cx.stop_propagation();
                        picker.toggle_favorite(&star, cx);
                    })))
                .child(small_icon_button(("quick-more", index), IconName::More, false, theme)
                    .when(!selected, |b| b.invisible().group_hover("quick-entry", |s| s.visible()))
                    .tooltip(tooltip(locale.app_text("shortcuts.more")))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |picker, event: &ClickEvent, window, cx| {
                        picker.show_menu(Some(more.clone()), event.position(), window, cx);
                    }))))
            .on_mouse_down(MouseButton::Right, cx.listener(move |picker, event: &gpui::MouseDownEvent, window, cx| {
                picker.show_menu(Some(item.clone()), event.position, window, cx);
            }));
        div().w_full().h(px(ROW)).px(px(9.)).py(px(1.)).child(row)
            .children(self.preview_card(index, theme, locale)).into_any_element()
    }

    fn scopes(&self, width: f32, theme: &Theme, locale: ToolbarLocale, cx: &Context<Self>) -> impl IntoElement {
        let label = width >= if locale.is_chinese() { 420. } else { 520. };
        let mut tabs = div().w_full().h(px(46.)).pt(px(4.)).flex_none().flex().items_center()
            .px(px(if width < 420. { 8. } else { 16. })).gap(px(if width < 440. { 3. } else { 6. }));
        for scope in SCOPES {
            let active = scope == self.scope;
            let color = if active { theme.accent_strong } else { theme.muted };
            tabs = tabs.child(div().id(("quick-scope", scope as usize)).min_w_0().h(px(28.)).rounded_full()
                .flex().items_center().justify_center().cursor_pointer().gap(px(5.))
                .border_1().border_color(gpui::transparent_black())
                .when(active, |el| el.bg(theme.surface).border_color(theme.border).font_weight(FontWeight::SEMIBOLD))
                .when(!active, |el| el.hover(|s| s.bg(theme.hover)))
                .when(!label, |el| el.w(px(if width < 400. { 30. } else { 34. })))
                .child(icon(scope.icon(), 14., color))
                .when(label, |el| el.px(px(10.))
                    .child(div().min_w_0().truncate().text_size(px(12.))
                        .text_color(if active { color } else { theme.fg }).child(scope.name(locale))))
                .tooltip(tooltip(scope.description(locale)))
                .on_click(cx.listener(move |picker, _, window, cx| picker.set_scope(scope, window, cx))));
        }
        tabs
    }
}

impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let overlay = div().id("quick-open-overlay").absolute().inset_0().occlude().key_context("QuickOpen");
        if !self.prepare_backdrop(window, cx) { return overlay; }
        let theme = Theme::ui(cx);
        let locale = ToolbarLocale::current(cx);
        let viewport = window.viewport_size();
        let width = (f32::from(viewport.width) - 32.).clamp(200., 736.);
        let height = f32::from(viewport.height);
        let count = self.overview.len(self.rows.len());
        let available = (height * 0.68).min(height - 24.).min(496.) - 104.;
        let list_height = available.clamp(ROW, ROW * count.clamp(3, overview::MAX_LINES) as f32);
        let left = (f32::from(viewport.width) - width) / 2.;
        let top = (height * 0.1).min(96.).min((height - list_height - 104.) * 0.5).max(6.);
        let search = div().w_full().h(px(48.)).flex_none().pl(px(20.)).pr(px(14.)).flex().items_center().gap(px(10.))
            .rounded_t(px(11.)).bg(theme.surface).border_b_1().border_color(theme.border)
            .child(icon(IconName::Search, 17., theme.muted))
            .child(self.field.clone())
            .when(self.scope == Scope::Folders, |bar| {
                let groups = &self.snapshot.catalog.groups;
                let label = match self.group_filter {
                    GroupFilter::All => locale.app_text("home.all"),
                    GroupFilter::Ungrouped => locale.app_text("home.ungrouped"),
                    GroupFilter::Group(id) => groups.iter().find(|g| g.0 == id)
                        .map_or(locale.app_text("home.all"), |g| g.1.as_str()),
                };
                bar.child(div().id("quick-groups").h(px(26.)).max_w(px(width * 0.32)).px(px(7.)).rounded(px(6.))
                    .flex().items_center().gap(px(5.)).cursor_pointer().hover(|s| s.bg(theme.hover))
                    .text_size(px(12.)).text_color(if self.group_filter == GroupFilter::All { theme.muted } else { theme.accent_strong })
                    .child(div().min_w_0().truncate().child(label.to_owned()))
                    .child(icon(IconName::ChevronDown, 13., theme.muted))
                    .on_click(cx.listener(|picker, event: &ClickEvent, window, cx| {
                        picker.show_menu(None, event.position(), window, cx);
                    })))
            })
            .child(small_icon_button("quick-launch", IconName::Plus, false, &theme)
                .tooltip(tooltip(locale.app_text("quickOpen.launch")))
                .on_click(cx.listener(|picker, event: &ClickEvent, window, cx| {
                    picker.launch_menu(event.position(), window, cx);
                })))
            .child(small_icon_button("quick-close", IconName::Close, false, &theme).rounded_full()
                .tooltip(tooltip(locale.app_text("quickOpen.close")))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(Choice::Cancel))))
            .on_mouse_down(MouseButton::Left, cx.listener(|picker, _, window, cx| {
                window.focus(&picker.field.focus_handle(cx), cx);
                cx.stop_propagation();
            }));
        let list = if count == 0 {
            div().w_full().h(px(list_height)).flex().items_center().justify_center().text_color(theme.muted)
                .child(self.empty_message(locale)).into_any_element()
        } else {
            let theme = theme.clone();
            uniform_list("quick-open-rows", count, cx.processor(move |picker, range: std::ops::Range<usize>, _, cx| {
                range.map(|line| picker.row(line, &theme, locale, cx)).collect()
            })).track_scroll(&self.scroll).h(px(list_height)).w_full().into_any_element()
        };
        let card = floating_card("quick-open", &theme).left(px(left)).top(px(top)).w(px(width))
            .rounded(px(12.)).bg(theme.rail_bg).flex().flex_col().text_size(px(13.)).text_color(theme.fg)
            .overflow_hidden().occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll(cx.listener(|picker, _: &gpui::ScrollEvent, _, cx| {
                if picker.preview.clear() { cx.notify(); }
                cx.stop_propagation();
            }))
            .child(search)
            .child(self.scopes(width, &theme, locale, cx))
            .pb(px(8.)).child(list);
        overlay
            .capture_key_down(cx.listener(Self::key))
            .on_action(cx.listener(|_, _: &NewFile, _, cx| cx.emit(Choice::New)))
            .on_action(cx.listener(|_, _: &OpenFile, _, cx| cx.emit(Choice::Browse(false))))
            .on_action(cx.listener(|_, _: &OpenFolder, _, cx| cx.emit(Choice::Browse(true))))
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(Choice::Cancel);
            }))
            .child(self.backdrop.layer(&theme))
            .child(card)
            .children(self.menu_overlay(window, &theme, locale, cx))
    }
}
