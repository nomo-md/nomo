//! Markdown 末尾的批注区只在读写文件时出现。正文片段、搜索与剪贴板均不含它。
//! 批注载荷放入会话已有的追加存储；仅位置改变时，历史只新增位置和载荷引用。
use super::*;
use crate::reviews::{Book, Change, Review, Target, MAX_BODY_BYTES, MAX_REVIEWS, MAX_TAIL_BYTES};

// 位置表及单条内容均按 added 中的起点与大小引用。位置表项同时记录选区的起止字节。
pub(in crate::text_document) type ReviewRefs = Option<(u64, usize)>;
type Entry = (u64, u64, u64, usize);

fn read_data<T: serde::de::DeserializeOwned>(content: &DocumentSnapshot, offset: u64, len: usize) -> TextDocumentResult<T> {
    if len > MAX_TAIL_BYTES || offset.checked_add(len as u64).is_none() {
        return Err(error("review-corrupt", "批注引用长度无效"));
    }
    let mut data = content.clone();
    data.tree = PieceTree::from_original(0).replace_all_with_added(offset, len as u64, 0);
    serde_json::from_slice(&data.read_range(0, len)?).map_err(|e| error("review-corrupt", e.to_string()))
}

fn entries(content: &DocumentSnapshot, refs: &ReviewRefs) -> TextDocumentResult<Vec<Entry>> {
    let Some((offset, len)) = *refs else { return Ok(vec![]); };
    let values: Vec<Entry> = read_data(content, offset, len)?;
    if values.len() > MAX_REVIEWS { return Err(error("review-corrupt", "批注索引超出范围")); }
    Ok(values)
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct ReviewIndex {
    original_len: Option<u64>,
    pub(super) initial: ReviewRefs,
    pub(super) current: ReviewRefs,
    pub(super) saved: ReviewRefs,
}

impl ReviewIndex {
    pub(super) fn empty(&self) -> bool {
        self.original_len.is_none() && self.current.is_none() && self.saved.is_none()
    }
    pub(super) fn open(content: &mut DocumentSnapshot, encoding: MarkdownEncoding) -> TextDocumentResult<(Self, Arc<Book>)> {
        let book = Book::read(content.len(), |start, length| content.read_range(start, length), encoding == MarkdownEncoding::Gbk)?;
        if book.items.is_empty() {
            return Ok((Self::default(), Arc::new(book)));
        }
        let refs = store(content, &book, &Book::default(), &None)?;
        content.added.sync()?;
        content.tree = PieceTree::from_original(book.body_len);
        Ok((Self { original_len: Some(book.body_len), initial: refs, current: refs, saved: refs }, Arc::new(book)))
    }
}

impl Manifest {
    pub(super) fn body_length(&self) -> u64 {
        self.review_index.original_len.unwrap_or(self.source_map.utf8_len)
    }
}

pub(super) fn load(content: &DocumentSnapshot, refs: &ReviewRefs, encoding: MarkdownEncoding) -> TextDocumentResult<Arc<Book>> {
    let mut book = Book { items: Vec::new(), body_len: content.len() };
    let mut bytes = 0usize;
    for (from, to, offset, len) in entries(content, refs)? {
        bytes = bytes.saturating_add(len);
        if bytes > MAX_TAIL_BYTES * 2 { return Err(error("review-corrupt", "批注记录过大")); }
        let mut review: Review = read_data(content, offset, len)?;
        review.from = from;
        review.to = to;
        if !review.detached && (from >= to || to > content.len()) {
            return Err(error("review-corrupt", "批注位置超出正文"));
        }
        book.items.push(review);
    }
    if !book.items.is_empty() {
        book.refresh(|at, n| content.read_range(at, n), encoding == MarkdownEncoding::Gbk)?;
        if book.items.iter().any(|r| r.quote.is_empty()) {
            return Err(error("review-corrupt", "无法恢复批注引用的正文"));
        }
    }
    Ok(Arc::new(book))
}

fn store(content: &DocumentSnapshot, book: &Book, old: &Book, refs: &ReviewRefs) -> TextDocumentResult<ReviewRefs> {
    if book.items.is_empty() { return Ok(None); }
    if book.items == old.items { return Ok(*refs); }
    let locs = entries(content, refs)?;
    let mut result = Vec::with_capacity(book.items.len());
    let previous: HashMap<_,_> = old.items.iter().zip(&locs).map(|(r, loc)| (r.id.as_str(), (r, loc))).collect();
    for note in &book.items {
        if let Some(&(r, &(_, _, pos, size))) = previous.get(note.id.as_str()) {
            if r.body == note.body && r.detached == note.detached && r.resolved == note.resolved &&
                r.paragraph == note.paragraph && r.created == note.created &&
                (!r.detached || (r.quote == note.quote && r.prefix == note.prefix && r.suffix == note.suffix)) {
                result.push((note.from, note.to, pos, size));
                continue;
            }
        }
        // 已定位的摘录可以从该修订的正文按需取回。只在失联后保留最后一次有效摘录。
        let mut payload = note.clone();
        if !payload.detached {
            payload.quote.clear();
            payload.prefix.clear();
            payload.suffix.clear();
        }
        let data = serde_json::to_vec(&payload).map_err(|e| error("review-write", e.to_string()))?;
        result.push((note.from, note.to, content.added.append(&data)?, data.len()));
    }
    if locs == result { return Ok(*refs); }
    // 长文的撤销日志与 manifest 只持有一个位置索引引用，避免每次按键重复写入所有批注。
    let bytes = serde_json::to_vec(&result).map_err(|e| error("review-write", e.to_string()))?;
    Ok(Some((content.added.append(&bytes)?, bytes.len())))
}

pub(super) fn tail(content: &DocumentSnapshot, book: &Book, encoding: MarkdownEncoding) -> TextDocumentResult<String> {
    if book.items.is_empty() { return Ok(String::new()); }
    let crlf = content.read_range(0, 4096)?.windows(2).any(|w| w == b"\r\n");
    let encoded = if encoding == MarkdownEncoding::Gbk { book.encode_gbk(crlf) } else { book.encode(crlf) };
    encoded.map_err(|e| error("review-write", e))
}

impl Session {
    pub(super) fn store_reviews(&self, book: &Book) -> TextDocumentResult<ReviewRefs> {
        store(&self.current, book, &self.reviews, &self.manifest.review_index.current)
    }
    pub(super) fn mapped_reviews(&self, candidate: &DocumentSnapshot, edits: &[TreeEdit]) -> TextDocumentResult<Arc<Book>> {
        if self.reviews.items.is_empty() { return Ok(self.reviews.clone()); }
        let mut book = (*self.reviews).clone();
        let changes = edits.iter().rev().map(|e| (e.from, e.to, e.pieces.iter().map(Piece::len).sum())).collect::<Vec<_>>();
        book.rebase(&changes, |start, length| candidate.read_range(start, length), self.manifest.source_map.encoding == MarkdownEncoding::Gbk)?;
        Ok(Arc::new(book))
    }
}

impl MarkdownDocumentSessionManager {
    pub(crate) fn review_book(&self, owner: &str, document: &str, revision: u64) -> TextDocumentResult<Arc<Book>> {
        let handle = self.session(document)?;
        let session = lock(&handle)?;
        session.owner(owner)?;
        if revision != session.current.revision {
            return Err(TextDocumentError::revision_conflict(revision, session.current.revision));
        }
        Ok(session.reviews.clone())
    }

    pub(crate) fn change_review(&self, owner: &str, document: &str, revision: u64, change: Change, selection: MarkdownSelection) -> TextDocumentResult<MarkdownStatus> {
        let handle = self.session(document)?;
        let mut session = lock(&handle)?;
        session.owner(owner)?;
        session.ensure_editable()?;
        if revision != session.current.revision {
            return Err(TextDocumentError::revision_conflict(revision, session.current.revision));
        }
        validate_selection(&session.current, Some(&selection))?;
        let mut book = (*session.reviews).clone();
        book.body_len = session.current.len();
        let locate = |id: &str| session.reviews.items.iter().position(|r| r.id == id)
            .ok_or_else(|| error("review-missing", "批注已变更，请重新选择"));
        let attach = |book: &mut Book, id: Option<&str>, target: Target, body: &str| -> TextDocumentResult<()> {
            if target.document != document || target.revision != revision {
                return Err(error("review-stale", "正文已变更，请重新选择要批注的文字"));
            }
            book.attach(id, target.range, target.paragraph, body, |from, size| {
                session.current.read_range(from, size).map_err(|e| e.to_string())
            }).map_err(|e| error("review-invalid", e))
        };
        match change {
            Change::Add(target, body) => attach(&mut book, None, target, body.trim())?,
            Change::Reattach(id, target) => {
                let body = session.reviews.items[locate(&id)?].body.as_str();
                attach(&mut book, Some(&id), target, body)?;
            }
            Change::Delete(id) => { book.items.remove(locate(&id)?); }
            Change::Resolve(id, value) => book.items[locate(&id)?].resolved = value,
            Change::Edit(id, body) => {
                let body = body.trim();
                if body.is_empty() || body.len() > MAX_BODY_BYTES {
                    return Err(error("review-invalid", "批注不能为空或超过 8 KiB"));
                }
                book.items[locate(&id)?].body = body.into();
            }
        }
        if book.items == session.reviews.items { return Ok(session.status()); }
        tail(&session.current, &book, session.manifest.source_map.encoding)?;
        let record = HistoryRecord {
            reviews: None, templates_before: None, templates_after: None,
            previous_event: session.manifest.event, group: id("review"),
            parent_undo: session.manifest.undo, previous_redo: session.manifest.redo,
            edits: vec![], inverse: vec![], group_entries: vec![],
            selection_before: Some(selection.clone()), selection_after: Some(selection),
        };
        let tree = session.current.tree.clone();
        let status = session.publish(record, tree, HistoryPointer::This, HistoryPointer::Existing(None), Arc::new(book))?;
        session.active_group = None;
        drop(session);
        self.structure.edited(document, status.revision, &[]);
        self.writing_stats.invalidate(document, false);
        self.search.invalidate(document, None);
        Ok(status)
    }
}
