use super::super::{chunk_reader::DocumentSnapshot, TextDocumentError, TextDocumentResult};
use super::{
    check, count, images,
    scan::{self, Block},
    source::Source,
    ByteRange, DocumentStats, StatsMetrics, StatsQuery, StatsResult, DISK_BUDGET, MEMORY_BUDGET,
};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Instant,
};
use tokio::sync::oneshot;

static NEXT_WORK: AtomicU64 = AtomicU64::new(1);
fn cancelled() -> TextDocumentError {
    TextDocumentError::new("stats-cancelled", "统计请求已取消")
}
pub(super) struct Directory(PathBuf);
impl Drop for Directory {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            if error.kind() != std::io::ErrorKind::NotFound {
                crate::app_logger::warn("WritingStats", &format!("清理统计索引失败：{error}"));
            }
        }
    }
}
struct Index {
    directory: Arc<Directory>,
    document: String,
    revision: u64,
    snapshot: DocumentSnapshot,
    full: DocumentStats,
    // 增量按原文差异计算，必须保留未扣除图片编码的 UTF-16 总数。
    raw_chars: u64,
    bytes: u64,
    checkpoints_only: bool,
}
struct Job {
    owner: String,
    query: StatsQuery,
    snapshot: DocumentSnapshot,
    root: PathBuf,
    // Keeps the session directory alive without holding its mutex while scanning.
    _lifetime: Box<dyn Send>,
    cancel: Arc<AtomicBool>,
    reply: oneshot::Sender<TextDocumentResult<StatsResult>>,
}
struct Active {
    owner: String,
    document: String,
    request: u64,
    cancel: Arc<AtomicBool>,
}
#[derive(Default)]
struct State {
    pending: VecDeque<Job>,
    active: Option<Active>,
    running: bool,
    cache: VecDeque<Arc<Index>>,
}
#[derive(Clone, Default)]
pub(crate) struct WritingStatsService {
    state: Arc<Mutex<State>>,
}
impl WritingStatsService {
    pub fn clean_stale(root: &Path) -> TextDocumentResult<()> {
        if !root.exists() {
            return Ok(());
        }
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let path = entry.path().join("writing-stats");
            if path.is_dir() && !path.is_symlink() {
                fs::remove_dir_all(path)?;
            }
        }
        Ok(())
    }
    pub async fn request(
        &self,
        owner: String,
        query: StatsQuery,
        snapshot: DocumentSnapshot,
        root: PathBuf,
        lifetime: Box<dyn Send>,
    ) -> TextDocumentResult<StatsResult> {
        let (reply, receive) = oneshot::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let start = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| super::invalid("统计调度锁已损坏"))?;
            // 同一标签的后台请求可能乱序到达。迟到的旧选区不能取消已在计算的新选区。
            if state.active.as_ref().is_some_and(|active| active.owner == owner && active.document == query.document_id
                && active.request > query.request_id && !active.cancel.load(Ordering::Relaxed))
                || state.pending.iter().any(|job| job.owner == owner && job.query.document_id == query.document_id
                    && job.query.request_id > query.request_id) {
                return Err(cancelled());
            }
            if let Some(active) = &state.active {
                if active.owner == owner && active.document == query.document_id {
                    active.cancel.store(true, Ordering::Relaxed);
                }
            }
            let mut i = 0;
            while i < state.pending.len() {
                if state.pending[i].owner == owner && state.pending[i].query.document_id == query.document_id {
                    let old = state.pending.remove(i).unwrap();
                    let _ = old.reply.send(Err(cancelled()));
                } else {
                    i += 1;
                }
            }
            state.pending.push_back(Job {
                owner,
                query,
                snapshot,
                root,
                _lifetime: lifetime,
                cancel,
                reply,
            });
            // Identity-only queue is bounded as well as the scan workspace.
            if state.pending.len() > 64 {
                let old = state.pending.pop_front().unwrap();
                let _ = old.reply.send(Err(TextDocumentError::new(
                    "stats-busy",
                    "统计队列已满，请稍后重试",
                )));
            }
            let start = !state.running;
            state.running = true;
            start
        };
        if start {
            let service = self.clone();
            if let Err(error) = std::thread::Builder::new()
                .name("markdown-stats".into())
                .stack_size(512 * 1024)
                .spawn(move || service.worker())
            {
                let mut state = self.state.lock().unwrap();
                state.running = false;
                for job in state.pending.drain(..) {
                    let _ = job.reply.send(Err(super::invalid(error.to_string())));
                }
            }
        }
        receive
            .await
            .map_err(|_| super::invalid("统计任务没有返回结果"))?
    }
    pub fn cancel(&self, owner: &str, request: Option<u64>) {
        let mut state = self.state.lock().unwrap();
        if let Some(active) = &state.active {
            if active.owner == owner && request.is_none_or(|r| active.request <= r) {
                active.cancel.store(true, Ordering::Relaxed);
            }
        }
        let mut i = 0;
        while i < state.pending.len() {
            if state.pending[i].owner == owner
                && request.is_none_or(|r| state.pending[i].query.request_id <= r)
            {
                let job = state.pending.remove(i).unwrap();
                let _ = job.reply.send(Err(cancelled()));
            } else {
                i += 1;
            }
        }
    }
    pub fn invalidate(&self, document: &str, close: bool) {
        let mut state = self.state.lock().unwrap();
        if let Some(active) = &state.active {
            if active.document == document {
                active.cancel.store(true, Ordering::Relaxed);
            }
        }
        let mut i = 0;
        while i < state.pending.len() {
            if state.pending[i].query.document_id == document {
                let job = state.pending.remove(i).unwrap();
                let _ = job.reply.send(Err(cancelled()));
            } else {
                i += 1;
            }
        }
        if close {
            state.cache.retain(|index| index.document != document);
        }
    }
    fn worker(&self) {
        loop {
            let job = {
                let mut state = self.state.lock().unwrap();
                let Some(job) = state.pending.pop_front() else {
                    state.active = None;
                    state.running = false;
                    return;
                };
                state.active = Some(Active {
                    owner: job.owner.clone(),
                    document: job.query.document_id.clone(),
                    request: job.query.request_id,
                    cancel: job.cancel.clone(),
                });
                job
            };
            let result = self.run(&job, DISK_BUDGET);
            let _ = job.reply.send(result);
            self.state.lock().unwrap().active = None;
        }
    }
    fn run(&self, job: &Job, budget: u64) -> TextDocumentResult<StatsResult> {
        check(&job.cancel)?;
        let started = Instant::now();
        let cached = {
            let mut state = self.state.lock().unwrap();
            let found = state.cache.iter().position(|index| {
                index.document == job.query.document_id && index.revision == job.query.revision
            });
            found.map(|i| {
                let index = state.cache.remove(i).unwrap();
                state.cache.push_back(index.clone());
                index
            })
        };
        let cache_hit = cached.is_some();
        let previous = {
            self.state
                .lock()
                .unwrap()
                .cache
                .iter()
                .find(|index| index.document == job.query.document_id)
                .cloned()
        };
        let mut reused_blocks = 0;
        let mut source = Source::snapshot(job.snapshot.clone(), job.cancel.clone());
        let index = if let Some(index) = cached {
            index
        } else {
            let parent = job.root.join("writing-stats");
            fs::create_dir_all(&parent)?;
            let path = parent.join(format!(
                "{}-{}",
                job.query.revision,
                NEXT_WORK.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path)?;
            let directory = Arc::new(Directory(path));
            #[cfg(test)]
            super::tests::pause_scratch_scan(&job.root);
            let scan::Build { length, headings, reused, image_bytes, checkpoints_only } = scan::build(
                &mut source,
                &directory.0,
                previous.as_ref().map(|index| scan::Previous {
                    root: &index.directory.0,
                    snapshot: &index.snapshot,
                    checkpoints_only: index.checkpoints_only,
                }),
            )?;
            reused_blocks = reused;
            let (words, visible_chars) = scan::summarize(&directory.0, length, reused, job.cancel.clone())?;
            let (raw_chars, lines) = if let Some(previous) = &previous {
                source.incremental_raw_counts(&previous.snapshot, previous.raw_chars, previous.full.lines - 1)?
            } else {
                let range = ByteRange { from: 0, to: source.len };
                let (chars, lines) = images::selected_counts(&mut source, &directory.0, range, image_bytes)?;
                (chars + image_bytes, lines)
            };
            let full = DocumentStats {
                chars: raw_chars.checked_sub(image_bytes).ok_or_else(|| super::invalid("图片编码超出原文字符数"))?,
                words,
                visible_chars,
                lines,
                headings,
                reading_minutes: 0,
            }
            .finish();
            let mut bytes = index_size(&directory.0)?;
            let checkpoints_only = checkpoints_only || bytes > budget;
            if checkpoints_only {
                // 保留段计数、全局引用和图片范围。释放可见正文与映射，仍按原预算淘汰。
                scan::save_checkpoints(&directory.0, &job.cancel)?;
                for name in ["blocks", "body", "spans", "lookup", "reference-signature"] {
                    let path = directory.0.join(name);
                    if path.try_exists()? {
                        fs::remove_file(path)?;
                    }
                }
                bytes = index_size(&directory.0)?;
            }
            let index = Arc::new(Index {
                directory,
                document: job.query.document_id.clone(),
                revision: job.query.revision,
                snapshot: job.snapshot.clone(),
                full,
                raw_chars,
                bytes,
                checkpoints_only,
            });
            check(&job.cancel)?;
            let mut state = self.state.lock().unwrap();
            check(&job.cancel)?;
            state.cache.retain(|old| old.document != index.document);
            if bytes <= budget {
                while state.cache.len() >= 128
                    || state.cache.iter().map(|i| i.bytes).sum::<u64>() + bytes > budget
                {
                    state.cache.pop_front();
                }
                state.cache.push_back(index.clone());
            }
            index
        };
        let selection = job
            .query
            .selection
            .map(|s| s.normalized(source.len))
            .filter(|s| s.from != s.to);
        let selected = if let Some(range) = selection {
            if range.from == 0 && range.to == source.len {
                Some(index.full.clone())
            } else {
                // Binary search the on-disk block checkpoints; only intersecting
                // paragraphs are read, preserving context around partial words.
                let (words, visible_chars) = selection_counts(
                    &mut source, &index.directory.0, range, index.checkpoints_only,
                )?;
                let (chars, lines) = images::selected_counts(
                    &mut source, &index.directory.0, range, index.raw_chars - index.full.chars,
                )?;
                Some(
                    DocumentStats {
                        chars,
                        words,
                        visible_chars,
                        lines,
                        headings: 0,
                        reading_minutes: 0,
                    }
                    .finish(),
                )
            }
        } else {
            None
        };
        check(&job.cancel)?;
        Ok(StatsResult {
            identity: job.query.clone(),
            full: index.full.clone(),
            selected,
            metrics: StatsMetrics {
                elapsed_ms: started.elapsed().as_millis(),
                snapshot_bytes_read: source.read_bytes,
                // Fixed readers/writers, 20 syntax frames, bounded labels/tags and
                // Unicode tables. This is a conservative container bound, not RSS.
                workspace_bound_bytes: MEMORY_BUDGET,
                index_bytes: index.bytes,
                cache_hit,
                reused_blocks,
            },
        })
    }
}
fn index_size(root: &Path) -> TextDocumentResult<u64> {
    let mut bytes = 0;
    for file in fs::read_dir(root)? {
        bytes += file?.metadata()?.len();
    }
    Ok(bytes)
}

