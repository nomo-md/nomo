//! 同一份原子布局清单可同时发布移交的两个窗口。正文和撤销历史始终由原会话管理。
use super::*;
use crate::nomo_mark::document_host::DraftTitle;
use crate::ui::toolbar_i18n::{ToolbarLocale, UiMessage};
use crate::nomo_mark::protocol::DocumentSelection;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
#[path = "comparison_legacy.rs"]
mod legacy;
#[path = "folder_workspace.rs"]
mod folder;

const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_DOCUMENTS: usize = 512;
const CLOSED_WINDOWS: usize = 16;

// 选区和标题的修订可不同。异常退出后补取标题时，不能改变旧选区的恢复依据。
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct CachedDraftTitle {
    revision: u64,
    title: Option<DraftTitle>,
    // 旧版本也会把尚未换段的草稿缓存为空。只复用按新规则确认过的空结果。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    no_visible_text: bool,
}
impl CachedDraftTitle {
    fn new(revision: u64, title: Option<DraftTitle>) -> Self {
        Self { revision, no_visible_text: title.is_none(), title }
    }
    fn valid_for(&self, revision: u64) -> bool {
        self.revision == revision && (self.title.is_some() || self.no_visible_text)
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(in crate::ui::workspace) struct SavedDocument {
    pub(in crate::ui::workspace) path: Option<PathBuf>,
    pub(in crate::ui::workspace) session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kept_in: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    draft_title: Option<CachedDraftTitle>,
    pub(in crate::ui::workspace) mode: EditorMode,
    pub(in crate::ui::workspace) dirty: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    placeholder: bool,
    #[serde(default)]
    pub(in crate::ui::workspace) revision: u64,
    pub(in crate::ui::workspace) byte: u64,
    pub(in crate::ui::workspace) fraction: f32,
    pub(in crate::ui::workspace) selection: DocumentSelection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::ui::workspace) legacy_line: Option<u64>,
}
impl SavedDocument {
    pub(in crate::ui::workspace) fn is_placeholder(&self) -> bool {
        self.placeholder && self.path.is_none() && !self.dirty && self.revision == 0 && self.kept_in.is_none()
    }

    pub(in crate::ui::workspace) fn tab_title(&self, cx: &App) -> String {
        if self.path.is_none() && let Some(title) = self.draft_title.as_ref().and_then(|cached| cached.title.as_ref()) {
            return title.text.clone();
        }
        self.display_title(cx)
    }

    pub(in crate::ui::workspace) fn display_title(&self, cx: &App) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| ToolbarLocale::current(cx).app_text("document.untitled").into())
    }
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct SavedLayout {
    id: u64,
    pub(super) items: Vec<TabItem>,
    pub(super) documents: BTreeMap<u64, SavedDocument>,
    // 离开目录时仅记住草稿原先的标签键，供下次还原顺序、组合关系和焦点。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    draft_slots: BTreeMap<String, u64>,
    pub(super) active: Option<u64>,
    pub(super) folder: Option<PathBuf>,
    #[serde(default)]
    pub(super) inferred_folder: bool,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct LayoutBook {
    windows: Vec<SavedLayout>,
    // 缺失表示旧版。只记录上一次一起退出的窗口，首项为当时的活动窗口。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resume: Option<Vec<(u64, Option<WindowPlacement>)>>,
    #[serde(default)]
    legacy_imported: bool,
}
impl LayoutBook {
    fn encode(&mut self) -> Result<Vec<u8>, UiMessage> {
        let bytes = serde_json::to_vec(&*self).map_err(UiMessage::raw)?;
        if bytes.len() <= MAX_BYTES { return Ok(bytes); }
        // 标题可再生成，不能挤掉旧窗口或阻止退出时保留草稿。
        for window in &mut self.windows {
            for document in window.documents.values_mut() {
                document.draft_title = None;
            }
        }
        serde_json::to_vec(self).map_err(UiMessage::raw)
    }
}

struct Store {
    book: LayoutBook,
    path: PathBuf,
    claims: HashMap<u64, gpui::WeakEntity<Workspace>>,
    error: Option<UiMessage>,
    importing: bool,
}
impl gpui::Global for Store {}

struct DraftTitleLoad {
    _task: Task<()>,
    cancel: Arc<AtomicBool>,
}

impl Drop for DraftTitleLoad {
    fn drop(&mut self) { self.cancel.store(true, Ordering::Release); }
}

pub(super) struct LayoutState {
    draft_titles: Option<DraftTitleLoad>,
    id: u64,
    pub(super) tracked: bool,
    flush: Option<Task<()>>,
    pub(super) pending: BTreeMap<u64, SavedDocument>,
    target: Option<(u64, u64, bool)>,
    after_load: Option<Box<dyn FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>)>>,
    after_open: AfterOpen,
    pub(super) loading: Option<u64>,
    folder_open: Option<folder::FolderOpen>,
    startup_folder_source: Option<u64>,
}
impl Default for LayoutState {
    fn default() -> Self {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        Self {
            id,
            // 普通标签与组合标签使用同一份恢复记录。
            tracked: true,
            flush: None,
            draft_titles: None,
            pending: Default::default(),
            target: None,
            after_load: None,
            after_open: AfterOpen::default(),
            loading: None,
            folder_open: None,
            startup_folder_source: None,
        }
    }
}
impl Store {
    fn merge_legacy(&mut self, mut layouts: Vec<SavedLayout>, retry: bool) -> Result<bool, UiMessage> {
        // 原生布局和已导入的窗口优先。重试单个窗口时不会重复插入其他窗口。
        layouts.retain(|layout| !self.book.windows.iter().any(|saved| saved.id == layout.id));
        let capacity = CLOSED_WINDOWS.saturating_sub(self.book.windows.len());
        let excess = layouts.len().saturating_sub(capacity);
        layouts.drain(..excess);
        let mut imported = layouts.len();
        if retry && imported == 0 { return Ok(excess != 0); }
        layouts.extend(self.book.windows.iter().cloned());
        let mut next = LayoutBook { windows: layouts, legacy_imported: !retry, resume: self.book.resume.clone() };
        let mut limited = excess != 0;
        while imported > 0 && next.encode()?.len() > MAX_BYTES {
            next.windows.remove(0);
            imported -= 1;
            limited = true;
        }
        self.persist(next)?;
        Ok(limited)
    }

    fn unclaimed(&self, id: u64) -> bool {
        !self.claims.get(&id).is_some_and(|owner| owner.upgrade().is_some())
    }

    // 打开目录优先使用该目录的最新显式布局。仅在从未显式打开时才用文件推导的记录。
    // 先选记录再检查空布局和占用，避免回退到更旧的标签。
    fn folder_layouts(&self) -> impl Iterator<Item = &SavedLayout> {
        let newest = self.book.windows.iter().rev();
        newest.clone().filter(|s| !s.inferred_folder).chain(newest.filter(|s| s.inferred_folder))
    }

