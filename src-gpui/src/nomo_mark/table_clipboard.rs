//! 矩形单元格选区与粘贴；编辑仍合并为宿主的一笔事务。
use super::*;
use crate::nomo_mark::{
    clipboard_content::{self, Payload}, commands::EditResult,
    html_table::{Cell as HtmlCell, HtmlTable}, parse::ParsedWindow, table::Table,
};

#[derive(Clone)]
pub(super) struct CellSelection {
    pub identity: WindowIdentity,
    pub table: usize,
    pub axis: Option<super::table_controls::Axis>,
    pub anchor: (usize, usize),
    pub head: (usize, usize),
}
struct Cell { row: usize, column: usize, rowspan: usize, colspan: usize, content: Range<usize> }
struct Grid { source: Range<usize>, rows: usize, columns: usize, cells: Vec<Cell>, html: bool }
fn grid(parsed: &ParsedWindow, at: usize) -> Option<Grid> {
    if let Some(t) = parsed.html_tables.iter().find(|t| t.source.start <= at && at < t.source.end) {
        return Some(Grid { source: t.source.clone(), rows: t.rows, columns: t.columns, html: true,
            cells: t.cells.iter().map(|c| Cell { row: c.row, column: c.column, rowspan: c.rowspan, colspan: c.colspan, content: c.content.clone() }).collect() });
    }
    let t = crate::nomo_mark::table::Table::at(parsed, at)?;
    let cells = t.rows.iter().enumerate().flat_map(|(row, r)| r.cells.iter().enumerate()
        .map(move |(column, content)| Cell { row, column, rowspan: 1, colspan: 1, content: content.clone() })).collect();
    Some(Grid { source: t.source, rows: t.rows.len(), columns: t.separator.cells.len(), cells, html: false })
}
impl CellSelection {
    fn includes(&self, cell: &Cell) -> bool {
        self.intersection(cell.row, cell.column, cell.rowspan, cell.colspan).is_some()
    }
    // 合并格可能从选区外开始。右键结构命令使用选区内的行列号。
    pub(super) fn intersection(&self, row: usize, column: usize, rowspan: usize, colspan: usize) -> Option<(usize, usize)> {
        let r = row.max(self.anchor.0.min(self.head.0));
        let c = column.max(self.anchor.1.min(self.head.1));
        (r < row + rowspan && r <= self.anchor.0.max(self.head.0)
            && c < column + colspan && c <= self.anchor.1.max(self.head.1)).then_some((r, c))
    }
}
/// 部分覆盖合并格时只拆开相交格，保留区域外内容；整张表仍提交一个局部补丁。
fn paste_spans(parsed: &ParsedWindow, original: &Grid, row: usize, column: usize,
    incoming: &crate::nomo_mark::html_table::HtmlTable, markup: &str) -> Result<EditResult, ControlError> {
    use crate::nomo_mark::html_table::{HtmlTable, HtmlTableIntent};
    if parsed.context.table_slice.is_some() {
        return Err(ControlError::Unsupported("合并单元格粘贴需要整张表的网格".into()));
    }
    let raw = &parsed.source[original.source.clone()];
    let target_markup = if original.html { raw.to_string() } else { clipboard_content::from_html(&clipboard_content::html(raw)) };
    let target = HtmlTable::parse(&target_markup, 0..target_markup.len()).ok_or(ControlError::InvalidRange)?;
    let rows = target.rows.max(row + incoming.rows);
    let columns = target.columns.max(column + incoming.columns);
    if rows > 512 || columns > 128 { return Err(ControlError::Unsupported("粘贴表格超过当前行列预算；原文已保留".into())); }
    let resize = target.edit(&target_markup, 0, HtmlTableIntent::Resize { rows, columns })?;
    let resized = &resize.edits[0].inserted_text;
    let target = HtmlTable::parse(resized, 0..resized.len()).ok_or(ControlError::InvalidRange)?;
    let alignments: Vec<_> = if original.html { Vec::new() } else {
        crate::nomo_mark::table::Table::at(parsed, original.source.start).map_or_else(Vec::new, |table| table.separator.cells.iter().map(|range| {
            let separator = parsed.source[range.clone()].trim();
            match (separator.starts_with(':'), separator.ends_with(':')) {
                (true, true) => Some("center".to_string()), (true, false) => Some("left".to_string()),
                (false, true) => Some("right".to_string()), _ => None,
            }
        }).collect())
    };
    let mut cells = Vec::new();
    let metadata = |cell: &crate::nomo_mark::html_table::Cell| crate::nomo_mark::html_table::Cell {
        source: 0..0, content: cell.content.clone(), row: cell.row, column: cell.column,
        rowspan: cell.rowspan, colspan: cell.colspan, header: cell.header, valign: cell.valign,
        widths: cell.widths.clone(), align: cell.align.clone(), runs: Vec::new(), spans: Vec::new(),
    };
    let budget = crate::nomo_mark::session_window::policy().group_bytes as usize;
    let too_large = || ControlError::NeedsContext("粘贴表格超过局部编辑预算；原文已保留".into());
    for cell in &target.cells {
        let overlaps = cell.row < row + incoming.rows && row < cell.row + cell.rowspan
            && cell.column < column + incoming.columns && column < cell.column + cell.colspan;
        if !overlaps {
            let mut cell = metadata(cell);
            if !original.html { cell.header = cell.row == 0; cell.align = alignments.get(cell.column).cloned().flatten(); }
            let content = resized[cell.content.clone()].to_string();
            cells.push((cell, content));
            continue;
        }
        for r in cell.row..cell.row + cell.rowspan {
            for c in cell.column..cell.column + cell.colspan {
                if (row..row + incoming.rows).contains(&r) && (column..column + incoming.columns).contains(&c) { continue; }
                if cells.len() >= budget / 8 { return Err(too_large()); }
                let mut split = metadata(cell);
                split.row = r; split.column = c; split.rowspan = 1; split.colspan = 1;
                split.widths = cell.widths.get(c - cell.column).copied().into_iter().collect();
                if !original.html { split.header = r == 0; split.align = alignments.get(c).cloned().flatten(); }
                split.runs.clear(); split.spans.clear();
                let content = if r == cell.row && c == cell.column { resized[cell.content.clone()].to_string() } else { "<p></p>".into() };
                cells.push((split, content));
            }
        }
    }
    for cell in &incoming.cells {
        let mut target = metadata(cell);
        target.row += row; target.column += column;
        target.runs.clear(); target.spans.clear();
        cells.push((target, markup[cell.content.clone()].to_string()));
    }
    cells.sort_by_key(|(cell, _)| (cell.row, cell.column));
    let mut output = String::from("<table data-nomo-table=\"semantic\"><tbody>");
    let mut next = cells.iter().peekable();
    for row in 0..rows {
        output.push_str("<tr>");
        while next.peek().is_some_and(|(cell, _)| cell.row == row) {
            let (cell, content) = next.next().unwrap();
            append_html_cell(&mut output, cell, content, &(0..rows), &(0..columns));
            if output.len() > budget { return Err(too_large()); }
        }
        output.push_str("</tr>");
    }
    output.push_str("</tbody></table>");
    if raw.ends_with("\r\n") { output.push_str("\r\n"); } else if raw.ends_with('\n') { output.push('\n'); }
    if output.len() > budget { return Err(too_large()); }
    let table = HtmlTable::parse(&output, 0..output.len()).ok_or_else(|| ControlError::HostFailure("粘贴表格产生无效网格，原文已保留".into()))?;
    let caret = table.cells.iter().find(|cell| cell.row == row && cell.column == column)
        .and_then(|cell| cell.runs.first().map(|run| run.source.start).or(Some(cell.content.start + 3)))
        .ok_or(ControlError::InvalidRange)?;
    let base = parsed.identity.from_byte + original.source.start as u64;
    Ok(EditResult { edits: vec![SourceEdit { from_byte: base, to_byte: parsed.identity.from_byte + original.source.end as u64, inserted_text: output }],
        selection: DocumentSelection::caret(base + caret as u64), template_update: None })
}
impl NomoMark {
    pub(super) fn table_cell_at(&self, at: usize) -> Option<(usize, usize, usize)> {
        let t = grid(&self.host.parsed, at)?;
        let cell = t.cells.iter().find(|c| c.content.start <= at && at <= c.content.end)?;
        Some((t.source.start, cell.row, cell.column))
    }
    pub(super) fn selected_cell_ranges(&self) -> Vec<Range<usize>> {
        let Some(selection) = &self.cell_selection else { return Vec::new(); };
        if selection.identity != self.host.parsed.identity { return Vec::new(); }
        grid(&self.host.parsed, selection.table).map_or_else(Vec::new, |t| t.cells.into_iter()
            .filter(|c| selection.includes(c)).map(|c| c.content).collect())
    }
    pub(super) fn selected_cells_edit(&self, intent: &EditIntent) -> Option<Result<EditResult, ControlError>> {
        let ranges = self.selected_cell_ranges();
        if ranges.is_empty() { return None; }
        let base = self.host.parsed.identity.from_byte;
        let mut edits = Vec::new();
        let mut template_update: Option<TemplateUpdate> = None;
        let mut first_caret = base + ranges[0].start as u64;
        for (index, range) in ranges.iter().enumerate() {
            let html_cell = self.host.parsed.html_tables.iter().flat_map(|t| &t.cells).find(|c| c.content == *range);
            if let Some(cell) = html_cell {
                if matches!(intent, EditIntent::Replace(_) | EditIntent::Backspace | EditIntent::Delete) {
                    let text = match intent { EditIntent::Replace(text) if index == 0 => text.as_str(), _ => "" };
                    let text = html_escape::encode_text(text);
                    if index == 0 { first_caret = base + cell.content.start as u64 + 3 + text.len() as u64; }
                    edits.push(SourceEdit { from_byte: base + cell.content.start as u64, to_byte: base + cell.content.end as u64,
                        inserted_text: format!("<p>{text}</p>") });
                    continue;
                }
            }
            let intent = match intent {
                EditIntent::Replace(text) => EditIntent::Replace(if index == 0 { text.clone() } else { String::new() }),
                EditIntent::Backspace | EditIntent::Delete => EditIntent::Replace(String::new()),
                EditIntent::ToggleInline(format) => EditIntent::ToggleInline(*format),
                EditIntent::ClearFormatting => EditIntent::ClearFormatting,
                _ => return Some(Err(ControlError::Unsupported("请先选择单个单元格再执行此操作".into()))),
            };
            let range = html_cell.map_or(range.clone(), |cell| {
                let source = &self.host.parsed.source;
                let start = source[cell.content.clone()].find("<p>").map_or(cell.content.start, |p| cell.content.start + p + 3);
                let end = source[cell.content.clone()].rfind("</p>").map_or(cell.content.end, |p| cell.content.start + p);
                start..end
            });
            match commands::apply_semantic(&self.host.parsed, DocumentSelection {
                anchor_byte: base + range.start as u64, head_byte: base + range.end as u64 }, intent) {
                Ok(result) => {
                    if index == 0 { first_caret = result.selection.head_byte; }
                    if let Some(mut update) = result.template_update {
                        // 每格命令的新增模板已映射自身补丁；再映射前面单元格的位移。
                        crate::markdown_templates::map_templates(&mut update.add, edits.iter().rev()
                            .map(|e: &SourceEdit| (e.from_byte, e.to_byte, e.inserted_text.len() as u64)), true);
                        template_update.get_or_insert_with(TemplateUpdate::default).add.extend(update.add);
                    }
                    edits.extend(result.edits);
                }
                Err(error) => return Some(Err(error)),
            }
        }
        let after = DocumentSelection::caret(first_caret);
        Some(Ok(EditResult { edits, selection: after, template_update }))
    }
    pub(super) fn copy_cells(&self, markdown: bool) -> Option<Result<Payload, ControlError>> {
        copy_selection(&self.host.parsed, self.cell_selection.as_ref()?, markdown)
    }
    pub(super) fn paste_cells(&mut self, text: &str, html: Option<&str>, cx: &mut Context<Self>) -> bool {
        let Some((table_at, row, column)) = self.table_cell_at(self.local_cursor()) else { return false; };
        let mut values = Vec::new();
        let mut incoming = None;
        if let Some(html) = html {
            let markup = clipboard_content::from_html(html);
            if let Some(table) = crate::nomo_mark::html_table::HtmlTable::parse(&markup, 0..markup.len()) {
                for r in 0..table.rows {
                    values.push((0..table.columns).map(|c| table.cells.iter().find(|cell| cell.row == r && cell.column == c)
                        .map(|cell| clipboard_content::from_html(&markup[cell.content.clone()])).unwrap_or_default()).collect::<Vec<_>>());
                }
                incoming = Some((table, markup));
            }
        }
        if values.is_empty() && (text.contains('\t') || (self.cell_selection.is_some() && text.contains('\n'))) {
            values = text.trim_end_matches(['\r', '\n']).split('\n').map(|line| line.trim_end_matches('\r').split('\t').map(clipboard_content::literal).collect()).collect();
        }
        if values.is_empty() { return false; }
        let parsed = self.host.parsed.clone();
        let Some(original) = grid(&parsed, table_at) else { return false; };
        let (row, column) = self.cell_selection.as_ref().map_or((row, column), |s| (s.anchor.0.min(s.head.0), s.anchor.1.min(s.head.1)));
        let crosses = row + values.len() > original.rows
            || column + values.iter().map(Vec::len).max().unwrap_or(0) > original.columns
            || original.cells.iter().any(|c| c.rowspan > 1 || c.colspan > 1)
            || incoming.as_ref().is_some_and(|(table, _)| table.cells.iter().any(|c| c.rowspan > 1 || c.colspan > 1));
        if parsed.context.table_slice.is_some() && crosses {
            self.with_spanning_table(cx, move |port, revision, range, slice| {
                let offset = slice.first_body_row as usize + usize::from(!slice.html && slice.preceding_bytes != 0);
                let parsed = std::sync::Arc::new(port.table_for_edit(revision, range, true)?);
                let at = parsed.nodes.iter().find(|n| n.kind == "table").map_or(0, |n| n.source.start);
                let original = grid(&parsed, at).ok_or(ControlError::Stale)?;
                paste_grid(parsed, original, at, row + offset, column, values, incoming)
            });
            return true;
        }
        let result = paste_grid(parsed, original, table_at, row, column, values, incoming);
        self.history_serial += 1;
        let group = format!("{}:table-paste:{}", self.host.parsed.identity.window_id, self.history_serial);
        match result { Ok(result) => if let Err(error) = self.queue_result(result, &group, cx) { self.error(error, cx); }, Err(error) => self.error(error, cx) }
        true
    }
}

