//! 每个工作区按需打开一个独立图片资源管理器窗口：随编辑器自动同步，关闭即释放扫描与状态。
use super::*;
use crate::ui::text_field::{FieldEvent, TextField};
use gpui::{Bounds, Point, ScrollHandle, TitlebarOptions, WindowBounds, WindowHandle, WindowOptions, size};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

mod render;
mod scan;

use scan::{ImageAsset, ImageKind, ImageOccurrence, OpenDocSnapshot, Scope, ScanInput};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Missing,
    Unused,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Grid,
    List,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveMenu {
    /// 底栏“···”更多菜单
    More,
    /// 底栏多引用跳转列表
    Refs,
    /// 卡片/行右键菜单（记录窗口坐标）
    Context(Point<gpui::Pixels>),
}

pub(super) enum ImageManagerState {
    Opening { _task: Task<()> },
    Ready(WindowHandle<ImageManagerWindow>),
}

pub(super) struct ImageManagerWindow {
    owner: WindowHandle<Workspace>,
    owner_entity: gpui::WeakEntity<Workspace>,
    focus: FocusHandle,
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    caption_focus: crate::ui::window_chrome::CaptionFocus,
    pinned: bool,
    scope: Scope,
    has_root: bool,
    root: Option<PathBuf>,
    filter: Filter,
    view_mode: ViewMode,
    search: Entity<TextField>,
    rename_field: Option<Entity<TextField>>,
    selected_key: Option<String>,
    lightbox_open: bool,
    active_menu: Option<ActiveMenu>,
    assets: Vec<ImageAsset>,
    loading: bool,
    truncated: bool,
    confirm_trash_single: bool,
    confirm_trash_unused: bool,
    busy_action: bool,
    toast: Option<Entity<Toast>>,
    scroll: ScrollHandle,
    cancel: Arc<AtomicBool>,
    scan_task: Option<Task<()>>,
    sync_task: Option<Task<()>>,
    last_sync_sig: u64,
    locale: ToolbarLocale,
    _subscriptions: Vec<Subscription>,
}

impl Drop for ImageManagerWindow {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Focusable for ImageManagerWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn supports_pin() -> bool {
    true
}
#[cfg(not(any(windows, target_os = "macos")))]
fn supports_pin() -> bool {
    false
}

fn apply_window_pin(window: &Window, pinned: bool) -> bool {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SetWindowPos,
        };
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return false;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return false;
        };
        let hwnd = win32.hwnd.get() as HWND;
        let insert_after = if pinned { HWND_TOPMOST } else { HWND_NOTOPMOST };
        unsafe {
            SetWindowPos(
                hwnd,
                insert_after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            ) != 0
        }
    }
    #[cfg(target_os = "macos")]
    {
        use objc2::rc::Retained;
        use objc2_app_kit::{NSFloatingWindowLevel, NSNormalWindowLevel, NSView};
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return false;
        };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return false;
        };
        let view_ptr = appkit.ns_view.as_ptr().cast::<NSView>();
        let Some(ns_view) = (unsafe { Retained::retain(view_ptr) }) else {
            return false;
        };
        let Some(ns_window) = ns_view.window() else {
            return false;
        };
        ns_window.setLevel(if pinned {
            NSFloatingWindowLevel
        } else {
            NSNormalWindowLevel
        });
        true
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (window, pinned);
        false
    }
}

impl Workspace {
    fn image_manager_root(&self) -> Option<PathBuf> {
        self.tree
            .as_ref()
            .filter(|tree| !tree.inferred_from_file)
            .map(|tree| tree.root.clone())
    }

