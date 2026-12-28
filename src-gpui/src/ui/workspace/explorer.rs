//! 文件树的后台扫描与刷新生命周期，所有结果均按当前根目录代次核验。

use super::*;
use crate::ui::file_tree::{self, ScanError};
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

struct TreeScan {
    path: PathBuf,
    cancel: Arc<AtomicBool>,
}

impl Drop for TreeScan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

enum FolderReveal {
    Waiting { target: PathBuf, directory: PathBuf },
    Located(PathBuf),
}

#[derive(Default)]
pub(super) struct ExplorerState {
    pub(super) drag: crate::ui::tree_drag::TreeDrag,
    pub(super) drag_rows: Option<Arc<[crate::ui::file_tree::Row]>>,
    generation: u64,
    scan: Option<TreeScan>,
    queue: VecDeque<PathBuf>,
    scan_again: HashSet<PathBuf>,
    failed: HashSet<PathBuf>,
    folder_reveal: Option<FolderReveal>,
    refresh_task: Option<Task<()>>,
    window_hidden: bool,
    visibility_subscription: Option<Subscription>,
    pub(super) hovered: Option<PathBuf>,
    pub(super) preview: super::explorer_preview::TreePreview,
    pub(super) scroll_visible: bool,
    pub(super) scroll_animation: Option<(Instant, usize, f32, f32)>,
    pub(super) scroll_animation_id: usize,
    pub(super) scroll_near: bool,
    pub(super) scroll_dragging: bool,
    pub(super) scroll_drag_anchor: f32,
    scroll_hide_task: Option<Task<()>>,
    pub(super) menu: Option<super::explorer_actions::TreeMenu>,
    pub(super) edit: Option<super::explorer_actions::TreeEdit>,
    pub(super) search_field: Option<Entity<TextField>>,
    pub(super) search_subscription: Option<Subscription>,
    pub(super) search_blur: Option<Subscription>,
    pub(super) search_query: String,
    pub(super) search_matches: Vec<usize>,
    pub(super) search_index: usize,
    pub(super) search_focused: Option<PathBuf>,
    pub(super) search_visible: bool,
    pub(super) search_keyboard_nav: bool,
    pub(super) search_revision: u64,
    pub(super) search_task: Option<Task<()>>,
    pub(super) mutating: HashSet<PathBuf>,
    pub(super) sidebar_width: Option<f32>,
    pub(super) sidebar_temporarily_visible: bool,
    pub(super) reduce_motion: bool,
    pub(super) resizing: bool,
}

impl ExplorerState {
    pub(super) fn generation(&self) -> u64 { self.generation }

    pub(super) fn has_folder_reveal(&self) -> bool { self.folder_reveal.is_some() }

    pub(super) fn located_folder(&self) -> Option<&Path> {
        match &self.folder_reveal {
            Some(FolderReveal::Located(path)) => Some(path),
            _ => None,
        }
    }

    pub(super) fn clear_folder_reveal(&mut self) {
        self.folder_reveal = None;
    }

    pub(super) fn sidebar_visible(&self, settings: &Settings) -> bool {
        !settings.focus_mode && (self.sidebar_temporarily_visible || settings.show_sidebar)
    }
}

impl Workspace {
    pub(crate) fn refresh_gitignore_preference(cx: &mut App) {
        for handle in cx.windows().into_iter().filter_map(|handle| handle.downcast::<Workspace>()) {
            let _ = handle.update(cx, |workspace, _, cx| {
                if let Some(tree) = &mut workspace.tree && !crate::webdav::is_remote(&tree.root) {
                    // 旧规则的快照可能藏在折叠目录中；保留展开记录并使全部快照失效。
                    workspace.explorer.generation = workspace.explorer.generation.wrapping_add(1);
                    if let Some(scan) = &workspace.explorer.scan { scan.cancel.store(true, Ordering::Release); }
                    workspace.explorer.queue.clear();
                    workspace.explorer.scan_again.clear();
                    workspace.explorer.failed.clear();
                    workspace.explorer.clear_folder_reveal();
                    tree.invalidate_snapshots();
                    workspace.recompute_tree_search(cx);
                    workspace.refresh_tree(cx);
                }
                workspace.home.update(cx, |home, cx| home.refresh_gitignore_preference(cx));
            });
        }
        for handle in cx.windows().into_iter().filter_map(|handle| handle.downcast::<global_search::SearchWindow>()) {
            let _ = handle.update(cx, |search, _, cx| search.refresh_gitignore_preference(cx));
        }
    }

