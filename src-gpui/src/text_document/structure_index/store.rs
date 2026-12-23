use super::parser::{Block, Enhancements, SYNTAX_VERSION};
use crate::text_document::{TextDocumentError, TextDocumentResult};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
#[path = "block_row.rs"]
mod block_row;
#[path = "cold.rs"]
mod cold;
pub(super) use cold::Space;
use crate::text_document::chunk_reader::DocumentSnapshot;
#[path = "outline.rs"]
mod outline;
#[path = "reclaim.rs"]
mod reclaim;
#[path = "changes.rs"]
mod changes;
pub use changes::ChangeScan;
#[path = "slugs.rs"]
mod slugs;
pub use slugs::SlugScan;

/// 只对校准时使用的上一发布代有效。没有结论时照常分页比对。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutlineComparison {
    pub from: u64,
    pub changed: bool,
}

/// 只在执行构建片段期间安装；清理 SQL 不受已取消任务的回调影响。
pub struct SqlCancellation<'a>(&'a Store);
impl Drop for SqlCancellation<'_> {
    fn drop(&mut self) {
        let _ = self.0.db().progress_handler(0, None::<fn() -> bool>);
        self.0.cancellation.borrow_mut().take();
    }
}

pub const PAGE_ITEMS: usize = 256;
pub const PAGE_BYTES: usize = 256 * 1024;
pub const DISK_BYTES: u64 = 512 * 1024 * 1024;
fn sql(error: impl std::fmt::Display) -> TextDocumentError {
    TextDocumentError::new("structure-storage", error.to_string())
}
fn project(mut block: Block, revision: u64, byte_delta: i64, line_delta: i64) -> Block {
    block.version = revision;
    block.from_byte = block.from_byte.saturating_add_signed(byte_delta);
    block.to_byte = block.to_byte.saturating_add_signed(byte_delta);
    block.from_line = block.from_line.saturating_add_signed(line_delta);
    block.to_line = block.to_line.saturating_add_signed(line_delta);
    for heading in &mut block.headings {
        heading.byte = heading.byte.saturating_add_signed(byte_delta);
        heading.line = heading.line.saturating_add_signed(line_delta);
    }
    for note in &mut block.footnotes {
        note.from_byte = note.from_byte.saturating_add_signed(byte_delta);
        note.to_byte = note.to_byte.saturating_add_signed(byte_delta);
    }
    block
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub document_id: String,
    pub revision: u64,
    pub index_generation: u64,
    pub syntax_version: String,
}
impl Identity {
    pub fn new(document_id: String, revision: u64, generation: u64) -> Self {
        Self {
            document_id,
            revision,
            index_generation: generation,
            syntax_version: SYNTAX_VERSION.into(),
        }
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cursor {
    pub generation: u64,
    pub ordinal: u64,
    #[serde(default)]
    pub offset: usize,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Query {
    OpenOutline {
        default_level: u8,
    },
    OutlineView {
        view_id: String,
        from_index: u64,
        view_generation: Option<u64>,
    },
    SetOutlineFold {
        view_id: String,
        heading_id: String,
        collapsed: bool,
    },
    SetOutlineLevel {
        view_id: String,
        level: u8,
    },
    #[serde(skip_deserializing)]
    SetOutlineRootFoldable {
        view_id: String,
        foldable: bool,
        serial: u64,
    },
    CloseOutline {
        view_id: String,
    },
    Progress,
    /// 仅由本机视口使用，每页的末字节是下一页的起点。
    #[serde(skip_deserializing)]
    ViewportBlocks { from_byte: u64, to_byte: u64 },
    LocateOutline { view_id: String, heading_id: String, byte: u64, parent: bool },
    OutlineAtByte { view_id: String, view_generation: u64, byte: u64 },
    /// 阅读锚点对应的真实标题；不把折叠后可见的父项误认为活动标题。
    HeadingAtByte { byte: u64 },
    Changes { observed_generation: u64 },
    TocBlocks {
        cursor: Option<Cursor>,
    },
    Blocks {
        from_byte: u64,
        to_byte: u64,
        cursor: Option<Cursor>,
    },
    Outline {
        cursor: Option<Cursor>,
    },
    Headings {
        from_byte: u64,
        to_byte: u64,
        cursor: Option<Cursor>,
    },
    Geometry {
        from_byte: u64,
        to_byte: u64,
        #[serde(default = "default_group")]
        group_size: u64,
        cursor: Option<Cursor>,
    },
    Resolve {
        namespace: String,
        key: String,
    },
    References {
        keys: Vec<String>,
    },
}
fn default_group() -> u64 {
    256
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Response {
    #[serde(flatten)]
    pub identity: Identity,
    pub state: String,
    pub indexed_bytes: u64,
    pub total_bytes: u64,
    pub semantic_complete: bool,
    pub failure: Option<String>,
    pub items: Vec<Value>,
    #[serde(skip)]
    pub summaries: Vec<super::parser::BlockSummary>,
    pub next: Option<Cursor>,
    /// 超长单项按 UTF-8 边界续取 JSON；没有静默裁剪标题或定义。
    pub fragment: Option<String>,
}

/// 所有文档共用一个 SQLite pager，容量按字节限制；不保留全量 Rust AST/正文。
/// 派生库可重建，关闭时删除；主库至多 255 MiB，预留等量回滚日志及页头，
/// 新旧版本和中间事务合计不超过 512 MiB。容量失败仍能回滚并保留已发布视图。
pub struct Store {
    connection: Option<Connection>,
    pressure: cold::Pressure,
    path: PathBuf,
    cancellation: std::cell::RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>>,
}
impl Store {
    pub fn cancellable(&self, cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>) -> TextDocumentResult<SqlCancellation<'_>> {
        *self.cancellation.borrow_mut() = Some(cancelled.clone());
        self.db().progress_handler(1000, Some(move || cancelled.load(std::sync::atomic::Ordering::Acquire))).map_err(sql)?;
        Ok(SqlCancellation(self))
    }
    fn check_cancelled(&self) -> TextDocumentResult<()> {
        if self.cancellation.borrow().as_ref().is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire)) {
            return Err(TextDocumentError::new("structure-cancelled", "结构构建已取消"));
        }
        Ok(())
    }
    pub fn toc_baseline(
        &self,
        document: &str,
        data: Option<&str>,
    ) -> TextDocumentResult<Option<String>> {
        if let Some(data) = data {
            self.db()
                .execute(
                    "INSERT OR REPLACE INTO toc_baselines VALUES(?1,?2)",
                    params![document, data],
                )
                .map_err(sql)?;
        }
        self.db()
            .query_row(
                "SELECT payload FROM toc_baselines WHERE document=?1",
                [document],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql)
    }
    pub fn lazy(path: PathBuf) -> Self {
        Self {
            connection: None,
            path,
            cancellation: Default::default(),
            pressure: Default::default(),
        }
    }
    pub fn open(path: PathBuf) -> TextDocumentResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // 派生库使用进程唯一文件且从不跨进程恢复；保留回滚日志保障运行时事务，
        // 不为可重建结构页逐批执行断电持久化 fsync，用户正文仍由文档会话保存。
        let db = Connection::open(&path).map_err(sql)?;
        db.execute_batch("PRAGMA page_size=4096; PRAGMA cache_size=-24576; PRAGMA hard_heap_limit=33554432; PRAGMA cache_spill=1; PRAGMA mmap_size=0; PRAGMA journal_mode=DELETE; PRAGMA synchronous=OFF; PRAGMA temp_store=MEMORY; PRAGMA auto_vacuum=INCREMENTAL;
            CREATE TABLE generations(generation INTEGER PRIMARY KEY, document TEXT NOT NULL, revision INTEGER NOT NULL, state TEXT NOT NULL, indexed INTEGER NOT NULL, total INTEGER NOT NULL, semantic INTEGER NOT NULL DEFAULT 1, failure TEXT);
            CREATE INDEX generations_document ON generations(document, generation);
            CREATE TABLE headings(generation INTEGER NOT NULL, ordinal INTEGER NOT NULL, block_id TEXT NOT NULL, heading_index INTEGER NOT NULL, level INTEGER NOT NULL, title TEXT NOT NULL, raw TEXT, byte INTEGER NOT NULL, line INTEGER NOT NULL, PRIMARY KEY(generation,ordinal));
            CREATE TABLE suffixes(generation INTEGER NOT NULL, base TEXT NOT NULL, next INTEGER NOT NULL, PRIMARY KEY(generation,base));
            CREATE TABLE definitions(generation INTEGER NOT NULL, namespace TEXT NOT NULL, key TEXT NOT NULL, byte INTEGER NOT NULL, end INTEGER NOT NULL, payload TEXT NOT NULL, PRIMARY KEY(generation,namespace,key,byte));
            CREATE TABLE dependencies(generation INTEGER NOT NULL, namespace TEXT NOT NULL, key TEXT NOT NULL, block_id NOT NULL, byte INTEGER NOT NULL, end INTEGER NOT NULL);
            CREATE INDEX dependencies_key ON dependencies(generation,namespace,key);").map_err(sql)?;
        db.execute_batch(block_row::SCHEMA).map_err(sql)?;
        db.pragma_update(
            None,
            "max_page_count",
            (DISK_BYTES / 2 - 1024 * 1024) / 4096,
        )
        .map_err(sql)?;
        db.execute_batch(include_str!("mapping.sql")).map_err(sql)?;
        Ok(Self {
            connection: Some(db),
            path,
            cancellation: Default::default(),
            pressure: Default::default(),
        })
    }
    fn db(&self) -> &Connection {
        self.connection.as_ref().unwrap()
    }
    pub fn create(&mut self, identity: &Identity, total: u64) -> TextDocumentResult<()> {
        if self.connection.is_none() {
            let mut opened = Self::open(self.path.clone())?;
            self.connection = opened.connection.take();
        }
        self.db().execute("INSERT INTO generations(generation,document,revision,state,indexed,total) VALUES(?1,?2,?3,'building',0,?4)", params![identity.index_generation, identity.document_id, identity.revision, total]).map_err(sql)?;
        Ok(())
    }
    pub fn remove(&self, generation: u64) -> TextDocumentResult<()> {
        if self.connection.is_none() {
            return Ok(());
        }
        for table in ["reuse", "slug_reuse", "slug_dirty", "suffixes", "structure_changes", "generations"] {
            self.db()
                .execute(
                    &format!("DELETE FROM {table} WHERE generation=?1"),
                    [generation],
                )
                .map_err(sql)?;
        }
        // 别的文档编辑或发布新修订时，不替正在关闭的标签同步清理积压页。
        self.db().execute("DELETE FROM heading_slugs WHERE generation NOT IN (SELECT generation FROM generations UNION SELECT source_generation FROM slug_reuse UNION SELECT generation FROM retired_sources)", []).map_err(sql)?;
        for table in [
            "blocks",
            "headings",
            "definitions",
            "dependencies",
        ] {
            self.db().execute(&format!("DELETE FROM {table} WHERE generation NOT IN (SELECT generation FROM generations UNION SELECT source_generation FROM reuse UNION SELECT generation FROM retired_sources)"),[]).map_err(sql)?;
        }
        self.db()
            .execute_batch("PRAGMA incremental_vacuum(256)")
            .map_err(sql)?;
        Ok(())
    }
    pub fn fail(&self, generation: u64, reason: &str) -> TextDocumentResult<()> {
        self.db()
            .execute(
                "UPDATE generations SET state='failed',failure=?2 WHERE generation=?1",
                params![generation, reason],
            )
            .map_err(sql)?;
        Ok(())
    }
    #[cfg(test)]
    fn block_at(&self, identity: &Identity, byte: u64) -> TextDocumentResult<Option<Block>> {
        self.read_block(identity, byte, None)
    }
    pub(super) fn read_block(
        &self, identity: &Identity, byte: u64, snapshot: Option<&DocumentSnapshot>,
    ) -> TextDocumentResult<Option<Block>> {
        let Some((source, start, _, bytes, lines)) = self.source_span(identity.index_generation, byte)? else {
            return Ok(None);
        };
        let mut statement = self.db().prepare_cached(&format!(
            "SELECT {},{} FROM blocks b WHERE generation=?1 AND start=?2",
            block_row::SUMMARY, block_row::DETAILS,
        )).map_err(sql)?;
        let mut rows = statement.query(params![source, start]).map_err(sql)?;
        let Some(row) = rows.next().map_err(sql)? else { return Ok(None); };
        let mut blocks = cold::blocks(self.db(), row, identity.revision, bytes, lines, snapshot)?;
        Ok(blocks.find(|block| block.from_byte <= byte && byte < block.to_byte))
    }
    /// 展平映射到实际存储片段；私有页可共享，但不形成修订链或复制整个后缀。
    pub fn reuse_range(
        &self,
        identity: &Identity,
        previous: &Identity,
        from: u64,
        to: u64,
        byte_delta: i64,
        line_delta: i64,
    ) -> TextDocumentResult<()> {
        if from >= to { return Ok(()); }
        let tx = self.db().unchecked_transaction().map_err(sql)?;
        if from > 0 { self.split_page(previous.index_generation, from, false)?; }
        self.split_page(previous.index_generation, to, true)?;
        self.db().execute("INSERT OR IGNORE INTO reuse SELECT ?1,m.source_generation,MAX(m.source_from,?3-m.byte_delta),MIN(m.source_to,?4-m.byte_delta),m.byte_delta+?5,m.line_delta+?6 FROM mappings m WHERE m.generation=?2 AND m.source_from+m.byte_delta<?4 AND m.source_to+m.byte_delta>?3 AND EXISTS(SELECT 1 FROM blocks b WHERE b.generation=m.source_generation AND b.start>=MAX(m.source_from,?3-m.byte_delta) AND b.start<MIN(m.source_to,?4-m.byte_delta) AND b.end<=MIN(m.source_to,?4-m.byte_delta))",params![identity.index_generation,previous.index_generation,from,to,byte_delta,line_delta]).map_err(sql)?;
        // 来源全部语义完整时，任意子区间都完整，无需在编辑路径遍历共享块。
        self.db().execute("UPDATE generations SET semantic=NOT EXISTS(
            SELECT 1 FROM projected_blocks WHERE generation=?1 AND semantic=0)
            WHERE generation=?1 AND semantic=1 AND (SELECT semantic FROM generations WHERE generation=?2)=0",
            params![identity.index_generation, previous.index_generation]).map_err(sql)?;
        tx.commit().map_err(sql)
    }
    /// 只有重名时才需要记录下一个编号。正常发布、前缀拼接与增量修订共用同一去重规则。
    fn next_slug(
        &self, generation: u64, base: &str, occupied: &mut rusqlite::Statement<'_>,
    ) -> TextDocumentResult<String> {
        if !occupied.exists(params![generation, base]).map_err(sql)? { return Ok(base.to_owned()); }
        let db = self.db();
        let mut suffix: u64 = db.prepare_cached(
            "SELECT next FROM suffixes WHERE generation=?1 AND base=?2"
        ).map_err(sql)?.query_row(params![generation, base], |r| r.get(0))
            .optional().map_err(sql)?.unwrap_or(2);
        let slug = loop {
            self.check_cancelled()?;
            let slug = format!("{base}-{suffix}");
            suffix += 1;
            if !occupied.exists(params![generation, slug]).map_err(sql)? { break slug; }
        };
        db.prepare_cached("INSERT OR REPLACE INTO suffixes VALUES(?1,?2,?3)")
            .map_err(sql)?.execute(params![generation, base, suffix]).map_err(sql)?;
        Ok(slug)
    }

