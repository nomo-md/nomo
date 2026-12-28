//! 视图交互保护不等于文档历史；宿主仍决定何时回收窗口。
use super::parse::ParsedWindow;
use super::protocol::{ControlError, Presentation};
use std::ops::Range;

#[derive(Default)]
pub struct EditorInteraction {
    pub(crate) table_widths: std::cell::RefCell<super::table_widths::TableWidths>,
    pub composing: bool,
    pub(super) marked: Option<Range<usize>>,
    pub dragging: bool,
    pub(super) table_drag: Option<Range<usize>>,
    pub draft: bool,
    /// 全局源码锚点上的临时展开状态，不改写 Details 的默认 open 属性。
    pub details_open: std::collections::BTreeMap<u64, bool>,
    pub horizontal_offsets: std::collections::BTreeMap<u64, f32>,
    /// 当前驻留代码块的横纵滚动位置；随源码锚点重基、删除和窗口回收清理。
    pub code_offsets: std::collections::BTreeMap<u64, (f32, f32)>,
    /// 当前片段的会话换行状态投影，不持有正文。
    pub code_wrapped: std::collections::BTreeSet<u64>,
    revealed: Vec<Range<usize>>,
    composition_anchor: Option<usize>,
}
impl EditorInteraction {
    pub(super) fn map_code_offsets(&mut self, edits: &[super::protocol::SourceEdit]) {
        self.code_wrapped = std::mem::take(&mut self.code_wrapped).into_iter()
            .filter(|at| !edits.iter().any(|edit| edit.from_byte <= *at && *at < edit.to_byte))
            .map(|at| super::commands::map_selection(super::protocol::DocumentSelection::caret(at), edits).head_byte).collect();
        self.code_offsets = std::mem::take(&mut self.code_offsets).into_iter()
            .filter(|(at, _)| !edits.iter().any(|edit| edit.from_byte < *at && *at < edit.to_byte))
            .map(|(at, value)| {
                let before: Vec<_> = edits.iter().filter(|edit| edit.to_byte <= at && edit.from_byte < at).cloned().collect();
                (super::commands::map_selection(super::protocol::DocumentSelection::caret(at), &before).head_byte, value)
            }).collect();
    }
    pub fn protected(&self) -> bool {
        self.composing || self.dragging || self.draft
    }
    pub fn begin_composition(&mut self, at: usize) {
        self.composing = true;
        self.composition_anchor.get_or_insert(at);
    }
    /// 空组字串表示取消或上屏后的收尾，不能留下占用旧光标位置的空标记。
    pub fn mark_text(&mut self, range: Range<usize>) {
        if range.is_empty() {
            self.end_composition();
        } else {
            self.begin_composition(range.start);
            self.marked = Some(range);
        }
    }
    pub fn end_composition(&mut self) {
        if self.marked.is_some() { self.table_widths.get_mut().end_preedit(); }
        self.composing = false;
        self.marked = None;
        self.composition_anchor = None;
        self.revealed.clear();
    }
    pub(super) fn begin_table_drag(&mut self, parsed: &ParsedWindow, at: usize) {
        if self.table_drag.is_none() {
            self.table_drag = parsed.html_tables.iter().map(|table| &table.source)
                .chain(parsed.nodes.iter().filter(|node| node.kind == "table").map(|node| &node.source))
                .find(|range| range.start <= at && at <= range.end).cloned();
        }
    }
    pub fn markers(&mut self, parsed: &ParsedWindow, selection: Range<usize>) -> &[Range<usize>] {
        let selection = self.composition_anchor.map_or(selection, |at| at..at);
        // 表格拖选中保留起点表格已展开的标记，避免行高收缩使下一次鼠标命中跳动。
        // 正文及其他表格仍随实际选区收起，组字保留原来的标记保护。
        if !self.composing {
            if self.dragging && let Some(table) = &self.table_drag {
                self.revealed.retain(|marker| table.start <= marker.start && marker.end <= table.end);
            } else {
                self.revealed.clear();
            }
        }
        self.revealed.extend(parsed.markers_for(&selection));
        self.revealed.sort_unstable_by_key(|r| (r.start, r.end));
        self.revealed.dedup();
        &self.revealed
    }
    pub fn prepare_detach(
        &self,
        pending: usize,
        presentation: Presentation,
    ) -> Result<(), ControlError> {
        if presentation == Presentation::Detached {
            return Ok(());
        }
        if self.protected() || pending > 0 || presentation == Presentation::Failed {
            Err(ControlError::Busy)
        } else {
            Ok(())
        }
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_ime_preedit_releases_selection_after_commit_cancel_and_retype() {
        use crate::nomo_mark::{commands::{self, EditIntent}, host::WindowHostAdapter, protocol::*};
        let mut host = WindowHostAdapter::new(DocumentWindow {
            document_id: "ime".into(), revision: 1, from_byte: 100, to_byte: 106,
            text: "你好".into(), inline_templates: Vec::new(),
        }, "input", 0, WindowContext::Complete).unwrap();
        host.mark_layout_ready(LayoutStamp {
            identity: host.parsed.identity.clone(), width: 600.0,
            font_generation: 0, resource_generation: 0, zoom: 1.0,
        }, 24.0).unwrap();
        host.selection = DocumentSelection::caret(106);
        // RESULTSTR 已上屏，随后 COMPSTR 为空；两者都必须释放组字保护。
        host.interaction.mark_text(0..5);
        host.interaction.end_composition();
        host.interaction.mark_text(6..6);
        assert_eq!(host.interaction.marked, None);
        assert!(host.interaction.prepare_detach(0, Presentation::Editable).is_ok());

        let edit = commands::apply(&host.parsed, host.selection, EditIntent::Backspace).unwrap();
        host.queue_edit(edit.edits, edit.selection, "delete").unwrap();
        assert_eq!(&*host.parsed.source, "你");
        let selected = crate::nomo_mark::mapping::local_range(
            &host.parsed.source, 100, host.selection.range(),
        ).unwrap();
        let range = host.interaction.marked.clone().unwrap_or(selected);
        assert_eq!(range, 3..3);
        host.queue_edit(vec![SourceEdit {
            from_byte: 100 + range.start as u64, to_byte: 100 + range.end as u64,
            inserted_text: "h".into(),
        }], DocumentSelection::caret(104), "typing").unwrap();
        host.interaction.mark_text(3..4);
        assert_eq!(&*host.parsed.source, "你h");
        assert!(host.interaction.protected());

        // 取消这次组字后再在新位置输入，不能复用第一次的锚点和范围。
        host.queue_edit(vec![SourceEdit { from_byte: 103, to_byte: 104, inserted_text: String::new() }],
            DocumentSelection::caret(103), "typing").unwrap();
        host.interaction.mark_text(3..3);
        assert!(!host.interaction.protected());
        assert_eq!(host.interaction.marked, None);
        assert_eq!(host.interaction.composition_anchor, None);
        host.interaction.mark_text(0..1);
        assert_eq!(host.interaction.composition_anchor, Some(0));
        host.interaction.end_composition();
        assert_eq!(host.interaction.marked, None);
    }
    #[test]
    fn drag_markers_follow_both_edges_without_releasing_the_mouse() {
        let parsed = crate::nomo_mark::parse::fixture("字 **甲** 和 [乙](url) 尾");
        let source = &parsed.source;
        let bold = source.find("**").unwrap();
        let link = source.find('[').unwrap();
        let end = source.find(')').unwrap() + 1;
        let mut state = EditorInteraction::default();
        state.dragging = true;
        let markers = |state: &mut EditorInteraction, range| {
            state.markers(&parsed, range).iter().map(|r| &source[r.clone()]).collect::<Vec<_>>()
        };
        assert_eq!(markers(&mut state, 0..end), ["**", "**", "[", "](url)"]);
        assert_eq!(markers(&mut state, 0..link), ["**", "**"]);
        assert!(markers(&mut state, 0..bold).is_empty());
        assert_eq!(markers(&mut state, bold..source.len()), ["**", "**", "[", "](url)"]);
        assert_eq!(markers(&mut state, link..source.len()), ["[", "](url)"]);
        assert!(markers(&mut state, end..source.len()).is_empty());
        assert_eq!(markers(&mut state, link..end), ["[", "](url)"]);
        assert!(state.protected());
    }
    #[test]
    fn table_drag_retains_markers_until_release() {
        let parsed = crate::nomo_mark::parse::fixture(
            "**outside**\n\n| File | Note |\n| --- | --- |\n| [first](long/path/first.md) | A |\n| [second](long/path/second.md) | B |\n",
        );
        let source = &parsed.source;
        let first = source.find("[first]").unwrap();
        let second = source.find("[second]").unwrap();
        let first_end = first + "[first](long/path/first.md)".len();
        let second_end = second + "[second](long/path/second.md)".len();
        let mut state = EditorInteraction::default();
        state.dragging = true;
        state.begin_table_drag(&parsed, second);
        let markers = |state: &mut EditorInteraction, range| {
            state.markers(&parsed, range).iter().map(|r| &source[r.clone()]).collect::<Vec<_>>()
        };
        assert_eq!(markers(&mut state, second..second_end), ["[", "](long/path/second.md)"]);
        let both = ["[", "](long/path/first.md)", "[", "](long/path/second.md)"];
        assert_eq!(markers(&mut state, first..second_end), both);
        for _ in 0..5 {
            assert_eq!(markers(&mut state, second..second_end), both);
            assert_eq!(markers(&mut state, first..second_end), both);
        }
        // 跨出表格时，正文标记仍随选区实时收起。
        assert_eq!(markers(&mut state, 0..first_end), ["**", "**", "[", "](long/path/first.md)", "[", "](long/path/second.md)"]);
        assert_eq!(markers(&mut state, first..first_end), both);
        state.dragging = false;
        state.table_drag = None;
        assert_eq!(markers(&mut state, second..second_end), ["[", "](long/path/second.md)"]);
    }

    #[test]
    fn drag_and_composition_pin_window_and_ime_keeps_its_markers() {
        let parsed = crate::nomo_mark::parse::fixture("**甲** *乙*");
        let mut state = EditorInteraction::default();
        state.dragging = true;
        assert_eq!(
            state.prepare_detach(0, Presentation::Editable),
            Err(ControlError::Busy)
        );
        state.dragging = false;
        state.begin_composition(2);
        assert_eq!(state.markers(&parsed, 2..2), &[0..2, 5..7]);
        assert_eq!(state.markers(&parsed, 9..9), &[0..2, 5..7]);
        assert_eq!(
            state.prepare_detach(0, Presentation::Editable),
            Err(ControlError::Busy)
        );
        state.end_composition();
        assert_eq!(state.markers(&parsed, 9..9), &[8..9, 12..13]);
        assert!(state.prepare_detach(0, Presentation::Editable).is_ok());
    }
}
