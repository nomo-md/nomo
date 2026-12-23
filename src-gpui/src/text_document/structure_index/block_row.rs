//! 临时派生库的行格式。视口只读前十二列，完整块按需补回语法详情。
//! 表随进程创建，不持久化类型编号。未知类型和外部块标识保留原字符串。
use super::{sql, Block, Enhancements, TextDocumentResult};
use crate::text_document::structure_index::parser::{
    BlockSummary, BodyRows, CodeSlice, Footnote, Heading, Reference, TableSlice,
};
use rusqlite::{params, types::Value, Row, Statement};
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;

pub(super) const SCHEMA: &str = "
    CREATE TABLE blocks(
        generation INTEGER NOT NULL, start INTEGER NOT NULL, end INTEGER NOT NULL, id NOT NULL,
        first_line INTEGER NOT NULL, last_line INTEGER NOT NULL, fixed INTEGER NOT NULL, soft INTEGER NOT NULL,
        kind NOT NULL, mode NOT NULL, semantic INTEGER NOT NULL, layout INTEGER NOT NULL, projection TEXT,
        content_version INTEGER NOT NULL, source_hash INTEGER, metrics INTEGER NOT NULL, has_toc INTEGER NOT NULL,
        objects INTEGER NOT NULL, enhancements TEXT, details TEXT, packed BLOB,
        PRIMARY KEY(generation,start), UNIQUE(generation,id)
    ) WITHOUT ROWID;
    CREATE INDEX blocks_incomplete ON blocks(generation,start,end) WHERE semantic=0;
    CREATE INDEX blocks_toc ON blocks(generation,start) WHERE kind='toc_block' OR has_toc=1;";

pub(super) const SUMMARY: &str =
    "b.id,b.start,b.end,b.first_line,b.last_line,b.fixed,b.soft,b.kind,b.mode,b.semantic,b.layout,b.projection";
pub(super) const DETAILS: &str =
    "b.content_version,b.source_hash,b.metrics,b.has_toc,b.objects,b.enhancements,b.details,b.generation,b.packed";

pub(super) const INSERT: &str = "
    INSERT OR REPLACE INTO blocks (
        generation,start,end,id,first_line,last_line,fixed,soft,kind,mode,semantic,layout,projection,
        content_version,source_hash,metrics,has_toc,objects,enhancements,details)
    VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)";

// 目录候选仍使用原类型名，便于 SQLite 用稀疏索引直接查找。
const KINDS: &[&str] = &[
    "paragraph_open", "heading_open", "bullet_list_open", "ordered_list_open", "blockquote_open",
    "fence", "html_block", "table_open", "code_slice", "table_slice", "fragment", "ordered_list_slice",
    "front_matter", "footnote_def_open", "math_display", "embedded_image", "details_open", "callout_open",
];
const MODES: &[&str] = &["semantic", "raw", "object", "object_pages"];

fn encode(names: &[&str], name: &str) -> Value {
    names.iter().position(|&key| key == name)
        .map_or_else(|| Value::Text(name.to_owned()), |i| Value::Integer(i as i64))
}

pub(super) fn paragraph() -> Value { encode(KINDS, "paragraph_open") }
pub(super) fn semantic() -> Value { encode(MODES, "semantic") }

fn decode(names: &[&str], value: Value) -> TextDocumentResult<String> {
    match value {
        Value::Text(name) => Ok(name),
        Value::Integer(index) if names.get(index as usize).is_some() => Ok(names[index as usize].into()),
        _ => Err(sql("块类型编号无效")),
    }
}

pub(super) fn key(id: &str) -> Value {
    if let Some(digits) = id.strip_prefix("native-block-")
        && !digits.starts_with(['0', '+', '-'])
        && let Ok(number) = digits.parse::<i64>()
    {
        return Value::Integer(number);
    }
    Value::Text(id.into())
}

fn id(value: Value) -> TextDocumentResult<String> {
    match value {
        Value::Integer(n) => Ok(format!("native-block-{n}")),
        Value::Text(name) => Ok(name),
        _ => Err(sql("块标识无效")),
    }
}

type Projection = (Option<TableSlice>, Option<CodeSlice>, Option<u64>);
type Details = (bool, Vec<String>, BTreeMap<String, Reference>, Vec<Footnote>);

