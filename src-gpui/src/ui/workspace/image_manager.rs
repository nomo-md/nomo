//! 每个工作区按需打开一个独立图片资源管理器窗口；关闭即取消扫描并释放列表。
use super::*;
use crate::ui::text_field::{FieldEvent, TextField};
use gpui::{Bounds, ScrollHandle, TitlebarOptions, WindowBounds, WindowHandle, WindowOptions, size};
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
    Local,
    Remote,
    Base64,
    Missing,
    Unused,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Grid,
    List,
}

pub(super) enum ImageManagerState {
    Opening { _task: Task<()> },
    Ready(WindowHandle<ImageManagerWindow>),
}

pub(super) struct ImageManagerWindow {
    owner: WindowHandle<Workspace>,
    focus: FocusHandle,
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    caption_focus: crate::ui::window_chrome::CaptionFocus,
    scope: Scope,
    has_root: bool,
    root: Option<PathBuf>,
    filter: Filter,
    view_mode: ViewMode,
    search: Entity<TextField>,
    rename_field: Option<Entity<TextField>>,
    selected_key: Option<String>,
    assets: Vec<ImageAsset>,
    loading: bool,
    truncated: bool,
    confirm_trash_single: bool,
    confirm_trash_unused: bool,
    busy_action: bool,
    notice: Option<(String, bool)>,
    scroll: ScrollHandle,
    cancel: Arc<AtomicBool>,
    scan_task: Option<Task<()>>,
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

impl Workspace {
    fn image_manager_root(&self) -> Option<PathBuf> {
        self.tree
            .as_ref()
            .filter(|tree| !tree.inferred_from_file)
            .map(|tree| tree.root.clone())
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
        if let Some(ImageManagerState::Ready(handle)) = &self.image_manager
            && handle
                .update(cx, |view, win, cx| {
                    view.refresh(cx);
                    win.activate_window();
                })
                .is_ok()
        {
            return;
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
                size(px(880.0), px(600.0)),
                cx,
            ))),
            window_min_size: Some(size(px(640.0), px(440.0))),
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
                let owner_entity = owner_entity.upgrade();
                let root = owner_entity
                    .as_ref()
                    .and_then(|owner| owner.read(cx).image_manager_root());
                let has_doc = owner_entity
                    .as_ref()
                    .is_some_and(|owner| owner.read(cx).document().is_some());
                let scope = if has_doc {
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
                        this.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
                        cx.notify();
                    }
                })];
                if let Some(owner_entity) = &owner_entity {
                    subscriptions.push(cx.observe_release_in(owner_entity, window, |_, _, w, _| w.remove_window()));
                } else {
                    window.remove_window();
                }
                let mut view = ImageManagerWindow {
                    owner,
                    focus: cx.focus_handle(),
                    #[cfg(any(target_os = "windows", target_os = "linux"))]
                    caption_focus: crate::ui::window_chrome::CaptionFocus::new(cx, true),
                    scope,
                    has_root: root.is_some(),
                    root,
                    filter: Filter::All,
                    view_mode: ViewMode::Grid,
                    search,
                    rename_field: None,
                    selected_key: None,
                    assets: Vec::new(),
                    loading: false,
                    truncated: false,
                    confirm_trash_single: false,
                    confirm_trash_unused: false,
                    busy_action: false,
                    notice: None,
                    scroll: ScrollHandle::new(),
                    cancel: Arc::new(AtomicBool::new(false)),
                    scan_task: None,
                    locale,
                    _subscriptions: subscriptions,
                };
                view.refresh(cx);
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
    fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if scope == Scope::Workspace && !self.has_root {
            return;
        }
        if self.scope != scope {
            self.scope = scope;
            self.filter = Filter::All;
            self.confirm_trash_single = false;
            self.confirm_trash_unused = false;
            self.rename_field = None;
            self.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
            self.refresh(cx);
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Release);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.scan_task = None;
        self.confirm_trash_single = false;
        self.confirm_trash_unused = false;
        self.rename_field = None;

        let owner = self.owner;
        let Ok((root, active_doc, open_docs)) = owner.read_with(cx, |workspace, cx| {
            let root = workspace.image_manager_root();
            let (active, all) = workspace.image_manager_snapshots(cx);
            (root, active, all)
        }) else {
            return;
        };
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
        self.loading = true;
        cx.notify();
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
                    if let Some(key) = &view.selected_key
                        && !view.assets.iter().any(|a| &a.key == key)
                    {
                        view.selected_key = None;
                    }
                    if view.selected_key.is_none() {
                        view.selected_key = view.assets.first().map(|a| a.key.clone());
                    }
                    // 按有界数量异步请求缩略图解码，复用全局 ImageStore 缓存预算。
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
                let kind_ok = match self.filter {
                    Filter::All => true,
                    Filter::Local => asset.kind == ImageKind::Local,
                    Filter::Remote => asset.kind == ImageKind::Remote,
                    Filter::Base64 => asset.kind == ImageKind::Base64,
                    Filter::Missing => asset.is_missing(),
                    Filter::Unused => asset.is_unused(),
                };
                if !kind_ok {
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

    fn jump_to_occurrence(&mut self, occ: ImageOccurrence, cx: &mut Context<Self>) {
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
            self.notice = Some((locale.app_text("imageManager.inserted").to_owned(), false));
            self.refresh(cx);
        } else {
            self.notice = Some((locale.app_text("imageManager.noActiveDoc").to_owned(), true));
        }
        cx.notify();
    }

    fn begin_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let old_srcs: Vec<String> = asset
            .occurrences
            .iter()
            .map(|o| o.raw_src.clone())
            .collect();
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
                        // 同步更新当前打开文档中的对应相对路径引用（单次可撤销事务）。
                        if !old_srcs.is_empty() {
                            let _ = owner.update(cx, |workspace, _, cx| {
                                for tab in &workspace.tabs {
                                    let doc_dir = tab
                                        .document
                                        .read(cx)
                                        .path()
                                        .and_then(|p| p.parent().map(Path::to_owned));
                                    let new_rel =
                                        scan::relative_markdown_path(doc_dir.as_deref(), &new_path);
                                    tab.document.update(cx, |host, cx| {
                                        host.replace_image_src_refs(&old_srcs, &new_rel, cx);
                                    });
                                }
                            });
                        }
                        view.notice = Some((locale.app_text("imageManager.renamed").to_owned(), false));
                        view.refresh(cx);
                    }
                    Err(err) => {
                        view.notice = Some((err, true));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn trash_selected(&mut self, cx: &mut Context<Self>) {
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
                        view.notice = Some((locale.app_text("imageManager.trashedOne").to_owned(), false));
                        view.refresh(cx);
                    }
                    Err(err) => view.notice = Some((err, true)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn trash_all_unused(&mut self, cx: &mut Context<Self>) {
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
                    view.notice = Some((
                        locale.app_format("imageManager.trashedMany", &[("count", &moved.to_string())]),
                        false,
                    ));
                } else {
                    view.notice = Some((
                        locale.app_format(
                            "imageManager.trashedPartial",
                            &[("moved", &moved.to_string()), ("failed", &failed.to_string())],
                        ),
                        true,
                    ));
                }
                view.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let locale = ToolbarLocale::current(cx);
        match crate::clipboard::write_text(text, cx) {
            Ok(()) => self.notice = Some((locale.app_text("imageManager.copied").to_owned(), false)),
            Err(err) => self.notice = Some((err, true)),
        }
        cx.notify();
    }
}