fn paste_grid(parsed: std::sync::Arc<ParsedWindow>, original: Grid, table_at: usize, row: usize, column: usize,
    values: Vec<Vec<String>>, mut incoming: Option<(crate::nomo_mark::html_table::HtmlTable, String)>) -> Result<EditResult, ControlError> {
    let target_rows = original.rows.max(row + values.len());
    let target_columns = original.columns.max(column + values.iter().map(Vec::len).max().unwrap_or(0));
    if values.len() > 512 || values.iter().any(|line| line.len() > 128) { return Err(ControlError::Unsupported("粘贴表格超过当前行列预算；原文已保留".into())); }
    if original.cells.iter().any(|cell| cell.rowspan != 1 || cell.colspan != 1)
        || incoming.as_ref().is_some_and(|(table, _)| table.cells.iter().any(|cell| cell.rowspan != 1 || cell.colspan != 1)) {
        if incoming.is_none() {
            let mut markup = String::from("<table data-nomo-table=\"semantic\"><tbody>");
            let columns = values.iter().map(Vec::len).max().unwrap_or(0);
            for line in &values {
                markup.push_str("<tr>");
                for c in 0..columns {
                    let content = clipboard_content::html(line.get(c).map_or("", String::as_str));
                    markup.push_str("<td>");
                    if content.is_empty() { markup.push_str("<p></p>"); } else { markup.push_str(&content); }
                    markup.push_str("</td>");
                }
                markup.push_str("</tr>");
            }
            markup.push_str("</tbody></table>");
            let table = crate::nomo_mark::html_table::HtmlTable::parse(&markup, 0..markup.len()).ok_or(ControlError::InvalidRange)?;
            incoming = Some((table, markup));
        }
        let (table, markup) = incoming.as_ref().unwrap();
        return paste_spans(&parsed, &original, row, column, table, markup);
    }
    let resized = target_rows != original.rows || target_columns != original.columns;
    let projected = if resized {
        if parsed.context.table_slice.is_some() { return Err(ControlError::NeedsContext("跨页粘贴需要完整表格范围".into())); }
        let selection = DocumentSelection::caret(parsed.identity.from_byte + table_at as u64);
        let resize = crate::nomo_mark::table::TableIntent::Resize { rows: target_rows, columns: target_columns };
        let result = if original.html {
            parsed.html_tables.iter().find(|t| t.source.start == table_at).unwrap().edit(&parsed.source, parsed.identity.from_byte,
                crate::nomo_mark::html_table::HtmlTableIntent::Resize { rows: target_rows, columns: target_columns })?
        } else { crate::nomo_mark::table::Table::at(&parsed, table_at).unwrap().edit(&parsed, selection, resize)? };
        let mut text = parsed.source.to_string();
        for e in result.edits.iter().rev() { text.replace_range((e.from_byte - parsed.identity.from_byte) as usize..(e.to_byte - parsed.identity.from_byte) as usize, &e.inserted_text); }
        let mut identity = parsed.identity.clone(); identity.to_byte = identity.from_byte + text.len() as u64;
        let mut context = parsed.context.clone();
        crate::markdown_templates::map_templates(&mut context.inline_templates, result.edits.iter().rev()
            .map(|e| (e.from_byte, e.to_byte, e.inserted_text.len() as u64)), false);
        std::sync::Arc::new(ParsedWindow::from_source_with_context(identity, text.into(), context))
    } else { parsed.clone() };
    let target = grid(&projected, table_at).ok_or(ControlError::InvalidRange)?;
    let mut replacements = Vec::new();
    for (r, line) in values.iter().enumerate() {
        for (c, value) in line.iter().enumerate() {
            let cell = target.cells.iter().find(|cell| cell.row == row + r && cell.column == column + c)
                .ok_or_else(|| ControlError::Unsupported("目标区域含合并单元格；原文已保留".into()))?;
            let content = if target.html {
                let html = clipboard_content::html(value);
                if html.starts_with("<p>") { html } else { format!("<p>{}</p>", html_escape::encode_text(value)) }
            } else { crate::nomo_mark::table_inline::markdown_input("", 0, value).replace('\n', "<br>") };
            replacements.push((cell.content.clone(), content));
        }
    }
    let mut table_text = projected.source[target.source.clone()].to_string();
    replacements.sort_by_key(|(range, _)| range.start);
    for (range, value) in replacements.iter().rev() { table_text.replace_range(range.start - target.source.start..range.end - target.source.start, value); }
    if table_text.len() > crate::nomo_mark::session_window::policy().group_bytes as usize { return Err(ControlError::NeedsContext("粘贴表格超过局部编辑预算；原文已保留".into())); }
    let cell = target.cells.iter().find(|c| c.row == row && c.column == column).ok_or(ControlError::InvalidRange)?;
    let caret = parsed.identity.from_byte + cell.content.start as u64 + if target.html { 3 } else { 0 };
    // 网格未变化时只替换目标单元格，保持相邻内容与结构锚点。
    // 仍由 queue_result 一次提交，撤销保持完整的粘贴事务。
    let base = parsed.identity.from_byte;
    let edits = if resized {
        vec![SourceEdit { from_byte: base + original.source.start as u64,
            to_byte: base + original.source.end as u64, inserted_text: table_text }]
    } else {
        replacements.into_iter().map(|(range, inserted_text)| SourceEdit {
            from_byte: base + range.start as u64, to_byte: base + range.end as u64, inserted_text,
        }).collect()
    };
    Ok(EditResult { edits, selection: DocumentSelection::caret(caret), template_update: None })
}

