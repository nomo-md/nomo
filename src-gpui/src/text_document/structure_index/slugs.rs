use super::*;

/// 共享已发布 slug 的不可变区间，仅重算编辑范围和受碰撞影响的名称。
/// dirty 名称存入分页库；不在每个文档常驻全量名称集合。
pub struct SlugScan {
    previous: Identity,
    start: u64,
    old_end: u64,
    new_end: u64,
    cursor: u64,
    phase: u8,
    pub recalculated: u64,
    pub outline: Option<OutlineComparison>,
}
impl SlugScan {
    /// 没有沿用前缀或后缀时，publish 已按全文顺序分配了标题名。
    /// 此时走普通分页校准，避免整篇替换或撤销时把已删除的标题全部写入 slug_dirty。
    pub fn for_rescan(
        previous: &Identity,
        start: u64,
        old_end: u64,
        new_end: u64,
        old_total: u64,
    ) -> Option<Self> {
        (start > 0 || old_end < old_total)
            .then(|| Self::new(previous.clone(), start, old_end, new_end))
    }

    pub fn new(previous: Identity, start: u64, old_end: u64, new_end: u64) -> Self {
        Self { previous, start, old_end, new_end, cursor:start, phase:0, recalculated:0, outline:None }
    }
}
impl Store {
    fn share_slugs(&self, generation:u64, old:u64, from:u64, to:u64, delta:i64) -> TextDocumentResult<()> {
        if from>=to { return Ok(()); }
        // 相邻的重算标题之间往往只有正文。空映射会让后续每次链接查询遍历大量无效区间。
        self.db().prepare_cached(
            "INSERT OR IGNORE INTO slug_reuse
             SELECT ?1,m.source_generation,MAX(m.source_from,?3-m.byte_delta),
                    MIN(m.source_to,?4-m.byte_delta),m.byte_delta+?5
             FROM slug_mappings m WHERE m.generation=?2
               AND m.source_from+m.byte_delta<?4 AND m.source_to+m.byte_delta>?3
               AND EXISTS(SELECT 1 FROM heading_slugs s WHERE s.generation=m.source_generation
                   AND s.byte>=MAX(m.source_from,?3-m.byte_delta)
                   AND s.byte<MIN(m.source_to,?4-m.byte_delta))"
        ).map_err(sql)?.execute(params![generation,old,from,to,delta]).map_err(sql)?;
        Ok(())
    }
    /// 收敛块也在重扫区内。若其中的标题只是随正文整体平移，同名后缀的编号和大纲身份均不变。
    /// 只比较一批，超出上限或位移不一致时仍走逐批校准。查询用原始字节索引限定范围。
    fn headings_only_shifted(&self, generation: u64, scan: &mut SlugScan, delta: i64) -> TextDocumentResult<bool> {
        let mut statement = self.db().prepare(
            "SELECT h.byte+m.byte_delta,h.block_id,h.heading_index,h.level,h.title,h.base
             FROM mappings m JOIN headings h ON h.generation=m.source_generation
             WHERE m.generation=?1 AND h.byte>=MAX(m.source_from,?2-m.byte_delta)
               AND h.byte<MIN(m.source_to,?3-m.byte_delta)
             ORDER BY 1 LIMIT 65"
        ).map_err(sql)?;
        let mut page = |id: u64, end: u64| {
            statement.query_map(params![id,scan.start,end], |r| Ok((
                r.get::<_,i64>(0)?, r.get::<_,String>(1)?, r.get::<_,u64>(2)?,
                r.get::<_,u8>(3)?, r.get::<_,String>(4)?, r.get::<_,String>(5)?,
            )))?.collect::<rusqlite::Result<Vec<_>>>()
        };
        let mut old = page(scan.previous.index_generation, scan.old_end).map_err(sql)?;
        if old.len() > 64 { return Ok(false); }
        let new = page(generation, scan.new_end).map_err(sql)?;
        // 只要标题个数、身份、级别或内容不同，就足以确定大纲发生变化。
        // 仅位置变化但不能整体平移时不能下结论，保留原来的分页检查。
        if old.len() != new.len() || old.iter().zip(&new).any(|(a, b)| {
            a.1 != b.1 || a.2 != b.2 || a.3 != b.3 || a.4 != b.4 || a.5 != b.5
        }) {
            scan.outline = Some(OutlineComparison { from: scan.previous.index_generation, changed: true });
            return Ok(false);
        }
        for row in &mut old { row.0 += delta; }
        Ok(old == new)
    }

