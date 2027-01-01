//! 自动目录派生只读不可变快照；最终提交复用原生事务、幂等确认与历史。
use super::*;
use crate::text_document::structure_index::{parser::{Block, MAX_SEMANTIC_BYTES}, scanner::Scanner, Identity, Query};

const LIMIT: usize = 32 * 1024 * 1024;
#[derive(Serialize, Deserialize)]
struct Baseline {
    signature: Vec<u8>,
    ranges: Vec<Range>,
    complete: bool,
}
#[derive(Serialize, Deserialize)]
struct Range {
    from: u64,
    to: u64,
    text: String,
    #[serde(default)]
    block_from: u64,
    #[serde(default)]
    block_to: u64,
}
#[cfg(test)]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TocResult {
    pub status: MarkdownStatus,
    pub changed: bool,
    pub native_edits: Option<Vec<serde_json::Value>>,
}
fn fail(message: &str) -> TextDocumentError {
    error("automatic-toc-incomplete", message)
}
fn signature(hash: &mut Sha256, level: u8, title: &str) {
    hash.update([level]);
    hash.update((title.len() as u64).to_le_bytes());
    hash.update(title.as_bytes());
}
// 当前索引和原文基线都只检查带目录标记的 HTML，避免把大图片当作未完成的目录。
fn toc_candidate(block: &Block) -> bool {
    block.kind == "toc_block" || (block.kind == "html_block" && block.has_toc)
}
fn ranges(snapshot: &DocumentSnapshot, block: &Block, limit: usize) -> TextDocumentResult<Vec<Range>> {
    if !toc_candidate(block) {
        return Ok(vec![]);
    }
    if block.mode != "semantic" || !block.semantic_complete {
        return Err(fail("目录所在语法块不完整，不能生成部分目录。"));
    }
    let length = block.to_byte.checked_sub(block.from_byte).ok_or_else(|| fail("目录结构范围无效。"))?;
    if length > limit as u64 { return Err(fail("目录语法块超过派生工作预算。")); }
    let text = String::from_utf8(
        snapshot.read_range(block.from_byte, length as usize)?,
    )
    .map_err(|_| fail("目录原文不是有效 UTF-8。"))?;
    let mut result = vec![];
    let mut start = None;
    let mut offset = 0;
    while offset < text.len() {
        let mut end = text[offset..].find(['\r', '\n']).map_or(text.len(), |at| offset + at);
        if text.as_bytes().get(end) == Some(&b'\r') { end += 1; }
        if text.as_bytes().get(end) == Some(&b'\n') { end += 1; }
        let line = &text[offset..end];
        let content = line.trim_end_matches(['\r', '\n']);
        match content.trim() {
            markdown_codec::TOC_OPEN => start = Some(offset),
            "<!-- /toc -->" => {
                if let Some(from) = start.take() {
                    let to = offset + content.len();
                    result.push(Range {
                        from: block.from_byte + from as u64,
                        to: block.from_byte + to as u64,
                        text: text[from..to].into(),
                        block_from: block.from_byte,
                        block_to: block.to_byte,
                    });
                }
            }
            _ => {}
        }
        offset = end;
    }
    if start.is_some() {
        return Err(fail("目录所在语法块不完整，不能生成部分目录。"));
    }
    Ok(result)
}
fn escape(text: &str) -> String {
    let mut result = String::new();
    for (offset, ch) in text.char_indices() {
        let entity = ch == '&'
            && text[offset + 1..].find(';').is_some_and(|end| {
                let body = &text[offset + 1..offset + 1 + end];
                !body.is_empty()
                    && body
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '#')
            });
        if "\\`*_~^<>[]$".contains(ch) || entity {
            result.push('\\');
        }
        result.push(ch);
    }
    result
}
#[cfg(test)]
fn map_position(position: u64, edits: &[MarkdownEdit], right: bool) -> u64 {
    let mut delta = 0_i64;
    for edit in edits {
        if position < edit.from_byte {
            break;
        }
        if position > edit.to_byte || (position == edit.to_byte && edit.from_byte != edit.to_byte) {
            delta += edit.inserted_text.len() as i64 - (edit.to_byte - edit.from_byte) as i64;
        } else {
            return edit.from_byte.saturating_add_signed(delta)
                + if right {
                    edit.inserted_text.len() as u64
                } else {
                    0
                };
        }
    }
    position.saturating_add_signed(delta)
}
// 目录和改动常在文件开头。只比较到两份快照进入同一段未改动正文的地方。
// 必须是扫描器已经封口的普通段，围栏、列表、Setext 标题等不能仅凭换行符判断。
// 读不到这个边界时放弃快速判断，仍走全局标题校验。
fn toc_prefix(snapshot: &DocumentSnapshot, tail: u64, count: u64, cancelled: &impl Fn() -> bool)
    -> Option<(u64, Vec<u8>)>
{
    const BUDGET: u64 = 64 * 1024;
    if tail > BUDGET { return None; }
    let mut scanner = Scanner::new(snapshot.revision, 0, 1);
    let mut pos = 0;
    let mut hash = Sha256::new();
    let mut found = 0;
    while pos < snapshot.len().min(BUDGET) && !cancelled() {
        let bytes = snapshot.read_range(pos, (snapshot.len().min(BUDGET) - pos).min(16384) as usize).ok()?;
        let len = std::str::from_utf8(&bytes).map(|s| s.len()).unwrap_or_else(|e| e.valid_up_to());
        if len == 0 { break; }
        pos += len as u64;
        let batch = scanner.push(std::str::from_utf8(&bytes[..len]).ok()?, pos == snapshot.len()).ok()?;
        for block in batch.blocks {
            if !block.semantic_complete || block.mode != "semantic" { return None; }
            for heading in &block.headings { signature(&mut hash, heading.level, &heading.title); }
            if toc_candidate(&block) { found += ranges(snapshot, &block, BUDGET as usize).ok()?.len() as u64; }
            if block.from_byte >= tail && block.kind == "paragraph_open" && found == count {
                return Some((block.to_byte - tail, hash.finalize().to_vec()));
            }
        }
    }
    None
}

