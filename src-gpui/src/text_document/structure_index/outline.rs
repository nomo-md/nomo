use super::*;

impl Store {
    pub(super) fn outline_at_byte(
        &self, identity: &Identity, view: &str, view_generation: u64, byte: u64, response: &mut Response,
    ) -> TextDocumentResult<()> {
        let db = self.db();
        let progress = || db.query_row(
            "SELECT scan_byte,visible_count,complete FROM outline_views WHERE view_id=?1 AND document=?2 AND generation=?3 AND view_generation=?4",
            params![view, identity.document_id, identity.index_generation, view_generation],
            |row| Ok((row.get::<_, u64>(0)?, row.get::<_, usize>(1)?, row.get::<_, bool>(2)?)),
        ).optional().map_err(sql)?.ok_or_else(|| TextDocumentError::new("outline-cursor-expired", "折叠投影已变化，请重新定位当前视图"));
        let (mut scan, mut count, mut complete) = progress()?;
        if byte >= scan && !complete {
            // 超出已投影范围时继续既有的有界分页；折叠章节仍按整节跳过。
            self.outline_query(identity, Query::OutlineView {
                view_id: view.into(), from_index: count as u64, view_generation: Some(view_generation),
            }, response)?;
            response.items.clear();
            (scan, count, complete) = progress()?;
        }
        if byte >= scan && !complete { return Ok(()); }
        let heading: Option<(usize, u64)> = db.query_row(
            "SELECT position,byte FROM outline_rows WHERE view_id=?1 AND byte<=?2 ORDER BY byte DESC LIMIT 1",
            params![view, byte], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional().map_err(sql)?;
        let end: Option<u64> = db.query_row(
            "SELECT MIN(byte) FROM outline_rows WHERE view_id=?1 AND byte>?2", params![view, byte], |row| row.get(0),
        ).map_err(sql)?;
        response.items.push(json!({
            "position": heading.map(|(position, _)| position), "byte": heading.map(|(_, byte)| byte),
            "untilByte": end.unwrap_or(if complete { response.total_bytes + 1 } else { scan }),
            "visibleCount": count, "projectionComplete": complete,
        }));
        Ok(())
    }

    pub fn close_outline(&self, document: &str, view: &str) -> TextDocumentResult<()> {
        if self.connection.is_none() {
            return Ok(());
        }
        let db = self.db();
        let exists: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM outline_views WHERE document=?1 AND view_id=?2)",
                params![document, view],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if exists {
            for table in ["outline_rows", "outline_folds", "outline_views"] {
                db.execute(&format!("DELETE FROM {table} WHERE view_id=?1"), [view])
                    .map_err(sql)?;
            }
        }
        Ok(())
    }
    pub fn release_views(&self, document: &str) -> TextDocumentResult<()> {
        if self.connection.is_none() {
            return Ok(());
        }
        let db = self.db();
        db.execute("DELETE FROM toc_baselines WHERE document=?1", [document])
            .map_err(sql)?;
        for table in ["outline_rows", "outline_folds"] {
            db.execute(&format!("DELETE FROM {table} WHERE view_id IN (SELECT view_id FROM outline_views WHERE document=?1)"),[document]).map_err(sql)?;
        }
        db.execute("DELETE FROM outline_views WHERE document=?1", [document])
            .map_err(sql)?;
        Ok(())
    }
    fn reset_outline(&self, view: &str, generation: u64) -> TextDocumentResult<()> {
        self.db()
            .execute("DELETE FROM outline_rows WHERE view_id=?1", [view])
            .map_err(sql)?;
        self.db().execute("UPDATE outline_views SET generation=?2,view_generation=view_generation+1,scan_byte=0,visible_count=0,complete=0 WHERE view_id=?1",params![view,generation]).map_err(sql)?;
        Ok(())
    }
    /// 普通正文编辑只平移已生成的大纲行。标题、顺序或映射覆盖无法确认时重建投影。
    fn advance_outline(&self, view: &str, previous: u64, generation: u64, total: u64) -> TextDocumentResult<bool> {
        let changes = self.changes(generation, previous)?;
        if changes["invalidateAll"] != false || changes["outlineChanged"] != false { return Ok(false); }
        let Some(mappings) = changes["mappings"].as_array() else { return Ok(false); };
        // 映射过碎时回退分页重建，避免在每个标题上执行大型区间匹配。
        if mappings.len() > 16 { return Ok(false); }
        let mut ranges = Vec::with_capacity(mappings.len());
        for mapping in mappings {
            let (Some(from), Some(to), Some(delta)) = (mapping["fromByte"].as_i64(), mapping["toByte"].as_i64(), mapping["byteDelta"].as_i64()) else { return Ok(false); };
            let (Some(start), Some(end)) = (from.checked_add(delta), to.checked_add(delta)) else { return Ok(false); };
            if from < 0 || from >= to || start < 0 || end > total as i64 { return Ok(false); }
            ranges.push((from, to, start, end));
        }
        ranges.sort_unstable();
        if ranges.windows(2).any(|pair| pair[0].1 > pair[1].0 || pair[0].3 > pair[1].2) { return Ok(false); }
        let mappings = changes["mappings"].to_string();
        let db = self.db();
        let uncovered: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM raw_headings h WHERE h.generation=?1 AND NOT EXISTS(SELECT 1 FROM json_each(?2) m WHERE h.byte>=json_extract(m.value,'$.fromByte')+json_extract(m.value,'$.byteDelta') AND h.byte<json_extract(m.value,'$.toByte')+json_extract(m.value,'$.byteDelta'))) OR EXISTS(SELECT 1 FROM outline_rows r WHERE r.view_id=?3 AND NOT EXISTS(SELECT 1 FROM json_each(?2) m WHERE r.byte>=json_extract(m.value,'$.fromByte') AND r.byte<json_extract(m.value,'$.toByte')))",
            params![generation, mappings, view], |row| row.get(0)).map_err(sql)?;
        if uncovered { return Ok(false); }
        let tx = db.unchecked_transaction().map_err(sql)?;
        db.execute("UPDATE outline_rows AS r SET byte=(SELECT r.byte+json_extract(m.value,'$.byteDelta') FROM json_each(?2) m WHERE r.byte>=json_extract(m.value,'$.fromByte') AND r.byte<json_extract(m.value,'$.toByte') LIMIT 1) WHERE r.view_id=?1", params![view, mappings]).map_err(sql)?;
        let last: Option<(u64, u8, bool)> = db.query_row(
            "SELECT h.byte,h.level,(v.fold_root OR h.level>1) AND COALESCE(f.collapsed,h.level>=v.default_level) FROM outline_rows r JOIN outline_views v ON v.view_id=r.view_id JOIN raw_headings h ON h.generation=?2 AND h.byte=r.byte LEFT JOIN outline_folds f ON f.view_id=r.view_id AND f.heading_id=h.block_id||':'||h.heading_index WHERE r.view_id=?1 ORDER BY r.position DESC LIMIT 1",
            params![view, generation], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).optional().map_err(sql)?;
        let scan = match last {
            Some((byte, level, true)) => db.query_row("SELECT COALESCE(MIN(byte),?4) FROM raw_headings WHERE generation=?1 AND byte>?2 AND level<=?3", params![generation,byte,level,total], |row| row.get::<_,u64>(0)).map_err(sql)?.max(byte + 1),
            Some((byte, _, false)) => byte + 1,
            None => 0,
        };
        // 可见行身份和顺序不变，保留 view_generation、折叠和分页游标。
        db.execute("UPDATE outline_views SET generation=?2,scan_byte=?3 WHERE view_id=?1", params![view,generation,scan]).map_err(sql)?;
        tx.commit().map_err(sql)?;
        Ok(true)
    }
    pub(super) fn outline_query(
        &self,
        identity: &Identity,
        query: Query,
        response: &mut Response,
    ) -> TextDocumentResult<()> {
        let db = self.db();
        let generation = identity.index_generation;
        if let Query::OpenOutline { default_level } = query {
            let view: String = db
                .query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))
                .map_err(sql)?;
            db.execute("INSERT INTO outline_views(view_id,document,default_level,generation,view_generation) VALUES(?1,?2,?3,?4,0)",params![view,identity.document_id,default_level.clamp(1,6),generation]).map_err(sql)?;
            response
                .items
                .push(json!({"viewId":view,"viewGeneration":0}));
            return Ok(());
        }
        let view = match &query {
            Query::OutlineView { view_id, .. }
            | Query::SetOutlineFold { view_id, .. }
            | Query::SetOutlineLevel { view_id, .. }
            | Query::SetOutlineRootFoldable { view_id, .. }
            | Query::CloseOutline { view_id } => view_id,
            _ => unreachable!(),
        };
        let valid: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM outline_views WHERE view_id=?1 AND document=?2)",
                params![view, identity.document_id],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if !valid {
            return Err(TextDocumentError::new(
                "outline-view-expired",
                "大纲视图已释放或不属于当前文档",
            ));
        }
        match query {
            Query::SetOutlineFold {
                view_id,
                heading_id,
                collapsed,
            } => {
                db.execute(
                    "INSERT OR REPLACE INTO outline_folds VALUES(?1,?2,?3)",
                    params![view_id, heading_id, collapsed],
                )
                .map_err(sql)?;
                self.reset_outline(&view_id, generation)?;
            }
            Query::SetOutlineLevel { view_id, level, keep_single_root } => {
                db.execute("DELETE FROM outline_folds WHERE view_id=?1", [&view_id])
                    .map_err(sql)?;
                if keep_single_root {
                    // 首个标题之后没有同级或更高级标题时，它是唯一根节点。
                    db.execute(
                        "INSERT INTO outline_folds SELECT ?1,r.block_id||':'||r.heading_index,0 FROM raw_headings r WHERE r.generation=?2 AND r.byte=(SELECT MIN(byte) FROM raw_headings WHERE generation=?2) AND NOT EXISTS(SELECT 1 FROM raw_headings n WHERE n.generation=?2 AND n.byte>r.byte AND n.level<=r.level)",
                        params![view_id, generation],
                    )
                    .map_err(sql)?;
                }
                db.execute(
                    "UPDATE outline_views SET default_level=?2 WHERE view_id=?1",
                    params![view_id, level.clamp(1, 6)],
                )
                .map_err(sql)?;
                self.reset_outline(&view_id, generation)?;
            }
            Query::SetOutlineRootFoldable { view_id, foldable, serial } => {
                // 取消可能晚于后台任务取得查询锁，旧布局的请求不能覆盖新布局。
                let tx = db.unchecked_transaction().map_err(sql)?;
                let previous: Option<bool> = tx.query_row(
                    "SELECT fold_root FROM outline_views WHERE view_id=?1 AND fold_policy_serial<?2",
                    params![view_id, serial], |row| row.get(0),
                ).optional().map_err(sql)?;
                if let Some(previous) = previous {
                    tx.execute(
                        "UPDATE outline_views SET fold_root=?2,fold_policy_serial=?3 WHERE view_id=?1",
                        params![view_id, foldable, serial],
                    ).map_err(sql)?;
                    if previous != foldable { self.reset_outline(&view_id, generation)?; }
                }
                tx.commit().map_err(sql)?;
            }
            Query::CloseOutline { view_id } => {
                for table in ["outline_rows", "outline_folds", "outline_views"] {
                    db.execute(&format!("DELETE FROM {table} WHERE view_id=?1"), [&view_id])
                        .map_err(sql)?;
                }
            }
            Query::OutlineView {
                view_id,
                from_index,
                view_generation,
            } => {
                let current: u64 = db
                    .query_row(
                        "SELECT generation FROM outline_views WHERE view_id=?1",
                        [&view_id],
                        |r| r.get(0),
                    )
                    .map_err(sql)?;
                if current != generation && !self.advance_outline(&view_id, current, generation, response.total_bytes)? {
                    self.reset_outline(&view_id, generation)?;
                }
                let (epoch,mut scan,mut count,mut complete,level,fold_root):(u64,u64,u64,bool,u8,bool)=db.query_row("SELECT view_generation,scan_byte,visible_count,complete,default_level,fold_root FROM outline_views WHERE view_id=?1",[&view_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).map_err(sql)?;
                if view_generation.is_some_and(|expected| expected != epoch) {
                    return Err(TextDocumentError::new(
                        "outline-cursor-expired",
                        "折叠投影已变化，请重新定位当前视图",
                    ));
                }
                // 一次查询最多推进 256 个可见标题，折叠子树直接按章节末尾跳过。
                // 结果只有局部行；视图顺序、父子关系和折叠计算不进入 WebView。
                if !complete && response.state == "ready" {
                    let tx = db.unchecked_transaction().map_err(sql)?;
                    for _ in 0..PAGE_ITEMS {
                        let next:Option<(u64,u8,bool)>=db.query_row("SELECT h.byte,h.level,(?5 OR h.level>1) AND COALESCE(f.collapsed,h.level>=?4) FROM raw_headings h LEFT JOIN outline_folds f ON f.view_id=?3 AND f.heading_id=h.block_id||':'||h.heading_index WHERE h.generation=?1 AND h.byte>=?2 ORDER BY h.byte LIMIT 1",params![generation,scan,view_id,level,fold_root],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(sql)?;
                        let Some((byte, heading_level, collapsed)) = next else {
                            complete = true;
                            break;
                        };
                        db.execute(
                            "INSERT INTO outline_rows VALUES(?1,?2,?3)",
                            params![view_id, count, byte],
                        )
                        .map_err(sql)?;
                        count += 1;
                        scan = if collapsed {
                            let end:u64=db.query_row("SELECT COALESCE(MIN(byte),?4) FROM raw_headings WHERE generation=?1 AND byte>?2 AND level<=?3",params![generation,byte,heading_level,response.total_bytes],|r|r.get(0)).map_err(sql)?;
                            end.max(byte + 1)
                        } else {
                            byte + 1
                        };
                    }
                    db.execute("UPDATE outline_views SET scan_byte=?2,visible_count=?3,complete=?4 WHERE view_id=?1",params![view_id,scan,count,complete]).map_err(sql)?;
                    tx.commit().map_err(sql)?;
                }
                // 是否有子项只取紧随其后的标题级别，避免对整篇标题逐项展开章节视图。
                let mut statement=db.prepare("SELECT r.position,h.block_id,h.heading_index,h.level,h.title,h.slug,h.byte,h.line,(?6 OR h.level>1) AND COALESCE(f.collapsed,h.level>=?4),(SELECT MAX(p.byte) FROM raw_headings p WHERE p.generation=h.generation AND p.byte<h.byte AND p.level<h.level),COALESCE((SELECT n.level>h.level FROM raw_headings n WHERE n.generation=h.generation AND n.byte>h.byte ORDER BY n.byte LIMIT 1),0),COALESCE((SELECT MIN(n.byte) FROM raw_headings n WHERE n.generation=h.generation AND n.byte>h.byte AND n.level<=h.level),?5) FROM outline_rows r JOIN projected_headings h ON h.generation=?1 AND h.byte=r.byte LEFT JOIN outline_folds f ON f.view_id=r.view_id AND f.heading_id=h.block_id||':'||h.heading_index WHERE r.view_id=?2 AND r.position>=?3 ORDER BY r.position LIMIT 256").map_err(sql)?;
                let mapped=statement.query_map(params![generation,view_id,from_index,level,response.total_bytes,fold_root],|r|Ok(json!({"position":r.get::<_,u64>(0)?,"blockId":r.get::<_,String>(1)?,"blockHeadingIndex":r.get::<_,u64>(2)?,"level":r.get::<_,u8>(3)?,"title":r.get::<_,String>(4)?,"id":r.get::<_,String>(5)?,"byte":r.get::<_,u64>(6)?,"line":r.get::<_,u64>(7)?,"collapsed":r.get::<_,bool>(8)?,"parentByte":r.get::<_,Option<u64>>(9)?,"hasChildren":r.get::<_,bool>(10)?,"toByte":r.get::<_,u64>(11)?}))).map_err(sql)?;
                let mut rows = vec![];
                let mut bytes = 4096;
                for row in mapped {
                    let row = row.map_err(sql)?;
                    let size = serde_json::to_vec(&row).map_err(sql)?.len();
                    if bytes + size > PAGE_BYTES - 2048 {
                        if rows.is_empty() {
                            return Err(TextDocumentError::new("outline-item-too-large", "大纲标题超过单页预算，无法安全显示此项"));
                        }
                        break;
                    }
                    bytes += size;
                    rows.push(row);
                }
                let has_expandable: Option<bool> = if from_index == 0 { Some(db.query_row("SELECT EXISTS(SELECT 1 FROM raw_headings h WHERE h.generation=?1 AND (?2 OR h.level>1) AND COALESCE((SELECT n.level>h.level FROM raw_headings n WHERE n.generation=h.generation AND n.byte>h.byte ORDER BY n.byte LIMIT 1),0))",params![generation,fold_root],|r|r.get(0)).map_err(sql)?) } else { None };
                response.items.push(json!({"viewId":view_id,"viewGeneration":epoch,"visibleCount":count,"projectionComplete":complete,"fromIndex":from_index,"hasExpandable":has_expandable,"rows":rows}));
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}