fn copy_selection(parsed: &ParsedWindow, selection: &CellSelection, markdown: bool) -> Option<Result<Payload, ControlError>> {
    if selection.identity != parsed.identity { return None; }
    let rows = selection.anchor.0.min(selection.head.0)..selection.anchor.0.max(selection.head.0) + 1;
    let columns = selection.anchor.1.min(selection.head.1)..selection.anchor.1.max(selection.head.1) + 1;
    if let Some(table) = parsed.html_tables.iter().find(|t| t.source.contains(&selection.table)) {
        return Some(Ok(copy_html_cells(parsed, table, rows, columns, markdown)));
    }
    let table = Table::at(parsed, selection.table)?;
    Some(copy_markdown_cells(parsed, &table, rows, columns, markdown))
}

/// 语义正文粘贴优先读取内部源码，不能从对外提供的 HTML 反推 Markdown。
fn markdown_source(parsed: &ParsedWindow, table: &Table, rows: Range<usize>, columns: Range<usize>) -> String {
    use pulldown_cmark::{Alignment, Event, Tag};

    // 引用和列表的续行带有容器前缀，分页片段也不一定含表头，均需独立成表。
    if rows == (0..table.rows.len()) && columns == (0..table.separator.cells.len())
        && parsed.context.table_slice.is_none() && parsed.context.ancestors.is_empty()
        && parsed.nodes.iter().any(|n| n.kind == "table" && n.source == table.source && n.parent.is_none())
        && table.rows.iter().all(|row| row.cells.len() <= columns.end)
    {
        return parsed.source[table.source.clone()].to_owned();
    }

    let alignments = parsed.events.iter().find_map(|(event, range)| match event {
        Event::Start(Tag::Table(align)) if *range == table.source => Some(align.as_slice()),
        _ => None,
    }).unwrap_or_default();
    let eol = commands::line_ending(&parsed.source, table.source.start);
    let mut source = String::new();
    for (index, row) in table.rows[rows].iter().enumerate() {
        if index > 0 { source.push_str(eol); }
        source.push('|');
        for column in columns.clone() {
            source.push(' ');
            if let Some(range) = row.cells.get(column) {
                source.push_str(&parsed.source[range.clone()]);
            }
            source.push_str(" |");
        }
        if index == 0 {
            source.push_str(eol);
            source.push('|');
            for column in columns.clone() {
                source.push_str(match alignments.get(column) {
                    Some(Alignment::Left) => " :--- |",
                    Some(Alignment::Center) => " :---: |",
                    Some(Alignment::Right) => " ---: |",
                    _ => " --- |",
                });
            }
        }
    }
    source
}

