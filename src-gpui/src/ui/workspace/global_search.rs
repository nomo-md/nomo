//! 每个工作区按需打开一个独立搜索窗口。结果只持有路径、文档身份和有界片段。
use super::*;
use crate::text_document::workspace_search::{FileMatches, Hit, MAX_HITS, MAX_QUERY_BYTES, Pattern, fingerprint};
use gpui::{Bounds, TitlebarOptions, WeakEntity, WindowBounds, WindowHandle, WindowOptions, size};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
mod render;
mod scan;

type Seed = (String, bool, bool);

fn query_placeholder(locale: ToolbarLocale, root: Option<&Path>) -> &'static str {
    locale.app_text(if root.is_some() { "globalSearch.inFolder" } else { "globalSearch.inTabs" })
}

#[derive(Clone, PartialEq)]
struct Target {
    path: Option<PathBuf>,
    document: Option<String>,
}
impl Target {
    fn belongs_to(&self, doc: &DocumentHost) -> bool {
        self.document.as_ref().is_some_and(|id| *id == doc.status().document_id)
            || self.path.as_ref().is_some_and(|p| doc.path().as_ref() == Some(p))
    }
}
struct Group {
    target: Target,
    title: String,
    title_matches: Vec<std::ops::Range<usize>>,
    found: FileMatches,
    folded: bool,
}
impl Group {
    fn match_count(&self) -> u64 {
        self.found.total + u64::from(!self.title_matches.is_empty())
    }
}

type ResultRow = (usize, Option<usize>);

fn result_rows(groups: &[Group]) -> Vec<ResultRow> {
    let mut remaining = MAX_HITS.saturating_sub(groups.iter().filter(|g| !g.title_matches.is_empty()).count());
    let mut rows = Vec::new();
    let order = groups.iter().enumerate().filter(|(_, g)| !g.title_matches.is_empty())
        .chain(groups.iter().enumerate().filter(|(_, g)| g.title_matches.is_empty()));
    for (index, group) in order {
        let count = group.found.hits.len().min(remaining);
        remaining -= count;
        if count == 0 && group.title_matches.is_empty() { continue; }
        rows.push((index, None));
        if !group.folded { rows.extend((0..count).map(|hit| (index, Some(hit)))); }
    }
    rows
}
#[derive(Clone)]
pub(super) struct Jump {
    center: bool,
    target: Target,
    hit: Hit,
    cancel: Arc<AtomicBool>,
    results: WeakEntity<SearchWindow>,
}
impl Jump {
    pub(super) fn belongs_to(&self, doc: &DocumentHost) -> bool {
        self.target.belongs_to(doc)
    }

    pub(super) fn stale(&self, cx: &mut App) {
        if self.cancel.load(Ordering::Acquire) {
            return;
        }
        let jump = self.clone();
        cx.defer(move |cx| {
            if !jump.cancel.load(Ordering::Acquire) {
                let _ = jump.results.update(cx, |view, cx| view.refresh_target(jump.target, cx));
            }
        });
    }
}

pub(super) enum SearchWindowState {
    Opening { seed: Option<Seed>, _task: Task<()> },
    Ready(WindowHandle<SearchWindow>),
}

pub(super) struct SearchWindow {
    owner: WindowHandle<Workspace>,
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    caption_focus: crate::ui::window_chrome::CaptionFocus,
    root: Option<PathBuf>,
    field: Entity<TextField>,
    case: bool,
    whole: bool,
    groups: Vec<Group>,
    preview_group: bool,
    rows: Vec<ResultRow>,
    selected: Option<ResultRow>,
    selection_manual: bool,
    file_count: usize,
    match_count: u64,
    unreadable: usize,
    scroll: UniformListScrollHandle,
    cancel: Arc<AtomicBool>,
    search_task: Option<Task<()>>,
    running: bool,
    notice: Option<&'static str>,
    locale: ToolbarLocale,
    _subscriptions: Vec<Subscription>,
}

