use super::{
    invalidation::Invalidation,
    parser::{self, Batch, Block},
    scanner::Scanner,
    source_anchors::SourceAnchors,
    store::{ChangeScan, Identity, Query, Response, SlugScan, Space, Store},
};
use crate::text_document::{chunk_reader::DocumentSnapshot, TextDocumentError, TextDocumentResult};
use std::{
    any::Any,
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering},
        Arc, Condvar, Mutex,
    },
};

static NEXT: AtomicU64 = AtomicU64::new(1);
fn lock<T>(value: &Mutex<T>) -> TextDocumentResult<std::sync::MutexGuard<'_, T>> {
    value
        .lock()
        .map_err(|_| TextDocumentError::new("structure-lock-poisoned", "结构索引锁已损坏"))
}
struct Scan {
    scanner: Scanner,
    read: u64,
    scanned_bytes: u64,
    restart: bool,
    reuse: Option<Reuse>,
    calibration: Option<u64>,
    changes: Option<ChangeScan>,
    slugs: Option<SlugScan>,
}
// 只借用不可变片段树和已提交范围，不引用旧任务或其扫描器，连续输入不会形成任务链。
#[derive(Clone)]
struct Previous {
    identity: Identity,
    snapshot: DocumentSnapshot,
    owner: String,
    partial_end: Option<u64>,
}
struct Reuse {
    previous: Previous,
    resume: Option<Block>,
    invalidation: Invalidation,
    checkpoint: Block,
    anchors: Option<SourceAnchors>,
}
struct Tail {
    previous: Identity,
    from: u64,
    to: u64,
    bytes: i64,
    lines: i64,
}
enum Work {
    Scan(Batch, Option<Tail>),
    Calibrate(u64),
    Changes,
}
struct Job {
    owner: String,
    identity: Identity,
    snapshot: DocumentSnapshot,
    cancel: Arc<AtomicBool>,
    active: AtomicBool,
    priority: AtomicU8,
    // 仅在整批（包括共享映射）成功提交后推进，未提交的扫描游标不能用于复用。
    committed: AtomicU64,
    // 允许首屏和局部编辑使用预留的页。空间确实不足时，保留已发布范围并等待回收。
    hot_through: u64,
    waiting_space: AtomicBool,
    // 上一前缀中仍可复用的末端，折算到本修订。删除和未封口的末块不能算作进度倒退。
    reuse_until: u64,
    scan: Mutex<Scan>,
    // 读取租约保证关闭期间快照依赖的会话临时文件仍然有效。
    _lease: Box<dyn Any + Send + Sync>,
}
impl Job {
    fn previous(&self, partial_end: Option<u64>) -> Previous {
        Previous { identity: self.identity.clone(), snapshot: self.snapshot.clone(), owner: self.owner.clone(), partial_end }
    }
}
#[derive(Default)]
struct State {
    jobs: HashMap<u64, Arc<Job>>,
    queue: VecDeque<Arc<Job>>,
    running: bool,
    reclaim_pending: bool,
    stopping: bool,
    worker: Option<std::thread::JoinHandle<()>>,
    published: HashMap<String, u64>,
    prefixes: HashMap<String, Previous>,
    #[cfg(feature = "automation")]
    pauses: HashMap<String, u64>,
    building: HashMap<String, u64>,
    invalidations: HashMap<String, Option<Invalidation>>,
    // 每个活动会话仅保留一个修订号；关闭/移交时释放，旧快照不能倒退索引。
    revisions: HashMap<String, u64>,
}
struct Inner {
    store: Mutex<Store>,
    state: Mutex<State>,
    // 独立于调度/数据库锁，编辑和关闭可中断正在执行的 SQL。
    executing: Mutex<Option<Arc<Job>>>,
    foreground: Mutex<usize>,
    foreground_done: Condvar,
}
struct Foreground<'a>(&'a Inner);
impl Drop for Foreground<'_> {
    fn drop(&mut self) {
        if let Ok(mut count) = self.0.foreground.lock() {
            *count -= 1;
            self.0.foreground_done.notify_one();
        }
    }
}
#[derive(Clone)]
pub struct StructureService {
    owner: Arc<WorkerOwner>,
}
// 只有文档服务持有 WorkerOwner。后台线程借用 Inner，不能延长服务的生命周期。
struct WorkerOwner {
    inner: Arc<Inner>,
}
impl Drop for WorkerOwner {
    fn drop(&mut self) {
        if let Ok(executing) = self.inner.executing.lock() {
            if let Some(job) = executing.as_ref() { job.cancel.store(true, Ordering::Release); }
        }
        let worker = {
            let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            state.stopping = true;
            for job in state.jobs.values() { job.cancel.store(true, Ordering::Release); }
            state.worker.take()
        };
        // 退出时只等当前批次。Store 随后关闭 SQLite 句柄并删除整个派生库。
        if worker.is_some_and(|worker| worker.join().is_err()) {
            crate::app_logger::warn("StructureIndex", "索引线程异常退出");
        }
    }
}
impl StructureService {
    pub fn toc_baseline(
        &self,
        owner: &str,
        identity: &Identity,
        data: Option<&str>,
    ) -> TextDocumentResult<Option<String>> {
        let state = lock(&self.owner.inner.state)?;
        if !state
            .jobs
            .get(&identity.index_generation)
            .is_some_and(|job| {
                job.owner == owner
                    && job.identity == *identity
                    && !job.cancel.load(Ordering::Acquire)
            })
        {
            return Err(TextDocumentError::new(
                "structure-generation-expired",
                "目录索引版本已失效",
            ));
        }
        lock(&self.owner.inner.store)?.toc_baseline(&identity.document_id, data)
    }
    pub fn close_outline(&self, document_id: &str, view_id: &str) -> TextDocumentResult<()> {
        lock(&self.owner.inner.store)?.close_outline(document_id, view_id)
    }
    pub fn new(root: &std::path::Path) -> TextDocumentResult<Self> {
        let name = format!(
            "structure-{}-{}-{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path: PathBuf = root.join(name);
        let inner = Arc::new(Inner {
            store: Mutex::new(Store::lazy(path)),
            state: Mutex::new(State::default()),
            executing: Mutex::new(None),
            foreground: Mutex::new(0),
            foreground_done: Condvar::new(),
        });
        Ok(Self { owner: Arc::new(WorkerOwner { inner }) })
    }
    #[cfg(test)]
    pub fn request(
        &self,
        owner: &str,
        document_id: &str,
        snapshot: DocumentSnapshot,
        lease: Box<dyn Any + Send + Sync>,
    ) -> TextDocumentResult<Identity> {
        self.request_if_current(owner, document_id, snapshot, lease, || true)
    }
    pub fn request_if_current(
        &self,
        owner: &str,
        document_id: &str,
        snapshot: DocumentSnapshot,
        lease: Box<dyn Any + Send + Sync>,
        still_owned: impl Fn() -> bool,
    ) -> TextDocumentResult<Identity> {
        *lock(&self.owner.inner.foreground)? += 1;
        let _foreground = Foreground(&self.owner.inner);
        if !still_owned() {
            return Err(TextDocumentError::new("structure-generation-expired", "结构请求的文档归属已失效"));
        }
        self.cancel_executing(document_id, Some(snapshot.revision));
        let mut state = lock(&self.owner.inner.state)?;
        // 与关闭摘除索引共用调度锁；排队等待数据库时失去归属的快照不能重建旧索引。
        if !still_owned() {
            return Err(TextDocumentError::new("structure-generation-expired", "结构请求的文档归属已失效"));
        }
        if let Some(&current) = state.revisions.get(document_id) {
            if snapshot.revision < current {
                return Err(TextDocumentError::revision_conflict(snapshot.revision, current));
            }
        }
        state.revisions.insert(document_id.into(), snapshot.revision);
        for generation in [
            state.building.get(document_id),
            state.published.get(document_id),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(job) = state.jobs.get(generation) {
                if job.owner == owner
                    && job.identity.revision == snapshot.revision
                    && !job.cancel.load(Ordering::Acquire)
                    && lock(&self.owner.inner.store)?
                        .query(&job.identity, Query::Progress)?
                        .state
                        != "failed"
                {
                    return Ok(job.identity.clone());
                }
            }
        }
        if let Some(old) = state.building.remove(document_id) {
            if let Some(job) = state.jobs.remove(&old) {
                job.cancel.store(true, Ordering::Release);
            }
            state
                .queue
                .retain(|job| job.identity.index_generation != old);
            state.reclaim_pending |= lock(&self.owner.inner.store)?.retire(None, &[old])?;
        }
        let generation = NEXT.fetch_add(1, Ordering::Relaxed);
        let identity = Identity::new(document_id.into(), snapshot.revision, generation);
        lock(&self.owner.inner.store)?.create(&identity, snapshot.len())?;
        let previous = state.published.get(document_id)
            .and_then(|generation| state.jobs.get(generation))
            .map(|job| job.previous(None))
            .or_else(|| state.prefixes.get(document_id).cloned())
            .filter(|previous| previous.owner == owner);
        let invalidation = state.invalidations.get(document_id).copied().flatten();
        let reuse = if let (Some(previous), Some(invalidation)) = (previous, invalidation) {
            let store = lock(&self.owner.inner.store)?;
            // 上一版可能只扫到一半。最后一块可能还在增长，保留它的起点和语法状态，从那里继续。
            let resume = match previous.partial_end {
                Some(end) => store.read_block(&previous.identity, end.saturating_sub(1), Some(&previous.snapshot))?,
                None => None,
            };
            let at = invalidation.from.min(previous.partial_end.unwrap_or(previous.snapshot.len()));
            if (previous.partial_end.is_none() || resume.is_some())
                && let Some(checkpoint) = store.read_block(&previous.identity, at.saturating_sub(1), Some(&previous.snapshot))?
            {
                store.reuse_range(&identity, &previous.identity, 0, checkpoint.from_byte, 0, 0)?;
                store.publish(&identity, &[], checkpoint.from_byte, false)?;
                Some(Reuse {
                    anchors: (invalidation.to > checkpoint.to_byte)
                        .then(|| SourceAnchors::new(&previous.snapshot.tree)).flatten(),
                    previous, resume, invalidation, checkpoint,
                })
            } else { None }
        } else { None };
        let checkpoint = reuse.as_ref().map(|reuse| &reuse.checkpoint);
        let from = checkpoint.map_or(0, |block| block.from_byte);
        let line = checkpoint.map_or(1, |block| block.from_line);
        let scanner = scanner_at(&snapshot, checkpoint, from, line)?;
        let reuse_until = reuse.as_ref().and_then(|reuse| {
            let end = reuse.resume.as_ref()?.from_byte;
            let change = reuse.invalidation;
            Some(if end <= change.from { end }
                else if end < change.to { change.from }
                else { end.saturating_add_signed(change.delta) })
        }).unwrap_or(0);
        let job = Arc::new(Job {
            owner: owner.into(),
            identity: identity.clone(),
            scan: Mutex::new(Scan {
                scanner,
                read: from,
                scanned_bytes: 0,
                restart: from != 0,
                reuse,
                calibration: None,
                changes: None,
                slugs: None,
            }),
            snapshot,
            cancel: Arc::new(AtomicBool::new(false)),
            active: AtomicBool::new(true),
            priority: AtomicU8::new(1),
            committed: AtomicU64::new(from),
            hot_through: from.saturating_add(64 * 1024),
            waiting_space: AtomicBool::new(false),
            reuse_until,
            _lease: lease,
        });
        state.jobs.insert(generation, job.clone());
        state.building.insert(document_id.into(), generation);
        state.queue.push_back(job);
        start_worker(&self.owner.inner, &mut state)?;
        Ok(identity)
    }
    #[cfg(any(feature = "automation", test))]
    pub fn test_budget(
        &self, owner: &str, identity: &Identity, pages: Option<u64>,
    ) -> TextDocumentResult<serde_json::Value> {
        let state = lock(&self.owner.inner.state)?;
        let job = state.jobs.get(&identity.index_generation)
            .filter(|job| job.owner == owner && job.identity == *identity)
            .ok_or_else(|| TextDocumentError::new("structure-generation-expired", "结构需求版本已失效"))?;
        let mut stats = lock(&self.owner.inner.store)?.test_budget(identity.index_generation, pages)?;
        stats["waitingForSpace"] = job.waiting_space.load(Ordering::Acquire).into();
        Ok(stats)
    }

    /// 测试窗口可将同一文档的连续修订停在指定进度，普通发行版没有该入口。
    #[cfg(feature = "automation")]
    pub fn pause_after(&self, owner: &str, identity: &Identity, through: Option<u64>) -> TextDocumentResult<()> {
        let mut state = lock(&self.owner.inner.state)?;
        let job = state.jobs.get(&identity.index_generation)
            .filter(|job| job.owner == owner && job.identity == *identity).cloned()
            .ok_or_else(|| TextDocumentError::new("structure-generation-expired", "结构需求版本已失效"))?;
        if let Some(end) = through {
            if end == 0 || end >= job.snapshot.len() {
                return Err(TextDocumentError::new("structure-range", "暂停位置不在文档内"));
            }
            state.pauses.insert(identity.document_id.clone(), end);
        } else {
            state.pauses.remove(&identity.document_id);
        }
        let active = through.is_none_or(|limit| job.committed.load(Ordering::Acquire) < limit);
        drop(state);
        self.demand(owner, identity, active, 1)
    }
    #[cfg(any(feature = "automation", test))]
    pub fn demand(
        &self,
        owner: &str,
        identity: &Identity,
        active: bool,
        priority: u8,
    ) -> TextDocumentResult<()> {
        *lock(&self.owner.inner.foreground)? += 1;
        let _foreground = Foreground(&self.owner.inner);
        let mut state = lock(&self.owner.inner.state)?;
        let job = state
            .jobs
            .get(&identity.index_generation)
            .filter(|job| job.owner == owner && job.identity == *identity)
            .cloned()
            .ok_or_else(|| {
                TextDocumentError::new("structure-generation-expired", "结构需求版本已失效")
            })?;
        job.active.store(active, Ordering::Release);
        job.priority.store(priority.min(2), Ordering::Release);
        state.queue.retain(|queued| queued.identity != *identity);
        if active && !job.waiting_space.load(Ordering::Acquire)
            && state.building.get(&identity.document_id) == Some(&identity.index_generation)
        {
            state.queue.push_back(job);
            start_worker(&self.owner.inner, &mut state)?;
        }
        Ok(())
    }
    pub fn query(
        &self,
        owner: &str,
        identity: &Identity,
        query: Query,
    ) -> TextDocumentResult<Response> {
        *lock(&self.owner.inner.foreground)? += 1;
        let _foreground = Foreground(&self.owner.inner);
        let state = lock(&self.owner.inner.state)?;
        let job = state
            .jobs
            .get(&identity.index_generation)
            .filter(|job| job.owner == owner && job.identity == *identity)
            .ok_or_else(|| {
                TextDocumentError::new(
                    "structure-generation-expired",
                    "结构生成版本已失效或归属已改变",
                )
            })?;
        if job.cancel.load(Ordering::Acquire) {
            return Err(TextDocumentError::new(
                "structure-cancelled",
                "结构生成已取消",
            ));
        }
        lock(&self.owner.inner.store)?.query_snapshot(identity, query, Some(&job.snapshot))
    }
    /// 编辑只取消构建；最后已发布版本仍可供界面保留。关闭/移交同时释放所有版本。
    pub fn invalidate(&self, document_id: &str, release: bool) {
        self.cancel_executing(document_id, None);
        let Ok(mut state) = self.owner.inner.state.lock() else {
            return;
        };
        self.invalidate_locked(&mut state, document_id, release, &[]);
    }
    fn invalidate_locked(&self, state: &mut State, document_id: &str, release: bool, edits: &[(u64, u64, u64)]) {
        let mut generations = vec![];
        let mut previous = state.invalidations.remove(document_id);
        let can_resume = !edits.is_empty() && !release && !state.published.contains_key(document_id);
        if !can_resume && let Some(old) = state.prefixes.remove(document_id) {
            generations.push(old.identity.index_generation);
        }
        if let Some(generation) = state.building.remove(document_id) {
            state.queue.retain(|job| job.identity.index_generation != generation);
            if let Some(job) = state.jobs.remove(&generation) {
                job.cancel.store(true, Ordering::Release);
                let end = job.committed.load(Ordering::Acquire);
                // 连续按键可能在新任务追上旧进度前到达，仍以较长的可用前缀合并改动。
                if can_resume && end > 0 && end >= job.reuse_until {
                    if let Some(old) = state.prefixes.insert(document_id.into(), job.previous(Some(end))) {
                        generations.push(old.identity.index_generation);
                    }
                    previous = None;
                } else {
                    generations.push(generation);
                }
            }
        }
        if release {
            state.revisions.remove(document_id);
            #[cfg(feature = "automation")]
            state.pauses.remove(document_id);
            if let Some(generation) = state.published.remove(document_id) {
                if let Some(job) = state.jobs.remove(&generation) { job.cancel.store(true, Ordering::Release); }
                generations.push(generation);
            }
        } else {
            let merged = if edits.is_empty() || previous == Some(None) {
                None
            } else {
                Invalidation::merge(previous.flatten(), edits)
            };
            state.invalidations.insert(document_id.into(), merged);
        }
        if release || !generations.is_empty() {
            let closing = release.then_some(document_id);
            match lock(&self.owner.inner.store).and_then(|store| store.retire(closing, &generations)) {
                Ok(false) => return,
                Ok(true) => {
                    state.reclaim_pending = true;
                    if let Err(error) = start_worker(&self.owner.inner, state) {
                        // 标记已提交；正常 worker 不能启动时也完成本次回收。
                        crate::app_logger::warn("StructureIndex", &error.message);
                        if let Ok(store) = lock(&self.owner.inner.store) {
                            loop {
                                match store.reclaim_batch() {
                                    Ok(true) => continue,
                                    Ok(false) => state.reclaim_pending = false,
                                    Err(error) => crate::app_logger::warn("StructureIndex", &error.message),
                                }
                                break;
                            }
                        }
                    }
                    return;
                }
                Err(error) => {
                    // 登记失败时事务已回滚，仍由原删除路径释放派生页。
                    crate::app_logger::warn("StructureIndex", &error.message);
                    if release && let Ok(store) = lock(&self.owner.inner.store) {
                        if let Err(error) = store.release_views(document_id) {
                            crate::app_logger::warn("StructureIndex", &error.message);
                        }
                    }
                }
            }
        }
        for generation in generations {
            if let Ok(store) = self.owner.inner.store.lock() {
                if let Err(error) = store.remove(generation) {
                    crate::app_logger::warn("StructureIndex", &error.message);
                }
            }
        }
    }
    fn cancel_executing(&self, document: &str, keep_revision: Option<u64>) {
        if let Ok(executing) = self.owner.inner.executing.lock() {
            if let Some(job) = executing.as_ref().filter(|job| job.identity.document_id == document
                && keep_revision.is_none_or(|revision| job.identity.revision < revision)) {
                job.cancel.store(true, Ordering::Release);
            }
        }
    }
    pub fn edited(&self, document_id: &str, revision: u64, edits: &[(u64, u64, u64)]) {
        self.cancel_executing(document_id, Some(revision));
        if let Ok(mut state) = self.owner.inner.state.lock() {
            if state.revisions.get(document_id).is_some_and(|current| *current > revision) { return; }
            // 修订门禁、取消与变更区间在同一锁内发布，避免旧请求消费半更新状态。
            state.revisions.insert(document_id.into(), revision);
            self.invalidate_locked(&mut state, document_id, false, edits);
        }
    }
    #[cfg(test)]
    pub fn scanned_bytes(&self, identity: &Identity) -> u64 {
        let state = self.owner.inner.state.lock().unwrap();
        let bytes = state.jobs[&identity.index_generation]
            .scan
            .lock()
            .unwrap()
            .scanned_bytes;
        bytes
    }
}
fn start_worker(inner: &Arc<Inner>, state: &mut State) -> TextDocumentResult<()> {
    if state.stopping || state.running || (state.queue.is_empty() && !state.reclaim_pending) {
        return Ok(());
    }
    // running 只在旧线程退出时清零；取到此锁后它已不再访问调度状态。
    if state.worker.take().is_some_and(|worker| worker.join().is_err()) {
        crate::app_logger::warn("StructureIndex", "索引线程异常退出");
    }
    state.running = true;
    let weak = Arc::downgrade(inner);
    match std::thread::Builder::new()
        .name("nomo-structure".into())
        .spawn(move || worker(weak))
    {
        Ok(worker) => { state.worker = Some(worker); Ok(()) }
        Err(error) => {
            state.running = false;
            for job in state.queue.drain(..) {
                lock(&inner.store)?.fail(job.identity.index_generation, &error.to_string())?;
            }
            Err(TextDocumentError::new("structure-worker-start", error.to_string()))
        }
    }
}
fn scanner_at(snapshot: &DocumentSnapshot, checkpoint: Option<&Block>, from: u64, line: u64) -> TextDocumentResult<Scanner> {
    let mut scanner = Scanner::new(snapshot.revision, from, line);
    scanner.list_start = checkpoint.and_then(|block| block.list_start);
    scanner.heading_level = checkpoint.and_then(|block| parser::continued_heading_level(&block.kind));
    if let Some(slice) = checkpoint.and_then(|block| block.table_slice.as_ref())
        && slice.preceding_bytes > 0
    {
        let header = snapshot.read_range(from - slice.preceding_bytes, slice.header_bytes)?;
        scanner.resume_table(String::from_utf8(header).map_err(|e| TextDocumentError::new("structure-utf8", e.to_string()))?, slice);
    }
    if let Some(slice) = checkpoint.and_then(|block| block.code_slice.as_ref()) {
        scanner.resume_code(slice);
    }
    Ok(scanner)
}

fn step(job: &Job, inner: &Inner) -> TextDocumentResult<Work> {
    let mut scan = lock(&job.scan)?;
    if scan.changes.is_some() { return Ok(Work::Changes); }
    if let Some(cursor) = scan.calibration {
        return Ok(Work::Calibrate(cursor));
    }
    // 从编辑检查点恢复时同页带回前一个字节，识别超长正文的续行，不把它交给 UTF-8 解析器。
    let previous = usize::from(std::mem::take(&mut scan.restart));
    let from = scan.read - previous as u64;
    let page = job.snapshot.read_range(from, 16384.min((job.snapshot.len() - from) as usize))?;
    if previous > 0 { scan.scanner.starts_mid_line = !matches!(page[0], b'\r' | b'\n'); }
    let bytes = &page[previous..];
    let valid = match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        Err(_) => {
            return Err(TextDocumentError::new(
                "structure-utf8",
                "Markdown 快照包含无效 UTF-8",
            ))
        }
    };
    if valid == 0 && scan.read < job.snapshot.len() {
        return Err(TextDocumentError::new("structure-read", "结构扫描未推进"));
    }
    scan.read += valid as u64;
    scan.scanned_bytes += valid as u64;
    let eof = scan.read == job.snapshot.len();
    let mut batch = scan
        .scanner
        .push(std::str::from_utf8(&bytes[..valid]).unwrap(), eof)
        .map_err(|message| TextDocumentError::new("structure-parse", message))?;
    let mut tail = None;
    if let Some(reuse) = &scan.reuse {
        let changed = reuse.invalidation;
        let mut through = batch.blocks.len();
        for (index, block) in batch.blocks.iter_mut().enumerate() {
            if reuse.resume.as_ref().is_some_and(|end| block.from_byte >= end.from_byte.saturating_add_signed(changed.delta)) {
                break;
            }
            if block.mode == "semantic" && block.from_byte < block.to_byte {
                if let Some(anchors) = &reuse.anchors {
                    if let (Some(from), Some(last)) = (
                        anchors.original_position(&job.snapshot.tree, block.from_byte),
                        anchors.original_position(&job.snapshot.tree, block.to_byte - 1),
                    ) {
                        if let Some(old) = lock(&inner.store)?.read_block(&reuse.previous.identity, from, Some(&reuse.previous.snapshot))? {
                            // 首尾来源均保留，且没有拆分/合并，才能沿用编辑块身份。
                            // 多标题容器内部的身份不作顺序猜测。
                            if old.mode == "semantic" && old.kind == block.kind
                                && old.from_byte == from && old.to_byte == last + 1
                                && old.headings.len() == block.headings.len() && block.headings.len() <= 1
                                && block.headings.iter().zip(&old.headings).all(|(new, old)|
                                    anchors.original_position(&job.snapshot.tree, new.byte) == Some(old.byte)) {
                                block.id = old.id;
                            }
                        }
                    }
                }
            }
            // 安全检查点可以早于实际编辑块（目录更新常回扫前一个标题）。
            // 这些前缀块仍需重解析以检查边界，但不能因此丢失身份和折叠状态。
            if block.mode == "semantic" && block.to_byte <= changed.from {
                if let Some(old) = lock(&inner.store)?.read_block(&reuse.previous.identity, block.from_byte, Some(&reuse.previous.snapshot))? {
                    if old.mode == "semantic" && old.kind == block.kind
                        && old.from_byte == block.from_byte && old.to_byte == block.to_byte
                        && old.source_hash == block.source_hash
                        && reuse.previous.snapshot.read_range(old.from_byte, (old.to_byte - old.from_byte) as usize)?
                            == job.snapshot.read_range(block.from_byte, (block.to_byte - block.from_byte) as usize)?
                    {
                        block.id = old.id;
                        block.content_version = old.content_version;
                    }
                }
                continue;
            }
            let old = if block.from_byte <= changed.from {
                lock(&inner.store)?.read_block(&reuse.previous.identity, block.from_byte, Some(&reuse.previous.snapshot))?
            } else { None };
            if block.mode == "semantic"
                && old.as_ref().is_some_and(|old| old.mode == "semantic"
                    && block.from_byte == old.from_byte
                    && block.to_byte == old.to_byte.saturating_add_signed(changed.delta)
                    && block.kind == old.kind
                    && changed.from >= old.from_byte
                    && changed.to <= old.to_byte)
            {
                block.id = old.unwrap().id;
            }
            if block.mode != "semantic"
                || block.from_byte < changed.to.saturating_add_signed(changed.delta)
            {
                continue;
            }
            let old_byte = block.from_byte.saturating_add_signed(-changed.delta);
            let Some(old) = lock(&inner.store)?.read_block(&reuse.previous.identity, old_byte, Some(&reuse.previous.snapshot))?
            else {
                continue;
            };
            if old.mode != "semantic"
                || old.kind != block.kind
                || old.body_rows != block.body_rows
                || old.table_slice != block.table_slice || old.code_slice != block.code_slice || old.list_start != block.list_start
                || old.source_hash != block.source_hash
                || old.from_byte != old_byte
                || old.to_byte.saturating_add_signed(changed.delta) != block.to_byte
            {
                continue;
            }
            let before = reuse
                .previous
                .snapshot
                .read_range(old.from_byte, (old.to_byte - old.from_byte) as usize)?;
            let after = job
                .snapshot
                .read_range(block.from_byte, (block.to_byte - block.from_byte) as usize)?;
            if before != after {
                continue;
            }
            block.id = old.id;
            block.content_version = old.content_version;
            tail = Some(Tail {
                previous: reuse.previous.identity.clone(),
                from: old.to_byte,
                to: reuse.resume.as_ref().map_or(reuse.previous.snapshot.len(), |last| last.from_byte),
                bytes: changed.delta,
                lines: block.to_line as i64 - old.to_line as i64,
            });
            through = index + 1;
            break;
        }
        batch.blocks.truncate(through);
    }
    if let Some(tail) = &tail {
        batch.consumed_bytes = tail.to.saturating_add_signed(tail.bytes);
        if let Some(resume) = scan.reuse.as_ref().and_then(|reuse| reuse.resume.as_ref()) {
            let line = resume.from_line.saturating_add_signed(tail.lines);
            scan.scanner = scanner_at(&job.snapshot, Some(resume), batch.consumed_bytes, line)?;
            scan.read = batch.consumed_bytes;
            scan.restart = scan.read != 0;
            scan.reuse = None;
            batch.complete = false;
        } else {
            batch.complete = true;
        }
    } else if scan.reuse.as_ref().is_some_and(|reuse| reuse.resume.as_ref().is_some_and(|end| {
        batch.complete || batch.consumed_bytes >= end.from_byte.saturating_add_signed(reuse.invalidation.delta)
    })) {
        // 前缀用尽后按普通构建继续，不能复用尚未校准的标题锚点。
        scan.reuse = None;
    }
    Ok(Work::Scan(batch, tail))
}
fn worker(weak: std::sync::Weak<Inner>) {
    let mut reclaim_turn = false;
    while let Some(inner) = weak.upgrade() {
        // std::Mutex 不保证公平；连续后台批次不能抢在已等待的正文查询前重新占锁。
        let Ok(mut foreground) = inner.foreground.lock() else { return; };
        while *foreground > 0 {
            foreground = match inner.foreground_done.wait(foreground) { Ok(value) => value, Err(_) => return };
        }
        drop(foreground);
        let job = {
            let Ok(mut state) = inner.state.lock() else {
                return;
            };
            if state.stopping { return; }
            if state.reclaim_pending && (reclaim_turn || state.queue.is_empty()) {
                state.reclaim_pending = false;
                None
            } else {
                let priority = state.queue.iter().map(|job| job.priority.load(Ordering::Acquire)).max();
                let selected = priority.and_then(|priority| {
                    state.queue.iter().position(|job| job.priority.load(Ordering::Acquire) == priority)
                });
                let Some(job) = selected.and_then(|index| state.queue.remove(index)) else {
                    state.running = false;
                    return;
                };
                Some(job)
            }
        };
        let Some(job) = job else {
            // 不持有调度锁做磁盘删除；两批之间重新让位给前台查询和索引构建。
            let result = lock(&inner.store).and_then(|store| store.reclaim_batch());
            match result {
                Ok(true) => if let Ok(mut state) = inner.state.lock() { state.reclaim_pending = true; },
                Ok(false) => if let Ok(mut state) = inner.state.lock() {
                    // 队列不会反复重试同一满库。旧修订或其它标签释放完毕后才恢复。
                    let State { jobs, queue, .. } = &mut *state;
                    for job in jobs.values() {
                        if job.waiting_space.swap(false, Ordering::AcqRel)
                            && job.active.load(Ordering::Acquire) && !job.cancel.load(Ordering::Acquire)
                        {
                            queue.push_back(job.clone());
                        }
                    }
                },
                Err(error) => crate::app_logger::warn("StructureIndex", &error.message),
            }
            reclaim_turn = false;
            continue;
        };
        reclaim_turn = true;
        if job.cancel.load(Ordering::Acquire) || !job.active.load(Ordering::Acquire) {
            continue;
        }
        let Ok(mut executing) = inner.executing.lock() else { return; };
        *executing = Some(job.clone());
        drop(executing);
        struct Execution<'a>(&'a Mutex<Option<Arc<Job>>>);
        impl Drop for Execution<'_> {
            fn drop(&mut self) { if let Ok(mut job) = self.0.lock() { *job = None; } }
        }
        let _execution = Execution(&inner.executing);
        // 清理不持有调度锁。先确保有空间，再推进不可倒退的 Markdown 扫描器。
        if job.committed.load(Ordering::Acquire) >= job.hot_through {
            let space = lock(&inner.store).and_then(|store| {
                let _cancel = store.cancellable(job.cancel.clone())?;
                store.trim_cold_pages()
            });
            match space {
                Ok(Space::Ready) => {}
                Ok(reason) => {
                    let Ok(mut state) = inner.state.lock() else { return; };
                    state.queue.retain(|queued| queued.identity != job.identity);
                    if !job.cancel.load(Ordering::Acquire) && job.active.load(Ordering::Acquire) {
                        if matches!(reason, Space::Wait) {
                            job.waiting_space.store(true, Ordering::Release);
                        } else {
                            state.queue.push_back(job);
                        }
                    }
                    continue;
                }
                Err(_) if job.cancel.load(Ordering::Acquire) => continue,
                Err(error) => crate::app_logger::warn("StructureIndex", &error.message),
            }
        }
        let batch = step(&job, &inner);
        // state -> store 是统一锁顺序；取消与发布不能交错留下无主派生页。
        let Ok(mut state) = inner.state.lock() else {
            return;
        };
        if job.cancel.load(Ordering::Acquire) {
            continue;
        }
        let Ok(store) = inner.store.lock() else {
            state.running = false;
            return;
        };
        let result = (|| {
            let _cancellation = store.cancellable(job.cancel.clone())?;
            batch.and_then(|work| match work {
            Work::Scan(batch, tail) => {
                store.publish(&job.identity, &batch.blocks, batch.consumed_bytes, false)?;
                if batch.complete {
                    let mut scan=lock(&job.scan)?;
                    if let Some(reuse) = &scan.reuse {
                        let total = reuse.previous.snapshot.len();
                        let old_end = tail.as_ref().map_or(total, |tail| tail.from);
                        let new_end = tail.as_ref().map_or(job.snapshot.len(), |tail| {
                            tail.from.saturating_add_signed(tail.bytes)
                        });
                        scan.slugs = SlugScan::for_rescan(
                            &reuse.previous.identity, reuse.checkpoint.from_byte, old_end, new_end, total,
                        );
                    }
                }
                if let Some(tail) = tail {
                    store.reuse_range(
                        &job.identity,
                        &tail.previous,
                        tail.from,
                        tail.to,
                        tail.bytes,
                        tail.lines,
                    )?;
                }
                job.committed.store(batch.consumed_bytes, Ordering::Release);
                #[cfg(feature = "automation")]
                if !batch.complete && state.pauses.get(&job.identity.document_id)
                    .is_some_and(|&limit| batch.consumed_bytes >= limit && limit < job.snapshot.len())
                {
                    job.active.store(false, Ordering::Release);
                }
                if batch.complete {
                    lock(&job.scan)?.calibration = Some(0);
                }
                Ok(false)
            }
            Work::Calibrate(cursor) => {
                let mut scan=lock(&job.scan)?;
                let next = if let Some(slugs)=&mut scan.slugs {
                    if store.calibrate_incremental(&job.identity,slugs)? {None} else {Some(cursor)}
                } else {store.calibrate(&job.identity, cursor)?};
                scan.calibration = next;
                if next.is_none() {
                    let outline = scan.slugs.as_ref().and_then(|slugs| slugs.outline);
                    scan.changes = Some(ChangeScan::new(outline));
                }
                Ok(false)
            }
            Work::Changes => {
                let previous = state.published.get(&job.identity.document_id).and_then(|id| state.jobs.get(id));
                let complete = store.record_changes_step(&job.identity, previous.map(|job| &job.identity),
                    lock(&job.scan)?.changes.as_mut().unwrap())?;
                if complete && !job.cancel.load(Ordering::Acquire) {
                    store.publish(&job.identity, &[], job.snapshot.len(), true)?;
                    lock(&job.scan)?.reuse = None;
                    lock(&job.scan)?.changes = None;
                }
                Ok(complete)
            }
        })})();
        if job.cancel.load(Ordering::Acquire) { continue; }
        match result {
            Ok(true) => {
                state.queue.retain(|queued| queued.identity != job.identity);
                state.building.remove(&job.identity.document_id);
                state.invalidations.remove(&job.identity.document_id);
                let prefix = state.prefixes.remove(&job.identity.document_id);
                let old = state.published.insert(job.identity.document_id.clone(), job.identity.index_generation);
                if let Some(old) = old.or_else(|| prefix.map(|p| p.identity.index_generation)) {
                    state.jobs.remove(&old);
                    match store.retire(None, &[old]) {
                        Ok(pending) => state.reclaim_pending |= pending,
                        Err(error) => crate::app_logger::warn("StructureIndex", &error.message),
                    }
                }
            }
            Ok(false) => {
                if job.active.load(Ordering::Acquire)
                    && !state
                        .queue
                        .iter()
                        .any(|queued| queued.identity == job.identity)
                {
                    state.queue.push_back(job);
                }
            }
            Err(error) => {
                state.queue.retain(|queued| queued.identity != job.identity);
                if let Err(persist) = store.fail(job.identity.index_generation, &error.message) {
                    crate::app_logger::warn("StructureIndex", &persist.message);
                }
            }
        }
    }
}