    /// 分批校准全局 slug；未完成校准前不会声明生成完成。
    pub fn calibrate(&self, identity: &Identity, from: u64) -> TextDocumentResult<Option<u64>> {
        let db = self.db();
        let generation = identity.index_generation;
        // 只在全局顺序已知后分配一次标题锚点，避免每个物理片段再保存一套临时名称及唯一索引。
        self.check_cancelled()?;
        let has_reuse = db.prepare_cached("SELECT 1 FROM reuse WHERE generation=?1 LIMIT 1")
            .map_err(sql)?.exists([generation]).map_err(sql)?;
        let tx = db.unchecked_transaction().map_err(sql)?;
        // 共享片段只能按映射后的字节顺序去重，不把正在生成的 slug 表再联入查询。
        let mut statement = db.prepare_cached(if has_reuse {
            "SELECT h.byte+m.byte_delta,h.base,h.level FROM mappings m JOIN headings h
             ON h.generation=m.source_generation AND h.byte>=MAX(m.source_from,?2-m.byte_delta)
             AND h.byte<m.source_to WHERE m.generation=?1 ORDER BY 1 LIMIT 256"
        } else {
            "SELECT byte,base,level FROM headings WHERE generation=?1 AND byte>=?2 ORDER BY byte LIMIT 256"
        }).map_err(sql)?;
        let rows = statement.query_map(params![generation, from], |r| {
            Ok((r.get::<_, u64>(0)?, r.get::<_, String>(1)?, r.get::<_, u8>(2)?))
        }).map_err(sql)?.collect::<Result<Vec<_>, _>>().map_err(sql)?;
        let before: u64 = if rows.iter().any(|(_, base, _)| base.is_empty()) {
            db.query_row("SELECT COUNT(*) FROM heading_slugs WHERE generation=?1",
                [generation], |r| r.get(0)).map_err(sql)?
        } else { 0 };
        let mut occupied = db.prepare_cached(
            "SELECT 1 FROM heading_slugs WHERE generation=?1 AND slug=?2"
        ).map_err(sql)?;
        let mut insert = db.prepare_cached(
            "INSERT INTO heading_slugs(generation,byte,slug,level) VALUES(?1,?2,?3,?4)"
        ).map_err(sql)?;
        for (index, (byte, base, level)) in rows.iter().enumerate() {
            self.check_cancelled()?;
            let fallback;
            let base = if base.is_empty() {
                fallback = format!("heading-{}", before + index as u64 + 1);
                &fallback
            } else { base };
            let slug = self.next_slug(generation, base, &mut occupied)?;
            insert.execute(params![generation, byte, slug, level]).map_err(sql)?;
        }
        tx.commit().map_err(sql)?;
        Ok(if rows.len() == 256 {
            rows.last().map(|(byte, _, _)| byte + 1)
        } else {
            None
        })
    }
    pub fn publish(
        &self,
        identity: &Identity,
        blocks: &[Block],
        consumed: u64,
        complete: bool,
    ) -> TextDocumentResult<()> {
        let db = self.db();
        let generation = identity.index_generation;
        // 单片段事务的行数与源码上限绑定；调用方在片段之间释放数据库锁。
        let transaction = db.unchecked_transaction().map_err(sql)?;
        let mut heading_ordinal: u64 = db
            .query_row(
                "SELECT COALESCE(MAX(ordinal)+1,0) FROM headings WHERE generation=?1",
                [generation],
                |r| r.get(0),
            )
            .map_err(sql)?;
        // 每批复用热路径语句，避免对每个正文块重复编译相同 SQL。
        let mut find_block = db.prepare_cached("SELECT 1 FROM blocks WHERE generation=?1 AND id=?2").map_err(sql)?;
        let mut write_block = db.prepare_cached(block_row::INSERT).map_err(sql)?;
        let mut write_heading = db.prepare_cached(
            "INSERT INTO headings VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)"
        ).map_err(sql)?;
        for block in blocks {
            let block_key = block_row::key(&block.id);
            let existing = find_block.exists(params![generation, block_key]).map_err(sql)?;
            block_row::insert(&mut write_block, generation, &block_key, block)?;
            // 只有末尾原文区域允许延长，不重复发布标题和引用。
            if existing { continue; }
            for (i, heading) in block.headings.iter().enumerate() {
                let filtered: String = heading
                    .title
                    .to_lowercase()
                    .chars()
                    .filter(|ch| ch.is_alphanumeric() || ch.is_whitespace() || *ch == '-')
                    .collect();
                let base = filtered.split_whitespace().collect::<Vec<_>>().join("-");
                let raw = (heading.text != heading.title).then_some(&heading.text);
                write_heading.execute(params![
                    generation, heading_ordinal, block.id, i, heading.level, heading.title,
                    raw, heading.byte, heading.line, base
                ]).map_err(sql)?;
                heading_ordinal += 1;
            }
            for (key, definition) in &block.definitions {
                db.execute(
                    "INSERT OR IGNORE INTO definitions VALUES(?1,'link',?2,?3,?4,?5,?6)",
                    params![
                        generation,
                        key,
                        block.from_byte,
                        block.to_byte,
                        serde_json::to_string(definition).map_err(sql)?,
                        block_key
                    ],
                )
                .map_err(sql)?;
            }
            for key in &block.references {
                db.execute(
                    "INSERT INTO dependencies VALUES(?1,'link',?2,?3,?4,?5)",
                    params![generation, key, block_key, block.from_byte, block.to_byte],
                )
                .map_err(sql)?;
            }
            for note in &block.footnotes {
                if note.definition {
                    db.execute(
                        "INSERT OR IGNORE INTO definitions VALUES(?1,'footnote',?2,?3,?4,'{}',?5)",
                        params![
                            generation,
                            note.label,
                            note.from_byte,
                            note.to_byte,
                            block_key
                        ],
                    )
                    .map_err(sql)?;
                } else {
                    db.execute(
                        "INSERT INTO dependencies VALUES(?1,'footnote',?2,?3,?4,?5)",
                        params![
                            generation,
                            note.label,
                            block_key,
                            note.from_byte,
                            note.to_byte
                        ],
                    )
                    .map_err(sql)?;
                }
            }
        }
        db.execute("UPDATE generations SET indexed=?2,state=?3,semantic=semantic AND ?4 WHERE generation=?1", params![generation,consumed,if complete { "ready" } else { "building" },blocks.iter().all(|b| b.semantic_complete)]).map_err(sql)?;
        transaction.commit().map_err(sql)?;
        Ok(())
    }
    /// 命中的物理代数、起点、共享段上界、字节差和行差。游标落在未发布尾部时返回空。
    fn source_span(&self, generation: u64, from: u64) -> TextDocumentResult<Option<(u64,u64,u64,i64,i64)>> {
        let db = self.db();
        let mut lookup = db.prepare_cached(
            "SELECT m.source_generation,b.start,m.source_to,m.byte_delta,m.line_delta
             FROM mappings m JOIN blocks b ON b.generation=m.source_generation AND b.start=(
                 SELECT p.start FROM blocks p WHERE p.generation=m.source_generation
                 AND p.start>=m.source_from AND p.start<=?2-m.byte_delta
                 ORDER BY p.start DESC LIMIT 1)
             WHERE m.generation=?1 AND ?2-m.byte_delta>=m.source_from AND ?2-m.byte_delta<m.source_to
                 AND b.end<=m.source_to AND b.end>?2-m.byte_delta LIMIT 1",
        ).map_err(sql)?;
        lookup.query_row(params![generation, from], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
        }).optional().map_err(sql)
    }

    /// 每页先用源坐标索引定位包含起点的块，再顺读这一段的物理页。
    /// 遇到复用边界或本代的间隙就交回续读位置，下一页重新解析映射。
    /// 这样不会在每个游标位置给所有投影后的块排序，也不持有完整文档的块列表。
    fn viewport_page(&self, generation: u64, from: u64, to: u64) -> TextDocumentResult<Vec<super::parser::BlockSummary>> {
        use super::parser::BlockSummary;
        if from >= to { return Ok(Vec::new()); }
        let db = self.db();
        let span = self.source_span(generation, from)?;
        let Some((source, start, end, bytes, lines)) = span else { return Ok(Vec::new()); };
        let mut page = db.prepare_cached(&format!(
            "SELECT {},b.packed FROM blocks b WHERE generation=?1 AND start>=?2 AND start<MIN(?3,?4-?5)
             AND end<=?3 ORDER BY start LIMIT ?6", block_row::SUMMARY,
        )).map_err(sql)?;
        let mut rows = page.query(params![source, start, end, to, bytes, PAGE_ITEMS]).map_err(sql)?;
        let mut result = Vec::with_capacity(PAGE_ITEMS);
        let mut expected = start;
        let mut used = 0;
        'page: while let Some(row) = rows.next().map_err(sql)? {
            for mut block in cold::summaries(row)? {
                if block.from_byte != expected { break 'page; }
                expected = block.to_byte;
                if block.to_byte.saturating_add_signed(bytes) <= from { continue; }
                if block.from_byte.saturating_add_signed(bytes) >= to || result.len() == PAGE_ITEMS { break 'page; }
                let size = std::mem::size_of::<BlockSummary>() + block.id.len() + block.kind.len()
                    + block.mode.len() + block.code_slice.as_ref().map_or(0, |code| code.language.len());
                if used + size > PAGE_BYTES {
                    if result.is_empty() {
                        return Err(TextDocumentError::new("structure-page-limit", "单项分组信息超过分页预算"));
                    }
                    break 'page;
                }
                used += size;
                block.from_byte = block.from_byte.saturating_add_signed(bytes);
                block.to_byte = block.to_byte.saturating_add_signed(bytes);
                block.from_line = block.from_line.saturating_add_signed(lines);
                block.to_line = block.to_line.saturating_add_signed(lines);
                result.push(block);
            }
        }
        Ok(result)
    }
    pub fn query(&self, identity: &Identity, query: Query) -> TextDocumentResult<Response> {
        self.query_snapshot(identity, query, None)
    }
    pub(super) fn query_snapshot(
        &self, identity: &Identity, query: Query, snapshot: Option<&DocumentSnapshot>,
    ) -> TextDocumentResult<Response> {
        if self.connection.is_none() {
            return Err(TextDocumentError::new(
                "structure-generation-expired",
                "结构索引尚未创建",
            ));
        }
        let db = self.db();
        let generation = identity.index_generation;
        let mut response = db.query_row("SELECT document,revision,state,indexed,total,semantic,failure FROM generations WHERE generation=?1", [generation], |r| {
            Ok((r.get::<_,String>(0)?,r.get::<_,u64>(1)?,Response { identity: identity.clone(),state:r.get(2)?,indexed_bytes:r.get(3)?,total_bytes:r.get(4)?,semantic_complete:r.get(5)?,failure:r.get(6)?,items:vec![],summaries:vec![],next:None,fragment:None }))
        }).optional().map_err(sql)?.ok_or_else(|| TextDocumentError::new("structure-generation-expired", "结构生成版本已释放"))?;
        if response.0 != identity.document_id
            || response.1 != identity.revision
            || identity.syntax_version != SYNTAX_VERSION
        {
            return Err(TextDocumentError::new(
                "structure-generation-conflict",
                "结构版本身份不匹配",
            ));
        }
        let response = &mut response.2;
        let cursor = match &query {
            Query::Blocks { cursor, .. }
            | Query::TocBlocks { cursor }
            | Query::Outline { cursor }
            | Query::Headings { cursor, .. }
            | Query::Geometry { cursor, .. } => cursor.clone(),
            _ => None,
        };
        if cursor.as_ref().is_some_and(|c| c.generation != generation) {
            return Err(TextDocumentError::new(
                "structure-cursor-expired",
                "分页游标属于另一生成版本",
            ));
        }
        let ordinal = cursor.as_ref().map(|c| c.ordinal).unwrap_or(0);
        let offset = cursor.as_ref().map(|c| c.offset).unwrap_or(0);
        match query {
            query @ (Query::OpenOutline { .. }
            | Query::OutlineView { .. }
            | Query::SetOutlineFold { .. }
            | Query::SetOutlineLevel { .. }
            | Query::SetOutlineRootFoldable { .. }
            | Query::CloseOutline { .. }) => self.outline_query(identity, query, response)?,
            Query::OutlineAtByte { view_id, view_generation, byte } => {
                self.outline_at_byte(identity, &view_id, view_generation, byte, response)?;
            }
            Query::Progress => {}
            Query::HeadingAtByte { byte } => {
                if response.state == "ready" {
                    // 每个映射段只查索引中的最近一个候选，滚动时不遍历整篇标题。
                    let mut heading: Option<Value> = db.query_row(
                        "SELECT h.block_id,h.heading_index,h.byte+m.byte_delta,h.level FROM mappings m JOIN headings h ON h.generation=m.source_generation AND h.byte=(SELECT p.byte FROM headings p WHERE p.generation=m.source_generation AND p.byte>=m.source_from AND p.byte<m.source_to AND p.byte<=?2-m.byte_delta ORDER BY p.byte DESC LIMIT 1) WHERE m.generation=?1 ORDER BY h.byte+m.byte_delta DESC LIMIT 1",
                        params![generation, byte],
                        |r| Ok(json!({"blockId":r.get::<_,String>(0)?,"blockHeadingIndex":r.get::<_,u64>(1)?,"byte":r.get::<_,u64>(2)?,"level":r.get::<_,u8>(3)?})),
                    ).optional().map_err(sql)?;
                    if heading.is_none() {
                        heading = db.query_row("SELECT h.block_id,h.heading_index,h.byte+m.byte_delta,h.level FROM mappings m JOIN headings h ON h.generation=m.source_generation AND h.byte=(SELECT p.byte FROM headings p WHERE p.generation=m.source_generation AND p.byte>=m.source_from AND p.byte<m.source_to ORDER BY p.byte LIMIT 1) WHERE m.generation=?1 ORDER BY h.byte+m.byte_delta LIMIT 1",[generation],
                            |r| Ok(json!({"blockId":r.get::<_,String>(0)?,"blockHeadingIndex":r.get::<_,u64>(1)?,"byte":r.get::<_,u64>(2)?,"level":r.get::<_,u8>(3)?}))).optional().map_err(sql)?;
                    }
                    if let Some(heading) = heading { response.items.push(heading); }
                }
            }
            Query::LocateOutline { view_id, heading_id, byte, parent } => {
                self.outline_query(identity, Query::OutlineView {view_id: view_id.clone(),from_index:0,view_generation:None}, response)?;
                response.items.clear();
                let heading: Option<(u64,u8)> = db.query_row("SELECT byte,level FROM raw_headings WHERE generation=?1 AND block_id||':'||heading_index=?2 LIMIT 1",params![generation,heading_id],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(sql)?;
                let target = match heading {
                    Some((at,level)) if parent => db.query_row("SELECT MAX(byte) FROM raw_headings WHERE generation=?1 AND byte<?2 AND level<?3",params![generation,at,level],|r|r.get::<_,Option<u64>>(0)).map_err(sql)?,
                    Some((at,_)) => Some(at), None => None,
                };
                let target = target.unwrap_or(byte);
                let (scan,complete):(u64,bool)=db.query_row("SELECT scan_byte,complete FROM outline_views WHERE view_id=?1",[&view_id],|r|Ok((r.get(0)?,r.get(1)?))).map_err(sql)?;
                let position:Option<u64>= if scan>target || complete { db.query_row("SELECT position FROM outline_rows WHERE view_id=?1 AND byte<=?2 ORDER BY byte DESC LIMIT 1",params![view_id,target],|r|r.get(0)).optional().map_err(sql)? } else {None};
                response.items.push(json!({"position":position,"complete":complete || scan>target}));
            }
            Query::Changes { observed_generation } => {
                if response.state == "ready" { response.items.push(self.changes(generation, observed_generation)?); }
            }
            Query::ViewportBlocks { from_byte, to_byte } => {
                response.summaries = self.viewport_page(generation, from_byte, to_byte)?;
            }
            query @ (Query::Blocks { .. } | Query::TocBlocks { .. }) => {
                let (from_byte, to_byte, toc) = match query {
                    Query::Blocks {
                        from_byte, to_byte, ..
                    } => (from_byte, to_byte, false),
                    _ => (0, response.total_bytes, true),
                };
                // 将可见字节范围反投影到物理索引，避免对整份共享后缀排序。起点可能在块内。
                let filter = if toc { " AND (b.kind='toc_block' OR b.has_toc=1)" } else { "" };
                let mut statement = db.prepare_cached(&format!(
                    "SELECT {},{},m.byte_delta,m.line_delta FROM mappings m
                     JOIN blocks b ON b.generation=m.source_generation
                       AND b.start>=MAX(m.source_from,COALESCE((
                           SELECT start FROM blocks p WHERE p.generation=m.source_generation
                            AND p.start<=MAX(?2,?3)-m.byte_delta ORDER BY p.start DESC LIMIT 1),m.source_from))
                       AND b.start<MIN(m.source_to,?4-m.byte_delta) AND b.end<=m.source_to AND b.end>MAX(?2,?3)-m.byte_delta
                     WHERE m.generation=?1{filter}
                     ORDER BY b.start+m.byte_delta LIMIT 258", block_row::SUMMARY, block_row::DETAILS,
                )).map_err(sql)?;
                let mut rows = statement.query(params![generation, ordinal, from_byte, to_byte]).map_err(sql)?;
                let mut bytes = 2048;
                'page: while let Some(row) = rows.next().map_err(sql)? {
                    if !toc && response.items.is_empty() {
                        self.keep_window(row.get("generation").map_err(sql)?, row.get("start").map_err(sql)?);
                    }
                    let blocks = cold::blocks(db, row, identity.revision,
                        row.get("byte_delta").map_err(sql)?, row.get("line_delta").map_err(sql)?, snapshot)?;
                    for block in blocks {
                        if block.from_byte < ordinal || block.to_byte <= from_byte || block.from_byte >= to_byte { continue; }
                        let index = block.from_byte;
                        let payload = serde_json::to_string(&block).map_err(sql)?;
                        if response.items.len() == PAGE_ITEMS
                            || (!response.items.is_empty() && bytes + payload.len() > PAGE_BYTES - 2048)
                        {
                            response.next = Some(Cursor {
                                generation,
                                ordinal: index,
                                offset: 0,
                            });
                            break 'page;
                        }
                        if payload.len() > PAGE_BYTES - 4096 || offset > 0 {
                            if !response.items.is_empty() {
                                response.next = Some(Cursor {
                                    generation,
                                    ordinal: index,
                                    offset: 0,
                                });
                                break 'page;
                            }
                            if offset >= payload.len() || !payload.is_char_boundary(offset) {
                                return Err(TextDocumentError::new(
                                    "structure-cursor-invalid",
                                    "结构续取偏移无效",
                                ));
                            }
                            // JSON string 转义最坏六倍，给响应身份与字段留足空间。
                            let mut end = (offset + (PAGE_BYTES - 4096) / 6).min(payload.len());
                            while !payload.is_char_boundary(end) {
                                end -= 1;
                            }
                            response.fragment = Some(payload[offset..end].to_owned());
                            response.next = Some(Cursor {
                                generation,
                                ordinal: if end == payload.len() {
                                    index + 1
                                } else {
                                    index
                                },
                                offset: if end == payload.len() { 0 } else { end },
                            });
                            break 'page;
                        }
                        bytes += payload.len();
                        response
                            .items
                            .push(serde_json::from_str(&payload).map_err(sql)?);
                    }
                }
                if response.next.is_none()
                    && response.state == "building"
                    && response.indexed_bytes < to_byte
                {
                    let (last,raw) = self.read_block(identity, response.indexed_bytes.saturating_sub(1), snapshot)?
                        .map_or((0,false), |block| (block.from_byte, block.mode == "raw"));
                    response.next = Some(Cursor {
                        generation,
                        ordinal: if raw {
                            last
                        } else if response.indexed_bytes == 0 {
                            0
                        } else {
                            last + 1
                        },
                        offset: 0,
                    });
                }
            }
            query @ (Query::Outline { .. } | Query::Headings { .. }) => {
                let (from, to) = match query {
                    Query::Headings {
                        from_byte, to_byte, ..
                    } => (from_byte, to_byte),
                    _ => (0, response.total_bytes),
                };
                // 全局 slug 校准结束前不提供可用于导航或写入的临时 slug。
                if response.state != "ready" {
                    return Ok(std::mem::replace(
                        response,
                        Response {
                            identity: identity.clone(),
                            state: String::new(),
                            indexed_bytes: 0,
                            total_bytes: 0,
                            semantic_complete: false,
                            failure: None,
                            items: vec![],
                            summaries: vec![],
                            next: None,
                            fragment: None,
                        },
                    ));
                }
                let mut statement = db.prepare("SELECT byte,block_id,heading_index,level,title,slug,byte,line FROM projected_headings WHERE generation=?1 AND byte>=?2 AND byte<?3 ORDER BY byte LIMIT 257").map_err(sql)?;
                let rows = statement.query_map(params![generation,ordinal.max(from),to], |r| Ok((r.get::<_,u64>(0)?,json!({"blockId":r.get::<_,String>(1)?,"blockHeadingIndex":r.get::<_,u64>(2)?,"level":r.get::<_,u8>(3)?,"title":r.get::<_,String>(4)?,"id":r.get::<_,String>(5)?,"byte":r.get::<_,u64>(6)?,"line":r.get::<_,u64>(7)?})))).map_err(sql)?;
                let mut bytes = 2048;
                for row in rows {
                    let (index, item) = row.map_err(sql)?;
                    let size = serde_json::to_vec(&item).map_err(sql)?.len();
                    if response.items.len() == PAGE_ITEMS || bytes + size > PAGE_BYTES - 2048 {
                        response.next = Some(Cursor {
                            generation,
                            ordinal: index,
                            offset: 0,
                        });
                        break;
                    }
                    bytes += size;
                    response.items.push(item);
                }
            }
            Query::Geometry {
                from_byte,
                to_byte,
                group_size,
                ..
            } => {
                let size = group_size.clamp(1, 1 << 30);
                let mut statement = db.prepare(
                    "SELECT start,end,layout,enhancements,metrics,packed FROM projected_blocks
                     WHERE generation=?1 AND end>MAX(?2,?3) AND start<?4 ORDER BY start LIMIT ?5"
                ).map_err(sql)?;
                let limit = (size * PAGE_ITEMS as u64).min(65536);
                let mut rows = statement.query(params![generation, ordinal, from_byte, to_byte, limit + 1]).map_err(sql)?;
                let mut group: Option<(u64, u64, u64, u64, u64, Enhancements, bool)> = None;
                let mut count = 0;
                'page: while let Some(row) = rows.next().map_err(sql)? {
                    let layout: u64 = row.get(2).map_err(sql)?;
                    let enhancements: Option<String> = row.get(3).map_err(sql)?;
                    let complete: bool = row.get(4).map_err(sql)?;
                    for (from, to) in cold::geometry(row, row.get(0).map_err(sql)?, row.get(1).map_err(sql)?)? {
                        if from < ordinal || to <= from_byte || from >= to_byte { continue; }
                        if count == limit { break 'page; }
                        count += 1;
                        let i = from;
                        let current =
                            group.get_or_insert((i, from, to, 0, 0, Enhancements::default(), true));
                        current.2 = to;
                        current.3 += 1;
                        current.4 += layout;
                        if let Some(enhancements) = &enhancements {
                            current.5.add(&serde_json::from_str(enhancements).map_err(sql)?);
                        }
                        current.6 &= complete;
                        response.next = Some(Cursor {
                            generation,
                            ordinal: i + 1,
                            offset: 0,
                        });
                        if current.3 == size {
                            let g = group.take().unwrap();
                            response.items.push(json!({"ordinal":g.0,"fromByte":g.1,"toByte":g.2,"blockCount":g.3,"layoutUnits":g.4,"enhancements":g.5,"metricsComplete":g.6}));
                        }
                    }
                }
                if let Some(g) = group {
                    response.items.push(json!({"ordinal":g.0,"fromByte":g.1,"toByte":g.2,"blockCount":g.3,"layoutUnits":g.4,"enhancements":g.5,"metricsComplete":g.6}));
                }
            }
            Query::Resolve { namespace, key } => {
                let target: Option<Value> = if response.state != "ready" {
                    None
                } else if namespace == "heading" || namespace == "slug" {
                    let predicate = if namespace == "heading" {
                        "h.block_id||':'||h.heading_index=?2"
                    } else {
                        "h.slug=?2"
                    };
                    let heading=db.query_row(&format!("SELECT h.byte,h.block_id,h.slug,h.level,h.line,h.heading_index FROM projected_headings h WHERE h.generation=?1 AND {predicate}"),params![generation,key],|r|Ok((r.get::<_,u64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,u8>(3)?,r.get::<_,u64>(4)?,r.get::<_,u64>(5)?))).optional().map_err(sql)?;
                    if let Some((byte,block,slug,level,line,heading_index))=heading {
                        let end:u64=db.query_row("SELECT COALESCE(MIN(byte),?4) FROM raw_headings WHERE generation=?1 AND byte>?2 AND level<=?3",params![generation,byte,level,response.total_bytes],|r|r.get(0)).map_err(sql)?;
                        Some(json!({"fromByte":byte,"blockId":block,"slug":slug,"toByte":end,"line":line,"level":level,"blockHeadingIndex":heading_index}))
                    } else {None}
                } else if namespace == "footnoteReference" {
                    db.query_row("SELECT d.byte+b.byte_delta,d.end+b.byte_delta FROM projected_blocks b JOIN dependencies d ON d.generation=b.source_generation AND d.block_id=b.id WHERE b.generation=?1 AND d.namespace='footnote' AND d.key=?2 ORDER BY d.byte+b.byte_delta LIMIT 1",params![generation,key],|r|Ok(json!({"fromByte":r.get::<_,u64>(0)?,"toByte":r.get::<_,u64>(1)?}))).optional().map_err(sql)?
                } else {
                    if namespace != "link" && namespace != "footnote" {
                        return Err(TextDocumentError::new(
                            "structure-namespace",
                            "未知结构引用命名空间",
                        ));
                    }
                    let key = if namespace == "link" {
                        super::parser::normalize_label(&key)
                    } else {
                        key
                    };
                    db.query_row("SELECT byte,end,payload FROM projected_definitions WHERE generation=?1 AND namespace=?2 AND key=?3 ORDER BY byte LIMIT 1",params![generation,namespace,key],|r|Ok(json!({"fromByte":r.get::<_,u64>(0)?,"toByte":r.get::<_,u64>(1)?,"definition":r.get::<_,String>(2)?}))).optional().map_err(sql)?
                };
                response.items.push(json!({"status": if target.is_some(){"found"} else if response.state=="ready" && response.semantic_complete {"missing"} else {"incomplete"},"target":target}));
            }
            Query::References { keys } => {
                if keys.len() > PAGE_ITEMS {
                    return Err(TextDocumentError::new(
                        "structure-page-limit",
                        "引用查询超过 256 项",
                    ));
                }
                let mut bytes = 2048;
                for key in keys {
                    let key = super::parser::normalize_label(&key);
                    let value:Option<(u64, String)>=db.query_row("SELECT byte,payload FROM projected_definitions WHERE generation=?1 AND namespace='link' AND key=?2 ORDER BY byte LIMIT 1",params![generation,key],|r|Ok((r.get(0)?, r.get(1)?))).optional().map_err(sql)?;
                    if let Some((byte, value)) = value {
                        let item = json!({"key":key,"fromByte":byte,"definition":serde_json::from_str::<Value>(&value).map_err(sql)?});
                        bytes += serde_json::to_vec(&item).map_err(sql)?.len();
                        if bytes > PAGE_BYTES - 2048 {
                            return Err(TextDocumentError::new(
                                "structure-page-limit",
                                "引用结果超过单页字节预算，请缩小查询范围",
                            ));
                        }
                        response.items.push(item);
                    }
                }
            }
        }
        Ok(std::mem::replace(
            response,
            Response {
                identity: identity.clone(),
                state: String::new(),
                indexed_bytes: 0,
                total_bytes: 0,
                semantic_complete: false,
                failure: None,
                items: vec![],
                summaries: vec![],
                next: None,
                fragment: None,
            },
        ))
    }
}
impl Drop for Store {
    fn drop(&mut self) {
        if self.connection.is_none() {
            return;
        }
        drop(self.connection.take());
        if let Err(error) = std::fs::remove_file(&self.path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                crate::app_logger::warn("StructureIndex", &format!("清理派生索引失败：{error}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{parser::parse_fragment, scanner::Scanner};
    use super::*;
    fn store() -> Store {
        let path = std::env::temp_dir().join(format!(
            "nomo-structure-store-{}-{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        Store::open(path).unwrap()
    }
    #[test]
    fn dense_paragraphs_keep_the_same_block_and_geometry_queries() {
        let mut store = store();
        let identity = Identity::new("dense".into(), 4, 1);
        let source = "普通 **段落**\n\n一段含 `code` 与 $x$ 的正文\n\n结尾";
        let blocks = parse_fragment(source, identity.revision, true).unwrap();
        let end = source.len() as u64;
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].enhancements, Enhancements::default());
        assert!(blocks[1].enhancements.total() > 0);
        store.create(&identity, end).unwrap();
        store.publish(&identity, &blocks, end, true).unwrap();

        let compact: bool = store.db().query_row(
            "SELECT typeof(id)='integer' AND typeof(kind)='integer' AND typeof(mode)='integer'
               AND details IS NULL AND enhancements IS NULL AND projection IS NULL
             FROM blocks WHERE generation=1 AND start=0",
            [], |row| row.get(0),
        ).unwrap();
        assert!(compact, "普通段落应完全不存 JSON 和重复类型名");
        let geometry_tables: u64 = store.db().query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='geometry'", [], |row| row.get(0),
        ).unwrap();
        assert_eq!(geometry_tables, 0);
        let page = store.query(&identity, Query::Blocks { from_byte: 0, to_byte: end, cursor: None }).unwrap();
        assert_eq!(json!(page.items), json!(blocks));
        for block in &blocks {
            let found = store.block_at(&identity, block.from_byte).unwrap().unwrap();
            assert_eq!(&found, block);
        }
        for size in [1, 3] {
            let page = store.query(&identity, Query::Geometry {
                from_byte: 0, to_byte: end, group_size: size, cursor: None,
            }).unwrap();
            assert_eq!(page.items.len(), blocks.len() / size as usize);
            for (item, group) in page.items.iter().zip(blocks.chunks(size as usize)) {
                let mut counts = Enhancements::default();
                for block in group { counts.add(&block.enhancements); }
                assert_eq!(item["enhancements"], json!(counts));
            }
        }
    }
    #[test]
    fn compact_storage_round_trips_external_keys_unknown_kinds_and_modes() {
        let mut store = store();
        let identity = Identity::new("external".into(), 4, 1);
        let source = "a\n\nb\n\nc\n\nd\n\ne";
        let mut blocks = parse_fragment(source, identity.revision, true).unwrap();
        let keys = ["native-block-17", "17", "native-block-017", "native-block-+17", "native-block-18446744073709551615"];
        assert_eq!(blocks.len(), keys.len());
        for (block, key) in blocks.iter_mut().zip(keys) {
            block.id = key.to_owned();
            block.kind = "external-custom".into();
            block.mode = "0".into();
        }
        let end = source.len() as u64;
        store.create(&identity, end).unwrap();
        store.publish(&identity, &blocks, end, true).unwrap();
        let page = store.query(&identity, Query::Blocks { from_byte: 0, to_byte: end, cursor: None }).unwrap();
        assert_eq!(json!(page.items), json!(blocks));
        for block in &blocks {
            assert_eq!(store.block_at(&identity, block.from_byte).unwrap().as_ref(), Some(block));
        }
    }
    #[test]
    fn compact_storage_preserves_nonempty_metadata_even_without_enhancements() {
        let mut store = store();
        let identity = Identity::new("metadata".into(), 1, 1);
        let source = "# A\n\n正文 [ref][id] 和 [^note]\n\n[id]: /a\n\n[^note]: 说明\n";
        let batch = Scanner::new(1, 0, 1).push(source, true).unwrap();
        assert!(batch.blocks.iter().any(|b| !b.headings.is_empty()));
        assert!(batch.blocks.iter().any(|b| !b.references.is_empty()));
        assert!(batch.blocks.iter().any(|b| !b.definitions.is_empty()));
        assert!(batch.blocks.iter().any(|b| !b.footnotes.is_empty()));
        store.create(&identity, source.len() as u64).unwrap();
        store.publish(&identity, &batch.blocks, batch.consumed_bytes, true).unwrap();
        let page = store.query(&identity, Query::Blocks {
            from_byte: 0, to_byte: source.len() as u64, cursor: None,
        }).unwrap();
        assert_eq!(json!(page.items), json!(batch.blocks));
    }
    #[test]
    fn shared_heading_text_matches_full_blocks_after_a_prefix_shift() {
        let mut store = store();
        let first = Identity::new("doc".into(), 1, 1);
        let second = Identity::new("doc".into(), 2, 2);
        let text = "# Plain\n\n## **粗体** `code` [link](url)\n\n### Plain\n";
        let end = text.len() as u64;
        let batch = Scanner::new(1, 0, 1).push(text, true).unwrap();
        assert!(batch.blocks.iter().flat_map(|b| &b.headings).any(|h| h.title != h.text));
        store.create(&first, end).unwrap();
        store.publish(&first, &batch.blocks, end, false).unwrap();
        assert_eq!(store.db().query_row("SELECT COUNT(*) FROM headings WHERE raw IS NULL",
            [], |row| row.get::<_, usize>(0)).unwrap(), 2);
        store.create(&second, end + 7).unwrap();
        store.reuse_range(&second, &first, 0, end, 7, 2).unwrap();
        store.publish(&second, &[], end + 7, false).unwrap();
        let mut cursor = 0;
        while let Some(next) = store.calibrate(&second, cursor).unwrap() { cursor = next; }
        store.publish(&second, &[], end + 7, true).unwrap();
        let blocks = store.query(&second, Query::Blocks { from_byte: 7, to_byte: end + 7, cursor: None }).unwrap();
        let expected: Vec<_> = batch.blocks.into_iter().map(|b| project(b, 2, 7, 2)).collect();
        assert_eq!(json!(blocks.items), json!(expected));
        let items = store.query(&second, Query::Outline { cursor: None }).unwrap().items;
        assert_eq!(items[2]["id"], "plain-2");
    }

    #[test]
    fn outline_query_does_not_load_all_other_documents_slugs_into_memory() {
        let mut store = store();
        let first = Identity::new("current".into(), 0, 1);
        let other = Identity::new("background".into(), 0, 2);
        let text = "# A\n\n# A\n";
        let size = text.len() as u64;
        store.create(&first, size).unwrap();
        store.publish(&first, &parse_fragment(text, 0, true).unwrap(), size, false).unwrap();
        store.calibrate(&first, 0).unwrap();
        store.publish(&first, &[], size, true).unwrap();
        // 其它文档的锚点总长超过 SQLite 的堆上限，查当前页不应为它们建立临时表。
        store.create(&other, 50000).unwrap();
        for batch in 0..320 {
            store.db().execute(
                "WITH RECURSIVE ids(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM ids WHERE n<127)
                 INSERT INTO heading_slugs(generation,byte,slug,level)
                 SELECT 2,?1+n,printf('%06d-',?1+n)||hex(zeroblob(420)),1 FROM ids",
                [batch * 128],
            ).unwrap();
        }
        let page = store.query(&first, Query::Outline { cursor: None }).unwrap();
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[1]["id"], "a-2");
        let link = store.query(&first, Query::Resolve { namespace: "slug".into(), key: "a-2".into() }).unwrap();
        assert_eq!(link.items[0]["status"], "found");
    }

    #[test]
    fn sql_cancellation_interrupts_inside_statement_and_releases_callback() {
        use std::sync::{Arc,atomic::{AtomicBool,Ordering}};
        let store=store();
        let cancelled=Arc::new(AtomicBool::new(false));
        let signal=cancelled.clone();
        let thread=std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            signal.store(true,Ordering::Release);
        });
        let started=std::time::Instant::now();
        {
            let _guard=store.cancellable(cancelled).unwrap();
            let result=store.db().query_row("WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<100000000) SELECT SUM(x) FROM n",[],|r|r.get::<_,u64>(0));
            assert!(matches!(result,Err(rusqlite::Error::SqliteFailure(error,_)) if error.code==rusqlite::ErrorCode::OperationInterrupted));
            assert_eq!(store.check_cancelled().unwrap_err().code, "structure-cancelled");
        }
        thread.join().unwrap();
        store.check_cancelled().unwrap();
        assert!(started.elapsed()<std::time::Duration::from_secs(2));
        assert_eq!(store.db().query_row("SELECT 1",[],|r|r.get::<_,u64>(0)).unwrap(),1);
    }
    #[test]
    #[ignore = "手动分解临时派生库构建耗时；NOMO_STRUCTURE_BENCH 指向固定 Markdown 样本"]
    fn profile_derived_store_build() {
        let source=std::fs::read(std::env::var("NOMO_STRUCTURE_BENCH").unwrap()).unwrap();
        for sync in ["NORMAL","OFF"] {
            let mut store=store();store.db().pragma_update(None,"synchronous",sync).unwrap();
            let identity=Identity::new("bench".into(),0,1);store.create(&identity,source.len() as u64).unwrap();
            let mut scanner=super::super::scanner::Scanner::new(0,0,1);
            let (mut parse,mut publish)=(std::time::Duration::ZERO,std::time::Duration::ZERO);
            let mut at=0;while at<source.len() {
                let mut end=(at+16384).min(source.len());while std::str::from_utf8(&source[at..end]).is_err(){end-=1;}
                let started=std::time::Instant::now();let batch=scanner.push(std::str::from_utf8(&source[at..end]).unwrap(),end==source.len()).unwrap();parse+=started.elapsed();
                let started=std::time::Instant::now();store.publish(&identity,&batch.blocks,batch.consumed_bytes,false).unwrap();publish+=started.elapsed();at=end;
            }
            // 正文落库后，实际会话还要写入标题定位表，需在同一页数上限内完成。
            let started = std::time::Instant::now();
            let mut from = 0;
            while let Some(next) = store.calibrate(&identity, from).unwrap() { from = next; }
            store.publish(&identity, &[], source.len() as u64, true).unwrap();
            let pages: u64 = store.db().query_row("PRAGMA page_count", [], |row| row.get(0)).unwrap();
            let finalize = started.elapsed();
            let started = std::time::Instant::now();
            let mut at = 0;
            let mut blocks = 0;
            while at < source.len() as u64 {
                let batch = store.query(&identity, Query::ViewportBlocks { from_byte: at, to_byte: source.len() as u64 }).unwrap();
                assert!(!batch.summaries.is_empty() && batch.summaries.len() <= PAGE_ITEMS);
                for summary in batch.summaries {
                    assert_eq!(summary.from_byte, at);
                    assert!(summary.to_byte > at);
                    at = summary.to_byte;
                    blocks += 1;
                }
            }
            assert_eq!(at, source.len() as u64);
            eprintln!("derived-store sync={sync} bytes={} parse_ms={} publish_ms={} finalize_ms={} pages={pages} viewport_ms={} blocks={blocks}",
                source.len(),parse.as_millis(),publish.as_millis(),finalize.as_millis(),started.elapsed().as_millis());
        }
    }
    #[test]
    fn partial_headings_are_renumbered_across_pages_and_colliding_suffixes() {
        let mut store = store();
        let original = Identity::new("partial".into(), 0, 1);
        let reused = Identity::new("partial".into(), 1, 2);
        let clean = Identity::new("clean".into(), 1, 3);
        let tail = "## A\n\n### !!!\n\n## A-2\n\n".repeat(180);
        let prefix = "# A\n\n## A-3\n\n";
        let text = format!("{prefix}{tail}");
        let end = text.len() as u64;
        store.create(&original, tail.len() as u64).unwrap();
        store.publish(&original, &parse_fragment(&tail, 0, true).unwrap(), tail.len() as u64, false).unwrap();
        store.create(&reused, end).unwrap();
        store.publish(&reused, &parse_fragment(prefix, 1, true).unwrap(), prefix.len() as u64, false).unwrap();
        store.reuse_range(&reused, &original, 0, tail.len() as u64, prefix.len() as i64, 4).unwrap();
        store.create(&clean, end).unwrap();
        store.publish(&clean, &parse_fragment(&text, 1, true).unwrap(), end, false).unwrap();
        let slugs = |identity: &Identity| {
            let mut at = 0;
            while let Some(next) = store.calibrate(identity, at).unwrap() { at = next; }
            store.db().prepare("SELECT byte,slug FROM heading_slugs WHERE generation=?1 ORDER BY byte").unwrap()
                .query_map([identity.index_generation], |row| Ok((row.get::<_, u64>(0)?, row.get::<_, String>(1)?)))
                .unwrap().collect::<Result<Vec<_>, _>>().unwrap()
        };
        let actual = slugs(&reused);
        assert_eq!(actual.len(), 542);
        assert_eq!(actual, slugs(&clean));
    }
    #[test]
    fn body_edits_reuse_shifted_duplicate_headings_without_empty_mappings() {
        let mut store = store();
        let tail = "## Markdown\n\n".repeat(256);
        let initial = "Nomo\n\n## Markdown\n\n";
        let text = format!("{initial}{tail}");
        let mut old = Identity::new("doc".into(), 0, 1);
        let blocks = parse_fragment(&text, 0, true).unwrap();
        let id = blocks.iter().find(|b| !b.headings.is_empty()).unwrap().id.clone();
        store.create(&old, text.len() as u64).unwrap();
        store.publish(&old, &blocks, text.len() as u64, true).unwrap();
        let mut at = 0;
        while let Some(next) = store.calibrate(&old, at).unwrap() { at = next; }

        // 首段插入、等长替换、删除。收敛块仍为原来的首个标题。
        let mut old_end = initial.len() as u64;
        for (revision, body) in [(1, "No12mo"), (2, "No34mo"), (3, "Nomo")] {
            let prefix = format!("{body}\n\n## Markdown\n\n");
            let end = prefix.len() as u64;
            let total = end + tail.len() as u64;
            let new = Identity::new("doc".into(), revision, revision + 1);
            let mut blocks = parse_fragment(&prefix, revision, true).unwrap();
            blocks.iter_mut().find(|b| !b.headings.is_empty()).unwrap().id = id.clone();
            store.create(&new, total).unwrap();
            store.publish(&new, &blocks, end, false).unwrap();
            store.reuse_range(&new, &old, old_end, old_end + tail.len() as u64,
                end as i64 - old_end as i64, 0).unwrap();
            let mut scan = SlugScan::new(old.clone(), 0, old_end, end);
            assert!(store.calibrate_incremental(&new, &mut scan).unwrap());
            assert_eq!(scan.recalculated, 0);
            assert_eq!(scan.outline, Some(OutlineComparison { from: old.index_generation, changed: false }));
            let mut changes = ChangeScan::new(scan.outline);
            while !store.record_changes_step(&new, Some(&old), &mut changes).unwrap() {}
            let diff = store.changes(new.index_generation, old.index_generation).unwrap();
            assert_eq!(diff["outlineChanged"], false);
            assert!(!diff["ranges"].as_array().unwrap().is_empty());
            store.publish(&new, &[], total, true).unwrap();
            store.remove(old.index_generation).unwrap();
            let facts: (u64, u64, String) = store.db().query_row(
                "SELECT COUNT(*),MAX(byte),slug FROM projected_slugs WHERE generation=?1",
                [new.index_generation], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).unwrap();
            assert_eq!(facts, (257, total - 13, "markdown-257".into()));
            assert_eq!(store.db().query_row("SELECT COUNT(*) FROM slug_reuse WHERE generation=?1",
                [new.index_generation], |row| row.get::<_,u64>(0)).unwrap(), 1);
            old = new;
            old_end = end;
        }
    }

