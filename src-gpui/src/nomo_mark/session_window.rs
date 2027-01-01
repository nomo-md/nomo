//! GPUI 的原版窗口会话适配。沿用原生索引分页；原文分片仅探测边界，不扫描全文建立索引。
//! 分组容量与 Web 宿主共用 viewportPolicy.json；全局服务始终调用原版会话。
use super::{native_port::NativeWindowPort, protocol::*};
use crate::text_document::{StructureIdentity, StructureQuery};
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewportPolicy {
    pub base_screens: usize,
    pub forward_screens: usize,
    pub retain_screens: usize,
    pub quiet_ms: u64,
    pub batch_ms: u64,
    pub group_bytes: u64,
    pub group_blocks: usize,
}
impl ViewportPolicy {
    pub fn extends_group(&self, current: u64, next: u64) -> bool {
        current < self.group_bytes && next <= crate::text_document::MAX_EXTENDED_BYTES as u64
    }
}
pub fn policy() -> &'static ViewportPolicy {
    static POLICY: std::sync::OnceLock<ViewportPolicy> = std::sync::OnceLock::new();
    POLICY.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../resources/viewportPolicy.json"
        ))
        .expect("shared viewport policy")
    })
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Block {
    from_byte: u64,
    to_byte: u64,
    mode: String,
    kind: String,
    semantic_complete: bool,
    references: Vec<String>,
    #[serde(default)]
    table_slice: Option<crate::text_document::TableSlice>,
    #[serde(default)]
    list_start: Option<u64>,
    #[serde(default)]
    code_slice: Option<crate::text_document::CodeSlice>,
}
pub(super) enum SegmentContent { Table, CodeBody }
#[derive(Debug, PartialEq, Eq)]
pub struct ResolvedAnchor {
    pub byte: u64,
    pub is_heading: bool,
}
pub struct LoadedWindow {
    pub input: DocumentWindow,
    pub context: WindowContext,
    pub total_bytes: u64,
    pub index: StructureIdentity,
}
pub(super) struct PublishedGroups {
    pub groups: Vec<super::viewport_model::Group>,
    pub total_bytes: u64,
    pub complete: bool,
}
#[derive(Clone, Default)]
pub struct WindowRequest {
    cancelled: Arc<AtomicBool>,
}
impl WindowRequest {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    pub(crate) fn is_cancelled(&self) -> bool { self.cancelled.load(Ordering::Acquire) }
    pub(crate) fn check(&self) -> Result<(), ControlError> {
        if self.is_cancelled() {
            Err(ControlError::Stale)
        } else {
            Ok(())
        }
    }
}
fn host_error(error: impl std::fmt::Display) -> ControlError {
    ControlError::HostFailure(error.to_string())
}
pub(super) fn structure_error(error: crate::text_document::TextDocumentError) -> ControlError {
    match error.code {
        "revision-conflict" | "structure-cancelled" | "structure-generation-expired" => ControlError::Stale,
        _ => host_error(error),
    }
}

impl NativeWindowPort {
    pub(super) fn image_before_blank_window(&self, revision: u64, boundary: u64, at: u64, request: &WindowRequest)
        -> Result<Option<(LoadedWindow, DocumentSelection)>, ControlError> {
        let loaded = self.load_nearby_group(revision, boundary - 1, request)?;
        // 直接复用后台为内嵌图片准备的解析结果，不拼接两窗或重复解析 Base64。
        if loaded.input.to_byte == boundary && let WindowContext::Prepared(prepared) = &loaded.context
            && prepared.0.context.embedded_line
            && let Some(end) = super::editing_rules::standalone_image_end(
                &prepared.0, loaded.input.text.len(), if at == boundary { 2 } else { 1 })
        {
            let caret = DocumentSelection::caret(loaded.input.from_byte + end as u64);
            return Ok(Some((loaded, caret)));
        }
        Ok(None)
    }

    pub(super) fn delete_edge_heading(&self, revision: u64, heading: Range<u64>, total: u64)
        -> Result<Option<super::commands::EditResult>, ControlError> {
        let before = self.read_window(revision, heading.start.saturating_sub(5)..heading.start)?;
        let after = self.read_window(revision, heading.end..heading.end.saturating_add(5).min(total))?;
        if (!before.text.is_empty() && !before.text.ends_with('\n'))
            || (!after.text.is_empty() && !after.text.starts_with(['\r', '\n'])) {
            // 窗口截在一条长行中，局部看见的标记不能代表完整空标题。
            return Ok(None);
        }
        Ok(Some(super::editing_rules::remove_heading_line(heading, &before.text, &after.text)))
    }

    /// A single indexed block can exceed a response page (e.g. a long heading
    /// or many references). Assemble just that item on the requesting worker.
    fn block_page(&self, index: &StructureIdentity, range: Range<u64>, mut cursor: Option<crate::text_document::StructureCursor>,
        request: &WindowRequest) -> Result<crate::text_document::StructureResponse, ControlError> {
        let mut json = String::new();
        loop {
            request.check()?;
            let mut page = self.manager.query_structure(&self.owner, index.clone(), StructureQuery::Blocks {
                from_byte: range.start, to_byte: range.end, cursor,
            }).map_err(structure_error)?;
            let Some(part) = page.fragment.take() else { return Ok(page); };
            if json.len() + part.len() > 32 * 1024 * 1024 {
                return Err(ControlError::NeedsContext("单个结构项超过元数据预算".into()));
            }
            json.push_str(&part);
            let next = page.next.as_ref().ok_or(ControlError::InvalidRange)?;
            if next.offset == 0 {
                page.items.push(serde_json::from_str(&json).map_err(host_error)?);
                return Ok(page);
            }
            if next.offset != json.len() { return Err(ControlError::InvalidRange); }
            cursor = page.next;
        }
    }

