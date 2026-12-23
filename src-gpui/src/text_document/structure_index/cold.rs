//! 仅在空间紧张时，把相邻的简单段落折叠成可按字节定位的小页。
//! 每项只记稳定 ID、字节数和换行数，其余摘要沿用同一页的公共字段。
//! 不缓存正文。需要完整块时，从调用者持有的同一修订快照补回内容摘要。
use super::*;
use super::super::parser::{self, BlockSummary};
use crate::text_document::chunk_reader::DocumentSnapshot;
use rusqlite::Row;

const ITEM: usize = 8 + 2 + 2;
// 4 KiB 的 WITHOUT ROWID 整页中，128 项会让每组多耗一个溢出页。
const MAX_ITEMS: usize = 64;
const PAGE_LEN: u64 = 16 * 1024;

struct Part {
    id: u64,
    start: u64,
    end: u64,
    line: u64,
    last: u64,
}

fn parts(row: &Row<'_>, mut start: u64, end: u64, mut line: u64) -> TextDocumentResult<Vec<Part>> {
    let value = row.get_ref("packed").map_err(sql)?;
    if value == rusqlite::types::ValueRef::Null { return Ok(Vec::new()); }
    let bytes = value.as_blob().map_err(sql)?;
    if bytes.is_empty() || bytes.len() % ITEM != 0 || bytes.len() > ITEM * MAX_ITEMS
        || end.saturating_sub(start) > PAGE_LEN
    {
        return Err(sql("索引段落页长度无效"));
    }
    let mut out = Vec::with_capacity(bytes.len() / ITEM);
    for part in bytes.chunks_exact(ITEM) {
        let id = u64::from_le_bytes(part[..8].try_into().unwrap());
        let len = u16::from_le_bytes(part[8..10].try_into().unwrap()) as u64;
        let lines = u16::from_le_bytes(part[10..12].try_into().unwrap()) as u64;
        if len == 0 || start + len > end { return Err(sql("索引段落边界无效")); }
        out.push(Part { id, start, end: start + len, line, last: line + lines });
        start += len;
        line += lines;
    }
    if start != end { return Err(sql("索引段落页不连续")); }
    Ok(out)
}

fn expand<T: Clone>(
    base: T, parts: Vec<Part>, mut fill: impl FnMut(&mut T, Part) -> TextDocumentResult<()>,
) -> TextDocumentResult<impl Iterator<Item = T>> {
    // 普通块不分配额外容器。
    let mut single = Some(base);
    let mut page = Vec::with_capacity(parts.len());
    if !parts.is_empty() {
        let base = single.take().unwrap();
        for part in parts {
            let mut item = base.clone();
            fill(&mut item, part)?;
            page.push(item);
        }
    }
    Ok(single.into_iter().chain(page))
}

pub(super) fn summaries(row: &Row<'_>) -> TextDocumentResult<impl Iterator<Item = BlockSummary>> {
    let base = block_row::summary(row)?;
    let chunks = parts(row, base.from_byte, base.to_byte, base.from_line)?;
    expand(base, chunks, |s, p| {
        s.id = format!("native-block-{}", p.id);
        s.from_byte = p.start;
        s.to_byte = p.end;
        s.from_line = p.line;
        s.to_line = p.last;
        Ok(())
    })
}

pub(super) fn geometry(
    row: &Row<'_>, from: u64, to: u64,
) -> TextDocumentResult<impl Iterator<Item = (u64, u64)>> {
    expand((from, to), parts(row, from, to, 0)?, |span, part| {
        *span = (part.start, part.end);
        Ok(())
    })
}

pub(super) fn blocks(
    db: &Connection, row: &Row<'_>, revision: u64, bytes: i64, lines: i64, snapshot: Option<&DocumentSnapshot>,
) -> TextDocumentResult<impl Iterator<Item = Block>> {
    let base = project(block_row::block(db, row, revision)?, revision, bytes, lines);
    let start = base.from_byte;
    let chunks = parts(row, start, base.to_byte, base.from_line)?;
    let source = if chunks.is_empty() { Vec::new() } else {
        snapshot.filter(|s| s.revision == revision).ok_or_else(|| sql("段落页缺少对应修订的正文"))?
            .read_range(start, (base.to_byte - start) as usize)?
    };
    expand(base, chunks, move |block, part| {
        let text = source.get((part.start - start) as usize..(part.end - start) as usize)
            .ok_or_else(|| sql("段落页正文范围无效"))?;
        block.id = format!("native-block-{}", part.id);
        block.from_byte = part.start;
        block.to_byte = part.end;
        block.from_line = part.line;
        block.to_line = part.last;
        block.source_hash = Some(parser::source_hash(std::str::from_utf8(text).map_err(sql)?));
        Ok(())
    })
}

pub(in super::super) enum Space {
    Ready,
    // 分批整理，批次之间仍让前台查询、编辑与关闭取得锁。
    Sweep,
    // 一整轮也未腾出余量，等待其它修订或文档归还页，不自旋。
    Wait,
}