pub(super) fn selection_counts(
    source: &mut Source,
    root: &Path,
    range: ByteRange,
    checkpoints_only: bool,
) -> TextDocumentResult<(u64, u64)> {
    let (name, width) = if checkpoints_only {
        ("checkpoints", Block::CHECKPOINT_SIZE)
    } else {
        ("blocks", Block::SIZE)
    };
    let mut file = File::open(root.join(name))?;
    let count = file.metadata()?.len() / width;
    let mut find = |offset: u64| -> TextDocumentResult<u64> {
        let (mut lo, mut hi) = (0, count);
        while lo < hi {
            let mid = (lo + hi) / 2;
            file.seek(SeekFrom::Start(mid * width))?;
            if Block::read_checkpoint(&mut file)?.to <= offset {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    };
    let first = find(range.from)?;
    if first >= count {
        return Ok((0, 0));
    }
    let last = find(range.to.saturating_sub(1))?.min(count - 1);
    file.seek(SeekFrom::Start(first * width))?;
    if !checkpoints_only {
        let from = Block::read(&mut file)?.body;
        file.seek(SeekFrom::Start(last * width))?;
        let to = Block::read(&mut file)?.body_end;
        let (_, _, words, visible) = count::count(root, from, to, Some(range), source.cancel.clone())?;
        return Ok((words, visible));
    }

    let mut input = std::io::BufReader::with_capacity(super::CHUNK, file);
    let (mut words, mut visible) = (0, 0);
    for ordinal in first..=last {
        check(&source.cancel)?;
        let block = Block::read_checkpoint(&mut input)?;
        let part = ByteRange { from: range.from.max(block.from), to: range.to.min(block.to) };
        if part.from >= part.to {
            continue;
        }
        if part.from == block.from && part.to == block.to {
            words += block.words;
            visible += block.visible;
        } else {
            let path = root.join(format!("selection-{}", NEXT_WORK.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir(&path)?;
            let work = Directory(path);
            let (w, v) = scan::count_partial(source, root, &work.0, ordinal, part)?;
            words += w;
            visible += v;
        }
    }
    Ok((words, visible))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_document::{
        chunk_reader::{AddedStore, OriginalFile},
        piece_tree::{Piece, PieceTree},
    };

    #[test]
    fn selection_and_local_edits_reuse_checkpoints_when_the_visible_text_exceeds_the_budget() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        let line = format!("hello **world** [中][ref] {}\r\n\r\n", "x".repeat(256));
        let mut markdown = line.repeat(1200);
        markdown.push_str("- [x] [link][ref] ![pic](data:image/png;base64,QUJD)\r\n\r\n[ref]: /ok\r\n");
        let path = root.join("input.md");
        fs::write(&path, &markdown).unwrap();
        let mut snapshot = DocumentSnapshot {
            revision: 0,
            tree: PieceTree::from_original(markdown.len() as u64),
            original: Arc::new(OriginalFile::open(&path, 0).unwrap()),
            added: Arc::new(AddedStore::create(root.join("added")).unwrap()),
        };
        let compact = WritingStatsService::default();
        let full = WritingStatsService::default();
        // Force the real fallback with a small fixture, without changing the production budget.
        let budget = 768 * 1024;
        let compare = |snapshot: &DocumentSnapshot, selection: Option<ByteRange>| {
            let job = Job {
                owner: "main".into(),
                query: StatsQuery {
                    document_id: "compact".into(),
                    revision: snapshot.revision,
                    request_id: 1,
                    selection_version: 1,
                    selection,
                },
                snapshot: snapshot.clone(),
                root: root.to_path_buf(),
                _lifetime: Box::new(()),
                cancel: Arc::new(AtomicBool::new(false)),
                reply: oneshot::channel().0,
            };
            let expected = full.run(&job, DISK_BUDGET).unwrap();
            let result = compact.run(&job, budget).unwrap();
            assert_eq!(result.full, expected.full);
            assert_eq!(result.selected, expected.selected);
            assert!(result.metrics.index_bytes <= budget);
            result
        };
        let original = compare(&snapshot, None);
        let from = (line.len() * 800 + 3) as u64;
        let to = from + 2 * line.len() as u64 + 8;
        let selected = compare(&snapshot, Some(ByteRange { from: to, to: from }));
        assert!(selected.metrics.cache_hit);
        assert!(selected.metrics.snapshot_bytes_read <= 2 * super::super::CHUNK as u64);
        let at = (line.len() * 20 + 2) as u64;
        let inserted = "家";
        let offset = snapshot.added.append(inserted.as_bytes()).unwrap();
        snapshot.tree = snapshot.tree.replace_range(at, at, Some(Piece::added(offset, 3, 0))).unwrap();
        snapshot.revision += 1;
        let edited = compare(&snapshot, Some(ByteRange { from: at, to: at + 3 }));
        // hello 变为 he、家、llo，原来的一个词变成三个。
        assert_eq!(original.full.words, 4 * 1200 + 1);
        assert_eq!(edited.full.words, original.full.words + 2);
        assert_eq!(edited.selected.as_ref().unwrap().words, 1);
        assert!(edited.metrics.reused_blocks >= 1199);
        assert!(edited.metrics.snapshot_bytes_read < snapshot.len());
        let shifted = compare(&snapshot, Some(ByteRange { from: from + 3, to: to + 3 }));
        assert_eq!(shifted.selected, selected.selected);
        let tail = compare(&snapshot, Some(ByteRange { from: snapshot.len() - 63, to: snapshot.len() - 1 }));
        assert!(tail.metrics.cache_hit);
        let all = compare(&snapshot, Some(ByteRange { from: snapshot.len(), to: 0 }));
        assert_eq!(all.metrics.snapshot_bytes_read, 0);
        assert_eq!(all.selected, Some(all.full));
    }
}