    /// 读取索引分页，给原文结构补充分片几何；每个切分点至多探测一个 UTF-8/CRLF 边界。
    pub fn window_groups(&self, revision: u64, retained: &[(u64, u64)], request: &WindowRequest) -> Result<Vec<super::viewport_model::Group>, ControlError> {
        let index = self.ready_index(revision, request)?;
        let total = self.status()?.byte_length;
        self.groups_from_index(revision, index, 0..total, false, retained, request)
    }
    /// 只续取已经发布的连续前缀；未索引尾部由视口占位，不等待全文完成。
    pub(super) fn published_groups(&self, revision: u64, from: u64, through: u64, retained: &[(u64, u64)], request: &WindowRequest) -> Result<PublishedGroups, ControlError> {
        let index = self.wait_index(revision, Some(through), request)?;
        let progress = self.manager.query_structure(&self.owner, index.clone(), StructureQuery::Progress).map_err(structure_error)?;
        match progress.state.as_str() {
            "ready" | "building" => {},
            "cancelled" => return Err(ControlError::Stale),
            _ => return Err(host_error(progress.failure.unwrap_or(progress.state))),
        }
        let complete = progress.state == "ready";
        let groups = self.groups_from_index(revision, index, from..progress.indexed_bytes, !complete, retained, request)?;
        if complete && groups.last().map_or(from,|group|group.to)!=progress.total_bytes {
            return Err(ControlError::NeedsContext("索引未提供连续文档尾部".into()));
        }
        Ok(PublishedGroups { groups, total_bytes: progress.total_bytes, complete })
    }
    fn groups_from_index(&self, revision: u64, index: StructureIdentity, range: Range<u64>, building: bool, retained: &[(u64, u64)], request: &WindowRequest) -> Result<Vec<super::viewport_model::Group>, ControlError> {
        request.check()?;
        if self.status()?.revision != revision { return Err(ControlError::Stale); }
        if range.is_empty() { return Ok(Vec::new()); }
        use super::viewport_model::push_group;
        let chunk_bytes = policy().group_bytes.saturating_sub(8).max(8);
        let mut result = Vec::new();
        let mut at = range.start;
        // 一页处理完立即释放。相邻页共享末组，不能让 SQL 分页成为新的断段边界。
        while at < range.end {
            request.check()?;
            let page = self.manager.query_structure(&self.owner, index.clone(), StructureQuery::ViewportBlocks {
                from_byte: at, to_byte: range.end,
            }).map_err(structure_error)?;
            let next = page.summaries.last().map_or(at, |block| block.to_byte);
            if next <= at {
                return Err(ControlError::NeedsContext("索引未提供连续窗口范围".into()));
            }
            at = next;
            for mut block in page.summaries {
                if block.mode == "object" {
                    block.mode = "semantic".into();
                    if block.kind != "embedded_image" { block.kind = "node_slice".into(); }
                    block.semantic_complete = true;
                }
                if block.mode == "semantic" && block.semantic_complete && block.kind != "native_region" {
                    if block.from_byte < range.start || block.to_byte > range.end { return Err(ControlError::Stale); }
                    push_group(&mut result, block, retained)?;
                    continue;
                }
                let mut from = block.from_byte.max(range.start);
                let end = block.to_byte.min(range.end);
                while from < end {
                    request.check()?;
                    let mut nominal = (block.from_byte + ((from - block.from_byte) / chunk_bytes + 1) * chunk_bytes).min(block.to_byte);
                    // 正在增长的超大结构只发布完整原文分片，不能把暂时的尾端固定成窗口边界。
                    if building && block.to_byte >= range.end && nominal >= end
                        && end - from < chunk_bytes { break; }
                    nominal = nominal.min(end);
                    let mut to = self.source_boundary(revision, nominal)?;
                    if to <= from {
                        nominal = nominal.saturating_add(chunk_bytes).min(end);
                        to = self.source_boundary(revision, nominal)?;
                    }
                    for &(start, end) in retained {
                        if end.saturating_sub(start) > policy().group_bytes { continue; }
                        for boundary in [start, end] {
                            if boundary > from && boundary < to { to = boundary; }
                        }
                    }
                    if to <= from { return Err(ControlError::InvalidRange); }
                    let id = format!("{}:source:{from}", block.id);
                    let span = block.to_byte - block.from_byte;
                    let lines = block.to_line.saturating_sub(block.from_line);
                    let estimate = |byte| lines.saturating_mul(byte - block.from_byte) / span;
                    let object = block.mode == "object_pages";
                    // 超大对象按字节分页，卡片只在首页占一个正文编号。原文页沿用换行数。
                    let fixed = if object {
                        u32::from(from == block.from_byte && !matches!(block.kind.as_str(), "math_display" | "fence"))
                    } else { (estimate(to) - estimate(from)) as u32 };
                    push_group(&mut result, super::viewport_model::BlockSummary {
                        id, from_byte: from, to_byte: to,
                        body_rows: crate::text_document::BodyRows { fixed, soft: 0 },
                        from_line: if from == block.from_byte || lines == 0 { block.from_line } else { 0 },
                        to_line: if to == block.to_byte || lines == 0 { block.to_line } else { 0 },
                        estimated_lines: Some(estimate(to) - estimate(from)),
                        mode: if object { "semantic" } else { "raw" }.into(),
                        kind: if object { "node_slice" } else { "source_window" }.into(), semantic_complete: object,
                        layout_units: 1, table_slice: None, code_slice: None, list_start: None,
                    }, retained)?;
                    from = to;
                }
            }
        }
        request.check()?;
        if self.status()?.revision != revision { return Err(ControlError::Stale); }
        Ok(result)
    }
    /// 仅探测切分点所在的 UTF-8/CRLF 边界，不读取或扫描整块正文。
    fn source_boundary(&self, revision: u64, byte: u64) -> Result<u64, ControlError> {
        Ok(self.read_window(revision, byte..byte)?.from_byte)
    }
    fn load_source_group(
        &self, revision: u64, byte: u64, block: Range<u64>, limit: Option<u64>,
        request: &WindowRequest, index: StructureIdentity,
    ) -> Result<LoadedWindow, ControlError> {
        request.check()?;
        let chunk_bytes = policy().group_bytes.saturating_sub(8).max(8);
        let (from, to) = if let Some(to) = limit {
            (byte, to)
        } else {
            let mut nominal = block.start + (byte.saturating_sub(block.start) / chunk_bytes) * chunk_bytes;
            let mut from = self.source_boundary(revision, nominal)?;
            let mut to = self.source_boundary(revision, nominal.saturating_add(chunk_bytes).min(block.end))?;
            if to <= byte && to < block.end {
                nominal = nominal.saturating_add(chunk_bytes);
                from = to;
                to = self.source_boundary(revision, nominal.saturating_add(chunk_bytes).min(block.end))?;
            }
            (from, to)
        };
        if from >= to || from < block.start || to > block.end || to - from > policy().group_bytes {
            return Err(ControlError::InvalidRange);
        }
        self.source_window(revision, from..to, request, index)
    }
    pub(crate) fn load_source_range(&self, revision: u64, range: Range<u64>, request: &WindowRequest) -> Result<LoadedWindow, ControlError> {
        let index = self.wait_index(revision, Some(range.end), request)?;
        self.source_window(revision, range, request, index)
    }
    fn source_window(&self, revision: u64, range: Range<u64>, request: &WindowRequest, index: StructureIdentity) -> Result<LoadedWindow, ControlError> {
        request.check()?;
        if range.start >= range.end || range.end - range.start > policy().group_bytes { return Err(ControlError::InvalidRange); }
        let (from, to) = (range.start, range.end);
        let (input, starts_mid_line) = self.read_window_with_origin(revision, range)?;
        if input.from_byte != from || input.to_byte != to { return Err(ControlError::InvalidUtf8Boundary); }
        request.check()?;
        let status = self.status()?;
        if status.revision != revision { return Err(ControlError::Stale); }
        Ok(LoadedWindow {
            input, context: WindowContext::Resolved(ParseContext { source_only: true, starts_mid_line,
                has_following_block: to < status.byte_length, ..Default::default() }),
            total_bytes: status.byte_length, index,
        })
    }
    pub(crate) fn ready_index(
        &self,
        revision: u64,
        request: &WindowRequest,
    ) -> Result<StructureIdentity, ControlError> {
        self.wait_index(revision, None, request)
    }
    fn wait_index(
        &self,
        revision: u64,
        through_byte: Option<u64>,
        request: &WindowRequest,
    ) -> Result<StructureIdentity, ControlError> {
        request.check()?;
        let identity = self
            .manager
            .start_structure(&self.owner, &self.document_id, revision)
            .map_err(structure_error)?;
        let started = Instant::now();
        loop {
            request.check()?;
            let progress = self
                .manager
                .query_structure(&self.owner, identity.clone(), StructureQuery::Progress)
                .map_err(structure_error)?;
            match progress.state.as_str() {
                "ready" => return Ok(identity),
                "building" if through_byte.is_some_and(|through| {
                    progress.indexed_bytes >= through.min(progress.total_bytes)
                }) => return Ok(identity),
                "cancelled" => return Err(ControlError::Stale),
                "failed" => {
                    return Err(host_error(progress.failure.unwrap_or(progress.state)));
                }
                _ => {}
            }
            if started.elapsed() > Duration::from_secs(30) {
                return Err(ControlError::IndexPending);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    /// 编辑、历史和后台换窗只需要目标附近的结构。等待范围不限制实际窗口，
    /// 否则会把持续增长的原文块误当成一个固定区间。
    pub(super) fn load_nearby_group(
        &self, revision: u64, byte: u64, request: &WindowRequest,
    ) -> Result<LoadedWindow, ControlError> {
        let index = self.wait_index(revision, Some(byte.saturating_add(policy().group_bytes)), request)?;
        self.group_from_index(revision, byte, None, request, index)
    }

    /// 拖放和撤销都优先保留原窗口起点。内容变长把活动端挤出窗口时，才从活动端重取。
    pub(super) fn load_edit_group(
        &self, revision: u64, start: u64, head: u64, prefix_end: u64, request: &WindowRequest,
    ) -> Result<(LoadedWindow, Vec<super::viewport_model::Group>), ControlError> {
        let mut loaded = self.load_nearby_group(revision, start, request)?;
        if !(loaded.input.from_byte..=loaded.input.to_byte).contains(&head) {
            loaded = self.load_nearby_group(revision, head, request)?;
        }
        // 先准备分组几何，避免视口按单个片段的高度夹回顶部。
        let input = &loaded.input;
        let groups = if prefix_end != 0 && prefix_end == input.from_byte {
            self.groups_from_index(revision, loaded.index.clone(), prefix_end..input.to_byte, false,
                &[(input.from_byte, input.to_byte)], request)?
        } else {
            self.groups_through(&loaded, request)?
        };
        Ok((loaded, groups))
    }

    pub(super) fn groups_through(
        &self, loaded: &LoadedWindow, request: &WindowRequest,
    ) -> Result<Vec<super::viewport_model::Group>, ControlError> {
        let input = &loaded.input;
        self.groups_from_index(input.revision, loaded.index.clone(), 0..input.to_byte, false,
            &[(input.from_byte, input.to_byte)], request)
    }

    /// 首屏只等待首个有界范围发布；全局索引仍由原会话继续构建。
    pub(crate) fn load_initial_group(
        &self,
        revision: u64,
        request: &WindowRequest,
    ) -> Result<LoadedWindow, ControlError> {
        self.load_nearby_group(revision, 0, request)
    }

    pub(crate) fn load_first_line_end(&self, revision: u64, request: &WindowRequest) -> Result<(LoadedWindow, u64), ControlError> {
        let initial = self.load_initial_group(revision, request)?;
        let total = initial.total_bytes;
        let mut end = initial.input.text.find(['\r', '\n']).map(|at| at as u64);
        let mut from = initial.input.to_byte;
        // 超长首行可能跨原文片段，后台逐段找换行，不拼接正文。
        while end.is_none() && from < total {
            request.check()?;
            let part = self.read_window(revision, from..(from + policy().group_bytes).min(total))?;
            end = part.text.find(['\r', '\n']).map(|at| part.from_byte + at as u64);
            from = part.to_byte;
        }
        let end = end.unwrap_or(total);
        if end <= initial.input.to_byte { return Ok((initial, end)); }
        let index = self.wait_index(revision, Some(end.saturating_add(1).min(total)), request)?;
        Ok((self.group_from_index(revision, end, None, request, index)?, end))
    }
    pub(crate) fn load_reading_position(&self, revision: u64, byte: u64, request: &WindowRequest) -> Result<(LoadedWindow, u64), ControlError> {
        let byte = self.source_boundary(revision, byte)?;
        Ok((self.load_nearby_group(revision, byte, request)?, byte))
    }
    /// byte/limit 属于宿主需求。按索引装载完整节点、带上下文的续页或旧索引的原文窗口。
    pub fn load_group(
        &self,
        revision: u64,
        byte: u64,
        limit: Option<u64>,
        request: &WindowRequest,
    ) -> Result<LoadedWindow, ControlError> {
        let index = self.wait_index(revision, limit, request)?;
        self.group_from_index(revision, byte, limit, request, index)
    }
    pub(super) fn group_from_index(
        &self,
        revision: u64,
        byte: u64,
        limit: Option<u64>,
        request: &WindowRequest,
        index: StructureIdentity,
    ) -> Result<LoadedWindow, ControlError> {
        request.check()?;
        let status = self.status()?;
        if status.revision != revision {
            return Err(ControlError::Stale);
        }
        if status.byte_length == 0 {
            return Ok(LoadedWindow {
                input: self.read_window(revision, 0..0)?,
                context: WindowContext::Complete,
                total_bytes: 0,
                index,
            });
        }
        let byte = byte.min(status.byte_length - 1);
        let response = self.block_page(&index, byte..(byte + policy().group_bytes).min(status.byte_length), None, request)?;
        let blocks = response
            .items
            .into_iter()
            .map(serde_json::from_value::<Block>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(host_error)?;
        let first = blocks
            .first()
            .ok_or_else(|| ControlError::NeedsContext("目标结构尚未发布".into()))?;
        if first.mode == "object" {
            let range = first.from_byte..first.to_byte;
            let bytes = range.end - range.start;
            if first.kind != "embedded_image" && bytes > crate::text_document::object_budget(&first.kind) as u64 { return Err(ControlError::InvalidRange); }
            let input = if bytes <= crate::text_document::MAX_OBJECT_BYTES as u64 { self.read_window(revision, range.clone())? }
                else { DocumentWindow { document_id: self.document_id.clone(), revision, from_byte: range.start,
                    to_byte: range.end, text: self.copy_range(revision, range.clone())?, inline_templates: vec![] } };
            request.check()?;
            let context = ParseContext { structural_boundary: true, has_following_block: range.end < status.byte_length,
                embedded_line: first.kind == "embedded_image", reference_keys: first.references.clone(),
                paged_object: (first.kind == "details_open").then(|| first.kind.clone()), ..Default::default() };
            let context = self.reference_context(revision, index.clone(), context, request)?;
            let mut prepared = super::parse::ParsedWindow::parse(input.clone(), "prepare-node", 0, WindowContext::Resolved(context))?;
            let unfinished = match first.kind.as_str() {
                "front_matter" => super::nomo_syntax::front_matter_end(&input.text).is_none(),
                "math_display" => !prepared.events.iter().any(|(event, _)| matches!(event, pulldown_cmark::Event::DisplayMath(_))),
                _ => false,
            };
            if unfinished { prepared.context.paged_object = Some(format!("unclosed_{}", first.kind)); }
            request.check()?;
            return Ok(LoadedWindow { input, context: WindowContext::Prepared(super::parse::PreparedWindow(Arc::new(prepared))),
                total_bytes: status.byte_length, index });
        }
        if first.mode == "object_pages" {
            let mut loaded = self.load_source_group(revision, byte, first.from_byte..first.to_byte, limit, request, index)?;
            if let WindowContext::Resolved(context) = &mut loaded.context {
                context.structural_boundary = true;
                context.source_only = false;
                context.paged_object = Some(first.kind.clone());
            }
            return Ok(loaded);
        }
        if first.mode != "semantic" || !first.semantic_complete || first.kind == "native_region" {
            return self.load_source_group(revision, byte, first.from_byte..first.to_byte, limit, request, index);
        }
        let from = first.from_byte;
        let mut to = first.to_byte;
        let mut references = BTreeSet::new();
        for (i, block) in blocks.iter().enumerate() {
            if i > 0
                && (i >= policy().group_blocks
                    || block.mode != "semantic"
                    || !block.semantic_complete
                    || first.table_slice.is_some() || block.table_slice.is_some() || first.code_slice.is_some() || block.code_slice.is_some()
                    || first.list_start.is_some() || block.list_start.is_some()
                    || crate::text_document::continued_heading_level(&first.kind).is_some() || crate::text_document::continued_heading_level(&block.kind).is_some()
                    || !policy().extends_group(to - from, block.to_byte - from)
                    || limit.is_some_and(|limit| block.to_byte > limit))
            {
                break;
            }
            to = block.to_byte;
            references.extend(block.references.iter().cloned());
        }
        if limit.is_some_and(|limit| to > limit) {
            return Err(ControlError::NeedsContext(
                "目标与已挂载窗口重叠，需重新定位完整边界".into(),
            ));
        }
        if to - from > 1_048_576 {
            return Err(ControlError::NeedsContext(
                "完整结构超过原版单次窗口限制".into(),
            ));
        }
        let (table_header, table_sample_widths, table_fixed_widths) = if let Some(slice) = &first.table_slice {
            let start = first.from_byte.checked_sub(slice.preceding_bytes).ok_or(ControlError::InvalidRange)?;
            let sample = self.read_window(revision, start..(start + slice.header_bytes as u64 + 4096).min(status.byte_length))?;
            let header = sample.text.get(..slice.header_bytes).ok_or(ControlError::Stale)?;
            let (widths, fixed) = if slice.html { super::table_widths::html_sample(&sample.text) }
                else { (super::table_widths::sample_widths(&sample.text), Arc::from([])) };
            let header = if slice.html || slice.preceding_bytes == 0 { Arc::from(header) }
                else { Arc::from(crate::text_document::projection_header(header, slice.nested)) };
            (header, widths, fixed)
        } else { (Arc::from(""), Arc::from([]), Arc::from([])) };
        let context = ParseContext {
            list_start: first.list_start, heading_level: crate::text_document::continued_heading_level(&first.kind),
            code_slice: first.code_slice.clone(), table_slice: first.table_slice.clone(), table_header, table_sample_widths, table_fixed_widths,
            structural_boundary: true,
            has_following_block: to < status.byte_length,
            reference_keys: references.into_iter().collect(),
            ..Default::default()
        };
        // 只查当前窗口用到的定义；不复制全局引用表。
        let mut context = self.reference_context(revision, index.clone(), context, request)?;
        request.check()?;
        let (input, starts_mid_line) = self.read_window_with_origin(revision, from..to)?;
        context.starts_mid_line = starts_mid_line;
        let context = if input.text.len() > crate::text_document::MAX_EXTENDED_BYTES {
            let parsed = super::parse::ParsedWindow::parse(input.clone(), "prepare-table-header", 0, WindowContext::Resolved(context))?;
            request.check()?;
            WindowContext::Prepared(super::parse::PreparedWindow(Arc::new(parsed)))
        } else { WindowContext::Resolved(context) };
        Ok(LoadedWindow { input, context, total_bytes: status.byte_length, index })
    }
    /// 只补齐当前窗口的引用元数据；不等待完整索引，也不重新读取正文。
    pub(crate) fn refresh_references(&self, revision: u64, context: ParseContext, request: &WindowRequest) -> Result<ParseContext, ControlError> {
        request.check()?;
        let index = self.manager.start_structure(&self.owner, &self.document_id, revision).map_err(structure_error)?;
        self.reference_context(revision, index, context, request)
    }
    fn reference_context(&self, revision: u64, index: StructureIdentity, mut context: ParseContext, request: &WindowRequest) -> Result<ParseContext, ControlError> {
        context.references.clear();
        context.pending_references = false;
        for batch in context.reference_keys.chunks(64) {
            request.check()?;
            let response = self
                .manager
                .query_structure(
                    &self.owner,
                    index.clone(),
                    StructureQuery::References {
                        keys: batch.to_vec(),
                    },
                )
                .map_err(structure_error)?;
            if response.state == "cancelled" { return Err(ControlError::Stale); }
            if response.state == "failed" {
                return Err(host_error(response.failure.unwrap_or(response.state)));
            }
            // 未扫描到定义不等于不存在；只暂停该引用的交互，不降级整个窗口。
            context.pending_references |= response.state != "ready" && response.items.len() < batch.len();
            for item in response.items {
                let key = item["key"].as_str().ok_or(ControlError::InvalidRange)?;
                let target = &item["definition"];
                context.references.insert(
                    key.to_string(),
                    ReferenceTarget {
                        destination: if let Some(region) = target.get("embedded") {
                            let base = item["fromByte"].as_u64().ok_or(ControlError::InvalidRange)?;
                            let offset = |n: usize| region[n].as_u64().and_then(|v| base.checked_add(v)).ok_or(ControlError::InvalidRange);
                            self.copy_range(revision, offset(0)?..offset(1)?)?.into()
                        } else {
                            target["href"].as_str().ok_or(ControlError::InvalidRange)?.into()
                        },
                        title: target["title"].as_str().unwrap_or_default().into(),
                    },
                );
            }
        }
        request.check()?;
        if self.status()?.revision != revision { return Err(ControlError::Stale); }
        Ok(context)
    }
    pub fn resolve_anchor(
        &self,
        revision: u64,
        anchor: &str,
        request: &WindowRequest,
    ) -> Result<ResolvedAnchor, ControlError> {
        request.check()?;
        if anchor.is_empty() {
            return Ok(ResolvedAnchor { byte: 0, is_heading: false });
        }
        let index = self.ready_index(revision, request)?;
        let (namespace, key) = if let Some(key) = anchor.strip_prefix("fnref-") { ("footnoteReference", key) }
            else { anchor.strip_prefix("fn-").map_or(("slug", anchor), |key| ("footnote", key)) };
        let response = self
            .manager
            .query_structure(
                &self.owner,
                index,
                StructureQuery::Resolve {
                    namespace: namespace.into(),
                    key: key.into(),
                },
            )
            .map_err(structure_error)?;
        request.check()?;
        response
            .items
            .first()
            .and_then(|item| {
                item["target"]["byte"]
                    .as_u64()
                    .or_else(|| item["target"]["fromByte"].as_u64())
            })
            .map(|byte| ResolvedAnchor { byte, is_heading: namespace == "slug" })
            .ok_or_else(|| ControlError::NeedsContext(format!("未找到锚点 {anchor}")))
    }
    pub(super) fn table_for_edit(&self, revision: u64, range: Range<u64>, semantic: bool) -> Result<super::parse::ParsedWindow, ControlError> {
        let request = WindowRequest::default();
        let input = DocumentWindow { document_id: self.document_id.clone(), revision, from_byte: range.start, to_byte: range.end,
            text: self.copy_range(revision, range)?, inline_templates: Vec::new() };
        let parsed = super::parse::ParsedWindow::parse(input, "table-edit", 0, WindowContext::Resolved(ParseContext {
            structural_boundary: true, source_only: !semantic, ..Default::default()
        }))?;
        if parsed.context.reference_keys.is_empty() { return Ok(parsed); }
        let index = self.ready_index(revision, &request)?;
        let context = self.reference_context(revision, index, parsed.context, &request)?;
        Ok(super::parse::ParsedWindow::from_source_with_context(parsed.identity, parsed.source, context))
    }

    pub(super) fn segment_range(&self, revision: u64, start: u64, content: SegmentContent, request: &WindowRequest) -> Result<Range<u64>, ControlError> {
        let total = self.status()?.byte_length;
        let mut at = start;
        let mut body = start..start;
        while at < total {
            let through = (at + 256 * 1024).min(total);
            let index = self.wait_index(revision, Some(through), request)?;
            let page = self.block_page(&index, at..through, None, request)?;
            let before = at;
            for value in page.items {
                let block: Block = serde_json::from_value(value).map_err(host_error)?;
                let part = match content {
                    SegmentContent::Table => block.table_slice.map(|s| (s.preceding_bytes, 0, block.to_byte - block.from_byte, s.continues)),
                    SegmentContent::CodeBody => block.code_slice.map(|s| (s.preceding_bytes, s.body_start as u64, s.body_end as u64, s.continues)),
                };
                let Some((_, from, to, continues)) = part.filter(|(previous, ..)| block.from_byte.checked_sub(*previous) == Some(start)) else {
                    if at == start { return Err(ControlError::Stale); }
                    return Ok(body);
                };
                if at == start { body.start = block.from_byte + from; }
                body.end = block.from_byte + to;
                at = block.to_byte;
                if !continues {
                    if matches!(content, SegmentContent::CodeBody) && body.end < block.to_byte && !body.is_empty() {
                        let last = self.read_window(revision, body.end.saturating_sub(4).max(body.start)..body.end)?;
                        body.end -= if last.text.ends_with("\r\n") { 2 } else { u64::from(last.text.ends_with(['\r','\n'])) };
                    }
                    return Ok(body);
                }
            }
            if at <= before { return Err(ControlError::Stale); }
        }
        Ok(body)
    }

    /// 全文复制读取同一个快照，分片大小遵守原版 read_window 上限。
    /// 剪切由调用方先验证系统剪贴板成功，再提交与该快照修订绑定的删除事务。
    pub fn copy_range(&self, revision: u64, range: Range<u64>) -> Result<String, ControlError> {
        let snapshot = self
            .manager
            .capture(&self.owner, &self.document_id)
            .map_err(host_error)?;
        let result = (|| {
            if snapshot.revision != revision {
                return Err(ControlError::Stale);
            }
            if range.start > range.end || range.end > snapshot.byte_length {
                return Err(ControlError::InvalidRange);
            }
            let mut text = String::new();
            let mut at = range.start;
            while at < range.end {
                let part = self
                    .manager
                    .read_snapshot(
                        &self.owner,
                        &snapshot.snapshot_id,
                        at,
                        (at + 1_048_572).min(range.end),
                    )
                    .map_err(host_error)?;
                if part.from_byte != at || part.to_byte <= at || part.to_byte > range.end {
                    return Err(ControlError::InvalidRange);
                }
                at = part.to_byte;
                text.push_str(&part.text);
            }
            Ok(text)
        })();
        let released = self
            .manager
            .release(&self.owner, &snapshot.snapshot_id)
            .map_err(host_error);
        let text = result?;
        released?;
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_window_is_editable_before_the_tail_is_published() {
        let text = "正文 abc\r\n\r\n".repeat(60_000);
        let root = std::env::temp_dir().join(format!("nomo-history-prefix-{}", std::process::id()));
        let port = NativeWindowPort::open(root.clone(), "history-prefix".into(), None, Some(text.clone())).unwrap();
        let request = WindowRequest::default();
        let first = port.load_initial_group(0, &request).unwrap();
        let before = DocumentSelection::caret(6);
        let after = DocumentSelection::caret(7);
        let mut revision = port.submit(DocumentTransaction {
            base_revision: 0, operation_id: "insert".into(), history_group_id: "insert".into(),
            edits: vec![SourceEdit { from_byte: 6, to_byte: 6, inserted_text: "Q".into() }],
            selection_before: before, selection_after: after, template_update: None,
        }).unwrap();
        for (redo, expected) in [(false, before), (true, after), (false, before)] {
            let (next, selection) = port.history(revision, redo).unwrap();
            assert_eq!(selection, Some(expected));
            revision = next;
            let (loaded, groups) = port.load_edit_group(revision, 0, expected.head_byte, 0, &request).unwrap();
            assert_eq!(loaded.input.text.contains('Q'), redo);
            if !redo { assert_eq!(loaded.input.text, first.input.text); }
            assert_eq!(groups.first().unwrap().from, 0);
            assert_eq!(groups.last().unwrap().to, loaded.input.to_byte);
            assert!(loaded.input.to_byte < loaded.total_bytes);
            let progress = port.manager.query_structure(&port.owner, loaded.index, StructureQuery::Progress).unwrap();
            assert!(progress.indexed_bytes < progress.total_bytes);
        }
        let (loaded, groups) = port.load_edit_group(revision, 0, 100_000, 0, &request).unwrap();
        assert!((loaded.input.from_byte..=loaded.input.to_byte).contains(&100_000));
        assert!(groups.windows(2).all(|pair| pair[0].to == pair[1].from));
        assert_eq!(groups.last().unwrap().from, loaded.input.from_byte);
        let start = loaded.input.from_byte;
        let (nearby, local) = port.load_edit_group(revision, start, 100_000, start, &request).unwrap();
        assert_eq!(nearby.input.text, loaded.input.text);
        assert_eq!(local.first().unwrap().from, start);
        assert_eq!(local.last().unwrap().to, loaded.input.to_byte);
        port.close(true).unwrap();
        drop(port);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn toc_anchor_targets_headings_after_large_images_but_not_footnotes() {
        let data = "R0lG".repeat(200_000);
        let text = format!("# 首节\n\n<p align=\"center\">\n  <img src=\"data:image/gif;base64,{data}\">\n</p>\n\n#### 格式检查方面\n\n正文[^a]\n\n#### 字符统计方面\n\n[^a]: 说明\n\n<!-- toc -->\n- [首节](#首节)\n  - [格式检查方面](#格式检查方面)\n  - [字符统计方面](#字符统计方面)\n<!-- /toc -->");
        let root = std::env::temp_dir().join(format!("nomo-toc-anchor-{}", std::process::id()));
        let port = NativeWindowPort::open(root.clone(), "toc-anchor".into(), None, Some(text.clone())).unwrap();
        let request = WindowRequest::default();
        for (anchor, source, is_heading) in [
            ("首节", "# 首节", true),
            ("格式检查方面", "#### 格式检查方面", true),
            ("字符统计方面", "#### 字符统计方面", true),
            ("", "", false),
            ("fn-a", "[^a]:", false),
            ("fnref-a", "[^a]", false),
        ] {
            let byte = text.find(source).unwrap() as u64;
            assert_eq!(port.resolve_anchor(0, anchor, &request).unwrap(), ResolvedAnchor { byte, is_heading }, "{anchor}");
        }
        assert!(matches!(port.resolve_anchor(0, "无此标题", &request), Err(ControlError::NeedsContext(_))));
        request.cancel();
        assert_eq!(port.resolve_anchor(0, "首节", &request), Err(ControlError::Stale));
        port.close(true).unwrap();
        drop(port);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn semantic_keys_delete_heading_across_window_boundary() {
        let text = "上一段\r\n\r\n### \r\n下一段";
        let root = std::env::temp_dir().join(format!("nomo-heading-edge-{}", std::process::id()));
        let port = NativeWindowPort::open(root.clone(), "heading-edge".into(), None, Some(text.into())).unwrap();
        let start = text.find('#').unwrap() as u64;
        let caret = DocumentSelection::caret(start + 4);
        let input = port.read_window(0, start..caret.head_byte).unwrap();
        let parsed = super::super::parse::ParsedWindow::parse(input, "heading", 0,
            WindowContext::Resolved(ParseContext { structural_boundary: true, has_following_block: true, ..Default::default() })).unwrap();
        let heading = super::super::editing_rules::window_edge_heading(&parsed, caret).unwrap();
        let edit = port.delete_edge_heading(0, heading, text.len() as u64).unwrap().unwrap();
        assert_eq!(edit.selection.head_byte, "上一段".len() as u64);
        let revision = port.submit(DocumentTransaction { base_revision: 0, operation_id: "remove".into(), history_group_id: "remove".into(),
            edits: edit.edits, selection_before: caret, selection_after: edit.selection, template_update: None }).unwrap();
        assert_eq!(port.read_window(revision, 0..port.status().unwrap().byte_length).unwrap().text, "上一段\r\n\r\n下一段");
        let (revision, restored) = port.history(revision, false).unwrap();
        assert_eq!(restored, Some(caret));
        assert_eq!(port.read_window(revision, 0..text.len() as u64).unwrap().text, text);
        port.close(true).unwrap();
        drop(port);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn long_tables_keep_source_and_semantics_in_the_middle_and_after_the_last_row() {
        use super::super::parse::ParsedWindow;
        let body = (0..1400).map(|i| format!("| R{i} | **{}** |\r\n", "资料".repeat(10))).collect::<String>();
        let html = (0..1400).map(|i| format!("<tr><td><p>R{i}</p></td><td><p><strong>资料</strong></p></td></tr>")).collect::<String>();
        for (kind, table) in [("gfm", format!("| ID | 内容 |\r\n| --- | --- |\r\n{body}")),
                ("html", format!("<table data-nomo-table=\"semantic\"><tbody>{html}</tbody></table>\r\n"))] {
            let text = format!("{table}\r\n# After\r\n");
            let root = std::env::temp_dir().join(format!("nomo-semantic-pages-{}-{kind}", std::process::id()));
            let port = NativeWindowPort::open(root.clone(), kind.into(), None, Some(text.clone())).unwrap();
            let request = WindowRequest::default();
            let groups = port.window_groups(0, &[], &request).unwrap();
            assert!(groups.len() > 10);
            for i in [0, groups.len()/2, groups.len()-2] {
                let group = &groups[i];
                assert!(group.semantic);
                let loaded = port.load_group(0, group.from, Some(group.to), &request).unwrap();
                assert_eq!(loaded.input.text, text[group.from as usize..group.to as usize]);
                let parsed = ParsedWindow::parse(loaded.input, "test", 0, loaded.context).unwrap();
                let slice = parsed.context.table_slice.as_ref().unwrap();
                assert_eq!(slice.preceding_bytes, group.from);
                if !slice.continues {
                    let addition = super::super::table::append_slice_row(&parsed, 2, parsed.source.len()).unwrap();
                    let edit = &addition.edits[0];
                    let caret = (addition.selection.head_byte - edit.from_byte) as usize;
                    assert!(if kind == "html" { edit.inserted_text[..caret].ends_with("<td><p>") }
                        else { edit.inserted_text[..caret].ends_with("| ") });
                }
                if kind == "html" {
                    let t = parsed.html_tables.first().unwrap();
                    assert_eq!(t.columns, 2);
                    assert!(t.cells.iter().all(|c| c.content.end <= parsed.source.len()));
                } else {
                    assert!(parsed.nodes.iter().any(|n| n.kind == "table"));
                    assert_eq!(parsed.events.iter().filter(|(e, _)| matches!(e, pulldown_cmark::Event::Start(pulldown_cmark::Tag::TableHead))).count(), usize::from(i == 0));
                }
            }
            let range = port.segment_range(0, 0, SegmentContent::Table, &request).unwrap();
            assert_eq!(range, 0..table.len() as u64);
            if kind == "gfm" {
                let parsed = port.table_for_edit(0, range, true).unwrap();
                let grid = super::super::table::Table::at(&parsed, 0).unwrap();
                let converted = grid.edit(&parsed, DocumentSelection::caret(0), super::super::table::TableIntent::Header { enabled: false }).unwrap();
                let markup = &converted.edits[0].inserted_text;
                assert!(markup.contains("R1399") && markup.contains("<strong>资料"));
            }
            port.close(true).unwrap();
            drop(port);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn long_header_heading_and_unclosed_details_keep_their_semantic_windows() {
        let label = "长🙂".repeat(14_000);
        let text = format!("| {label} | B |\n| :--- | ---: |\n| body | **tail** |\n\n### {label}\n\n<details open>\n<summary>标题</summary>\n\n{}",
            "**正文**\n\n".repeat(9_000));
        let root = std::env::temp_dir().join(format!("nomo-oversized-leaves-{}", std::process::id()));
        let port = NativeWindowPort::open(root.clone(), "leaves".into(), None, Some(text.clone())).unwrap();
        let request = WindowRequest::default();
        let groups = port.window_groups(0, &[], &request).unwrap();
        let mut saw = [false; 4];
        for group in &groups {
            let w = port.load_group(0, group.from, Some(group.to), &request).unwrap();
            let p = super::super::parse::ParsedWindow::parse(w.input, "leaf", 0, w.context).unwrap();
            assert_eq!(&*p.source, &text[group.from as usize..group.to as usize]);
            if let Some(slice) = &p.context.table_slice {
                assert!(p.nodes.iter().any(|n| n.kind == "table"));
                saw[usize::from(slice.preceding_bytes > 0)] = true;
            }
            if p.context.heading_level == Some(3) {
                assert!(p.events.iter().any(|(e,_)| matches!(e, pulldown_cmark::Event::Start(pulldown_cmark::Tag::Heading { .. }))));
                saw[2] = true;
            }
            if let Some(d) = p.details.first() {
                assert_eq!(&p.source[d.title(&p.source)], "标题");
                assert_eq!(d.body.end, p.source.len());
                saw[3] = true;
            }
        }
        assert_eq!(saw, [true; 4]);
        port.close(true).unwrap();
        drop(port);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn incremental_groups_publish_before_eof_and_cover_unicode_raw_boundaries() {
        for (name,text) in [
            ("paragraphs","中文 😀 paragraph\r\n\r\n".repeat(90_000)),
            ("raw",format!("```text\r\n{}\r\n```\r\n\r\n尾段\r\n","中文 😀 long line\r\n".repeat(12_000))),
        ] {
            let root=std::env::temp_dir().join(format!("nomo-incremental-groups-{}-{name}",std::process::id()));
            let port=NativeWindowPort::open(root.clone(),name.into(),None,Some(text.clone())).unwrap();
            let request=WindowRequest::default();
            let loaded=port.load_initial_group(0,&request).unwrap();
            let retained=[(loaded.input.from_byte,loaded.input.to_byte)];
            let first=port.published_groups(0,0,loaded.input.to_byte,&retained,&request).unwrap();
            if name=="paragraphs" {assert!(!first.complete,"首个局部窗口不应等待全文索引");}
            assert!(first.groups.iter().any(|group|(group.from,group.to)==retained[0]));
            let mut groups=first.groups;
            let started=Instant::now();
            loop {
                assert!(started.elapsed()<Duration::from_secs(30),"续取没有结束：{name}");
                let from=groups.last().unwrap().to;
                let batch=port.published_groups(0,from,from,&retained,&request).unwrap();
                groups.extend(batch.groups);
                if batch.complete && groups.last().unwrap().to==text.len() as u64 {break;}
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(groups[0].from,0);
            assert!(groups.windows(2).all(|pair|pair[0].to==pair[1].from));
            for group in &groups {
                assert!(text.is_char_boundary(group.from as usize) && text.is_char_boundary(group.to as usize));
                assert!(!text[..group.to as usize].ends_with('\r'));
                assert!(group.to-group.from<=crate::text_document::MAX_EXTENDED_BYTES as u64);
            }
            for group in [groups.first().unwrap(),&groups[groups.len()/2],groups.last().unwrap()] {
                let loaded=if group.semantic {port.load_group(0,group.from,Some(group.to),&request)}
                    else {port.load_source_range(0,group.from..group.to,&request)}.unwrap();
                assert_eq!(loaded.input.text,text[group.from as usize..group.to as usize]);
            }
            request.cancel();
            assert!(matches!(port.published_groups(0,0,0,&[],&request),Err(ControlError::Stale)));
            port.close(true).unwrap();drop(port);std::fs::remove_dir_all(root).unwrap();
        }
    }
    #[test]
    fn issue_258_details_enter_history_restores_source_and_caret() {
        use crate::nomo_mark::{commands::{self, EditIntent}, parse::ParsedWindow};
        for body in ["¦任意一句话", "任意一句话¦", "任意一句话 ¦"] {
            let marked = format!("<details>\r\n<summary>测试折叠块</summary>\r\n\r\n{body}\r\n</details>");
            let at = marked.find('¦').unwrap() as u64;
            let before = DocumentSelection::caret(at);
            let source = marked.replace('¦', "");
            let split = marked.replace('¦', "\r\n\r\n");
            let dir = tempfile::tempdir().unwrap();
            let port = NativeWindowPort::open(dir.path().into(), "details".into(), None, Some(source.clone())).unwrap();
            let loaded = port.load_group(0, at, None, &WindowRequest::default()).unwrap();
            let parsed = ParsedWindow::parse(loaded.input, "details", 0, loaded.context).unwrap();
            let edit = commands::apply_semantic(&parsed, before, EditIntent::ParagraphBreak).unwrap();
            let mut revision = port.submit(DocumentTransaction {
                base_revision: 0, operation_id: "enter".into(), history_group_id: "enter".into(),
                edits: edit.edits, selection_before: before, selection_after: edit.selection, template_update: edit.template_update,
            }).unwrap();
            for (redo, expected, caret) in [(false, source, before), (true, split, DocumentSelection::caret(at + 4))] {
                let (next, selection) = port.history(revision, redo).unwrap();
                assert_eq!(selection, Some(caret));
                assert_eq!(port.read_window(next, 0..port.status().unwrap().byte_length).unwrap().text, expected);
                revision = next;
            }
            port.close(true).unwrap();
        }
    }

    #[test]
    fn enter_exit_windows_keep_source_selection_and_history() {
        use crate::nomo_mark::{commands::{self, EditIntent}, parse::ParsedWindow};
        let cases = [
            ("empty-quote", "> ¦", "退出后"),
            ("quote-before-content", "> ¦正文\n", "> \n> 退出后正文\n"),
            ("quote", "> 正文\n> ¦\n\n后文", "> 正文\n\n退出后\n\n后文"),
            ("empty-callout", "> [!NOTE]\n> ¦\n\n", "退出后\n\n"),
            ("callout", "> [!NOTE]\n> 正文\n> ¦\n\n", "> [!NOTE]\n> 正文\n\n退出后\n\n"),
            ("nested-quote", "> > 正文\n> > ¦", "> > 正文\n> \n> 退出后"),
            ("empty-nested-quote", "> > ¦", "> 退出后"),
            ("empty-nested-callout", "> > [!WARNING]\n> > ¦", "> 退出后"),
            ("compact-nested-quote", ">> 正文\n>>¦", ">> 正文\n>\n>退出后"),
            ("bullet", "- 正文\n- ¦", "- 正文\n\n退出后"),
            ("ordered", "1. 正文\n2. ¦", "1. 正文\n\n退出后"),
            ("task", "- [ ] ¦", "退出后"),
            ("checked-task", "- [x] ¦", "退出后"),
            ("quoted-task", "> - [ ] ¦", "> 退出后"),
            ("nested-task", "- 正文\n  - [x] ¦", "- 正文\n- 退出后"),
            ("details", "<details>\n<summary>标题</summary>\n\n¦\n</details>", "<details>\n<summary>标题</summary>\n\n\n</details>\n\n退出后"),
            ("details-with-tail", "<details>\n<summary>标题</summary>\n\n¦\n</details>\n\n后文", "<details>\n<summary>标题</summary>\n\n\n</details>\n\n退出后后文"),
            ("heading", "# 标题¦\n", "# 标题\n\n退出后\n"),
            ("code-stays-inside", "```text\n¦\n```", "```text\n\n退出后\n```"),
            ("table-stays-inside", "| a | b |\n| --- | --- |\n| ¦ | c |", "| a | b |\n| --- | --- |\n| <br>退出后 | c |"),
        ];
        for eol in ["\n", "\r\n"] {
            for (name, marked, expected) in cases {
                let marked = marked.replace('\n', eol);
                let at = marked.find('¦').unwrap() as u64;
                let source = marked.replace('¦', "");
                let expected = expected.replace('\n', eol);
                let root = std::env::temp_dir().join(format!("nomo-enter-exit-{}-{name}-{}", std::process::id(), eol.len()));
                let port = NativeWindowPort::open(root.clone(), "enter-test".into(), None, Some(source)).unwrap();
                let request = WindowRequest::default();
                let mut revision = 0;
                let mut selection = DocumentSelection::caret(at);
                let mut after_exit = String::new();
                for (step, intent) in [EditIntent::ParagraphBreak, EditIntent::Replace("退出后".into())].into_iter().enumerate() {
                    let loaded = port.load_group(revision, selection.head_byte, None, &request).unwrap();
                    let parsed = ParsedWindow::parse(loaded.input, name, 0, loaded.context).unwrap();
                    let result = commands::apply_semantic(&parsed, selection, intent).unwrap();
                    revision = port.submit(DocumentTransaction {
                        base_revision: revision, operation_id: format!("{name}-{step}"), history_group_id: format!("{name}-{step}"),
                        edits: result.edits, selection_before: selection, selection_after: result.selection, template_update: result.template_update,
                    }).unwrap();
                    selection = result.selection;
                    if step == 0 { after_exit = port.read_window(revision, 0..port.status().unwrap().byte_length).unwrap().text; }
                }
                let text = port.read_window(revision, 0..port.status().unwrap().byte_length).unwrap().text;
                assert_eq!(text, expected, "{name}, EOL={eol:?}");
                assert!(matches!(port.read_window(revision - 1, 0..0), Err(ControlError::Stale)));
                let cancelled = WindowRequest::default();
                cancelled.cancel();
                assert!(matches!(port.load_group(revision, selection.head_byte, None, &cancelled), Err(ControlError::Stale)));
                let groups = port.window_groups(revision, &[], &request).unwrap();
                assert_eq!(groups.first().unwrap().from, 0, "{name}");
                assert_eq!(groups.last().unwrap().to, text.len() as u64, "{name}");
                for group in groups {
                    let loaded = port.load_group(revision, group.from, Some(group.to), &request).unwrap();
                    assert_eq!(loaded.input.text, text[group.from as usize..group.to as usize], "{name}");
                }
                let (undone, before) = port.history(revision, false).unwrap();
                assert_eq!(port.read_window(undone, 0..port.status().unwrap().byte_length).unwrap().text, after_exit, "undo {name}");
                port.load_group(undone, before.unwrap().head_byte, None, &request).unwrap();
                let (redone, after) = port.history(undone, true).unwrap();
                assert_eq!(after, Some(selection), "redo caret {name}");
                assert_eq!(port.read_window(redone, 0..port.status().unwrap().byte_length).unwrap().text, expected, "redo {name}");
                port.close(true).unwrap();
                drop(port);
                let _ = std::fs::remove_dir_all(root);
            }
        }
    }
    #[test]
    fn viewport_pages_keep_a_selection_window_intact_across_edit_and_undo() {
        let dir = tempfile::tempdir().unwrap();
        let row = "每段 text\r\n\r\n";
        let n = row.len() as u64;
        let source = row.repeat(583);
        let port = NativeWindowPort::open(dir.path().into(), "paged-history".into(), None, Some(source.clone())).unwrap();
        let request = WindowRequest::default();
        // 保留的输入窗口跨过第 256 个结构块，且同一修订可能有多段不同的源映射。
        let kept = (247 * n, 303 * n);
        let original = port.window_groups(0, &[kept], &request).unwrap();
        let view = original.iter().find(|g| (g.from, g.to) == kept).unwrap();
        assert_eq!(view.lines, 495..607);
        let start = 254 * n + "每段 ".len() as u64;
        let before = DocumentSelection { anchor_byte: start + 4, head_byte: start };
        let inserted = "中\r\n\r\n文";
        let change = inserted.len() as u64 - 4;
        let revision = port.submit(DocumentTransaction {
            base_revision: 0, operation_id: "page-edit".into(), history_group_id: "page-edit".into(),
            edits: vec![SourceEdit { from_byte: start, to_byte: start + 4, inserted_text: inserted.into() }],
            selection_before: before, selection_after: DocumentSelection::caret(start + inserted.len() as u64),
            template_update: None,
        }).unwrap();
        let edited = port.window_groups(revision, &[(kept.0, kept.1 + change)], &request).unwrap();
        let after = edited.iter().find(|g| (g.from, g.to) == (kept.0, kept.1 + change)).unwrap();
        assert_eq!(after.lines, 495..609);
        assert_eq!(edited.last().unwrap().to, source.len() as u64 + change);
        assert!(edited.windows(2).all(|pair| pair[0].to == pair[1].from && pair[0].lines.end == pair[1].lines.start));
        let (revision, restored) = port.history(revision, false).unwrap();
        assert_eq!(restored, Some(before));
        let undone = port.window_groups(revision, &[kept], &request).unwrap();
        let ranges = |groups: &[super::super::viewport_model::Group]| groups.iter()
            .map(|g| (g.from, g.to, g.lines.clone(), g.body_rows, g.semantic)).collect::<Vec<_>>();
        assert_eq!(ranges(&undone), ranges(&original));
        assert_eq!(port.copy_range(revision, before.range()).unwrap(), "text");
        port.close(true).unwrap();
    }
    #[test]
    fn published_groups_cover_real_session_and_retain_changed_window() {
        let root=std::env::temp_dir().join(format!("nomo-viewport-groups-{}",std::process::id()));
        let text=(0..180).map(|i|format!("段落 {i} 中文 😀\r\n\r\n")).collect::<String>();
        let port=NativeWindowPort::open(root.clone(),"viewport-test".into(),None,Some(text.clone())).unwrap();
        let request=WindowRequest::default();
        let groups=port.window_groups(0,&[],&request).unwrap();
        assert!(groups.len()>=3);
        let mut restored=String::new();
        for group in &groups {
            let loaded=port.load_group(0,group.from,Some(group.to),&request).unwrap();
            assert_eq!((loaded.input.from_byte,loaded.input.to_byte),(group.from,group.to));
            restored.push_str(&loaded.input.text);
        }
        assert_eq!(restored,text);
        let group=&groups[1];
        let at=group.from+"段落".len() as u64;
        let insert=" 新增\r\n\r\n第二段";
        let revision=port.submit(DocumentTransaction {base_revision:0,operation_id:"viewport-edit".into(),history_group_id:"viewport-edit".into(),edits:vec![SourceEdit{from_byte:at,to_byte:at,inserted_text:insert.into()}],selection_before:DocumentSelection::caret(at),selection_after:DocumentSelection::caret(at+insert.len() as u64),template_update:None}).unwrap();
        let retained=(group.from,group.to+insert.len() as u64);
        let updated=port.window_groups(revision,&[retained],&request).unwrap();
        assert!(updated.iter().any(|g|(g.from,g.to)==retained));
        assert_eq!(updated[0].from,0);
        assert_eq!(updated.last().unwrap().to,text.len() as u64+insert.len() as u64);
        assert!(updated.windows(2).all(|w|w[0].to==w[1].from));
        port.close(true).unwrap();drop(port);std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn clipboard_reads_one_snapshot_across_unicode_and_crlf_chunks() {
        let root =
            std::env::temp_dir().join(format!("nomo-production-copy-{}", std::process::id()));
        let text = "中🙂\r\n".repeat(180_000);
        let port =
            NativeWindowPort::open(root.clone(), "copy-test".into(), None, Some(text.clone()))
                .unwrap();
        assert_eq!(port.copy_range(0, 0..text.len() as u64).unwrap(), text);
        assert!(matches!(
            port.copy_range(1, 0..text.len() as u64),
            Err(ControlError::Stale)
        ));
        port.close(true).unwrap();
        drop(port);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn issue_208_backspace_crosses_the_window_after_a_large_base64_image() {
        use crate::nomo_mark::{editing_rules::leading_blank_boundary, parse::ParsedWindow};
        let image = format!("![图](data:image/png;base64,{}){{width=50%}}", "Abcd".repeat(280_000));
        for (eol, tail) in [("\n", ""), ("\r\n", "\r\n\r\n后文")] {
            let dir = tempfile::tempdir().unwrap();
            let before = format!("前文{eol}{eol}{image}");
            let text = format!("{before}{eol}{eol}{tail}");
            let port = NativeWindowPort::open(dir.path().into(), "image".into(), None, Some(text.clone())).unwrap();
            let request = WindowRequest::default();
            let at = (before.len() + 2 * eol.len()) as u64;
            let loaded = port.load_nearby_group(0, at, &request).unwrap();
            let parsed = ParsedWindow::parse(loaded.input, "blank", 0, loaded.context).unwrap();
            for byte in [at, parsed.identity.from_byte] {
                let boundary = leading_blank_boundary(&parsed, DocumentSelection::caret(byte)).unwrap();
                let (window, caret) = port.image_before_blank_window(0, boundary, byte, &request).unwrap().unwrap();
                assert_eq!(caret, DocumentSelection::caret(before.len() as u64));
                assert_eq!(window.input.text, format!("{image}{eol}"));
            }
            assert_eq!(port.status().unwrap().revision, 0);
            assert_eq!(port.copy_range(0, 0..text.len() as u64).unwrap(), text);
        }
    }
    #[test]
    fn base64_long_images_load_across_pages_and_roundtrip_history() {
        use pulldown_cmark::{Event, Tag};
        let root = std::env::temp_dir().join(format!("nomo-image-test-{}", std::process::id()));
        let path = root.join("images.md");
        let port = NativeWindowPort::open(root.join("first"), "images".into(), None, Some(String::new())).unwrap();
        let data = format!("data:image/png;base64,{}", "aABC".repeat(280_000));
        let text = format!("前文\r\n\r\n中文![示例]({data}){{width=30%}}尾\r\n\r\n[ref]: {data} \"标题\"\r\n\r\n{}\r\n![远处][ref]\r\n\r\n<img src=\"{data}\" width=\"12\">\r\n\r\n尾声", "段落\r\n\r\n".repeat(4000));
        let rev = port.submit(DocumentTransaction {
            base_revision: 0, operation_id: "embed".into(), history_group_id: "embed".into(),
            edits: vec![SourceEdit { from_byte: 0, to_byte: 0, inserted_text: text.clone() }],
            selection_before: DocumentSelection::caret(0), selection_after: DocumentSelection::caret(text.len() as u64), template_update: None,
        }).unwrap();
        let (undo, _) = port.history(rev, false).unwrap();
        assert_eq!(port.status().unwrap().byte_length, 0);
        let (redo, _) = port.history(undo, true).unwrap();
        assert_eq!(port.copy_range(redo, 0..text.len() as u64).unwrap(), text);
        port.save_to(path.clone()).unwrap();
        port.close(true).unwrap();
        drop(port);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let port = NativeWindowPort::open(root.join("second"), "reopen".into(), Some(path), None).unwrap();
        let request = WindowRequest::default();
        let _ = port.ready_index(0, &request).unwrap();
        for marker in ["![示例]", "![远处]", "<img"] {
            let at = text.find(marker).unwrap() as u64;
            let group = port.load_group(0, at, None, &request).unwrap();
            let parsed = super::super::parse::ParsedWindow::parse(group.input, "image", 0, group.context).unwrap();
            if marker != "<img" {
                let display = parsed.display_events(&[]);
                assert!(display.iter().any(|(event,_)| matches!(event, Event::Start(Tag::Image { dest_url, .. })
                    if dest_url.len() < 100 && crate::embedded_images::is_key(std::path::Path::new(dest_url.as_ref())))));
                assert!(parsed.events.iter().any(|(event,_)| matches!(event, Event::Start(Tag::Image { dest_url, .. }) if dest_url.as_ref() == data)), "{marker}");
            }
            assert!(crate::embedded_images::lookup(&crate::embedded_images::key(&data)).is_some(), "{marker}");
        }
        port.close(true).unwrap();
        drop(port);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn real_file_windows_resolve_remote_references_and_share_history() {
        let root =
            std::env::temp_dir().join(format!("nomo-production-windows-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let text = format!(
            "[remote]: https://example.com \"远处\"\r\n\r\n{}\n[target][remote]\n\nlast\n",
            "前段落🙂\r\n\r\n".repeat(10_000)
        );
        let file = root.join("input.md");
        std::fs::write(&file, &text).unwrap();
        let port = NativeWindowPort::open(
            root.join("session"),
            "production-test".into(),
            Some(file.clone()),
            None,
        )
        .unwrap();
        let at = text.find("[target]").unwrap() as u64;
        let group = port
            .load_group(0, at, None, &WindowRequest::default())
            .unwrap();
        assert!(group.input.from_byte > 0);
        assert!(group.input.text.contains("[target][remote]"));
        let WindowContext::Resolved(context) = group.context else {
            panic!("resolved context")
        };
        assert_eq!(
            context.references.get("REMOTE").unwrap().destination,
            "https://example.com"
        );
        let rev = port
            .submit(DocumentTransaction {
                base_revision: 0,
                operation_id: "edit-last".into(),
                history_group_id: "edit-last".into(),
                edits: vec![SourceEdit {
                    from_byte: at + 1,
                    to_byte: at + 7,
                    inserted_text: "修改".into(),
                }],
                selection_before: DocumentSelection::caret(at),
                selection_after: DocumentSelection::caret(at),
                template_update: None,
            })
            .unwrap();
        let copy = port
            .copy_range(rev, 0..port.status().unwrap().byte_length)
            .unwrap();
        assert_eq!(copy, text.replacen("[target]", "[修改]", 1));
        port.save_to(file.clone()).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), copy);
        let (revision, _) = port.history(rev, false).unwrap();
        assert_eq!(
            port.copy_range(revision, 0..text.len() as u64).unwrap(),
            text
        );
        let cancelled = WindowRequest::default();
        cancelled.cancel();
        assert!(matches!(
            port.load_group(revision, at, None, &cancelled),
            Err(ControlError::Stale)
        ));
        port.close(true).unwrap();
        drop(port);
        std::fs::remove_dir_all(root).unwrap();
    }
}