#[derive(Default)]
pub(super) struct Pressure {
    sweeping: std::cell::Cell<bool>,
    skip: std::cell::Cell<u8>,
    cursor: std::cell::Cell<(u64, u64)>,
    keep: std::cell::Cell<Option<(u64, u64)>>,
}

#[derive(PartialEq, Eq)]
struct Shape {
    generation: u64,
    fixed: u32,
    soft: u32,
    layout: u64,
    version: u64,
}

fn pack(db: &Connection, shape: &Shape, run: &[Part]) -> TextDocumentResult<()> {
    if run.len() < 4 { return Ok(()); }
    let first = &run[0];
    let last = run.last().unwrap();
    let generation = shape.generation;
    // 现有映射中间的边界不能被合并。以后新出现的边界由 split_page 精确切开。
    if db.prepare_cached("SELECT 1 FROM reuse WHERE source_generation=?1 AND
        ((source_from>?2 AND source_from<?3) OR (source_to>?2 AND source_to<?3)) LIMIT 1")
        .map_err(sql)?.exists(params![generation, first.start, last.end]).map_err(sql)?
    {
        return Ok(());
    }
    let mut data = Vec::with_capacity(run.len() * ITEM);
    for part in run {
        data.extend_from_slice(&part.id.to_le_bytes());
        data.extend_from_slice(&((part.end - part.start) as u16).to_le_bytes());
        data.extend_from_slice(&((part.last - part.line) as u16).to_le_bytes());
    }
    let count = db.prepare_cached(
        "DELETE FROM blocks WHERE generation=?1 AND start>?2 AND start<?3"
    ).map_err(sql)?.execute(params![generation, first.start, last.end]).map_err(sql)?;
    if count + 1 != run.len() { return Err(sql("索引段落页范围已变化")); }
    db.prepare_cached(
        "UPDATE blocks SET end=?3,last_line=?4,source_hash=NULL,packed=?5 WHERE generation=?1 AND start=?2"
    ).map_err(sql)?.execute(params![generation, first.start, last.end, last.last, data]).map_err(sql)?;
    Ok(())
}

impl Store {
    /// 物理页的拆分不改变稳定标识、正文坐标或任一版本的逻辑块边界。
    pub(super) fn split_page(&self, generation: u64, at: u64, upper: bool) -> TextDocumentResult<()> {
        let Some((src, start, _, shift, _)) = self.source_span(generation, at)? else { return Ok(()); };
        let position = at.saturating_add_signed(-shift);
        if position == start { return Ok(()); }
        let db = self.db();
        let page = {
            let mut query = db.prepare_cached(
                "SELECT end, first_line, packed FROM blocks WHERE generation=?1 AND start=?2 AND packed IS NOT NULL"
            ).map_err(sql)?;
            let mut rows = query.query(params![src, start]).map_err(sql)?;
            let Some(row) = rows.next().map_err(sql)? else { return Ok(()); };
            parts(row, start, row.get(0).map_err(sql)?, row.get(1).map_err(sql)?)?
        };
        let left = if upper { page.partition_point(|p| p.end <= position) }
            else { page.partition_point(|p| p.start < position) };
        if left == 0 || left == page.len() { return Ok(()); }
        let right = &page[left];
        let offset = left * ITEM;
        db.prepare_cached(
            "INSERT INTO blocks(generation,start,end,id,first_line,last_line,fixed,soft,kind,mode,semantic,
              layout,content_version,metrics,has_toc,objects,packed)
             SELECT generation,?3,end,?4,?5,last_line,fixed,soft,kind,mode,semantic,
              layout,content_version,metrics,has_toc,objects,substr(packed,?6+1)
             FROM blocks WHERE generation=?1 AND start=?2"
        ).map_err(sql)?.execute(params![src, start, right.start, right.id, right.line, offset]).map_err(sql)?;
        db.prepare_cached(
            "UPDATE blocks SET end=?3,last_line=?4,packed=substr(packed,1,?5) WHERE generation=?1 AND start=?2"
        ).map_err(sql)?.execute(params![src, start, right.start, right.line, offset]).map_err(sql)?;
        Ok(())
    }

    pub(super) fn keep_window(&self, generation: u64, start: u64) {
        self.pressure.keep.set(Some((generation, start)));
    }

    /// 使用 SQLite 实际占用页数，已回收的空闲页可直接重用。每次最多处理 256 块，
    /// 不在输入/撤销线程上执行整理，不扫描正文，不动标题、引用、折叠和历史。
    pub(in super::super) fn trim_cold_pages(&self) -> TextDocumentResult<Space> {
        let skip = self.pressure.skip.get();
        if skip != 0 {
            self.pressure.skip.set(skip - 1);
            return Ok(Space::Ready);
        }
        let db = self.db();
        let usage = || -> TextDocumentResult<(u64, u64)> {
            db.prepare_cached(
                "SELECT page_count-freelist_count,max_page_count FROM pragma_page_count,pragma_freelist_count,pragma_max_page_count"
            ).map_err(sql)?.query_row([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(sql)
        };
        let (used, limit) = usage()?;
        let free = limit.saturating_sub(used);
        if used * 3 < limit * 2 {
            self.pressure.skip.set((free / 256).min(15) as u8);
            self.pressure.sweeping.set(false);
            return Ok(Space::Ready);
        }
        // 留给打开首屏、光标附近的小改动和回收登记的余量。普通预算最多预留 2 MiB。
        let reserve = (limit / 10).clamp(12, 512);
        let tight = free < reserve;
        if tight && !self.pressure.sweeping.replace(true) {
            self.pressure.cursor.set((0, 0));
        }
        if !tight { self.pressure.sweeping.set(false); }
        let (generation, from) = self.pressure.cursor.get();
        let keep = self.pressure.keep.get();
        let tx = db.unchecked_transaction().map_err(sql)?;
        let mut page = db.prepare_cached(
            "SELECT generation,start,end,first_line,last_line,fixed,soft,layout,content_version,
             CASE WHEN kind=?3 AND mode=?4 AND typeof(id)='integer' AND packed IS NULL
                   AND source_hash IS NOT NULL AND details IS NULL AND enhancements IS NULL
                   AND projection IS NULL AND semantic AND metrics AND NOT has_toc AND objects=0 THEN id END
             FROM blocks WHERE (generation,start)>=(?1,?2) ORDER BY generation,start LIMIT 256"
        ).map_err(sql)?;
        let mut rows = page.query(params![generation, from, block_row::paragraph(), block_row::semantic()]).map_err(sql)?;
        let mut count = 0;
        let mut cursor = (generation, from);
        let mut candidates = Vec::with_capacity(256);
        while let Some(row) = rows.next().map_err(sql)? {
            count += 1;
            let generation: u64 = row.get(0).map_err(sql)?;
            let start: u64 = row.get(1).map_err(sql)?;
            cursor = (generation, start + 1);
            let Some(id) = row.get::<_, Option<u64>>(9).map_err(sql)? else { continue; };
            let part = Part { id, start, end: row.get(2).map_err(sql)?,
                line: row.get(3).map_err(sql)?, last: row.get(4).map_err(sql)? };
            if start < PAGE_LEN || keep.is_some_and(|(src, at)| src == generation && start.abs_diff(at) < 2 * PAGE_LEN)
                || part.end <= start || part.end - start > PAGE_LEN || part.last < part.line
                || part.last - part.line > u16::MAX as u64 { continue; }
            let current = Shape { generation, fixed: row.get(5).map_err(sql)?, soft: row.get(6).map_err(sql)?,
                layout: row.get(7).map_err(sql)?, version: row.get(8).map_err(sql)? };
            candidates.push((current, part));
        }
        // 读取游标结束后再修改物理行，避免在同一张表上边遍历边删除。
        drop(rows);
        let mut run: Vec<Part> = Vec::with_capacity(MAX_ITEMS);
        let mut shape: Option<Shape> = None;
        for (current, part) in candidates {
            if let Some(prior) = &shape && (*prior != current || run.len() == MAX_ITEMS
                || part.end - run[0].start > PAGE_LEN
                || run.last().is_some_and(|p| p.end != part.start || p.last != part.line))
            {
                pack(db, prior, &run)?;
                run.clear();
            }
            run.push(part);
            shape = Some(current);
        }
        if let Some(prior) = &shape { pack(db, prior, &run)?; }
        tx.commit().map_err(sql)?;
        self.pressure.cursor.set(if count < 256 { (0, 0) } else { cursor });
        if !tight { return Ok(Space::Ready); }
        if count == 256 { return Ok(Space::Sweep); }
        self.pressure.sweeping.set(false);
        Ok(if limit.saturating_sub(usage()?.0) < reserve { Space::Wait } else { Space::Ready })
    }
}

#[cfg(any(feature = "automation", test))]
impl Store {
    pub(in super::super) fn test_budget(&self, generation: u64, pages: Option<u64>) -> TextDocumentResult<Value> {
        let db = self.db();
        if let Some(pages) = pages {
            let limit: u64 = db.pragma_query_value(None, "max_page_count", |r| r.get(0)).map_err(sql)?;
            if pages == 0 || pages > limit { return Err(sql("测试只能调低当前索引容量")); }
            db.pragma_update(None, "max_page_count", pages).map_err(sql)?;
            self.pressure.skip.set(0);
        }
        let (used, total, limit): (u64, u64, u64) = db.query_row(
            "SELECT page_count-freelist_count,page_count,max_page_count FROM pragma_page_count,pragma_freelist_count,pragma_max_page_count",
            [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).map_err(sql)?;
        let (packed, sample): (u64, Option<u64>) = db.query_row(
            "SELECT COALESCE(SUM(length(packed)/?2),0),MIN(CASE WHEN length(packed)>=?2*4 THEN start END)
             FROM projected_blocks WHERE generation=?1 AND packed IS NOT NULL",
            params![generation, ITEM], |row| Ok((row.get(0)?, row.get(1)?)),
        ).map_err(sql)?;
        Ok(json!({"pages":total, "usedPages":used, "maxPages":limit, "packedBlocks":packed, "sampleByte":sample}))
    }
}