    // 快速入口只读内存中的标签清单。
    fn quick_folder_tabs(&self) -> HashMap<PathBuf, usize> {
        let mut counts = HashMap::new();
        if self.importing || self.error.is_some() { return counts; }
        for saved in self.folder_layouts() {
            let Some(root) = &saved.folder else { continue; };
            let path = home::library::record_path(root).into_owned();
            counts.entry(path).or_insert_with(|| {
                if !self.unclaimed(saved.id) { return 0; }
                // 移走的草稿只留位置。自动补的空白页也不计入提示。
                let documents = saved.documents.values().filter(|doc| !doc.is_placeholder()).count();
                if !cfg!(windows) || documents < 2 { return documents; }
                // 与 normalize 一致，旧记录中不能再组合的两个文档会分别打开。
                let pairs = saved.items.iter().filter(|item| {
                    let TabItem::Pair(pair) = item else { return false; };
                    [pair.left, pair.right].iter().all(|key| saved.documents.get(key).is_some_and(|doc| {
                        !doc.is_placeholder() && doc.path.as_deref().is_none_or(super::markdown_path)
                    }))
                }).count();
                documents.saturating_sub(pairs)
            });
        }
        counts.retain(|_, count| *count > 1);
        counts
    }

    fn available(&self) -> Option<&SavedLayout> {
        self.book.windows.iter().rev().find(|s| {
            (!s.items.is_empty() || s.folder.is_some()) && self.unclaimed(s.id)
        })
    }
    fn resume_windows(&self) -> Vec<(&SavedLayout, Option<WindowPlacement>)> {
        let Some(group) = &self.book.resume else {
            return self.available().map(|s| (s, None)).into_iter().collect();
        };
        let mut seen = HashSet::new();
        group.iter().take(CLOSED_WINDOWS).filter_map(|&(id, placement)| {
            if !seen.insert(id) || !self.unclaimed(id) { return None; }
            self.book.windows.iter().find(|s| s.id == id).map(|s| (s, placement))
        }).collect()
    }
    // #166 旧版先保留草稿，再通过文件关联单独打开一个干净文件。
    // 只补回紧邻的上一次记录，不把无关的历史窗口拼进当前窗口。
    fn legacy_draft_source(&self, target: &SavedLayout) -> Option<u64> {
        if self.book.resume.is_some() || self.book.windows.last()?.id != target.id
            || target.documents.len() != 1
            || !target.documents.values().all(|doc| !doc.dirty && doc.path.is_some())
        { return None; }
        self.book.windows.iter().rev().nth(1).map(|s| s.id)
    }
    // 只移动已核实、未被其他窗口使用的未命名草稿。布局 ID 和标签键来自不同进程，
    // 不能直接拼接键，也不能在两个目录留下同一会话的引用。
    fn with_untitled_drafts(&self, source_id: u64, target: &mut SavedLayout, eligible: &HashSet<&str>) -> Option<LayoutBook> {
        if eligible.is_empty() || source_id == target.id || !self.unclaimed(source_id) { return None; }
        let index = self.book.windows.iter().position(|s| s.id == source_id)?;
        let source = &self.book.windows[index];
        let mut next = None;
        let mut sessions: HashSet<_> = target.documents.values().map(|doc| doc.session.clone()).collect();
        let reserved: HashSet<_> = target.items.iter().flat_map(|item| item.keys()).collect();
        let mut key = 0;
        for old in source.items.iter().flat_map(|item| item.keys()) {
            let Some(doc) = source.documents.get(&old) else { continue; };
            if doc.path.is_some() || !eligible.contains(doc.session.as_str()) { continue; }
            if !sessions.contains(&doc.session) {
                if target.documents.len() >= MAX_DOCUMENTS { continue; }
                let slot = target.draft_slots.remove(&doc.session)
                    .filter(|k| !target.documents.contains_key(k))
                    .unwrap_or_else(|| {
                        while target.documents.contains_key(&key) || reserved.contains(&key) { key += 1; }
                        target.items.push(TabItem::Single(key));
                        key
                    });
                target.documents.insert(slot, doc.clone());
                sessions.insert(doc.session.clone());
            }
            let book = next.get_or_insert_with(|| self.book.clone());
            let layout = &mut book.windows[index];
            layout.documents.remove(&old);
            layout.draft_slots.insert(doc.session.clone(), old);
        }
        let mut next = next?;
        next.resume = Some(vec![(target.id, None)]);
        target.normalize();
        next.windows.retain(|s| s.id != target.id && (!s.documents.is_empty() || s.folder.is_some()));
        next.windows.push(target.clone());
        Some(next)
    }
    fn update(&mut self, updates: Vec<SavedLayout>) -> Result<(), UiMessage> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let mut next = self.book.clone();
        for layout in updates {
            if layout.documents.len() > MAX_DOCUMENTS {
                return Err(UiMessage::new("layout.documentLimit").arg("count", MAX_DOCUMENTS));
            }
            next.windows.retain(|s| s.id != layout.id);
            // 空目录记录也是有效状态，避免下次打开时回退到更旧的非空标签列表。
            if !layout.items.is_empty() || layout.folder.is_some() {
                next.resume = Some(vec![(layout.id, None)]);
                next.windows.push(layout);
            } else if let Some(group) = &mut next.resume {
                group.retain(|(id, _)| *id != layout.id);
            }
        }
        self.commit_book(next)
    }
    fn commit_book(&mut self, mut next: LayoutBook) -> Result<(), UiMessage> {
        self.claims.retain(|_, owner| owner.upgrade().is_some());
        while next
            .windows
            .iter()
            .filter(|s| !self.claims.contains_key(&s.id))
            .count()
            > CLOSED_WINDOWS
        {
            let pos = next
                .windows
                .iter()
                .position(|s| !self.claims.contains_key(&s.id))
                .unwrap();
            next.windows.remove(pos);
        }
        if next.windows == self.book.windows && next.resume == self.book.resume {
            return Ok(());
        }
        self.persist(next)
    }
    fn persist(&mut self, mut next: LayoutBook) -> Result<(), UiMessage> {
        let bytes = next.encode()?;
        if bytes.len() > MAX_BYTES {
            return Err(UiMessage::new("layout.budget").arg("size", "2 MiB"));
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        crate::file_system::write_file_atomically(&self.path, &bytes)?;
        self.book = next;
        Ok(())
    }
}

impl Workspace {
    pub(crate) fn remember_quit_windows(mut windows: Vec<(u64, Option<WindowPlacement>)>, cx: &mut App) {
        if windows.len() < 2 || !cx.has_global::<Store>() { return; }
        let store = cx.global_mut::<Store>();
        if store.error.is_some() { return; }
        windows.retain(|(id, _)| store.book.windows.iter().any(|layout| layout.id == *id));
        if windows.is_empty() { return; }
        windows.truncate(CLOSED_WINDOWS);
        let mut next = store.book.clone();
        next.resume = Some(windows);
        if let Err(error) = store.commit_book(next) {
            crate::app_logger::warn("Workspace", &error.render(ToolbarLocale::current(cx)));
        }
    }