    #[test]
    fn rename_duplicate_heading_reindexes_only_affected_suffix_and_reports_outline_change() {
        let unit = "## Markdown\n\n";
        let original = unit.repeat(1138);
        let old_len = original.len() as u64;
        for position in [0, 568, 1137] {
            let mut store = store();
            let old = Identity::new("doc".into(), 0, 1);
            let new = Identity::new("doc".into(), 1, 2);
            let blocks = parse_fragment(&original, 0, true).unwrap();
            let target = &blocks[position];
            store.create(&old, old_len).unwrap();
            store.publish(&old, &blocks, old_len, true).unwrap();
            let mut cursor = 0;
            while let Some(next) = store.calibrate(&old, cursor).unwrap() { cursor = next; }

            let mut edited = original.clone();
            edited.insert_str(position * unit.len() + "## Markdown".len(), "12");
            let mut parsed = parse_fragment(&edited, 1, true).unwrap();
            let changed = &mut parsed[position];
            changed.id = target.id.clone();
            let new_len = edited.len() as u64;
            store.create(&new, new_len).unwrap();
            store.reuse_range(&new, &old, 0, target.from_byte, 0, 0).unwrap();
            store.publish(&new, std::slice::from_ref(changed), changed.to_byte, false).unwrap();
            store.reuse_range(&new, &old, target.to_byte, old_len, 2, 0).unwrap();
            let mut scan = SlugScan::new(old.clone(), target.from_byte, target.to_byte, changed.to_byte);
            loop {
                let before = scan.recalculated;
                let done = store.calibrate_incremental(&new, &mut scan).unwrap();
                assert!(scan.recalculated - before <= 64);
                if done { break; }
            }
            assert_eq!(scan.recalculated, (1138 - position) as u64);
            assert_eq!(scan.outline, Some(OutlineComparison { from: 1, changed: true }));
            let mut changes = ChangeScan::new(scan.outline);
            while !store.record_changes_step(&new, Some(&old), &mut changes).unwrap() {}
            assert_eq!(store.changes(2, 1).unwrap()["outlineChanged"], true);
            store.publish(&new, &[], new_len, true).unwrap();
            store.remove(old.index_generation).unwrap();
            let mut statement = store.db().prepare(
                "SELECT byte,slug FROM projected_slugs WHERE generation=2 ORDER BY byte"
            ).unwrap();
            let mut rows = statement.query([]).unwrap();
            for i in 0..1138 {
                let row = rows.next().unwrap().unwrap();
                let ordinal = if i > position { i } else { i + 1 };
                let slug = if i == position { "markdown12".to_owned() }
                    else if ordinal == 1 { "markdown".to_owned() }
                    else { format!("markdown-{ordinal}") };
                assert_eq!(row.get::<_,usize>(0).unwrap(), i * unit.len() + if i > position { 2 } else { 0 });
                assert_eq!(row.get::<_,String>(1).unwrap(), slug);
            }
            assert!(rows.next().unwrap().is_none());
        }
    }