fn copy_markdown_cells(parsed: &ParsedWindow, table: &Table,
    rows: Range<usize>, columns: Range<usize>, markdown: bool) -> Result<Payload, ControlError> {
    let mut text = String::new();
    let mut html = String::from("<table><tbody>");
    for row in rows.clone() {
        let cells = &table.rows.get(row).ok_or(ControlError::InvalidRange)?.cells;
        if !markdown && row != rows.start { text.push('\n'); }
        html.push_str("<tr>");
        let header = row == 0 && parsed.context.table_slice.as_ref().is_none_or(|s| s.preceding_bytes == 0);
        for column in columns.clone() {
            if !markdown && column != columns.start { text.push('\t'); }
            html.push_str(if header { "<th>" } else { "<td>" });
            if let Some(range) = cells.get(column) {
                let cell = clipboard_content::selected(parsed, range.clone(), CopyFormat::Readable)?;
                if !markdown { text.push_str(&cell.text); }
                html.push_str(&cell.html);
            }
            html.push_str(if header { "</th>" } else { "</td>" });
        }
        html.push_str("</tr>");
    }
    html.push_str("</tbody></table>");
    let source = markdown_source(parsed, table, rows, columns);
    if markdown { text = source.clone(); }
    Ok(Payload { text, html, source })
}

