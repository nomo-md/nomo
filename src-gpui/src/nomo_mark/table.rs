//! Markdown 表格的无损源码操作；转义管道与代码中的管道不会变成列边界。
use super::{
    commands::{EditResult, line_ending, map_selection},
    parse::ParsedWindow,
    protocol::*,
};
use std::ops::Range;

/// 左边填充不属于可编辑内容；完全空白的显式单元格仍使用原始起点。
pub(crate) fn cell_content_start(source: &str, range: &Range<usize>) -> usize {
    let content = source[range.clone()].trim_start_matches([' ', '\t']);
    if content.is_empty() { range.start } else { range.end - content.len() }
}

/// GFM 补出的单元格没有源码区间；同一行的多个补位以列号区分。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ImplicitCell {
    pub row_end: usize,
    pub column: usize,
}

pub(super) enum CellTarget {
    Source(usize),
    Implicit(ImplicitCell),
}

impl ImplicitCell {
    pub(crate) fn matches(range: &Range<usize>, row_end: usize) -> bool {
        range.is_empty() && range.start == row_end
    }

    pub(super) fn anchor(self, source: &str) -> usize {
        let end = &source[..self.row_end];
        end.strip_suffix("\r\n").or_else(|| end.strip_suffix('\n')).unwrap_or(end).len()
    }