    #[test]
    fn incremental_slugs_converge_without_recalculating_unrelated_suffix() {
        let mut store=store();
        let tail=(0..1000).map(|i|format!("## unique {i}\n\n")).collect::<String>();
        let original=format!("# first\n\n{tail}");
        let old=Identity::new("doc".into(),0,1);
        store.create(&old,original.len() as u64).unwrap();
        store.publish(&old,&parse_fragment(&original,0,true).unwrap(),original.len() as u64,true).unwrap();
        let mut cursor=0; while let Some(next)=store.calibrate(&old,cursor).unwrap(){cursor=next;}
        let changed=format!("# renamed\n\n{tail}");
        let new=Identity::new("doc".into(),1,2);
        store.create(&new,changed.len() as u64).unwrap();
        store.publish(&new,&parse_fragment(&changed,1,true).unwrap(),changed.len() as u64,true).unwrap();
        let mut scan=SlugScan::new(old.clone(),0,9,11);
        while !store.calibrate_incremental(&new,&mut scan).unwrap() {}
        assert_eq!(scan.recalculated,1);
        let opened=store.query(&new,Query::OpenOutline{default_level:6}).unwrap();
        let view=opened.items[0]["viewId"].as_str().unwrap().to_owned();
        store.publish(&new,&[],changed.len() as u64,true).unwrap();
        let page=store.query(&new,Query::OutlineView{view_id:view,from_index:0,view_generation:None}).unwrap();
        let rows=page.items[0]["rows"].as_array().unwrap();
        assert_eq!(rows.len(),256);
        assert_eq!(rows[0]["hasChildren"],true);
        assert_eq!(rows[1]["hasChildren"],false);
        assert_eq!(rows[1]["parentByte"],0);
        store.remove(old.index_generation).unwrap();
        let target=store.query(&new,Query::Resolve{namespace:"slug".into(),key:"unique-999".into()}).unwrap();
        assert_eq!(target.items[0]["status"],"found");
        assert_eq!(target.items[0]["target"]["toByte"],changed.len() as u64);
        store.remove(new.index_generation).unwrap();
        assert_eq!(store.db().query_row("SELECT COUNT(*) FROM heading_slugs",[],|r|r.get::<_,u64>(0)).unwrap(),0);
    }
    #[test]
    fn retiring_a_revision_reclaims_in_batches_without_losing_shared_pages_or_views() {
        let mut store = store();
        let text = format!("# A\n\n{}", "body\n\n".repeat(1200));
        let first = Identity::new("doc".into(), 0, 1);
        let second = Identity::new("doc".into(), 1, 2);
        let len = text.len() as u64;
        let blocks = parse_fragment(&text, 0, true).unwrap();
        assert!(blocks.len() > 1024);
        store.create(&first, len).unwrap();
        store.publish(&first, &blocks, len, true).unwrap();
        store.calibrate(&first, 0).unwrap();
        store.toc_baseline("doc", Some("test")).unwrap();
        store.query(&first, Query::OpenOutline { default_level: 6 }).unwrap();
        store.create(&second, len).unwrap();
        store.reuse_range(&second, &first, 0, len, 0, 0).unwrap();
        store.publish(&second, &[], len, true).unwrap();
        assert!(store.retire(None, &[1]).unwrap());
        while store.reclaim_batch().unwrap() {}
        assert!(store.block_at(&second, len - 1).unwrap().is_some());
        assert_eq!(store.toc_baseline("doc", None).unwrap().as_deref(), Some("test"));
        let rows = |table: &str| store.db().query_row(
            &format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get::<_, usize>(0),
        ).unwrap();
        assert_eq!(rows("outline_views"), 1);
        assert!(store.retire(None, &[2]).unwrap());
        assert!(store.reclaim_batch().unwrap());
        assert!(rows("blocks") > 0);
        while store.reclaim_batch().unwrap() {}
        for table in ["blocks", "headings", "retired_sources"] {
            assert_eq!(rows(table), 0, "{table}");
        }
        assert!(store.retire(Some("doc"), &[]).unwrap());
        while store.reclaim_batch().unwrap() {}
        assert_eq!(rows("outline_views"), 0);
        assert!(store.toc_baseline("doc", None).unwrap().is_none());
    }