fn append_html_cell(output: &mut String, cell: &HtmlCell, content: &str,
    rows: &Range<usize>, columns: &Range<usize>) {
    let tag = if cell.header { "th" } else { "td" };
    let rowspan = (cell.row + cell.rowspan).min(rows.end) - cell.row.max(rows.start);
    let colspan = (cell.column + cell.colspan).min(columns.end) - cell.column.max(columns.start);
    output.push_str(&format!("<{tag}"));
    if rowspan > 1 { output.push_str(&format!(" rowspan=\"{rowspan}\"")); }
    if colspan > 1 { output.push_str(&format!(" colspan=\"{colspan}\"")); }
    let offset = columns.start.saturating_sub(cell.column);
    if let Some(widths) = cell.widths.get(offset..offset + colspan) {
        output.push_str(&format!(" data-colwidth=\"{}\"", widths.iter().map(u32::to_string).collect::<Vec<_>>().join(",")));
    }
    if let Some(align) = &cell.align { output.push_str(&format!(" data-align=\"{align}\"")); }
    output.push('>'); output.push_str(content); output.push_str(&format!("</{tag}>"));
}

fn copy_html_cells(parsed: &ParsedWindow, table: &HtmlTable,
    rows: Range<usize>, columns: Range<usize>, markdown: bool) -> Payload {
    // 合并格被选区截断时，内容落在交集左上角，其余位置在 TSV 中留空。
    let position = |cell: &HtmlCell| (cell.row.max(rows.start), cell.column.max(columns.start));
    let mut cells: Vec<_> = table.cells.iter().filter(|cell|
        cell.row < rows.end && rows.start < cell.row + cell.rowspan
        && cell.column < columns.end && columns.start < cell.column + cell.colspan).collect();
    cells.sort_unstable_by_key(|cell| position(cell));
    let mut cells = cells.into_iter().peekable();
    let whole = parsed.context.table_slice.is_none() && rows == (0..table.rows) && columns == (0..table.columns);
    let mut source = if whole { parsed.source[table.source.clone()].to_owned() }
        else { String::from("<table data-nomo-table=\"semantic\"><tbody>") };
    let mut text = String::new();
    for row in rows.clone() {
        if !markdown && row != rows.start { text.push('\n'); }
        if !whole { source.push_str("<tr>"); }
        for column in columns.clone() {
            if !markdown && column != columns.start { text.push('\t'); }
            let Some(cell) = cells.next_if(|cell| position(cell) == (row, column)) else { continue; };
            if !markdown {
                for run in &cell.runs { text.push_str(&run.text); }
            }
            if !whole { append_html_cell(&mut source, cell, &parsed.source[cell.content.clone()], &rows, &columns); }
        }
        if !whole { source.push_str("</tr>"); }
    }
    if !whole { source.push_str("</tbody></table>"); }
    if markdown { text = source.clone(); }
    let html = clipboard_content::sanitize_html(&source);
    Payload { text, html, source }
}

