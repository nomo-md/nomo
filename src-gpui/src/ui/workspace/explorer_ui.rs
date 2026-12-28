//! 固定根目录，下方的虚拟列表独立滚动。
use super::*;
use super::explorer_label::TreeLabel;
use crate::ui::toolbar_i18n::ToolbarLocale;
use crate::ui::path_drag::{PathDrag, PathDragPreview};
use crate::ui::tree_drag;

fn tree_viewport(root: Option<AnyElement>, list: gpui::Div, scroll: ScrollHandle) -> gpui::Div {
    // 搜索框临时占用根目录的位置，列表高度和滚动位置保持不变。
    div().relative().flex().flex_col().overflow_hidden()
        .child(div().w_full().h(px(TREE_LIST_TOP_PADDING + TREE_ROW_HEIGHT)).pt(px(TREE_LIST_TOP_PADDING))
            .flex_none().flex().items_center().children(root)
            .on_scroll(move |event, window, _| {
                // 鼠标停在固定行时沿用列表的滚轮和触控板滚动方式。
                let delta = event.delta.pixel_delta(window.line_height());
                let dy = if delta.y == px(0.0) { delta.x } else { delta.y };
                let y = (scroll.offset().y + dy).clamp(-scroll.max_offset().y, px(0.0));
                scroll.set_offset(gpui::point(px(0.0), y));
            }))
        .child(list.relative().w_full().flex_1().min_h_0().overflow_hidden())
}

// 拖放模型仍包含根目录。列表内的坐标要还原滚动量，固定区始终命中根目录。
fn tree_drag_y(y_from_list: f32, scroll: f32) -> f32 {
    if y_from_list < 0.0 { TREE_ROW_HEIGHT * 0.5 }
    else { y_from_list + TREE_ROW_HEIGHT - scroll }
}

impl Workspace {
    fn explorer_drag_rows(&self) -> Vec<tree_drag::Row> {
        let Some(tree) = &self.tree else { return Vec::new(); };
        let root: std::sync::Arc<Path> = tree.root.as_path().into();
        std::iter::once(tree_drag::Row { path: root.clone(), root: root.clone(), depth: 0, folder: true })
            .chain(tree.rows().iter().map(|row| tree_drag::Row { path: row.entry.path.as_path().into(), root: root.clone(), depth: row.depth, folder: row.entry.is_dir })).collect()
    }

    fn begin_explorer_drag(&mut self, item: &PathDrag) {
        if self.explorer.drag.active() { return; }
        self.explorer.preview.clear();
        if let Some(tree) = &self.tree {
            self.explorer.drag_rows = Some(tree.rows());
            let revision = std::sync::Arc::as_ptr(&tree.rows()) as *const () as usize;
            let move_only = tree.sort() != crate::settings::FileTreeSort::Name;
            self.explorer.drag.begin_workspace(item, self.explorer_drag_rows(), revision, self.explorer.reduce_motion, move_only);
        }
    }

    fn hover_explorer_drag(&mut self, position: gpui::Point<gpui::Pixels>) -> bool {
        let handle = self.tree_scroll.0.borrow().base_handle.clone();
        let y = tree_drag_y(f32::from(position.y - handle.bounds().top()), f32::from(handle.offset().y));
        let x = f32::from(position.x - handle.bounds().left()) - TREE_ROW_PADDING;
        self.explorer.drag.hover(x, y, self.explorer.reduce_motion)
    }

    pub(super) fn render_workspace_sidebar(
        &mut self,
        frame: motion::SidebarFrame,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if let Some(mini_frame) = self.mini.shell_frame() {
            if mini_frame.sidebar_width <= px(0.0) { return None; }
            let sidebar = self.render_navigation_sidebar(f32::from(mini_frame.sidebar_width), theme, window, cx);
            return Some(div().relative().h_full().w(mini_frame.sidebar_width * mini_frame.visibility).flex_none().overflow_hidden()
                .child(div().relative().h_full().w(mini_frame.sidebar_width).left(px(-12.0 * (1.0 - mini_frame.visibility)))
                    .opacity(mini_frame.visibility).child(sidebar))
                .child(div().absolute().inset_0().occlude()).into_any_element());
        }
        if frame.occupied_width() <= 0.0 {
            // 退场期间仍在画侧栏，等完全收起后再释放目录索引和焦点。
            if !frame.target_visible { self.empty_sidebar.reset(); }
            return None;
        }
        if self.explorer.drag.running() { window.request_animation_frame(); }
        let sidebar = self.render_navigation_sidebar(frame.full_width, theme, window, cx);
        Some(frame.clip(sidebar).into_any_element())
    }