    fn image_manager_signature(&self, cx: &App) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.image_manager_root().hash(&mut hasher);
        self.active.hash(&mut hasher);
        self.tabs.len().hash(&mut hasher);
        if let Some(doc) = self.document() {
            let host = doc.read(cx);
            let status = host.status();
            status.document_id.hash(&mut hasher);
            status.revision.hash(&mut hasher);
            host.path().hash(&mut hasher);
        }
        for tab in &self.tabs {
            let host = tab.document.read(cx);
            let status = host.status();
            status.document_id.hash(&mut hasher);
            status.revision.hash(&mut hasher);
        }
        hasher.finish()
    }

    fn image_manager_snapshots(&self, cx: &App) -> (Option<OpenDocSnapshot>, Vec<OpenDocSnapshot>) {
        let active_id = self
            .document()
            .map(|doc| doc.read(cx).status().document_id.clone());
        let mut active = None;
        let mut all = Vec::new();
        for tab in &self.tabs {
            let host = tab.document.read(cx);
            let status = host.status();
            let snap = OpenDocSnapshot {
                path: host.path(),
                title: host.display_title(cx),
                doc_id: status.document_id.clone(),
                port: host.port(),
                revision: status.revision,
            };
            if active_id.as_deref() == Some(status.document_id.as_str()) {
                active = Some(OpenDocSnapshot {
                    path: snap.path.clone(),
                    title: snap.title.clone(),
                    doc_id: snap.doc_id.clone(),
                    port: snap.port.clone(),
                    revision: snap.revision,
                });
            }
            all.push(snap);
        }
        (active, all)
    }

    pub(super) fn open_image_manager(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ImageManagerState::Opening { .. }) = &self.image_manager {
            return;
        }
        if let Some(ImageManagerState::Ready(handle)) = &self.image_manager {
            // 此时主窗口已在 GPUI 栈上，必须先在当前栈帧采好快照，避免回调内重入读取主窗口。
            let root = self.image_manager_root();
            let (active, all) = self.image_manager_snapshots(cx);
            let sig = self.image_manager_signature(cx);
            if handle
                .update(cx, |view, win, cx| {
                    view.refresh_with_snapshot(root, active, all, sig, cx);
                    win.activate_window();
                })
                .is_ok()
            {
                return;
            }
        }
        let Some(owner) = window.window_handle().downcast::<Self>() else {
            return;
        };
        let owner_entity = cx.weak_entity();
        let locale = ToolbarLocale::current(cx);
        let options = WindowOptions {
            app_id: Some("com.nomo.desktop".into()),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(820.0), px(580.0)),
                cx,
            ))),
            window_min_size: Some(size(px(560.0), px(400.0))),
            #[cfg(target_os = "linux")]
            window_decorations: Some(gpui::WindowDecorations::Client),
            titlebar: Some(TitlebarOptions {
                title: Some(locale.app_text("imageManager.title").into()),
                appears_transparent: cfg!(any(target_os = "windows", target_os = "macos")),
                traffic_light_position: Some(gpui::point(px(14.0), px(14.0))),
            }),
            ..Default::default()
        };
        let opening = cx.open_window(options, move |window, cx| {
            cx.new(|cx| {
                let owner_weak = owner_entity.clone();
                let owner_entity = owner_entity.upgrade();
                let (root, active_doc, open_docs, sig) = owner_entity
                    .as_ref()
                    .map(|owner| {
                        let ws = owner.read(cx);
                        let (active, all) = ws.image_manager_snapshots(cx);
                        (
                            ws.image_manager_root(),
                            active,
                            all,
                            ws.image_manager_signature(cx),
                        )
                    })
                    .unwrap_or((None, None, Vec::new(), 0));
                let scope = if active_doc.is_some() {
                    Scope::Document
                } else if root.is_some() {
                    Scope::Workspace
                } else {
                    Scope::Document
                };
                let locale = ToolbarLocale::current(cx);
                let search = cx.new(|cx| {
                    let mut field = TextField::new(locale.app_text("imageManager.search"), cx);
                    field.set_settings_search_style();
                    field
                });
                let mut subscriptions = vec![cx.subscribe(&search, |this: &mut ImageManagerWindow, _, event, cx| {
                    if matches!(event, FieldEvent::Changed) {
                        this.active_menu = None;
                        this.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
                        cx.notify();
                    }
                })];
                if let Some(owner_entity) = &owner_entity {
                    subscriptions.push(cx.observe(owner_entity, |this: &mut ImageManagerWindow, ws, cx| {
                        let sig = ws.read(cx).image_manager_signature(cx);
                        if sig != this.last_sync_sig {
                            this.last_sync_sig = sig;
                            this.schedule_auto_refresh(cx);
                        }
                    }));
                    subscriptions.push(cx.observe_release_in(owner_entity, window, |_, _, w, _| w.remove_window()));
                } else {
                    window.remove_window();
                }
                let mut view = ImageManagerWindow {
                    owner,
                    owner_entity: owner_weak,
                    focus: cx.focus_handle(),
                    #[cfg(any(target_os = "windows", target_os = "linux"))]
                    caption_focus: crate::ui::window_chrome::CaptionFocus::new(cx, true),
                    pinned: false,
                    scope,
                    has_root: root.is_some(),
                    root: root.clone(),
                    filter: Filter::All,
                    view_mode: ViewMode::Grid,
                    search,
                    rename_field: None,
                    selected_key: None,
                    lightbox_open: false,
                    active_menu: None,
                    assets: Vec::new(),
                    loading: false,
                    truncated: false,
                    confirm_trash_single: false,
                    confirm_trash_unused: false,
                    busy_action: false,
                    toast: None,
                    scroll: ScrollHandle::new(),
                    cancel: Arc::new(AtomicBool::new(false)),
                    scan_task: None,
                    sync_task: None,
                    last_sync_sig: sig,
                    locale,
                    _subscriptions: subscriptions,
                };
                window.focus(&view.focus, cx);
                view.refresh_with_snapshot(root, active_doc, open_docs, sig, cx);
                view
            })
        });
        let task = cx.spawn(async move |this, cx| {
            let result = opening.await;
            let _ = this.update(cx, |workspace, _| {
                if !matches!(workspace.image_manager, Some(ImageManagerState::Opening { .. })) {
                    return;
                }
                match result {
                    Ok(handle) => {
                        workspace.image_manager = Some(ImageManagerState::Ready(handle));
                    }
                    Err(error) => {
                        workspace.image_manager = None;
                        eprintln!("打开图片资源管理器失败：{error}");
                    }
                }
            });
        });
        self.image_manager = Some(ImageManagerState::Opening { _task: task });
    }
}

