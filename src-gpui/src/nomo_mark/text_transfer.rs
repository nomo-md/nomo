//! 文档内拖放。只在松手后读取选中文字，删除和插入基于同一版本、同一笔撤销。
use super::*;
use crate::nomo_mark::{
    clipboard_content, commands, mapping::local_range, parse::ParsedWindow, semantic_selection,
    session_window::WindowRequest,
};

struct Transfer {
    selection: DocumentSelection,
    revision: u64,
    at: u64,
    copy: bool,
    semantic: bool,
}

impl DocumentHost {
    pub(super) fn transfer_selection(
        &mut self,
        at: u64,
        copy: bool,
        target_start: u64,
        fraction: f32,
        cx: &mut Context<Self>,
    ) {
        let control = self.control.read(cx);
        let transfer = Transfer {
            selection: control.host.selection,
            revision: control.host.parsed.identity.revision,
            at,
            copy,
            semantic: control.effective_mode() == ViewMode::Semantic,
        };
        if !transfer.allowed()
            || control.host.editing_locked()
            || self.editing_locked()
            || !self.ready_for_session_action(cx)
        {
            return;
        }
        let request = self.begin_session_action(cx);
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            let tx = transfer.transaction(&port, &request)?;
            let after = tx.selection_after;
            let start = retained_start(&tx, target_start);
            request.check()?;
            let revision = port.submit(tx)?;
            let (loaded, groups) = port.load_edit_group(revision, start, after.head_byte, 0, &request)?;
            // 保持落点的屏幕高度。插入内容跨越多组时，仍让活动端可见。
            let anchor = (loaded.input.from_byte <= after.anchor_byte)
                .then(|| window_panes::ReadingAnchor::at_drop(after.anchor_byte, fraction, revision));
            Ok::<_, ControlError>((loaded, after, groups, anchor))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                host.navigating = false;
                let result = result.and_then(|(loaded, after, groups, anchor)| {
                    host.install_edit_group(loaded, Some(after), groups, anchor, cx)
                });
                if let Err(error) = result {
                    host.action_failed(error, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// 删除位于前面的原选区时，落点片段会前移。恰好插入在片段开头时应保留插入点左侧。
fn retained_start(tx: &DocumentTransaction, start: u64) -> u64 {
    let mapped = commands::map_selection(DocumentSelection::caret(start), &tx.edits);
    mapped.head_byte.min(tx.selection_after.anchor_byte)
}

impl Transfer {
    fn allowed(&self) -> bool {
        let range = self.selection.range();
        !range.is_empty() && (self.at < range.start || self.at > range.end)
    }

    fn transaction(
        &self,
        port: &NativeWindowPort,
        request: &WindowRequest,
    ) -> Result<DocumentTransaction, ControlError> {
        if !self.allowed() {
            return Err(ControlError::InvalidRange);
        }
        request.check()?;
        let range = self.selection.range();
        let mut cut = SourceEdit { from_byte: range.start, to_byte: range.end, inserted_text: String::new() };
        let insert = if self.semantic {
            self.semantic_edits(port, request, &mut cut)?
        } else {
            SourceEdit { from_byte: self.at, to_byte: self.at, inserted_text: port.copy_range(self.revision, range)? }
        };
        // 格式修补可能扩大删除范围，落点不能落在将要消失的标记内。
        if insert.inserted_text.is_empty()
            || insert.from_byte != insert.to_byte
            || (!self.copy && (cut.from_byte..cut.to_byte).contains(&insert.from_byte))
        {
            return Err(ControlError::InvalidRange);
        }
        let mut start = insert.from_byte;
        if !self.copy && start >= cut.to_byte {
            start = start - (cut.to_byte - cut.from_byte) + cut.inserted_text.len() as u64;
        }
        let after = DocumentSelection { anchor_byte: start, head_byte: start + insert.inserted_text.len() as u64 };
        let mut edits = vec![insert];
        if !self.copy {
            edits.push(cut);
            edits.sort_by_key(|e| e.from_byte);
        }
        let id = format!("gpui-drop-{}-{}", port.document_id, self.revision);
        Ok(DocumentTransaction {
            base_revision: self.revision,
            operation_id: id.clone(),
            history_group_id: id,
            edits,
            selection_before: self.selection,
            selection_after: after,
            template_update: None,
        })
    }

    fn semantic_edits(
        &self,
        port: &NativeWindowPort,
        request: &WindowRequest,
        cut: &mut SourceEdit,
    ) -> Result<SourceEdit, ControlError> {
        let parse = |at| {
            request.check()?;
            let w = port.load_group(self.revision, at, None, request)?;
            ParsedWindow::parse(w.input, "drop", 0, w.context)
        };
        let first = parse(cut.from_byte)?;
        let range = self.selection.range();
        let last = (range.end > first.identity.to_byte).then(|| parse(range.end)).transpose()?;
        let contains = |p: &ParsedWindow| (p.identity.from_byte..=p.identity.to_byte).contains(&self.at);
        let other;
        let dest = if contains(&first) {
            &first
        } else if let Some(p) = last.as_ref().filter(|p| contains(p)) {
            p
        } else {
            other = parse(self.at)?;
            &other
        };
        let target = (self.at - dest.identity.from_byte) as usize;
        let literal = dest.html_cell_at(target).is_some() || inside_code(dest, target);
        let text = if let Some(last) = &last {
            // 中间的完整片段按原字节搬移，不解析或挂载沿途的窗口。
            let mut text = fragment(&first, range.start..first.identity.to_byte, None, literal)?;
            if first.identity.to_byte < last.identity.from_byte {
                text.push_str(&port.copy_range(self.revision, first.identity.to_byte..last.identity.from_byte)?);
            }
            if range.end > last.identity.from_byte {
                text.push_str(&fragment(last, last.identity.from_byte..range.end, None, literal)?);
            }
            if !self.copy {
                for window in [&first, last] {
                    semantic_selection::balance_cut(window, cut, &mut DocumentSelection::caret(range.start));
                    commands::validate_html_edits(window, std::slice::from_ref(cut))?;
                }
            }
            text
        } else {
            let text = fragment(&first, range, contains(&first).then_some(target), literal)?;
            if !self.copy {
                *cut = replace(&first, self.selection, String::new())?;
            }
            text
        };
        let insert = replace(dest, DocumentSelection::caret(self.at), text)?;
        if !self.copy
            && contains(&first)
            && cut.to_byte <= first.identity.to_byte
            && (!first.html_fragments.is_empty() || !first.html_tables.is_empty())
        {
            let mut edits = [cut.clone(), insert.clone()];
            edits.sort_by_key(|e| e.from_byte);
            commands::validate_html_edits(&first, &edits)?;
        }
        Ok(insert)
    }
}

fn replace(p: &ParsedWindow, selection: DocumentSelection, text: String) -> Result<SourceEdit, ControlError> {
    let mut result = commands::apply_semantic(p, selection, EditIntent::Replace(text))?;
    if result.template_update.is_some() || result.edits.len() != 1 {
        return Err(ControlError::InvalidRange);
    }
    Ok(result.edits.remove(0))
}

fn inside_code(p: &ParsedWindow, at: usize) -> bool {
    p.nodes.iter().any(|n| n.kind == "code" && n.source.contains(&at))
        || p.inline
            .iter()
            .any(|span| span.format == InlineFormat::Code && (span.content.start..=span.content.end).contains(&at))
}

fn is_image_source(p: &ParsedWindow, r: &std::ops::Range<usize>) -> bool {
    if crate::nomo_mark::image_properties::image_range_at(p, r.start).is_some_and(|img| {
        img == *r || crate::nomo_mark::image_properties::alignment_wrapper(p, &img).is_some_and(|wrap| wrap == *r)
    }) {
        return true;
    }
    p.source.get(r.clone()).is_some_and(|raw| {
        raw.starts_with("<p ") || raw.starts_with("<div ")
    }) && p.html_fragments.iter().any(|fragment| {
        fragment.source == *r
            && fragment.cells.len() == 1
            && fragment.cells[0].runs.len() == 1
            && matches!(fragment.cells[0].runs[0].atom, Some(crate::nomo_mark::html_table::InlineAtom::Image { .. }))
    })
}

fn fragment(
    p: &ParsedWindow,
    range: std::ops::Range<u64>,
    same: Option<usize>,
    literal: bool,
) -> Result<String, ControlError> {
    let r = local_range(&p.source, p.identity.from_byte, range)?;
    if inside_code(p, r.start) && inside_code(p, r.end) && !p.source[r.clone()].contains('\n') {
        if crate::nomo_mark::table_inline::in_code_span(p, &r) {
            return Ok(crate::nomo_mark::table_inline::code_text(p, r).into_owned());
        }
        return Ok(p.source[r].to_owned());
    }
    if !literal && is_image_source(p, &r) {
        return Ok(p.source[r].to_owned());
    }
    if literal || p.html_cell_at(r.start).is_some() {
        return clipboard_content::plain(p, &r);
    }
    // 同一格式内调整词序不额外包裹第二对星号或链接。
    if let Some(at) = same
        && p.inline.iter().all(|s| {
            let in_span = |i| (s.content.start..=s.content.end).contains(&i);
            (!in_span(r.start) && !in_span(r.end)) || (in_span(r.start) && in_span(r.end) && in_span(at))
        })
    {
        return Ok(p.source[r].to_owned());
    }
    let raw = &p.source[r.clone()];
    let trimmed = raw.trim_matches([' ', '\t']);
    if !trimmed.is_empty()
        && raw.len() != trimmed.len()
        && p.inline.iter().any(|s| {
            s.content.start <= r.start
                && r.end <= s.content.end
                && p.source[s.open.clone()].starts_with(['*', '_', '~'])
        })
    {
        let before = raw.len() - raw.trim_start_matches([' ', '\t']).len();
        let inner = r.start + before..r.start + before + trimmed.len();
        let text = clipboard_content::selected(p, inner, CopyFormat::MarkdownOnly)?.text;
        return Ok(format!("{}{text}{}", &raw[..before], &raw[before + trimmed.len()..]));
    }
    Ok(clipboard_content::selected(p, r, CopyFormat::MarkdownOnly)?.text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(source: &str, chosen: &str, at: usize, semantic: bool, copy: bool, expected: &str, moved: &str) {
        let dir = tempfile::tempdir().unwrap();
        let port = NativeWindowPort::open(dir.path().into(), "transfer".into(), None, Some(source.to_owned())).unwrap();
        let start = source.find(chosen).unwrap() as u64;
        let selection = DocumentSelection { anchor_byte: start + chosen.len() as u64, head_byte: start };
        let transfer = Transfer { selection, revision: 0, at: at as u64, copy, semantic };
        let request = WindowRequest::default();
        let tx = transfer.transaction(&port, &request).unwrap();
        assert_eq!(tx.edits.len(), if copy { 1 } else { 2 });
        let after = tx.selection_after;
        let revision = port.submit(tx).unwrap();
        assert_eq!(port.status().unwrap().byte_length, expected.len() as u64);
        assert_eq!(port.copy_range(revision, 0..expected.len() as u64).unwrap(), expected);
        assert_eq!(port.copy_range(revision, after.range()).unwrap(), moved);
        assert!(transfer.transaction(&port, &request).is_err());
        let (rev, restored) = port.history(revision, false).unwrap();
        assert_eq!(restored, Some(selection));
        assert_eq!(port.copy_range(rev, 0..source.len() as u64).unwrap(), source);
        let (rev, restored) = port.history(rev, true).unwrap();
        assert_eq!(restored, Some(after));
        assert_eq!(port.copy_range(rev, 0..expected.len() as u64).unwrap(), expected);
    }

    #[test]
    fn table_code_pipe_drag_preserves_literal_text_inside_and_outside_tables() {
        let source = "| A |\n| --- |\n| `a\\|b` |\n\n`xy`";
        run(source, r"\|", source.find("xy").unwrap() + 1, true, false,
            "| A |\n| --- |\n| `ab` |\n\n`x|y`", "|");
        run(source, r"\|", source.find("a\\").unwrap(), true, true,
            "| A |\n| --- |\n| `\\|a\\|b` |\n\n`xy`", r"\|");
        let source = "| A |\n| --- |\n| `a\\\\|b` |";
        run(source, r"\\|", source.find("a\\").unwrap(), true, true,
            "| A |\n| --- |\n| `\\\\|a\\\\|b` |", r"\\|");
    }

    #[test]
    fn transfer_text_in_either_direction_is_one_undo_and_keeps_unicode() {
        for semantic in [false, true] {
            let source = "甲 👨‍👩‍👧‍👦 中 e\u{301}尾";
            run(source, "👨‍👩‍👧‍👦 ", source.len(), semantic, false, "甲 中 e\u{301}尾👨‍👩‍👧‍👦 ", "👨‍👩‍👧‍👦 ");
            run(source, "e\u{301}", 0, semantic, false, "e\u{301}甲 👨‍👩‍👧‍👦 中 尾", "e\u{301}");
            run(source, "中 ", 0, semantic, true, "中 甲 👨‍👩‍👧‍👦 中 e\u{301}尾", "中 ");
        }
    }

    #[test]
    fn transfer_keeps_format_without_duplicating_delimiters() {
        let source = "**one two** end ";
        run(source, "two", source.len(), true, false, "**one**  end **two**", "**two**");
        run(source, "one", source.len(), true, false, " **two** end **one**", "**one**");
        run(source, "one ", source.len(), true, false, "**two** end **one** ", "**one** ");
        run(source, "one two", source.len(), true, false, " end **one two**", "**one two**");
        run(source, "two", 2, true, true, "**twoone two** end ", "two");
        run(source, "two", source.len(), false, false, "**one ** end two", "two");
        let source = "[链接](url) end ";
        run(source, "链接", source.len(), true, false, " end [链接](url)", "[链接](url)");
    }

    #[test]
    fn transfer_across_fragments_reuses_one_snapshot() {
        let many = "more\n\n".repeat(130);
        let selected = format!("alpha\n\n{many}beta");
        let source = format!("left {selected} end ");
        let expected = format!("left  end {selected}");
        run(&source, &selected, source.len(), true, false, &expected, &selected);
        let source = format!("left **alpha**\n\n{many}end ");
        let expected = format!("left \n\n{many}end **alpha**");
        run(&source, "alpha", source.len(), true, false, &expected, "**alpha**");
    }

    #[test]
    fn drop_keeps_the_visible_rows_before_the_target_even_after_a_cut_in_a_previous_group() {
        let source = (1..=70).map(|i| format!("Row {i:02} alpha beta gamma\n\n")).collect::<String>();
        let split = source.find("Row 65").unwrap() as u64;
        for (copy, at, start, expected) in [
            (true, 73, 0, 0),
            (false, 73, 0, 0),
            (true, split, split, split),
            (false, split + 23, split, split - 5),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let port = NativeWindowPort::open(dir.path().into(), "drop".into(), None, Some(source.clone())).unwrap();
            let selection = DocumentSelection { anchor_byte: 7, head_byte: 12 };
            let transfer = Transfer { selection, revision: 0, at, copy, semantic: true };
            let request = WindowRequest::default();
            let tx = transfer.transaction(&port, &request).unwrap();
            let after = tx.selection_after;
            let retained = retained_start(&tx, start);
            assert_eq!(retained, expected);
            let revision = port.submit(tx).unwrap();
            let (loaded, groups) = port.load_edit_group(revision, retained, after.head_byte, 0, &request).unwrap();
            assert_eq!(loaded.input.from_byte, expected);
            assert!(groups.iter().any(|g| g.from == expected && g.to == loaded.input.to_byte));
            assert!(loaded.input.to_byte >= after.head_byte);
            assert_eq!(port.copy_range(revision, after.range()).unwrap(), "alpha");
        }
    }

    #[test]
    fn transfer_rejects_drops_inside_or_touching_selection_and_cancelled_requests() {
        let dir = tempfile::tempdir().unwrap();
        let port = NativeWindowPort::open(dir.path().into(), "transfer".into(), None, Some("abcdef".into())).unwrap();
        let request = WindowRequest::default();
        for copy in [true, false] {
            let mut transfer = Transfer {
                selection: DocumentSelection { anchor_byte: 4, head_byte: 1 },
                revision: 0,
                at: 0,
                copy,
                semantic: true,
            };
            for at in 1..=4 {
                transfer.at = at;
                assert!(matches!(transfer.transaction(&port, &request), Err(ControlError::InvalidRange)));
            }
            transfer.at = 6;
            let cancelled = WindowRequest::default();
            cancelled.cancel();
            assert!(transfer.transaction(&port, &cancelled).is_err());
        }
        assert_eq!(port.copy_range(0, 0..6).unwrap(), "abcdef");
    }

    #[test]
    fn transfer_moves_markdown_and_html_images_with_one_undo() {
        let source = "前文 ![配图](a.png) 后文";
        run(source, "![配图](a.png)", source.len(), true, false, "前文  后文![配图](a.png)", "![配图](a.png)");
        let aligned = "<p align=\"center\"><img src=\"a.png\" width=\"50%\"></p>\n\n尾段";
        run(
            aligned,
            "<p align=\"center\"><img src=\"a.png\" width=\"50%\"></p>",
            aligned.len(),
            true,
            false,
            "\n\n尾段<p align=\"center\"><img src=\"a.png\" width=\"50%\"></p>",
            "<p align=\"center\"><img src=\"a.png\" width=\"50%\"></p>",
        );
    }
}
