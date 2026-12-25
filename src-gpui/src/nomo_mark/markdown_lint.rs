//! 宿主只保存有界诊断和任务句柄；源码读取、解析均在后台固定修订中完成。
use super::*;
use super::super::view::{DiagnosticKind, DiagnosticMarks};
use crate::text_document::markdown_lint::{Issue, Report, Request, RuleSet};
use gpui::App;
use std::{ops::Range, sync::Arc, time::Duration};

#[derive(Default)]
pub(crate) struct LintState {
    pub(crate) enabled: bool,
    pub(crate) rule_set: RuleSet,
    pub(crate) disabled_mask: u64,
    pub(crate) pending: bool,
    pub(crate) report: Option<Arc<Report>>,
    pub(crate) error: Option<String>,
    request: Request,
    task: Option<gpui::Task<()>>,
    signature: Option<(u64, RuleSet, u64)>,
    serial: u64,
}
impl LintState {
    pub(super) fn cancel(&mut self) {
        self.request.cancel();
        self.task = None;
        self.pending = false;
        self.signature = None;
        self.report = None;
        self.error = None;
        self.serial = self.serial.wrapping_add(1);
    }
}
impl Drop for LintState {
    fn drop(&mut self) {
        self.request.cancel();
    }
}

fn lint_highlight_ranges(issues: &[Issue], window: Range<u64>) -> Vec<Range<u64>> {
    let mut ranges: Vec<Range<u64>> = Vec::new();
    for issue in issues {
        // 块前后空行和图片 alt 缺失不画横穿整块/整图的波浪线，保留在诊断面板定位。
        if matches!(issue.rule, 12 | 22 | 31 | 32 | 45 | 47 | 58) {
            continue;
        }
        let range = issue.range.clone();
        if range.start >= range.end || range.end <= window.start || range.start >= window.end {
            continue;
        }
        let clipped = range.start.max(window.start)..range.end.min(window.end);
        ranges.push(clipped);
    }
    ranges.sort_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<u64>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        if let Some(last) = merged.last_mut()
            && last.end >= range.start
        {
            last.end = last.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    merged
}

fn adjust_offset(offset: u64, edits: &[SourceEdit]) -> u64 {
    let mut delta = 0i64;
    for edit in edits {
        if edit.to_byte <= offset {
            delta += edit.inserted_text.len() as i64 - (edit.to_byte - edit.from_byte) as i64;
        } else if edit.from_byte < offset {
            return (edit.from_byte as i64 + delta + edit.inserted_text.len() as i64).max(0) as u64;
        } else {
            break;
        }
    }
    (offset as i64 + delta).max(0) as u64
}

fn find_line_start_and_eol(
    port: &NativeWindowPort,
    revision: u64,
    byte: u64,
    total_bytes: u64,
) -> Result<(u64, &'static str), ControlError> {
    const STEP: u64 = 4096;
    const LIMIT: u64 = 64 * 1024;
    let mut cursor = byte;
    let mut searched = 0u64;
    let mut eol = "\n";
    let tail_end = (byte + 64).min(total_bytes);
    if tail_end > byte {
        let probe = port.read_window(revision, byte..tail_end)?;
        if probe.text.contains("\r\n") {
            eol = "\r\n";
        }
    }
    while cursor > 0 && searched < LIMIT {
        let from = cursor.saturating_sub(STEP);
        let chunk = port.read_window(revision, from..cursor)?;
        if chunk.text.contains("\r\n") {
            eol = "\r\n";
        }
        if let Some(nl) = chunk.text.rfind('\n') {
            return Ok((from + nl as u64 + 1, eol));
        }
        searched += cursor - from;
        cursor = from;
    }
    if cursor == 0 {
        Ok((0, eol))
    } else {
        Err(ControlError::NeedsContext("当前行过长，无法自动插入忽略注释".into()))
    }
}

impl DocumentHost {
    pub(crate) fn lint(&self) -> &LintState {
        &self.queries.lint
    }
    pub(crate) fn sync_lint(&mut self, cx: &mut Context<Self>) {
        self.schedule_lint(false, cx);
    }
    pub(crate) fn retry_lint(&mut self, cx: &mut Context<Self>) {
        self.queries.lint.signature = None;
        self.schedule_lint(true, cx);
    }
    pub(super) fn sync_lint_marks(&self, cx: &mut Context<Self>) {
        let settings = cx.global::<crate::settings::Settings>();
        let report = self.queries.lint.report.as_ref().filter(|r| {
            settings.markdown_lint_enabled
                && settings.markdown_lint_inline
                && r.skipped.is_none()
                && !r.issues.is_empty()
                && r.revision == self.status().revision
        });
        for pane in &self.panes {
            for view in std::iter::once(&pane.control).chain(
                pane.viewport
                    .mounts
                    .iter()
                    .map(|m| &m.view)
                    .filter(|v| *v != &pane.control),
            ) {
                let control = view.read(cx);
                let id = &control.host.parsed.identity;
                let Some(report) = report.filter(|r| r.revision == id.revision) else {
                    if control.lint_marks.is_some() {
                        view.update(cx, |v, cx| {
                            v.lint_marks = None;
                            cx.notify();
                        });
                    }
                    continue;
                };
                if let Some(existing) = &control.lint_marks
                    && existing.identity == *id
                    && existing.revision == report.revision
                {
                    continue;
                }
                let ranges = lint_highlight_ranges(&report.issues, id.from_byte..id.to_byte);
                let marks = (!ranges.is_empty()).then(|| DiagnosticMarks {
                    identity: id.clone(),
                    revision: report.revision,
                    kind: DiagnosticKind::Lint,
                    ranges,
                });
                let changed = marks.is_some() || control.lint_marks.is_some();
                if changed {
                    view.update(cx, |v, cx| {
                        v.lint_marks = marks;
                        cx.notify();
                    });
                }
            }
        }
    }
    fn schedule_lint(&mut self, force: bool, cx: &mut Context<Self>) {
        let settings = cx.global::<crate::settings::Settings>();
        let enabled = settings.bool("markdownLintEnabled");
        let rules = RuleSet::from_setting(&settings.string("markdownLintRuleSet"));
        let disabled_mask = settings.markdown_lint_disabled_mask;
        let revision = self.status().revision;
        if !enabled || self.hidden || self.closed {
            let state = &mut self.queries.lint;
            let changed = state.enabled != enabled || state.signature.is_some();
            state.cancel();
            state.enabled = enabled;
            state.rule_set = rules;
            state.disabled_mask = disabled_mask;
            self.sync_lint_marks(cx);
            if changed {
                cx.emit(DocumentEvent::Status);
                cx.notify();
            }
            return;
        }
        let state = &mut self.queries.lint;
        if !force && state.signature == Some((revision, rules, disabled_mask)) {
            self.sync_lint_marks(cx);
            return;
        }
        let immediate = force
            || !state.enabled
            || state.rule_set != rules
            || state.disabled_mask != disabled_mask
            || state.signature.is_none();
        state.cancel();
        state.enabled = true;
        state.rule_set = rules;
        state.disabled_mask = disabled_mask;
        state.pending = true;
        state.signature = Some((revision, rules, disabled_mask));
        state.request = Request::default();
        let request = state.request.clone();
        let serial = state.serial;
        let port = self.port.clone();
        state.task = Some(cx.spawn(async move |this, cx| {
            if !immediate {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
            }
            if request.check().is_err() {
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move {
                    port.manager
                        .markdown_lint(
                            &port.owner,
                            &port.document_id,
                            revision,
                            rules,
                            disabled_mask,
                            &request,
                        )
                        .await
                })
                .await;
            let _ = this.update(cx, |host, cx| {
                if host.closed
                    || host.hidden
                    || host.queries.lint.serial != serial
                    || host.status().revision != revision
                {
                    return;
                }
                let settings = cx.global::<crate::settings::Settings>();
                if !settings.bool("markdownLintEnabled")
                    || rules != RuleSet::from_setting(&settings.string("markdownLintRuleSet"))
                    || disabled_mask != settings.markdown_lint_disabled_mask
                {
                    host.sync_lint(cx);
                    return;
                }
                let state = &mut host.queries.lint;
                state.pending = false;
                match result {
                    Ok(report) => state.report = Some(Arc::new(report)),
                    Err(error)
                        if matches!(
                            error.code,
                            "lint-cancelled"
                                | "revision-conflict"
                                | "document-closed"
                                | "document-owner-conflict"
                        ) =>
                    {
                        state.signature = None;
                    }
                    Err(error) => state.error = Some(error.to_string()),
                }
                host.sync_lint_marks(cx);
                cx.emit(DocumentEvent::Status);
                cx.notify();
            });
        }));
        self.sync_lint_marks(cx);
        cx.emit(DocumentEvent::Status);
        cx.notify();
    }
    fn validate_report(&self, report: &Arc<Report>, cx: &App) -> bool {
        let settings = cx.global::<crate::settings::Settings>();
        settings.bool("markdownLintEnabled")
            && report.rule_set == RuleSet::from_setting(&settings.string("markdownLintRuleSet"))
            && report.disabled_mask == settings.markdown_lint_disabled_mask
            && !self.hidden
            && !self.closed
            && report.document_id == self.port.document_id
            && report.revision == self.status().revision
            && self
                .queries
                .lint
                .report
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, report))
            && self.ready(cx).is_ok()
    }
    pub(crate) fn reveal_lint_issue(
        &mut self,
        report: &Arc<Report>,
        index: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.validate_report(report, cx) {
            return false;
        }
        let Some(Issue { range, .. }) = report.issues.get(index) else {
            return false;
        };
        let selection = DocumentSelection {
            anchor_byte: range.start,
            head_byte: range.end,
        };
        if !self.ready_for_session_action(cx) {
            return false;
        }
        let request = self.begin_session_action(cx);
        let port = self.port.clone();
        let revision = report.revision;
        let byte = range.start;
        let task = cx
            .background_executor()
            .spawn(async move { port.load_group(revision, byte, None, &request) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                host.navigating = false;
                if host.closed || host.hidden || host.status().revision != revision {
                    return;
                }
                match result.and_then(|loaded| host.install(loaded, Some(selection), cx)) {
                    Ok(()) => {
                        host.focus_pending = true;
                        // 原文标记在语义模式可能隐藏；既有光标映射恢复到可见位置。
                        host.control
                            .update(cx, |view, cx| view.defer_navigation_caret(cx));
                    }
                    Err(error) => host.action_failed(error, cx),
                }
                cx.notify();
            });
        })
        .detach();
        true
    }
    pub(crate) fn apply_lint_fix(
        &mut self,
        report: &Arc<Report>,
        index: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editing_locked() || !self.validate_report(report, cx) {
            return false;
        }
        let Some(fix) = report.issues.get(index).and_then(|issue| issue.fix.clone()) else {
            return false;
        };
        if !self.ready_for_session_action(cx) {
            return false;
        }
        let selection_before = self.selection(cx);
        let after_pos = fix.range.start + fix.replacement.len() as u64;
        let selection_after = DocumentSelection::caret(after_pos);
        let edits = vec![SourceEdit {
            from_byte: fix.range.start,
            to_byte: fix.range.end,
            inserted_text: fix.replacement,
        }];
        self.submit_lint_edits(report.revision, edits, selection_before, selection_after, cx);
        true
    }
    pub(crate) fn apply_all_lint_fixes(
        &mut self,
        report: &Arc<Report>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editing_locked() || !self.validate_report(report, cx) {
            return false;
        }
        let total_bytes = self.status().byte_length;
        let mut raw: Vec<SourceEdit> = report
            .issues
            .iter()
            .filter_map(|issue| issue.fix.as_ref())
            .filter(|fix| fix.range.start <= fix.range.end && fix.range.end <= total_bytes)
            .map(|fix| SourceEdit {
                from_byte: fix.range.start,
                to_byte: fix.range.end,
                inserted_text: fix.replacement.clone(),
            })
            .collect();
        if raw.is_empty() {
            return false;
        }
        // 同一起点优先保留有范围的替换（如 MD004 统一列表符），避免与同起点的零宽插入冲突。
        raw.sort_by_key(|edit| (edit.from_byte, std::cmp::Reverse(edit.to_byte)));
        let mut edits: Vec<SourceEdit> = Vec::with_capacity(raw.len());
        for edit in raw {
            if let Some(prev) = edits.last() {
                // 会话事务要求各补丁起点严格递增且区间不重叠。
                if edit.from_byte < prev.to_byte || edit.from_byte == prev.from_byte {
                    continue;
                }
            }
            edits.push(edit);
        }
        if edits.is_empty() || !self.ready_for_session_action(cx) {
            return false;
        }
        let selection_before = self.selection(cx);
        let selection_after = DocumentSelection {
            anchor_byte: adjust_offset(selection_before.anchor_byte, &edits),
            head_byte: adjust_offset(selection_before.head_byte, &edits),
        };
        self.submit_lint_edits(report.revision, edits, selection_before, selection_after, cx);
        true
    }
    pub(crate) fn ignore_lint_issue_on_line(
        &mut self,
        report: &Arc<Report>,
        index: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editing_locked() || !self.validate_report(report, cx) {
            return false;
        }
        let Some(issue) = report.issues.get(index) else {
            return false;
        };
        let rule = issue.rule;
        let byte = issue.range.start;
        let total_bytes = self.status().byte_length;
        if !self.ready_for_session_action(cx) {
            return false;
        }
        let revision = report.revision;
        let selection_before = self.selection(cx);
        let request = self.begin_session_action(cx);
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            request.check()?;
            let (line_start, eol) = find_line_start_and_eol(&port, revision, byte, total_bytes)?;
            let directive = format!("<!-- markdownlint-disable-next-line MD{rule:03} -->{eol}");
            let edits = vec![SourceEdit {
                from_byte: line_start,
                to_byte: line_start,
                inserted_text: directive,
            }];
            let selection_after = DocumentSelection {
                anchor_byte: adjust_offset(selection_before.anchor_byte, &edits),
                head_byte: adjust_offset(selection_before.head_byte, &edits),
            };
            let operation = format!(
                "lint-ignore-{}-{}",
                port.document_id,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            );
            let tx = DocumentTransaction {
                base_revision: revision,
                operation_id: operation.clone(),
                history_group_id: operation,
                edits,
                selection_before,
                selection_after,
                template_update: None,
            };
            let next_rev = port.submit(tx)?;
            let loaded = port.load_group(next_rev, selection_after.head_byte, None, &request)?;
            Ok::<_, ControlError>((loaded, selection_after))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                host.navigating = false;
                if let Err(error) = result.and_then(|(loaded, sel)| host.install(loaded, Some(sel), cx)) {
                    host.action_failed(error, cx);
                } else {
                    host.sync_lint(cx);
                }
                cx.notify();
            });
        })
        .detach();
        true
    }
    fn submit_lint_edits(
        &mut self,
        revision: u64,
        edits: Vec<SourceEdit>,
        selection_before: DocumentSelection,
        selection_after: DocumentSelection,
        cx: &mut Context<Self>,
    ) {
        let request = self.begin_session_action(cx);
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            request.check()?;
            let operation = format!(
                "lint-fix-{}-{}",
                port.document_id,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            );
            let tx = DocumentTransaction {
                base_revision: revision,
                operation_id: operation.clone(),
                history_group_id: operation,
                edits,
                selection_before,
                selection_after,
                template_update: None,
            };
            let next_rev = port.submit(tx)?;
            let loaded = port.load_group(next_rev, selection_after.head_byte, None, &request)?;
            Ok::<_, ControlError>((loaded, selection_after))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                host.navigating = false;
                if let Err(error) = result.and_then(|(loaded, sel)| host.install(loaded, Some(sel), cx)) {
                    host.action_failed(error, cx);
                } else {
                    host.sync_lint(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn reveal_byte(&mut self, byte: u64, cx: &mut Context<Self>) -> bool {
        if self.hidden || self.closed || self.ready(cx).is_err() || !self.ready_for_session_action(cx) {
            return false;
        }
        let revision = self.status().revision;
        let clamped = byte.min(self.status().byte_length);
        let selection = DocumentSelection::caret(clamped);
        let request = self.begin_session_action(cx);
        let port = self.port.clone();
        let task = cx
            .background_executor()
            .spawn(async move { port.load_group(revision, clamped, None, &request) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                host.navigating = false;
                if host.closed || host.hidden || host.status().revision != revision {
                    return;
                }
                match result.and_then(|loaded| host.install(loaded, Some(selection), cx)) {
                    Ok(()) => {
                        host.focus_pending = true;
                        host.control.update(cx, |view, cx| view.defer_navigation_caret(cx));
                    }
                    Err(error) => host.action_failed(error, cx),
                }
                cx.notify();
            });
        })
        .detach();
        true
    }

    pub(crate) fn insert_markdown_text(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        if self.editing_locked()
            || self.hidden
            || self.closed
            || self.ready(cx).is_err()
            || !self.ready_for_session_action(cx)
        {
            return false;
        }
        let revision = self.status().revision;
        let selection_before = self.selection(cx);
        let range = selection_before.range();
        let after = range.start + text.len() as u64;
        let edits = vec![SourceEdit {
            from_byte: range.start,
            to_byte: range.end,
            inserted_text: text,
        }];
        self.submit_lint_edits(
            revision,
            edits,
            selection_before,
            DocumentSelection::caret(after),
            cx,
        );
        true
    }

    pub(crate) fn replace_image_src_refs(&mut self, old_srcs: &[String], new_src: &str, cx: &mut Context<Self>) {
        if self.editing_locked()
            || self.closed
            || old_srcs.is_empty()
            || self.ready(cx).is_err()
            || !self.ready_for_session_action(cx)
        {
            return;
        }
        let revision = self.status().revision;
        let total = self.status().byte_length;
        if total == 0 || total > 8 * 1024 * 1024 {
            return;
        }
        let selection_before = self.selection(cx);
        let request = self.begin_session_action(cx);
        let port = self.port.clone();
        let mut needles: Vec<String> = old_srcs.iter().filter(|s| !s.is_empty()).cloned().collect();
        needles.sort();
        needles.dedup();
        let replacement = new_src.to_owned();
        let task = cx.background_executor().spawn(async move {
            request.check()?;
            let mut text = String::with_capacity(total.min(256 * 1024) as usize);
            let mut cursor = 0u64;
            while cursor < total {
                request.check()?;
                let end = (cursor + 64 * 1024).min(total);
                let chunk = port.read_window(revision, cursor..end)?;
                let from = (cursor - chunk.from_byte) as usize;
                let to = (end - chunk.from_byte) as usize;
                if let Some(slice) = chunk.text.get(from..to) {
                    text.push_str(slice);
                }
                cursor = end;
            }
            let mut raw_edits = Vec::new();
            for needle in &needles {
                let mut at = 0;
                while let Some(found) = text[at..].find(needle.as_str()) {
                    let start = at + found;
                    let end = start + needle.len();
                    let prev = start.checked_sub(1).and_then(|i| text.as_bytes().get(i)).copied();
                    let next = text.as_bytes().get(end).copied();
                    // 仅替换位于 Markdown `(...)` 或 HTML `"..."`/`'...'` 属性边界内的引用。
                    let in_delim = matches!(
                        (prev, next),
                        (Some(b'('), Some(b')' | b' ' | b'\t'))
                            | (Some(b'"'), Some(b'"'))
                            | (Some(b'\''), Some(b'\''))
                            | (Some(b'<'), Some(b'>'))
                    );
                    if in_delim {
                        raw_edits.push(SourceEdit {
                            from_byte: start as u64,
                            to_byte: end as u64,
                            inserted_text: replacement.clone(),
                        });
                    }
                    at = end;
                }
            }
            raw_edits.sort_by_key(|e| (e.from_byte, std::cmp::Reverse(e.to_byte)));
            let mut edits: Vec<SourceEdit> = Vec::new();
            for edit in raw_edits {
                if let Some(prev) = edits.last()
                    && (edit.from_byte < prev.to_byte || edit.from_byte == prev.from_byte)
                {
                    continue;
                }
                edits.push(edit);
            }
            if edits.is_empty() {
                return Ok(None);
            }
            let selection_after = DocumentSelection {
                anchor_byte: adjust_offset(selection_before.anchor_byte, &edits),
                head_byte: adjust_offset(selection_before.head_byte, &edits),
            };
            let operation = format!(
                "image-rename-{}-{}",
                port.document_id,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            );
            let tx = DocumentTransaction {
                base_revision: revision,
                operation_id: operation.clone(),
                history_group_id: operation,
                edits,
                selection_before,
                selection_after,
                template_update: None,
            };
            let next_rev = port.submit(tx)?;
            let loaded = port.load_group(next_rev, selection_after.head_byte, None, &request)?;
            Ok::<_, ControlError>(Some((loaded, selection_after)))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                host.navigating = false;
                match result {
                    Ok(Some((loaded, sel))) => {
                        if let Err(err) = host.install(loaded, Some(sel), cx) {
                            host.action_failed(err, cx);
                        }
                    }
                    Ok(None) => {
                        host.control.update(cx, |v, _| v.host.set_readonly(false));
                        host.schedule_viewport(16, cx);
                    }
                    Err(err) => host.action_failed(err, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