#[cfg(test)]
mod clipboard_tests {
    use super::*;

    fn parsed(source: &str) -> ParsedWindow {
        ParsedWindow::parse(DocumentWindow { document_id: "grid".into(), revision: 0,
            from_byte: 0, to_byte: source.len() as u64, text: source.into(), inline_templates: Vec::new() },
            "grid", 0, WindowContext::Complete).unwrap()
    }

    fn paste_in_body(copied: &Payload) -> String {
        let rich = crate::nomo_mark::clipboard_fragment::encode(&copied.text, &copied.html, &copied.source).unwrap();
        clipboard_content::from_rich_clipboard(&copied.text, &rich)
    }

    #[test]
    fn table_handle_clipboard_copies_one_axis_including_merged_cells() {
        let parsed = parsed(r#"<table data-nomo-table="semantic"><tbody><tr><td colspan="2"><p>wide</p></td></tr><tr><td><p>x</p></td><td><p>y</p></td></tr></tbody></table>"#);
        let column = CellSelection { identity: parsed.identity.clone(), table: 0, axis: Some(table_controls::Axis::Column),
            anchor: (0, 1), head: (1, 1) };
        assert_eq!(column.intersection(0, 0, 1, 2), Some((0, 1)));
        assert_eq!(copy_selection(&parsed, &column, false).unwrap().unwrap().text, "wide\ny");
        let row = CellSelection { axis: Some(table_controls::Axis::Row), anchor: (1, 0), ..column };
        assert_eq!(row.intersection(0, 0, 1, 2), None);
        assert_eq!(copy_selection(&parsed, &row, false).unwrap().unwrap().text, "x\ty");
    }

    #[test]
    fn table_code_pipe_in_copied_cells_keeps_only_markdown_escapes() {
        let table = "| A | B |\n| --- | --- |\n| before `a\\|b` and `\\|` | keep |";
        let original = parsed(table);
        let selection = CellSelection { identity: original.identity.clone(), table: 0, axis: None,
            anchor: (0, 0), head: (1, 1) };
        let payload = copy_selection(&original, &selection, false).unwrap().unwrap();
        assert_eq!(payload.text, "A\tB\nbefore a|b and |\tkeep");
        assert!(payload.html.contains("<code>a|b</code> and <code>|</code>"));
        assert_eq!(paste_in_body(&payload), table);
    }

    #[test]
    fn clipboard_reverse_selection_keeps_markdown_in_another_document() {
        let table = "步骤 | 技能 | 输出\r\n:---- | :---: | ----:\r\n1 | **编辑** | a\\|b\r\n2 | `x*y` | [链接](https://example.com)";
        let original = parsed(&format!("前文\r\n\r\n{table}"));
        let start = original.source.find("步骤").unwrap();
        let selection = CellSelection { identity: original.identity.clone(), table: start, axis: None, anchor: (2, 2), head: (0, 0) };
        for markdown in [false, true] {
            let copied = copy_selection(&original, &selection, markdown).unwrap().unwrap();
            let pasted = paste_in_body(&copied);
            assert_eq!(pasted, table);
            if markdown { assert_eq!(copied.text, table); }
            else { assert!(copied.text.starts_with("步骤\t技能\t输出\n1\t编辑\t")); }
            let mut body = String::from("已有正文\n\n\n\n后文");
            let at = "已有正文\n\n".len();
            let result = commands::apply_semantic(&parsed(&body), DocumentSelection::caret(at as u64),
                EditIntent::Replace(pasted)).unwrap();
            for edit in result.edits.iter().rev() {
                body.replace_range(edit.from_byte as usize..edit.to_byte as usize, &edit.inserted_text);
            }
            assert_eq!(body, format!("已有正文\n\n{table}\n\n后文"));
            let destination = parsed(&body);
            assert!(destination.html_tables.is_empty());
            let t = Table::at(&destination, at).unwrap();
            assert_eq!((t.rows.len(), t.separator.cells.len()), (3, 3));
        }
    }

    #[test]
    fn clipboard_partial_table_keeps_selected_alignment_and_empty_cells() {
        let original = parsed("| A | B | C |\n| :--- | :---: | ---: |\n| skip | **中** | a\\|b |\n| skip | last |\n| skip | x | y |");
        let selection = CellSelection { identity: original.identity.clone(), table: 0, axis: None, anchor: (1, 1), head: (3, 2) };
        let expected = "| **中** | a\\|b |\n| :---: | ---: |\n| last |  |\n| x | y |";
        let copied = copy_selection(&original, &selection, false).unwrap().unwrap();
        assert_eq!(paste_in_body(&copied), expected);
        assert_eq!(copy_selection(&original, &selection, true).unwrap().unwrap().text, expected);
        let markup = clipboard_content::from_html(&copied.html);
        let grid = crate::nomo_mark::html_table::HtmlTable::parse(&markup, 0..markup.len()).unwrap();
        assert_eq!((grid.rows, grid.columns), (3, 2));
        assert!(markup.contains("<strong>中</strong>"));
    }

    #[test]
    fn clipboard_quoted_table_pastes_as_a_standalone_table_or_into_existing_cells() {
        let original = parsed("> | A | B |\r\n> | :--- | ---: |\r\n> | **中** | a\\|b |");
        let selection = CellSelection { identity: original.identity.clone(), table: 2, axis: None, anchor: (1, 1), head: (0, 0) };
        let copied = copy_selection(&original, &selection, false).unwrap().unwrap();
        assert_eq!(paste_in_body(&copied), "| A | B |\r\n| :--- | ---: |\r\n| **中** | a\\|b |");

        let rich = crate::nomo_mark::clipboard_fragment::encode(&copied.text, &copied.html, &copied.source).unwrap();
        let markup = clipboard_content::from_html(&rich);
        let incoming = HtmlTable::parse(&markup, 0..markup.len()).unwrap();
        assert!(incoming.cells[0].header);
        let values = incoming.cells.chunks_exact(incoming.columns).map(|row| row.iter()
            .map(|cell| clipboard_content::from_html(&markup[cell.content.clone()])).collect()).collect();
        let destination = parsed("| X | Y | Z |\n| --- | --- | --- |\n| 1 | x | y |\n| 2 | a | b |");
        let target = grid(&destination, 0).unwrap();
        let result = paste_grid(destination.into(), target, 0, 1, 1, values, Some((incoming, markup))).unwrap();
        let edits = result.edits.iter().map(|e| e.inserted_text.as_str()).collect::<Vec<_>>();
        assert_eq!(edits, ["A", "B", "**中**", "a\\|b"]);
    }

    #[test]
    fn clipboard_html_selection_clips_merged_header_and_column_widths() {
        let table = r#"<table data-nomo-table="semantic"><tbody><tr><th colspan="2" data-colwidth="80,120" data-align="center"><p>标题</p></th><th><p>C</p></th></tr><tr><td><p>a</p></td><td><p>b</p></td><td><p>c</p></td></tr></tbody></table>"#;
        let original = parsed(table);
        let mut selection = CellSelection { identity: original.identity.clone(), table: 0, axis: None, anchor: (1, 2), head: (0, 0) };
        let full = copy_selection(&original, &selection, false).unwrap().unwrap();
        assert_eq!(paste_in_body(&full), table);
        selection.anchor = (1, 1);
        selection.head = (0, 2);
        let copied = copy_selection(&original, &selection, false).unwrap().unwrap();
        let pasted = paste_in_body(&copied);
        let clipped = crate::nomo_mark::html_table::HtmlTable::parse(&pasted, 0..pasted.len()).unwrap();
        assert_eq!((clipped.rows, clipped.columns), (2, 2));
        assert!(clipped.cells[0].header);
        assert_eq!(clipped.cells[0].align.as_deref(), Some("center"));
        assert_eq!(clipped.cells[0].widths, [120]);
        assert_eq!(copied.text, "标题\tC\nb\tc");
    }

    #[test]
    fn clipboard_rectangular_selection_uses_tsv_and_preserves_format() {
        let source = "| A | B |\n| --- | --- |\n| **中** | \x60x*y\x60 |\n| tail | last |";
        let parsed = parsed(source);
        let selection = CellSelection { identity: parsed.identity.clone(), table: 0, axis: None, anchor: (1, 0), head: (2, 1) };
        let copied = copy_selection(&parsed, &selection, false).unwrap().unwrap();
        assert_eq!(copied.text, "中\tx*y\ntail\tlast");
        assert!(copied.html.contains("<strong>中</strong>"));
        assert!(copied.html.contains("<code>x*y</code>"));
        let markdown = copy_selection(&parsed, &selection, true).unwrap().unwrap();
        assert!(markdown.text.contains("**中**"));
        assert!(markdown.text.contains("\x60x*y\x60"));
        assert!(markdown.html.contains("<table>"));
    }

    #[test]
    fn clipboard_merged_cells_keep_spans_and_blank_tsv_positions() {
        let parsed = parsed("<table data-nomo-table=\"semantic\"><tbody><tr><td colspan=\"2\"><p>wide</p></td></tr><tr><td><p>x</p></td><td><p>y</p></td></tr></tbody></table>");
        let selection = CellSelection { identity: parsed.identity.clone(), table: 0, axis: None, anchor: (0, 0), head: (1, 1) };
        let copied = copy_selection(&parsed, &selection, false).unwrap().unwrap();
        assert_eq!(copied.text, "wide\t\nx\ty");
        assert!(copied.html.contains("colspan=\"2\""));
        assert!(crate::nomo_mark::html_table::HtmlTable::parse(&copied.source, 0..copied.source.len()).is_some());
        let markdown = copy_selection(&parsed, &selection, true).unwrap().unwrap();
        assert!(markdown.text.contains("colspan=\"2\""));
    }
}