pub(super) fn insert(
    statement: &mut Statement<'_>, generation: u64, key: &Value, block: &Block,
) -> TextDocumentResult<()> {
    let projection = (block.table_slice.is_some() || block.code_slice.is_some() || block.list_start.is_some())
        .then(|| serde_json::to_string(&(&block.table_slice, &block.code_slice, block.list_start)))
        .transpose().map_err(sql)?;
    let enhancements = (block.enhancements != Enhancements::default())
        .then(|| serde_json::to_string(&block.enhancements)).transpose().map_err(sql)?;
    let details = (!block.headings.is_empty() || !block.references.is_empty()
        || !block.definitions.is_empty() || !block.footnotes.is_empty())
        .then(|| serde_json::to_string(&(!block.headings.is_empty(), &block.references, &block.definitions, &block.footnotes)))
        .transpose().map_err(sql)?;
    statement.execute(params![
        generation, block.from_byte, block.to_byte, key, block.from_line, block.to_line,
        block.body_rows.fixed, block.body_rows.soft, encode(KINDS, &block.kind), encode(MODES, &block.mode),
        block.semantic_complete, block.layout_units, projection, block.content_version, block.source_hash,
        block.metrics_complete, block.has_toc, block.enhancement_objects, enhancements, details,
    ]).map_err(sql)?;
    Ok(())
}

fn optional<T: Default + DeserializeOwned>(row: &Row<'_>, index: usize) -> TextDocumentResult<T> {
    let value = row.get_ref(index).map_err(sql)?;
    if value == rusqlite::types::ValueRef::Null { return Ok(T::default()); }
    serde_json::from_str(value.as_str().map_err(sql)?).map_err(sql)
}

/// 列序对应 SUMMARY。普通段落没有附加 JSON，按原坐标返回，由投影层统一平移。
pub(super) fn summary(row: &Row<'_>) -> TextDocumentResult<BlockSummary> {
    let (table_slice, code_slice, list_start): Projection = optional(row, 11)?;
    Ok(BlockSummary {
        id: id(row.get(0).map_err(sql)?)?,
        from_byte: row.get(1).map_err(sql)?, to_byte: row.get(2).map_err(sql)?,
        from_line: row.get(3).map_err(sql)?, to_line: row.get(4).map_err(sql)?,
        body_rows: BodyRows { fixed: row.get(5).map_err(sql)?, soft: row.get(6).map_err(sql)? },
        kind: decode(KINDS, row.get(7).map_err(sql)?)?,
        mode: decode(MODES, row.get(8).map_err(sql)?)?,
        semantic_complete: row.get(9).map_err(sql)?, layout_units: row.get(10).map_err(sql)?,
        table_slice, code_slice, list_start, estimated_lines: None,
    })
}

pub(super) fn block(db: &rusqlite::Connection, row: &Row<'_>, revision: u64) -> TextDocumentResult<Block> {
    let s = summary(row)?;
    let (has_headings, references, definitions, footnotes): Details = optional(row, 18)?;
    // 标题正文只在大纲表保存一次。原始 Markdown 与纯文本相同时也不重复存储。
    let headings = if has_headings {
        let generation: u64 = row.get(19).map_err(sql)?;
        db.prepare_cached(
            "SELECT level,COALESCE(raw,title),title,byte,line FROM headings
             WHERE generation=?1 AND block_id=?2 ORDER BY heading_index"
        ).map_err(sql)?.query_map(params![generation, s.id], |r| Ok(Heading {
            level: r.get(0)?, text: r.get(1)?, title: r.get(2)?, byte: r.get(3)?, line: r.get(4)?,
        })).map_err(sql)?.collect::<Result<Vec<_>, _>>().map_err(sql)?
    } else { Vec::new() };
    Ok(Block {
        version: revision, id: s.id, from_byte: s.from_byte, to_byte: s.to_byte,
        from_line: s.from_line, to_line: s.to_line, body_rows: s.body_rows,
        kind: s.kind, mode: s.mode, semantic_complete: s.semantic_complete, layout_units: s.layout_units,
        table_slice: s.table_slice, code_slice: s.code_slice, list_start: s.list_start,
        content_version: row.get(12).map_err(sql)?, source_hash: row.get(13).map_err(sql)?,
        metrics_complete: row.get(14).map_err(sql)?, has_toc: row.get(15).map_err(sql)?,
        enhancement_objects: row.get(16).map_err(sql)?, enhancements: optional(row, 17)?,
        headings, references, definitions, footnotes,
    })
}