    pub(super) fn replace(self, parsed: &ParsedWindow, text: &str) -> Result<EditResult, ControlError> {
        use pulldown_cmark::{Event, Tag, TagEnd};

        let source = &*parsed.source;
        let mut column = 0;
        let mut last_real = None;
        let mut in_row = false;
        let mut found = false;
        for (event, range) in &parsed.events {
            match event {
                Event::Start(Tag::TableRow) if range.end == self.row_end => in_row = true,
                Event::End(TagEnd::TableRow) if in_row => break,
                Event::Start(Tag::TableCell) if in_row => {
                    if Self::matches(range, self.row_end) {
                        if column == self.column {
                            found = true;
                            break;
                        }
                    } else {
                        last_real = Some((column, range.end));
                    }
                    column += 1;
                }
                _ => {}
            }
        }
        let (last_column, last_end) = last_real.filter(|_| found)
            .ok_or(ControlError::InvalidRange)?;
        let line_end = self.anchor(source);
        let at = source[..line_end].trim_end_matches([' ', '\t']).len();
        let closed = source.as_bytes().get(last_end) == Some(&b'|') && last_end < at;
        let mut inserted = String::new();
        if !closed {
            inserted.push_str(" |");
        }
        for _ in last_column + 1..column {
            inserted.push_str("  |");
        }
        inserted.push(' ');
        let text = if text.contains(['\r', '\n']) {
            text.replace("\r\n", "\n").replace(['\r', '\n'], "<br>")
        } else {
            text.to_owned()
        };
        let escaped = super::table_inline::markdown_input(&inserted, inserted.len(), &text);
        inserted.push_str(&escaped);
        let base = parsed.identity.from_byte + at as u64;
        let selection = DocumentSelection::caret(base + inserted.len() as u64);
        inserted.push_str(" |");
        Ok(EditResult {
            edits: vec![SourceEdit { from_byte: base, to_byte: base, inserted_text: inserted }],
            selection,
            template_update: None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct TableRow {
    pub source: Range<usize>,
    pub cells: Vec<Range<usize>>,
}
#[derive(Clone, Debug)]
pub struct Table {
    pub source: Range<usize>,
    pub rows: Vec<TableRow>,
    pub separator: TableRow,
}
#[derive(Clone, Copy, Debug)]
pub enum TableIntent {
    InsertRow { after: usize },
    InsertRowBefore { row: usize },
    DeleteRow { row: usize },
    MoveRow { from: usize, to: usize },
    InsertColumn { at: usize },
    DeleteColumn { column: usize },
    MoveColumn { from: usize, to: usize },
    Align { column: usize, alignment: Alignment },
    Resize { rows: usize, columns: usize },
    Header { enabled: bool },
}
impl TableIntent {
    pub(super) fn html(self) -> super::html_table::HtmlTableIntent {
        use super::html_table::HtmlTableIntent;
        match self {
            Self::InsertRow { after } => HtmlTableIntent::InsertRow { at: after + 1 },
            Self::InsertRowBefore { row } => HtmlTableIntent::InsertRow { at: row },
            Self::DeleteRow { row } => HtmlTableIntent::DeleteRow { row },
            Self::MoveRow { from, to } => HtmlTableIntent::MoveRow { from, to },
            Self::InsertColumn { at } => HtmlTableIntent::InsertColumn { at },
            Self::DeleteColumn { column } => HtmlTableIntent::DeleteColumn { column },
            Self::MoveColumn { from, to } => HtmlTableIntent::MoveColumn { from, to },
            Self::Align { column, alignment } => HtmlTableIntent::Align { column, alignment },
            Self::Resize { rows, columns } => HtmlTableIntent::Resize { rows, columns },
            Self::Header { enabled } => HtmlTableIntent::Header { enabled },
        }
    }
    pub(super) fn would_empty_table(self, rows: usize, columns: usize) -> bool {
        matches!(self, Self::DeleteRow { row: 0 } if rows == 1)
            || matches!(self, Self::DeleteColumn { column: 0 } if columns == 1)
    }
}
/// Tab at the end of a paged table inserts one row and its caret in the same transaction.
pub(super) fn append_slice_row(parsed: &ParsedWindow, columns: usize, end: usize) -> Result<EditResult, ControlError> {
    let source = &parsed.source;
    let slice = parsed.context.table_slice.as_ref().ok_or(ControlError::InvalidRange)?;
    if slice.continues || columns == 0 { return Err(ControlError::InvalidRange); }
    let (at, text, caret) = if slice.html {
        let at = source[..end].rmatch_indices("</").find_map(|(at, _)| {
            let tag = super::nomo_syntax::html_tag(source, at)?;
            (tag.closing && tag.name == "tbody").then_some(at)
        }).ok_or(ControlError::InvalidRange)?;
        (at, format!("<tr>{}</tr>", "<td><p></p></td>".repeat(columns)), "<tr><td><p>".len())
    } else {
        let prefix = super::table_insert::continuation_prefix(parsed, 0)?;
        let eol = if source.contains('\n') { line_ending(source, end) }
            else { line_ending(&parsed.context.table_header, 0) };
        let before = if source[..end].ends_with(['\n', '\r']) { "" } else { eol };
        let text = format!("{before}{prefix}|{}{eol}", "  |".repeat(columns));
        (end, text, before.len() + prefix.len() + 2)
    };
    let at = parsed.identity.from_byte + at as u64;
    Ok(EditResult { selection: DocumentSelection::caret(at + caret as u64), template_update: None,
        edits: vec![SourceEdit { from_byte: at, to_byte: at, inserted_text: text }] })
}

#[derive(Clone, Copy, Debug)]
pub enum Alignment {
    Left,
    Center,
    Right,
    None,
}

impl Table {
    pub fn at(parsed: &ParsedWindow, position: usize) -> Option<Self> {
        let node = parsed.nodes.iter().find(|n| {
            n.kind == "table" && n.source.start <= position && position <= n.source.end
        })?;
        let prefix = super::table_insert::continuation_prefix(parsed, node.source.start).ok()?;
        let columns = parsed.context.table_slice.as_ref().filter(|slice| slice.preceding_bytes > 0)
            .map(|_| parsed.context.table_sample_widths.len());
        let mut table = Self::from_rows(&parsed.source, node.source.clone(), &prefix, columns)?;
        if parsed.context.table_slice.as_ref().is_some_and(|s| s.column_offset.is_some()) {
            use pulldown_cmark::{Event, Tag, TagEnd};
            let row = table.rows.first_mut()?;
            row.cells.clear();
            for (event, range) in parsed.events.iter().skip_while(|(e, _)| !matches!(e, Event::Start(Tag::TableRow)))
                .take_while(|(e, _)| !matches!(e, Event::End(TagEnd::TableRow))) {
                if matches!(event, Event::Start(Tag::TableCell)) {
                    let raw = &parsed.source[range.clone()];
                    let left = raw.len() - raw.trim_start_matches([' ', '\t']).len();
                    let right = raw.trim_end_matches([' ', '\t']).len();
                    row.cells.push(range.start + left.min(right)..range.start + right);
                }
            }
        }
        Some(table)
    }
    pub(super) fn from_rows(source: &str, range: Range<usize>, prefix: &str, continuation: Option<usize>) -> Option<Self> {
        let mut offset = range.start;
        let mut rows = Vec::new();
        while offset < range.end {
            let line_end = super::nomo_syntax::line_end(&source[..range.end], offset);
            let line = &source[offset..line_end];
            let raw = line.trim_end_matches(['\r', '\n']);
            let end = offset + raw.len();
            rows.push(TableRow {
                source: offset..offset + line.len(),
                cells: cells(source, row_content_start(source, offset..end, prefix)..end),
            });
            offset += line.len();
        }
        if let Some(columns) = continuation {
            return Some(Self { source: range, rows,
                separator: TableRow { source: 0..0, cells: vec![0..0; columns] } });
        }
        if rows.len() < 2 {
            return None;
        }
        let separator = rows.remove(1);
        Some(Self {
            source: range,
            rows,
            separator,
        })
    }
    pub fn cell_at(&self, position: usize) -> Option<(usize, usize)> {
        for (row, line) in self.rows.iter().enumerate() {
            for (column, cell) in line.cells.iter().enumerate() {
                if cell.start <= position && position <= cell.end {
                    return Some((row, column));
                }
            }
        }
        None
    }
    /// 刚键入的尾空格有可见光标，但不在去除填充后的单元格范围内。
    pub(super) fn editing_cell_at(&self, parsed: &ParsedWindow, at: usize) -> Option<(usize, usize)> {
        self.cell_at(at).or_else(|| {
            let spaces = super::table_inline::trailing_cell_spaces(parsed, &(at..at))?;
            self.cell_at(spaces.start)
        })
    }
    pub(super) fn implicit_row(&self, cell: ImplicitCell) -> Option<usize> {
        self.rows.iter().position(|row| row.source.end == cell.row_end)
    }

    pub(super) fn next_cell(&self, parsed: &ParsedWindow, position: usize, implicit: Option<ImplicitCell>, backwards: bool) -> Option<CellTarget> {
        use pulldown_cmark::{Event, Tag, TagEnd};

        let table_events = parsed.events.iter().skip_while(|(event, range)| {
            !matches!(event, Event::Start(Tag::Table(_))) || range != &self.source
        }).skip(1);
        let mut row_end = None;
        let mut column = 0;
        let mut previous = None;
        let mut found = false;
        for (event, range) in table_events {
            match event {
                Event::Start(Tag::TableHead) => { row_end = None; column = 0; }
                Event::Start(Tag::TableRow) => { row_end = Some(range.end); column = 0; }
                Event::Start(Tag::TableCell) => {
                    let cell = row_end.filter(|end| ImplicitCell::matches(range, *end))
                        .map(|row_end| ImplicitCell { row_end, column });
                    let current = if let Some(cell) = cell { implicit == Some(cell) } else {
                        implicit.is_none() && range.start <= position && position <= range.end
                    };
                    let target = if let Some(cell) = cell { CellTarget::Implicit(cell) } else {
                        CellTarget::Source(cell_content_start(&parsed.source, range))
                    };
                    if found { return Some(target); }
                    if current {
                        if backwards { return previous; }
                        found = true;
                    }
                    previous = Some(target);
                    column += 1;
                }
                Event::End(TagEnd::Table) => break,
                _ => {}
            }
        }
        None
    }
    /// A complete body row can be edited using this page alone, including the
    /// first row on a continuation page. Header promotion needs its neighbor.
    pub(super) fn can_edit_slice_row(&self, parsed: &ParsedWindow, intent: TableIntent) -> bool {
        let Some(slice) = &parsed.context.table_slice else { return false; };
        if slice.html || slice.nested { return false; }
        if let TableIntent::MoveRow { from, to } = intent {
            // 页首可能是上一页的半行，页尾也可能尚有续文。两端都是完整正文行才能本页重排。
            return [from, to].into_iter().all(|row| self.can_edit_slice_row(parsed, TableIntent::InsertRowBefore { row }));
        }
        let index = match intent {
            TableIntent::InsertRow { after } => after,
            TableIntent::InsertRowBefore { row } | TableIntent::DeleteRow { row } => row,
            _ => return false,
        };
        let Some(row) = self.rows.get(index) else { return false; };
        if index == 0 && (slice.preceding_bytes == 0 || slice.column_offset.is_some()) { return false; }
        if matches!(intent, TableIntent::DeleteRow { .. }) && self.rows.len() == 1 { return false; }
        !slice.continues || parsed.source[row.source.clone()].ends_with(['\r', '\n'])
    }

    pub fn edit(
        &self,
        parsed: &ParsedWindow,
        selection: DocumentSelection,
        intent: TableIntent,
    ) -> Result<EditResult, ControlError> {
        let source = &*parsed.source;
        if parsed.context.table_slice.is_some() && !self.can_edit_slice_row(parsed, intent) {
            return Err(ControlError::NeedsContext("此表格操作需要完整的行列范围".into()));
        }
        let has_header = parsed.context.table_slice.as_ref().is_none_or(|slice| slice.preceding_bytes == 0);
        let base = parsed.identity.from_byte;
        let count = self.separator.cells.len();
        let prefix = super::table_insert::continuation_prefix(parsed, self.source.start)?;
        let edit = |range: Range<usize>, text: String| SourceEdit {
            from_byte: base + range.start as u64,
            to_byte: base + range.end as u64,
            inserted_text: text,
        };
        let mut edits = match intent {
            TableIntent::MoveRow { from, to } => {
                if from == to || from.max(to) >= self.rows.len() || (has_header && from.min(to) == 0) {
                    return Err(ControlError::InvalidRange);
                }
                let span = self.rows[from.min(to)].source.start..self.rows[from.max(to)].source.end;
                let mut text = String::with_capacity(span.len());
                let mut caret = 0;
                // 只交换行内容，列表缩进、引用前缀及每个位置原有的换行（含末行无换行）原样保留。
                let body = |row: &TableRow| {
                    let end = row.source.start + source[row.source.clone()].trim_end_matches(['\r', '\n']).len();
                    row_content_start(source, row.source.start..end, &prefix)..end
                };
                for i in from.min(to)..=from.max(to) {
                    let slot = &self.rows[i];
                    let dest = body(slot);
                    let incoming = &self.rows[moved_source(i, from, to)];
                    let content = body(incoming);
                    text.push_str(&source[slot.source.start..dest.start]);
                    if i == to {
                        let first = incoming.cells.first().ok_or(ControlError::InvalidRange)?;
                        caret = span.start + text.len() + first.start.saturating_sub(content.start);
                    }
                    text.push_str(&source[content]);
                    text.push_str(&source[dest.end..slot.source.end]);
                }
                return Ok(EditResult { edits: vec![edit(span, text)],
                    selection: DocumentSelection::caret(base + caret as u64), template_update: None });
            }
            TableIntent::MoveColumn { from, to } => {
                if from == to || from.max(to) >= count { return Err(ControlError::InvalidRange); }
                let lo = from.min(to);
                let mut edits = Vec::new();
                let mut caret = None;
                let mut growth = 0;
                // 按源顺序包含分隔行，使对齐设置随列一起移动。稀疏行只补到移动后的最后一个实格。
                for row in self.rows.iter().take(1).chain([&self.separator]).chain(self.rows.iter().skip(1)) {
                    let len = row.cells.len();
                    if lo >= len { continue; }
                    let hi = if from >= len { len } else { from.max(to) };
                    let span = row.cells[lo].start..row.cells[hi.min(len - 1)].end;
                    let suffix = &source[span.end..row.source.end];
                    let row_range = base + row.source.start as u64..base + row.source.end as u64;
                    let mut text = String::with_capacity(span.len());
                    for i in lo..=hi {
                        let j = moved_source(i, from, to);
                        let value = row.cells.get(j).map_or("", |range| &source[range.clone()]);
                        // 无外管道时，空单元格和挪到行首的列表、引用等标记需要显式边界。
                        if i == 0 && row.source != self.separator.source
                            && span.start == row_content_start(source, row.source.clone(), &prefix)
                            && needs_leading_pipe(value) {
                            text.push('|');
                        }
                        if i == to && (caret.is_none() || row_range.contains(&selection.head_byte)) {
                            caret = Some(span.start + growth + text.len());
                        }
                        // 原来的填充与分隔符留在原位，只移动实际内容。
                        let gap = if i == hi { suffix }
                            else if i + 1 < len { &source[row.cells[i].end..row.cells[i + 1].start] }
                            else { " | " };
                        text.push_str(value);
                        if gap.starts_with('|') && value.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1 {
                            text.push(' ');
                        }
                        if i < hi { text.push_str(gap); }
                        else if value.is_empty() && suffix.trim().is_empty() { text.push('|'); }
                    }
                    if source[span.clone()] != text {
                        growth += text.len() - span.len();
                        if growth > super::host::MAX_WINDOW_BYTES {
                            return Err(ControlError::NeedsContext("移动列需补齐的空单元格超过局部编辑预算".into()));
                        }
                        edits.push(edit(span, text));
                    }
                }
                return Ok(EditResult { edits,
                    selection: DocumentSelection::caret(base + caret.ok_or(ControlError::InvalidRange)? as u64), template_update: None });
            }
            TableIntent::InsertRowBefore { row } => {
                let target = self.rows.get(row).ok_or(ControlError::InvalidRange)?;
                let eol = line_ending(source, target.source.start);
                let empty = format!("|{}{eol}", "  |".repeat(count));
                if row == 0 && has_header {
                    vec![edit(target.source.start..self.separator.source.end,
                        format!("{empty}{}{prefix}{}", &source[self.separator.source.clone()], &source[target.source.clone()]))]
                } else { vec![edit(target.source.start..target.source.start, format!("{prefix}{empty}"))] }
            }
            TableIntent::InsertRow { after } => {
                let row = self.rows.get(after).ok_or(ControlError::InvalidRange)?;
                let at = if after == 0 && has_header {
                    self.separator.source.end
                } else {
                    row.source.end
                };
                let eol = line_ending(source, at.min(source.len()));
                let mut text = format!("{prefix}|{}{}", "  |".repeat(count), eol);
                if at > 0 && !source[..at].ends_with(['\r', '\n']) {
                    text.insert_str(0, eol);
                }
                vec![edit(at..at, text)]
            }
            TableIntent::DeleteRow { row } => {
                let removed = self.rows.get(row).ok_or(ControlError::InvalidRange)?;
                // 优先留在下一行的同一列，删除末行则回到上一行。
                let column = self.editing_cell_at(parsed, selection.head_byte.saturating_sub(base) as usize)
                    .filter(|(current, _)| *current == row).map_or(0, |(_, column)| column);
                let target = self.rows.get(row + 1).or_else(|| row.checked_sub(1).and_then(|i| self.rows.get(i)))
                    .ok_or(ControlError::InvalidRange)?;
                let cell = target.cells.get(column).or_else(|| target.cells.last()).ok_or(ControlError::InvalidRange)?;
                if row == 0 && has_header {
                    if target.cells.len() != count {
                        return Err(ControlError::Unsupported("下一行与表头列数不一致，无法直接提升为表头。".into()));
                    }
                    let start = row_content_start(source, target.source.clone(), &prefix);
                    let line = &source[start..target.source.end];
                    let body = line.trim_end_matches(['\r', '\n']);
                    // 表头与分隔行之间始终有换行，原末行是否换行保持不变。
                    let separator = source[self.separator.source.clone()].trim_end_matches(['\r', '\n']);
                    let text = format!("{body}{}{separator}{}", line_ending(source, removed.source.start), &line[body.len()..]);
                    return Ok(EditResult {
                        template_update: None,
                        edits: vec![edit(removed.source.start..target.source.end, text)],
                        selection: DocumentSelection::caret(base + (removed.source.start + cell.start.saturating_sub(start)) as u64),
                    });
                }
                let edits = vec![edit(removed.source.clone(), String::new())];
                let selection = map_selection(DocumentSelection::caret(base + cell.start as u64), &edits);
                return Ok(EditResult { edits, selection, template_update: None });
            }
            TableIntent::InsertColumn { at } => {
                if at > count {
                    return Err(ControlError::InvalidRange);
                }
                let mut edits = Vec::new();
                for (row, separator) in self
                    .rows
                    .iter()
                    .map(|r| (r, false))
                    .chain(std::iter::once((&self.separator, true)))
                {
                    if row.cells.len() != count {
                        return Err(ControlError::NeedsContext(
                            "不规则表格需要明确补齐列的编辑意图".into(),
                        ));
                    }
                    let text = if separator { " --- " } else { "  " };
                    let point = if at < count {
                        raw_cell_start(source, row, at)
                    } else {
                        raw_cell_end(source, row, count - 1)
                    };
                    let inserted = if at < count {
                        format!("{text}|")
                    } else {
                        format!("|{text}")
                    };
                    edits.push(edit(point..point, inserted));
                }
                edits
            }
            TableIntent::DeleteColumn { column } => {
                if count <= 1 || column >= count {
                    return Err(ControlError::InvalidRange);
                }
                let mut edits = Vec::new();
                for row in self.rows.iter().chain(std::iter::once(&self.separator)) {
                    if row.cells.len() != count {
                        return Err(ControlError::NeedsContext(
                            "不规则表格无法确定列边界".into(),
                        ));
                    }
                    let start = raw_cell_start(source, row, column);
                    let end = raw_cell_end(source, row, column);
                    let range = if column + 1 < count {
                        start..end + 1
                    } else {
                        start - 1..end
                    };
                    edits.push(edit(range, String::new()));
                }
                edits
            }
            TableIntent::Align { column, alignment } => {
                let range = self
                    .separator
                    .cells
                    .get(column)
                    .ok_or(ControlError::InvalidRange)?
                    .clone();
                vec![edit(
                    range,
                    match alignment {
                        Alignment::Left => ":---",
                        Alignment::Center => ":---:",
                        Alignment::Right => "---:",
                        Alignment::None => "---",
                    }
                    .into(),
                )]
            }
            TableIntent::Resize { rows, columns } => {
                if rows == 0 || columns == 0 {
                    return Err(ControlError::InvalidRange);
                }
                rows.checked_mul(columns)
                    .ok_or(ControlError::InvalidRange)?;
                let mut edits = Vec::new();
                for row in self
                    .rows
                    .iter()
                    .take(rows)
                    .chain(std::iter::once(&self.separator))
                {
                    if row.cells.len() != count {
                        return Err(ControlError::NeedsContext(
                            "不规则表格需要先确定列边界".into(),
                        ));
                    }
                    if columns < count {
                        let from = raw_cell_end(source, row, columns - 1);
                        let to = raw_cell_end(source, row, count - 1);
                        edits.push(edit(from..to, String::new()));
                    } else if columns > count {
                        let at = raw_cell_end(source, row, count - 1);
                        let value = if row.source == self.separator.source {
                            "| --- "
                        } else {
                            "|  "
                        };
                        edits.push(edit(at..at, value.repeat(columns - count)));
                    }
                }
                if rows < self.rows.len() {
                    edits.push(edit(
                        self.rows[rows].source.start..self.source.end,
                        String::new(),
                    ));
                } else if rows > self.rows.len() {
                    let at = self.source.end;
                    let eol = line_ending(source, at);
                    let before = if at > 0 && !source[..at].ends_with(['\r', '\n']) {
                        eol
                    } else {
                        ""
                    };
                    let row = format!("{prefix}|{}{eol}", "  |".repeat(columns));
                    edits.push(edit(
                        at..at,
                        format!("{before}{}", row.repeat(rows - self.rows.len())),
                    ));
                }
                edits
            }
            TableIntent::Header { enabled } => {
                if enabled {
                    return Ok(EditResult {
                        template_update: None,
                        edits: Vec::new(),
                        selection,
                    });
                }
                let mut text = String::from("<table data-nomo-table=\"semantic\"><tbody>");
                let mut event_cursor = 0;
                for row in &self.rows {
                    text.push_str("<tr>");
                    for (column, cell) in row.cells.iter().enumerate() {
                        let separator = &source[self
                            .separator
                            .cells
                            .get(column)
                            .ok_or(ControlError::InvalidRange)?
                            .clone()];
                        let alignment = if separator.starts_with(':') && separator.ends_with(':') {
                            " data-align=\"center\""
                        } else if separator.starts_with(':') {
                            " data-align=\"left\""
                        } else if separator.ends_with(':') {
                            " data-align=\"right\""
                        } else {
                            ""
                        };
                        text.push_str(&format!("<td{alignment}><p>"));
                        text.push_str(&cell_html(parsed, cell.clone(), &mut event_cursor)?);
                        text.push_str("</p></td>");
                    }
                    text.push_str("</tr>");
                }
                text.push_str("</tbody></table>");
                let caret = super::html_table::HtmlTable::parse(&text, 0..text.len())
                    .and_then(|table| {
                        table
                            .cells
                            .first()
                            .and_then(|cell| cell.runs.first())
                            .map(|run| run.source.start)
                    })
                    .ok_or(ControlError::InvalidRange)?;
                // GFM 节点范围包含最后一行换行。转换为单行 HTML 后仍需保留它，
                // 否则相邻代码块会被 HTML 块吞入，破坏未修改区域的语义。
                let raw = &source[self.source.clone()];
                text.push_str(&raw[raw.trim_end_matches(['\r', '\n']).len()..]);
                return Ok(EditResult {
                    template_update: None,
                    edits: vec![edit(self.source.clone(), text)],
                    selection: DocumentSelection::caret(
                        base + self.source.start as u64 + caret as u64,
                    ),
                });
            }
        };
        edits.sort_by_key(|edit| edit.from_byte);
        Ok(EditResult {
            template_update: None,
            selection: map_selection(selection, &edits),
            edits,
        })
    }
}
/// `to` 是松手后所在的索引。只在起止位置之间调用，其余槽位不变。
pub(super) fn moved_source(slot: usize, from: usize, to: usize) -> usize {
    if slot == to { from } else if from < to { slot + 1 } else { slot - 1 }
}
fn needs_leading_pipe(text: &str) -> bool {
    let marker_end = |tail: &str| tail.is_empty() || tail.starts_with([' ', '\t']);
    if text.is_empty() || text.starts_with(['>', '<']) || text.starts_with("```")
        || text.starts_with("~~~") || text.starts_with("$$") || text.starts_with('[') && text.contains("]:") {
        return true;
    }
    if text.starts_with(['+', '-', '*']) { return marker_end(&text[1..]); }
    if text.starts_with('#') { return marker_end(text.trim_start_matches('#')); }
    let rest = text.trim_start_matches(|ch: char| ch.is_ascii_digit());
    rest.len() < text.len() && rest.starts_with(['.', ')']) && marker_end(&rest[1..])
}
fn cell_html(parsed: &ParsedWindow, cell: Range<usize>, cursor: &mut usize) -> Result<String, ControlError> {
    use super::{html_table::{self, InlineAtom}, table_inline};
    use pulldown_cmark::{Event, Tag, TagEnd};
    if parsed.context.reference_pending(&cell) {
        return Err(ControlError::NeedsContext("引用目标仍在准备，暂不能转换此表格单元格".into()));
    }
    let mut html = String::new();
    let start = parsed.events[*cursor..].iter().position(|(e, span)| matches!(e, Event::Start(Tag::TableCell))
        && span.start <= cell.start && cell.end <= span.end).map(|n| n + *cursor);
    let events = if let Some(start) = start {
        let end = parsed.events[start+1..].iter().position(|(e, _)| matches!(e, Event::End(TagEnd::TableCell)))
            .map(|n| n + start + 1).ok_or(ControlError::InvalidRange)?;
        *cursor = end + 1;
        &parsed.events[start+1..end]
    } else { &parsed.events[..] };
    let mut events = events.iter().filter(|(_, range)| cell.start <= range.start && range.end <= cell.end).cloned();
    let mut skip = None;
    while let Some((event, range)) = events.next() {
        let Some((event, range)) = table_inline::after_atom(&parsed.source, event, range, &skip) else { continue; };
        match event {
            Event::Text(text) => html.push_str(&html_escape::encode_text(&text)),
            Event::Code(text) => {
                html.push_str(&format!("<code>{}</code>", html_escape::encode_text(&text)))
            }
            Event::InlineHtml(text) => {
                if let Some(run) = html_table::atom_at(&parsed.source, range.start).filter(|run| run.source.end <= cell.end) {
                    let atom = run.atom.as_ref().unwrap();
                    if let Some(text) = atom.text().and_then(|text| atom.with_text(text)) { html.push_str(&text); }
                    else { html.push_str(&parsed.source[run.source.clone()]); }
                    skip = Some(run.source);
                } else { html.push_str(&text); }
            }
            Event::InlineMath(tex) | Event::DisplayMath(tex) => html.push_str(&InlineAtom::Math(tex.to_string()).with_text(&tex).unwrap()),
            Event::FootnoteReference(id) => html.push_str(&InlineAtom::Footnote(id.to_string()).with_text(&id).unwrap()),
            Event::SoftBreak => html.push(' '),
            Event::HardBreak => html.push_str("<br>"),
            Event::Start(tag) => match tag {
                Tag::Image { dest_url, title, .. } => {
                    let (image, range) = table_inline::image(&parsed.source, &mut events, &dest_url, &title, range);
                    html.push_str(&image.html(true));
                    skip = Some(range);
                }
                Tag::Strong => html.push_str("<strong>"),
                Tag::Emphasis => html.push_str("<em>"),
                Tag::Strikethrough => html.push_str("<s>"),
                Tag::Superscript => html.push_str("<sup>"),
                Tag::Subscript => html.push_str("<sub>"),
                Tag::Link {
                    dest_url, title, ..
                } => html.push_str(&format!(
                    "<a href=\"{}\" title=\"{}\">",
                    html_escape::encode_double_quoted_attribute(&dest_url),
                    html_escape::encode_double_quoted_attribute(&title)
                )),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Strong => html.push_str("</strong>"),
                TagEnd::Emphasis => html.push_str("</em>"),
                TagEnd::Strikethrough => html.push_str("</s>"),
                TagEnd::Superscript => html.push_str("</sup>"),
                TagEnd::Subscript => html.push_str("</sub>"),
                TagEnd::Link => html.push_str("</a>"),
                _ => {}
            },
            _ => {
                return Err(ControlError::NeedsContext(
                    "此单元格对象尚未提供 HTML 源码转换".into(),
                ));
            }
        }
    }
    Ok(html)
}
fn raw_cell_start(source: &str, row: &TableRow, column: usize) -> usize {
    let cell = &row.cells[column];
    let mut start = cell.start;
    while start > row.source.start && matches!(source.as_bytes()[start - 1], b' ' | b'\t') {
        start -= 1;
    }
    start
}
fn raw_cell_end(source: &str, row: &TableRow, column: usize) -> usize {
    let cell = &row.cells[column];
    let mut end = cell.end;
    while end < row.source.end && matches!(source.as_bytes()[end], b' ' | b'\t') {
        end += 1;
    }
    end
}
fn row_content_start(source: &str, line: Range<usize>, prefix: &str) -> usize {
    let mut at = line.start;
    // 第一行从表头正文开始；其余行含外层列表缩进和引用标记，不能算作额外列。
    if at > 0 && !matches!(source.as_bytes()[at - 1], b'\r' | b'\n') { return at; }
    for _ in 0..prefix.bytes().filter(|byte| *byte == b'>').count() {
        while at < line.end && matches!(source.as_bytes()[at], b' ' | b'\t') { at += 1; }
        if source.as_bytes().get(at) == Some(&b'>') { at += 1; }
    }
    while at < line.end && matches!(source.as_bytes()[at], b' ' | b'\t') { at += 1; }
    at
}
/// 只对独立的完整表头启用 Enter 建表，转义管道不能被误认成分列。
pub(super) fn complete_header(parsed: &ParsedWindow, at: usize) -> Option<EditResult> {
    let source = &parsed.source;
    let start = super::commands::line_start(source, at);
    let header = source[start..at].trim_end();
    if !header.starts_with('|') || !header.ends_with('|') || header.len() < 3
        || header[..header.len() - 1].ends_with('\\')
        || !parsed.nodes.iter().any(|node| node.parent.is_none() && node.kind == "paragraph"
            && node.source.start == start && at <= node.source.end && source[at..node.source.end].trim().is_empty())
    { return None; }
    let columns = cells(source, start..start + header.len());
    if columns.is_empty() || columns.len() > 256 || columns.iter().all(|cell| cell.is_empty()) { return None; }
    let eol = super::commands::line_ending(source, at);
    let mut text = format!("{eol}|{}{eol}|", " --- |".repeat(columns.len()));
    let caret = at + text.len() + 1;
    text.push_str(&"  |".repeat(columns.len()));
    let base = parsed.identity.from_byte;
    Some(EditResult {
        edits: vec![SourceEdit { from_byte: base + at as u64, to_byte: base + at as u64, inserted_text: text }],
        selection: DocumentSelection::caret(base + caret as u64),
        template_update: None,
    })
}

fn cells(source: &str, line: Range<usize>) -> Vec<Range<usize>> {
    let bytes = source.as_bytes();
    let mut separators = Vec::new();
    let mut at = line.start;
    let mut ticks = 0;
    while at < line.end {
        if bytes[at] == b'\\' {
            at = (at + 2).min(line.end);
            continue;
        }
        if bytes[at] == b'`' {
            let count = bytes[at..line.end]
                .iter()
                .take_while(|b| **b == b'`')
                .count();
            if ticks == 0 {
                ticks = count;
            } else if ticks == count {
                ticks = 0;
            }
            at += count;
            continue;
        }
        if bytes[at] == b'|' && ticks == 0 {
            separators.push(at);
        }
        at += 1;
    }
    let mut ranges = Vec::new();
    let mut start = line.start;
    for end in separators.into_iter().chain(std::iter::once(line.end)) {
        let raw = &source[start..end];
        let left = raw.len() - raw.trim_start_matches([' ', '\t']).len();
        let right = raw.trim_end_matches([' ', '\t']).len();
        // 首尾可选管道产生的空格不属于单元格；中间空单元格保留。
        if !(start == line.start && raw.trim().is_empty() && end < line.end)
            && !(end == line.end && raw.trim().is_empty() && start > line.start)
        {
            let from = start + left.min(right);
            ranges.push(from..start + right);
        }
        start = end + 1;
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nomo_mark::parse::fixture;
    fn run(source: &str, intent: TableIntent) -> String {
        run_at(source, 0, intent).0
    }
    fn run_at(source: &str, at: usize, intent: TableIntent) -> (String, usize) {
        let parsed = fixture(source);
        let table = Table::at(&parsed, at).unwrap();
        let result = table
            .edit(&parsed, DocumentSelection::caret(100 + at as u64), intent)
            .unwrap();
        let mut output = source.to_owned();
        for edit in result.edits.into_iter().rev() {
            output.replace_range(
                (edit.from_byte - 100) as usize..(edit.to_byte - 100) as usize,
                &edit.inserted_text,
            );
        }
        (output, (result.selection.head_byte - 100) as usize)
    }
    #[test]
    fn delete_table_row_header_preserves_line_endings_and_a_valid_caret() {
        for (source, expected) in [
            ("甲 | 乙\n--- | ---\n丙 | 丁", "丙 | 丁\n--- | ---"),
            ("> | 甲 | 乙 |\r\n> | :--- | ---: |\r\n> | 丙 | 丁 |\r\n", "> | 丙 | 丁 |\r\n> | :--- | ---: |\r\n"),
        ] {
            let (out, caret) = run_at(source, source.find('甲').unwrap(), TableIntent::DeleteRow { row: 0 });
            assert_eq!(out, expected);
            assert!(out[caret..].starts_with('丙'));
        }
        let sparse = fixture("| A | B |\n| --- | --- |\n| x |\n");
        let table = Table::at(&sparse, 0).unwrap();
        assert!(table.edit(&sparse, DocumentSelection::caret(102), TableIntent::DeleteRow { row: 0 }).is_err());
    }

    #[test]
    fn move_rows_keeps_header_quote_crlf_and_unterminated_last_line() {
        let source = "> | A | B |\r\n> | --- | --- |\r\n> | 一 | a\\|b |\r\n> | 二 | **加粗** |\r\n> | 三 | c |";
        let (out, caret) = run_at(source, source.find('一').unwrap(), TableIntent::MoveRow { from: 1, to: 3 });
        assert_eq!(out, "> | A | B |\r\n> | --- | --- |\r\n> | 二 | **加粗** |\r\n> | 三 | c |\r\n> | 一 | a\\|b |");
        assert!(out[caret..].starts_with('一'));
        assert_eq!(run_at(&out, caret, TableIntent::MoveRow { from: 3, to: 1 }).0, source);
    }
    #[test]
    fn move_columns_carries_alignment_keeps_spacing_and_follows_current_row() {
        let source = "| A  | B | C |\r\n| :--- | ---: | :---: |\r\n| a\\|b | **中** | xyz |\r\n";
        let (out, caret) = run_at(source, source.find('中').unwrap(), TableIntent::MoveColumn { from: 2, to: 0 });
        assert_eq!(out, "| C  | A | B |\r\n| :---: | :--- | ---: |\r\n| xyz | a\\|b | **中** |\r\n");
        assert!(out[caret..].starts_with("xyz"));
        assert_eq!(run(&out, TableIntent::MoveColumn { from: 0, to: 2 }), source);
    }
    #[test]
    fn move_columns_handles_short_rows_and_empty_borderless_cells() {
        let source = "| A | B | C |\n| --- | --- | --- |\n| 短 |\n| x | y | z |";
        let (out, caret) = run_at(source, source.find('x').unwrap(), TableIntent::MoveColumn { from: 0, to: 2 });
        assert_eq!(out, "| B | C | A |\n| --- | --- | --- |\n|  |  | 短 |\n| y | z | x |");
        assert!(out[caret..].starts_with('x'));
        let source = "A | B | C\n--- | --- | ---\nx |  | z\n";
        let out = run(source, TableIntent::MoveColumn { from: 1, to: 0 });
        let table = Table::at(&fixture(&out), 0).unwrap();
        let cells = &table.rows[1].cells;
        assert_eq!(cells.len(), 3);
        assert!(cells[0].is_empty());
        assert_eq!(&out[cells[1].clone()], "x");
        assert_eq!(&out[cells[2].clone()], "z");
        let source = "A|B\n---|---\nx|a\\\ny|- list\nz|**bold**\n";
        let out = run(source, TableIntent::MoveColumn { from: 1, to: 0 });
        assert_eq!(out, "B|A\n---|---\na\\ |x\n|- list|y\n**bold**|z\n");
        assert_eq!(Table::at(&fixture(&out), 0).unwrap().rows.len(), 4);
    }
    #[test]
    fn move_rejects_header_same_slot_and_out_of_bounds() {
        let parsed = fixture("| A | B |\n| --- | --- |\n| x | y |\n");
        let table = Table::at(&parsed, 0).unwrap();
        for intent in [
            TableIntent::MoveRow { from: 0, to: 1 },
            TableIntent::MoveRow { from: 1, to: 0 },
            TableIntent::MoveRow { from: 1, to: 1 },
            TableIntent::MoveRow { from: usize::MAX, to: 1 },
            TableIntent::MoveColumn { from: 0, to: 0 },
            TableIntent::MoveColumn { from: 0, to: usize::MAX },
        ] {
            assert!(matches!(table.edit(&parsed, DocumentSelection::caret(100), intent), Err(ControlError::InvalidRange)));
        }
    }
    #[test]
    fn move_rows_only_between_complete_body_rows_on_continuation_pages() {
        let source = "| 一 | A |\r\n| 二 | B |\r\n| 三 |";
        let mut parsed = fixture(source);
        parsed.context.table_slice = Some(crate::text_document::TableSlice {
            html: false, nested: false, preceding_bytes: 123, header_bytes: 20, first_body_row: 8,
            continues: true, header_hash: 0, column_offset: None, sample_hash: 0,
        });
        let table = Table::from_rows(source, 0..source.len(), "", Some(2)).unwrap();
        let intent = TableIntent::MoveRow { from: 0, to: 1 };
        let result = table.edit(&parsed, DocumentSelection::caret(100), intent).unwrap();
        assert_eq!(result.edits[0].inserted_text, "| 二 | B |\r\n| 一 | A |\r\n");
        assert!(!table.can_edit_slice_row(&parsed, TableIntent::MoveRow { from: 1, to: 2 }));
        assert!(!table.can_edit_slice_row(&parsed, TableIntent::MoveColumn { from: 0, to: 1 }));
        parsed.context.table_slice.as_mut().unwrap().column_offset = Some(1);
        assert!(!table.can_edit_slice_row(&parsed, intent));
    }
    #[test]
    fn edits_preserve_escaped_cells_and_crlf() {
        let source = "| A | B |\r\n| --- | ---: |\r\n| a\\|b | **中** |\r\n";
        assert_eq!(
            run(
                source,
                TableIntent::Align {
                    column: 0,
                    alignment: Alignment::Center
                }
            ),
            "| A | B |\r\n| :---: | ---: |\r\n| a\\|b | **中** |\r\n"
        );
        let expanded = run(source, TableIntent::InsertColumn { at: 1 });
        assert!(expanded.contains("a\\|b"));
        assert_eq!(
            run(&expanded, TableIntent::DeleteColumn { column: 1 }),
            source
        );
        let appended = run(source, TableIntent::InsertRow { after: 1 });
        assert!(appended.ends_with("|  |  |\r\n"));
        assert_eq!(run(&appended, TableIntent::DeleteRow { row: 2 }), source);
    }
    #[test]
    fn code_and_escaped_pipes_are_single_cells() {
        let source = "| a\\|b | `x|y` | z |";
        let ranges = cells(source, 0..source.len());
        assert_eq!(ranges.len(), 3);
        assert_eq!(&source[ranges[1].clone()], "`x|y`");
    }
    #[test]
    fn resize_and_header_conversion_preserve_cell_text_and_alignment() {
        let source = "| **A** | B |\r\n| --- | ---: |\r\n| a\\|b | 中 |\r\n";
        let resized = run(
            source,
            TableIntent::Resize {
                rows: 3,
                columns: 3,
            },
        );
        assert!(resized.contains("a\\|b"));
        assert!(resized.contains("---:"));
        assert_eq!(
            run(
                &resized,
                TableIntent::Resize {
                    rows: 2,
                    columns: 2
                }
            ),
            source
        );
        let html = run(source, TableIntent::Header { enabled: false });
        let parsed = super::super::parse::fixture(&html);
        assert_eq!(parsed.html_tables.len(), 1);
        assert!(html.contains("<strong>A</strong>"));
        assert!(html.contains("a|b"));
        assert!(parsed.html_tables[0].cells.iter().all(|cell| !cell.header));
        assert_eq!(
            parsed.html_tables[0].cells[1].align.as_deref(),
            Some("right")
        );
        let followed = format!("{source}\r\n```rust\r\nfn main() {{}}\r\n```\r\n");
        let converted = run(&followed, TableIntent::Header { enabled: false });
        assert!(converted.contains("</table>\r\n\r\n```rust"));
        assert_eq!(fixture(&converted).html_tables.len(), 1);
        assert!(
            fixture(&converted)
                .nodes
                .iter()
                .any(|node| node.kind == "code")
        );
    }
}