    pub(super) fn render_explorer_tree(&mut self, width: f32, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if let Some(edit) = &self.explorer.edit {
            let label = ToolbarLocale::current(cx).app_text("tree.name");
            edit.field.update(cx, |field, cx| field.set_placeholder(label, cx));
        }
        if self.explorer.drag.active() && !self.explorer.drag.committing && !cx.has_active_drag() { self.explorer.drag.release(self.explorer.reduce_motion); }
        let (root_name, root_path, root_loading, rows) = match &self.tree {
            Some(tree) => (tree.root_name(), tree.root.clone(), tree.loading(&tree.root), tree.rows()),
            None => {
                let locale = ToolbarLocale::current(cx);
                if self.compact_layout(cx.global::<Settings>()) {
                    return div().id("tree-viewport").relative().w(px(width)).h_full().min_h(px(0.0)).flex_none()
                        .bg(theme.rail_bg).flex().flex_col().items_center().justify_center().pb(px(48.0))
                        .child(div().id("compact-open-folder").group("compact-open-folder")
                            .flex().flex_col().items_center().gap(px(12.0)).px(px(20.0)).py(px(16.0))
                            .rounded(px(12.0)).cursor_pointer()
                            .hover(|style| style.bg(theme.hover.opacity(0.65)))
                            .on_click(cx.listener(|workspace, _, window, cx| workspace.prompt_open(true, window, cx)))
                            .child(div().size(px(44.0)).rounded(px(10.0)).bg(theme.surface)
                                .border_1().border_color(theme.border.opacity(0.75))
                                .flex().items_center().justify_center()
                                .shadow(vec![theme.raised_shadow.clone()])
                                .child(icon(IconName::Folder, 20.0, theme.muted)))
                            .child(div().text_size(px(13.0)).text_color(theme.muted)
                                .child(locale.app_text("chrome.noOpenFolder"))))
                        .into_any_element();
                }
                return div().id("tree-viewport").relative().w(px(width)).h_full().min_h(px(0.0)).flex_none()
                    .bg(theme.rail_bg).p(px(10.0))
                    .child(button("navigation-open-folder", locale.app_text("home.openFolder"), Some(IconName::FolderOpen), ButtonKind::Ghost, theme)
                        .on_click(cx.listener(|workspace, _, window, cx| workspace.prompt_open(true, window, cx))))
                    .into_any_element();
            }
        };
        let active_path = self.tab().and_then(|tab| tab.document.read(cx).path());
        let revision = std::sync::Arc::as_ptr(&rows) as *const () as usize;
        if self.explorer.drag.needs_commit_check(revision) {
            let model = self.explorer_drag_rows();
            self.explorer.drag.check_commit(revision, || model, self.explorer.reduce_motion);
        }
        if !self.explorer.drag.active() { self.explorer.drag_rows = None; }
        let rows = self.explorer.drag_rows.clone().unwrap_or(rows);
        let time_sorted = self.tree.as_ref().is_some_and(|tree| tree.sort() != crate::settings::FileTreeSort::Name);
        self.explorer.drag.begin_frame(self.explorer.reduce_motion);
        self.sync_tree_preview(&rows, cx);
        let drag_layout = self.explorer.drag.layout();
        let landing = self.explorer.drag.landing_index();
        let preview_path = self.tabs.iter().find(|tab| tab.preview).and_then(|tab| tab.document.read(cx).path());
        if self.tree_animation.as_ref().is_some_and(|animation| animation.started.elapsed() >= TREE_CHEVRON_DURATION) {
            self.tree_animation = None;
        }
        let tree_animation = self.tree_animation.clone();
        let reduce_motion = self.explorer.reduce_motion;
        let selection_animation = self.tree_selection_animation.clone();
        let hovered = self.explorer.hovered.clone();
        let edit = self.explorer.edit.as_ref().map(|edit| (edit.kind, edit.path.clone(), edit.field.clone()));
        let insert_index = self.tree_create_insertion(&rows);
        let highlighted_path = self.explorer.search_matches.get(self.explorer.search_index)
            .and_then(|index| rows.get(*index)).map(|row| row.entry.path.clone())
            .or_else(|| self.explorer.search_keyboard_nav.then(|| self.explorer.search_focused.clone()).flatten())
            .or_else(|| self.explorer.located_folder().map(Path::to_path_buf));
        let search_query = self.explorer.search_query.clone();
        let search_visible = !self.explorer.drag.active() && (self.explorer.search_visible || !self.explorer.search_query.is_empty());
        let count = drag_layout.len(rows.len() + 1) - 1 + usize::from(insert_index.is_some());
        let row_hover = gpui::rgba(TREE_ROW_HOVER);
        let root = (!search_visible).then(|| {
            let hover_path = root_path.clone();
            let menu_path = root_path.clone();
            let controls = (!self.explorer.drag.active() && hovered.as_ref() == Some(&root_path))
                .then(|| tree_controls(&root_path, 14.0, theme.fg.opacity(0.08), theme, cx));
            let target = self.explorer.drag.is_target(&root_path);
            // 为右侧操作预留位置，避免悬停时目录名的显示宽度变化。
            let name = div().min_w_0().truncate().child(root_name.replace(char::is_control, " "));
            let title = div().flex_1().min_w_0().flex().items_center();
            let title = if self.explorer.drag.active() { title.child(name) }
                else { title.child(self.root_menu_button(name, theme, cx)) };
            tree_root_row().id("tree-root").relative().min_w_0().mx(px(TREE_ROW_PADDING))
                .text_color(theme.fg)
                .when(highlighted_path.as_ref() == Some(&root_path), |el| el.bg(theme.sidebar_active))
                .when(target, |el| el.child(drop_outline(0.0, theme)).child(tree_drag::receiving_icon(theme)))
                .child(title)
                .children(root_loading.then(|| tree_spinner("tree-root-spinner", theme.accent, reduce_motion)))
                .when(!self.explorer.drag.active(), |el| el.child(div().flex_none()
                    .w(px(2.0 * TREE_CONTROL_SIZE + TREE_CONTROL_GAP)).children(controls)))
                .children(self.render_root_menu(theme, cx))
                .on_hover(cx.listener(move |workspace, entered, _, cx| {
                    if *entered { workspace.explorer.hovered = Some(hover_path.clone()); }
                    else if workspace.explorer.hovered.as_ref() == Some(&hover_path) { workspace.explorer.hovered = None; }
                    cx.notify();
                }))
                .on_click(cx.listener(|workspace, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    let focused = workspace.tree.as_ref().map(|tree| tree.root.clone());
                    workspace.focus_tree_search(focused, window, cx);
                }))
                .on_mouse_down(MouseButton::Right, cx.listener(move |workspace, event: &gpui::MouseDownEvent, _, cx| {
                    workspace.open_tree_menu(menu_path.clone(), true, true, event.position, cx);
                })).into_any_element()
        });
        let theme = theme.clone();
        let list = uniform_list("file-tree", count, {
            let theme = theme.clone();
            cx.processor(move |workspace, range: std::ops::Range<usize>, window, cx| {
                // uniform_list 即使滚远也会单独测量首行。只返回行高，避免屏外落位动画被反复保留。
                if range == (0..1) && workspace.tree_scroll.0.borrow().base_handle.offset().y <= -px(TREE_ROW_HEIGHT) {
                    return vec![div().w_full().h(px(TREE_ROW_HEIGHT)).into_any_element()];
                }
                let items = range.map(|list_index| {
                    let display_index = list_index + 1;
                    let Some(index) = drag_layout.original(display_index).or(landing) else { return div().w_full().h(px(TREE_ROW_HEIGHT)).px(px(8.0)).child(workspace.explorer.drag.gap_row(&theme)).into_any_element(); };
                    if insert_index == Some(index) {
                        let (kind, parent, field) = edit.as_ref().expect("creation row has an editor");
                        let depth = rows.iter().find(|row| &row.entry.path == parent).map_or(0, |row| row.depth);
                        let icon_name = if matches!(kind, super::explorer_actions::EditKind::NewFolder) { IconName::FolderOpen } else { IconName::FileText };
                        let field = div().id(("tree-create-field", index)).relative().w_full().h(px(TREE_ROW_HEIGHT)).flex().items_center().gap(px(6.0))
                            .pl(px(42.0 + depth as f32 * 12.0)).pr(px(12.0))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(icon(icon_name, 13.0, theme.muted)).child(field.clone());
                        return if reduce_motion { field.into_any_element() } else {
                            field.with_animation(("tree-create-motion", index), Animation::new(TREE_SELECTION_DURATION).with_easing(tree_selection_ease),
                                |element, progress| element.top(px(-4.0 * (1.0 - progress))).opacity(progress))
                            .into_any_element()
                        };
                    }
                    let row_index = index - 1 - usize::from(insert_index.is_some_and(|insert| insert < index));
                    let row = rows[row_index].clone();
                    let matches_path = |path: Option<&Path>| path == Some(row.entry.path.as_path()) || path == row.entry.resolved_path.as_deref();
                    let active = active_path.is_some() && matches_path(active_path.as_deref());
                    let preview = preview_path.is_some() && matches_path(preview_path.as_deref());
                    let path = row.entry.path.clone();
                    let hover_path = path.clone();
                    let menu_path = path.clone();
                    let is_dir = row.entry.is_dir;
                    let can_expand = row.can_expand && !workspace.explorer.drag.empties_folder(index);
                    let expanded = row.expanded && can_expand;
                    let chevron = is_dir.then(|| {
                        let folder = path.clone();
                        // 保留固定的点击区域，覆盖收起后箭头消失的情况。
                        tree_chevron_slot().id("tree-chevron")
                            .when(can_expand, |el| el.child(tree_chevron(expanded, Some(&path), tree_animation.as_ref(), theme.muted)))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |workspace, _, window, cx| {
                                cx.stop_propagation();
                                workspace.focus_tree_search(Some(folder.clone()), window, cx);
                                if can_expand { workspace.toggle_tree_folder(&folder, cx); }
                            }))
                            .into_any_element()
                    });
                    let kind = match (is_dir, expanded) {
                        (true, true) => IconName::FolderOpen,
                        (true, false) => IconName::Folder,
                        (false, _) => IconName::FileText,
                    };
                    let target = workspace.explorer.drag.is_target(&path);
                    let file_icon = if target { tree_drag::receiving_icon(&theme) } else if row.entry.pending_download && !row.entry.is_dir { icon(IconName::Download, TREE_ROW_ICON_SIZE, theme.muted).into_any_element() } else if row.loading { tree_spinner(("tree-spinner", index), theme.muted, reduce_motion) }
                        else { icon(kind, TREE_ROW_ICON_SIZE, if active { theme.accent } else { theme.muted }).into_any_element() };
                    let marker = active.then(|| tree_selection_marker(list_index, row.depth, selection_animation.as_ref(), theme.accent));
                    let controls = (is_dir && !workspace.explorer.drag.active() && hovered.as_ref() == Some(&path))
                        .then(|| tree_controls(&path, 12.0, theme.hover, &theme, cx));
                    let editing = edit.as_ref().filter(|(kind, edit_path, _)| matches!(kind, super::explorer_actions::EditKind::Rename) && edit_path == &path)
                        .map(|(_, _, field)| field.clone());
                    let label = if let Some(field) = editing {
                        div().id(("tree-rename-field", index)).flex_1().min_w(px(0.0))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(|_, _, cx| cx.stop_propagation()).child(field).into_any_element()
                    } else {
                        div().flex_1().min_w(px(0.0)).overflow_hidden().when(preview, |el| el.italic().opacity(0.85))
                            .child(TreeLabel::new(row.entry.name.clone()).highlight_match(&search_query, theme.search_match)).into_any_element()
                    };
                    let drag = PathDrag { path: path.clone(), root: root_path.clone(), directory: is_dir, title: row.entry.name.clone().into(), visual: Default::default() };
                    let weak = cx.entity().downgrade();
                    let indent = TREE_ROW_INDENT * (row.depth + 1) as f32 + TREE_CHEVRON_SLOT + TREE_ROW_GAP;
                    let animated_path = path.clone();
                    let entry = row.entry.clone();
                    let button = tree_row(if is_dir { indent - TREE_CHEVRON_SLOT - TREE_ROW_GAP } else { indent })
                        .id(("tree", index)).when(row.entry.pending_download, |el|{let hint=ToolbarLocale::current(cx).app_text("dav.pending");el.aria_label(format!("{} · {hint}",row.entry.name)).tooltip(tooltip(hint))}).relative().cursor_pointer().text_color(if active { theme.accent } else { theme.fg })
                        .when(active, |el| el.font_weight(FontWeight::SEMIBOLD))
                        .when((active || highlighted_path.as_ref() == Some(&path)) && !target, |el| el.bg(theme.sidebar_active))
                        .when(target, |el| el.child(drop_outline(row.depth as f32 * TREE_ROW_INDENT, &theme)))
                        .when(!workspace.explorer.drag.active(), |el| el.hover(|style| style.bg(row_hover)))
                        .children(chevron).child(file_icon)
                        .child(label)
                        .when(!is_dir && !row.entry.pending_download, |el| el
                            .hover_listener_mode(gpui::HoverListenerMode::InputModalityIndependent)
                            .on_mouse_move(cx.listener(move |workspace, event: &gpui::MouseMoveEvent, window, cx| {
                                if event.pressed_button.is_none() && window.is_window_active() {
                                    workspace.request_tree_preview(row_index, &entry, event.position, cx);
                                }
                            }))
                            .children(workspace.explorer.preview.card(row_index, &theme, workspace.explorer.reduce_motion, cx)))
                        .children(controls)
                        .when(edit.is_none() && workspace.explorer.mutating.is_empty() && !workspace.explorer.drag.committing, |el| el.on_drag(drag, move |item, offset, window, cx| {
                            *item.visual.lock().expect("drag geometry lock") = Some(crate::ui::path_drag::DragPose {
                                bounds: gpui::Bounds::new(window.mouse_position() - offset, gpui::size(px(width - 16.0), px(28.0))), lift: 0.0, row: true, settled: false });
                            let _ = weak.update(cx, |workspace, cx| { workspace.begin_explorer_drag(item); cx.notify(); });
                            let released = weak.clone();
                            cx.new(|cx| {
                                cx.on_release(move |_: &mut PathDragPreview, cx| {
                                    let _ = released.update(cx, |workspace, cx| {
                                        if !workspace.explorer.drag.committing { workspace.explorer.drag.release(workspace.explorer.reduce_motion); }
                                        cx.notify();
                                    });
                                }).detach();
                                PathDragPreview { item: item.clone(), document: None, document_motion: Default::default(), folder: None, folder_fx: None, size: None, row: Some((width - 16.0, indent)), row_icon: kind,
                                    folder_grab: is_dir.then_some(offset), lift: crate::ui::motion::Spring::new([0.0], 520.0, 24.0), last: Instant::now() }
                            })
                        }))
                        .on_hover(cx.listener(move |workspace, entered, _, cx| {
                            if *entered { workspace.explorer.hovered = Some(hover_path.clone()); }
                            else {
                                workspace.explorer.preview.leave(&hover_path);
                                if workspace.explorer.hovered.as_ref() == Some(&hover_path) { workspace.explorer.hovered = None; }
                            }
                            cx.notify();
                        }))
                        .on_mouse_down(MouseButton::Right, cx.listener(move |workspace, event: &gpui::MouseDownEvent, _, cx| {
                            workspace.open_tree_menu(menu_path.clone(), is_dir, false, event.position, cx);
                        }))
                        .on_click(cx.listener(move |workspace, event: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            workspace.focus_tree_search(Some(path.clone()), window, cx);
                            if is_dir && event.click_count() >= 2 {
                                workspace.run_tree_action(super::explorer_actions::TreeAction::Rename, path.clone(), window, cx);
                            } else if is_dir && can_expand { workspace.toggle_tree_folder(&path, cx); }
                            else if is_dir { }
                            else { workspace.open_tree_file(path.clone(), event.click_count(), window, cx); }
                        }));
                    let row = div().relative().size_full().when(workspace.explorer.drag.dimmed_source(index), |el| el.opacity(0.42)).child(button)
                        .children(marker.map(|marker| div().absolute().left(px(-8.0)).top(px(-1.0)).size_full().child(marker))).into_any_element();
                    let row = workspace.explorer.drag.animate_row(&animated_path, display_index, row, reduce_motion, time_sorted, &theme);
                    div().w_full().h(px(TREE_ROW_HEIGHT)).px(px(TREE_ROW_PADDING)).flex().items_center()
                        .child(div().w_full().h(px(TREE_ROW_CONTENT_HEIGHT)).child(row)).into_any_element()
                }).collect();
                if workspace.explorer.drag.running() { window.request_animation_frame(); }
                items
            })
        }).track_scroll(&self.tree_scroll).pb(px(9.0)).min_h(px(0.0)).size_full();

        let handle = self.tree_scroll.0.borrow().base_handle.clone();
        let drag_scroll = f32::from(handle.offset().y) - TREE_ROW_HEIGHT;
        let backdrop = self.explorer.drag.backdrop(drag_scroll, TREE_ROW_PADDING, &theme);
        let feedback = self.explorer.drag.feedback(drag_scroll, TREE_ROW_PADDING, &theme);
        let height = f32::from(handle.bounds().size.height).max(0.0);
        let max_scroll = f32::from(handle.max_offset().y);
        let content = height + max_scroll;
        let thumb_height = if content > 0.0 { (height * height / content).clamp(20.0_f32.min(height), height) } else { height };
        let thumb_top = if max_scroll > 0.0 { (-f32::from(handle.offset().y) / max_scroll).clamp(0.0, 1.0) * (height - thumb_height) } else { 0.0 };
        let scroll_animation = self.explorer.scroll_animation.filter(|(started, _, _, _)| started.elapsed() < Duration::from_millis(120));
        let scrollbar = (max_scroll > 0.0 && (self.explorer.scroll_visible || scroll_animation.is_some())).then(|| {
            let thumb = div().absolute().top(px(thumb_top)).left(px(2.0)).w(px(4.0)).h(px(thumb_height))
                .rounded_full().bg(theme.scrollbar);
            let thumb = if let Some((_, id, from, to)) = scroll_animation {
                thumb.with_animation(("tree-scrollbar-fade", id), Animation::new(Duration::from_millis(120)).with_easing(ease_in_out),
                    move |thumb, progress| thumb.opacity(from + (to - from) * progress)).into_any_element()
            } else { thumb.into_any_element() };
            div().id("tree-scrollbar").absolute().right(px(0.0)).top(px(0.0)).bottom(px(0.0)).w(px(8.0))
                .cursor(gpui::CursorStyle::OpenHand)
                .on_mouse_down(MouseButton::Left, cx.listener(move |workspace, event: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let y = f32::from(event.position.y - workspace.tree_scroll.0.borrow().base_handle.bounds().top());
                    workspace.explorer.scroll_dragging = true;
                    workspace.explorer.scroll_drag_anchor = if y >= thumb_top && y <= thumb_top + thumb_height { y - thumb_top } else { thumb_height / 2.0 };
                    workspace.move_tree_scrollbar(y, cx);
                }))
                .child(thumb)
        });
        let menu = self.render_tree_menu(&theme, cx);
        let search_field = self.explorer.search_field.clone();
        let search_count = if self.explorer.search_query.is_empty() { String::new() } else {
            format!("{}/{}", if self.explorer.search_matches.is_empty() { 0 } else { self.explorer.search_index + 1 }, self.explorer.search_matches.len())
        };
        // 隐藏输入框保留键盘焦点，鼠标命中区限制在根目录按钮左侧的空隙里。
        let search = search_field.map(|field| div().id("tree-speed-search").absolute()
            .top(px(if search_visible { 8.0 } else { 14.0 })).left(px(if search_visible { 12.0 } else { 4.0 }))
            .w(px(if search_visible { (width - 24.0).clamp(0.0, 220.0) } else { 1.0 })).h(px(26.0)).flex().items_center()
            .when(!search_visible, |el| el.opacity(0.0).overflow_hidden())
            .when(search_visible, |el| el.rounded(px(6.0)).bg(theme.surface).border_1().border_color(theme.border))
            .when(search_visible, |el| el.child(icon(IconName::Search, 13.0, theme.muted)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(field).when(search_visible, |el| el.child(div().px(px(5.0)).text_size(px(11.0)).text_color(theme.muted).child(search_count))));
        let tracking = self.explorer.scroll_dragging.then(|| {
            let workspace = cx.entity().downgrade();
            let dragging = self.explorer.scroll_dragging;
            div().absolute().size_full().child(gpui::canvas(|_, _, _| (), move |_, _, window, _| {
                if dragging { window.set_window_cursor_style(gpui::CursorStyle::ClosedHand); }
                let moving = workspace.clone();
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _, cx| {
                    if phase != gpui::DispatchPhase::Bubble { return; }
                    let _ = moving.update(cx, |workspace, cx| {
                        if event.pressed_button != Some(MouseButton::Left) {
                            workspace.end_tree_scroll_drag(cx);
                            cx.notify();
                            return;
                        }
                        let bounds = workspace.tree_scroll.0.borrow().base_handle.bounds();
                        if workspace.explorer.scroll_dragging {
                            workspace.move_tree_scrollbar(f32::from(event.position.y - bounds.top()), cx);
                        }
                    });
                });
                let released = workspace.clone();
                window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, _, cx| {
                    if phase == gpui::DispatchPhase::Bubble && event.button == MouseButton::Left {
                        let _ = released.update(cx, |workspace, cx| {
                            workspace.end_tree_scroll_drag(cx);
                            cx.notify();
                        });
                    }
                });
            }).size_full())
        });
        // 键盘定位在列表布局时才更新偏移，绘制时读取可以与列表同帧显示或收起阴影。
        let shadow_color: gpui::Hsla = gpui::rgb(if theme.dark { 0x000000 } else { 0x19262d }).into();
        let shadow_opacity = if theme.dark { 0.24 } else { 0.09 };
        let shadow_scroll = handle.clone();
        let shadow = gpui::canvas(|_, _, _| (), move |bounds, _, window, _| {
            let strength = (-f32::from(shadow_scroll.offset().y) / 6.0).clamp(0.0, 1.0);
            if strength > 0.0 {
                window.paint_quad(gpui::fill(bounds, gpui::linear_gradient(180.0,
                    gpui::linear_color_stop(shadow_color.opacity(strength * shadow_opacity), 0.0),
                    gpui::linear_color_stop(shadow_color.opacity(0.0), 1.0))));
            }
        }).absolute().top_0().w_full().h(px(4.0));
        let body = div().child(backdrop).child(list).child(feedback).child(shadow).children(scrollbar);
        tree_viewport(root, body, handle).id("tree-viewport").w(px(width)).h_full().min_h(px(0.0)).flex_none()
            .bg(theme.rail_bg).text_size(px(14.0))
            .on_drag_move(cx.listener(|workspace, event: &gpui::DragMoveEvent<PathDrag>, _, cx| {
                if workspace.explorer.edit.is_some() || !workspace.explorer.mutating.is_empty() || workspace.explorer.drag.committing { return; }
                let item = event.drag(cx).clone();
                if event.bounds.contains(&event.event.position) {
                    workspace.begin_explorer_drag(&item);
                    if workspace.hover_explorer_drag(event.event.position) { cx.notify(); }
                } else if workspace.explorer.drag.leave(workspace.explorer.reduce_motion) { cx.notify(); }
            }))
            .on_drop(cx.listener(|workspace, item: &PathDrag, window, cx| {
                if workspace.explorer.edit.is_some() || !workspace.explorer.mutating.is_empty() || workspace.explorer.drag.committing { return; }
                // 快速拖放可能只有启动手势的一次移动，松手前没有额外的悬停事件。
                workspace.hover_explorer_drag(window.mouse_position());
                if let Some((root, destination)) = workspace.explorer.drag.take_move_destination(workspace.explorer.reduce_motion) {
                    workspace.move_tree_entry(item.clone(), root, destination, None, cx);
                    cx.notify();
                } else if let Some(placement) = workspace.explorer.drag.placement() {
                    workspace.explorer.drag.commit(workspace.explorer.reduce_motion);
                    workspace.place_tree_entry(item.clone(), placement, cx); cx.notify();
                }
            }))
            .on_key_down(cx.listener(|workspace, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && cx.has_active_drag() {
                    workspace.explorer.drag.release(workspace.explorer.reduce_motion); cx.stop_active_drag(window); cx.notify(); return;
                }
                if workspace.explorer.search_field.as_ref().is_some_and(|field| field.focus_handle(cx).is_focused(window)) {
                    workspace.tree_search_key(event, window, cx);
                }
            }))
            .on_click(cx.listener(|workspace, _, window, cx| workspace.focus_tree_search(None, window, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|workspace, event: &gpui::MouseDownEvent, _, cx| {
                if let Some(root) = workspace.tree.as_ref().map(|tree| tree.root.clone()) {
                    workspace.open_tree_menu(root, true, true, event.position, cx);
                }
            }))
            .capture_any_mouse_down(cx.listener(|workspace, event: &gpui::MouseDownEvent, _, cx| {
                if workspace.explorer.preview.dismiss(event.position) { cx.notify(); }
            }))
            .on_scroll(cx.listener(|workspace, event: &gpui::ScrollEvent, _, cx| {
                workspace.explorer.preview.dismiss(event.position);
                workspace.show_tree_scrollbar(Duration::from_millis(900), cx);
            }))
            .on_mouse_move(cx.listener(|workspace, event: &gpui::MouseMoveEvent, _, cx| {
                // 离开点击位置经过目录或行间空白再原路返回时，也允许重新预览。
                if event.pressed_button.is_none() { workspace.explorer.preview.moved_since_dismissal(event.position); }
                let bounds = workspace.tree_scroll.0.borrow().base_handle.bounds();
                if workspace.explorer.scroll_dragging {
                    workspace.move_tree_scrollbar(f32::from(event.position.y - bounds.top()), cx);
                } else {
                    let near = event.position.x >= bounds.right() - px(20.0);
                    if near != workspace.explorer.scroll_near {
                        workspace.explorer.scroll_near = near;
                        workspace.show_tree_scrollbar(if near { Duration::from_millis(900) } else { Duration::from_millis(240) }, cx);
                    }
                }
            }))
            .hover_listener_mode(gpui::HoverListenerMode::InputModalityIndependent)
            .on_hover(cx.listener(|workspace, hovered: &bool, _, cx| {
                if !*hovered {
                    if workspace.explorer.preview.clear() { cx.notify(); }
                    workspace.explorer.scroll_near = false;
                    if workspace.explorer.scroll_visible { workspace.show_tree_scrollbar(Duration::from_millis(240), cx); }
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|workspace, _, _, cx| workspace.end_tree_scroll_drag(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|workspace, _, _, cx| workspace.end_tree_scroll_drag(cx)))
            .children(search).children(tracking).children(menu).into_any_element()
    }

    fn move_tree_scrollbar(&mut self, y: f32, cx: &mut Context<Self>) {
        let handle = self.tree_scroll.0.borrow().base_handle.clone();
        let height = f32::from(handle.bounds().size.height).max(0.0);
        let max_scroll = f32::from(handle.max_offset().y);
        if height <= 0.0 || max_scroll <= 0.0 { return; }
        let thumb = (height * height / (height + max_scroll)).clamp(20.0_f32.min(height), height);
        let track = (height - thumb).max(1.0);
        let fraction = ((y - self.explorer.scroll_drag_anchor) / track).clamp(0.0, 1.0);
        handle.set_offset(gpui::point(px(0.0), px(-fraction * max_scroll)));
        cx.notify();
    }

    fn end_tree_scroll_drag(&mut self, cx: &mut Context<Self>) {
        if self.explorer.scroll_dragging {
            self.explorer.scroll_dragging = false;
            self.show_tree_scrollbar(Duration::from_millis(900), cx);
        }
    }

    pub(super) fn toggle_tree_folder(&mut self, path: &Path, cx: &mut Context<Self>) {
        if let Some(tree) = &mut self.tree {
            match tree.toggle_message(path) {
                Ok(expanded) => {
                    self.animate_tree_chevron(path.to_path_buf(), expanded);
                    self.sync_tree_selection(false, cx);
                    if expanded { self.queue_tree_scan(path.to_path_buf(), false, cx); }
                    else { self.cancel_hidden_tree_scan(); }
                }
                Err(error) => self.notice = Some(error.render(ToolbarLocale::current(cx)).into()),
            }
            self.recompute_tree_search(cx);
            cx.notify();
        }
    }
}

fn drop_outline(indent: f32, theme: &Theme) -> gpui::Div {
    div().absolute().left(px(indent)).right_0().top_0().bottom_0().rounded(px(6.0))
        .border_1().border_color(theme.accent.opacity(0.8)).bg(theme.accent.opacity(0.12))
}

pub(super) fn tree_spinner(id: impl Into<gpui::ElementId>, color: gpui::Hsla, reduce_motion: bool) -> AnyElement {
    let spinner = div().id(id).w(px(16.0)).flex_none();
    if reduce_motion { return spinner.child(icon(IconName::RotateCcw, 12.0, color)).into_any_element(); }
    spinner.child(icon(IconName::RotateCcw, 12.0, color)
        .with_animation("tree-loading", Animation::new(Duration::from_millis(900)).repeat(), |element, progress| {
            element.with_transformation(Transformation::rotate(radians(progress * std::f32::consts::TAU)))
        })).into_any_element()
}

const TREE_CONTROL_SIZE: f32 = 20.0;
const TREE_CONTROL_GAP: f32 = 1.0;

fn tree_controls(path: &Path, icon_size: f32, hover: gpui::Hsla, theme: &Theme, cx: &mut Context<Workspace>) -> AnyElement {
    use super::explorer_actions::TreeAction;
    let actions = [
        (IconName::FilePlus, "tree.newFile", TreeAction::NewFile),
        (IconName::FolderPlus, "tree.newFolder", TreeAction::NewFolder),
    ];
    let mut controls = div().flex().items_center().gap(px(TREE_CONTROL_GAP)).flex_none();
    for (index, (name, tip, action)) in actions.into_iter().enumerate() {
        let path = path.to_path_buf();
        controls = controls.child(div().id(("tree-control", index)).size(px(TREE_CONTROL_SIZE)).flex_none().flex().items_center().justify_center()
            .rounded(px(5.0)).cursor_pointer().hover(|style| style.bg(hover))
            .child(icon(name, icon_size, theme.muted)).tooltip(tooltip(ToolbarLocale::current(cx).app_text(tip)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |workspace, _, window, cx| {
                cx.stop_propagation();
                workspace.run_tree_action(action, path.clone(), window, cx);
            })));
    }
    controls.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_list_targets_skip_only_the_root_and_include_new_entries() {
        assert_eq!(tree_list_index(0, None), 0);
        assert_eq!(tree_list_index(1, None), 0);
        assert_eq!(tree_list_index(100, None), 99);
        assert_eq!(tree_list_index(1, Some(1)), 1);
        assert_eq!(tree_list_index(4, Some(5)), 3);
        assert_eq!(tree_list_index(5, Some(5)), 5);
    }

    #[test]
    fn time_sort_drag_rejects_reordering_and_moves_without_a_manual_slot() {
        let root = Path::new("root");
        let rows: Vec<_> = [
            ("root", 0, true), ("root/dest", 1, true), ("root/dest/new.md", 2, false),
            ("root/old.md", 1, false), ("root/other.md", 1, false),
        ].into_iter().map(|(path, depth, folder)| tree_drag::Row {
            path: Path::new(path).into(), root: root.into(), depth, folder,
        }).collect();
        let item = PathDrag { path: "root/old.md".into(), root: root.into(), directory: false, title: "old.md".into(), visual: Default::default() };
        let mut drag = tree_drag::TreeDrag::default();
        drag.begin_workspace(&item, rows.clone(), 1, true, true);
        assert!(drag.dimmed_source(3));
        assert_eq!(drag.layout().len(rows.len()), rows.len());
        assert_eq!(drag.layout().gap(), None);
        drag.hover(50.0, TREE_ROW_HEIGHT * 4.8, true);
        assert!(drag.take_move_destination(true).is_none());
        assert!(drag.placement().is_none());

        // 旧文件会排在 new.md 后，松手不应等待它出现在第一行，也不写目标目录的手动顺序。
        drag.hover(50.0, TREE_ROW_HEIGHT * 1.5, true);
        assert!(drag.is_target(Path::new("root/dest")));
        assert_eq!(drag.layout().gap(), None);
        assert!(drag.placement().is_none());
        assert_eq!(drag.take_move_destination(true), Some((root.into(), "root/dest".into())));
        assert!(!drag.active());
        assert!(!drag.committing);

        drag.begin_workspace(&item, rows, 2, true, false);
        drag.hover(50.0, TREE_ROW_HEIGHT * 4.8, true);
        assert!(drag.take_move_destination(true).is_none());
        let placement = drag.placement().unwrap();
        assert_eq!(placement.parent, root);
        assert!(placement.before.is_none());
    }

    #[test]
    fn time_sort_folder_drag_rejects_descendants_and_finishes_for_collapsed_target() {
        let root = Path::new("root");
        let rows = [("root", 0), ("root/a", 1), ("root/a/sub", 2), ("root/b", 1)]
            .into_iter().map(|(path, depth)| tree_drag::Row {
                path: Path::new(path).into(), root: root.into(), depth, folder: true,
            }).collect();
        let item = PathDrag { path: "root/a".into(), root: root.into(), directory: true, title: "a".into(), visual: Default::default() };
        let mut drag = tree_drag::TreeDrag::default();
        drag.begin_workspace(&item, rows, 1, true, true);
        for row in 0..=2 {
            drag.hover(50.0, TREE_ROW_HEIGHT * (row as f32 + 0.5), true);
            assert!(drag.take_move_destination(true).is_none());
        }
        // 同级目录的下边缘原本用于重排，不能误移动进该目录。
        drag.hover(50.0, TREE_ROW_HEIGHT * 3.9, true);
        assert!(drag.take_move_destination(true).is_none());
        drag.hover(50.0, TREE_ROW_HEIGHT * 3.5, true);
        assert!(drag.is_target(Path::new("root/b")));
        assert!(drag.placement().is_none());
        assert_eq!(drag.take_move_destination(true), Some((root.into(), "root/b".into())));
        assert!(!drag.active());
    }

    #[test]
    fn scrolled_tree_drop_distinguishes_root_from_first_visible_folder() {
        let root = Path::new("root");
        let rows = [("root", 0, true), ("root/a", 1, true), ("root/a/n.md", 2, false), ("root/b", 1, true)]
            .into_iter().map(|(path, depth, folder)| tree_drag::Row {
                path: Path::new(path).into(), root: root.into(), depth, folder,
            }).collect();
        let item = PathDrag { path: "root/a/n.md".into(), root: root.into(), directory: false, title: "n.md".into(), visual: Default::default() };
        let mut drag = tree_drag::TreeDrag::default();
        drag.begin_workspace(&item, rows, 1, true, false);
        let scroll = -2.0 * TREE_ROW_HEIGHT;
        drag.hover(50.0, tree_drag_y(-1.0, scroll), true);
        assert!(drag.is_target(root));
        assert_eq!(drag.placement().unwrap().parent, root);
        assert_eq!(drag.layout().gap(), Some(1));
        drag.hover(50.0, tree_drag_y(15.0, scroll), true);
        assert!(drag.is_target(Path::new("root/b")));
        assert_eq!(drag.placement().unwrap().parent, Path::new("root/b"));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn pinned_tree_root_stays_above_a_scrolling_split_pane() {
        use gpui::{ScrollDelta, ScrollEvent, canvas, point};
        struct Pane {
            scroll: UniformListScrollHandle,
            root_top: Rc<Cell<gpui::Pixels>>,
            searching: bool,
        }
        impl Render for Pane {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let top = self.root_top.clone();
                let root = (!self.searching).then(|| tree_root_row().child(canvas(
                    move |bounds, _, _| top.set(bounds.top()), |_, _, _, _| (),
                ).size_full()).into_any_element());
                let list = uniform_list("file-tree", 1000, |range, _, _| {
                    range.map(|_| div().w_full().h(px(TREE_ROW_HEIGHT))).collect()
                }).track_scroll(&self.scroll).pb(px(9.0)).size_full();
                let handle = self.scroll.0.borrow().base_handle.clone();
                tree_viewport(root, div().child(list), handle).id("tree-viewport").w(px(240.0)).h(px(128.0))
                    .on_scroll(cx.listener(|_, _, _, cx| cx.notify()))
            }
        }
        let mut app = gpui::TestAppContext::single();
        let scroll = UniformListScrollHandle::new();
        let handle = scroll.0.borrow().base_handle.clone();
        let top = Rc::new(Cell::new(px(-1.0)));
        let (view, cx) = app.add_window_view(|_, _| Pane { scroll: scroll.clone(), root_top: top.clone(), searching: false });
        let viewport = handle.bounds();
        assert_eq!(top.get(), px(5.0));
        assert_eq!(viewport.top(), px(34.0));
        assert_eq!(viewport.bottom(), px(128.0));
        for y in [15.0, 65.0] {
            top.set(px(-1.0));
            let before = handle.offset().y;
            cx.simulate_event(ScrollEvent {
                position: point(px(60.0), px(y)), delta: ScrollDelta::Pixels(point(px(0.0), px(-300.0))), ..Default::default()
            });
            assert_eq!(handle.offset().y, before - px(300.0));
            assert_eq!(top.get(), px(5.0));
        }
        scroll.scroll_to_item(tree_list_index(1000, None), ScrollStrategy::Top);
        view.update(cx, |pane, cx| { pane.searching = true; cx.notify(); });
        cx.run_until_parked();
        assert_eq!(handle.bounds(), viewport);
        assert_eq!(handle.offset().y, -handle.max_offset().y);
        scroll.scroll_to_item(tree_list_index(1, None), ScrollStrategy::Top);
        view.update(cx, |pane, cx| { pane.searching = false; cx.notify(); });
        cx.run_until_parked();
        assert_eq!(handle.offset().y, px(0.0));
        assert_eq!(top.get(), px(5.0));
    }
}