impl Session {
    /// 旧、新正文的变化范围各向外扩展标记长度减一，恰好涵盖跨接缝的所有匹配。
    /// 不在提交路径扫描大段正文，也不让探测失败阻止用户保存。
    pub(super) fn toc_markers_after(
        &self, next: &DocumentSnapshot, change: Option<crate::text_document::structure_index::Invalidation>,
    ) -> Option<u64> {
        use markdown_codec::{TOC_OPEN, TocMarkers};
        let Some(change) = change else { return self.toc_markers; };
        let overlap = TOC_OPEN.len() as u64 - 1;
        let start = change.from.saturating_sub(overlap);
        let count = |snapshot: &DocumentSnapshot, end: u64| {
            let len = end.saturating_add(overlap).min(snapshot.len()).checked_sub(start)?;
            if len > 64 * 1024 { return None; }
            let mut markers = TocMarkers::default();
            markers.feed(&snapshot.read_range(start, len as usize).ok()?);
            Some(markers.count)
        };
        let end = change.to.checked_add_signed(change.delta)?;
        if next.len() != self.current.len().checked_add_signed(change.delta)? { return None; }
        if start == 0 && end >= next.len().saturating_sub(overlap) { return count(next, end); }
        let old = self.toc_markers?;
        let kept = if old == 0 { 0 } else { old.checked_sub(count(&self.current, change.to)?)? };
        kept.checked_add(count(next, end)?)
    }
}

impl MarkdownDocumentSessionManager {
    pub(crate) fn may_have_toc(
        &self, owner: &str, document: &str, revision: u64, cancelled: impl Fn() -> bool,
    ) -> TextDocumentResult<bool> {
        let handle = self.session(document)?;
        let check = |session: &Session| {
            session.owner(owner)?;
            if session.current.revision != revision {
                return Err(TextDocumentError::revision_conflict(revision, session.current.revision));
            }
            Ok(())
        };
        let snapshot = {
            let session = lock(&handle)?;
            check(&session)?;
            if let Some(count) = session.toc_markers { return Ok(count != 0); }
            session.current.clone()
        };
        // 批量替换等大改动仅在后台补查，读取期间不占用会话锁。
        let mut markers = markdown_codec::TocMarkers::default();
        let mut reader = snapshot.reader();
        let mut buffer = vec![0; 64 * 1024];
        loop {
            if cancelled() { return Err(error("cancelled", "目录检查已取消")); }
            let len = reader.read(&mut buffer)?;
            if len == 0 { break; }
            markers.feed(&buffer[..len]);
        }
        let mut session = lock(&handle)?;
        check(&session)?;
        session.toc_markers = Some(markers.count);
        Ok(markers.count != 0)
    }