impl ImageManagerWindow {
    pub(super) fn show_toast(&mut self, message: impl Into<SharedString>, duration: Duration, cx: &mut Context<Self>) {
        let message = message.into();
        if let Some(toast) = &self.toast {
            toast.update(cx, |toast, cx| toast.show(message, duration, cx));
        } else {
            self.toast = Some(cx.new(|cx| Toast::new(message, duration, cx)));
        }
        cx.notify();
    }

    fn toggle_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !supports_pin() {
            return;
        }
        let target = !self.pinned;
        if apply_window_pin(window, target) {
            self.pinned = target;
            cx.notify();
        }
    }

    fn schedule_auto_refresh(&mut self, cx: &mut Context<Self>) {
        if self.rename_field.is_some() || self.busy_action {
            return;
        }
        self.sync_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(280)).await;
            let _ = this.update(cx, |view, cx| {
                view.sync_task = None;
                if view.rename_field.is_none() && !view.busy_action {
                    view.refresh(cx);
                }
            });
        }));
    }

    fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if scope == Scope::Workspace && !self.has_root {
            return;
        }
        if self.scope != scope {
            self.scope = scope;
            self.filter = Filter::All;
            self.active_menu = None;
            self.confirm_trash_single = false;
            self.confirm_trash_unused = false;
            self.rename_field = None;
            self.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
            self.refresh(cx);
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(owner) = self.owner_entity.upgrade() else {
            return;
        };
        let (root, active_doc, open_docs, sig) = {
            let workspace = owner.read(cx);
            let root = workspace.image_manager_root();
            let (active, all) = workspace.image_manager_snapshots(cx);
            let sig = workspace.image_manager_signature(cx);
            (root, active, all, sig)
        };
        self.refresh_with_snapshot(root, active_doc, open_docs, sig, cx);
    }

    fn refresh_with_snapshot(
        &mut self,
        root: Option<PathBuf>,
        active_doc: Option<OpenDocSnapshot>,
        open_docs: Vec<OpenDocSnapshot>,
        sig: u64,
        cx: &mut Context<Self>,
    ) {
        self.cancel.store(true, Ordering::Release);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.scan_task = None;
        self.active_menu = None;
        self.confirm_trash_single = false;
        self.confirm_trash_unused = false;

        self.last_sync_sig = sig;
        self.has_root = root.is_some();
        self.root = root.clone();
        if self.scope == Scope::Workspace && !self.has_root {
            self.scope = Scope::Document;
        }
        let input = ScanInput {
            scope: self.scope,
            root,
            active_doc,
            open_docs,
        };
        let cancel = self.cancel.clone();
        // 首次为空时才显示扫描中，后续自动刷新静默更新避免画面闪烁。
        if self.assets.is_empty() {
            self.loading = true;
            cx.notify();
        }
        self.scan_task = Some(cx.spawn(async move |this, cx| {
            let worker_cancel = cancel.clone();
            let result = cx
                .background_executor()
                .spawn(async move { scan::run_scan(input, &worker_cancel) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if !Arc::ptr_eq(&view.cancel, &cancel) {
                    return;
                }
                view.loading = false;
                if let Some(res) = result {
                    view.assets = res.assets;
                    view.truncated = res.truncated;
                    // 若当前异常筛选已清空，自动回到“全部”。
                    if (view.filter == Filter::Missing && !view.assets.iter().any(|a| a.is_missing()))
                        || (view.filter == Filter::Unused && !view.assets.iter().any(|a| a.is_unused()))
                    {
                        view.filter = Filter::All;
                    }
                    if let Some(key) = &view.selected_key
                        && !view.assets.iter().any(|a| &a.key == key)
                    {
                        view.selected_key = None;
                        view.lightbox_open = false;
                    }
                    let to_load: Vec<PathBuf> = view
                        .assets
                        .iter()
                        .filter(|a| a.kind != ImageKind::Base64)
                        .filter_map(|a| a.resolved.clone())
                        .take(64)
                        .collect();
                    if !to_load.is_empty() {
                        crate::images::request(to_load, cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    fn filtered_assets(&self, cx: &App) -> Vec<usize> {
        let query = self.search.read(cx).content.trim().to_lowercase();
        self.assets
            .iter()
            .enumerate()
            .filter(|(_, asset)| {
                let status_ok = match self.filter {
                    Filter::All => true,
                    Filter::Missing => asset.is_missing(),
                    Filter::Unused => asset.is_unused(),
                };
                if !status_ok {
                    return false;
                }
                if query.is_empty() {
                    return true;
                }
                asset.name.to_lowercase().contains(&query)
                    || asset.display_path.to_lowercase().contains(&query)
                    || asset
                        .occurrences
                        .iter()
                        .any(|o| o.doc_title.to_lowercase().contains(&query))
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn selected_asset(&self) -> Option<&ImageAsset> {
        let key = self.selected_key.as_deref()?;
        self.assets.iter().find(|a| a.key == key)
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let filtered = self.filtered_assets(cx);
        if filtered.is_empty() {
            return;
        }
        let current_pos = self
            .selected_key
            .as_deref()
            .and_then(|key| filtered.iter().position(|&idx| self.assets[idx].key == key));
        let next_pos = match current_pos {
            Some(pos) => (pos as isize + delta).clamp(0, (filtered.len() - 1) as isize) as usize,
            None => 0,
        };
        self.selected_key = Some(self.assets[filtered[next_pos]].key.clone());
        self.active_menu = None;
        self.confirm_trash_single = false;
        self.rename_field = None;
        cx.notify();
    }

    fn activate_selected(&mut self, cx: &mut Context<Self>) {
        let Some(asset) = self.selected_asset().cloned() else {
            return;
        };
        if let Some(occ) = asset.occurrences.first().cloned() {
            self.jump_to_occurrence(occ, cx);
        } else if asset.kind != ImageKind::Base64 && !asset.is_missing() {
            self.insert_selected(cx);
        }
    }

    fn jump_to_occurrence(&mut self, occ: ImageOccurrence, cx: &mut Context<Self>) {
        self.active_menu = None;
        self.lightbox_open = false;
        let owner = self.owner;
        let byte = occ.byte;
        let doc_id = occ.doc_id.clone();
        let doc_path = occ.doc_path.clone();
        cx.defer(move |cx| {
            let _ = owner.update(cx, |workspace, win, cx| {
                win.activate_window();
                if let Some(index) = workspace.tabs.iter().position(|tab| {
                    let host = tab.document.read(cx);
                    doc_id.as_deref() == Some(host.status().document_id.as_str())
                        || (doc_path.is_some() && host.path() == doc_path)
                }) {
                    let generation = workspace.next_open_intent();
                    let doc = workspace.tabs[index].document.clone();
                    workspace.activate_after_open(index, generation, AfterOpen::default(), win, cx);
                    doc.update(cx, |host, cx| {
                        host.reveal_byte(byte, cx);
                    });
                } else if let Some(path) = doc_path {
                    workspace.open_batch(
                        [OpenRequest {
                            path: Some(path),
                            document_only: true,
                            ..Default::default()
                        }],
                        win,
                        cx,
                    );
                }
            });
        });
    }

    fn insert_selected(&mut self, cx: &mut Context<Self>) {
        self.active_menu = None;
        let Some(asset) = self.selected_asset().cloned() else {
            return;
        };
        if asset.kind == ImageKind::Base64 {
            return;
        }
        let owner = self.owner;
        let locale = ToolbarLocale::current(cx);
        let alt = Path::new(&asset.name)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| asset.name.clone());
        let ok = owner
            .update(cx, |workspace, win, cx| {
                let Some(doc) = workspace.document() else {
                    return false;
                };
                let doc_dir = doc.read(cx).path().and_then(|p| p.parent().map(Path::to_owned));
                let target = if let Some(local) = &asset.local_path {
                    scan::relative_markdown_path(doc_dir.as_deref(), local)
                } else {
                    asset.display_path.clone()
                };
                let markdown = format!("![{alt}]({target})");
                let inserted = doc.update(cx, |host, cx| host.insert_markdown_text(markdown, cx));
                if inserted {
                    win.activate_window();
                }
                inserted
            })
            .unwrap_or(false);
        if ok {
            self.show_toast(locale.app_text("imageManager.inserted"), Duration::from_millis(1800), cx);
            self.refresh(cx);
        } else {
            self.show_toast(locale.app_text("imageManager.noActiveDoc"), Duration::from_millis(2800), cx);
        }
    }

    fn begin_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_menu = None;
        self.lightbox_open = false;
        let Some(asset) = self.selected_asset() else {
            return;
        };
        if asset.kind != ImageKind::Local || !asset.exists {
            return;
        }
        let current_name = asset.name.clone();
        let field = cx.new(|cx| {
            let mut f = TextField::new("", cx);
            f.set_settings_style();
            f.content = current_name;
            f.select_file_stem(cx);
            f
        });
        let sub = cx.subscribe(&field, |this: &mut ImageManagerWindow, _, event, cx| match event {
            FieldEvent::Submit { .. } => this.commit_rename(cx),
            FieldEvent::Cancel => {
                this.rename_field = None;
                cx.notify();
            }
            _ => {}
        });
        window.focus(&field.focus_handle(cx), cx);
        self._subscriptions.push(sub);
        self.rename_field = Some(field);
        self.confirm_trash_single = false;
        cx.notify();
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(field) = self.rename_field.clone() else {
            return;
        };
        let new_name = field.read(cx).content.trim().to_owned();
        let Some(asset) = self.selected_asset().cloned() else {
            self.rename_field = None;
            return;
        };
        let Some(old_path) = asset.local_path.clone() else {
            self.rename_field = None;
            return;
        };
        let old_srcs: Vec<String> = asset.occurrences.iter().map(|o| o.raw_src.clone()).collect();
        self.busy_action = true;
        self.rename_field = None;
        cx.notify();
        let owner = self.owner;
        let locale = ToolbarLocale::current(cx);
        cx.spawn(async move |this, cx| {
            let renamed = cx
                .background_executor()
                .spawn(async move { scan::rename_local_file(&old_path, &new_name) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.busy_action = false;
                match renamed {
                    Ok(new_path) => {
                        if !old_srcs.is_empty() {
                            let _ = owner.update(cx, |workspace, _, cx| {
                                for tab in &workspace.tabs {
                                    let doc_dir = tab
                                        .document
                                        .read(cx)
                                        .path()
                                        .and_then(|p| p.parent().map(Path::to_owned));
                                    let new_rel = scan::relative_markdown_path(doc_dir.as_deref(), &new_path);
                                    tab.document.update(cx, |host, cx| {
                                        host.replace_image_src_refs(&old_srcs, &new_rel, cx);
                                    });
                                }
                            });
                        }
                        view.show_toast(locale.app_text("imageManager.renamed"), Duration::from_millis(2000), cx);
                        view.refresh(cx);
                    }
                    Err(err) => {
                        view.show_toast(err, Duration::from_millis(3200), cx);
                    }
                }
            });
        })
        .detach();
    }

    fn trash_selected(&mut self, cx: &mut Context<Self>) {
        self.active_menu = None;
        self.lightbox_open = false;
        let Some(asset) = self.selected_asset().cloned() else {
            return;
        };
        let Some(path) = asset.is_unused().then(|| asset.local_path).flatten() else {
            return;
        };
        self.confirm_trash_single = false;
        self.busy_action = true;
        cx.notify();
        let locale = ToolbarLocale::current(cx);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { scan::move_to_trash(&path) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.busy_action = false;
                match res {
                    Ok(()) => {
                        view.show_toast(locale.app_text("imageManager.trashedOne"), Duration::from_millis(1800), cx);
                        view.refresh(cx);
                    }
                    Err(err) => view.show_toast(err, Duration::from_millis(3200), cx),
                }
            });
        })
        .detach();
    }

    fn trash_all_unused(&mut self, cx: &mut Context<Self>) {
        self.active_menu = None;
        let paths: Vec<PathBuf> = self
            .assets
            .iter()
            .filter(|a| a.is_unused())
            .filter_map(|a| a.local_path.clone())
            .collect();
        self.confirm_trash_unused = false;
        if paths.is_empty() {
            return;
        }
        self.busy_action = true;
        cx.notify();
        let locale = ToolbarLocale::current(cx);
        cx.spawn(async move |this, cx| {
            let (moved, failed) = cx
                .background_executor()
                .spawn(async move {
                    let mut moved = 0usize;
                    let mut failed = 0usize;
                    for path in paths {
                        if scan::move_to_trash(&path).is_ok() {
                            moved += 1;
                        } else {
                            failed += 1;
                        }
                    }
                    (moved, failed)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.busy_action = false;
                if failed == 0 {
                    view.show_toast(
                        locale.app_format("imageManager.trashedMany", &[("count", &moved.to_string())]),
                        Duration::from_millis(2200),
                        cx,
                    );
                } else {
                    view.show_toast(
                        locale.app_format(
                            "imageManager.trashedPartial",
                            &[("moved", &moved.to_string()), ("failed", &failed.to_string())],
                        ),
                        Duration::from_millis(3200),
                        cx,
                    );
                }
                view.refresh(cx);
            });
        })
        .detach();
    }

    fn copy_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.active_menu = None;
        let locale = ToolbarLocale::current(cx);
        match crate::clipboard::write_text(text, cx) {
            Ok(()) => self.show_toast(locale.app_text("imageManager.copied"), Duration::from_millis(1600), cx),
            Err(err) => self.show_toast(err, Duration::from_millis(3200), cx),
        }
    }
}
