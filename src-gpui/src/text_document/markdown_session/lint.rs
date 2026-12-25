//! 检查只借用固定修订的持久化树；不注册保存快照，不改变撤销分组或保存点。
use super::*;
use crate::text_document::markdown_lint::{self, Report, Request, RuleSet};

impl MarkdownDocumentSessionManager {
    pub(crate) async fn markdown_lint(
        &self,
        owner: &str,
        document_id: &str,
        revision: u64,
        rule_set: RuleSet,
        disabled_mask: u64,
        request: &Request,
    ) -> TextDocumentResult<Report> {
        static SCAN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        request.check()?;
        // GPUI 持有的任务被丢弃时，等待中的 permit 一并取消；不会积压正文或快照。
        let _permit = SCAN
            .acquire()
            .await
            .map_err(|_| error("lint-closed", "格式检查队列已关闭"))?;
        request.check()?;
        let handle = self.session(document_id)?;
        let snapshot = {
            let session = lock(&handle)?;
            session.owner(owner)?;
            if session.current.revision != revision {
                return Err(TextDocumentError::revision_conflict(
                    revision,
                    session.current.revision,
                ));
            }
            session.current.clone()
        };
        let report = Report::new(document_id.to_owned(), revision, rule_set, disabled_mask);
        let result = markdown_lint::scan(&snapshot, report, request)?;
        request.check()?;
        let current = self.status(owner, document_id)?;
        if current.revision != revision {
            return Err(TextDocumentError::revision_conflict(
                revision,
                current.revision,
            ));
        }
        // handle 保活到读取结束；关闭文档后允许派生任务退出，再释放 SessionCleanup。
        drop(snapshot);
        drop(handle);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_document::markdown_lint::SkipReason;

    fn lint(text: String) -> Report {
        lint_with_rules(text, RuleSet::Default)
    }

    fn lint_with_rules(text: String, rules: RuleSet) -> Report {
        let root = std::env::temp_dir().join(id("nomo-lint"));
        let manager = MarkdownDocumentSessionManager::new(root.clone()).unwrap();
        let doc = manager.open("main", None, Some(text)).unwrap();
        let report = crate::async_runtime::block_on(manager.markdown_lint(
            "main", &doc.document_id, doc.revision, rules, 0, &Request::default(),
        )).unwrap();
        manager.close("main", &doc.document_id, true).unwrap();
        drop(manager);
        let _ = fs::remove_dir_all(root);
        report
    }

    #[test]
    fn toc_lint_accepts_generated_list_boundaries_and_keeps_other_rules() {
        let data = "R0lG".repeat(130_000);
        let text = format!("# A\n\n<!-- toc -->\n- [A](#a)\n  - [B](#b)\n    - [C](#c)\n<!-- /toc -->\n\n## B\n\n<p align=\"center\">\n  <img src=\"data:image/gif;base64,{data}\" alt=\"图\">\n</p>\n\n### C\n");
        for (rules, eol) in [(RuleSet::Relaxed, "\n"), (RuleSet::Default, "\r\n")] {
            let report = lint_with_rules(text.replace('\n', eol), rules);
            assert!(report.skipped.is_none(), "{report:?}");
            assert!(!report.issues.iter().any(|i| i.rule == 32), "{report:?}");
        }

        // 既有目录可能只在一侧留空行。目录内部的空链接仍须报告。
        let report = lint("  <!-- toc -->\r\n\r\n  - [空]()\r\n  <!-- /toc -->\r\n".into());
        assert!(!report.issues.iter().any(|i| i.rule == 32), "{report:?}");
        assert!(report.issues.iter().any(|i| i.rule == 42 && i.line == 3), "{report:?}");
    }

    #[test]
    fn toc_lint_keeps_md032_for_ordinary_lists_and_unpaired_markers() {
        for (above, below) in [
            ("正文", "<!-- 说明 -->"),
            ("<!-- note -->", "<!-- /note -->"),
            ("<!-- toc -->", "<!-- 说明 -->"),
            ("<!-- 说明 -->", "<!-- /toc -->"),
        ] {
            let text = format!("<!-- toc -->\n- [A](#a)\n<!-- /toc -->\n\n{above}\n- 普通列表\n{below}\n");
            let report = lint_with_rules(text, RuleSet::Relaxed);
            let lines: Vec<_> = report.issues.iter().filter(|i| i.rule == 32).map(|i| i.line).collect();
            assert_eq!(lines, [6, 6], "{report:?}");
        }
    }

    #[test]
    fn base64_lint_preserves_original_positions_and_image_rules() {
        let data = "Ab+/".repeat(150_000);
        let html = format!("<p align=\"center\">\r\n  <img src=\"data:image/gif;base64,{data}\" alt=\"图\">\r\n</p>");
        let prefix = format!("中文🙂 ![](data:image/png;base64,{data}) 与 ![a](data:image/png;base64,AA==) ");
        let text = format!("# 标题\r\n\r\n{html}\r\n\r\n{prefix}[空]()\r\n\r\n[图]: <data:image/webp;base64,{data}>\r\n\r\n#缺空格\r\n");
        let link = text.find("[空]").unwrap() as u64;
        let heading = text.find("#缺").unwrap() as u64;
        let image = text.find("![]").unwrap() as u64;
        let report = lint(text);
        assert!(report.skipped.is_none(), "{report:?}");
        let issue = |rule| report.issues.iter().find(|i| i.rule == rule).unwrap();
        assert_eq!(issue(42).range, link..link + "[空]()".len() as u64);
        assert_eq!((issue(42).line, issue(42).column), (7, prefix.encode_utf16().count() as u64 + 1));
        assert_eq!((issue(18).range.start, issue(18).column), (heading, 1));
        assert_eq!(issue(45).range, image..image);
    }

    #[test]
    fn base64_lint_recognizes_a_split_address_header() {
        // 首次读取 16 KiB，最后 64 字节在下一页消费。让 data: 横跨这个边界。
        let lead = "![图](";
        let padding = "a".repeat(16 * 1024 - 64 - lead.len() - 2);
        let data = "R0lG".repeat(140_000);
        let text = format!("{padding}{lead}data:image/gif;base64,{data})\n\n#缺空格\n");
        let heading = text.find("#缺").unwrap() as u64;
        let report = lint(text);
        assert!(report.skipped.is_none());
        assert!(report.issues.iter().any(|i| i.rule == 18 && i.range.start == heading));
    }

    #[test]
    fn base64_lint_keeps_source_budget_for_text_and_code_examples() {
        let data = "AAAA".repeat(125_001);
        for text in [
            format!("![a](data:image/gif;base64,AA==)\n{data}"),
            format!("~~~md\n![a](data:image/png;base64,{data})\n~~~"),
            format!("data:image/png;base64,{data}"),
        ] {
            assert!(matches!(lint(text).skipped, Some(SkipReason::SourceBudget)));
        }
    }
}