    pub(crate) fn needs_toc_index(
        &self, owner: &str, document: &str, revision: u64, cancelled: impl Fn() -> bool,
    ) -> TextDocumentResult<bool> {
        if !self.may_have_toc(owner, document, revision, &cancelled)? { return Ok(false); }
        let handle = self.session(document)?;
        let (current, original_len, count) = {
            let session = lock(&handle)?;
            session.owner(owner)?;
            if session.current.revision != revision {
                return Err(TextDocumentError::revision_conflict(revision, session.current.revision));
            }
            // 曾经自动更新过的目录，在撤销标题时可能要还原手写文本。
            if session.manifest.derived { return Ok(true); }
            let Some(count) = session.toc_markers else { return Ok(true); };
            (session.current.clone(), session.manifest.body_length(), count)
        };
        let Some((piece, _)) = current.tree.piece_at(current.len().saturating_sub(1)) else { return Ok(true); };
        let PieceSource::Original { offset, length } = piece.source else { return Ok(true); };
        if offset + length != original_len { return Ok(true); }
        let mut original = current.clone();
        original.tree = PieceTree::from_original(original_len);
        original.revision = 0;
        let Some(before) = toc_prefix(&original, offset, count, &cancelled) else { return Ok(true); };
        Ok(toc_prefix(&current, current.len() - length, count, &cancelled) != Some(before))
    }