impl Drop for SearchWindow {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Workspace {
    fn global_root(&self) -> Option<&Path> {
        self.tree
            .as_ref()
            .filter(|tree| !tree.inferred_from_file)
            .map(|tree| tree.root.as_path())
    }

    fn global_documents(&self, cx: &App) -> Vec<scan::OpenDoc> {
        self.tabs
            .iter()
            .map(|tab| {
                let host = tab.document.read(cx);
                scan::OpenDoc {
                    target: Target {
                        path: host.path(),
                        document: Some(host.status().document_id.clone()),
                    },
                    title: host.display_title(cx),
                    source: scan::Source::Live(host.port()),
                }
            })
            .chain(self.deferred_documents().map(|(_, saved)| {
                let source = match self.layout_recovery_candidate(&saved.session, cx) {
                    Ok(Some(candidate)) => scan::Source::Draft(candidate),
                    _ if !saved.dirty => scan::Source::Saved,
                    _ => scan::Source::Unavailable,
                };
                scan::OpenDoc {
                    target: Target {
                        path: saved.path.clone(),
                        document: Some(saved.session.clone()),
                    },
                    title: saved.display_title(cx),
                    source,
                }
            }))
            .collect()
    }

    pub(super) fn open_global_search(&mut self, seed: Option<Seed>, window: &mut Window, cx: &mut Context<Self>) {
        let transferring = seed.is_some();
        if !self.home_visible
            && let Some(doc) = self.document()
        {
            let pending_seed = seed.clone();
            if !self.prepare_document_transition(&doc, false, window, cx, move |workspace, window, cx| {
                workspace.open_global_search(pending_seed, window, cx);
            }) {
                return;
            }
        }
        if let Some(SearchWindowState::Opening { seed: pending, .. }) = &mut self.global_search {
            if transferring { *pending = seed; }
            return;
        }
        if let Some(SearchWindowState::Ready(handle)) = &self.global_search
            && handle
                .update(cx, |view, win, cx| {
                    view.focus(seed.clone(), win, cx);
                    win.activate_window();
                })
                .is_ok()
        {
            if transferring {
                self.dismiss_search(cx);
            }
            return;
        }
        let Some(owner) = window.window_handle().downcast::<Self>() else {
            return;
        };
        let owner_entity = cx.weak_entity();
        let options = WindowOptions {
            app_id: Some("com.nomo.desktop".into()),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(590.), px(440.)),
                cx,
            ))),
            window_min_size: Some(size(px(350.), px(225.))),
            #[cfg(target_os = "linux")]
            window_decorations: Some(gpui::WindowDecorations::Client),
            titlebar: Some(TitlebarOptions {
                title: Some(ToolbarLocale::current(cx).app_text("globalSearch.title").into()),
                appears_transparent: cfg!(any(target_os = "windows", target_os = "macos")),
                traffic_light_position: Some(gpui::point(px(14.), px(14.))),
            }),
            ..Default::default()
        };
        let opening = cx.open_window(options, move |window, cx| {
            cx.new(|cx| {
                let owner_entity = owner_entity.upgrade();
                let root = owner_entity.as_ref().and_then(|owner| owner.read(cx).global_root().map(Path::to_owned));
                let locale = ToolbarLocale::current(cx);
                let field = cx.new(|cx| {
                    let mut field = TextField::new(query_placeholder(locale, root.as_deref()), cx);
                    field.set_settings_style();
                    field
                });
                let events = cx.subscribe_in(&field, window, |s: &mut SearchWindow, _, event, w, cx| match event {
                    FieldEvent::Changed => s.restart(cx),
                    FieldEvent::Cancel => w.remove_window(),
                    FieldEvent::Submit { .. } => s.open_selected(cx),
                });
                let mut subscriptions = vec![events];
                if let Some(owner_entity) = owner_entity {
                    subscriptions.push(cx.observe_in(&owner_entity, window, |s: &mut SearchWindow, owner, _, cx| {
                        let next = owner.read(cx).global_root();
                        if next != s.root.as_deref() {
                            s.root = next.map(Path::to_owned);
                            let placeholder = query_placeholder(s.locale, next);
                            s.field.update(cx, |field, cx| field.set_placeholder(placeholder, cx));
                            s.restart(cx);
                        }
                    }));
                    subscriptions.push(cx.observe_release_in(&owner_entity, window, |_, _, w, _| w.remove_window()));
                } else {
                    window.remove_window();
                }
                let mut view = SearchWindow {
                    owner,
                    #[cfg(any(target_os = "windows", target_os = "linux"))]
                    caption_focus: crate::ui::window_chrome::CaptionFocus::new(cx, true),
                    root,
                    field,
                    case: false,
                    whole: false,
                    groups: Vec::new(),
                    preview_group: false,
                    rows: Vec::new(),
                    selected: None,
                    selection_manual: false,
                    file_count: 0,
                    match_count: 0,
                    unreadable: 0,
                    scroll: UniformListScrollHandle::new(),
                    cancel: Arc::default(),
                    search_task: None,
                    running: false,
                    notice: None,
                    locale,
                    _subscriptions: subscriptions,
                };
                view.focus(None, window, cx);
                view
            })
        });
        let task = cx.spawn(async move |this, cx| {
            let result = opening.await;
            let _ = this.update(cx, |workspace, cx| {
                let Some(SearchWindowState::Opening { seed, .. }) = workspace.global_search.take() else { return; };
                match result {
                    Ok(handle) => {
                        let transferring = seed.is_some();
                        if handle.update(cx, |view, win, cx| {
                            if transferring { view.focus(seed, win, cx); }
                        }).is_err() { return; }
                        workspace.global_search = Some(SearchWindowState::Ready(handle));
                        if transferring { workspace.dismiss_search(cx); }
                    }
                    Err(error) => {
                        workspace.failure_notice = Some(error.to_string().into());
                        cx.notify();
                    }
                }
            });
        });
        self.global_search = Some(SearchWindowState::Opening { seed, _task: task });
    }

    pub(super) fn reveal_search_hit(
        &mut self,
        doc: Entity<DocumentHost>,
        jump: Jump,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let revision = doc.read(cx).status().revision;
        let port = doc.read(cx).port();
        let hit = jump.hit.clone();
        let check = cx.background_executor().spawn(async move {
            port.manager
                .read_window(
                    &port.owner,
                    &port.document_id,
                    revision,
                    hit.context.start,
                    hit.context.end,
                )
                .is_ok_and(|window| fingerprint(&window.text) == hit.fingerprint)
        });
        let weak = doc.downgrade();
        cx.spawn(async move |this, cx| {
            let valid = check.await;
            let _ = this.update(cx, |workspace, cx| {
                if jump.cancel.load(Ordering::Acquire) || workspace.open_requests.generation != generation {
                    return;
                }
                let Some(doc) = weak.upgrade().filter(|d| Some(d) == workspace.document().as_ref()) else {
                    return;
                };
                if !valid || doc.read(cx).status().revision != revision {
                    jump.stale(cx);
                    return;
                }
                let selection = crate::nomo_mark::protocol::DocumentSelection {
                    anchor_byte: jump.hit.range.start,
                    head_byte: jump.hit.range.end,
                };
                let owner = cx.weak_entity();
                let current = move |cx: &App| {
                    !jump.cancel.load(Ordering::Acquire)
                        && owner.upgrade().is_some_and(|workspace| workspace.read(cx).open_requests.generation == generation)
                };
                doc.update(cx, |host, cx| host.navigate_workspace_hit(selection, jump.center, current, cx));
            });
        })
        .detach();
    }
}

