//! 键盘边界查询只使用当前片段，跨窗口时由宿主读取有界上下文。
use super::{native_port::NativeWindowPort, protocol::{ControlError, DocumentSelection}, session_window::WindowRequest};
use crate::text_boundary;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorUnit { Grapheme, Word, Line }

pub fn boundary(text: &str, at: usize, unit: CursorUnit, forward: bool) -> usize {
    match (unit, forward) {
        (CursorUnit::Grapheme, true) => text_boundary::next(text, at),
        (CursorUnit::Grapheme, false) => text_boundary::previous(text, at),
        (CursorUnit::Word, _) => text_boundary::word_edge(text, at, forward),
        (CursorUnit::Line, true) => text[at..].find(['\r', '\n']).map_or(text.len(), |offset| at + offset),
        (CursorUnit::Line, false) => text[..at].rfind('\n').map_or(0, |at| at + 1),
    }
}

impl NativeWindowPort {
    /// 只读取紧邻选区的有界片段，直到触及完整逻辑行的边界。
    pub(crate) fn complete_logical_line(&self, revision: u64, mut selection: DocumentSelection,
        before: bool, after: bool, include_ending: bool, request: &WindowRequest) -> Result<DocumentSelection, ControlError> {
        request.check()?;
        let status = self.status()?;
        if status.revision != revision { return Err(ControlError::Stale); }
        let total = status.byte_length;
        let reverse = selection.anchor_byte > selection.head_byte;
        if reverse { std::mem::swap(&mut selection.anchor_byte, &mut selection.head_byte); }
        if selection.head_byte > total { return Err(ControlError::InvalidRange); }
        let limit = 64 * 1024;
        while before && selection.anchor_byte > 0 {
            request.check()?;
            let end = selection.anchor_byte;
            let window = self.read_window(revision, end.saturating_sub(limit)..end)?;
            if let Some(index) = window.text.rfind('\n') {
                selection.anchor_byte = window.from_byte + index as u64 + 1;
                break;
            }
            selection.anchor_byte = window.from_byte;
        }
        while after && selection.head_byte < total {
            request.check()?;
            let start = selection.head_byte;
            let window = self.read_window(revision, start..start.saturating_add(limit).min(total))?;
            if let Some(index) = window.text.find('\n') {
                let end = if include_ending { index + 1 } else {
                    index - usize::from(window.text[..index].ends_with('\r'))
                };
                selection.head_byte = window.from_byte + end as u64;
                break;
            }
            selection.head_byte = window.to_byte;
        }
        request.check()?;
        if reverse { std::mem::swap(&mut selection.anchor_byte, &mut selection.head_byte); }
        Ok(selection)
    }

    pub(crate) fn cursor_boundary(&self, revision: u64, at: u64, unit: CursorUnit, forward: bool, request: &WindowRequest) -> Result<u64, ControlError> {
        request.check()?;
        let status = self.status()?;
        if status.revision != revision { return Err(ControlError::Stale); }
        let total = status.byte_length;
        if at > total { return Err(ControlError::InvalidRange); }
        let limit = 64 * 1024;
        let context = if unit == CursorUnit::Word { 1024 } else { 64 };
        let range = if forward { at.saturating_sub(context)..at.saturating_add(limit).min(total) } else { at.saturating_sub(limit)..at.saturating_add(context).min(total) };
        let window = self.read_window(revision, range)?;
        let local = (at - window.from_byte) as usize;
        if !window.text.is_char_boundary(local) { return Err(ControlError::InvalidUtf8Boundary); }
        let next = boundary(&window.text, local, unit, forward);
        if (forward && next == window.text.len() && window.to_byte < total) || (!forward && next == 0 && window.from_byte > 0) {
            return Err(ControlError::NeedsContext("键盘边界超过 64 KiB 查询预算；原选区已保留".into()));
        }
        request.check()?;
        Ok(window.from_byte + next as u64)
    }
}

#[cfg(test)]
mod multi_click_tests {
    use super::*;

    #[test]
    fn selection_keyboard_unicode_edges_are_bidirectional_across_a_session_window() {
        let root = tempfile::tempdir().unwrap();
        let prefix = "abc ".repeat(20_000);
        let text = format!("{prefix}👩‍👧e\u{301}\r\n研究人工智能的发展。");
        let port = NativeWindowPort::open(root.path().into(), "word-test".into(), None, Some(text.clone())).unwrap();
        let request = WindowRequest::default();
        let mut at = prefix.len() as u64;
        for cluster in ["👩‍👧", "e\u{301}", "\r\n"] {
            let next = port.cursor_boundary(0, at, CursorUnit::Grapheme, true, &request).unwrap();
            assert_eq!(next-at, cluster.len() as u64);
            assert_eq!(port.cursor_boundary(0, next, CursorUnit::Grapheme, false, &request).unwrap(), at);
            at = next;
        }
        for term in ["研究","人工","智能"] {
            let next = port.cursor_boundary(0, at, CursorUnit::Word, true, &request).unwrap();
            assert_eq!(&text[at as usize..next as usize], term);
            assert_eq!(port.cursor_boundary(0, next, CursorUnit::Word, false, &request).unwrap(), at);
            at = next;
        }
        port.close(true).unwrap();
    }

    #[test]
    fn complete_logical_line_crosses_bounded_windows_and_preserves_crlf() {
        let root = tempfile::tempdir().unwrap();
        let text = format!("before\r\n{}\r\nafter", "中".repeat(60_000));
        let start = "before\r\n".len() as u64;
        let end = start + 180_000;
        let port = NativeWindowPort::open(root.path().join("sessions"), "line-test".into(), None, Some(text)).unwrap();
        let revision = port.status().unwrap().revision;
        let selection = DocumentSelection { anchor_byte: start + 66_000, head_byte: start + 66_003 };
        let request = WindowRequest::default();
        for (include_ending, expected_end) in [(true, end + 2), (false, end)] {
            assert_eq!(port.complete_logical_line(revision, selection, true, true, include_ending, &request).unwrap(),
                DocumentSelection { anchor_byte: start, head_byte: expected_end });
            let reversed = DocumentSelection { anchor_byte: selection.head_byte, head_byte: selection.anchor_byte };
            assert_eq!(port.complete_logical_line(revision, reversed, true, true, include_ending, &request).unwrap(),
                DocumentSelection { anchor_byte: expected_end, head_byte: start });
        }
        request.cancel();
        assert!(port.complete_logical_line(revision, selection, true, true, true, &request).is_err());
        port.close(true).unwrap();
    }
}
