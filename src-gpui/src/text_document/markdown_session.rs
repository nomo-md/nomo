//! Markdown 会话：完整源文本、历史及快照独立于 WebView 生命周期。
pub(super) mod search;
mod structure;
mod lint;
mod review;
pub(super) use review::ReviewRefs;
use crate::reviews::Book;
mod outline_move;
pub(crate) use outline_move::{OutlineMove, OutlinePlacement};
mod toc;
mod rename;
mod delete;
mod external;
mod paths;
mod recovery;
mod cache_cleanup;
mod legacy;
mod code_view;
pub(crate) use code_view::CodeViewState;
pub(crate) use external::ExternalChange;
pub(crate) use delete::{DeleteDocument, DeleteReport};
pub(crate) use recovery::{RecoveryCandidate, SessionLease};
#[cfg(test)]
mod templates;
use super::{
    chunk_reader::{AddedStore, DocumentSnapshot, OriginalFile},
    edit_journal::BaselineIdentity,
    markdown_codec::{self, MarkdownSourceMap},
    markdown_history::{
        apply_tree_edits, extract_pieces, DiskHistory, HistoryRecord, MarkdownSelection, TreeEdit,
    },
    piece_tree::{Piece, PieceSource, PieceTree},
    TextDocumentError, TextDocumentResult,
};
use crate::{file_system::{write_document_atomically_checked, write_new_file_atomically_with}, models::MarkdownEncoding};
use serde::{Deserialize, Serialize};
use crate::markdown_templates::{self, InlineTemplate, TemplateUpdate};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
fn id(prefix: &str) -> String {
    format!(
        "{prefix}-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    )
}
fn error(code: &'static str, message: impl Into<String>) -> TextDocumentError {
    TextDocumentError::new(code, message)
}
fn lock<T>(mutex: &Mutex<T>) -> TextDocumentResult<std::sync::MutexGuard<'_, T>> {
    mutex
        .lock()
        .map_err(|_| error("lock-poisoned", "Markdown 会话锁已损坏"))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MarkdownEdit {
    pub(crate) from_byte: u64,
    pub(crate) to_byte: u64,
    pub(crate) inserted_text: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MarkdownTransaction {
    #[serde(default)]
    pub(crate) derived: bool,
    pub(crate) document_id: String,
    pub(crate) base_revision: u64,
    pub(crate) operation_id: String,
    pub(crate) history_group_id: String,
    pub(crate) edits: Vec<MarkdownEdit>,
    pub(crate) selection_before: Option<MarkdownSelection>,
    pub(crate) selection_after: Option<MarkdownSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) template_update: Option<TemplateUpdate>,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MarkdownStatus {
    pub(crate) has_derived_edits: bool,
    pub(crate) document_id: String,
    pub(crate) revision: u64,
    pub(crate) byte_length: u64,
    pub(crate) dirty: bool,
    #[serde(skip)]
    pub(crate) body_dirty: bool,
    #[serde(skip)]
    pub(crate) has_reviews: bool,
    #[serde(skip)]
    pub(crate) editing_locked: bool,
    pub(crate) can_undo: bool,
    pub(crate) can_redo: bool,
    pub(crate) selection: Option<MarkdownSelection>,
    pub(crate) encoding: MarkdownEncoding,
    pub(crate) path: Option<String>,
    pub(crate) persistence_warning: Option<String>,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MarkdownWindow {
    pub(crate) document_id: String,
    pub(crate) revision: u64,
    pub(crate) from_byte: u64,
    pub(crate) to_byte: u64,
    pub(crate) text: String,
    #[serde(skip)]
    pub(crate) starts_mid_line: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) inline_templates: Vec<InlineTemplate>,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SnapshotHandle {
    #[serde(skip)]
    pub(crate) reviews: Arc<Book>,
    pub(crate) snapshot_id: String,
    pub(crate) document_id: String,
    pub(crate) revision: u64,
    pub(crate) byte_length: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Manifest {
    #[serde(default, skip_serializing_if = "review::ReviewIndex::empty")]
    review_index: review::ReviewIndex,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    legacy_unconfirmed: bool,
    #[serde(default)]
    derived: bool,
    version: u32,
    document_id: String,
    path: Option<PathBuf>,
    identity: Option<BaselineIdentity>,
    source_map: MarkdownSourceMap,
    revision: u64,
    event: Option<u64>,
    undo: Option<u64>,
    redo: Option<u64>,
    selection: Option<MarkdownSelection>,
    saved_tree: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    inline_templates: Vec<InlineTemplate>,
}
#[derive(Serialize, Deserialize)]
struct PendingSave {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reviews: ReviewRefs,
    path: PathBuf,
    saved_tree: String,
    digest: [u8; 32],
}
/// 批量操作绑定发起时的文档归属。原生 UI 还校验用户已确认的修订。
pub(crate) struct SessionMember {
    pub document_id: String,
    pub owner: String,
    pub revision: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloseDisposition { Clean, Discard, KeepDraft }

struct Session {
    reviews: Arc<Book>,
    saved_reviews: Arc<Book>,
    root: PathBuf,
    owner: String,
    manifest: Manifest,
    current: DocumentSnapshot,
    // 与 current 同一修订。超大改动暂记未知，由可取消的目录任务补查。
    toc_markers: Option<u64>,
    saved: DocumentSnapshot,
    // 复用保存意图已计算的原始字节摘要。初次打开和旧会话仅在需要复核时读取保存点。
    saved_digest: Option<[u8; 32]>,
    history: DiskHistory,
    dirty: bool,
    body_dirty: bool,
    editing_locked: bool,
    // 锚在不可变正文片段上，编辑、章节移动及历史切换无需扫描或重映射全文。
    code_view_states: std::collections::BTreeMap<(bool, u64), CodeViewState>,
    ack: HashMap<String, ([u8; 32], MarkdownStatus)>,
    ack_order: VecDeque<String>,
    search_ack: VecDeque<(String, super::markdown_search::ReplaceResult)>,
    toc_ack: VecDeque<(String, [u8; 32], MarkdownStatus)>,
    closed: bool,
    // 只在首次请求索引时创建；关闭或移交使已取快照但尚未登记的请求失效。
    index_owner: Option<Arc<()>>,
    save_gate: Arc<Mutex<()>>,
    active_group: Option<(String, String)>,
    persistence_warning: Option<String>,
    // 最后一个字段最后释放，此时正文句柄及历史文件均已关闭，Windows 也能删除目录。
    cleanup: SessionCleanup,
}
struct SessionCleanup {
    root: PathBuf,
    remove: bool,
}
impl Drop for SessionCleanup {
    fn drop(&mut self) {
        if self.remove {
            if let Err(error) = fs::remove_dir_all(&self.root) {
                crate::app_logger::warn(
                    "MarkdownDocument",
                    &format!("清理已关闭会话失败：{error}"),
                );
                // 存储已提交成功；短暂的文件占用只重试清理，不能变成保存失败。
                let root = self.root.clone();
                std::thread::spawn(move || {
                    for delay in [100, 500, 2000] {
                        std::thread::sleep(std::time::Duration::from_millis(delay));
                        match fs::remove_dir_all(&root) {
                            Ok(()) => return,
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                            Err(error) => crate::app_logger::warn("MarkdownDocument", &format!("重试清理已关闭会话失败：{error}")),
                        }
                    }
                });
            }
        }
    }
}
impl SessionMember {
    fn validate(&self, session: &Session) -> TextDocumentResult<()> {
        session.owner(&self.owner)?;
        if self.revision.is_some_and(|revision| revision != session.manifest.revision) {
            return Err(error("revision-conflict", "文档已修改，请重新操作"));
        }
        Ok(())
    }
}
impl Session {
    fn status(&self) -> MarkdownStatus {
        MarkdownStatus {
            has_derived_edits: self.manifest.derived,
            document_id: self.manifest.document_id.clone(),
            revision: self.manifest.revision,
            byte_length: self.current.len(),
            dirty: self.dirty,
            body_dirty: self.body_dirty,
            has_reviews: !self.reviews.items.is_empty(),
            editing_locked: self.editing_locked,
            can_undo: self.manifest.undo.is_some(),
            can_redo: self.manifest.redo.is_some(),
            selection: self.manifest.selection.clone(),
            encoding: self.manifest.source_map.encoding,
            path: self
                .manifest
                .path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            persistence_warning: self.persistence_warning.clone(),
        }
    }
    fn owner(&self, owner: &str) -> TextDocumentResult<()> {
        if self.closed {
            return Err(error("document-closed", "文档会话已关闭"));
        }
        if self.owner != owner {
            return Err(error("document-owner-conflict", "文档已移交给另一个窗口"));
        }
        Ok(())
    }
    fn ensure_editable(&self) -> TextDocumentResult<()> {
        if self.editing_locked {
            return Err(error("document-read-only", "文档当前已锁定编辑"));
        }
        Ok(())
    }
    fn persist(&self, manifest: &Manifest) -> TextDocumentResult<()> {
        let bytes =
            serde_json::to_vec(manifest).map_err(|e| error("manifest-serialize", e.to_string()))?;
        crate::file_system::write_file_atomically(&self.root.join("manifest.json"), &bytes)
            .map_err(|e| error("manifest-write", e))
    }
    fn publish(
        &mut self,
        mut record: HistoryRecord,
        tree: PieceTree,
        undo: HistoryPointer,
        redo: HistoryPointer,
        reviews: Arc<Book>,
        change: Option<super::structure_index::Invalidation>,
    ) -> TextDocumentResult<MarkdownStatus> {
        let mut candidate = self.current.clone();
        candidate.tree = tree.clone();
        let body_dirty = self.manifest.legacy_unconfirmed || !snapshots_equal(&candidate, &self.saved)?;
        let dirty = body_dirty || reviews.items != self.saved_reviews.items;
        record.reviews = self.store_reviews(&reviews)?;
        self.current.added.sync()?;
        let offset = self.history.append(&record)?;
        let mut manifest = self.manifest.clone();
        manifest.revision += 1;
        manifest.event = Some(offset);
        manifest.review_index.current = record.reviews;
        manifest.undo = undo.resolve(offset);
        manifest.redo = redo.resolve(offset);
        manifest.selection = record.selection_after;
        if let Some(templates) = record.templates_after { manifest.inline_templates = templates; }
        // 游标持久化成功才确认事务。任何失败均保留旧树、旧历史以及可重试输入。
        self.persist(&manifest)?;
        self.toc_markers = self.toc_markers_after(&candidate, change);
        self.reviews = reviews;
        self.current.tree = tree;
        self.current.revision = manifest.revision;
        self.manifest = manifest;
        self.body_dirty = body_dirty;
        self.dirty = dirty;
        Ok(self.status())
    }
}
enum HistoryPointer {
    This,
    Existing(Option<u64>),
}
impl HistoryPointer {
    fn resolve(self, offset: u64) -> Option<u64> {
        match self {
            Self::This => Some(offset),
            Self::Existing(value) => value,
        }
    }
}

#[derive(Clone)]
struct CapturedSnapshot {
    reviews: Arc<Book>,
    review_refs: ReviewRefs,
    document_id: String,
    content: DocumentSnapshot,
    root: PathBuf,
    source_map: MarkdownSourceMap,
}
#[derive(Clone)]
pub(crate) struct MarkdownDocumentSessionManager {
    root: PathBuf,
    sessions: Arc<Mutex<HashMap<String, Arc<Mutex<Session>>>>>,
    snapshots: Arc<Mutex<HashMap<String, CapturedSnapshot>>>,
    path_operations: Arc<Mutex<()>>,
    writing_stats: super::writing_stats::WritingStatsService,
    search: super::markdown_search::SearchService,
    structure: super::structure_index::StructureService,
}
impl MarkdownDocumentSessionManager {
    #[cfg(feature = "automation")]
    pub(crate) fn automation_counts(&self) -> TextDocumentResult<serde_json::Value> {
        Ok(serde_json::json!({"documentRuntimes":lock(&self.sessions)?.len(),"snapshots":lock(&self.snapshots)?.len()}))
    }
    pub(crate) fn new(root: PathBuf) -> TextDocumentResult<Self> {
        if let Err(error) = super::writing_stats::WritingStatsService::clean_stale(&root) {
            crate::app_logger::warn("WritingStats", &format!("清理遗留统计文件失败：{}", error.message));
        }
        Ok(Self {
            structure: super::structure_index::StructureService::new(&root)?,
            root,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            snapshots: Arc::new(Mutex::new(HashMap::new())),
            path_operations: Arc::new(Mutex::new(())),
            writing_stats: Default::default(),
            search: Default::default(),
        })
    }
    fn session(&self, document_id: &str) -> TextDocumentResult<Arc<Mutex<Session>>> {
        lock(&self.sessions)?
            .get(document_id)
            .cloned()
            .ok_or_else(|| error("document-closed", "Markdown 会话不存在或已关闭"))
    }
    pub(crate) fn open(
        &self,
        owner: &str,
        path: Option<PathBuf>,
        text: Option<String>,
    ) -> TextDocumentResult<MarkdownStatus> {
        self.open_with_policy(owner, path, text, false)
    }
    /// 重新加载先捕获独立的磁盘基线，替换成功后再释放旧会话；仍校验同路径的窗口归属。
    pub(crate) fn open_with_policy(
        &self,
        owner: &str,
        path: Option<PathBuf>,
        text: Option<String>,
        fresh: bool,
    ) -> TextDocumentResult<MarkdownStatus> {
        let _path_operation = lock(&self.path_operations)?;
        if path.is_some() == text.is_some() {
            return Err(error(
                "invalid-open",
                "打开文档必须且只能指定路径或初始正文",
            ));
        }
        let path = path.as_deref().map(|path| self.resolve_document_path(path)).transpose()?;
        if let Some(path) = &path {
            let sessions: Vec<_> = lock(&self.sessions)?.values().cloned().collect();
            for session in sessions {
                let session = lock(&session)?;
                if session.manifest.path.as_ref() == Some(path) {
                    session.owner(owner)?;
                    if !fresh {
                        return Ok(session.status());
                    }
                }
            }
        }
        let document_id = id("md");
        let root = self.root.join(&document_id);
        // 注册尚未使用的服务不创建磁盘缓存，也不把缓存目录故障变成应用启动故障。
        fs::create_dir_all(&self.root)?;
        fs::create_dir(&root)?;
        let mut unpublished = SessionCleanup {
            root: root.clone(),
            remove: true,
        };
        let raw_path = root.join("raw");
        let identity = if let Some(path) = &path {
            Some(external::read_stable_source(path, &raw_path)?)
        } else {
            let mut output = File::create(&raw_path)?;
            output.write_all(text.unwrap_or_default().as_bytes())?;
            output.sync_all()?;
            None
        };
        let map = if path.is_some() {
            markdown_codec::prepare_working_source(&raw_path, &root.join("working"))?
        } else {
            markdown_codec::convert(&raw_path, &root.join("working"), MarkdownEncoding::Utf8)?
        };
        let converted_path = root.join("working");
        let (working_path, body_offset) = map.working_source(&raw_path, &converted_path);
        let original = Arc::new(OriginalFile::open(working_path, body_offset)?);
        let added = Arc::new(AddedStore::open_persistent(root.join("added"))?);
        let tree = PieceTree::from_original(map.utf8_len);
        let mut content = DocumentSnapshot {
            revision: 0,
            tree: tree.clone(),
            original,
            added,
        };
        let (review_index, reviews) = review::ReviewIndex::open(&mut content, map.encoding)?;
        let manifest = Manifest {
            review_index,
            legacy_unconfirmed: false,
            inline_templates: Vec::new(),
            derived: false,
            version: 1,
            document_id: document_id.clone(),
            path,
            identity,
            source_map: map,
            revision: 0,
            event: None,
            undo: None,
            redo: None,
            selection: None,
            saved_tree: None,
        };
        let session = Session {
            saved_reviews: reviews.clone(),
            reviews,
            history: DiskHistory::open(&root.join("history"))?,
            cleanup: SessionCleanup {
                root: root.clone(),
                remove: false,
            },
            root,
            owner: owner.into(),
            toc_markers: (manifest.source_map.toc_markers == 0 || content.len() == manifest.source_map.utf8_len)
                .then_some(manifest.source_map.toc_markers),
            manifest,
            current: content.clone(),
            saved: content,
            saved_digest: None,
            dirty: false,
            body_dirty: false,
            editing_locked: false,
            code_view_states: Default::default(),
            ack: HashMap::new(),
            ack_order: VecDeque::new(),
            search_ack: VecDeque::new(),
            toc_ack: VecDeque::new(),
            closed: false,
            index_owner: None,
            save_gate: Arc::new(Mutex::new(())),
            active_group: None,
            persistence_warning: None,
        };
        session.persist(&session.manifest)?;
        let status = session.status();
        lock(&self.sessions)?.insert(document_id, Arc::new(Mutex::new(session)));
        unpublished.remove = false;
        Ok(status)
    }
    pub(crate) fn recover(&self, owner: &str, document_id: &str) -> TextDocumentResult<MarkdownStatus> {
        self.recover_with_path(owner, document_id, false)
    }
    fn recover_with_path(&self, owner: &str, document_id: &str, as_copy: bool) -> TextDocumentResult<MarkdownStatus> {
        let _path_operation = lock(&self.path_operations)?;
        self.recover_under_path_lock(owner,document_id,as_copy)
    }
    fn recover_under_path_lock(&self, owner: &str, document_id: &str, as_copy: bool) -> TextDocumentResult<MarkdownStatus> {
        if !document_id.starts_with("md-")
            || !document_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(error("invalid-recovery", "恢复文档身份无效"));
        }
        if let Ok(session) = self.session(document_id) {
            let session = lock(&session)?;
            session.owner(owner)?;
            return Ok(session.status());
        }
        let root = self.root.join(document_id);
        match fs::metadata(&root) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(error("recovery-missing", "文档恢复资料已不存在"));
            }
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        let mut manifest: Manifest =
            serde_json::from_reader(File::open(root.join("manifest.json"))?)
                .map_err(|e| error("recovery-corrupt", e.to_string()))?;
        if manifest.version != 1 || manifest.document_id != document_id {
            return Err(error("recovery-version", "恢复资料版本不匹配"));
        }
        let pending_rename = rename::recover_rename(&root, &mut manifest)?;
        // 目标文件和私有保存点不能跨两个文件原子提交；持久化意图负责弥合崩溃窗口。
        let pending_path = root.join("pending-save.json");
        if pending_path.exists() {
            let pending: PendingSave = serde_json::from_reader(File::open(&pending_path)?)
                .map_err(|e| error("save-recovery-corrupt", e.to_string()))?;
            if !valid_saved_tree_name(&pending.saved_tree) {
                return Err(error("save-recovery-corrupt", "保存意图的片段引用无效"));
            }
            if digest_file(&pending.path).ok() == Some(pending.digest) {
                manifest.identity = Some(BaselineIdentity::read(&pending.path)?);
                manifest.path = Some(pending.path);
                manifest.saved_tree = Some(pending.saved_tree);
                manifest.review_index.saved = pending.reviews;
                manifest.legacy_unconfirmed = false;
            }
        }
        if manifest.identity.is_none() && manifest.path.as_deref().is_some_and(crate::webdav::is_remote) { manifest.legacy_unconfirmed=true; }
        if as_copy { manifest.path = None; manifest.identity = None; manifest.legacy_unconfirmed = false; }
        if let Some(path) = &manifest.path {
            let sessions = lock(&self.sessions)?.values().cloned().collect::<Vec<_>>();
            for session in sessions {
                let session = lock(&session)?;
                if !session.closed && session.manifest.path.as_ref() == Some(path) {
                    // 仅允许在原 owner 内完成与外部重载相同的替换事务。
                    session.owner(owner)?;
                }
            }
        }
        let raw_path = root.join("raw");
        let converted_path = root.join("working");
        let (working_path, body_offset) = manifest
            .source_map
            .working_source(&raw_path, &converted_path);
        let original = Arc::new(OriginalFile::open(working_path, body_offset)?);
        let added = Arc::new(AddedStore::open_persistent(root.join("added"))?);
        let mut history = DiskHistory::open(&root.join("history"))?;
        let tree = history.replay(
            PieceTree::from_original(manifest.body_length()),
            manifest.event,
        )?;
        let saved_tree = if let Some(name) = &manifest.saved_tree {
            if !valid_saved_tree_name(name) {
                return Err(error("recovery-corrupt", "保存点引用无效"));
            }
            let pieces: Vec<Piece> = serde_json::from_reader(File::open(root.join(name))?)
                .map_err(|e| error("recovery-corrupt", e.to_string()))?;
            apply_tree_edits(
                PieceTree::from_original(0),
                &[TreeEdit {
                    from: 0,
                    to: 0,
                    pieces,
                }],
            )?
        } else {
            PieceTree::from_original(manifest.body_length())
        };
        let current = DocumentSnapshot {
            revision: manifest.revision,
            tree,
            original: original.clone(),
            added: added.clone(),
        };
        let saved = DocumentSnapshot {
            revision: 0,
            tree: saved_tree,
            original,
            added,
        };
        let mut markers = markdown_codec::TocMarkers::default();
        markdown_codec::write_encoded(current.reader(), &mut markers, MarkdownEncoding::Utf8)?;
        File::open(root.join("raw"))?;
        let reviews = review::load(&current, &manifest.review_index.current)?;
        let saved_reviews = review::load(&saved, &manifest.review_index.saved)?;
        let body_dirty = manifest.legacy_unconfirmed || !snapshots_equal(&current, &saved)?;
        let dirty = body_dirty || reviews.items != saved_reviews.items;
        // 正文恢复不承诺重启后撤销；日志仍保留供正文 replay，新的历史从当前正文开始。
        manifest.undo = None;
        manifest.redo = None;
        let session = Session {
            reviews,
            saved_reviews,
            cleanup: SessionCleanup {
                root: root.clone(),
                remove: false,
            },
            root,
            owner: owner.into(),
            manifest,
            current,
            toc_markers: Some(markers.count),
            saved,
            saved_digest: None,
            history,
            dirty,
            body_dirty,
            editing_locked: false,
            code_view_states: Default::default(),
            ack: HashMap::new(),
            ack_order: VecDeque::new(),
            search_ack: VecDeque::new(),
            toc_ack: VecDeque::new(),
            closed: false,
            index_owner: None,
            save_gate: Arc::new(Mutex::new(())),
            active_group: None,
            persistence_warning: None,
        };
        session.persist(&session.manifest)?;
        if let Some(path) = pending_rename { fs::remove_file(path)?; }
        if pending_path.exists() {
            fs::remove_file(pending_path)?;
        }
        let status = session.status();
        lock(&self.sessions)?.insert(document_id.into(), Arc::new(Mutex::new(session)));
        Ok(status)
    }
    pub(crate) fn status(
        &self,
        owner: &str,
        document_id: &str,
    ) -> TextDocumentResult<MarkdownStatus> {
        let session = self.session(document_id)?;
        let session = lock(&session)?;
        session.owner(owner)?;
        Ok(session.status())
    }
    /// 手动编辑锁仅属于当前会话，与编辑事务共用同一把互斥锁。
    pub(crate) fn set_editing_locked(&self, owner: &str, document_id: &str, locked: bool) -> TextDocumentResult<()> {
        let handle = self.session(document_id)?;
        let mut session = lock(&handle)?;
        session.owner(owner)?;
        session.editing_locked = locked;
        if locked {
            session.active_group = None;
        }
        Ok(())
    }
    pub(crate) async fn writing_stats(
        &self, owner: String, query: super::writing_stats::StatsQuery,
    ) -> TextDocumentResult<super::writing_stats::StatsResult> {
        let handle = self.session(&query.document_id)?;
        let (snapshot, root) = {
            let session = lock(&handle)?;
            session.owner(&owner)?;
            if session.current.revision != query.revision {
                return Err(TextDocumentError::revision_conflict(query.revision, session.current.revision));
            }
            (session.current.clone(), session.root.clone())
        };
        let document_id = query.document_id.clone();
        let revision = query.revision;
        let result = self.writing_stats.request(owner.clone(), query, snapshot, root, Box::new(handle)).await?;
        let current = self.status(&owner, &document_id)?;
        if current.revision != revision { return Err(TextDocumentError::revision_conflict(revision, current.revision)); }
        Ok(result)
    }
    pub(crate) fn cancel_writing_stats(&self, owner: &str, request_id: Option<u64>) {
        self.writing_stats.cancel(owner, request_id);
    }
    pub(crate) fn read_window(
        &self,
        owner: &str,
        document_id: &str,
        revision: u64,
        from: u64,
        to: u64,
    ) -> TextDocumentResult<MarkdownWindow> {
        let session = self.session(document_id)?;
        let session = lock(&session)?;
        session.owner(owner)?;
        if revision != session.current.revision {
            return Err(TextDocumentError::revision_conflict(
                revision,
                session.current.revision,
            ));
        }
        let mut window = read_window(document_id, &session.current, from, to)?;
        window.inline_templates = session.manifest.inline_templates.iter()
            .filter(|t| t.from_byte < window.to_byte && t.to_byte > window.from_byte).cloned().collect();
        Ok(window)
    }
    pub(crate) fn apply(
        &self,
        owner: &str,
        transaction: MarkdownTransaction,
    ) -> TextDocumentResult<MarkdownStatus> {
        let handle = self.session(&transaction.document_id)?;
        let mut session = lock(&handle)?;
        session.owner(owner)?;
        if transaction.operation_id.is_empty() || transaction.history_group_id.is_empty() {
            return Err(error("invalid-transaction", "事务缺少操作身份或历史分组"));
        }
        let fingerprint: [u8; 32] = Sha256::digest(
            serde_json::to_vec(&transaction)
                .map_err(|e| error("invalid-transaction", e.to_string()))?,
        )
        .into();
        if let Some((old, result)) = session.ack.get(&transaction.operation_id) {
            if old != &fingerprint {
                return Err(error("operation-conflict", "同一操作身份携带了不同内容"));
            }
            return Ok(result.clone());
        }
        session.ensure_editable()?;
        if transaction.base_revision != session.current.revision {
            return Err(TextDocumentError::revision_conflict(
                transaction.base_revision,
                session.current.revision,
            ));
        }
        let mut edits = transaction.edits;
        edits.sort_by_key(|edit| (edit.from_byte, edit.to_byte));
        for (index, edit) in edits.iter().enumerate() {
            if edit.from_byte > edit.to_byte
                || !boundary(&session.current, edit.from_byte)?
                || !boundary(&session.current, edit.to_byte)?
                || (index > 0
                    && (edit.from_byte < edits[index - 1].to_byte
                        || edit.from_byte == edits[index - 1].from_byte))
            {
                return Err(error(
                    "invalid-edit-range",
                    "事务范围重叠、越界或切开了 Unicode/CRLF",
                ));
            }
        }
        validate_selection(&session.current, transaction.selection_before.as_ref())?;
        let mut forward = Vec::new();
        let mut inverse = Vec::new();
        for edit in edits.iter().rev() {
            if edit.to_byte - edit.from_byte == edit.inserted_text.len() as u64
                && session
                    .current
                    .read_range(edit.from_byte, edit.inserted_text.len())?
                    == edit.inserted_text.as_bytes()
            {
                continue;
            }
            let old_pieces = extract_pieces(&session.current.tree, edit.from_byte, edit.to_byte)?;
            let bytes = edit.inserted_text.as_bytes();
            let pieces = if bytes.is_empty() {
                vec![]
            } else {
                vec![Piece::added(
                    session.current.added.append(bytes)?,
                    bytes.len() as u64,
                    bytes.iter().filter(|b| **b == b'\n').count() as u64,
                )]
            };
            forward.push(TreeEdit {
                from: edit.from_byte,
                to: edit.to_byte,
                pieces,
            });
            inverse.insert(
                0,
                TreeEdit {
                    from: edit.from_byte,
                    to: edit.from_byte + bytes.len() as u64,
                    pieces: old_pieces,
                },
            );
        }
        let tree = apply_tree_edits(session.current.tree.clone(), &forward)?;
        let mut candidate = session.current.clone();
        candidate.tree = tree.clone();
        validate_selection(&candidate, transaction.selection_after.as_ref())?;
        let group = session
            .active_group
            .as_ref()
            .filter(|(requested, _)| requested == &transaction.history_group_id)
            .map(|(_, group)| group.clone())
            .unwrap_or_else(|| id("group"));
        let mut templates = session.manifest.inline_templates.clone();
        markdown_templates::map_templates(&mut templates, forward.iter()
            .map(|e| (e.from, e.to, e.pieces.iter().map(Piece::len).sum())), transaction.template_update.is_some());
        if let Some(update) = transaction.template_update {
            for template in update.add {
                if !template.valid_shape() || template.to_byte > candidate.len() {
                    return Err(error("invalid-template", "新增模板的来源范围无效"));
                }
                let (open, close) = template.markers();
                if candidate.read_range(template.from_byte, open.len())? != open.as_bytes()
                    || candidate.read_range(template.close_start_byte, close.len())? != close.as_bytes() {
                    return Err(error("invalid-template", "模板语法与提交正文不一致"));
                }
                templates.push(template);
            }
        }
        markdown_templates::canonicalize(&mut templates);
        if !markdown_templates::valid_set(&templates) { return Err(error("invalid-template", "空模板内容或嵌套关系无效")); }
        let template_change = templates != session.manifest.inline_templates;
        let reviews = session.mapped_reviews(&candidate, &forward)?;
        let record = HistoryRecord {
            reviews: None,
            templates_before: template_change.then(|| session.manifest.inline_templates.clone()),
            templates_after: template_change.then_some(templates),
            previous_event: session.manifest.event,
            group: group.clone(),
            parent_undo: session.manifest.undo,
            previous_redo: session.manifest.redo,
            edits: forward,
            inverse,
            group_entries: vec![],
            selection_before: transaction.selection_before,
            selection_after: transaction.selection_after,
        };
        let changes: Vec<_> = edits.iter().map(|edit| (edit.from_byte, edit.to_byte, edit.inserted_text.len() as u64)).collect();
        let result = if record.edits.is_empty() && !template_change {
            session.manifest.selection = record.selection_after;
            session.status()
        } else {
            let undo = session.manifest.undo;
            let redo = session.manifest.redo;
            let previous_derived = session.manifest.derived;
            session.manifest.derived |= transaction.derived;
            let result = session.publish(
                record,
                tree,
                if transaction.derived {
                    HistoryPointer::Existing(undo)
                } else {
                    HistoryPointer::This
                },
                HistoryPointer::Existing(if transaction.derived { redo } else { None }),
                reviews,
                super::structure_index::Invalidation::merge(None, &changes),
            );
            if result.is_err() {
                session.manifest.derived = previous_derived;
            }
            let result = result?;
            if !transaction.derived {
                session.active_group = Some((transaction.history_group_id, group));
            }
            result
        };
        session.ack.insert(
            transaction.operation_id.clone(),
            (fingerprint, result.clone()),
        );
        if result.revision != transaction.base_revision {
            self.writing_stats.invalidate(&transaction.document_id, false);
            self.structure.edited(&transaction.document_id, result.revision, &changes);
            self.search.invalidate(&transaction.document_id, None);
        }
        session.ack_order.push_back(transaction.operation_id);
        if session.ack_order.len() > 128 {
            if let Some(key) = session.ack_order.pop_front() {
                session.ack.remove(&key);
            }
        }
        Ok(result)
    }
    pub(crate) fn history(
        &self,
        owner: &str,
        document_id: &str,
        revision: u64,
        redo: bool,
    ) -> TextDocumentResult<MarkdownStatus> {
        let handle = self.session(document_id)?;
        let mut session = lock(&handle)?;
        session.owner(owner)?;
        session.ensure_editable()?;
        if revision != session.current.revision {
            return Err(TextDocumentError::revision_conflict(
                revision,
                session.current.revision,
            ));
        }
        session.active_group = None;
        let mut tree = session.current.tree.clone();
        let mut staged_head = session.manifest.event;
        let derived = session.manifest.derived;
        let mut structure_invalidation = None;
        // 每次只读取/写入一个历史批次。最终 marker 发布前所有批次都不可见。
        let mut stage = |session: &mut Session, edits: Vec<TreeEdit>| -> TextDocumentResult<()> {
            for edit in &edits {
                structure_invalidation = super::structure_index::Invalidation::merge(structure_invalidation,
                    &[(edit.from, edit.to, edit.pieces.iter().map(|piece| piece.len()).sum())]);
            }
            tree = apply_tree_edits(tree.clone(), &edits)?;
            let record = HistoryRecord {
                reviews: None,
                templates_before: None,
            templates_after: None,
                previous_event: staged_head, group: if redo { "redo" } else { "undo" }.into(),
                parent_undo: session.manifest.undo, previous_redo: session.manifest.redo,
                edits, inverse: vec![], group_entries: vec![], selection_before: None, selection_after: None,
            };
            staged_head = Some(session.history.append_staged(&record)?);
            Ok(())
        };
        let mut templates = session.manifest.inline_templates.clone();
        let (entries, undo, next_redo, selection) = if redo {
            let Some(offset) = session.manifest.redo else { return Ok(session.status()); };
            let record = session.history.read(offset)?;
            let mut selection = session.manifest.selection.clone();
            for entry in record.group_entries.iter().rev() {
                let entry = session.history.read(*entry)?;
                if !derived { stage(&mut session, entry.edits)?; }
                if entry.selection_after.is_some() { selection = entry.selection_after; }
                if let Some(value) = entry.templates_after { templates = value; }
            }
            (record.group_entries.clone(), record.group_entries.first().copied(),
                HistoryPointer::Existing(record.previous_redo), selection)
        } else {
            let Some(mut offset) = session.manifest.undo else { return Ok(session.status()); };
            let group = session.history.read(offset)?.group;
            let mut entries = Vec::new();
            let mut selection = session.manifest.selection.clone();
            let parent = loop {
                let entry = session.history.read(offset)?;
                if !derived { stage(&mut session, entry.inverse)?; }
                if entry.selection_before.is_some() { selection = entry.selection_before; }
                if let Some(value) = entry.templates_before { templates = value; }
                entries.push(offset);
                let parent = entry.parent_undo;
                if let Some(previous) = parent {
                    if session.history.read(previous)?.group == group { offset = previous; continue; }
                }
                break parent;
            };
            (entries, parent, HistoryPointer::This, selection)
        };
        // 派生目录改变旧坐标时按不可变片段恢复，仍分批记录，不物化整个片段数组。
        let target = if redo { entries.first().copied() } else {
            match entries.last() { Some(offset) => session.history.read(*offset)?.previous_event, None => None }
        };
        if derived {
            templates = session.history.templates_at(target)?;
            let base_length = session.manifest.body_length();
            let restored = session.history.replay(PieceTree::from_original(base_length), target)?;
            let current_length = session.current.len();
            stage(&mut session, vec![TreeEdit { from: 0, to: current_length, pieces: vec![] }])?;
            let mut position = 0;
            let mut batch = Vec::new();
            while position < restored.len() {
                let (piece, _) = restored.piece_at(position).ok_or_else(|| error("history-corrupt", "恢复片段缺失"))?;
                batch.push(TreeEdit { from: position, to: position, pieces: vec![piece.clone()] });
                position += piece.len();
                if batch.len() == 2048 { stage(&mut session, std::mem::take(&mut batch))?; }
            }
            if !batch.is_empty() { stage(&mut session, batch)?; }
        }
        drop(stage);
        let refs = match target {
            Some(offset) => session.history.read(offset)?.reviews,
            None => session.manifest.review_index.initial,
        };
        let mut restored = session.current.clone();
        restored.tree = tree.clone();
        let reviews = review::load(&restored, &refs)?;
        let record = HistoryRecord {
            reviews: None,
            templates_before: Some(session.manifest.inline_templates.clone()),
            templates_after: Some(templates),
            previous_event: staged_head, group: if redo { "redo" } else { "undo" }.into(),
            parent_undo: session.manifest.undo, previous_redo: session.manifest.redo,
            edits: vec![], inverse: vec![], group_entries: entries,
            selection_before: session.manifest.selection.clone(), selection_after: selection,
        };
        let result = session.publish(record, tree, HistoryPointer::Existing(undo), next_redo, reviews, structure_invalidation)?;
        self.writing_stats.invalidate(document_id, false);
        if let Some(change) = structure_invalidation {
            self.structure.edited(document_id, result.revision, &[(change.from, change.to, (change.to - change.from).saturating_add_signed(change.delta))]);
        } else { self.structure.edited(document_id, result.revision, &[]); }
        self.search.invalidate(document_id, None);
        Ok(result)
    }
    pub(crate) fn capture(
        &self,
        owner: &str,
        document_id: &str,
    ) -> TextDocumentResult<SnapshotHandle> {
        self.capture_version(owner, document_id, false, false)
    }
    pub(crate) fn capture_original(
        &self,
        owner: &str,
        document_id: &str,
    ) -> TextDocumentResult<SnapshotHandle> {
        self.capture_version(owner, document_id, true, false)
    }
    /// 只收集仍有显式来源的空模板，不扫描或猜测用户手写的 Markdown。
    pub(crate) fn empty_template_ranges(&self, owner: &str, document_id: &str, revision: u64) -> TextDocumentResult<Vec<std::ops::Range<u64>>> {
        let handle = self.session(document_id)?;
        let session = lock(&handle)?;
        session.owner(owner)?;
        if session.current.revision != revision {
            return Err(TextDocumentError::revision_conflict(revision, session.current.revision));
        }
        // valid_set 保证来源仍有效的模板只含其它空模板；输入过正文的模板已失去来源。
        let mut templates = session.manifest.inline_templates.iter().collect::<Vec<_>>();
        templates.sort_by_key(|t| (t.from_byte, std::cmp::Reverse(t.to_byte)));
        let mut ranges: Vec<std::ops::Range<u64>> = Vec::new();
        for template in templates {
            if ranges.last().is_some_and(|r| template.from_byte >= r.start && template.to_byte <= r.end) { continue; }
            ranges.push(template.from_byte..template.to_byte);
        }
        Ok(ranges)
    }
    /// 保存点与撤销分组在同一会话锁内分界，后续输入不能并入保存前的组。
    pub(crate) fn capture_for_save(&self, owner: &str, document_id: &str) -> TextDocumentResult<SnapshotHandle> {
        self.capture_version(owner, document_id, false, true)
    }
    fn capture_version(
        &self,
        owner: &str,
        document_id: &str,
        original: bool,
        end_history_group: bool,
    ) -> TextDocumentResult<SnapshotHandle> {
        let session = self.session(document_id)?;
        let mut session = lock(&session)?;
        session.owner(owner)?;
        let mut content = session.current.clone();
        if original {
            content.tree = PieceTree::from_original(session.manifest.body_length());
            content.revision = 0;
        }
        let snapshot_id = id("snapshot");
        let review_refs = if original { &session.manifest.review_index.initial } else { &session.manifest.review_index.current };
        let reviews = if original { review::load(&content, review_refs)? } else { session.reviews.clone() };
        let handle = SnapshotHandle {
            reviews: reviews.clone(),
            snapshot_id: snapshot_id.clone(),
            document_id: document_id.into(),
            revision: content.revision,
            byte_length: content.len(),
        };
        lock(&self.snapshots)?.insert(
            snapshot_id,
            CapturedSnapshot {
                reviews,
                review_refs: *review_refs,
                document_id: document_id.into(),
                content,
                root: session.root.clone(),
                source_map: session.manifest.source_map.clone(),
            },
        );
        if end_history_group { session.active_group = None; }
        Ok(handle)
    }
    pub(crate) fn read_snapshot(
        &self,
        owner: &str,
        snapshot_id: &str,
        from: u64,
        to: u64,
    ) -> TextDocumentResult<MarkdownWindow> {
        let snapshot = lock(&self.snapshots)?
            .get(snapshot_id)
            .cloned()
            .ok_or_else(|| error("snapshot-released", "文档快照已经释放"))?;
        let handle = self.session(&snapshot.document_id)?;
        let session = lock(&handle)?;
        session.owner(owner)?;
        let result = read_window(&snapshot.document_id, &snapshot.content, from, to);
        drop(snapshot);
        drop(session);
        result
    }
    pub(crate) fn release(&self, owner: &str, snapshot_id: &str) -> TextDocumentResult<()> {
        let document_id = lock(&self.snapshots)?
            .get(snapshot_id)
            .map(|snapshot| snapshot.document_id.clone());
        if let Some(document_id) = document_id {
            self.status(owner, &document_id)?;
        }
        lock(&self.snapshots)?.remove(snapshot_id);
        Ok(())
    }
    pub(crate) fn save(
        &self,
        owner: &str,
        snapshot_id: &str,
        target: PathBuf,
        overwrite_external: bool,
    ) -> TextDocumentResult<MarkdownStatus> {
        self.save_impl(owner, snapshot_id, Some(target), overwrite_external, false, None)
    }

    /// 普通保存在线程获得路径锁后再解析当前路径，以便与文件树重命名并发。
    pub(crate) fn save_current(
        &self,
        owner: &str,
        snapshot_id: &str,
        snapshot_before_save: bool,
    ) -> TextDocumentResult<MarkdownStatus> {
        self.save_impl(owner, snapshot_id, None, false, snapshot_before_save, None)
    }

    fn save_impl(
        &self,
        owner: &str,
        snapshot_id: &str,
        target: Option<PathBuf>,
        overwrite_external: bool,
        snapshot_before_save: bool,
        external: Option<&ExternalChange>,
    ) -> TextDocumentResult<MarkdownStatus> {
        let _path_operation = lock(&self.path_operations)?;
        let snapshot = lock(&self.snapshots)?
            .get(snapshot_id)
            .cloned()
            .ok_or_else(|| error("snapshot-released", "文档快照已经释放"))?;
        let handle = self.session(&snapshot.document_id)?;
        let follow_current = target.is_none();
        let target = match target {
            Some(target) => target,
            None => {
                let session = lock(&handle)?;
                session.owner(owner)?;
                session.manifest.path.clone().ok_or_else(|| error("invalid-save-path", "文档尚未指定保存路径"))?
            }
        };
        let target = crate::webdav::document_path(&target);
        let remote = crate::webdav::is_remote(&target);
        let mirror = if remote { Some(crate::webdav::offline::Offline::for_path(&target)?) } else { None };
        let _location = remote.then(|| crate::webdav::offline::LOCATION.read().unwrap());
        let _disk = remote.then(|| crate::webdav::offline::DISK.lock().unwrap());
        let paths::DocumentPath { path: target, open_alias } = self.save_target_path(&target)?;
        let disk_path = if remote { crate::webdav::offline::local_path(&target)? } else { target.clone() };
        let registered_target = open_alias.as_ref().unwrap_or(&target);
        let sessions: Vec<_> = lock(&self.sessions)?.values().cloned().collect();
        for other in sessions {
            let other = lock(&other)?;
            if other.manifest.document_id != snapshot.document_id
                && other.manifest.path.as_ref() == Some(registered_target)
            {
                return Err(error("target-in-use", "目标文件正在另一个文档会话中编辑"));
            }
        }
        let gate = lock(&handle)?.save_gate.clone();
        let _saving = lock(&gate)?;
        let mut expected = {
            let session = lock(&handle)?;
            session.owner(owner)?;
            rename::settle_pending_rename(&session)?;
            if follow_current || session.manifest.path.as_ref() == Some(registered_target) {
                if session.manifest.legacy_unconfirmed && external.is_none() && !overwrite_external {
                    return Err(error("external-change", "旧草稿的磁盘版本尚未确认，请确认覆盖或另存为新文件"));
                }
                let mut identity = session.manifest.identity.clone();
                if follow_current || open_alias.is_some() {
                    // 同一文件在大小写不敏感卷上的规范化拼写可能与重命名后的路径不同。
                    if let Some(identity) = &mut identity { identity.path = target.to_string_lossy().into_owned(); }
                }
                identity
            } else {
                None
            }
        };
        // 另存为的目标也可能在写临时文件期间被其他程序创建或替换。
        let save_as_target = if !follow_current && external.is_none() && expected.is_none() {
            Some(ExternalChange::capture(&target, snapshot.content.revision, &external::identity(&target)?)?)
        } else { None };
        let observed_target = external.or(save_as_target.as_ref());
        let mut verify = |before_replace: bool| -> TextDocumentResult<()> {
            if let Some(change) = observed_target { change.verify(&target)?; }
            if let Some(expected) = expected.as_mut().filter(|_| !overwrite_external) {
                external::verify_save(self, &handle, &target, expected, before_replace)?;
            }
            Ok(())
        };
        let create=remote && !follow_current && lock(&handle)?.manifest.path.as_ref()!=Some(&target);
        if create {mirror.as_ref().unwrap().require_new_name(&target)?;}
        verify(false)?;
        if snapshot_before_save && disk_path.exists() {
            crate::snapshots::write_snapshot(&disk_path).map_err(|cause| error("snapshot-failed", format!("创建保存前快照失败：{cause}")))?;
        }
        // 编码、保存点和意图均先成功落盘，再碰目标文件。写入失败保留原文和历史。
        let saved_tree = id("saved");
        let pieces = extract_pieces(&snapshot.content.tree, 0, snapshot.content.len())?;
        let bytes =
            serde_json::to_vec(&pieces).map_err(|e| error("save-baseline", e.to_string()))?;
        crate::file_system::write_file_atomically(&snapshot.root.join(&saved_tree), &bytes)
            .map_err(|e| error("save-baseline", e))?;
        let mut pending = PendingSave {
            reviews: snapshot.review_refs.clone(),
            path: target.clone(), saved_tree: saved_tree.clone(), digest: [0; 32],
        };
        // 临时文件只编码一遍。摘要取自实际写出的字节，保存意图仍先于原子替换落盘。
        let failure_code = std::cell::Cell::new("save-failed");
        let record_failure = |cause: TextDocumentError| {
            failure_code.set(cause.code);
            cause.message
        };
        let mut write = |output: &mut File| {
            prepare_snapshot_output(&snapshot, &mut pending, output).map_err(record_failure)
        };
        let mut before_replace = || verify(true).map_err(record_failure);
        if remote {
            crate::webdav::offline::publish(&disk_path, create, |file| {
                write(file).map_err(std::io::Error::other)?;
                before_replace().map_err(std::io::Error::other)
            }).map_err(|e| e.to_string())
        } else if observed_target.is_some_and(|change| change.deleted) {
            write_new_file_atomically_with(&disk_path, write)
        } else {
            write_document_atomically_checked(&disk_path, write, before_replace)
        }.map_err(|e| error(failure_code.get(), e))?;
        let sync_warning = mirror.as_ref().and_then(|mirror| crate::webdav::offline::changed(&mirror.root, &target));
        let identity = Some(BaselineIdentity::read(&target)?);
        let mut session = lock(&handle)?;
        session.owner(owner)?;
        let mut manifest = session.manifest.clone();
        manifest.path = Some(target);
        manifest.identity = identity;
        manifest.legacy_unconfirmed = false;
        manifest.review_index.saved = snapshot.review_refs;
        let old_saved_tree = manifest.saved_tree.replace(saved_tree);
        let persisted = session.persist(&manifest);
        session.manifest = manifest;
        session.saved = snapshot.content;
        session.saved_digest = Some(pending.digest);
        session.saved_reviews = snapshot.reviews;
        session.body_dirty = !snapshots_equal(&session.current, &session.saved)?;
        session.dirty = session.body_dirty || session.reviews.items != session.saved_reviews.items;
        session.persistence_warning = match persisted {
            Ok(()) => fs::remove_file(session.root.join("pending-save.json"))
                .err()
                .map(|e| format!("文件已保存，保存意图清理待重试：{e}")),
            Err(e) => Some(format!("文件已完整保存，保存点将从持久化意图恢复：{e}")),
        };
        if session.persistence_warning.is_none() {
            if let Some(old) = old_saved_tree {
                if let Err(error) = fs::remove_file(session.root.join(old)) {
                    crate::app_logger::warn(
                        "MarkdownDocument",
                        &format!("清理已替换保存点失败：{error}"),
                    );
                }
            }
        }
        if let Some(warning)=sync_warning {session.persistence_warning.get_or_insert(warning);}
        Ok(session.status())
    }
    pub(crate) fn transfer_owner(
        &self,
        document_id: &str,
        source: &str,
        target: &str,
    ) -> TextDocumentResult<()> {
        let handle = self.session(document_id)?;
        let gate = lock(&handle)?.save_gate.clone();
        let _saving = lock(&gate)?;
        let mut session = lock(&handle)?;
        session.owner(source)?;
        if lock(&self.snapshots)?
            .values()
            .any(|snapshot| snapshot.document_id == document_id)
        {
            return Err(error("document-busy", "请先完成文档的快照任务"));
        }
        session.owner = target.into();
        self.release_document_services(&mut session);
        Ok(())
    }
    /// 多文档归属和工作区提交共享同一临界区；持久化失败时全部仍归源窗口。
    pub(crate) fn transfer_owners_with<T>(
        &self,
        document_ids: &[String],
        source: &str,
        target: &str,
        commit: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let mut ids = document_ids.to_vec();
        ids.sort();
        ids.dedup();
        let ownership = ids.into_iter().map(|document_id| (SessionMember {
            document_id, owner: source.to_owned(), revision: None,
        }, target.to_owned())).collect();
        self.transfer_documents_with(ownership, commit)
    }

    /// 原生工作区按文档隔离查询。按同一顺序锁住所有成员，提交前保留全部原 owner。
    pub(crate) fn transfer_documents_with<T>(
        &self,
        mut ownership: Vec<(SessionMember, String)>,
        commit: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        ownership.sort_by(|a, b| a.0.document_id.cmp(&b.0.document_id));
        if ownership.windows(2).any(|pair| pair[0].0.document_id == pair[1].0.document_id) {
            return Err("移交包含重复文档".into());
        }
        let handles = ownership.iter().map(|(member, _)| self.session(&member.document_id).map_err(|e| e.message))
            .collect::<Result<Vec<_>, _>>()?;
        let gates = handles
            .iter()
            .map(|handle| {
                lock(handle)
                    .map(|s| s.save_gate.clone())
                    .map_err(|e| e.message)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let _saving = gates
            .iter()
            .map(|gate| lock(gate).map_err(|e| e.message))
            .collect::<Result<Vec<_>, _>>()?;
        let mut sessions = handles
            .iter()
            .map(|handle| lock(handle).map_err(|e| e.message))
            .collect::<Result<Vec<_>, _>>()?;
        for (session, (member, _)) in sessions.iter().zip(&ownership) {
            member.validate(session).map_err(|e| e.message)?;
        }
        if lock(&self.snapshots)
            .map_err(|e| e.message)?
            .values()
            .any(|snapshot| ownership.iter().any(|(member, _)| member.document_id == snapshot.document_id))
        {
            return Err("请先完成文档快照任务再移交".into());
        }
        let result = commit()?;
        for (session, (_, target)) in sessions.iter_mut().zip(ownership) {
            session.owner = target;
            self.release_document_services(session);
        }
        Ok(result)
    }
    /// 保持快照保护门禁，并为生命周期故障提供有界诊断。
    fn require_released_snapshots(&self, document_id: &str, operation: &str, message: &str) -> TextDocumentResult<()> {
        let snapshots = lock(&self.snapshots)?;
        let count = snapshots.values().filter(|snapshot| snapshot.document_id == document_id).count();
        if count == 0 { return Ok(()); }
        // 仅故障时记录有界句柄与修订，不记录路径或正文；区分旧索引残留与当前任务占用。
        let retained: Vec<_> = snapshots.iter()
            .filter(|(_, snapshot)| snapshot.document_id == document_id)
            .take(8)
            .map(|(id, snapshot)| format!("{}@{}", id, snapshot.content.revision))
            .collect();
        crate::app_logger::warn("MarkdownSnapshot", &format!(
            "operation={operation} documentId={document_id} activeSnapshots={count} retained={}", retained.join(",")
        ));
        Err(error("document-busy", message))
    }
    fn release_document_services(&self, session: &mut Session) {
        session.index_owner = None;
        let document = &session.manifest.document_id;
        self.writing_stats.invalidate(document, true);
        self.structure.invalidate(document, true);
        self.search.invalidate(document, None);
    }

    /// 释放本窗口的内存映射，但保留恢复资料。已移交的会话由目标窗口继续持有。
    pub(crate) fn detach(&self, owner: &str, document_id: &str) -> TextDocumentResult<()> {
        let Some(handle) = lock(&self.sessions)?.get(document_id).cloned() else {
            return Ok(());
        };
        let gate = lock(&handle)?.save_gate.clone();
        let _saving = lock(&gate)?;
        {
            let mut session = lock(&handle)?;
            if session.owner != owner {
                return Ok(());
            }
            self.require_released_snapshots(document_id, "detach", "文档仍有正在使用的完整快照")?;
            session.closed = true;
            self.release_document_services(&mut session);
        }
        lock(&self.sessions)?.remove(document_id);
        Ok(())
    }
    /// WebView 已销毁，前端不再有机会释放快照。等保存结束后释放该窗口资源，保留磁盘恢复资料。
    pub(crate) fn detach_owner(&self, owner: &str) -> TextDocumentResult<()> {
        self.writing_stats.cancel(owner, None);
        self.search.cancel_owner(owner);
        let _path_operation = lock(&self.path_operations)?;
        let handles: Vec<_> = lock(&self.sessions)?.values().cloned().collect();
        for handle in handles {
            let gate = lock(&handle)?.save_gate.clone();
            let _saving = lock(&gate)?;
            let mut session = lock(&handle)?;
            // 交接提交与这里使用同一会话锁，销毁源窗口不会释放已经交给目标的正文。
            if session.owner != owner || session.closed {
                continue;
            }
            session.closed = true;
            let document_id = session.manifest.document_id.clone();
            self.release_document_services(&mut session);
            lock(&self.snapshots)?.retain(|_, snapshot| snapshot.document_id != document_id);
            lock(&self.sessions)?.remove(&document_id);
        }
        Ok(())
    }
    /// 组合成员全部通过归属、快照和保存校验后才共同释放，避免部分关闭。
    pub(crate) fn close_many(&self, owner: &str, documents: Vec<(String, bool)>) -> TextDocumentResult<()> {
        self.close_documents(documents.into_iter().map(|(document_id, discard)| (SessionMember { document_id, owner: owner.to_owned(), revision: None },
            if discard { CloseDisposition::Discard } else { CloseDisposition::Clean })).collect(), || Ok(())).map(|_| ())
    }
    pub(crate) fn close_documents(
        &self,
        mut documents: Vec<(SessionMember, CloseDisposition)>,
        before_release: impl FnOnce() -> Result<(), String>,
    ) -> TextDocumentResult<Vec<RecoveryCandidate>> {
        documents.sort_by(|left, right| left.0.document_id.cmp(&right.0.document_id));
        if documents.windows(2).any(|pair| pair[0].0.document_id == pair[1].0.document_id) {
            return Err(error("invalid-close-group", "组合关闭包含重复文档"));
        }
        let _paths = lock(&self.path_operations)?;
        let handles = documents.iter().map(|(member, _)| self.session(&member.document_id)).collect::<TextDocumentResult<Vec<_>>>()?;
        let gates = handles.iter().map(|handle| Ok(lock(handle)?.save_gate.clone())).collect::<TextDocumentResult<Vec<_>>>()?;
        let _saving = gates.iter().map(|gate| lock(gate)).collect::<TextDocumentResult<Vec<_>>>()?;
        let mut sessions = handles.iter().map(|handle| lock(handle)).collect::<TextDocumentResult<Vec<_>>>()?;
        let mut kept = Vec::new();
        for ((member, decision), session) in documents.iter().zip(sessions.iter()) {
            member.validate(session)?;
            self.require_released_snapshots(&member.document_id, "close-many", "组合文档仍有正在使用的完整快照")?;
            match decision {
                CloseDisposition::Clean if session.dirty => return Err(error("unsaved-document", "文档尚有未保存内容")),
                CloseDisposition::KeepDraft => {
                    if !session.dirty || session.manifest.event.is_none() {
                        return Err(error("draft-changed", "草稿状态已改变，请重新关闭窗口"));
                    }
                    kept.push(RecoveryCandidate::kept(&self.root, &session.manifest));
                }
                _ => {}
            }
        }
        let mut registry = lock(&self.sessions)?;
        // 先确认整组修订，再持久化布局。任一检查或写入失败时所有标签仍可编辑。
        before_release().map_err(|cause| error("close-layout", cause))?;
        for ((member, decision), session) in documents.iter().zip(&mut sessions) {
            session.closed = true;
            session.cleanup.remove = *decision != CloseDisposition::KeepDraft;
            self.release_document_services(session);
            registry.remove(&member.document_id);
        }
        Ok(kept)
    }

    pub(crate) fn close(
        &self,
        owner: &str,
        document_id: &str,
        discard: bool,
    ) -> TextDocumentResult<()> {
        let session = self.session(document_id)?;
        let gate = lock(&session)?.save_gate.clone();
        let _saving = lock(&gate)?;
        {
            let mut session = lock(&session)?;
            session.owner(owner)?;
            self.require_released_snapshots(document_id, "close", "文档仍有正在使用的完整快照")?;
            if session.dirty && !discard {
                return Err(error("unsaved-document", "文档尚有未保存内容"));
            }
            session.closed = true;
            session.cleanup.remove = true;
            self.release_document_services(&mut session);
        }
        lock(&self.sessions)?.remove(document_id);
        drop(session);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn close_group_keeps_every_member_when_a_snapshot_is_busy() {
        let (root, manager) = fixture();
        let first = manager.open("main", None, Some("first".into())).unwrap();
        let second = manager.open("main", None, Some("second".into())).unwrap();
        let snapshot = manager.capture("main", &second.document_id).unwrap();
        let group = vec![(first.document_id.clone(), true), (second.document_id.clone(), true)];
        assert!(manager.close_many("main", group.clone()).is_err());
        assert!(manager.status("main", &first.document_id).is_ok());
        assert!(manager.status("main", &second.document_id).is_ok());
        manager.release("main", &snapshot.snapshot_id).unwrap();
        manager.close_many("main", group).unwrap();
        assert!(manager.status("main", &first.document_id).is_err());
        assert!(manager.status("main", &second.document_id).is_err());
        drop(manager); fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn fresh_open_reads_the_new_baseline_and_survives_closing_the_old_session() {
        let (root, manager) = fixture();
        let path = root.join("document.md");
        fs::write(&path, "旧正文").unwrap();
        let old = manager.open("main", Some(path.clone()), None).unwrap();
        let snapshot = manager.capture("main", &old.document_id).unwrap();
        fs::write(&path, "磁盘新正文").unwrap();
        let fresh = manager
            .open_with_policy("main", Some(path.clone()), None, true)
            .unwrap();
        assert_ne!(fresh.document_id, old.document_id);
        assert_eq!(content(&manager, &old), "旧正文");
        assert_eq!(content(&manager, &fresh), "磁盘新正文");
        assert!(manager
            .open_with_policy("other", Some(path), None, true)
            .is_err());
        manager.release("main", &snapshot.snapshot_id).unwrap();
        manager.close("main", &old.document_id, true).unwrap();
        manager.detach("main", &fresh.document_id).unwrap();
        let recovered = manager.recover("main", &fresh.document_id).unwrap();
        assert_eq!(content(&manager, &recovered), "磁盘新正文");
        manager.close("main", &fresh.document_id, true).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn only_an_absent_recovery_directory_is_classified_as_missing() {
        let (root, manager) = fixture();
        assert_eq!(
            manager.recover("main", "md-missing").unwrap_err().code,
            "recovery-missing"
        );
        let damaged = manager.root.join("md-damaged");
        fs::create_dir_all(&damaged).unwrap();
        assert_eq!(
            manager.recover("main", "md-damaged").unwrap_err().code,
            "io-error"
        );
        fs::write(damaged.join("manifest.json"), "invalid").unwrap();
        assert_eq!(
            manager.recover("main", "md-damaged").unwrap_err().code,
            "recovery-corrupt"
        );
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn detaching_releases_memory_without_deleting_recovery_or_the_new_owner() {
        let (root, manager) = fixture();
        let initial = manager.open("main", None, Some("original".into())).unwrap();
        let edited = edit(&manager, &initial, "one", "one", 0, 0, "new ");
        manager.detach("main", &edited.document_id).unwrap();
        assert!(manager.status("main", &edited.document_id).is_err());
        let recovered = manager.recover("main", &edited.document_id).unwrap();
        assert_eq!(content(&manager, &recovered), "new original");
        assert!(recovered.dirty);
        manager
            .transfer_owner(&edited.document_id, "main", "target")
            .unwrap();
        manager.detach("main", &edited.document_id).unwrap();
        assert!(manager.status("target", &edited.document_id).is_ok());
        manager.close("target", &edited.document_id, true).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn destroyed_window_releases_snapshots_and_preserves_recovery_and_transferred_documents() {
        let (root, manager) = fixture();
        let initial = manager.open("main", None, Some("original".into())).unwrap();
        let edited = edit(&manager, &initial, "one", "one", 0, 0, "new ");
        let orphaned = manager.capture("main", &edited.document_id).unwrap();
        let moved = manager.open("main", None, Some("target".into())).unwrap();
        manager
            .transfer_owner(&moved.document_id, "main", "target")
            .unwrap();
        let retained = manager.capture("target", &moved.document_id).unwrap();

        manager.detach_owner("main").unwrap();
        assert!(manager
            .read_snapshot("main", &orphaned.snapshot_id, 0, orphaned.byte_length)
            .is_err());
        assert_eq!(
            manager
                .read_snapshot("target", &retained.snapshot_id, 0, retained.byte_length)
                .unwrap()
                .text,
            "target"
        );
        let restored = manager.recover("replacement", &edited.document_id).unwrap();
        assert!(restored.dirty);
        assert_eq!(
            manager
                .read_window(
                    "replacement",
                    &restored.document_id,
                    restored.revision,
                    0,
                    restored.byte_length
                )
                .unwrap()
                .text,
            "new original"
        );
        manager
            .close("replacement", &restored.document_id, true)
            .unwrap();
        manager.release("target", &retained.snapshot_id).unwrap();
        manager.close("target", &moved.document_id, true).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn derived_edits_do_not_add_history_or_break_later_undo_redo() {
        let (root, manager) = fixture();
        let initial = manager
            .open("main", None, Some("toc\n# A\nbody".into()))
            .unwrap();
        let title = edit(&manager, &initial, "title", "title", 6, 7, "B");
        let derived = manager
            .apply(
                "main",
                MarkdownTransaction {
                    template_update: None,
                    derived: true,
                    document_id: title.document_id.clone(),
                    base_revision: title.revision,
                    operation_id: "toc".into(),
                    history_group_id: "toc".into(),
                    edits: vec![MarkdownEdit {
                        from_byte: 0,
                        to_byte: 3,
                        inserted_text: "long toc".into(),
                    }],
                    selection_before: None,
                    selection_after: None,
                },
            )
            .unwrap();
        let body = edit(
            &manager,
            &derived,
            "body",
            "body",
            derived.byte_length,
            derived.byte_length,
            "!",
        );
        let undo_body = manager
            .history("main", &body.document_id, body.revision, false)
            .unwrap();
        assert_eq!(content(&manager, &undo_body), "long toc\n# B\nbody");
        let undo_title = manager
            .history("main", &body.document_id, undo_body.revision, false)
            .unwrap();
        assert_eq!(content(&manager, &undo_title), "toc\n# A\nbody");
        assert!(!undo_title.dirty);
        let redo_title = manager
            .history("main", &body.document_id, undo_title.revision, true)
            .unwrap();
        assert_eq!(content(&manager, &redo_title), "toc\n# B\nbody");
        let redo_body = manager
            .history("main", &body.document_id, redo_title.revision, true)
            .unwrap();
        assert_eq!(content(&manager, &redo_body), "long toc\n# B\nbody!");
        manager.close("main", &body.document_id, true).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn batch_handoff_keeps_all_owners_on_failure_and_preserves_history_on_commit() {
        let (root, manager) = fixture();
        let first = manager.open("main", None, Some("one".into())).unwrap();
        let first = edit(&manager, &first, "one", "one", 0, 0, "new ");
        let second = manager.open("main", None, Some("two".into())).unwrap();
        let ids = vec![first.document_id.clone(), second.document_id.clone()];
        assert!(manager
            .transfer_owners_with::<()>(&ids, "main", "target", || Err("persistence failed".into()))
            .is_err());
        assert!(manager.status("main", &first.document_id).is_ok());
        assert!(manager.status("main", &second.document_id).is_ok());
        let snapshot = manager.capture("main", &first.document_id).unwrap();
        let mut committed = false;
        assert!(manager
            .transfer_owners_with(&ids, "main", "target", || {
                committed = true;
                Ok(())
            })
            .is_err());
        assert!(!committed);
        manager.release("main", &snapshot.snapshot_id).unwrap();
        manager
            .transfer_owners_with(&ids, "main", "target", || Ok(()))
            .unwrap();
        assert!(manager.status("main", &first.document_id).is_err());
        let undone = manager
            .history("target", &first.document_id, first.revision, false)
            .unwrap();
        assert!(!undone.dirty);
        assert!(manager.status("target", &second.document_id).is_ok());
        for id in ids {
            manager.close("target", &id, true).unwrap();
        }
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovers_saved_baseline_if_manifest_publication_fails_after_atomic_replace() {
        let (root, manager) = fixture();
        let status = manager.open("main", None, Some("原文".into())).unwrap();
        let changed = edit(&manager, &status, "one", "one", 0, 0, "前");
        let snapshot = manager.capture("main", &status.document_id).unwrap();
        let current = edit(
            &manager,
            &changed,
            "two",
            "two",
            changed.byte_length,
            changed.byte_length,
            "后",
        );
        let session_root = root.join("sessions").join(&status.document_id);
        let manifest_path = session_root.join("manifest.json");
        let manifest_bytes = fs::read(&manifest_path).unwrap();
        fs::remove_file(&manifest_path).unwrap();
        fs::create_dir(&manifest_path).unwrap();
        let target = root.join("saved.md");
        let saved = manager
            .save("main", &snapshot.snapshot_id, target.clone(), false)
            .unwrap();
        assert!(saved.persistence_warning.is_some());
        assert!(saved.dirty);
        assert_eq!(fs::read_to_string(&target).unwrap(), "前原文");
        manager.release("main", &snapshot.snapshot_id).unwrap();
        fs::remove_dir(&manifest_path).unwrap();
        fs::write(&manifest_path, manifest_bytes).unwrap();
        drop(manager);
        let restored = MarkdownDocumentSessionManager::new(root.join("sessions")).unwrap();
        let recovered = restored.recover("main", &status.document_id).unwrap();
        assert!(recovered.dirty);
        assert_eq!(recovered.revision, current.revision);
        assert_eq!(
            restored
                .read_window(
                    "main",
                    &status.document_id,
                    recovered.revision,
                    0,
                    recovered.byte_length
                )
                .unwrap()
                .text,
            "前原文后"
        );
        assert!(!session_root.join("pending-save.json").exists());
        restored.close("main", &status.document_id, true).unwrap();
        drop(restored);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn new_unicode_text_keeps_a_leading_bom_character_as_content() {
        let (root, manager) = fixture();
        let status = manager
            .open("main", None, Some("\u{feff}正文".into()))
            .unwrap();
        assert_eq!(status.encoding, MarkdownEncoding::Utf8);
        assert_eq!(
            manager
                .read_window("main", &status.document_id, 0, 0, status.byte_length)
                .unwrap()
                .text,
            "\u{feff}正文"
        );
        manager.close("main", &status.document_id, false).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn issue239_title_preview_reads_the_kept_revision_without_adopting_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let manager = MarkdownDocumentSessionManager::new(dir.path().join("sessions")).unwrap();
        let draft = manager.open("main", None, Some(String::new())).unwrap();
        let first = edit(&manager, &draft, "one", "a", 0, 0, "旧标题\n\n正文");
        let last = edit(&manager, &first, "two", "b", 0, 3, "新");
        let member = SessionMember {
            document_id: last.document_id.clone(), owner: "main".into(), revision: Some(last.revision),
        };
        let mut kept = manager.close_documents(vec![(member, CloseDisposition::KeepDraft)], || Ok(())).unwrap();
        let candidate = kept.pop().unwrap();
        assert_eq!(candidate.revision, last.revision);
        assert!(candidate.untitled_prefix(4096, &true.into()).is_none());
        assert_eq!(candidate.untitled_prefix(9, &false.into()).unwrap(), "新标题".as_bytes());
        assert_eq!(candidate.untitled_prefix(4096, &false.into()).unwrap(), "新标题\n\n正文".as_bytes());
        assert!(manager.session(&last.document_id).is_err());
        assert_eq!(manager.adopt_recovery("main", &candidate, false, || false).unwrap().revision, last.revision);
        manager.close("main", &last.document_id, true).unwrap();
    }

    fn fixture() -> (PathBuf, MarkdownDocumentSessionManager) {
        let root = std::env::temp_dir().join(id("nomo-markdown"));
        fs::create_dir_all(&root).unwrap();
        let manager = MarkdownDocumentSessionManager::new(root.join("sessions")).unwrap();
        assert!(!root.join("sessions").exists());
        (root, manager)
    }
    fn edit(
        manager: &MarkdownDocumentSessionManager,
        status: &MarkdownStatus,
        operation: &str,
        group: &str,
        from: u64,
        to: u64,
        text: &str,
    ) -> MarkdownStatus {
        manager
            .apply(
                "main",
                MarkdownTransaction {
                    template_update: None,
                    derived: false,
                    document_id: status.document_id.clone(),
                    base_revision: status.revision,
                    operation_id: operation.into(),
                    history_group_id: group.into(),
                    edits: vec![MarkdownEdit {
                        from_byte: from,
                        to_byte: to,
                        inserted_text: text.into(),
                    }],
                    selection_before: None,
                    selection_after: None,
                },
            )
            .unwrap()
    }
    fn content(manager: &MarkdownDocumentSessionManager, status: &MarkdownStatus) -> String {
        manager
            .read_window(
                "main",
                &status.document_id,
                status.revision,
                0,
                status.byte_length,
            )
            .unwrap()
            .text
    }
    #[test]
    fn review_history_shares_the_body_revision_and_round_trips_after_save() {
        use crate::reviews::{Change, Target};
        let (root, manager) = fixture();
        let path = root.join("review.md");
        let body = "# 讨论\r\n\r\n下周五交付 🚲\r\n\r\n<!-- 普通注释 -->\r\n";
        fs::write(&path, body).unwrap();
        let opened = manager.open("main", Some(path.clone()), None).unwrap();
        let doc = opened.document_id.clone();
        let start = body.find("下周").unwrap() as u64;
        let target = Target { document: doc.clone(), revision: 0, range: start..start+9, paragraph: false };
        let change = |revision, change| manager.change_review("main", &doc, revision, change, MarkdownSelection::default());
        let book = |revision| manager.review_book("main", &doc, revision).unwrap();
        let added = change(0, Change::Add(target.clone(), "确认时间 --> 🙂".into())).unwrap();
        let note = book(added.revision).items[0].clone();
        assert!(added.dirty && !added.body_dirty && added.can_undo && added.has_reviews);
        assert_eq!(note.quote, "下周五");
        assert_eq!(content(&manager, &added), body);
        assert!(change(added.revision, Change::Add(target, "旧选区".into())).is_err());
        let undo = manager.history("main", &doc, added.revision, false).unwrap();
        assert!(!undo.dirty && book(undo.revision).items.is_empty());
        let redo = manager.history("main", &doc, undo.revision, true).unwrap();
        assert_eq!(book(redo.revision).items, [note.clone()]);
        let frozen = manager.capture_for_save("main", &doc).unwrap();
        let changed = change(redo.revision, Change::Edit(note.id.clone(), "新意见".into())).unwrap();
        let saved = manager.save("main", &frozen.snapshot_id, path.clone(), false).unwrap();
        assert!(saved.dirty);
        assert_eq!(frozen.reviews.items, [note.clone()]);
        let file = fs::read_to_string(&path).unwrap();
        assert!(file.starts_with(body));
        let tail = &file[body.len()..];
        assert!(tail.contains("[nomo-") && !tail.contains("<!--"));
        assert!(!tail.contains("下周五") && !tail.contains("讨论") && !tail.contains("交付"));
        assert_eq!(Book::parse(&file).items, [note.clone()]);
        manager.release("main", &frozen.snapshot_id).unwrap();
        let resolved = change(changed.revision, Change::Resolve(note.id.clone(), true)).unwrap();
        assert!(book(resolved.revision).items[0].resolved);
        let prefix = edit(&manager, &resolved, "before", "type", 0, 0, "🙂");
        let inside = edit(&manager, &prefix, "inside", "type", start+10, start+13, "六");
        assert!(inside.body_dirty);
        assert_eq!(book(inside.revision).items[0].quote, "下周六");
        assert_eq!(book(inside.revision).items[0].from, start + 4);
        let undo = manager.history("main", &doc, inside.revision, false).unwrap();
        assert_eq!(content(&manager, &undo), body);
        assert_eq!(book(undo.revision).items[0].quote, "下周五");
        let shorter = edit(&manager, &undo, "shorten", "shorten", start+6, start+9, "");
        assert_eq!(book(shorter.revision).items[0].quote, "下周");
        let undo = manager.history("main", &doc, shorter.revision, false).unwrap();
        assert_eq!(book(undo.revision).items[0].quote, "下周五");
        let deleted = edit(&manager, &undo, "remove", "remove", start, start+9, "");
        assert!(book(deleted.revision).items[0].detached);
        let attach = Target { document: doc.clone(), revision: deleted.revision, range: start..start+6, paragraph: false };
        let linked = change(deleted.revision, Change::Reattach(note.id.clone(), attach)).unwrap();
        assert_eq!(book(linked.revision).items[0].quote, "交付");
        assert_eq!(book(linked.revision).items[0].body, "新意见");
        manager.detach("main", &doc).unwrap();
        let recovered = manager.recover("main", &doc).unwrap();
        assert!(recovered.dirty && book(recovered.revision).items[0].resolved);
        manager.close("main", &doc, true).unwrap();
        let reopened = manager.open("main", Some(path.clone()), None).unwrap();
        assert_eq!(content(&manager, &reopened), body);
        let book = manager.review_book("main", &reopened.document_id, 0).unwrap();
        assert_eq!(book.items, [note.clone()]);
        let deleted = manager.change_review("main", &reopened.document_id, 0, Change::Delete(note.id.clone()), MarkdownSelection::default()).unwrap();
        let restored = manager.history("main", &reopened.document_id, deleted.revision, false).unwrap();
        assert!(!restored.dirty);
        let deleted = manager.history("main", &reopened.document_id, restored.revision, true).unwrap();
        let snap = manager.capture_for_save("main", &deleted.document_id).unwrap();
        manager.save("main", &snap.snapshot_id, path.clone(), false).unwrap();
        manager.release("main", &snap.snapshot_id).unwrap();
        assert_eq!(fs::read(path).unwrap(), body.as_bytes());
        manager.close("main", &reopened.document_id, false).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn review_deleted_source_keeps_only_the_note_across_recovery_and_reopen() {
        use crate::reviews::{Change, Target};
        let (root, manager) = fixture();
        let path = root.join("detached.md");
        let body = "内部前文：原定周一。内部后文";
        fs::write(&path, body).unwrap();
        let doc = manager.open("main", Some(path.clone()), None).unwrap().document_id;
        let at = body.find("原定周一").unwrap() as u64;
        let target = Target { document: doc.clone(), revision: 0, range: at..at + "原定周一".len() as u64, paragraph: false };
        let added = manager.change_review("main", &doc, 0, Change::Add(target, "核对时间".into()), MarkdownSelection::default()).unwrap();
        let read = |status: &MarkdownStatus| manager.review_book("main", &status.document_id, status.revision).unwrap();
        let linked = read(&added);
        let resolved = manager.change_review("main", &doc, added.revision,
            Change::Resolve(linked.items[0].id.clone(), true), MarkdownSelection::default()).unwrap();
        let deleted = edit(&manager, &resolved, "clear", "clear", 0, resolved.byte_length, "");
        let detached = read(&deleted);
        let note = &detached.items[0];
        assert!(note.detached && note.resolved);
        assert!(note.quote.is_empty() && note.prefix.is_empty() && note.suffix.is_empty());
        assert_eq!(note.body, "核对时间");

        let undo = manager.history("main", &doc, deleted.revision, false).unwrap();
        assert_eq!(content(&manager, &undo), body);
        assert_eq!(read(&undo).items[0].quote, "原定周一");
        let redo = manager.history("main", &doc, undo.revision, true).unwrap();
        assert_eq!(read(&redo), detached);
        manager.detach("main", &doc).unwrap();
        // 本例只删正文，追加区应只有批注意见和索引，撤销从原始文件取回正文。
        let history = fs::read_to_string(manager.root.join(&doc).join("added")).unwrap();
        assert!(history.contains("核对时间"));
        for field in ["\"quote\"", "\"prefix\"", "\"suffix\""] { assert!(!history.contains(field)); }
        let recovered = manager.recover("main", &doc).unwrap();
        assert_eq!(read(&recovered), detached);
        let snapshot = manager.capture_for_save("main", &doc).unwrap();
        manager.save("main", &snapshot.snapshot_id, path.clone(), false).unwrap();
        manager.release("main", &snapshot.snapshot_id).unwrap();
        manager.close("main", &doc, false).unwrap();
        let file = fs::read_to_string(&path).unwrap();
        for removed in ["内部前文", "原定周一", "内部后文"] {
            assert!(!history.contains(removed) && !file.contains(removed));
        }
        let reopened = manager.open("main", Some(path.clone()), None).unwrap();
        assert_eq!(content(&manager, &reopened), "");
        assert_eq!(read(&reopened), detached);
        let current = edit(&manager, &reopened, "replace", "replace", 0, 0, "新日期");
        let doc = current.document_id.clone();
        let target = Target { document: doc.clone(), revision: current.revision, range: 0..current.byte_length, paragraph: false };
        let restored = manager.change_review("main", &doc, current.revision, Change::Reattach(note.id.clone(), target), MarkdownSelection::default()).unwrap();
        assert_eq!(read(&restored).items[0].quote, "新日期");
        assert_eq!(read(&restored).items[0].body, note.body);
        manager.close("main", &doc, true).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn review_gbk_keeps_body_bytes_and_handles_unicode_notes() {
        use crate::reviews::{Change, Target};
        let (root, manager) = fixture();
        let path = root.join("gbk-review.md");
        let original = b"# \xd6\xd0\xce\xc4\r\n\r\n";
        fs::write(&path, original).unwrap();
        let opened = manager.open("main", Some(path.clone()), None).unwrap();
        let target = Target { document: opened.document_id.clone(), revision: 0, range: 2..8, paragraph: false };
        let note = "意见🌻";
        manager.set_editing_locked("main", &opened.document_id, true).unwrap();
        let add = || manager.change_review("main", &opened.document_id, 0, Change::Add(target.clone(), note.into()), MarkdownSelection::default());
        assert!(add().is_err());
        manager.set_editing_locked("main", &opened.document_id, false).unwrap();
        add().unwrap();
        let snap = manager.capture_for_save("main", &opened.document_id).unwrap();
        manager.save("main", &snap.snapshot_id, path.clone(), false).unwrap();
        manager.release("main", &snap.snapshot_id).unwrap();
        manager.close("main", &opened.document_id, false).unwrap();
        assert!(fs::read(&path).unwrap().starts_with(original));
        let opened = manager.open("main", Some(path), None).unwrap();
        let book = manager.review_book("main", &opened.document_id, 0).unwrap();
        assert_eq!(book.items[0].body, note);
        assert_eq!(book.items[0].quote, "中文");
        manager.close("main", &opened.document_id, false).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn review_gbk_note_survives_empty_body_and_ambiguous_encoding() {
        use crate::reviews::{Change, Target};
        let (root, manager) = fixture();
        let path = root.join("gbk-only-note.md");
        fs::write(&path, b"\xd6\xd0\xce\xc4").unwrap();
        let opened = manager.open("main", Some(path.clone()), None).unwrap();
        let doc = opened.document_id;
        let target = Target { document: doc.clone(), revision: 0, range: 0..6, paragraph: false };
        // “删”的 GBK 字节 C9 BE 也能被当成 UTF-8。没有其他正文时，解码器会优先尝试 UTF-8。
        let added = manager.change_review("main", &doc, 0, Change::Add(target, "删".into()), MarkdownSelection::default()).unwrap();
        edit(&manager, &added, "clear", "clear", 0, added.byte_length, "");
        let snapshot = manager.capture_for_save("main", &doc).unwrap();
        manager.save("main", &snapshot.snapshot_id, path.clone(), false).unwrap();
        manager.release("main", &snapshot.snapshot_id).unwrap();
        manager.close("main", &doc, false).unwrap();
        let reopened = manager.open("main", Some(path), None).unwrap();
        assert_eq!(content(&manager, &reopened), "");
        let book = manager.review_book("main", &reopened.document_id, 0).unwrap();
        assert_eq!(book.items[0].body, "删");
        assert!(book.items[0].detached);
        manager.close("main", &reopened.document_id, false).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn undo_while_saving_keeps_the_saved_snapshot_and_new_dirty_flag_separate() {
        let (root, manager) = fixture();
        let path = root.join("save-and-undo.md");
        let original = "中文\r\n".repeat(50_000);
        fs::write(&path, &original).unwrap();
        let opened = manager.open("main", Some(path.clone()), None).unwrap();
        let changed = edit(&manager, &opened, "1", "1", 0, 0, "X");
        let snapshot = manager.capture_for_save("main", &changed.document_id).unwrap();
        let undone = manager.history("main", &changed.document_id, changed.revision, false).unwrap();
        assert!(!undone.dirty);
        let saved = manager.save_current("main", &snapshot.snapshot_id, false).unwrap();
        assert!(saved.dirty && saved.can_redo);
        assert_eq!(saved.revision, undone.revision);
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("X{original}"));
        manager.release("main", &snapshot.snapshot_id).unwrap();
        let redone = manager.history("main", &changed.document_id, saved.revision, true).unwrap();
        assert!(!redone.dirty);
        manager.close("main", &changed.document_id, false).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn snapshot_save_preserves_tail_and_later_input_and_recovers_after_restart() {
        let (root, manager) = fixture();
        let path = root.join("document.md");
        let original = "# 中文\r\n\r\n尾部  \n";
        fs::write(&path, original).unwrap();
        let opened = manager.open("main", Some(path.clone()), None).unwrap();
        let changed = edit(&manager, &opened, "1", "1", 2, 2, "新");
        let snapshot = manager.capture("main", &changed.document_id).unwrap();
        let later = edit(
            &manager,
            &changed,
            "2",
            "2",
            changed.byte_length,
            changed.byte_length,
            "later",
        );
        let saved = manager
            .save("main", &snapshot.snapshot_id, path.clone(), false)
            .unwrap();
        assert!(saved.dirty);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# 新中文\r\n\r\n尾部  \n"
        );
        manager.release("main", &snapshot.snapshot_id).unwrap();
        drop(manager);
        let manager = MarkdownDocumentSessionManager::new(root.join("sessions")).unwrap();
        let recovered = manager.recover("main", &later.document_id).unwrap();
        assert_eq!(
            content(&manager, &recovered),
            "# 新中文\r\n\r\n尾部  \nlater"
        );
        assert!(recovered.dirty);
        assert!(!recovered.can_undo);
        manager.close("main", &recovered.document_id, true).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn history_groups_survive_transfer_and_reject_old_window_writes() {
        let (root, manager) = fixture();
        let opened = manager.open("main", None, Some("a中\r\nb".into())).unwrap();
        let first = edit(&manager, &opened, "1", "composition", 1, 4, "中文");
        let second = edit(&manager, &first, "2", "composition", 1, 7, "输入");
        manager
            .transfer_owner(&opened.document_id, "main", "second")
            .unwrap();
        assert!(manager
            .history("main", &opened.document_id, second.revision, false)
            .is_err());
        let undone = manager
            .history("second", &opened.document_id, second.revision, false)
            .unwrap();
        assert!(!undone.dirty);
        assert!(!undone.can_undo);
        let redone = manager
            .history("second", &opened.document_id, undone.revision, true)
            .unwrap();
        assert_eq!(
            manager
                .read_window(
                    "second",
                    &opened.document_id,
                    redone.revision,
                    0,
                    redone.byte_length
                )
                .unwrap()
                .text,
            "a输入\r\nb"
        );
        manager.close("second", &opened.document_id, true).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn gbk_keeps_original_bytes_and_rejects_lossy_save_without_discarding_edits() {
        let (root, manager) = fixture();
        let path = root.join("gbk.md");
        let original = b"# \xd6\xd0\xce\xc4\r\n\r\n";
        fs::write(&path, original).unwrap();
        let opened = manager.open("main", Some(path.clone()), None).unwrap();
        let changed = edit(&manager, &opened, "1", "1", 2, 2, "😀");
        let snapshot = manager.capture("main", &opened.document_id).unwrap();
        assert!(manager
            .save("main", &snapshot.snapshot_id, path.clone(), false)
            .is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        manager.release("main", &snapshot.snapshot_id).unwrap();
        let undone = manager
            .history("main", &opened.document_id, changed.revision, false)
            .unwrap();
        assert!(!undone.dirty);
        let snapshot = manager.capture("main", &opened.document_id).unwrap();
        manager
            .save("main", &snapshot.snapshot_id, path.clone(), false)
            .unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        manager.release("main", &snapshot.snapshot_id).unwrap();
        manager.close("main", &opened.document_id, false).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn untouched_and_undone_sources_round_trip_all_encodings_byte_for_byte() {
        let (root, manager) = fixture();
        let text = "# 标题\r\n\r\n+ 正文  \n+ 未改\r\n\n[id]: <https://example.com> \n\n  ";
        for (index, encoding) in [
            MarkdownEncoding::Utf8,
            MarkdownEncoding::Utf8Bom,
            MarkdownEncoding::Utf16LeBom,
            MarkdownEncoding::Utf16BeBom,
            MarkdownEncoding::Gbk,
        ]
        .into_iter()
        .enumerate()
        {
            let mut original = markdown_codec::bom(encoding).to_vec();
            markdown_codec::write_encoded(text.as_bytes(), &mut original, encoding).unwrap();
            let path = root.join(format!("{index}.md"));
            fs::write(&path, &original).unwrap();
            let opened = manager.open("main", Some(path.clone()), None).unwrap();
            let working = root
                .join("sessions")
                .join(&opened.document_id)
                .join("working");
            assert_eq!(
                working.exists(),
                !matches!(encoding, MarkdownEncoding::Utf8 | MarkdownEncoding::Utf8Bom)
            );
            let snapshot = manager.capture("main", &opened.document_id).unwrap();
            manager
                .save("main", &snapshot.snapshot_id, path.clone(), false)
                .unwrap();
            manager.release("main", &snapshot.snapshot_id).unwrap();
            assert_eq!(fs::read(&path).unwrap(), original);
            let offset = text.find("正文").unwrap() as u64;
            let changed = edit(&manager, &opened, "edit", "typing", offset, offset, "新");
            let snapshot = manager.capture("main", &opened.document_id).unwrap();
            manager
                .save("main", &snapshot.snapshot_id, path.clone(), false)
                .unwrap();
            manager.release("main", &snapshot.snapshot_id).unwrap();
            let mut expected = markdown_codec::bom(encoding).to_vec();
            markdown_codec::write_encoded(
                text.replacen("正文", "新正文", 1).as_bytes(),
                &mut expected,
                encoding,
            )
            .unwrap();
            assert_eq!(fs::read(&path).unwrap(), expected);
            let undone = manager
                .history("main", &opened.document_id, changed.revision, false)
                .unwrap();
            assert!(undone.dirty);
            let snapshot = manager.capture("main", &opened.document_id).unwrap();
            let saved = manager
                .save("main", &snapshot.snapshot_id, path.clone(), false)
                .unwrap();
            assert!(!saved.dirty);
            assert_eq!(fs::read(&path).unwrap(), original);
            manager.release("main", &snapshot.snapshot_id).unwrap();
            manager.close("main", &opened.document_id, false).unwrap();
        }
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn failed_publication_keeps_old_content_and_retry_does_not_replay_orphaned_history() {
        let (root, manager) = fixture();
        let opened = manager.open("main", None, Some("完整尾部".into())).unwrap();
        let manifest = root
            .join("sessions")
            .join(&opened.document_id)
            .join("manifest.json");
        let backup = manifest.with_extension("backup");
        fs::rename(&manifest, &backup).unwrap();
        fs::create_dir(&manifest).unwrap();
        let transaction = MarkdownTransaction {
            template_update: None,
            derived: false,
            document_id: opened.document_id.clone(),
            base_revision: 0,
            operation_id: "same-operation".into(),
            history_group_id: "typing".into(),
            edits: vec![MarkdownEdit {
                from_byte: 0,
                to_byte: 0,
                inserted_text: "新".into(),
            }],
            selection_before: None,
            selection_after: None,
        };
        assert!(manager.apply("main", transaction.clone()).is_err());
        assert_eq!(content(&manager, &opened), "完整尾部");
        fs::remove_dir(&manifest).unwrap();
        fs::rename(backup, manifest).unwrap();
        let changed = manager.apply("main", transaction.clone()).unwrap();
        assert_eq!(
            manager.apply("main", transaction).unwrap().revision,
            changed.revision
        );
        assert_eq!(content(&manager, &changed), "新完整尾部");
        drop(manager);
        let manager = MarkdownDocumentSessionManager::new(root.join("sessions")).unwrap();
        let recovered = manager.recover("main", &opened.document_id).unwrap();
        assert_eq!(content(&manager, &recovered), "新完整尾部");
        manager.close("main", &opened.document_id, true).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn identical_disk_bytes_allow_save_across_metadata_changes_and_recovery() {
        let (root, manager) = fixture();
        let path = root.join("same.md");
        fs::write(&path, b"\xef\xbb\xbfabc\r\n").unwrap();
        let opened = manager.open("main", Some(path.clone()), None).unwrap();
        let doc = &opened.document_id;
        let mut status = opened.clone();
        for (n, letter) in ["X", "Y", "Z"].into_iter().enumerate() {
            if n == 2 {
                manager.detach("main", doc).unwrap();
                status = manager.recover("main", doc).unwrap();
            }
            let changed = edit(&manager, &status, &format!("edit-{n}"), "edit", 0, 1, letter);
            let original = fs::read(&path).unwrap();
            let old = BaselineIdentity::read(&path).unwrap();
            crate::file_system::write_file_atomically(&path, &original).unwrap();
            assert_ne!(old, BaselineIdentity::read(&path).unwrap());
            if n == 0 {
                assert!(manager.external_change("main", doc, None, false).unwrap().is_none());
                let session = manager.session(doc).unwrap();
                let stored = lock(&session).unwrap().manifest.identity.clone().unwrap();
                assert_eq!(stored, BaselineIdentity::read(&path.canonicalize().unwrap()).unwrap());
            }
            let snapshot = manager.capture_for_save("main", doc).unwrap();
            status = manager.save_current("main", &snapshot.snapshot_id, false).unwrap();
            manager.release("main", &snapshot.snapshot_id).unwrap();
            assert!(!status.dirty);
            assert_eq!(status.revision, changed.revision);
            assert_eq!(fs::read(&path).unwrap(), format!("\u{feff}{letter}bc\r\n").as_bytes());
        }
        manager.close("main", doc, false).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn same_size_rewrite_between_save_checks_is_not_accepted() {
        let (root, manager) = fixture();
        let path = root.join("late-change.md");
        fs::write(&path, "100").unwrap();
        let path = path.canonicalize().unwrap();
        let opened = manager.open("main", Some(path.clone()), None).unwrap();
        let doc = &opened.document_id;
        let local = edit(&manager, &opened, "local", "local", 0, 1, "3");
        let handle = manager.session(doc).unwrap();
        let mut expected = BaselineIdentity::read(&path).unwrap();
        crate::file_system::write_file_atomically(&path, b"100").unwrap();
        external::verify_save(&manager, &handle, &path, &mut expected, false).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        crate::file_system::write_file_atomically(&path, b"900").unwrap();
        File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
        let failure = external::verify_save(&manager, &handle, &path, &mut expected, true).unwrap_err();
        assert_eq!(failure.code, "external-change");
        let change = manager.external_change("main", doc, None, true).unwrap().unwrap();
        assert_eq!(content(&manager, &local), "300");
        let snapshot = manager.capture_for_save("main", doc).unwrap();
        crate::file_system::write_file_atomically(&path, b"800").unwrap();
        let failure = manager.save_after_external("main", &snapshot.snapshot_id, &change, false).unwrap_err();
        assert_eq!(failure.code, "external-change");
        assert_eq!(fs::read(&path).unwrap(), b"800");
        assert!(manager.status("main", doc).unwrap().dirty);
        manager.release("main", &snapshot.snapshot_id).unwrap();
        drop(handle);
        manager.close("main", doc, true).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_external_overwrite_and_does_not_treat_noop_as_an_edit() {
        let (root, manager) = fixture();
        let path = root.join("external.md");
        fs::write(&path, "abc").unwrap();
        let opened = manager.open("main", Some(path.clone()), None).unwrap();
        let unchanged = edit(&manager, &opened, "noop", "group", 1, 2, "b");
        assert_eq!(unchanged.revision, opened.revision);
        assert!(!unchanged.can_undo);
        let changed = edit(&manager, &opened, "edit", "group", 1, 2, "中");
        fs::write(&path, "外部完整内容").unwrap();
        let snapshot = manager.capture("main", &opened.document_id).unwrap();
        assert_eq!(
            manager
                .save("main", &snapshot.snapshot_id, path.clone(), false)
                .unwrap_err()
                .code,
            "external-change"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "外部完整内容");
        assert_eq!(content(&manager, &changed), "a中c");
        manager.release("main", &snapshot.snapshot_id).unwrap();
        manager.close("main", &opened.document_id, true).unwrap();
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }
}

fn boundary(snapshot: &DocumentSnapshot, offset: u64) -> TextDocumentResult<bool> {
    Ok(window_boundary(snapshot, offset)?.is_some())
}

// 边界检查已经读取了前一字节，顺便区分行首与同一行的续片。
fn window_boundary(snapshot: &DocumentSnapshot, offset: u64) -> TextDocumentResult<Option<bool>> {
    if offset > snapshot.len() {
        return Ok(None);
    }
    let current = snapshot.byte_at(offset)?;
    if current.is_some_and(|byte| byte & 0xc0 == 0x80) {
        return Ok(None);
    }
    if offset == 0 { return Ok(Some(false)); }
    let previous = snapshot.byte_at(offset - 1)?;
    if previous == Some(b'\r') && current == Some(b'\n') { return Ok(None); }
    Ok(Some(!matches!(previous, Some(b'\r' | b'\n'))))
}
fn validate_selection(
    snapshot: &DocumentSnapshot,
    selection: Option<&MarkdownSelection>,
) -> TextDocumentResult<()> {
    if let Some(selection) = selection {
        if !boundary(snapshot, selection.anchor_byte)? || !boundary(snapshot, selection.head_byte)?
        {
            return Err(error("invalid-selection", "选区不是完整字符边界"));
        }
    }
    Ok(())
}
fn read_window(
    document_id: &str,
    snapshot: &DocumentSnapshot,
    from: u64,
    to: u64,
) -> TextDocumentResult<MarkdownWindow> {
    if from > to || to > snapshot.len() || to - from > 1024 * 1024 {
        return Err(error("invalid-read-range", "正文窗口越界或超过 1 MiB"));
    }
    let mut from = from;
    let mut to = to;
    let starts_mid_line = loop {
        if from == 0 { break false; }
        if let Some(mid) = window_boundary(snapshot, from)? { break mid; }
        from -= 1;
    };
    while to < snapshot.len() && !boundary(snapshot, to)? {
        to += 1;
    }
    let text = String::from_utf8(snapshot.read_range(from, (to - from) as usize)?)
        .map_err(|e| error("invalid-working-source", e.to_string()))?;
    Ok(MarkdownWindow {
        starts_mid_line,
        inline_templates: Vec::new(),
        document_id: document_id.into(),
        revision: snapshot.revision,
        from_byte: from,
        to_byte: to,
        text,
    })
}
fn snapshots_equal(a: &DocumentSnapshot, b: &DocumentSnapshot) -> TextDocumentResult<bool> {
    snapshots_equal_cancelled(a, b, &std::sync::atomic::AtomicBool::new(false))
}
fn snapshots_equal_cancelled(a: &DocumentSnapshot, b: &DocumentSnapshot, cancel: &std::sync::atomic::AtomicBool) -> TextDocumentResult<bool> {
    if a.len() != b.len() {
        return Ok(false);
    }
    let mut offset = 0;
    while offset < a.len() {
        super::markdown_search::check_cancel(cancel)?;
        let (left, left_relative) = a
            .tree
            .piece_at(offset)
            .ok_or_else(|| error("invalid-piece-tree", "正文片段缺失"))?;
        let (right, right_relative) = b
            .tree
            .piece_at(offset)
            .ok_or_else(|| error("invalid-piece-tree", "保存点片段缺失"))?;
        let count = (left.len() - left_relative).min(right.len() - right_relative);
        let same_source = match (&left.source, &right.source) {
            (PieceSource::Original { offset: x, .. }, PieceSource::Original { offset: y, .. }) => {
                Arc::ptr_eq(&a.original, &b.original) && x + left_relative == y + right_relative
            }
            (PieceSource::Added { offset: x, .. }, PieceSource::Added { offset: y, .. }) => {
                Arc::ptr_eq(&a.added, &b.added) && x + left_relative == y + right_relative
            }
            _ => false,
        };
        if same_source {
            offset += count;
            continue;
        }
        let end = offset + count;
        while offset < end {
            super::markdown_search::check_cancel(cancel)?;
            let count = (end - offset).min(64 * 1024) as usize;
            if a.read_range(offset, count)? != b.read_range(offset, count)? {
                return Ok(false);
            }
            offset += count as u64;
        }
    }
    Ok(true)
}
fn valid_saved_tree_name(name: &str) -> bool {
    name.starts_with("saved-") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
struct DigestWriter<W>(Sha256, W);
impl<W: Write> Write for DigestWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let written = self.1.write(bytes)?;
        self.0.update(&bytes[..written]);
        Ok(written)
    }
    fn flush(&mut self) -> std::io::Result<()> { self.1.flush() }
}

fn prepare_snapshot_output(
    snapshot: &CapturedSnapshot, pending: &mut PendingSave, output: &mut File,
) -> TextDocumentResult<()> {
    let mut writer = DigestWriter(Sha256::new(), output);
    let mut buffer = std::io::BufWriter::with_capacity(128 * 1024, &mut writer);
    write_snapshot(snapshot, &mut buffer)?;
    buffer.flush()?;
    drop(buffer);
    pending.digest = writer.0.finalize().into();
    let bytes = serde_json::to_vec(pending).map_err(|e| error("save-intent", e.to_string()))?;
    crate::file_system::write_file_atomically(&snapshot.root.join("pending-save.json"), &bytes)
        .map_err(|e| error("save-intent", e))
}
fn save_offline_copy(snapshot: &CapturedSnapshot, path: &std::path::Path, new: bool) -> TextDocumentResult<()> {
    let mut file = tempfile::tempfile_in(&snapshot.root)?;
    write_snapshot(snapshot, &mut file)?;
    std::io::Seek::rewind(&mut file)?;
    crate::webdav::offline::Offline::for_path(path)?.put(path, file, new)?;
    Ok(())
}

fn digest_file(path: &std::path::Path) -> TextDocumentResult<[u8; 32]> {
    let disk = if crate::webdav::is_remote(path) { crate::webdav::offline::local_path(path)? } else { path.to_owned() };
    let mut source = File::open(disk)?;
    let mut output = DigestWriter(Sha256::new(), std::io::sink());
    std::io::copy(&mut source, &mut output)?;
    Ok(output.0.finalize().into())
}
fn write_snapshot(snapshot: &CapturedSnapshot, output: &mut impl Write) -> TextDocumentResult<()> {
    write_body(snapshot, output)?;
    let tail = review::tail(&snapshot.content, &snapshot.reviews, snapshot.source_map.encoding)?;
    if !tail.is_empty() { markdown_codec::write_encoded(tail.as_bytes(), output, snapshot.source_map.encoding)?; }
    Ok(())
}

fn write_body(snapshot: &CapturedSnapshot, output: &mut impl Write) -> TextDocumentResult<()> {
    output.write_all(markdown_codec::bom(snapshot.source_map.encoding))?;
    let raw_path = snapshot.root.join("raw");
    let mut raw = File::open(&raw_path)?;
    for (piece, relative, length) in snapshot.content.tree.segments(0, snapshot.content.len())? {
        match piece.source {
            PieceSource::Original { offset, .. } => {
                let start = snapshot
                    .source_map
                    .raw_offset(&raw_path, offset + relative)?;
                let end = snapshot
                    .source_map
                    .raw_offset(&raw_path, offset + relative + length)?;
                raw.seek(SeekFrom::Start(start))?;
                let copied = std::io::copy(&mut Read::by_ref(&mut raw).take(end - start), output)?;
                if copied != end - start {
                    return Err(error("unexpected-eof", "原始快照提前结束"));
                }
            }
            PieceSource::Added { offset, .. } => {
                let mut content = snapshot.content.clone();
                content.tree = PieceTree::from_original(0).replace_all_with_added(
                    offset + relative,
                    length,
                    0,
                );
                markdown_codec::write_encoded(
                    content.reader(),
                    output,
                    snapshot.source_map.encoding,
                )?;
            }
        }
    }
    Ok(())
}
