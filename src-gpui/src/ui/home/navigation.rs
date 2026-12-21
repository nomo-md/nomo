//! 主页分组入口、文件夹卡片和拖放反馈；文件夹点击直接打开工作区。
use super::*;
use crate::ui::components::SIDEBAR_ROW_ICON_SIZE;
use library::FavoriteEntry;

const REFLOW_ARRIVAL_DURATION: Duration = Duration::from_millis(150);

pub(super) fn entry_icon(path: &Path, directory: bool) -> IconName {
    if !directory {
        IconName::FileText
    } else if crate::webdav::is_remote(path) {
        IconName::Cloud
    } else {
        IconName::Folder
    }
}

impl Home {
    pub(super) fn draggable(&self, element: gpui::Stateful<gpui::Div>, node: &Node, size: Option<(f32, f32)>, document: Option<document_card::DocumentCover>, row_width: f32, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let weak = cx.entity().downgrade();
        let row = size.is_none().then_some((row_width, LIST_ROW_INSET));
        let folder = (size.is_some() && node.directory).then(|| self.folder_cover(node, cx));
        let folder_fx = self.card_motion.get(node.entry.path.as_path()).and_then(|state| state.folder.clone());
        let mut item = node.drag();
        if let Some(title) = self.views.projection.titles.get(&node.entry.path) { item.title = title.clone(); }
        if size.is_some() { if let Some(CachedPreview { preview: Preview::Ready { title, .. }, .. }) = self.previews.get(&node.entry.path) { item.title = title.clone(); } }
        let path = node.entry.path.clone();
        let directory = node.directory;
        element.on_mouse_down(MouseButton::Right, cx.listener(move |home, event: &gpui::MouseDownEvent, window, cx| {
            home.item_menu(path.clone(), directory, event.position, window, cx);
        })).when(self.page().sortable() && !self.grid_drag.committing, |el| el.on_drag(item, move |item, offset, window, cx| {
            let dimensions = size.map(|(w, h)| (w, h + CARD_LIFT))
                .unwrap_or_else(|| (row_width, list_row_height(row_width) - LIST_ROW_GAP));
            *item.visual.lock().expect("drag geometry lock") = Some(crate::ui::path_drag::DragPose {
                bounds: gpui::Bounds::new(window.mouse_position() - offset, gpui::size(px(dimensions.0), px(dimensions.1))), lift: 0.0, row: row.is_some(), settled: false });
            let document_motion = weak.update(cx, |home, cx| {
                home.dragging = Some(item.path.clone());
                home.begin_grid_drag(item, cx);
                home.set_card_pressed(item.path.as_path().into(), false, cx);
                home.set_card_hover(item.path.as_path().into(), false, cx);
                cx.notify();
                home.card_motion.get(item.path.as_path()).and_then(|state| state.document.clone())
            }).unwrap_or_default();
            let released = weak.clone();
            cx.new(|cx| {
                cx.on_release(move |preview: &mut PathDragPreview, cx| {
                    let _ = released.update(cx, |home, cx| {
                        if !home.grid_drag.committing {
                            home.land_grid(&preview.item, None);
                            home.release_drag(cx);
                        }
                        cx.notify();
                    });
                }).detach();
                PathDragPreview { item: item.clone(), document: document.clone(), document_motion, folder: folder.clone(), folder_fx: folder_fx.clone(), size, row,
                    row_icon: entry_icon(&item.path, item.directory), folder_grab: None,
                    lift: motion::Spring::new([0.0], 520.0, 24.0), last: Instant::now() }
            })
        }))
    }

    pub(crate) fn move_finished(&mut self, source: &Path, destination: &Path, error: Option<UiMessage>, cx: &mut Context<Self>) {
        if error.is_some() { self.grid_drag.end(reduced_motion(cx)); }
        self.browser.error = error;
        if let Some(parent) = source.parent() { self.queue_directory(parent.to_path_buf(), true, cx); }
        self.queue_directory(destination.to_path_buf(), true, cx);
        cx.notify();
    }