    /// 只从快照和分页索引生成补丁。调用方必须在提交前再次核对修订和输入队列。
    pub(crate) fn prepare_structure_toc(
        &self,
        owner: &str,
        identity: Identity,
        budget: usize,
        cancelled: impl Fn() -> bool,
    ) -> TextDocumentResult<Vec<MarkdownEdit>> {
        let limit = budget.min(LIMIT);
        if limit == 0 { return Err(fail("目录派生工作预算为空。")); }
        let check_cancel = || {
            if cancelled() { Err(error("cancelled", "目录准备已取消")) } else { Ok(()) }
        };
        check_cancel()?;
        let handle = self.session(&identity.document_id)?;
        let (snapshot, original, has_derived) = {
            let session = lock(&handle)?;
            session.owner(owner)?;
            if session.current.revision != identity.revision {
                return Err(TextDocumentError::revision_conflict(identity.revision, session.current.revision));
            }
            let mut original = session.current.clone();
            original.tree = PieceTree::from_original(session.manifest.body_length());
            original.revision = 0;
            (session.current.clone(), original, session.manifest.derived)
        };
        let progress = self.query_structure(owner, identity.clone(), Query::Progress)?;
        if progress.state != "ready" {
            return Err(fail("结构索引尚未完成。"));
        }
        let mut current_ranges = vec![];
        let mut range_bytes = 0;
        let mut scanned_bytes = 0u64;
        let mut cursor = None;
        loop {
            check_cancel()?;
            let page =
                self.query_structure(owner, identity.clone(), Query::TocBlocks { cursor })?;
            if page.fragment.is_some() {
                return Err(fail("单块结构详情过大，目录派生尚不能处理此块。"));
            }
            for item in page.items {
                let block: Block =
                    serde_json::from_value(item).map_err(|_| fail("目录结构记录无效。"))?;
                if !toc_candidate(&block) { continue; }
                scanned_bytes = scanned_bytes.saturating_add(block.to_byte.saturating_sub(block.from_byte));
                if scanned_bytes > limit as u64 { return Err(fail("目录候选块超过派生扫描预算。")); }
                for range in ranges(&snapshot, &block, limit)? {
                    range_bytes += range.text.len() + std::mem::size_of::<Range>();
                    if range_bytes > limit { return Err(fail("目录原文超过派生工作预算。")); }
                    current_ranges.push(range);
                }
            }
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        if current_ranges.is_empty() || identity.revision == 0 {
            return Ok(Vec::new());
        }
        if !progress.semantic_complete {
            return Err(fail("部分语法尚未完整识别，不能写入不完整目录。"));
        }
        let baseline: Baseline =
            if let Some(value) = self.structure.toc_baseline(owner, &identity, None)? {
                serde_json::from_str(&value).map_err(|_| fail("原始目录记录损坏。"))?
            } else {
                let mut scanner = Scanner::new(0, 0, 1);
                let mut offset = 0;
                let mut hash = Sha256::new();
                let mut baseline = Baseline {
                    signature: vec![],
                    ranges: vec![],
                    complete: true,
                };
                let mut bytes = 0;
                loop {
                    check_cancel()?;
                    self.status(owner, &identity.document_id)
                        .and_then(|status| {
                            if status.revision == identity.revision {
                                Ok(status)
                            } else {
                                Err(TextDocumentError::revision_conflict(
                                    identity.revision,
                                    status.revision,
                                ))
                            }
                        })?;
                    let chunk = original
                        .read_range(offset, 16384.min((original.len() - offset) as usize))?;
                    let length = std::str::from_utf8(&chunk)
                        .map(|s| s.len())
                        .unwrap_or_else(|e| e.valid_up_to());
                    if length == 0 && offset < original.len() {
                        return Err(fail("原始目录读取没有前进。"));
                    }
                    offset += length as u64;
                    let batch = scanner
                        .push(
                            std::str::from_utf8(&chunk[..length])
                                .map_err(|_| fail("原始目录编码无效。"))?,
                            offset == original.len(),
                        )
                        .map_err(|e| fail(&e))?;
                    for block in batch.blocks {
                        baseline.complete &= block.semantic_complete;
                        for heading in &block.headings {
                            signature(&mut hash, heading.level, &heading.title);
                        }
                        for range in ranges(&original, &block, limit)? {
                            bytes += range.text.len();
                            baseline.ranges.push(range);
                        }
                    }
                    if bytes > limit {
                        return Err(fail("原始目录超过派生事务预算。"));
                    }
                    if offset == original.len() {
                        break;
                    }
                }
                baseline.signature = hash.finalize().to_vec();
                let serialized = serde_json::to_string(&baseline)
                    .map_err(|_| fail("原始目录记录序列化失败。"))?;
                check_cancel()?;
                self.structure
                    .toc_baseline(owner, &identity, Some(&serialized))?;
                baseline
            };
        if !baseline.complete {
            return Err(fail("原始标题语义不完整，不能确认目录恢复条件。"));
        }
        let mut hash = Sha256::new();
        let mut content = String::new();
        let mut cursor = None;
        loop {
            check_cancel()?;
            let page = self.query_structure(owner, identity.clone(), Query::Outline { cursor })?;
            for heading in page.items {
                let title = heading["title"]
                    .as_str()
                    .ok_or_else(|| fail("标题内容缺失。"))?;
                let level = heading["level"].as_u64().unwrap_or(1) as u8;
                signature(&mut hash, level, title);
                if !content.is_empty() {
                    content.push('\n');
                }
                content.push_str(&format!(
                    "{}- [{}](#{})",
                    "  ".repeat(level.saturating_sub(1) as usize),
                    escape(title),
                    heading["id"]
                        .as_str()
                        .ok_or_else(|| fail("标题锚点缺失。"))?
                ));
                if content.len() > limit {
                    return Err(fail("生成目录超过派生事务预算。"));
                }
            }
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        let same = hash.finalize().as_slice() == baseline.signature;
        if same && !has_derived && current_ranges.len() == baseline.ranges.len() {
            return Ok(Vec::new());
        }
        let mut edits = vec![];
        let mut generated_bytes = 0;
        let mut block_growth = std::collections::BTreeMap::<(u64, u64), i128>::new();
        for (i, range) in current_ranges.into_iter().enumerate() {
            let newline = if range.text.contains("\r\n") {
                "\r\n"
            } else if range.text.contains('\n') {
                "\n"
            } else if range.text.contains('\r') {
                "\r"
            } else {
                "\n"
            };
            let generated = format!(
                "<!-- toc -->{newline}{}{}<!-- /toc -->",
                content.replace('\n', newline),
                if content.is_empty() { "" } else { newline }
            );
            let inserted_text = if same {
                baseline
                    .ranges
                    .get(i)
                    .map(|range| range.text.clone())
                    .unwrap_or(generated)
            } else {
                generated
            };
            generated_bytes += inserted_text.len();
            if generated_bytes > limit {
                return Err(fail("目录派生事务超过预算。"));
            }
            if inserted_text != range.text {
                *block_growth.entry((range.block_from, range.block_to)).or_default() +=
                    inserted_text.len() as i128 - (range.to - range.from) as i128;
                edits.push(MarkdownEdit {
                    from_byte: range.from,
                    to_byte: range.to,
                    inserted_text,
                });
            }
        }
        for ((from, to), growth) in block_growth {
            let length = to.checked_sub(from).ok_or_else(|| fail("目录结构范围无效。"))?;
            if length as i128 + growth > MAX_SEMANTIC_BYTES as i128 {
                return Err(fail("更新后的目录结构块超过语义窗口预算。"));
            }
        }
        check_cancel()?;
        Ok(edits)
    }

    #[cfg(test)]
    pub(crate) fn materialize_structure_toc(
        &self,
        owner: &str,
        identity: Identity,
        operation_id: String,
        edit_generation: u64,
        selection: Option<MarkdownSelection>,
    ) -> TextDocumentResult<TocResult> {
        let handle = self.session(&identity.document_id)?;
        let fingerprint: [u8; 32] = Sha256::digest(
            serde_json::to_vec(&(&identity, edit_generation, &selection))
                .map_err(|_| fail("目录事务参数无效。"))?,
        )
        .into();
        {
            let session = lock(&handle)?;
            session.owner(owner)?;
            if let Some((_, old, status)) = session.toc_ack.iter().find(|(id, _, _)| *id == operation_id) {
                if *old != fingerprint {
                    return Err(error("operation-conflict", "目录操作身份已用于其它参数"));
                }
                return Ok(TocResult { native_edits: None, changed: status.revision != identity.revision, status: status.clone() });
            }
        }
        let edits = self.prepare_structure_toc(owner, identity.clone(), LIMIT, || false)?;
        if edits.is_empty() {
            return Ok(TocResult { native_edits: Some(vec![]), status: self.status(owner, &identity.document_id)?, changed: false });
        }
        let mapped = selection.as_ref().map(|selection| MarkdownSelection {
            anchor_byte: map_position(
                selection.anchor_byte,
                &edits,
                selection.anchor_byte >= selection.head_byte,
            ),
            head_byte: map_position(
                selection.head_byte,
                &edits,
                selection.head_byte >= selection.anchor_byte,
            ),
        });
        let native_edits = (edits.len() <= 256).then(|| edits.iter().map(|edit| serde_json::json!({
            "fromByte":edit.from_byte,"toByte":edit.to_byte,"insertedBytes":edit.inserted_text.len()
        })).collect());
        let status = self.apply(
            owner,
            MarkdownTransaction {
                template_update: None,
                derived: true,
                document_id: identity.document_id.clone(),
                base_revision: identity.revision,
                operation_id: operation_id.clone(),
                history_group_id: "automatic-toc".into(),
                edits,
                selection_before: selection,
                selection_after: mapped,
            },
        )?;
        let mut session = lock(&handle)?;
        session.owner(owner)?;
        session
            .toc_ack
            .push_back((operation_id, fingerprint, status.clone()));
        while session.toc_ack.len() > 64 {
            session.toc_ack.pop_front();
        }
        Ok(TocResult {
            native_edits,
            changed: status.revision != identity.revision,
            status,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn indexed(manager: &MarkdownDocumentSessionManager, status: &MarkdownStatus) -> Identity {
        let identity = manager
            .start_structure("main", &status.document_id, status.revision)
            .unwrap();
        let start = std::time::Instant::now();
        loop {
            let result = manager
                .query_structure("main", identity.clone(), Query::Progress)
                .unwrap();
            assert_ne!(result.state, "failed");
            if result.state == "ready" {
                break;
            }
            assert!(start.elapsed().as_secs() < 10);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        identity
    }
    fn rename_heading(body: &str, budget: usize) -> TextDocumentResult<Vec<MarkdownEdit>> {
        let root = std::env::temp_dir().join(id("nomo-toc-html"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        let initial = manager.open("main", None, Some(format!("# A\n\n{body}"))).unwrap();
        let renamed = manager.apply("main", MarkdownTransaction {
            template_update: None,
            derived: false,
            document_id: initial.document_id.clone(),
            base_revision: 0,
            operation_id: "rename".into(),
            history_group_id: "rename".into(),
            edits: vec![MarkdownEdit { from_byte: 2, to_byte: 3, inserted_text: "B".into() }],
            selection_before: None,
            selection_after: None,
        }).unwrap();
        let result = manager.prepare_structure_toc("main", indexed(&manager, &renamed), budget, || false);
        manager.close("main", &initial.document_id, true).unwrap();
        drop(manager);
        let _ = fs::remove_dir_all(root);
        result
    }

    #[test]
    fn handwritten_toc_can_skip_index_only_after_boundaries_and_headings_match() {
        let root = std::env::temp_dir().join(id("nomo-toc-prefix"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        let start = "# Intro\r\n\r\n<!-- toc -->\r\nHandwritten\r\n<!-- /toc -->\r\n\r\n";
        let source = format!("{start}one\r\n\r\ntwo\r\n\r\n{}# Last\n", "body\n\n".repeat(20_000));
        for (i, (at, text, expected)) in [
            (start.len() + 1, "中", false), (2, "renamed", true),
            (start.len(), "~~~\n", true), (start.len() + 3, "\n=====", true),
            (start.len(), "<!-- toc -->\n<!-- /toc -->\n\n", true),
            (start.len() + 90_000, "Q", true),
        ].into_iter().enumerate() {
            let initial = manager.open("main", None, Some(source.clone())).unwrap();
            let doc = &initial.document_id;
            manager.apply("main", MarkdownTransaction {
                template_update: None, derived: false, document_id: doc.clone(), base_revision: 0,
                operation_id: format!("edit-{i}"), history_group_id: "edit".into(),
                edits: vec![MarkdownEdit { from_byte: at as u64, to_byte: at as u64, inserted_text: text.into() }],
                selection_before: None, selection_after: None,
            }).unwrap();
            assert_eq!(manager.needs_toc_index("main", doc, 1, || false).unwrap(), expected, "{i}");
            manager.close("main", doc, true).unwrap();
        }
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn toc_preflight_tracks_seams_history_and_large_edits_without_index() {
        let root = std::env::temp_dir().join(id("nomo-toc-marker"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        let prefix = "中\r\n".repeat(20_000);
        let at = prefix.len() as u64 + 6;
        let initial = manager.open("main", None, Some(format!("{prefix}<!-- tXoc -->\nold\n<!-- /toc -->\n"))).unwrap();
        let doc = &initial.document_id;
        let probe = |rev| manager.may_have_toc("main", doc, rev, || panic!("unexpected full scan")).unwrap();
        let edit = |rev, from_byte, to_byte, text: &str| manager.apply("main", MarkdownTransaction {
            template_update: None, derived: false, document_id: doc.clone(), base_revision: rev,
            operation_id: format!("change-{rev}"), history_group_id: format!("edit-{rev}"),
            edits: vec![MarkdownEdit { from_byte, to_byte, inserted_text: text.into() }],
            selection_before: None, selection_after: None,
        }).unwrap();
        assert!(!probe(0));
        edit(0, at, at + 1, "");
        assert!(probe(1));
        manager.history("main", doc, 1, false).unwrap();
        assert!(!probe(2));
        manager.history("main", doc, 2, true).unwrap();
        assert!(probe(3));
        edit(3, at, at, "x");
        assert!(!probe(4));
        edit(4, 0, 0, &format!("{prefix}<!-- toc -->"));
        assert_eq!(manager.may_have_toc("main", doc, 5, || true).unwrap_err().code, "cancelled");
        assert!(manager.may_have_toc("main", doc, 5, || false).unwrap());
        assert!(probe(5));
        assert!(manager.may_have_toc("main", doc, 4, || false).is_err());
        assert!(lock(&manager.session(doc).unwrap()).unwrap().index_owner.is_none());
        manager.close("main", doc, true).unwrap();
        drop(manager);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn native_toc_ignores_unrelated_html_but_keeps_nested_markers() {
        let long = format!("<div>\n{}\n</div>\n\n", "x".repeat(80_000));
        assert!(rename_heading(&long, 1024).unwrap().is_empty());
        let image = format!("<p align=\"center\">\n  <img src=\"data:image/gif;base64,{}\">\n</p>\n\n", "R0lG".repeat(20_000));
        assert!(rename_heading(&image, 1024).unwrap().is_empty());

        let other = format!("<p>{}</p>\n\n", "x".repeat(2048));
        let nested = "<div>\n<!-- toc -->\nold\n<!-- /toc -->\n</div>\n";
        let edits = rename_heading(&format!("{image}{other}{nested}"), 1024).unwrap();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].from_byte, ("# A\n\n".len() + image.len() + other.len() + "<div>\n".len()) as u64);
        assert_eq!(edits[0].inserted_text, "<!-- toc -->\n- [B](#b)\n<!-- /toc -->");
    }

    #[test]
    fn native_toc_rejects_incomplete_markers_and_incomplete_heading_index() {
        let toc = "<!-- toc -->\nold\n<!-- /toc -->\n\n";
        let large = "x".repeat(80_000);
        for body in [
            format!("  <!-- toc -->\r\n{large}\r\n<!-- /toc -->\r\n"),
            format!("<div>\n{large}\n<!-- toc -->\nold\n<!-- /toc -->\n</div>\n"),
            format!("{toc}<!-- toc -->\nunfinished\n"),
            format!("{toc}<div>\n{large}\n</div>\n\n"),
        ] {
            let error = rename_heading(&body, 1024 * 1024).expect_err("不能写入部分目录");
            assert_eq!(error.code, "automatic-toc-incomplete");
        }
    }

    #[test]
    fn native_toc_preserves_original_restores_history_and_retries_idempotently() {
        let root = std::env::temp_dir().join(id("nomo-native-toc"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        let text =
            "# Alpha\r\n\r\n<!-- toc -->\r\n  - [custom](#alpha)\r\n<!-- /toc -->\r\n\r\nbody\r\n";
        let initial = manager.open("main", None, Some(text.into())).unwrap();
        let body = manager
            .apply(
                "main",
                MarkdownTransaction {
                    template_update: None,
                    derived: false,
                    document_id: initial.document_id.clone(),
                    base_revision: 0,
                    operation_id: "body".into(),
                    history_group_id: "body".into(),
                    edits: vec![MarkdownEdit {
                        from_byte: initial.byte_length,
                        to_byte: initial.byte_length,
                        inserted_text: "more\r\n".into(),
                    }],
                    selection_before: None,
                    selection_after: None,
                },
            )
            .unwrap();
        let no_change = manager
            .materialize_structure_toc("main", indexed(&manager, &body), "toc-body".into(), 1, None)
            .unwrap();
        assert!(!no_change.changed);
        assert!(!no_change.status.has_derived_edits);
        let renamed = manager
            .apply(
                "main",
                MarkdownTransaction {
                    template_update: None,
                    derived: false,
                    document_id: initial.document_id.clone(),
                    base_revision: body.revision,
                    operation_id: "rename".into(),
                    history_group_id: "rename".into(),
                    edits: vec![MarkdownEdit {
                        from_byte: 2,
                        to_byte: 7,
                        inserted_text: "中文".into(),
                    }],
                    selection_before: None,
                    selection_after: None,
                },
            )
            .unwrap();
        let identity = indexed(&manager, &renamed);
        let result = manager
            .materialize_structure_toc(
                "main",
                identity.clone(),
                "toc-rename".into(),
                2,
                Some(MarkdownSelection {
                    anchor_byte: renamed.byte_length,
                    head_byte: renamed.byte_length,
                }),
            )
            .unwrap();
        assert!(result.changed);
        let content = manager
            .read_window(
                "main",
                &result.status.document_id,
                result.status.revision,
                0,
                result.status.byte_length,
            )
            .unwrap()
            .text;
        assert!(content.contains("<!-- toc -->\r\n- [中文](#中文)\r\n<!-- /toc -->"));
        assert_eq!(
            result.status.selection.as_ref().unwrap().head_byte,
            result.status.byte_length
        );
        let retry = manager
            .materialize_structure_toc(
                "main",
                identity,
                "toc-rename".into(),
                2,
                Some(MarkdownSelection {
                    anchor_byte: renamed.byte_length,
                    head_byte: renamed.byte_length,
                }),
            )
            .unwrap();
        assert_eq!(retry.status.revision, result.status.revision);
        let undone = manager
            .history(
                "main",
                &result.status.document_id,
                result.status.revision,
                false,
            )
            .unwrap();
        let restored = manager
            .materialize_structure_toc(
                "main",
                indexed(&manager, &undone),
                "toc-restore".into(),
                3,
                None,
            )
            .unwrap();
        let content = manager
            .read_window(
                "main",
                &restored.status.document_id,
                restored.status.revision,
                0,
                restored.status.byte_length,
            )
            .unwrap()
            .text;
        assert_eq!(content, format!("{text}more\r\n"));
        manager.close("main", &initial.document_id, true).unwrap();
        drop(manager);
        let _ = fs::remove_dir_all(root);
    }
}
