//! 会话身份校验仅持短锁；解析读取不可变快照，不阻塞输入事务。
use super::*;
use crate::text_document::structure_index::{Identity, Query, Response};
impl MarkdownDocumentSessionManager {
    pub(crate) fn close_structure_outline(
        &self,
        owner: &str,
        document_id: &str,
        view_id: &str,
    ) -> TextDocumentResult<()> {
        self.status(owner, document_id)?;
        self.structure.close_outline(document_id, view_id)
    }
    #[cfg(feature = "automation")]
    pub(crate) fn structure_budget(
        &self, owner: &str, identity: &Identity, pages: Option<u64>,
    ) -> TextDocumentResult<serde_json::Value> {
        self.structure.test_budget(owner, identity, pages)
    }
    #[cfg(feature = "automation")]
    pub(crate) fn pause_structure_after(
        &self, owner: &str, identity: &Identity, through: Option<u64>,
    ) -> TextDocumentResult<()> {
        self.structure.pause_after(owner, identity, through)
    }
    #[cfg(test)]
    pub(crate) fn structure_demand(
        &self,
        owner: &str,
        identity: Identity,
        active: bool,
        priority: u8,
    ) -> TextDocumentResult<()> {
        let status = self.status(owner, &identity.document_id)?;
        if status.revision != identity.revision {
            return Err(TextDocumentError::revision_conflict(
                identity.revision,
                status.revision,
            ));
        }
        self.structure.demand(owner, &identity, active, priority)
    }
    pub(crate) fn start_structure(
        &self,
        owner: &str,
        document_id: &str,
        revision: u64,
    ) -> TextDocumentResult<Identity> {
        let handle = self.session(document_id)?;
        let (snapshot, index_owner) = {
            let mut session = lock(&handle)?;
            session.owner(owner)?;
            if revision != session.current.revision {
                return Err(TextDocumentError::revision_conflict(
                    revision,
                    session.current.revision,
                ));
            }
            let index_owner = Arc::downgrade(session.index_owner.get_or_insert_with(|| Arc::new(())));
            (session.current.clone(), index_owner)
        };
        let identity = self
            .structure
            .request_if_current(owner, document_id, snapshot, Box::new(handle), || index_owner.strong_count() != 0)?;
        let status = self.status(owner, document_id)?;
        if status.revision != revision {
            return Err(TextDocumentError::revision_conflict(
                revision,
                status.revision,
            ));
        }
        Ok(identity)
    }
    pub(crate) fn query_structure(
        &self,
        owner: &str,
        identity: Identity,
        query: Query,
    ) -> TextDocumentResult<Response> {
        let status = self.status(owner, &identity.document_id)?;
        if status.revision != identity.revision {
            return Err(TextDocumentError::revision_conflict(
                identity.revision,
                status.revision,
            ));
        }
        let creates_view = matches!(query, Query::OpenOutline { .. });
        let result = self.structure.query(owner, &identity, query)?;
        let status = self.status(owner, &identity.document_id)?;
        if status.revision != identity.revision {
            if creates_view {
                if let Some(view) = result
                    .items
                    .first()
                    .and_then(|item| item["viewId"].as_str())
                {
                    self.structure.close_outline(&identity.document_id, view)?;
                }
            }
            return Err(TextDocumentError::revision_conflict(
                identity.revision,
                status.revision,
            ));
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ready(manager: &MarkdownDocumentSessionManager, identity: &Identity) {
        let started = std::time::Instant::now();
        loop {
            let response = manager
                .query_structure("main", identity.clone(), Query::Progress)
                .unwrap();
            assert_ne!(response.state, "failed", "{:?}", response.failure);
            if response.state == "ready" {
                return;
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(30));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    #[test]
    fn delayed_structure_snapshot_cannot_replace_current_revision() {
        let root = std::env::temp_dir().join(id("nomo-structure-stale-request"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        let status = manager.open("main", None, Some("> [!NOTE]\n> \n\nbody".into())).unwrap();
        let handle = manager.session(&status.document_id).unwrap();
        let old = lock(&handle).unwrap().current.clone();
        let first = manager.start_structure("main", &status.document_id, 0).unwrap();
        ready(&manager, &first);
        let changed = manager.apply("main", MarkdownTransaction {
            document_id: status.document_id.clone(), base_revision: 0,
            operation_id: "exit-quote".into(), history_group_id: "exit-quote".into(),
            edits: vec![MarkdownEdit { from_byte: 10, to_byte: 12, inserted_text: "\n".into() }],
            selection_before: None, selection_after: None, template_update: None, derived: false,
        }).unwrap();
        // 旧请求既不能抢在新索引前使用错误的变更区间，也不能替换已发布的新版本。
        for published in [false, true] {
            let current = published.then(|| {
                let index = manager.start_structure("main", &status.document_id, changed.revision).unwrap();
                ready(&manager, &index);
                index
            });
            let error = manager.structure.request("main", &status.document_id, old.clone(), Box::new(handle.clone())).unwrap_err();
            assert_eq!(error.code, "revision-conflict");
            assert_eq!(error.actual_revision, Some(changed.revision));
            if let Some(index) = current {
                assert_eq!(manager.query_structure("main", index, Query::Progress).unwrap().state, "ready");
            }
        }
        drop(handle);
        drop(old);
        manager.close("main", &status.document_id, true).unwrap();
        drop(manager);
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn structure_cancel_transfer_and_detach_release_inflight_generations() {
        let root = std::env::temp_dir().join(id("nomo-structure-lifecycle"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        for iteration in 0..20 {
            let status = manager.open("main", None, Some("# 标题\n\nbody\n\n".repeat(3000))).unwrap();
            let identity = manager.start_structure("main", &status.document_id, 0).unwrap();
            if iteration % 2 == 0 {
                manager.transfer_owner(&status.document_id,"main","second").unwrap();
                assert!(manager.query_structure("main",identity.clone(),Query::Progress).is_err());
                assert!(manager.query_structure("second",identity,Query::Progress).is_err());
                manager.detach("second",&status.document_id).unwrap();
            } else {
                manager.close("main",&status.document_id,true).unwrap();
                assert!(manager.query_structure("main",identity,Query::Progress).is_err());
            }
        }
        drop(manager);
        let _=std::fs::remove_dir_all(root);
    }
    #[test]
    fn incremental_reference_shadowing_and_history_match_full_rebuild() {
        let root = std::env::temp_dir().join(id("nomo-structure-history"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        let prefix = "[id]: /first\n\n";
        let tail = format!(
            "# 重复🙂\n\n正文[^note]\n\n{}[id]: /second\n\n# 重复🙂\n\n[use][id]\n\n[^note]: 远端定义\n\n[^note]: 重复定义\n",
            "body\n\n".repeat(6000)
        );
        let original = format!("{prefix}{tail}");
        let initial = manager.open("main", None, Some(original.clone())).unwrap();
        let first = manager
            .start_structure("main", &initial.document_id, 0)
            .unwrap();
        ready(&manager, &first);
        let edited = manager
            .apply(
                "main",
                MarkdownTransaction {
                    template_update: None,
                    derived: false,
                    document_id: initial.document_id.clone(),
                    base_revision: 0,
                    operation_id: "delete-first-definition".into(),
                    history_group_id: "definition".into(),
                    edits: vec![MarkdownEdit {
                        from_byte: 0,
                        to_byte: prefix.len() as u64,
                        inserted_text: String::new(),
                    }],
                    selection_before: None,
                    selection_after: None,
                },
            )
            .unwrap();
        let mut status = edited;
        for (redo, expected_source, expected_href) in [
            (None, &tail, "/second"),
            (Some(false), &original, "/first"),
            (Some(true), &tail, "/second"),
        ] {
            if let Some(redo) = redo {
                status = manager
                    .history("main", &status.document_id, status.revision, redo)
                    .unwrap();
            }
            let incremental = manager
                .start_structure("main", &status.document_id, status.revision)
                .unwrap();
            ready(&manager, &incremental);
            if redo.is_none() {
                let changes = manager.query_structure("main", incremental.clone(), Query::Changes { observed_generation: first.index_generation }).unwrap();
                assert_eq!(changes.items[0]["invalidateAll"], false);
                assert!(changes.items[0]["references"].as_array().unwrap().iter().any(|key| key["namespace"] == "link"));
                let use_byte = expected_source.find("[use][id]").unwrap() as u64;
                assert!(changes.items[0]["ranges"].as_array().unwrap().iter().any(|range| range["fromByte"].as_u64().unwrap() <= use_byte && range["toByte"].as_u64().unwrap() > use_byte));
            }
            let rebuilt_status = manager
                .open("main", None, Some(expected_source.clone()))
                .unwrap();
            let rebuilt = manager
                .start_structure("main", &rebuilt_status.document_id, 0)
                .unwrap();
            ready(&manager, &rebuilt);
            let facts = |identity: &Identity| {
                let result = manager
                    .query_structure("main", identity.clone(), Query::Outline { cursor: None })
                    .unwrap();
                result
                    .items
                    .into_iter()
                    .map(|item| {
                        serde_json::json!([
                            item["id"],
                            item["title"],
                            item["level"],
                            item["byte"],
                            item["line"]
                        ])
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(facts(&incremental), facts(&rebuilt));
            let refs = manager
                .query_structure(
                    "main",
                    incremental.clone(),
                    Query::References {
                        keys: vec!["id".into()],
                    },
                )
                .unwrap();
            assert_eq!(refs.items[0]["definition"]["href"], expected_href);
            for (namespace, offset) in [
                ("footnoteReference", expected_source.find("[^note]").unwrap()),
                ("footnote", expected_source.find("[^note]: 远端").unwrap()),
            ] {
                let target = manager.query_structure("main", incremental.clone(), Query::Resolve {
                    namespace: namespace.into(), key: "note".into(),
                }).unwrap();
                assert_eq!(target.items[0]["status"], "found");
                assert_eq!(target.items[0]["target"]["fromByte"], offset as u64);
            }
            let collect = |identity: &Identity| {
                let mut result = vec![];
                let mut cursor = None;
                loop {
                    let page = manager
                        .query_structure(
                            "main",
                            identity.clone(),
                            Query::Blocks {
                                from_byte: 0,
                                to_byte: expected_source.len() as u64,
                                cursor,
                            },
                        )
                        .unwrap();
                    for mut block in page.items {
                        let object = block.as_object_mut().unwrap();
                        for field in ["id", "version", "contentVersion"] {
                            object.remove(field);
                        }
                        result.push(block);
                    }
                    cursor = page.next;
                    if cursor.is_none() {
                        break;
                    }
                }
                result
            };
            assert_eq!(collect(&incremental), collect(&rebuilt));
            manager
                .close("main", &rebuilt_status.document_id, true)
                .unwrap();
        }
        manager.close("main", &status.document_id, true).unwrap();
        drop(manager);
        let _ = std::fs::remove_dir_all(root);
    }
    fn pause_after(manager: &MarkdownDocumentSessionManager, identity: &Identity, through: u64) -> u64 {
        let started = std::time::Instant::now();
        loop {
            let page = manager.query_structure("main", identity.clone(), Query::Progress).unwrap();
            assert_eq!(page.state, "building", "{:?}", page.failure);
            if page.indexed_bytes >= through {
                manager.structure_demand("main", identity.clone(), false, 0).unwrap();
                return page.indexed_bytes;
            }
            assert!(started.elapsed().as_secs() < 10);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn exhausted_non_rebuildable_space_keeps_the_window_and_resumes_on_close() {
        let root = std::env::temp_dir().join(id("nomo-structure-reserve"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        // 全是标题，不能为了扩容丢掉大纲。总预算能容纳一篇和另一篇的开头。
        let mut source = String::new();
        for n in 0..5000 {
            source += &format!("## Heading {n} {}\n\n", "text ".repeat(40));
        }
        let old = manager.open("main", None, Some(source.clone())).unwrap();
        let full = manager.start_structure("main", &old.document_id, 0).unwrap();
        ready(&manager, &full);
        let budget = |id: &Identity, pages| manager.structure.test_budget("main", id, pages).unwrap();
        let limit = budget(&full, None)["usedPages"].as_u64().unwrap() * 13 / 10;
        assert_eq!(budget(&full, Some(limit))["maxPages"], limit);
        let second = manager.open("main", None, Some(source.clone())).unwrap();
        let doc = &second.document_id;
        let first = manager.start_structure("main", doc, 0).unwrap();
        let wait_for_pressure = |index: &Identity| {
            let start = std::time::Instant::now();
            while budget(index, None)["waitingForSpace"] != true {
                let progress = manager.query_structure("main", index.clone(), Query::Progress).unwrap();
                assert_eq!(progress.state, "building", "{:?}", progress.failure);
                assert!(start.elapsed().as_secs() < 10, "{progress:?}");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        wait_for_pressure(&first);
        let check_window = |id: &Identity, text: &str| {
            let page = manager.query_structure("main", id.clone(), Query::Blocks {
                from_byte: 0, to_byte: 32 * 1024, cursor: None,
            }).unwrap();
            assert_eq!(page.state, "building", "{:?}", page.failure);
            assert!(page.indexed_bytes >= 32 * 1024);
            assert!(page.items[0]["headings"][0]["title"].as_str().unwrap().starts_with(text));
        };
        check_window(&first, "Heading 0");
        manager.apply("main", MarkdownTransaction {
            template_update: None, derived: false, document_id: doc.clone(), base_revision: 0,
            operation_id: "reserved".into(), history_group_id: "reserved".into(),
            edits: vec![MarkdownEdit { from_byte: 3, to_byte: 3, inserted_text: "X".into() }],
            selection_before: None, selection_after: None,
        }).unwrap();
        let changed = manager.start_structure("main", doc, 1).unwrap();
        pause_after(&manager, &changed, 32 * 1024);
        check_window(&changed, "XHeading 0");
        manager.history("main", doc, 1, false).unwrap();
        let undo = manager.start_structure("main", doc, 2).unwrap();
        wait_for_pressure(&undo);
        check_window(&undo, "Heading 0");
        manager.close("main", &old.document_id, true).unwrap();
        ready(&manager, &undo);
        let stats = budget(&undo, None);
        eprintln!("reserved-index {stats}");
        assert_eq!(stats["maxPages"], limit);
        assert_eq!(stats["waitingForSpace"], false);
        let mut cursor = None;
        let mut n = 0;
        loop {
            let page = manager.query_structure("main", undo.clone(), Query::Outline { cursor }).unwrap();
            for heading in page.items {
                assert!(heading["title"].as_str().unwrap().starts_with(&format!("Heading {n} ")));
                n += 1;
            }
            cursor = page.next;
            if cursor.is_none() { break; }
        }
        assert_eq!(n, 5000);
        manager.close("main", doc, true).unwrap();
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn small_budget_regenerates_cold_paragraphs_and_allows_editing_inside_a_page() {
        let root = std::env::temp_dir().join(id("nomo-structure-budget"));
        let manager = MarkdownDocumentSessionManager::new(root.join("limited")).unwrap();
        let reference = MarkdownDocumentSessionManager::new(root.join("reference")).unwrap();
        let mut source = String::from("# A\r\n\r\n");
        let mut boundaries = vec![];
        for n in 0..30_000 {
            boundaries.push(source.len() as u64);
            source += &format!("段落 {n} 🙂 {}\r\n\r\n", "ab".repeat(33 + n % 9));
        }
        let tail = source.len() as u64;
        source += "## A\r\n\r\n|a|b|\r\n|---|---|\r\n|1|2|\r\n\r\n[visit][id]\r\n\r\n[id]: /tail\r\n";
        let open = manager.open("main", None, Some(source.clone())).unwrap();
        let doc = &open.document_id;
        let first = manager.start_structure("main", doc, 0).unwrap();
        let budget = |id: &Identity, pages| manager.structure.test_budget("main", id, pages).unwrap();
        assert_eq!(budget(&first, Some(320))["maxPages"], 320);
        ready(&manager, &first);
        let stats = budget(&first, None);
        eprintln!("limited-index {stats}");
        assert!(stats["packedBlocks"].as_u64().unwrap() > 10_000);
        assert!(stats["pages"].as_u64().unwrap() <= 320);
        let cold = stats["sampleByte"].as_u64().unwrap();
        let n = boundaries.binary_search(&cold).unwrap();
        let position = boundaries[n + 1];
        let query = |id: &Identity, byte| manager.query_structure("main", id.clone(), Query::Blocks {
            from_byte: byte, to_byte: byte + 1, cursor: None,
        }).unwrap().items.remove(0);
        let stable = query(&first, boundaries[n + 3])["id"].clone();
        let clean = reference.open("main", None, Some(source.clone())).unwrap();
        let full = reference.start_structure("main", &clean.document_id, 0).unwrap();
        ready(&reference, &full);
        let compare = |id: &Identity, start, end| {
            let pages = |service: &MarkdownDocumentSessionManager, index: &Identity, geometry: bool| {
                let mut result = Vec::new();
                let mut cursor = None;
                loop {
                    let q = if geometry {
                        Query::Geometry { from_byte: start, to_byte: end, group_size: 3, cursor }
                    } else { Query::Blocks { from_byte: start, to_byte: end, cursor } };
                    let page = service.query_structure("main", index.clone(), q).unwrap();
                    assert!(page.items.len() <= 256);
                    for mut block in page.items {
                        if !geometry {
                            for key in ["id", "version", "contentVersion"] { block.as_object_mut().unwrap().remove(key); }
                        }
                        result.push(block);
                    }
                    cursor = page.next;
                    if cursor.is_none() { break; }
                }
                result
            };
            for geometry in [false, true] {
                let expected = pages(&reference, &full, geometry);
                let got = pages(&manager, id, geometry);
                assert_eq!(got.len(), expected.len());
                for (index, (a, b)) in got.iter().zip(&expected).enumerate() {
                    assert_eq!(a, b, "item {index}");
                }
            }
        };
        compare(&first, position + 1, boundaries[n + 900] + 1);
        let at = position + "段落 ".len() as u64;
        manager.apply("main", MarkdownTransaction {
            template_update: None, derived: false, document_id: doc.clone(), base_revision: 0,
            operation_id: "inside".into(), history_group_id: "inside".into(),
            edits: vec![MarkdownEdit { from_byte: at, to_byte: at, inserted_text: "中".into() }],
            selection_before: None, selection_after: None,
        }).unwrap();
        let changed = manager.start_structure("main", doc, 1).unwrap();
        ready(&manager, &changed);
        assert_eq!(query(&changed, boundaries[n + 3] + 3)["id"], stable);
        manager.history("main", doc, 1, false).unwrap();
        let undone = manager.start_structure("main", doc, 2).unwrap();
        ready(&manager, &undone);
        assert_eq!(query(&undone, boundaries[n + 3])["id"], stable);
        compare(&undone, cold, boundaries[n + 900]);
        compare(&undone, tail - 100, source.len() as u64);
        let refs = manager.query_structure("main", undone.clone(), Query::References { keys: vec!["id".into()] }).unwrap();
        assert_eq!(refs.items[0]["definition"]["href"], "/tail");
        assert_eq!(budget(&undone, None)["maxPages"], 320);
        reference.close("main", &clean.document_id, true).unwrap();
        manager.close("main", doc, true).unwrap();
        drop((manager, reference));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_fence_cannot_reuse_stale_headings_and_links_from_a_partial_prefix() {
        let root = std::env::temp_dir().join(id("nomo-partial-fence"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        let line = format!("{}\n\n", "abc ".repeat(64));
        let body = format!("{}## inside\n\n[id]: /inside\n\n{}```\n\n", line.repeat(400), line.repeat(1500));
        let tail = "## outside\n\n|a|b|\n|---|---|\n|1|2|\n\n[visit][id]\n\n[id]: /outside\n";
        let source = format!("{body}{tail}");
        let fence = "```text\n";
        let status = manager.open("main", None, Some(source.clone())).unwrap();
        let doc = &status.document_id;
        let first = manager.start_structure("main", doc, 0).unwrap();
        pause_after(&manager, &first, 230_000);
        manager.apply("main", MarkdownTransaction {
            template_update: None, derived: false, document_id: doc.clone(), base_revision: 0,
            operation_id: "fence".into(), history_group_id: "fence".into(),
            edits: vec![MarkdownEdit { from_byte: 0, to_byte: 0, inserted_text: fence.into() }],
            selection_before: None, selection_after: None,
        }).unwrap();
        let edited = manager.start_structure("main", doc, 1).unwrap();
        ready(&manager, &edited);
        let clean = manager.open("main", None, Some(format!("{fence}{source}"))).unwrap();
        let fresh = manager.start_structure("main", &clean.document_id, 0).unwrap();
        ready(&manager, &fresh);
        let tail_start = (body.len() + fence.len()) as u64;
        let blocks = |identity: &Identity, from_byte, to_byte| {
            let page = manager.query_structure("main", identity.clone(), Query::Blocks { from_byte, to_byte, cursor: None }).unwrap();
            assert!(page.next.is_none());
            page.items.into_iter().map(|mut value| {
                for field in ["id", "version", "contentVersion"] { value.as_object_mut().unwrap().remove(field); }
                value
            }).collect::<Vec<_>>()
        };
        let inside = (line.len() * 400 + fence.len()) as u64;
        assert_eq!(blocks(&edited, inside, inside + 5), blocks(&fresh, inside, inside + 5));
        assert_eq!(blocks(&edited, tail_start, clean.byte_length), blocks(&fresh, tail_start, clean.byte_length));
        let headings = manager.query_structure("main", edited.clone(), Query::Outline { cursor: None }).unwrap().items;
        assert_eq!(headings.len(), 1);
        assert_eq!(headings[0]["title"], "outside");
        assert_eq!(headings[0]["byte"], tail_start);
        let refs = manager.query_structure("main", edited, Query::References { keys: vec!["id".into()] }).unwrap();
        assert_eq!(refs.items[0]["definition"]["href"], "/outside");
        manager.close("main", doc, true).unwrap();
        manager.close("main", &clean.document_id, true).unwrap();
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn partial_prefix_survives_typing_and_undo_then_finishes_the_real_tail() {
        let root = std::env::temp_dir().join(id("nomo-partial-prefix"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        let body = format!("正文🙂 {}\r\n\r\n", "abcd".repeat(40));
        let source = format!("# A\r\n\r\n{}# A\r\n\r\n{}## Tail\r\n\r\n[id]: /last\r\n", body.repeat(600), body.repeat(8000));
        let status = manager.open("main", None, Some(source.clone())).unwrap();
        let doc = &status.document_id;
        let start = |revision| manager.start_structure("main", doc, revision).unwrap();
        let first = start(0);
        let through = pause_after(&manager, &first, 256 * 1024);
        let block = |identity: &Identity, at| manager.query_structure("main", identity.clone(), Query::Blocks {
            from_byte: at, to_byte: at + 1, cursor: None,
        }).unwrap().items.remove(0);
        let retained = block(&first, 180_000);
        let insert = "# A\r\n\r\n";
        let edit = |revision, at, text: &str| manager.apply("main", MarkdownTransaction {
            template_update: None, derived: false, document_id: doc.clone(), base_revision: revision,
            operation_id: format!("change-{revision}"), history_group_id: format!("change-{revision}"),
            edits: vec![MarkdownEdit { from_byte: at, to_byte: at, inserted_text: text.into() }],
            selection_before: None, selection_after: None,
        }).unwrap();
        edit(0, 0, insert);
        assert!(manager.query_structure("main", first, Query::Progress).is_err());
        let second = start(1);
        pause_after(&manager, &second, through - 4096);
        let shifted = block(&second, 180_000 + insert.len() as u64);
        assert_eq!(shifted["id"], retained["id"]);
        assert_eq!(shifted["fromLine"].as_u64().unwrap(), retained["fromLine"].as_u64().unwrap() + 2);
        assert!(manager.structure.scanned_bytes(&second) < through / 2);
        manager.history("main", doc, 1, false).unwrap();
        let third = start(2);
        let third_end = pause_after(&manager, &third, through - 8192);
        assert_eq!(block(&third, 180_000)["id"], retained["id"]);
        assert!(manager.structure.scanned_bytes(&third) < through / 2);

        // 再改未扫描的文末，不可从头重读，也不可把已复用的前半截当作全文。
        let suffix = "\r\n# A\r\n";
        let status = edit(2, source.len() as u64, suffix);
        let last = start(3);
        ready(&manager, &last);
        let scanned = manager.structure.scanned_bytes(&last);
        eprintln!("partial-index bytes={} retained={} final_scan={scanned}", status.byte_length, third_end);
        assert!(scanned + third_end <= status.byte_length + 4096);
        let clean = manager.open("main", None, Some(format!("{source}{suffix}"))).unwrap();
        let full = manager.start_structure("main", &clean.document_id, 0).unwrap();
        ready(&manager, &full);
        let outline = |identity: &Identity| {
            let result = manager.query_structure("main", identity.clone(), Query::Outline { cursor: None }).unwrap();
            assert_eq!(result.indexed_bytes, status.byte_length);
            assert_eq!(result.items.len(), 4);
            result.items.into_iter().map(|mut heading| {
                heading.as_object_mut().unwrap().remove("blockId");
                heading
            }).collect::<Vec<_>>()
        };
        assert_eq!(outline(&last), outline(&full));
        let target = manager.query_structure("main", last, Query::References { keys: vec!["id".into()] }).unwrap();
        assert_eq!(target.items[0]["definition"]["href"], "/last");
        manager.close("main", doc, true).unwrap();
        manager.close("main", &clean.document_id, true).unwrap();
        drop(manager);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn prefix_edit_converges_and_shares_unchanged_tail_identity_and_reference_facts() {
        let root = std::env::temp_dir().join(id("nomo-structure-incremental"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        let source = format!(
            "# A\n\n{}# A\n\n[id]: /tail\n",
            "ordinary body\n\n".repeat(3000)
        );
        let status = manager.open("main", None, Some(source.clone())).unwrap();
        let before = manager
            .start_structure("main", &status.document_id, 0)
            .unwrap();
        ready(&manager, &before);
        let old_tail = manager
            .query_structure(
                "main",
                before.clone(),
                Query::Blocks {
                    from_byte: source.len() as u64 - 20,
                    to_byte: source.len() as u64,
                    cursor: None,
                },
            )
            .unwrap();
        let status = manager
            .apply(
                "main",
                MarkdownTransaction {
                    template_update: None,
                    derived: false,
                    document_id: status.document_id.clone(),
                    base_revision: 0,
                    operation_id: "rename".into(),
                    history_group_id: "typing".into(),
                    edits: vec![MarkdownEdit {
                        from_byte: 2,
                        to_byte: 3,
                        inserted_text: "New title".into(),
                    }],
                    selection_before: None,
                    selection_after: None,
                },
            )
            .unwrap();
        assert!(manager
            .query_structure("main", before.clone(), Query::Progress)
            .is_err());
        let after = manager
            .start_structure("main", &status.document_id, status.revision)
            .unwrap();
        ready(&manager, &after);
        let changes = manager.query_structure("main", after.clone(), Query::Changes { observed_generation: before.index_generation }).unwrap();
        assert_eq!(changes.items[0]["invalidateAll"], false);
        assert_eq!(changes.items[0]["outlineChanged"], true);
        assert!(changes.items[0]["references"].as_array().unwrap().is_empty());
        assert!(changes.items[0]["mappings"].as_array().unwrap().iter().any(|m| m["byteDelta"] == 8));
        let expired = manager.query_structure("main", after.clone(), Query::Changes { observed_generation: 0 }).unwrap();
        assert_eq!(expired.items[0]["invalidateAll"], true);
        assert!(manager.structure.scanned_bytes(&after) < 32768);
        let tail = manager
            .query_structure(
                "main",
                after.clone(),
                Query::Blocks {
                    from_byte: status.byte_length - 20,
                    to_byte: status.byte_length,
                    cursor: None,
                },
            )
            .unwrap();
        assert_eq!(tail.items.len(), old_tail.items.len());
        for (old, new) in old_tail.items.iter().zip(&tail.items) {
            assert_eq!(new["id"], old["id"]);
            assert_eq!(new["contentVersion"], old["contentVersion"]);
            assert_eq!(
                new["fromByte"].as_u64().unwrap(),
                old["fromByte"].as_u64().unwrap() + 8
            );
        }
        let headings = manager
            .query_structure("main", after.clone(), Query::Outline { cursor: None })
            .unwrap();
        assert_eq!(headings.items[1]["id"], "a");
        let definitions = manager
            .query_structure(
                "main",
                after,
                Query::References {
                    keys: vec!["id".into()],
                },
            )
            .unwrap();
        assert_eq!(definitions.items[0]["definition"]["href"], "/tail");
        manager.close("main", &status.document_id, true).unwrap();
        drop(manager);
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn structure_is_owned_by_session_revision_and_released_on_close() {
        let root = std::env::temp_dir().join(id("nomo-native-structure"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        let status = manager
            .open("main", None, Some("# 标题🙂\n\n[id]: /target\n".into()))
            .unwrap();
        let identity = manager
            .start_structure("main", &status.document_id, status.revision)
            .unwrap();
        assert!(manager
            .query_structure("other", identity.clone(), Query::Progress)
            .is_err());
        let started = std::time::Instant::now();
        loop {
            let response = manager
                .query_structure("main", identity.clone(), Query::Progress)
                .unwrap();
            assert_ne!(response.state, "failed", "{:?}", response.failure);
            if response.state == "ready" {
                break;
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let result = manager
            .query_structure("main", identity.clone(), Query::Outline { cursor: None })
            .unwrap();
        assert_eq!(result.items[0]["title"], "标题🙂");
        manager.close("main", &status.document_id, true).unwrap();
        assert!(manager
            .query_structure("main", identity, Query::Progress)
            .is_err());
        drop(manager);
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn outline_fold_survives_title_edit_and_toc_checkpoint_rescan() {
        let root = std::env::temp_dir().join(id("nomo-outline-edit"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        let source = "# A\n\n<!-- toc -->\n- [A](#a)\n<!-- /toc -->\n\n## B\n\n# C\n";
        let mut status = manager.open("main", None, Some(source.into())).unwrap();
        let mut identity = manager.start_structure("main", &status.document_id, 0).unwrap();
        ready(&manager, &identity);
        let view = manager.query_structure("main", identity.clone(), Query::OpenOutline { default_level: 6 })
            .unwrap().items[0]["viewId"].as_str().unwrap().to_owned();
        let page = |identity: &Identity| manager.query_structure("main", identity.clone(), Query::OutlineView {
            view_id: view.clone(), from_index: 0, view_generation: None,
        }).unwrap().items[0].clone();
        let block = page(&identity)["rows"][0]["blockId"].as_str().unwrap().to_owned();
        manager.query_structure("main", identity.clone(), Query::SetOutlineFold {
            view_id: view.clone(), heading_id: format!("{block}:0"), collapsed: true,
        }).unwrap();
        for (operation, from, to, text) in [("title", 3, 3, "X"), ("toc", 6, 42, "<!-- toc -->\n- [AX](#ax)\n<!-- /toc -->")] {
            status = manager.apply("main", MarkdownTransaction {
                template_update: None,
                derived: operation == "toc", document_id: status.document_id.clone(), base_revision: status.revision,
                operation_id: operation.into(), history_group_id: "typing".into(),
                edits: vec![MarkdownEdit { from_byte: from, to_byte: to, inserted_text: text.into() }],
                selection_before: None, selection_after: None,
            }).unwrap();
            identity = manager.start_structure("main", &status.document_id, status.revision).unwrap();
            ready(&manager, &identity);
            let result = page(&identity);
            assert_eq!(result["rows"][0]["blockId"], block, "{operation}");
            assert_eq!(result["rows"][0]["collapsed"], true, "{operation}");
            assert_eq!(result["visibleCount"], 2, "{operation}");
            let active = manager.query_structure("main", identity.clone(), Query::HeadingAtByte { byte: status.byte_length }).unwrap();
            assert_eq!(active.items[0]["byte"], result["rows"][1]["byte"], "{operation}");
        }
        for redo in [false, true] {
            status = manager.history("main", &status.document_id, status.revision, redo).unwrap();
            identity = manager.start_structure("main", &status.document_id, status.revision).unwrap();
            ready(&manager, &identity);
            let result = page(&identity);
            assert_eq!(result["rows"][0]["blockId"], block, "redo={redo}");
            assert_eq!(result["rows"][0]["collapsed"], true, "redo={redo}");
        }
        manager.close("main", &status.document_id, true).unwrap();
        drop(manager);
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn outline_at_caret_finds_visible_ancestor_and_reaches_unloaded_pages() {
        let root = std::env::temp_dir().join(id("nomo-outline-caret"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        let mut source = "Preamble\n\n# First\n\n## Hidden\n\nInside\n\n".to_string();
        for index in 0..600 { source.push_str(&format!("# Heading {index}\n\n")); }
        let status = manager.open("main", None, Some(source.clone())).unwrap();
        let identity = manager.start_structure("main", &status.document_id, 0).unwrap();
        ready(&manager, &identity);
        let query = |query| manager.query_structure("main", identity.clone(), query).unwrap().items;
        let view = query(Query::OpenOutline { default_level: 1 })[0]["viewId"].as_str().unwrap().to_owned();
        let page = query(Query::OutlineView { view_id: view.clone(), from_index: 0, view_generation: None });
        let generation = page[0]["viewGeneration"].as_u64().unwrap();
        let locate = |byte| query(Query::OutlineAtByte { view_id: view.clone(), view_generation: generation, byte });
        let first = source.find("# First").unwrap() as u64;
        assert!(locate(0)[0]["position"].is_null());
        let folded = locate(source.find("Inside").unwrap() as u64);
        assert_eq!(folded[0]["position"], 0);
        assert_eq!(folded[0]["byte"], first);
        assert_eq!(folded[0]["untilByte"], source.find("# Heading 0").unwrap() as u64);
        let last = source.find("# Heading 599").unwrap() as u64;
        assert!(locate(last).is_empty());
        let far = locate(last);
        assert_eq!(far[0]["position"], 600);
        assert_eq!(far[0]["byte"], last);
        assert_eq!(far[0]["untilByte"], source.len() as u64 + 1);
        assert_eq!(locate(source.len() as u64)[0]["position"], 600);
        drop(manager);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn outline_views_fold_independently_and_reject_stale_projection_positions() {
        let root = std::env::temp_dir().join(id("nomo-native-outline"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        let status = manager
            .open("main", None, Some("# A\n\n## B\n\n### C\n\n# D\n".into()))
            .unwrap();
        let identity = manager
            .start_structure("main", &status.document_id, 0)
            .unwrap();
        ready(&manager, &identity);
        let open = |level| {
            manager
                .query_structure(
                    "main",
                    identity.clone(),
                    Query::OpenOutline {
                        default_level: level,
                    },
                )
                .unwrap()
                .items[0]["viewId"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let expanded = open(6);
        let folded = open(1);
        let page = manager
            .query_structure(
                "main",
                identity.clone(),
                Query::OutlineView {
                    view_id: expanded.clone(),
                    from_index: 0,
                    view_generation: None,
                },
            )
            .unwrap();
        assert_eq!(page.items[0]["visibleCount"], 4);
        assert_eq!(page.items[0]["rows"][0]["hasChildren"], true);
        let child = &page.items[0]["rows"][2];
        let located = manager.query_structure("main", identity.clone(), Query::LocateOutline {
            view_id: expanded.clone(), heading_id: format!("{}:0",child["blockId"].as_str().unwrap()),
            byte: child["byte"].as_u64().unwrap(), parent: true,
        }).unwrap();
        assert_eq!(located.items[0]["position"], 1);
        let other = manager
            .query_structure(
                "main",
                identity.clone(),
                Query::OutlineView {
                    view_id: folded,
                    from_index: 0,
                    view_generation: None,
                },
            )
            .unwrap();
        assert_eq!(other.items[0]["visibleCount"], 2);
        let root_heading = format!(
            "{}:0",
            page.items[0]["rows"][0]["blockId"].as_str().unwrap()
        );
        manager
            .query_structure(
                "main",
                identity.clone(),
                Query::SetOutlineFold {
                    view_id: expanded.clone(),
                    heading_id: root_heading,
                    collapsed: true,
                },
            )
            .unwrap();
        assert!(manager
            .query_structure(
                "main",
                identity.clone(),
                Query::OutlineView {
                    view_id: expanded.clone(),
                    from_index: 0,
                    view_generation: Some(0)
                }
            )
            .is_err());
        let collapsed = manager
            .query_structure(
                "main",
                identity.clone(),
                Query::OutlineView {
                    view_id: expanded.clone(),
                    from_index: 0,
                    view_generation: None,
                },
            )
            .unwrap();
        assert_eq!(collapsed.items[0]["visibleCount"], 2);
        // 即使子标题被折叠，阅读位置也必须返回真实子标题，而不是可见父标题。
        let active = manager.query_structure("main", identity.clone(), Query::HeadingAtByte { byte: 10 }).unwrap();
        assert_eq!(active.items[0]["byte"], 5);
        manager
            .query_structure(
                "main",
                identity.clone(),
                Query::CloseOutline {
                    view_id: expanded.clone(),
                },
            )
            .unwrap();
        assert!(manager
            .query_structure(
                "main",
                identity,
                Query::OutlineView {
                    view_id: expanded,
                    from_index: 0,
                    view_generation: None
                }
            )
            .is_err());
        manager.close("main", &status.document_id, true).unwrap();
        drop(manager);
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn outline_view_pages_advance_without_loading_all_rows() {
        let root = std::env::temp_dir().join(id("nomo-outline-pages"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        let source = (0..600).map(|index| format!("# Heading {index}\n\n")).collect::<String>();
        let status = manager.open("main", None, Some(source)).unwrap();
        let identity = manager.start_structure("main", &status.document_id, status.revision).unwrap();
        ready(&manager, &identity);
        let view = manager.query_structure("main", identity.clone(), Query::OpenOutline { default_level: 6 }).unwrap().items[0]["viewId"].as_str().unwrap().to_owned();
        let mut epoch = None;
        for (from, expected_count, complete) in [(0, 256, false), (256, 512, false), (512, 600, true)] {
            let page = manager.query_structure("main", identity.clone(), Query::OutlineView { view_id: view.clone(), from_index: from, view_generation: epoch }).unwrap();
            let result = &page.items[0];
            assert_eq!(result["visibleCount"], expected_count);
            assert_eq!(result["projectionComplete"], complete);
            assert!(result["rows"].as_array().unwrap().len() <= 256);
            assert_eq!(result["rows"][0]["position"], from);
            epoch = result["viewGeneration"].as_u64();
        }
        manager.close_structure_outline("main", &status.document_id, &view).unwrap();
        assert!(manager.query_structure("main", identity, Query::OutlineView { view_id: view, from_index: 0, view_generation: None }).is_err());
        manager.close("main", &status.document_id, true).unwrap(); drop(manager); let _ = std::fs::remove_dir_all(root);
    }
}