    pub(super) fn observe_tree_visibility(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.explorer.window_hidden = !window.is_visible();
        self.explorer.visibility_subscription = Some(cx.observe_window_visibility(window, |workspace, visibility, _, cx| {
            workspace.explorer.window_hidden = !visibility.is_visible();
            if workspace.explorer.window_hidden {
                // 已启动的单个扫描可以收尾，保留行内编辑和待扫描路径供还原时继续。
                workspace.explorer.refresh_task.take();
                workspace.explorer.preview.clear();
            } else if workspace.tree_panel_visible(cx.global::<Settings>()) {
                workspace.resume_tree(cx);
            }
        }));
    }

    pub(super) fn suspend_tree(&mut self, _: &mut Context<Self>) {
        self.explorer.drag = Default::default();
        self.explorer.drag_rows = None;
        if let Some(scan) = &self.explorer.scan { scan.cancel.store(true, Ordering::Release); }
        self.explorer.queue.clear();
        self.explorer.scan_again.clear();
        self.explorer.refresh_task.take();
        self.explorer.scroll_hide_task.take();
        self.explorer.search_task.take();
        self.explorer.search_revision = self.explorer.search_revision.wrapping_add(1);
        self.explorer.scroll_dragging = false;
        self.explorer.scroll_animation = None;
        self.explorer.scroll_visible = false;
        self.explorer.hovered = None;
        self.explorer.preview.clear();
        self.explorer.menu = None;
        self.explorer.edit = None;
        self.explorer.clear_folder_reveal();
        if let Some(tree) = &mut self.tree { tree.cancel_all_loads(); }
    }

    pub(super) fn resume_tree(&mut self, cx: &mut Context<Self>) {
        if self.tree.is_some() { self.refresh_tree(cx); self.ensure_tree_refresh_task(cx); }
    }

    pub(super) fn replace_tree(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        crate::webdav::offline::request(&root);
        self.explorer.drag = Default::default();
        self.explorer.drag_rows = None;
        self.explorer.generation = self.explorer.generation.wrapping_add(1);
        // 旧扫描即使尚未从系统调用返回，也只允许它和新请求串行，避免连续切换根目录时积累后台任务。
        if let Some(scan) = &self.explorer.scan { scan.cancel.store(true, Ordering::Release); }
        self.explorer.queue.clear();
        self.explorer.scan_again.clear();
        self.explorer.failed.clear();
        self.explorer.hovered = None;
        self.explorer.preview.clear();
        self.explorer.menu = None;
        self.explorer.edit = None;
        self.explorer.clear_folder_reveal();
        self.clear_tree_search(cx);
        self.explorer.search_focused = None;
        self.explorer.scroll_dragging = false;
        self.tree_scroll.0.borrow().base_handle.set_offset(gpui::point(px(0.0), px(0.0)));
        self.explorer.refresh_task.take();
        let mut tree = FileTree::new(root.clone());
        tree.set_sort(cx.global::<Settings>().file_tree_sort);
        tree.set_order(self.library.read(cx).snapshot.order.clone());
        self.tree = Some(tree);
        self.tree_animation = None;
        self.sync_tree_selection(false, cx);
        self.queue_tree_scan(root, false, cx);
        self.ensure_tree_refresh_task(cx);
    }