    pub(in crate::ui::workspace) fn init_layout_store(&mut self, cx: &mut Context<Self>) {
        if cx.try_global::<Store>().is_some() {
            return;
        }
        let Some(path) = crate::settings::config_path()
            .and_then(|p| p.parent().map(|dir| dir.join("gpui-tab-layouts-v1.json")))
        else {
            return;
        };
        let data = (|| -> Result<LayoutBook, UiMessage> {
            use std::io::Read;
            let file = match std::fs::File::open(&path) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
                Err(e) => return Err(UiMessage::raw(e)),
            };
            let mut bytes = Vec::new();
            file.take((MAX_BYTES + 1) as u64)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            if bytes.len() > MAX_BYTES {
                return Err(UiMessage::new("layout.tooLarge"));
            }
            serde_json::from_slice(&bytes).map_err(UiMessage::raw)
        })();
        let error = data
            .as_ref()
            .err()
            .map(|e| e.clone().context("layout.readFailed"));
        if let Some(error) = &error {
            self.failure_notice = Some(error.render(ToolbarLocale::current(cx)).into());
        }
        let book = data.unwrap_or_default();
        let importing = error.is_none() && !book.legacy_imported;
        cx.set_global(Store {
            book,
            claims: Default::default(),
            path: path.clone(),
            error,
            importing,
        });
        if importing {
            let root = path.parent().unwrap().to_path_buf();
            let task = cx.background_executor().spawn(async move { legacy::load(&root) });
            cx.spawn(async move |_, cx| {
                let result = task.await;
                let _ = cx.update(|cx| {
                    let store = cx.global_mut::<Store>();
                    store.importing = false;
                    let root = path.parent().unwrap();
                    let result = result.map_err(UiMessage::raw).and_then(|(layouts, warning)| {
                        let limited = store.merge_legacy(layouts, warning.is_some())?;
                        if limited { crate::legacy_records::log_workspace(root, "旧布局超过容量，仅导入容量内的记录"); }
                        if let Some(warning) = warning { crate::legacy_records::log_workspace(root, &warning); }
                        Ok(())
                    });
                    if let Err(error) = result {
                        crate::legacy_records::log_workspace(root, &error.render(ToolbarLocale::current(cx)));
                    }
                    for handle in cx.windows().into_iter().filter_map(|handle|handle.downcast::<Workspace>()) {
                        let _ = handle.update(cx, |workspace, window, cx| {
                            workspace.continue_folder_open(window, cx);
                            workspace.drain_open_requests(window, cx);
                            cx.notify();
                        });
                    }
                });
            }).detach();
        }
    }
    pub(super) fn save_member(&self, tab: &Tab, cx: &App) -> SavedDocument {
        let doc = tab.document.read(cx);
        let selection = doc.selection(cx);
        let (byte, fraction) = doc
            .workspace_reading_position(cx)
            .unwrap_or((selection.head_byte, 0.30));
        SavedDocument {
            path: doc.path(),
            session: doc.status().document_id.clone(),
            kept_in: None,
            draft_title: doc.saved_draft_title().map(|title| CachedDraftTitle::new(doc.status().revision, Some(title))),
            mode: self.mini.saved_mode(tab.key, tab.mode),
            dirty: doc.is_dirty(cx),
            placeholder: tab.defer_tab && open_requests::pristine_blank(doc.status()),
            revision: doc.status().revision,
            byte,
            fraction,
            selection,
            legacy_line: None,
        }
    }
    pub(in crate::ui::workspace) fn deferred_documents(&self) -> impl Iterator<Item = (&u64, &SavedDocument)> {
        self.comparison.layout.pending.iter()
    }

    pub(crate) fn layout_id(&self) -> u64 { self.comparison.layout.id }

    pub(in crate::ui::workspace) fn quick_folder_tabs(cx: &App) -> HashMap<PathBuf, usize> {
        cx.try_global::<Store>().map(Store::quick_folder_tabs).unwrap_or_default()
    }

    pub(super) fn layout_snapshot(&self, cx: &App) -> SavedLayout {
        let mut documents = self.comparison.layout.pending.clone();
        for tab in &self.tabs {
            documents.insert(tab.key, self.save_member(tab, cx));
        }
        SavedLayout {
            id: self.comparison.layout.id,
            items: self.comparison.items.clone(),
            documents,
            draft_slots: BTreeMap::new(),
            active: self.tabs.get(self.active).map(|tab| tab.key),
            folder: self.tree.as_ref().map(|tree| tree.root.clone()),
            inferred_folder: self.tree.as_ref().is_some_and(|tree| tree.inferred_from_file),
        }
    }
    pub(super) fn publish_layouts(updates: Vec<SavedLayout>, cx: &mut App) -> Result<(), String> {
        let locale = ToolbarLocale::current(cx);
        cx.try_global::<Store>().ok_or_else(|| locale.app_text("layout.directory").to_owned())?;
        cx.global_mut::<Store>().update(updates).map_err(|message| message.render(locale))
    }
    pub(in crate::ui::workspace) fn kept_draft_locations(cx: &App) -> BTreeMap<String, Vec<String>> {
        let mut locations = BTreeMap::new();
        if let Some(store) = cx.try_global::<Store>() {
            for doc in store.book.windows.iter().flat_map(|layout| layout.documents.values()) {
                if let Some(process) = &doc.kept_in {
                    locations.entry(process.clone()).or_insert_with(Vec::new).push(doc.session.clone());
                }
            }
        }
        locations
    }
    pub(super) fn layout_for_close(&self, decisions: &[(u64, u64, CloseDisposition)], process: &str, cx: &App) -> SavedLayout {
        let mut layout = self.layout_snapshot(cx);
        for &(key, _, decision) in decisions {
            if let Some(member) = layout.documents.get_mut(&key) {
                if decision == CloseDisposition::Discard && member.path.is_none() {
                    layout.documents.remove(&key);
                } else {
                    member.dirty = decision == CloseDisposition::KeepDraft;
                    member.kept_in = member.dirty.then(|| process.to_owned());
                }
            }
        }
        layout.normalize();
        layout
    }
    pub(super) fn claim_layout(&self, cx: &mut Context<Self>) {
        if cx.try_global::<Store>().is_some() {
            let weak = cx.entity().downgrade();
            cx.global_mut::<Store>()
                .claims
                .insert(self.comparison.layout.id, weak);
        }
    }
    pub(in crate::ui::workspace) fn record_layout(&mut self, cx: &mut Context<Self>) {
        if !self.comparison.layout.tracked
            || self.closing_window
            || self.folder_open_pending()
            || self.comparison.layout.flush.is_some()
        {
            return;
        }
        // 同一轮焦点/布局通知只安排一次短任务，正文输入和滚动不触碰磁盘。
        self.comparison.layout.flush = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(160))
                .await;
            let _ = this.update(cx, |workspace, cx| workspace.flush_layout(cx));
        }));
    }
    pub(in crate::ui::workspace) fn flush_layout(&mut self, cx: &mut Context<Self>) {
        self.comparison.layout.flush.take();
        if !self.comparison.layout.tracked
            || self.closing_window
            || self.folder_open_pending()
            || self.comparison.layout.loading.is_some()
        {
            return;
        }
        self.claim_layout(cx);
        if let Err(error) = Self::publish_layouts(vec![self.layout_snapshot(cx)], cx) {
            self.failure_notice = Some(error.into());
            cx.notify();
        }
    }
    pub(in crate::ui::workspace) fn note_closed_layout(
        &mut self,
        key: u64,
        doc: &Entity<DocumentHost>,
        discard: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.closing_window || !self.comparison.layout.tracked {
            return;
        }
        let Some(store) = cx.try_global::<Store>() else {
            return;
        };
        let Some(mut saved) = store
            .book
            .windows
            .iter()
            .find(|s| s.id == self.comparison.layout.id)
            .cloned()
        else {
            return;
        };
        if let Some(member) = saved.documents.get_mut(&key) {
            member.path = doc.read(cx).path();
            member.dirty = false;
            if discard && member.path.is_none() {
                saved.documents.remove(&key);
                saved.normalize();
            }
        }
        if let Err(error) = Self::publish_layouts(vec![saved], cx) {
            self.failure_notice = Some(ToolbarLocale::current(cx).app_format("layout.saveFailed", &[("error", &error)]).into());
            cx.notify();
        }
    }
    pub(in crate::ui::workspace) fn has_startup_layout(&self, cx: &App) -> bool {
        cx.try_global::<Store>().is_some_and(|store| store.importing || !store.resume_windows().is_empty())
    }

    pub(in crate::ui::workspace) fn startup_layout_loading(&self, cx: &App) -> bool {
        self.recovery_catalog_loading(cx) || cx.try_global::<Store>().is_some_and(|store| store.importing)
    }

    pub(in crate::ui::workspace) fn restore_startup_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_requests.pending.front().and_then(|req| req.path.as_ref()).is_some_and(|p| p.is_dir()) {
            self.comparison.layout.startup_folder_source = cx.try_global::<Store>()
                .and_then(|store| store.resume_windows().first().map(|(s, _)| s.id));
        } else {
            self.restore_last_layout(window, cx);
        }
    }

    pub(in crate::ui::workspace) fn restore_last_layout(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_requests.awaiting_window || !self.tabs.is_empty() || !self.opening.is_empty() || self.tab_interaction_busy(window) {
            return;
        }
        if cx.try_global::<Store>().is_some_and(|store|store.importing) {
            self.notice=Some(ToolbarLocale::current(cx).app_text("layout.loading").into());cx.notify();return;
        }
        if let Err(error) = self.layout_recovery_candidate("", cx) {
            self.failure_notice = Some(error.into());
            cx.notify();
            return;
        }
        let Some(store) = cx.try_global::<Store>() else { return; };
        let mut group = store.resume_windows().into_iter();
        let Some((primary, _)) = group.next().or_else(|| store.available().map(|s| (s, None))) else { return; };
        let others: Vec<_> = group.map(|(s, placement)| (s.clone(), placement)).collect();
        let mut saved = primary.clone();
        if let Some(id) = store.legacy_draft_source(primary) {
            saved = self.include_untitled_drafts(id, saved, cx);
        }
        self.open_requests.awaiting_window = !others.is_empty();
        self.apply_saved_layout(saved, window, cx);
        if others.is_empty() { return; }
        // 依保存顺序开窗。每次等待后重新取得主窗，避免使用已关闭的视图。
        cx.spawn_in(window, async move |this, cx| {
            let mut reactivate = false;
            for (saved, placement) in others {
                let Ok((opening, focus)) = this.update_in(cx, |_, _, cx| {
                    let position = placement.and_then(|p| p.resolve(cx));
                    // Windows 上 focus=false 会覆盖 GPUI 的最大化显示标志。
                    let focus = cfg!(windows) && matches!(position, Some((gpui::WindowBounds::Maximized(_), _)));
                    (crate::open_workspace_window(WindowStart::Restored, position, focus, cx), focus)
                }) else { return; };
                let result = opening.await;
                let opened = result.as_ref().ok().copied();
                if this.update_in(cx, |workspace, _primary, cx| {
                    let result = result.and_then(|handle| {
                        reactivate |= focus;
                        handle.update(cx, |other, secondary, cx| {
                            #[cfg(windows)]
                            crate::window_placement::place_behind(secondary, _primary);
                            other.apply_saved_layout(saved, secondary, cx);
                            other.drain_open_requests(secondary, cx);
                        })
                    });
                    if let Err(error) = result {
                        workspace.failure_notice = Some(error.to_string().into());
                        cx.notify();
                    }
                }).is_err() {
                    if let Some(handle) = opened {
                        let _ = handle.update(cx, |_, win, _| win.remove_window());
                    }
                    return;
                }
            }
            let _ = this.update_in(cx, |workspace, window, cx| {
                workspace.open_requests.awaiting_window = false;
                if reactivate { window.activate_window(); }
                workspace.drain_open_requests(window, cx);
            });
        }).detach();
    }
    fn include_untitled_drafts(&mut self, source_id: u64, saved: SavedLayout, cx: &mut Context<Self>) -> SavedLayout {
        let Some(store) = cx.try_global::<Store>() else { return saved; };
        let eligible = self.untitled_recovery_ids(cx);
        if eligible.is_empty() { return saved; }
        let mut target = saved.clone();
        let Some(next) = store.with_untitled_drafts(source_id, &mut target, &eligible) else { return saved; };
        // 标签归属与原目录清单一次写入。失败时原清单仍有效，可从恢复列表重试。
        if let Err(error) = cx.global_mut::<Store>().commit_book(next) {
            self.failure_notice = Some(error.render(ToolbarLocale::current(cx)).into());
            return saved;
        }
        target
    }
    fn apply_saved_layout(&mut self, mut saved: SavedLayout, window: &mut Window, cx: &mut Context<Self>) {
        // 切换目录带回草稿时，旧白纸不再单独占据一个位置。
        if saved.documents.len() > 1 && saved.documents.values().any(|doc| !doc.is_placeholder()) {
            saved.documents.retain(|_, doc| !self.unused_placeholder(doc, cx));
        }
        saved.normalize();
        let folder = saved.folder.as_ref().filter(|path| crate::webdav::is_remote(path) || path.is_dir()).cloned();
        if saved.documents.is_empty() && folder.is_none() {
            if saved.folder.is_some() {
                self.failure_notice = Some(ToolbarLocale::current(cx).app_text("layout.folderUnavailable").into());
                cx.notify();
            }
            return;
        }
        // 文件中是上次进程的逻辑 ID。本次分配新 ID，多个窗口可独立恢复、组合或交换。
        let keys: HashMap<_, _> = saved
            .documents
            .keys()
            .map(|key| (*key, next_tab_key()))
            .collect();
        let mut items = saved.items;
        for item in &mut items {
            *item = match *item {
                TabItem::Single(key) => TabItem::Single(keys[&key]),
                TabItem::Pair(p) => TabItem::Pair(Pair {
                    left: keys[&p.left],
                    right: keys[&p.right],
                    focused: keys[&p.focused],
                    ratio: p.ratio,
                }),
            };
        }
        self.start_blank = items.is_empty() && cx.global::<Settings>().compact_mode;
        self.home_visible = false;
        self.home.update(cx, |home, cx| home.set_active(false, cx));
        window.focus(&self.focus, cx);
        self.comparison.items = items;
        // 文件夹工作区也可再次恢复其他布局，原布局此时不再归当前窗口占用。
        cx.global_mut::<Store>().claims.remove(&self.comparison.layout.id);
        self.comparison.layout.id = saved.id;
        self.comparison.layout.tracked = true;
        let item = saved.active
            .and_then(|key| keys.get(&key))
            .and_then(|key| self.comparison.item(*key))
            .or_else(|| self.comparison.items.first().copied());
        let opening = item.filter(|_| self.open_requests.pending.is_empty());
        let mut pending = saved.documents.into_iter().map(|(key, doc)| (keys[&key], doc)).collect();
        self.restore_pending_titles(&mut pending, opening, cx);
        self.comparison.layout.pending = pending;
        self.claim_layout(cx);
        if let Some(folder) = folder {
            if self.tree.as_ref().is_none_or(|tree| tree.root != folder) {
                self.replace_tree(folder, cx);
            } else {
                self.resume_tree(cx);
            }
            if let Some(tree) = &mut self.tree { tree.inferred_from_file = saved.inferred_folder; }
        } else if self.tree.is_some() {
            self.suspend_tree(cx);
            self.tree = None;
            self.tree_animation = None;
            self.clear_tree_search(cx);
            self.explorer.search_focused = None;
        }
        if !self.open_requests.pending.is_empty() {
            // 双击文件时只挂接标签清单，由打开队列直接加载目标，避免先读上次活动文档再切换。
            self.open_requests.fallback_tab = item.map(TabItem::focused);
        } else if let Some(item) = item {
            self.load_saved_item(item, window, cx);
        } else {
            self.record_layout(cx);
            cx.notify();
        }
    }
    fn restore_pending_titles(
        &mut self, pending: &mut BTreeMap<u64, SavedDocument>, opening: Option<TabItem>, cx: &mut Context<Self>,
    ) {
        self.comparison.layout.draft_titles = None;
        let mut missing = Vec::new();
        for (&key, saved) in pending {
            if saved.path.is_some() { continue; }
            let cached = saved.draft_title.take();
            let Ok(Some(candidate)) = self.layout_recovery_candidate(&saved.session, cx) else { continue; };
            if !candidate.verified || candidate.path.is_some() { continue; }
            if let Some(current) = cached.filter(|cache| cache.valid_for(candidate.revision)) {
                saved.draft_title = Some(current);
                continue;
            }
            if !opening.is_some_and(|item| item.contains(key)) {
                missing.push((key, candidate));
            }
        }
        if missing.is_empty() { return; }

        // 旧布局没有标题。按窗口串行补取，不创建后台文档宿主，也不阻塞活动标签。
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        let task = cx.spawn(async move |this, cx| {
            for (key, candidate) in missing {
                let flag = cancelled.clone();
                let session = candidate.document_id.clone();
                let Some(cached) = cx.background_executor().spawn(async move {
                    let head = candidate.untitled_prefix(DraftTitle::HEAD_BYTES, &flag)?;
                    Some(CachedDraftTitle::new(candidate.revision, DraftTitle::from_prefix(&head)))
                }).await else { continue; };
                if cancelled.load(Ordering::Acquire) { return; }
                if this.update(cx, |workspace, cx| {
                    let Some(doc) = workspace.comparison.layout.pending.get_mut(&key) else { return; };
                    if doc.session == session && doc.path.is_none() && doc.draft_title.is_none() {
                        // 随正常布局快照持久化，不让后台取名改变最近窗口顺序。
                        if cached.title.is_some() { cx.notify(); }
                        doc.draft_title = Some(cached);
                    }
                }).is_err() { return; }
            }
        });
        self.comparison.layout.draft_titles = Some(DraftTitleLoad { _task: task, cancel });
    }

    pub(super) fn load_to_close(
        &mut self,
        item: TabItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.request_saved_item(item, true, window, cx)
    }
    pub(in crate::ui::workspace) fn load_saved_item(
        &mut self,
        item: TabItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.request_saved_item(item, false, window, cx)
    }
    fn request_saved_item(
        &mut self,
        item: TabItem,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !item
            .keys()
            .iter()
            .any(|key| self.comparison.layout.pending.contains_key(key))
        {
            return false;
        }
        self.comparison.layout.after_load = None;
        self.comparison.layout.after_open = AfterOpen::default();
        let generation = self.next_open_intent();
        self.comparison.layout.target = Some((item.focused(), generation, close));
        self.advance_saved_open(window, cx);
        true
    }
    pub(in crate::ui::workspace) fn remap_saved_paths(
        &mut self,
        mut update: impl FnMut(&mut PathBuf),
    ) {
        for doc in self.comparison.layout.pending.values_mut() {
            if let Some(path) = &mut doc.path {
                update(path);
            }
        }
    }
    pub(in crate::ui::workspace) fn unloaded_tabs(&self) -> impl Iterator<Item = (u64, &SavedDocument)> {
        self.comparison.layout.pending.iter().map(|(&key, saved)| (key, saved))
    }
    pub(in crate::ui::workspace) fn remove_deleted_layout_members(
        &mut self,
        removed: impl Fn(&Path) -> bool,
    ) -> bool {
        let keys: Vec<_> = self.comparison.layout.pending.iter().filter_map(|(&key, saved)| {
            (!saved.dirty && saved.path.as_deref().is_some_and(&removed)).then_some(key)
        }).collect();
        for key in &keys {
            self.comparison.layout.pending.remove(key);
            self.comparison.remove_member(*key);
        }
        let layout = &mut self.comparison.layout;
        if layout.target.is_some_and(|(key, _, _)| keys.contains(&key)) {
            layout.target = None;
            layout.after_load = None;
            layout.after_open = AfterOpen::default();
        }
        !keys.is_empty()
    }
    pub(in crate::ui::workspace) fn load_before(
        &mut self,
        item: TabItem,
        window: &mut Window,
        cx: &mut Context<Self>,
        resume: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> bool {
        if !item
            .keys()
            .iter()
            .any(|k| self.comparison.layout.pending.contains_key(k))
        {
            return false;
        }
        let generation = self.next_open_intent();
        self.comparison.layout.target = Some((item.focused(), generation, false));
        self.comparison.layout.after_open = AfterOpen::default();
        self.comparison.layout.after_load = Some(Box::new(resume));
        self.advance_saved_open(window, cx);
        true
    }
    pub(in crate::ui::workspace) fn saved_path_key(&self, path: &Path) -> Option<u64> {
        self.comparison
            .layout
            .pending
            .iter()
            .find(|(_, doc)| doc.path.as_deref() == Some(path))
            .map(|(key, _)| *key)
    }
    pub(in crate::ui::workspace) fn open_saved_member(
        &mut self, key: u64, anchor: Option<String>, jump: Option<crate::ui::workspace::global_search::Jump>,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        let generation = self.next_open_intent();
        self.open_saved_member_at(key, generation, anchor, jump, window, cx);
    }
    pub(in crate::ui::workspace) fn open_saved_member_at(
        &mut self, key: u64, generation: u64, anchor: Option<String>, jump: Option<crate::ui::workspace::global_search::Jump>,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        self.search_destination = jump.map(|jump| (generation, jump));
        self.comparison.layout.after_load = None;
        self.comparison.layout.target = Some((key, generation, false));
        self.comparison.layout.after_open = AfterOpen { anchor, record_recent: true, ..Default::default() };
        self.advance_saved_open(window, cx);
    }
    pub(in crate::ui::workspace) fn mark_saved_loading(
        &mut self,
        source: &application_dialogs::OpenSource,
    ) {
        if let application_dialogs::OpenSource::Layout(key, _) = source {
            self.comparison.layout.loading = Some(*key);
        }
    }
    pub(in crate::ui::workspace) fn cancel_saved_request(
        &mut self,
        source: &application_dialogs::OpenSource,
    ) {
        if matches!(source, application_dialogs::OpenSource::Layout(..)) {
            self.comparison.layout.target = None;
            self.comparison.layout.loading = None;
        }
    }
    pub(in crate::ui::workspace) fn advance_saved_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.comparison.layout.loading.is_some() || !self.opening.is_empty() {
            return;
        }
        let Some((key, generation, close)) = self.comparison.layout.target else {
            return;
        };
        if generation != self.open_requests.generation {
            self.comparison.layout.target = None;
            self.comparison.layout.after_load = None;
            return;
        }
        let Some(item) = self.comparison.item(key) else {
            self.comparison.layout.target = None;
            return;
        };
        if let Some((next, saved)) = item.keys().into_iter().find_map(|k| {
            self.comparison
                .layout
                .pending
                .get(&k)
                .cloned()
                .map(|doc| (k, doc))
        }) {
            let candidate = match self.layout_recovery_candidate(&saved.session, cx) {
                Ok(candidate) => candidate,
                Err(e) => {
                    self.failure_notice = Some(e.into());
                    self.comparison.layout.target = None;
                    if self.folder_open_pending() { self.cancel_close(cx); }
                    cx.notify();
                    return;
                }
            };
            if candidate.is_none()
                && (saved.path.as_ref().is_some_and(|p| !crate::webdav::is_remote(p) && !p.is_file())
                    || saved.dirty)
            {
                self.failure_notice =
                    Some(ToolbarLocale::current(cx).app_format("layout.restoreFailed", &[("name", &saved.display_title(cx))]).into());
                self.finish_saved_open(next, false, window, cx);
                return;
            }
            self.open_document_from(
                saved.path,
                false,
                None,
                application_dialogs::OpenSource::Layout(next, candidate),
                generation,
                window,
                cx,
            );
        } else {
            self.comparison.layout.target = None;
            if let Some(resume) = self.comparison.layout.after_load.take() {
                resume(self, window, cx);
            } else if close {
                self.close_item(item, window, cx);
            } else if let Some(index) = self.tab_index(key) {
                let after = std::mem::take(&mut self.comparison.layout.after_open);
                self.activate_after_open(
                    index,
                    generation,
                    after,
                    window,
                    cx,
                );
            }
        }
    }
    // 异常退出时布局可能落后于正文。恢复记录优先，查询失败也保留原条目。
    fn unused_placeholder(&self, saved: &SavedDocument, cx: &App) -> bool {
        saved.is_placeholder() && matches!(self.layout_recovery_candidate(&saved.session, cx), Ok(None))
    }

    // 双击文件启动时，旧白纸只有布局记录。新文件就绪后再移除，打开失败仍能恢复白纸。
    pub(in crate::ui::workspace) fn replace_unloaded_placeholder(&mut self, cx: &App) -> bool {
        let &[TabItem::Single(key)] = self.comparison.items.as_slice() else { return false; };
        if !self.tabs.is_empty() || self.comparison.layout.loading.is_some()
            || !self.comparison.layout.pending.get(&key).is_some_and(|saved| self.unused_placeholder(saved, cx))
        {
            return false;
        }
        self.comparison.layout.pending.remove(&key);
        self.comparison.remove_member(key);
        self.open_requests.fallback_tab = None;
        true
    }

    pub(in crate::ui::workspace) fn saved_open_document(
        &self,
        source: &application_dialogs::OpenSource,
    ) -> Option<SavedDocument> {
        if let application_dialogs::OpenSource::Layout(key, _) = source {
            self.comparison.layout.pending.get(key).cloned()
        } else {
            None
        }
    }
    pub(in crate::ui::workspace) fn finish_saved_open(
        &mut self,
        key: u64,
        accepted: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.comparison.layout.loading = None;
        if !accepted
            && self
                .comparison
                .layout
                .pending
                .get(&key)
                .is_some_and(|saved| {
                    saved.path.as_ref().is_some_and(|p| crate::webdav::is_remote(p) || p.is_file())
                        || self
                            .layout_recovery_candidate(&saved.session, cx)
                            .ok()
                            .flatten()
                            .is_some()
                })
        {
            self.comparison.layout.target = None;
            self.comparison.layout.after_load = None;
            self.comparison.batch.clear();
            if self.folder_open_pending() { self.cancel_close(cx); }
            cx.notify();
            return;
        }
        if let Some(saved) = self.comparison.layout.pending.remove(&key)
            && accepted && let Some(CachedDraftTitle { revision, title: Some(title), .. }) = saved.draft_title
            && let Some(doc) = self.host_for(key)
        {
            doc.update(cx, |host, _| host.restore_draft_title(title, &saved.session, revision));
        }
        if !accepted {
            self.comparison.layout.after_load = None;
            let fallback = self
                .comparison
                .item(key)
                .and_then(|item| item.keys().into_iter().find(|k| *k != key));
            self.comparison.remove_member(key);
            if let Some((wanted, generation, close)) = self.comparison.layout.target {
                if wanted == key {
                    self.comparison.layout.after_open = AfterOpen::default();
                    self.comparison.layout.target = fallback
                        .or_else(|| self.comparison.items.first().map(|item| item.focused()))
                        .map(|k| (k, generation, close && fallback.is_some()));
                }
            }
        }
        self.advance_saved_open(window, cx);
        if self.comparison.items.is_empty() {
            self.record_layout(cx);
        }
        cx.notify();
    }
}
impl SavedLayout {
    fn normalize(&mut self) {
        // 未再返回的草稿可能已保存、放弃或由其他窗口占用，不能产生空白标签。
        self.draft_slots.clear();
        let mut paths = HashSet::new();
        let mut sessions = HashSet::new();
        self.documents.retain(|_, doc| {
            !doc.session.is_empty()
                && sessions.insert(doc.session.clone())
                && doc.path.as_ref().is_none_or(|p| paths.insert(p.clone()))
        });
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for item in self.items.drain(..) {
            let valid: Vec<_> = item
                .keys()
                .into_iter()
                .filter(|key| self.documents.contains_key(key) && seen.insert(*key))
                .collect();
            match (item, valid.as_slice()) {
                (TabItem::Pair(mut p), [_, _])
                    if cfg!(windows) && [p.left, p.right].iter().all(|key| {
                        self.documents[key]
                            .path
                            .as_ref()
                            .is_none_or(|path| super::markdown_path(path))
                    }) =>
                {
                    if p.focused != p.right {
                        p.focused = p.left;
                    }
                    let mode = if self.documents[&p.focused].mode == EditorMode::Source {
                        EditorMode::Source
                    } else {
                        EditorMode::Semantic
                    };
                    for key in [p.left, p.right] {
                        self.documents.get_mut(&key).unwrap().mode = mode;
                    }
                    p.ratio = if p.ratio.is_finite() {
                        p.ratio.clamp(0.2, 0.8)
                    } else {
                        0.5
                    };
                    out.push(TabItem::Pair(p));
                }
                (_, keys) => out.extend(keys.iter().copied().map(TabItem::Single)),
            }
        }
        out.extend(
            self.documents
                .keys()
                .filter(|key| seen.insert(**key))
                .copied()
                .map(TabItem::Single),
        );
        self.items = out;
        if self.active.is_some_and(|key| !self.documents.contains_key(&key)) {
            self.active = self.items.first().map(|item| item.focused());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(id: u64, entries: &[(&str, Option<&str>)]) -> SavedLayout {
        let documents = entries.iter().enumerate().map(|(i, &(session, path))| {
            (i as u64, SavedDocument {
                session: session.into(), path: path.map(PathBuf::from),
                kept_in: path.is_none().then(|| "123-456".into()), dirty: path.is_none(), draft_title: None,
                mode: EditorMode::Semantic, placeholder: false, revision: 4, byte: 3, fraction: 0.4,
                selection: DocumentSelection::caret(3), legacy_line: None,
            })
        }).collect();
        SavedLayout {
            id, documents, draft_slots: BTreeMap::new(), active: Some(0), folder: Some(format!("folder-{id}").into()),
            inferred_folder: false, items: (0..entries.len() as u64).map(TabItem::Single).collect(),
        }
    }

    #[test]
    fn draft_tab_title_rechecks_only_legacy_empty_or_stale_results() {
        let old: CachedDraftTitle = serde_json::from_str(r#"{"revision":4,"title":null}"#).unwrap();
        assert!(!old.valid_for(4));
        for bytes in [b"   ".as_slice(), b"Plan"] {
            let cached = CachedDraftTitle::new(4, DraftTitle::from_prefix(bytes));
            let restored: CachedDraftTitle = serde_json::from_slice(&serde_json::to_vec(&cached).unwrap()).unwrap();
            assert!(restored.valid_for(4));
            assert!(!restored.valid_for(5));
            assert_eq!(restored.title.as_ref().map(|t| t.text.as_str()), (bytes == b"Plan").then_some("Plan"));
        }
    }

    #[test]
    fn issue239_optional_title_never_displaces_drafts_at_the_layout_limit() {
        let mut book = store(vec![layout(1, &[("draft", None)])]).book;
        let before = book.encode().unwrap();
        let mut old: LayoutBook = serde_json::from_slice(&before).unwrap();
        let draft = old.windows[0].documents.get_mut(&0).unwrap();
        assert!(draft.draft_title.is_none());
        draft.session.push_str(&"x".repeat(MAX_BYTES - before.len()));
        let session = draft.session.clone();
        draft.draft_title = Some(CachedDraftTitle::new(4, DraftTitle::from_prefix(b"Plan\n\nBody")));
        assert!(draft.draft_title.is_some());
        let encoded = old.encode().unwrap();
        assert_eq!(encoded.len(), MAX_BYTES);
        assert_eq!(old.windows[0].documents[&0].session, session);
        assert!(old.windows[0].documents[&0].draft_title.is_none());
    }

    fn store(windows: Vec<SavedLayout>) -> Store {
        Store {
            book: LayoutBook { windows, legacy_imported: true, resume: None }, path: PathBuf::new(),
            claims: HashMap::new(), error: None, importing: false,
        }
    }

    #[test]
    fn issue225_open_folder_prefers_its_latest_explicit_layout_but_startup_keeps_the_last_window() {
        let first = layout(1, &[("old", Some("old.md"))]);
        let mut explicit = layout(2, &[("one", Some("one.md")), ("two", Some("two.md"))]);
        let mut inferred = layout(3, &[("a", Some("A/111.md")), ("b", Some("B/222.md")), ("draft", None)]);
        explicit.folder = first.folder.clone();
        inferred.folder = first.folder.clone();
        inferred.inferred_folder = true;
        let root = Path::new("folder-1");
        let mut records = store(vec![first, explicit, inferred]);

        assert_eq!(records.for_folder(root).unwrap().id, 2);
        assert_eq!(records.quick_folder_tabs()[root], 2);
        assert!(!records.can_promote_folder(root, 3));
        assert_eq!(records.resume_windows()[0].0.id, 3);
        assert_eq!(records.resume_windows()[0].0.documents[&2].session, "draft");

        let explicit = &mut records.book.windows[1];
        explicit.documents.clear();
        explicit.items.clear();
        explicit.active = None;
        assert_eq!(records.for_folder(root).unwrap().id, 2);
        assert!(records.quick_folder_tabs().is_empty());
        assert!(!records.can_promote_folder(root, 3));
    }

    #[test]
    fn issue225_folder_without_an_explicit_layout_keeps_the_latest_inferred_window() {
        let mut first = layout(1, &[("old", Some("old.md"))]);
        let mut latest = layout(2, &[("note", Some("note.md")), ("draft", None)]);
        first.inferred_folder = true;
        latest.inferred_folder = true;
        latest.folder = first.folder.clone();
        let root = Path::new("folder-1");
        let records = store(vec![first, latest]);
        assert_eq!(records.for_folder(root).unwrap().id, 2);
        assert_eq!(records.quick_folder_tabs()[root], 2);
        assert!(records.can_promote_folder(root, 2));
    }

    #[test]
    fn quick_open_only_offers_multiple_tabs_from_the_latest_folder_record() {
        let old = layout(1, &[("a", Some("a.md")), ("b", Some("b.md"))]);
        let mut recent = layout(2, &[("a", Some("a.md"))]);
        recent.folder = old.folder.clone();
        let mut records = store(vec![old, recent]);
        assert!(records.quick_folder_tabs().is_empty());
        records.book.windows[1].items.clear();
        records.book.windows[1].documents.clear();
        assert!(records.quick_folder_tabs().is_empty());
        records.book.windows.pop();
        assert_eq!(records.quick_folder_tabs()[Path::new("folder-1")], 2);
        records.importing = true;
        assert!(records.quick_folder_tabs().is_empty());
    }

    #[test]
    fn quick_open_counts_visible_tabs_without_consuming_draft_slots() {
        let mut saved = layout(1, &[("a", Some("a.md")), ("b", Some("b.md")), ("draft", None), ("blank", None)]);
        saved.items = vec![
            TabItem::Pair(Pair { left: 0, right: 1, focused: 1, ratio: 0.5 }),
            TabItem::Single(2), TabItem::Single(3), TabItem::Single(4),
        ];
        saved.draft_slots.insert("moved".into(), 4);
        let blank = saved.documents.get_mut(&3).unwrap();
        blank.placeholder = true;
        blank.kept_in = None;
        blank.dirty = false;
        blank.revision = 0;
        let mut records = store(vec![saved.clone()]);
        assert_eq!(records.quick_folder_tabs()[Path::new("folder-1")], if cfg!(windows) { 2 } else { 3 });
        assert!(records.book.windows[0] == saved);
        records.book.windows[0].documents.get_mut(&1).unwrap().path = Some("b.txt".into());
        assert_eq!(records.quick_folder_tabs()[Path::new("folder-1")], 3);
    }

    #[test]
    fn startup_layout_distinguishes_the_placeholder_from_an_explicit_new_tab_and_drafts() {
        let mut saved = layout(1, &[("blank", None)]);
        let doc = saved.documents.get_mut(&0).unwrap();
        doc.dirty = false;
        doc.revision = 0;
        doc.kept_in = None;
        let explicit = serde_json::to_value(&*doc).unwrap();
        assert!(explicit.get("placeholder").is_none());
        assert!(!serde_json::from_value::<SavedDocument>(explicit).unwrap().is_placeholder());

        doc.placeholder = true;
        let mut restored: SavedDocument = serde_json::from_slice(&serde_json::to_vec(&*doc).unwrap()).unwrap();
        assert!(restored.is_placeholder());
        restored.dirty = true;
        assert!(!restored.is_placeholder());
        restored.dirty = false;
        restored.revision = 1;
        assert!(!restored.is_placeholder());
        restored.revision = 0;
        restored.path = Some("empty.md".into());
        assert!(!restored.is_placeholder());
    }

    #[test]
    fn startup_layout_keeps_latest_clean_file_and_recovers_earlier_untitled_once() {
        let mut old = layout(1, &[("draft", None), ("named", Some("a.md")), ("discarded", None)]);
        old.documents.get_mut(&1).unwrap().dirty = true;
        let last = layout(2, &[("file", Some("b.md"))]);
        let store = store(vec![old, last]);
        let mut target = store.available().unwrap().clone();
        let ids = HashSet::from(["draft", "named"]);
        let source = store.legacy_draft_source(&target).unwrap();
        let book = store.with_untitled_drafts(source, &mut target, &ids).unwrap();
        assert_eq!(target.id, 2);
        assert_eq!(target.active, Some(0));
        assert_eq!(target.items, [TabItem::Single(0), TabItem::Single(1)]);
        assert_eq!(target.documents[&0].session, "file");
        assert!(target.documents[&1] == store.book.windows[0].documents[&0]);
        let mut without_draft = book.windows[0].clone();
        assert_eq!(without_draft.draft_slots.get("draft"), Some(&0));
        without_draft.normalize();
        assert_eq!(without_draft.active, Some(1));
        assert_eq!(without_draft.items, [TabItem::Single(1), TabItem::Single(2)]);
        assert!(book.windows[0].documents[&1].dirty);
        assert_eq!(store.book.windows[0].documents.len(), 3);
        let restored = Store { book, ..store };
        assert!(restored.with_untitled_drafts(1, &mut target, &ids).is_none());
    }

    #[test]
    fn startup_layout_takes_only_the_previous_window_drafts_from_legacy_records() {
        let history = layout(10, &[("history", None)]);
        let recent = layout(20, &[("draft", None)]);
        let last = layout(30, &[("file", Some("open.md"))]);
        let old = store(vec![history.clone(), recent, last.clone()]);
        let mut target = last.clone();
        let source = old.legacy_draft_source(&target).unwrap();
        let book = old.with_untitled_drafts(source, &mut target, &HashSet::from(["history", "draft"])).unwrap();
        assert!(book.windows[0] == history);
        assert_eq!(target.documents.len(), 2);
        assert_eq!(target.documents[&1].session, "draft");
        let migrated = Store { book, ..old };
        assert_eq!(migrated.legacy_draft_source(&last), None);
        assert_eq!(migrated.resume_windows().len(), 1);
    }

    #[test]
    fn startup_layout_quit_group_restores_only_its_windows_in_focus_order() {
        let mut store = store(vec![
            layout(1, &[("history", None)]),
            layout(2, &[("foreground", Some("a.md"))]),
            layout(3, &[("background", None)]),
        ]);
        store.book.resume = Some(vec![(2, None), (3, None), (2, None), (9, None)]);
        let bytes = serde_json::to_vec(&store.book).unwrap();
        store.book = serde_json::from_slice(&bytes).unwrap();
        let group = store.resume_windows();
        assert_eq!(group.iter().map(|(s, _)| s.id).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(store.legacy_draft_source(group[0].0), None);
        store.book.resume = Some(Vec::new());
        assert!(store.resume_windows().is_empty());
    }

    #[test]
    fn startup_layout_switch_only_moves_drafts_from_the_departing_window() {
        let history = layout(1, &[("old", None)]);
        let current = layout(2, &[("scratch", None), ("named", Some("a.md"))]);
        let store = store(vec![history.clone(), current]);
        let mut target = layout(3, &[("file", Some("b.md"))]);
        let ids = HashSet::from(["old", "scratch", "named"]);
        let book = store.with_untitled_drafts(2, &mut target, &ids).unwrap();
        assert!(book.windows[0] == history);
        assert_eq!(book.windows[1].documents.len(), 1);
        assert_eq!(book.windows[1].documents[&1].session, "named");
        assert_eq!(target.documents.len(), 2);
        assert_eq!(target.documents[&1].session, "scratch");
        assert!(store.with_untitled_drafts(3, &mut target, &ids).is_none());
    }

    #[test]
    fn startup_layout_switch_back_preserves_empty_folder_and_does_not_revive_discarded_drafts() {
        let mut target = layout(2, &[]);
        target.active = None;
        let store = store(vec![layout(1, &[("draft", None)])]);
        let ids = HashSet::from(["draft"]);
        let book = store.with_untitled_drafts(1, &mut target, &ids).unwrap();
        let mut empty = book.windows[0].clone();
        empty.normalize();
        assert!(empty.items.is_empty());
        assert_eq!(book.windows[0].folder, Some("folder-1".into()));
        assert_eq!(book.windows[1].documents[&0].session, "draft");
        let switched = Store { book, ..store };
        let mut original = switched.book.windows[0].clone();
        assert!(switched.with_untitled_drafts(2, &mut original, &HashSet::new()).is_none());
        let back = switched.with_untitled_drafts(2, &mut original, &ids).unwrap();
        assert!(back.windows[0].documents.is_empty());
        assert_eq!(back.windows[1].documents.len(), 1);
    }

    #[test]
    fn startup_layout_switch_back_restores_draft_position_and_focus() {
        let first = layout(1, &[("draft", None), ("file", Some("a.md"))]);
        let mut other = layout(2, &[("second", Some("b.md"))]);
        let store = store(vec![first.clone()]);
        let ids = HashSet::from(["draft"]);
        let book = store.with_untitled_drafts(1, &mut other, &ids).unwrap();
        let mut back = book.windows[0].clone();
        let switched = Store { book, ..store };
        let book = switched.with_untitled_drafts(2, &mut back, &ids).unwrap();
        assert!(first == back);
        assert_eq!(book.windows[0].documents.len(), 1);
        assert_eq!(book.windows[0].documents[&0].session, "second");
    }
}
