//! GPUI 开发宿主的原生文档会话入口；不依赖窗口平台，也不决定窗口范围。
mod native_types;
#[cfg(test)]
pub(crate) use native_types::SegmentedEdit;
pub(crate) use native_types::{TextDocumentError, TextDocumentResult};
mod chunk_reader;
mod edit_journal;
mod markdown_codec;
mod markdown_history;
pub(crate) mod markdown_lint;
mod markdown_search;
pub(crate) mod workspace_search;
pub(crate) mod markdown_session;
mod piece_tree;
mod structure_index;
mod writing_stats;

pub(crate) use markdown_history::MarkdownSelection;
pub(crate) use structure_index::parser::syntax as nomo_syntax;
pub(crate) use structure_index::scanner::{projection_header, table_projection};
pub(crate) use structure_index::{Cursor as StructureCursor, Identity as StructureIdentity, Query as StructureQuery, Response as StructureResponse};
pub(crate) use structure_index::parser::{MAX_EXTENDED_BYTES, MAX_OBJECT_BYTES, object_budget, continued_heading_level, line_count, MAX_SEMANTIC_BYTES, BodyRows, BlockSummary, CodeSlice, TableSlice, normalize_label as normalize_reference_label};
pub(crate) use markdown_search::{SearchQuery, SearchMatch, ReplaceQuery};
pub(crate) use writing_stats::{StatsQuery, DocumentStats, ByteRange};

/// Native identity catches in-place edits even if a tool restores length and mtime.
pub(crate) fn local_file_stamp(path: &std::path::Path) -> std::io::Result<String> {
    let id =
        edit_journal::BaselineIdentity::read(path).map_err(|e| std::io::Error::other(e.message))?;
    serde_json::to_string(&id).map_err(std::io::Error::other)
}