    pub(super) fn sync_tree_sort(&mut self, settings: &Settings, cx: &mut Context<Self>) {
        let Some(tree) = &mut self.tree else { return; };
        if !tree.set_sort(settings.file_tree_sort) { return; }
        // 已排队的目录启动时读取新模式。已有快照的在途刷新不会显示加载标志，也要在退出后补扫。
        if let Some(scan) = &self.explorer.scan {
            scan.cancel.store(true, Ordering::Release);
            self.explorer.scan_again.insert(scan.path.clone());
        }
        self.explorer.drag.end(self.explorer.reduce_motion);
        self.explorer.drag_rows = None;
        self.explorer.preview.clear();
        self.sync_tree_selection(false, cx);
        self.recompute_tree_search(cx);
        if self.navigation.tree_visible { self.refresh_tree(cx); }
    }

    pub(super) fn reveal_tree_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.explorer.clear_folder_reveal();
        self.clear_tree_search(cx);
        Self::leave_focus_mode(cx);
        self.explorer.sidebar_temporarily_visible = !cx.global::<Settings>().show_sidebar;
        let settings = cx.global::<Settings>();
        if settings.document_navigation_layout == DocumentNavigationLayout::LeftTabs
            && settings.string("documentNavigationTab") == "outline"
        {
            Settings::set(cx, "documentNavigationTab", serde_json::json!("files"));
        }
        self.advance_folder_reveal(path, None, cx);
        self.ensure_tree_refresh_task(cx);
    }

    fn advance_folder_reveal(&mut self, target: PathBuf, scanned: Option<&Path>, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.as_mut().filter(|tree| target.starts_with(&tree.root)) else { return; };
        let ancestors: Vec<_> = target.ancestors().take_while(|path| path.starts_with(&tree.root)).collect();
        let mut directory_to_scan = None;
        for directory in ancestors.into_iter().rev() {
            // 只展开已经在父目录快照中出现的路径，沿用忽略规则和既有扫描预算。
            let expand = if directory == tree.root {
                true
            } else if let Some(entry) = tree.cached_folder(directory) {
                directory != target || entry.has_children
            } else {
                directory_to_scan = directory.parent().map(Path::to_path_buf);
                break;
            };
            if expand && let Err(error) = tree.expand_message(directory) {
                self.notice = Some(error.render(ToolbarLocale::current(cx)).into());
                self.sync_tree_selection(false, cx);
                cx.notify();
                return;
            }
        }
        self.sync_tree_selection(false, cx);
        if let Some(directory) = directory_to_scan {
            if scanned == Some(directory.as_path()) {
                let path = explorer_actions::display_tree_path(&target);
                self.notice = Some(ToolbarLocale::current(cx).app_format("tree.folderNotVisible", &[("path", &path)]).into());
            } else {
                self.explorer.folder_reveal = Some(FolderReveal::Waiting { target, directory: directory.clone() });
                if self.explorer.queue.contains(&directory) {
                    self.start_next_tree_scan(cx);
                } else if !self.explorer.scan.as_ref().is_some_and(|scan| scan.path == directory) {
                    self.queue_tree_scan(directory, true, cx);
                }
            }
        } else if let Some(tree) = &self.tree {
            let rows = tree.rows();
            let index = if target == tree.root { Some(0) }
                else { rows.iter().position(|row| row.entry.path == target).map(|index| index + 1) };
            if let Some(index) = index {
                let index = tree_list_index(index, self.tree_create_insertion(&rows));
                self.tree_scroll.scroll_to_item(index, ScrollStrategy::Top);
                self.explorer.folder_reveal = Some(FolderReveal::Located(target.clone()));
                self.queue_tree_scan(target, false, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn show_tree_scrollbar(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.set_tree_scrollbar_visible(true);
        self.explorer.scroll_hide_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |workspace, cx| {
                if !workspace.explorer.scroll_dragging && !workspace.explorer.scroll_near {
                    workspace.set_tree_scrollbar_visible(false);
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn set_tree_scrollbar_visible(&mut self, visible: bool) {
        if self.explorer.scroll_visible == visible { return; }
        if self.explorer.reduce_motion {
            self.explorer.scroll_visible = visible;
            self.explorer.scroll_animation = None;
            return;
        }
        let from = self.explorer.scroll_animation.map(|(started, _, from, to)| {
            let progress = (started.elapsed().as_secs_f32() / 0.12).min(1.0);
            from + (to - from) * ease_in_out(progress)
        }).unwrap_or(if self.explorer.scroll_visible { 1.0 } else { 0.0 });
        self.explorer.scroll_visible = visible;
        self.explorer.scroll_animation_id = self.explorer.scroll_animation_id.wrapping_add(1);
        self.explorer.scroll_animation = Some((Instant::now(), self.explorer.scroll_animation_id, from, if visible { 1.0 } else { 0.0 }));
    }

    pub(super) fn queue_tree_scan(&mut self, path: PathBuf, force: bool, cx: &mut Context<Self>) {
        if force { self.explorer.failed.remove(&path); }
        else if self.explorer.failed.contains(&path) { return; }
        let Some(tree) = &mut self.tree else { return; };
        if tree.loading(&path) {
            if force { self.explorer.scan_again.insert(path); }
            return;
        }
        if tree.begin_load(&path, force) {
            self.explorer.queue.push_back(path);
            self.start_next_tree_scan(cx);
        }
    }

    pub(super) fn refresh_tree(&mut self, cx: &mut Context<Self>) {
        if self.explorer.window_hidden { return; }
        self.explorer.failed.clear();
        let paths = self.tree.as_ref().map(FileTree::refresh_paths).unwrap_or_default();
        for path in paths {
            self.queue_tree_scan(path, true, cx);
        }
        // 主页暂停期间可能已有目录入队；没有新增请求时，恢复可见也必须启动队列。
        self.start_next_tree_scan(cx);
        cx.notify();
    }

    pub(super) fn cancel_hidden_tree_scan(&mut self) {
        if let (Some(scan), Some(tree)) = (&self.explorer.scan, &self.tree) {
            if !tree.is_visible_directory(&scan.path) { scan.cancel.store(true, Ordering::Release); }
        }
    }

    pub(super) fn apply_tree_rename(&mut self, paths: &[(PathBuf, PathBuf)], cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return; };
        if !paths.iter().any(|(old, _)| old.starts_with(&tree.root) || tree.root.starts_with(old)) { return; }
        self.explorer.generation = self.explorer.generation.wrapping_add(1);
        if let Some(scan) = &self.explorer.scan { scan.cancel.store(true, Ordering::Release); }
        self.explorer.queue.clear();
        self.explorer.scan_again.clear();
        self.explorer.failed.clear();
        self.explorer.clear_folder_reveal();
        if let Some(tree) = &mut self.tree {
            tree.cancel_all_loads();
            for (old, new) in paths { tree.rename_subtree(old, new); }
        }
        self.refresh_tree(cx);
        self.sync_tree_selection(false, cx);
        self.recompute_tree_search(cx);
    }

    fn ensure_tree_refresh_task(&mut self, cx: &mut Context<Self>) {
        if self.explorer.window_hidden || !self.tree_panel_visible(cx.global::<Settings>()) { return; }
        if self.explorer.refresh_task.is_some() { return; }
        self.explorer.refresh_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                if this.update(cx, |workspace, cx| {
                    if workspace.tree.is_some() && workspace.tree_panel_visible(cx.global::<Settings>())
                    {
                        workspace.refresh_tree(cx);
                    }
                }).is_err() { break; }
            }
        }));
    }

    fn start_next_tree_scan(&mut self, cx: &mut Context<Self>) {
        if self.explorer.window_hidden || !self.tree_panel_visible(cx.global::<Settings>()) { return; }
        if self.explorer.scan.is_some() { return; }
        let Some(tree) = &mut self.tree else {
            self.explorer.queue.clear();
            return;
        };
        let path = loop {
            let Some(path) = self.explorer.queue.pop_front() else { return; };
            if tree.is_visible_directory(&path) { break path; }
            tree.cancel_load(&path);
            self.explorer.scan_again.remove(&path);
        };
        let root = tree.root.clone();
        let sort = tree.sort();
        let previous = tree.cached_entries(&path);
        let generation = self.explorer.generation;
        let cancel = Arc::new(AtomicBool::new(false));
        self.explorer.scan = Some(TreeScan { path: path.clone(), cancel: cancel.clone() });
        let scan_path = path.clone();
        let respect_gitignore = cx.global::<Settings>().bool("respectGitIgnore");
        let task = cx.background_executor().spawn(async move {
            let mut snapshot = file_tree::scan_directory_sorted(&root, &scan_path, respect_gitignore, sort, &cancel)?;
            snapshot.compare_previous(previous);
            Ok(snapshot)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |workspace, cx| {
                if workspace.explorer.scan.as_ref().is_none_or(|scan| scan.path != path) {
                    return;
                }
                let cancelled = workspace.explorer.scan.as_ref().is_some_and(|scan| scan.cancel.load(Ordering::Acquire));
                workspace.explorer.scan = None;
                if workspace.explorer.generation != generation {
                    workspace.start_next_tree_scan(cx);
                    cx.notify();
                    return;
                }
                let before = workspace.tree.as_ref().map(FileTree::rows);
                let mut failed = false;
                if let Some(tree) = &mut workspace.tree {
                    match if cancelled { Err(ScanError::Cancelled) } else { result } {
                        Ok(snapshot) => {
                            if let Err(error) = tree.complete_load_message(&path, snapshot) {
                                failed = true;
                                workspace.notice = Some(ToolbarLocale::current(cx).app_format("tree.pathFailure", &[("path", &path.display().to_string()), ("error", &error.render(ToolbarLocale::current(cx)))]).into());
                            }
                        }
                        Err(ScanError::Cancelled) => tree.cancel_load(&path),
                        Err(ScanError::DirectoryUnavailable(error) | ScanError::Failed(error)) => {
                            failed = true;
                            tree.cancel_load(&path);
                            workspace.notice = Some(ToolbarLocale::current(cx).app_format("tree.pathFailure", &[("path", &path.display().to_string()), ("error", &error.render(ToolbarLocale::current(cx)))]).into());
                        }
                    }
                }
                if failed { workspace.explorer.failed.insert(path.clone()); workspace.explorer.drag.end(workspace.explorer.reduce_motion); }
                else { workspace.explorer.failed.remove(&path); }
                if matches!(&workspace.explorer.folder_reveal, Some(FolderReveal::Waiting { directory, .. }) if *directory == path) {
                    if let Some(FolderReveal::Waiting { target, .. }) = workspace.explorer.folder_reveal.take()
                        && !failed
                    {
                        workspace.advance_folder_reveal(target, (!cancelled).then_some(path.as_path()), cx);
                    }
                }
                let again = workspace.explorer.scan_again.remove(&path);
                let needed = workspace.tree.as_ref().map(|tree| {
                    tree.refresh_paths().into_iter().filter(|candidate| !workspace.explorer.failed.contains(candidate) && tree.needs_load(candidate)).collect::<Vec<_>>()
                }).unwrap_or_default();
                if again { workspace.queue_tree_scan(path, true, cx); }
                for path in needed { workspace.queue_tree_scan(path, false, cx); }
                if before.as_ref().zip(workspace.tree.as_ref().map(FileTree::rows).as_ref())
                    .is_some_and(|(before, after)| !Arc::ptr_eq(before, after)) {
                    workspace.sync_tree_selection(false, cx);
                    workspace.recompute_tree_search(cx);
                }
                workspace.start_next_tree_scan(cx);
                cx.notify();
            });
        }).detach();
    }
}

#[cfg(target_os = "windows")]
pub(super) fn system_reduce_motion() -> bool {
    #[link(name = "user32")]
    unsafe extern "system" { fn SystemParametersInfoW(action: u32, param: u32, value: *mut std::ffi::c_void, flags: u32) -> i32; }
    let mut animations_enabled: i32 = 1;
    unsafe { SystemParametersInfoW(0x1042, 0, (&mut animations_enabled as *mut i32).cast(), 0) != 0 && animations_enabled == 0 }
}

#[cfg(not(target_os = "windows"))]
pub(super) fn system_reduce_motion() -> bool { false }
