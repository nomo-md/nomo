use super::*;
use std::time::{Duration, Instant};

// 复用一次事务，避免 Windows 为每一小组行反复创建回滚日志；遇到大行或慢磁盘时提早让锁。
fn reclaim_rows(
    db: &Connection,
    table: &str,
    key: &str,
    value: &dyn rusqlite::ToSql,
    started: Instant,
    gap: Option<(u64, u64)>,
) -> TextDocumentResult<bool> {
    let index = if table == "blocks" { "start" } else { "rowid" };
    let position = if table == "blocks" { "start" } else { "byte" };
    let bounds = gap.map(|_| format!(" AND {position}>=?2 AND {position}<?3")).unwrap_or_default();
    let mut delete = db.prepare_cached(&format!(
        "DELETE FROM {table} WHERE {key}=?1 AND {index} IN (
            SELECT {index} FROM {table} WHERE {key}=?1{bounds} LIMIT 128)"
    )).map_err(sql)?;
    let mut total = 0;
    loop {
        let rows = match gap {
            Some((lo, hi)) => delete.execute(params![value, lo, hi]),
            None => delete.execute([value]),
        }.map_err(sql)?;
        total += rows;
        if rows < 128 || total >= 1024 || started.elapsed() >= Duration::from_millis(4) {
            return Ok(total != 0);
        }
    }
}

/// 块与标题锚点分别共享。向前跳过仍被任一版本引用的区间，只清理其间的空隙。
/// 映射只会在块边界切开，相关标题、引用和脚注的起点也一定落在同一块内。
fn reclaim_ranges(
    db: &Connection, generation: u64, slugs: bool, mut cursor: u64, started: Instant,
) -> TextDocumentResult<Option<u64>> {
    let (mapping, tables): (_, &[&str]) = if slugs {
        ("slug_reuse", &["heading_slugs"])
    } else {
        ("reuse", &["blocks", "headings", "definitions", "dependencies"])
    };
    let mut lookup = db.prepare_cached(&format!(
        "SELECT source_from,source_to FROM {mapping}
         WHERE source_generation=?1 AND source_to>?2 ORDER BY source_from LIMIT 1"
    )).map_err(sql)?;
    loop {
        let next: Option<(u64, u64)> = lookup.query_row(params![generation, cursor],
            |row| Ok((row.get(0)?, row.get(1)?))).optional().map_err(sql)?;
        let until = next.map_or(i64::MAX as u64, |(lo, _)| lo);
        if until > cursor {
            for table in tables {
                if reclaim_rows(db, table, "generation", &generation, started, Some((cursor, until)))? {
                    return Ok(Some(cursor));
                }
            }
        }
        let Some((_, end)) = next else { return Ok(None); };
        cursor = end;
        if started.elapsed() >= Duration::from_millis(4) { return Ok(Some(cursor)); }
    }
}

impl Store {
    /// 发布新修订或取消构建时只摘除旧代数及映射。关闭/移交文档时才撤销大纲和 TOC。
    /// 同步删除整篇旧块会在 SQLite 的内存上限内失败，留下不可用的页并阻塞后续撤销。
    pub fn retire(&self, closing: Option<&str>, generations: &[u64]) -> TextDocumentResult<bool> {
        if self.connection.is_none() {
            return Ok(false);
        }
        let tx = self.db().unchecked_transaction().map_err(sql)?;
        let mut views = 0;
        if let Some(document) = closing {
            views = tx.execute(
                "INSERT OR IGNORE INTO retired_views SELECT view_id FROM outline_views WHERE document=?1",
                [document],
            ).map_err(sql)?;
            tx.execute("DELETE FROM outline_views WHERE document=?1", [document]).map_err(sql)?;
            tx.execute("DELETE FROM toc_baselines WHERE document=?1", [document]).map_err(sql)?;
        }
        for &generation in generations {
            // 新引用退出后，之前跳过的区间也可能已空闲，必须重置两条回收游标。
            tx.execute("INSERT OR REPLACE INTO retired_sources(generation) VALUES(?1)", [generation]).map_err(sql)?;
            for table in ["reuse", "slug_reuse"] {
                tx.execute(
                    &format!("INSERT OR REPLACE INTO retired_sources(generation) SELECT source_generation FROM {table} WHERE generation=?1"),
                    [generation],
                ).map_err(sql)?;
                tx.execute(&format!("DELETE FROM {table} WHERE generation=?1"), [generation]).map_err(sql)?;
            }
            tx.execute("DELETE FROM structure_changes WHERE generation=?1", [generation]).map_err(sql)?;
            tx.execute("DELETE FROM generations WHERE generation=?1", [generation]).map_err(sql)?;
        }
        tx.commit().map_err(sql)?;
        Ok(views != 0 || !generations.is_empty())
    }

    /// 每次至多删除一批行，让其它文档的查询在两批之间即可取得数据库锁。
    /// 页仍被其它代数复用时保留，最终引用退出时会再次登记同一来源。
    pub fn reclaim_batch(&self) -> TextDocumentResult<bool> {
        let started = Instant::now();
        let db = self.db();
        let tx = db.unchecked_transaction().map_err(sql)?;
        if let Some(view) = tx.query_row("SELECT view_id FROM retired_views LIMIT 1", [], |r| r.get::<_, String>(0)).optional().map_err(sql)? {
            for table in ["outline_rows", "outline_folds"] {
                if reclaim_rows(&tx, table, "view_id", &view, started, None)? {
                    tx.commit().map_err(sql)?;
                    return Ok(true);
                }
            }
            tx.execute("DELETE FROM retired_views WHERE view_id=?1", [view]).map_err(sql)?;
        } else if let Some((generation, mut blocks, mut slugs)) = tx.query_row(
            "SELECT generation,blocks_from,slugs_from FROM retired_sources LIMIT 1", [],
            |row| Ok((row.get::<_, u64>(0)?, row.get::<_, Option<u64>>(1)?, row.get::<_, Option<u64>>(2)?))
        ).optional().map_err(sql)? {
            let live: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM generations WHERE generation=?1)",
                [generation], |row| row.get(0)).map_err(sql)?;
            if !live {
                for table in ["suffixes", "slug_dirty"] {
                    if reclaim_rows(&tx, table, "generation", &generation, started, None)? {
                        tx.commit().map_err(sql)?;
                        return Ok(true);
                    }
                }
                if let Some(cursor) = blocks {
                    blocks = reclaim_ranges(&tx, generation, false, cursor, started)?;
                }
                if blocks.is_none() && let Some(cursor) = slugs {
                    slugs = reclaim_ranges(&tx, generation, true, cursor, started)?;
                }
                if blocks.is_some() || slugs.is_some() {
                    tx.execute("UPDATE retired_sources SET blocks_from=?2,slugs_from=?3 WHERE generation=?1",
                        params![generation, blocks, slugs]).map_err(sql)?;
                    tx.commit().map_err(sql)?;
                    return Ok(true);
                }
            }
            tx.execute("DELETE FROM retired_sources WHERE generation=?1", [generation]).map_err(sql)?;
        } else {
            tx.commit().map_err(sql)?;
            db.execute_batch("PRAGMA incremental_vacuum(256)").map_err(sql)?;
            return Ok(false);
        }
        tx.commit().map_err(sql)?;
        Ok(true)
    }
}