impl SearchWindow {
    fn focus(&mut self, seed: Option<Seed>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((query, case, whole)) = seed {
            self.case = case;
            self.whole = whole;
            self.field.update(cx, |f, cx| f.set_text(&query, cx));
        }
        window.focus(&self.field.focus_handle(cx), cx);
        self.field.update(cx, |field, cx| field.select_all_text(cx));
    }

    fn documents(&self, cx: &App) -> Vec<scan::OpenDoc> {
        if self.root.is_none() {
            return self.owner.read(cx).map(|w| w.global_documents(cx)).unwrap_or_default();
        }
        // 另一个窗口可能正编辑工作区内的文件；按路径覆盖磁盘版本。
        cx.windows()
            .into_iter()
            .filter_map(|h| h.downcast::<Workspace>())
            .filter_map(|h| h.read(cx).ok())
            .flat_map(|w| w.global_documents(cx))
            .collect()
    }

    pub(super) fn refresh_gitignore_preference(&mut self, cx: &mut Context<Self>) {
        if self.root.is_some() { self.restart(cx); }
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Release);
        self.cancel = Arc::default();
        self.search_task = None;
        self.selected = None;
        self.selection_manual = false;
        self.rows.clear();
        self.groups.clear();
        self.preview_group = false;
        self.file_count = 0;
        self.match_count = 0;
        self.unreadable = 0;
        self.scroll = UniformListScrollHandle::new();
        self.notice = None;
        let length = self.field.read(cx).content.len();
        self.running = (1..=MAX_QUERY_BYTES).contains(&length);
        if length > MAX_QUERY_BYTES {
            self.notice = Some("globalSearch.invalid");
        }
        cx.notify();
        if !self.running {
            return;
        }
        let query = self.field.read(cx).content.clone();
        let (case, whole) = (self.case, self.whole);
        let cancel = self.cancel.clone();
        let identity = cancel.clone();
        let root = self.root.clone();
        let respect_gitignore = cx.global::<Settings>().bool("respectGitIgnore");
        self.search_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            let Ok(docs) = this.update(cx, |s, cx| s.documents(cx)) else {
                return;
            };
            let (send, mut recv) = tokio::sync::mpsc::channel(4);
            let worker = cx.background_executor().spawn(async move {
                let pattern = Pattern::new(&query, case, whole)?;
                scan::run(root, docs, pattern, respect_gitignore, cancel, send);
                Ok::<_, crate::text_document::TextDocumentError>(())
            });
            while let Some(batch) = recv.recv().await {
                if this
                    .update(cx, |s, cx| {
                        if !Arc::ptr_eq(&s.cancel, &identity) {
                            return;
                        }
                        let previous = if s.preview_group { s.groups.pop() } else { None };
                        if let Some(previous) = &previous {
                            if s.selected.is_some_and(|(i, _)| i == s.groups.len())
                                && batch.groups.first().is_none_or(|group| group.target != previous.target) {
                                s.selected = None;
                            }
                        }
                        s.preview_group = batch.preview;
                        s.file_count += batch.files;
                        s.match_count += batch.total;
                        s.unreadable += batch.failed;
                        for mut group in batch.groups {
                            group.folded = previous.as_ref().is_some_and(|p| p.folded && p.target == group.target);
                            s.groups.push(group);
                        }
                        s.rebuild_rows();
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            let result = worker.await;
            let _ = this.update(cx, |s, cx| {
                if !Arc::ptr_eq(&s.cancel, &identity) {
                    return;
                }
                s.running = false;
                if result.is_err() {
                    s.notice = Some("globalSearch.invalid");
                }
                cx.notify();
            });
        }));
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        let Some((i, j)) = self.selected else {
            return;
        };
        let Some(group) = self.groups.get(i) else {
            return;
        };
        let mut jump = match j {
            Some(j) => {
                let Some(hit) = group.found.hits.get(j) else { return; };
                Some(Jump {
                    center: false,
                    target: group.target.clone(),
                    hit: hit.clone(),
                    results: cx.weak_entity(),
                    cancel: self.cancel.clone(),
                })
            }
            None if !group.title_matches.is_empty() => None,
            None => return,
        };
        let target = group.target.clone();
        let cancel = self.cancel.clone();
        let owner = self.owner;
        cx.defer(move |cx| {
            if cancel.load(Ordering::Acquire) {
                return;
            }
            let _ = owner.update(cx, |workspace, win, cx| {
                if let Some(jump) = &mut jump {
                    jump.center = workspace.home_visible || workspace.document().is_none_or(|d| !target.belongs_to(d.read(cx)));
                }
                let saved = workspace
                    .deferred_documents()
                    .find(|(_, d)| target.document.as_ref() == Some(&d.session))
                    .map(|(key, _)| *key);
                if let Some(index) = workspace.tabs.iter().position(|t| target.belongs_to(t.document.read(cx))) {
                    let generation = workspace.next_open_intent();
                    workspace.search_destination = jump.map(|jump| (generation, jump));
                    workspace.activate_after_open(index, generation, AfterOpen::default(), win, cx);
                } else if let Some(key) = saved {
                    workspace.open_saved_member(key, None, jump, win, cx);
                } else if let Some(path) = target.path {
                    workspace.open_batch(
                        [OpenRequest {
                            path: Some(path),
                            search_jump: jump,
                            document_only: true,
                            ..Default::default()
                        }],
                        win,
                        cx,
                    );
                } else if let Some(jump) = jump {
                    jump.stale(cx);
                }
            });
        });
    }

    fn refresh_target(&mut self, target: Target, cx: &mut Context<Self>) {
        // 截断或扫描中时，重新计算全局预算才能保证显示数和总数一致。
        if self.running || self.match_count > MAX_HITS as u64
            || self.groups.iter().any(|g| g.target == target && !g.title_matches.is_empty()) {
            self.restart(cx);
            self.notice = Some("globalSearch.changed");
            return;
        }
        let Some(index) = self.groups.iter().position(|g| g.target == target) else {
            return;
        };
        let doc = self
            .documents(cx)
            .into_iter()
            .find(|d| d.target == target || (target.path.is_some() && target.path == d.target.path));
        let query = self.field.read(cx).content.clone();
        let (case, whole) = (self.case, self.whole);
        let cancel = self.cancel.clone();
        let identity = cancel.clone();
        let limit = MAX_HITS - (self.match_count - self.groups[index].found.total) as usize;
        let path = target.path.clone();
        self.notice = Some("globalSearch.changed");
        self.running = true;
        cx.notify();
        let check = cx.background_executor().spawn(async move {
            let pattern = Pattern::new(&query, case, whole)?;
            if let Some(doc) = doc {
                return doc.search(&pattern, limit, &cancel, &mut |_| {});
            }
            match path {
                Some(path) => pattern.file(&path, limit, &cancel, &mut |_| {}),
                None => Ok(FileMatches::default()),
            }
        });
        self.search_task = Some(cx.spawn(async move |this, cx| {
            let result = check.await;
            let _ = this.update(cx, |s, cx| {
                if !Arc::ptr_eq(&s.cancel, &identity) {
                    return;
                }
                let group = &mut s.groups[index];
                s.match_count -= group.found.total;
                if result.is_err() {
                    s.unreadable += 1;
                }
                group.found = result.unwrap_or_default();
                s.match_count += group.found.total;
                if group.found.total == 0 {
                    s.groups.remove(index);
                    s.file_count -= 1;
                }
                s.selected = None;
                s.selection_manual = false;
                s.rebuild_rows();
                s.running = false;
                cx.notify();
            });
        }));
    }

    fn rebuild_rows(&mut self) {
        self.rows = result_rows(&self.groups);
        if !self.selection_manual || self.selected.is_none_or(|row| !self.rows.contains(&row)) {
            self.selected = self.rows.iter().copied().find(|row| self.selectable(*row));
            self.selection_manual = false;
        }
    }

    fn selectable(&self, (group, hit): ResultRow) -> bool {
        hit.is_some() || !self.groups[group].title_matches.is_empty()
    }
}