    fn dirty_slug(&self, generation:u64, previous:u64, base:&str) -> TextDocumentResult<()> {
        self.db().prepare_cached("INSERT OR IGNORE INTO slug_dirty VALUES(?1,?2)").map_err(sql)?.execute(params![generation,base]).map_err(sql)?;
        // 新增 a-2 也可能占用后续重复 a 原来的输出，反向传播到该输出的 base。
        self.db().prepare_cached(
            "INSERT OR IGNORE INTO slug_dirty
             SELECT ?1,h.base FROM slug_mappings sm
             JOIN heading_slugs s ON s.generation=sm.source_generation AND s.slug=?3
               AND s.byte>=sm.source_from AND s.byte<sm.source_to
             JOIN mappings m ON m.generation=sm.generation
             JOIN headings h ON h.generation=m.source_generation
               AND h.byte=s.byte+sm.byte_delta-m.byte_delta
               AND h.byte>=m.source_from AND h.byte<m.source_to
             WHERE sm.generation=?2"
        ).map_err(sql)?.execute(params![generation,previous,base]).map_err(sql)?;
        // 空标题按全文序号生成 heading-N；显式同名前缀变化也会改变它的碰撞结果。
        if base.starts_with("heading-") {
            self.db().execute("INSERT OR IGNORE INTO slug_dirty VALUES(?1,'')",[generation]).map_err(sql)?;
        }
        Ok(())
    }
    fn allocate_incremental_slug(&self, generation:u64, byte:u64, base:&str, level:u8) -> TextDocumentResult<String> {
        let db=self.db();
        let base=if base.is_empty() {
            let ordinal:u64=db.query_row("SELECT COUNT(*) FROM raw_headings WHERE generation=?1 AND byte<=?2",params![generation,byte],|r|r.get(0)).map_err(sql)?;
            format!("heading-{ordinal}")
        } else {base.to_owned()};
        let mut suffix:u64=db.prepare_cached("SELECT next FROM suffixes WHERE generation=?1 AND base=?2").map_err(sql)?.query_row(params![generation,base],|r|r.get(0)).optional().map_err(sql)?.unwrap_or(2);
        let mut slug=base.clone();
        let mut occupied = db.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM projected_slugs WHERE generation=?1 AND slug=?2)"
        ).map_err(sql)?;
        while occupied.query_row(params![generation,slug],|r|r.get::<_,bool>(0)).map_err(sql)? {
            self.check_cancelled()?;
            slug=format!("{base}-{suffix}"); suffix+=1;
        }
        db.prepare_cached("INSERT OR REPLACE INTO suffixes VALUES(?1,?2,?3)").map_err(sql)?.execute(params![generation,base,suffix]).map_err(sql)?;
        db.prepare_cached("INSERT INTO heading_slugs(generation,byte,slug,level) VALUES(?1,?2,?3,?4)").map_err(sql)?.execute(params![generation,byte,slug,level]).map_err(sql)?;
        Ok(slug)
    }
    pub fn calibrate_incremental(&self, identity:&Identity, scan:&mut SlugScan) -> TextDocumentResult<bool> {
        self.check_cancelled()?;
        let db=self.db();
        let generation=identity.index_generation;
        let old=scan.previous.index_generation;
        // 单批事务只包含最多 64 个标题；取消时整批回滚，旧发布代保持可读。
        let tx=db.unchecked_transaction().map_err(sql)?;
        if scan.phase == 0 && scan.cursor == scan.start {
            let delta = scan.new_end as i64 - scan.old_end as i64;
            if self.headings_only_shifted(generation, scan, delta)? {
                let total: u64 = db.query_row("SELECT total FROM generations WHERE generation=?1",
                    [old], |r| r.get(0)).map_err(sql)?;
                if delta == 0 {
                    self.share_slugs(generation, old, 0, total + 1, 0)?;
                } else {
                    self.share_slugs(generation, old, 0, scan.start, 0)?;
                    self.share_slugs(generation, old, scan.start, total + 1, delta)?;
                }
                tx.commit().map_err(sql)?;
                scan.outline = Some(OutlineComparison { from: old, changed: false });
                return Ok(true);
            }
        }
        match scan.phase {
            0 | 1 => {
                let (source,end)=if scan.phase==0 {(old,scan.old_end)} else {(generation,scan.new_end)};
                let mut statement=db.prepare("SELECT h.byte,h.base,h.slug FROM raw_headings h WHERE h.generation=?1 AND h.byte>=?2 AND h.byte<?3 ORDER BY h.byte LIMIT 64").map_err(sql)?;
                let rows=statement.query_map(params![source,scan.cursor,end],|r|Ok((r.get::<_,u64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).map_err(sql)?.collect::<Result<Vec<_>,_>>().map_err(sql)?;
                for (byte,base,_) in &rows {
                    self.dirty_slug(generation,old,base)?;
                    if scan.phase==0 {
                        let slug:String=db.query_row("SELECT slug FROM projected_slugs WHERE generation=?1 AND byte=?2",params![old,byte],|r|r.get(0)).map_err(sql)?;
                        self.dirty_slug(generation,old,&slug)?;
                    }
                    scan.cursor=byte+1;
                }
                if rows.len()<64 {scan.phase+=1;scan.cursor=scan.start;}
            }
            2 => {
                self.share_slugs(generation,old,0,scan.start,0)?;
                db.execute("DELETE FROM suffixes WHERE generation=?1",[generation]).map_err(sql)?;
                let counts_equal:bool=db.query_row("SELECT (SELECT COUNT(*) FROM raw_headings WHERE generation=?1 AND byte>=?3 AND byte<?4)=(SELECT COUNT(*) FROM raw_headings WHERE generation=?2 AND byte>=?3 AND byte<?5)",params![generation,old,scan.start,scan.new_end,scan.old_end],|r|r.get(0)).map_err(sql)?;
                if !counts_equal {self.dirty_slug(generation,old,"")?;}
                scan.phase+=1;
            }
            3 => {
                let mut statement=db.prepare("SELECT byte,base,level FROM raw_headings WHERE generation=?1 AND byte>=?2 AND byte<?3 ORDER BY byte LIMIT 64").map_err(sql)?;
                let rows=statement.query_map(params![generation,scan.cursor,scan.new_end],|r|Ok((r.get::<_,u64>(0)?,r.get::<_,String>(1)?,r.get::<_,u8>(2)?))).map_err(sql)?.collect::<Result<Vec<_>,_>>().map_err(sql)?;
                for (byte,base,level) in &rows {
                    let slug=self.allocate_incremental_slug(generation,*byte,base,*level)?;
                    self.dirty_slug(generation,old,&slug)?;
                    scan.recalculated+=1;scan.cursor=byte+1;
                }
                if rows.len()<64 {scan.phase+=1;scan.cursor=scan.new_end;}
            }
            _ => {
                let delta=scan.new_end as i64-scan.old_end as i64;
                // 重算可能改变后续碰撞，仍逐个选取。按各来源区间的字节索引从游标向后找，
                // 每个区间只取首个命中项，避免每次把整个未处理后缀重新排序。
                let mut next_heading = db.prepare_cached(
                    "SELECT h.byte+m.byte_delta,h.base,h.level
                     FROM mappings m JOIN headings h ON h.generation=m.source_generation
                       AND h.byte=(SELECT n.byte FROM headings n
                           WHERE n.generation=m.source_generation
                             AND n.byte>=MAX(m.source_from,?2-m.byte_delta) AND n.byte<m.source_to
                             AND EXISTS(SELECT 1 FROM slug_dirty d WHERE d.generation=?1 AND d.base=n.base)
                           ORDER BY n.byte LIMIT 1)
                     WHERE m.generation=?1 AND m.source_to+m.byte_delta>?2
                     ORDER BY 1 LIMIT 1"
                ).map_err(sql)?;
                let mut old_slug = db.prepare_cached(
                    "SELECT s.slug FROM slug_mappings m JOIN heading_slugs s
                     ON s.generation=m.source_generation AND s.byte=?2-m.byte_delta
                     WHERE m.generation=?1 AND s.byte>=m.source_from AND s.byte<m.source_to"
                ).map_err(sql)?;
                for _ in 0..64 {
                    self.check_cancelled()?;
                    let next: Option<(u64,String,u8)> = next_heading.query_row(
                        params![generation,scan.cursor], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))
                    ).optional().map_err(sql)?;
                    let Some((byte,base,level))=next else {
                        let total:u64=db.query_row("SELECT total FROM generations WHERE generation=?1",[generation],|r|r.get(0)).map_err(sql)?;
                        self.share_slugs(generation,old,scan.cursor.saturating_add_signed(-delta),total.saturating_add_signed(-delta)+1,delta)?;
                        tx.commit().map_err(sql)?;
                        return Ok(true);
                    };
                    self.share_slugs(generation,old,scan.cursor.saturating_add_signed(-delta),byte.saturating_add_signed(-delta),delta)?;
                    let before:String=old_slug.query_row(params![old,byte.saturating_add_signed(-delta)],|r|r.get(0)).map_err(sql)?;
                    let slug=self.allocate_incremental_slug(generation,byte,&base,level)?;
                    if slug!=before {self.dirty_slug(generation,old,&before)?;self.dirty_slug(generation,old,&slug)?;}
                    scan.recalculated+=1;scan.cursor=byte+1;
                }
            }
        }
        tx.commit().map_err(sql)?;
        Ok(false)
    }
}