    #[test]
    fn retiring_most_of_a_source_keeps_only_union_of_shared_sections_and_folds() {
        let mut store = store();
        let old = Identity::new("doc".into(), 0, 1);
        let left = Identity::new("doc".into(), 1, 2);
        let right = Identity::new("doc".into(), 2, 3);
        let mut source = String::new();
        let mut starts = vec![];
        for i in 0..300 {
            starts.push(source.len() as u64);
            source += &format!("# Head {i}\n\n[ref][r{i}]\n\n[r{i}]: /{i}\n\n");
        }
        let end = source.len() as u64;
        starts.push(end);
        let blocks = Scanner::new(0, 0, 1).push(&source, true).unwrap().blocks;
        store.create(&old, end).unwrap();
        store.publish(&old, &blocks, end, true).unwrap();
        let mut at = 0;
        while let Some(next) = store.calibrate(&old, at).unwrap() { at = next; }
        let fold = blocks.iter().find(|b| b.from_byte == starts[298]).unwrap();
        let open = store.query(&old, Query::OpenOutline { default_level: 6 }).unwrap();
        let view_id = open.items[0]["viewId"].as_str().unwrap().to_owned();
        store.query(&old, Query::SetOutlineFold {
            view_id: view_id.clone(), heading_id: format!("{}:0", fold.id), collapsed: true,
        }).unwrap();
        for (id, lo, hi) in [(&left, 297, 299), (&right, 298, 300)] {
            let length = starts[hi] - starts[lo];
            store.create(id, length).unwrap();
            let delta = -(starts[lo] as i64);
            store.reuse_range(id, &old, starts[lo], starts[hi], delta, -(lo as i64 * 6)).unwrap();
            store.share_slugs(id.index_generation, 1, starts[lo], starts[hi], delta).unwrap();
            store.publish(id, &[], length, true).unwrap();
        }
        let rows = |table: &str| store.db().query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE generation=1"), [], |r| r.get::<_, usize>(0),
        ).unwrap();
        for table in ["headings", "definitions", "dependencies", "heading_slugs"] {
            assert_eq!(rows(table), 300, "{table}");
        }
        for (generation, lo) in [(1, 297), (2, 298)] {
            store.retire(None, &[generation]).unwrap();
            while store.reclaim_batch().unwrap() {}
            for table in ["headings", "definitions", "dependencies", "heading_slugs"] {
                assert_eq!(rows(table), 300 - lo, "{table}");
            }
            assert_eq!(rows("blocks"), blocks.iter().filter(|b| b.from_byte >= starts[lo]).count());
            let outline = store.query(&right, Query::Outline { cursor: None }).unwrap();
            assert_eq!(outline.items.len(), 2);
            assert_eq!(outline.items[0]["title"], "Head 298");
            assert_eq!(outline.items[1]["id"], "head-299");
            assert_eq!(store.block_at(&right, 0).unwrap().unwrap().id, fold.id);
            assert!(store.db().query_row("SELECT collapsed FROM outline_folds WHERE view_id=?1",
                [&view_id], |row| row.get::<_, bool>(0)).unwrap());
        }
        store.retire(Some("doc"), &[3]).unwrap();
        while store.reclaim_batch().unwrap() {}
        for table in ["blocks", "headings", "definitions", "dependencies", "heading_slugs"] {
            assert_eq!(rows(table), 0);
        }
        assert_eq!(store.db().query_row("SELECT COUNT(*) FROM outline_folds", [], |r| r.get::<_, u64>(0)).unwrap(), 0);
    }

    #[test]
    fn replacing_the_entire_selection_and_undo_skip_deleted_heading_names() {
        let mut store = store();
        let text = (0..300).map(|i| format!("# Section {}\n\n", i % 150)).collect::<String>();
        let mut old = Identity::new("doc".into(), 0, 1);
        let mut old_len = text.len() as u64;
        store.create(&old, old_len).unwrap();
        store.publish(&old, &parse_fragment(&text, 0, true).unwrap(), old_len, true).unwrap();
        let mut cursor = 0;
        while let Some(next) = store.calibrate(&old, cursor).unwrap() { cursor = next; }
        assert!(SlugScan::for_rescan(&old, 1, old_len, 2, old_len).is_some());
        assert!(SlugScan::for_rescan(&old, 0, old_len - 1, 1, old_len).is_some());
        for (revision, content, count) in [(1, "alpha", 0), (2, text.as_str(), 300)] {
            let id = Identity::new("doc".into(), revision, revision + 1);
            let len = content.len() as u64;
            store.create(&id, len).unwrap();
            store.publish(&id, &parse_fragment(content, revision, true).unwrap(), len, false).unwrap();
            assert!(SlugScan::for_rescan(&old, 0, old_len, len, old_len).is_none());
            let mut cursor = 0;
            while let Some(next) = store.calibrate(&id, cursor).unwrap() { cursor = next; }
            store.publish(&id, &[], len, true).unwrap();
            store.remove(old.index_generation).unwrap();
            let (rows, distinct): (u64, u64) = store.db().query_row(
                "SELECT COUNT(*), COUNT(DISTINCT slug) FROM projected_headings WHERE generation=?1",
                [id.index_generation], |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
            assert_eq!((rows, distinct), (count, count));
            old = id;
            old_len = len;
        }
    }

    #[test]
    fn incremental_slug_collisions_empty_ordinals_and_sections_match_rebuild() {
      for prefix in ["", "# prefix\n\n## a\n\n", "# a\n\n"] {
       for middle in ["# a\n\n", "body\n\n"] {
        for replacement in ["# b\n\n","", "# a\n\n# a\n\n", "## a-2\n\n", "# !!!\n\n", "# heading-4\n\n"] {
            let mut store=store();
            let tail="# a\n\n## a-2\n\n### !!!\n\n# heading-4\n\n## a\n\n# a-2-2\n\n";
            let original=format!("{prefix}{middle}{tail}");
            let changed=format!("{prefix}{replacement}{tail}");
            let old=Identity::new("doc".into(),0,1);
            let new=Identity::new("doc".into(),1,2);
            let rebuilt=Identity::new("rebuilt".into(),0,3);
            for (identity,text) in [(&old,&original),(&new,&changed),(&rebuilt,&changed)] {
                store.create(identity,text.len() as u64).unwrap();
                store.publish(identity,&parse_fragment(text,identity.revision,true).unwrap(),text.len() as u64,true).unwrap();
                if identity!=&new { let mut cursor=0;while let Some(next)=store.calibrate(identity,cursor).unwrap(){cursor=next;} }
            }
            let mut scan=SlugScan::new(old,prefix.len() as u64,(prefix.len()+middle.len()) as u64,(prefix.len()+replacement.len()) as u64);
            while !store.calibrate_incremental(&new,&mut scan).unwrap() {}
            let facts=|id:u64| {
                let mut statement=store.db().prepare("SELECT byte,slug,level,end_byte,parent_byte FROM heading_sections_current WHERE generation=?1 ORDER BY byte").unwrap();
                statement.query_map([id],|r|Ok((r.get::<_,u64>(0)?,r.get::<_,String>(1)?,r.get::<_,u8>(2)?,r.get::<_,u64>(3)?,r.get::<_,Option<u64>>(4)?))).unwrap().collect::<Result<Vec<_>,_>>().unwrap()
            };
            assert_eq!(facts(new.index_generation),facts(rebuilt.index_generation),"replacement={replacement:?}");
        }
       }
      }
    }
    #[test]
    fn pages_are_bounded_versioned_and_preserve_all_source_ranges() {
        let mut store = store();
        let identity = Identity::new("doc".into(), 4, 7);
        let text = "# repeated\n\n".repeat(600);
        store.create(&identity, text.len() as u64).unwrap();
        let blocks = parse_fragment(&text, 4, true).unwrap();
        store
            .publish(&identity, &blocks, text.len() as u64, true)
            .unwrap();
        let mut from = 0;
        while let Some(next) = store.calibrate(&identity, from).unwrap() {
            from = next;
        }
        let mut cursor = None;
        let mut count = 0;
        let mut byte = 0;
        loop {
            let page = store
                .query(
                    &identity,
                    Query::Blocks {
                        from_byte: 0,
                        to_byte: text.len() as u64,
                        cursor,
                    },
                )
                .unwrap();
            assert!(page.items.len() <= PAGE_ITEMS);
            assert!(serde_json::to_vec(&page).unwrap().len() <= PAGE_BYTES);
            for block in page.items {
                assert_eq!(block["fromByte"], byte);
                byte = block["toByte"].as_u64().unwrap();
                count += 1;
            }
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(count, 600);
        assert_eq!(byte, text.len() as u64);
        assert!(store
            .query(
                &identity,
                Query::Outline {
                    cursor: Some(Cursor {
                        generation: 8,
                        ordinal: 0,
                        offset: 0
                    })
                }
            )
            .is_err());
        let target = store
            .query(
                &identity,
                Query::Resolve {
                    namespace: "slug".into(),
                    key: "repeated-600".into(),
                },
            )
            .unwrap();
        assert_eq!(target.items[0]["status"], "found");
        let second = store
            .query(
                &identity,
                Query::Resolve {
                    namespace: "slug".into(),
                    key: "repeated-2".into(),
                },
            )
            .unwrap();
        assert_eq!(second.items[0]["target"]["fromByte"], blocks[1].from_byte);
        let stable = store
            .query(
                &identity,
                Query::Resolve {
                    namespace: "heading".into(),
                    key: format!("{}:0", blocks[1].id),
                },
            )
            .unwrap();
        assert_eq!(stable.items[0], second.items[0]);
        let range = store
            .query(
                &identity,
                Query::Headings {
                    from_byte: blocks[1].from_byte,
                    to_byte: blocks[2].from_byte,
                    cursor: None,
                },
            )
            .unwrap();
        assert_eq!(range.items.len(), 1);
        assert_eq!(range.items[0]["id"], "repeated-2");
        store.remove(7).unwrap();
        assert!(store.query(&identity, Query::Progress).is_err());
    }
    #[test]
    fn oversized_single_item_is_losslessly_continued() {
        let mut store = store();
        let identity = Identity::new("doc".into(), 1, 1);
        let source = "- # x\n".repeat(5000);
        let blocks = parse_fragment(&source, 1, true).unwrap();
        assert_eq!(blocks.len(), 1);
        assert!(serde_json::to_vec(&blocks[0]).unwrap().len() > PAGE_BYTES);
        store.create(&identity, source.len() as u64).unwrap();
        store
            .publish(&identity, &blocks, source.len() as u64, true)
            .unwrap();
        let mut cursor = None;
        let mut joined = String::new();
        loop {
            let response = store
                .query(
                    &identity,
                    Query::Blocks {
                        from_byte: 0,
                        to_byte: source.len() as u64,
                        cursor,
                    },
                )
                .unwrap();
            assert!(serde_json::to_vec(&response).unwrap().len() <= PAGE_BYTES);
            if let Some(fragment) = response.fragment {
                joined.push_str(&fragment);
            } else {
                break;
            }
            cursor = response.next;
            if cursor.as_ref().is_some_and(|cursor| cursor.offset == 0) {
                break;
            }
        }
        let decoded: Block = serde_json::from_str(&joined).unwrap();
        assert_eq!(decoded, blocks[0]);
    }
    #[test]
    fn capacity_failure_rolls_back_build_pages_and_keeps_published_generation() {
        let mut store = store();
        let published = Identity::new("doc".into(), 0, 1);
        store.create(&published, 5).unwrap();
        let original = parse_fragment("# A\n\n", 0, true).unwrap();
        store.publish(&published, &original, 5, true).unwrap();
        store.calibrate(&published, 0).unwrap();
        let building = Identity::new("doc".into(), 1, 2);
        let source = "- # title\n".repeat(3000);
        store.create(&building, source.len() as u64).unwrap();
        let pages: u64 = store
            .db()
            .pragma_query_value(None, "page_count", |row| row.get(0))
            .unwrap();
        store
            .db()
            .pragma_update(None, "max_page_count", pages + 1)
            .unwrap();
        let blocks = parse_fragment(&source, 1, true).unwrap();
        assert!(store
            .publish(&building, &blocks, source.len() as u64, true)
            .is_err());
        let old = store
            .query(&published, Query::Outline { cursor: None })
            .unwrap();
        assert_eq!(old.state, "ready");
        assert_eq!(old.items[0]["title"], "A");
        let failed = store
            .query(
                &building,
                Query::Blocks {
                    from_byte: 0,
                    to_byte: source.len() as u64,
                    cursor: None,
                },
            )
            .unwrap();
        assert!(failed.items.is_empty());
        assert_eq!(failed.indexed_bytes, 0);
    }
    #[test]
    fn unresolved_targets_are_not_missing_and_duplicate_definitions_use_document_order() {
        let mut store = store();
        let identity = Identity::new("doc".into(), 1, 1);
        let source = "[id]: /first\n\n# A\n\n[id]: /second\n\n# B\n";
        store.create(&identity, source.len() as u64).unwrap();
        assert_eq!(
            store
                .query(
                    &identity,
                    Query::Resolve {
                        namespace: "link".into(),
                        key: "ID".into()
                    }
                )
                .unwrap()
                .items[0]["status"],
            "incomplete"
        );
        let mut scanner = Scanner::new(1, 0, 1);
        let batch = scanner.push(source, true).unwrap();
        store
            .publish(&identity, &batch.blocks, batch.consumed_bytes, true)
            .unwrap();
        let refs = store
            .query(
                &identity,
                Query::References {
                    keys: vec!["id".into()],
                },
            )
            .unwrap();
        assert_eq!(refs.items[0]["definition"]["href"], "/first");
        assert_eq!(
            store
                .query(
                    &identity,
                    Query::Resolve {
                        namespace: "footnote".into(),
                        key: "absent".into()
                    }
                )
                .unwrap()
                .items[0]["status"],
            "missing"
        );
    }
}