    pub(super) fn favorite_row(&self, entry: &FavoriteEntry, width: f32, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let path = entry.path.clone();
        let remove_path = path.clone();
        let directory = entry.directory;
        let title = if directory { entry_name(&path) } else { document_name(&path) };
        let icon_name = entry_icon(&path, directory);
        let open = if directory { HomeEvent::OpenFavoriteFolder(path.clone()) } else { HomeEvent::Open { path: path.clone(), directory: false } };
        let parent_hint = self.views.shortcut_hints.get(&path).cloned();
        let menu_path = path.clone();
        sidebar_row().id((gpui::ElementId::Path(path.as_path().into()), "home-favorite-row")).group("home-favorite-row")
            .relative().px(px(12.0)).cursor_pointer().hover(|element| element.bg(theme.hover))
            .text_color(theme.fg).tooltip(tooltip(views::display_path(&path)))
            .on_mouse_down(MouseButton::Right, cx.listener(move |home, event: &gpui::MouseDownEvent, window, cx| {
                home.item_menu(menu_path.clone(), directory, event.position, window, cx);
            }))
            .child(icon(icon_name, SIDEBAR_ROW_ICON_SIZE, theme.accent))
            .child(div().flex_1().min_w(px(0.0)).flex().items_center().gap(px(6.0)).pr(px(16.0))
                .child(div().min_w(px(0.0)).truncate().child(title))
                .children(parent_hint.map(|parent| {
                    div().flex_none().max_w(px(width * 0.35)).truncate()
                        .text_size(px(11.0)).text_color(theme.muted).child(parent)
                })))
            .child(small_icon_button((gpui::ElementId::Path(remove_path.as_path().into()), "home-unfavorite"), IconName::Close, false, theme)
                .absolute().right(px(4.0)).top(px(3.0)).bg(theme.hover)
                .invisible().group_hover("home-favorite-row", |element| element.visible())
                .tooltip(tooltip(ToolbarLocale::current(cx).app_text(if directory { "home.unfavoriteFolder" } else { "home.unfavorite" })))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |home, _, _, cx| {
                    cx.stop_propagation();
                    home.set_favorite(remove_path.clone(), directory, false, cx);
                })))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(open.clone())))
            .into_any_element()
    }

    fn folder_cover(&self, node: &Node, cx: &App) -> folder_card::FolderCover {
        let path = &node.entry.path;
        let locale = ToolbarLocale::current(cx);
        let is_remote = crate::webdav::is_remote(path);
        let summary = if is_remote { "WebDAV".to_owned() } else { self.browser.entries(path).map(|entries| {
            if entries.is_empty() { locale.app_text("home.emptyFolder").to_owned() }
            else { locale.app_format("home.folderItems", &[("count", &entries.len().to_string())]) }
        }).unwrap_or_else(|| "…".to_owned()) };
        let document = self.browser.cover_document(path);
        let preview = document.and_then(|entry| self.previews.get(&entry.path)).map(|entry| &entry.preview);
        let document_title = match preview {
            Some(Preview::Ready { title, .. }) => title.clone(),
            _ => document.map(|entry| document_name(&entry.path)).unwrap_or_default(),
        };
        folder_card::FolderCover {
            title: entry_name(path), summary: self.detail(path, summary), document_title, is_remote,
            image: match preview { Some(Preview::Ready { image, .. }) => Some(image.clone()), _ => None },
            error: match preview { Some(Preview::Failed(error)) => Some(error.render(locale).into()), _ => None },
            papers: self.browser.cover_papers(path), font_family: self.preview_theme.font_family.clone().into(),
        }
    }

    /// 大卡片和主页小入口共用同一个点击区域、收藏按钮与动效状态机。
    pub(super) fn folder_button(
        &mut self, path: &Path, theme: &Theme, cx: &mut Context<Self>,
    ) -> (gpui::Stateful<gpui::Div>, folder_card::FolderPose, Option<gpui::Stateful<gpui::Div>>) {
        let hover_path: Arc<Path> = path.into();
        let press_path = hover_path.clone();
        let release_path = hover_path.clone();
        let outside_path = hover_path.clone();
        let open = path.to_path_buf();
        let reduced = reduced_motion(cx);
        let state = self.card_motion.entry(hover_path.clone()).or_default();
        let fx = state.folder.get_or_insert_with(Default::default);
        let mut fx = fx.borrow_mut();
        fx.hover(state.hovered && self.dragging.is_none() && !reduced);
        let pose = fx.pose(self.grid_time, reduced);
        drop(fx);
        let hovered = state.hovered;
        let favorite = self.card_favorite(path, true);
        let reveal = if favorite.active { 1.0 } else if reduced { f32::from(hovered) } else { pose.open.clamp(0.0, 1.0) };
        let star = (hovered || reveal > 0.0).then(|| Self::favorite_button(hover_path.clone(), true, favorite, reveal, theme, cx));
        let card = div().id((gpui::ElementId::Path(hover_path.clone()), "home-folder-card"))
            .relative().cursor_pointer()
            .when(self.still(path), |el| el.tooltip(tooltip(views::display_path(path))))
            .on_hover(cx.listener(move |home, hovered, _, cx| home.set_card_hover(hover_path.clone(), *hovered, cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(move |home, _, _, cx| home.set_card_pressed(press_path.clone(), true, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(move |home, _, _, cx| home.set_card_pressed(release_path.clone(), false, cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(move |home, _, _, cx| home.set_card_pressed(outside_path.clone(), false, cx)))
            .on_click(cx.listener(move |home, _, _, cx| home.open_node(open.clone(), true, cx)));
        (card, pose, star)
    }

    pub(super) fn folder_card(&mut self, node: &Node, width: f32, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let path = &node.entry.path;
        let (card, pose, star) = self.folder_button(path, theme, cx);
        let height = card_height(width);
        let cover = self.folder_cover(node, cx);
        let placeholder = self.dragging.as_ref() == Some(path) && !self.grid_drag.committing;
        let favorite_button = star.filter(|_| !placeholder).map(|button| {
            button.right(px(document_card::FAVORITE_RIGHT)).top(px(document_card::FAVORITE_TOP)).into_any_element()
        });
        let paper = div().absolute().left_0().top(px(CARD_LIFT))
            .child(cover.render_with_favorite(width, height, pose, favorite_button, theme))
            .when(placeholder, |el| el.opacity(0.0));
        let card = card.w(px(width)).h(px(height + CARD_LIFT)).flex_none()
            .when(placeholder, |el| el.bg(theme.hover).rounded(px(14.0))).child(paper);
        self.draggable(card, node, Some((width, height)), None, 0.0, cx).into_any_element()
    }

    pub(super) fn drag_rows(rows: &[Node]) -> Vec<crate::ui::tree_drag::Row> {
        rows.iter().map(|node| crate::ui::tree_drag::Row { path: node.entry.path.as_path().into(), root: node.root.clone(), depth: 0, folder: node.directory }).collect()
    }

    pub(super) fn begin_grid_drag(&mut self, item: &PathDrag, cx: &App) {
        if self.page().sortable() && !self.grid_drag.active() && self.browser.grid.iter().any(|node| node.entry.path == item.path) {
            self.dragging = Some(item.path.clone());
            self.grid_drag_rows = Some(self.browser.grid.clone());
            self.grid_drag.begin(item, Self::drag_rows(&self.browser.grid), self.browser.revision as usize, reduced_motion(cx));
        }
    }

    pub(super) fn animate_card(
        &mut self,
        path: &Path,
        index: usize,
        layout: GridLayout,
        row_height: f32,
        reflow: bool,
        child: gpui::AnyElement,
        reduced: bool,
        theme: &Theme,
    ) -> gpui::AnyElement {
        if layout.slide.is_some() && self.dragging.is_none() { return child; }
        let pitch = layout.card_width + GRID_GAP;
        let target = [(index % layout.columns) as f32 * pitch, (index / layout.columns) as f32 * row_height];
        let position = self.grid_positions.entry(path.to_path_buf()).or_default();
        position.frame = self.grid_frame;
        let can_animate_reflow = !reduced && self.dragging.is_none();
        position.reflow_started = position.reflow_started.filter(|started| {
            can_animate_reflow && self.grid_time.saturating_duration_since(*started) < REFLOW_ARRIVAL_DURATION
        });
        if can_animate_reflow && reflow && position.motion.borrow_mut().snap_distant_reflow(target, [pitch + 0.5, GRID_GAP]) {
            // 跨行或跨多列时在目标格入场，避免卡片沿对角线扫过网格。
            position.reflow_started.get_or_insert(self.grid_time);
        }
        let child = if let Some(started) = position.reflow_started {
            let elapsed = self.grid_time.saturating_duration_since(started);
            let progress = motion::ease(elapsed.as_secs_f32() / REFLOW_ARRIVAL_DURATION.as_secs_f32());
            div().relative().size_full().top(px(8.0 * (1.0 - progress)))
                .opacity(0.65 + 0.35 * progress).child(child).into_any_element()
        } else {
            child
        };
        ItemMotion::draw(position.motion.clone(), target, child, !self.views.cards, self.grid_time, reduced, theme)
    }

    pub(super) fn land_grid(&mut self, item: &PathDrag, drop_y: Option<gpui::Pixels>) {
        let mut visual = item.visual.lock().expect("drag geometry lock");
        // 两种视图都由 grid_positions 绘制。从最后一帧拖动浮层接续，避免列表从源行穿过其他文字。
        if let Some(pose) = visual.as_mut().filter(|pose| pose.row != self.views.cards && !pose.settled) {
            pose.settled = true;
            let mut pose = *pose;
            drop(visual);
            // 快速松手时最后一次位移可能还未绘制，不能从旧帧跨过中间的列表行。
            if pose.row && let Some(y) = drop_y && let Some(layout) = self.grid_layout {
                let height = layout.list_value(list_row_height);
                pose.bounds.origin.y = y - px(height / 2.0);
                pose.bounds.size.height = px(height);
                pose.lift = 1.0;
            }
            let position = self.grid_positions.entry(item.path.clone()).or_default();
            position.frame = self.grid_frame;
            position.reflow_started = None;
            position.motion.borrow_mut().seed(pose, drop_y.is_some());
        }
    }

    pub(super) fn release_drag(&mut self, cx: &App) {
        if self.grid_drag.committing { return; }
        if let Some(item) = self.grid_drag.item().cloned() { self.land_grid(&item, None); }
        self.grid_drag.end(reduced_motion(cx));
        self.dragging = None;
    }

    pub(crate) fn order_finished(&mut self, cx: &mut Context<Self>) {
        self.grid_drag.end(reduced_motion(cx)); self.dragging = None; cx.notify();
    }

}
