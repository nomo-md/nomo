//! 片段解析适配：不加载文件、不查询全文，解析结果由源码与版本共同标识。
use super::protocol::{ControlError, DocumentWindow, ParseContext, WindowContext, WindowIdentity};
use pulldown_cmark::{Event, Options, Tag, TagEnd};
use std::{ops::Range, sync::Arc};

pub use crate::markdown_templates::InlineFormat;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineSpan {
    pub format: InlineFormat,
    pub open: Range<usize>,
    pub content: Range<usize>,
    pub close: Range<usize>,
}
impl InlineSpan {
    pub fn range(&self) -> Range<usize> {
        self.open.start..self.close.end
    }
    pub fn intersects(&self, selection: &Range<usize>) -> bool {
        if selection.is_empty() {
            selection.start >= self.open.start && selection.start <= self.close.end
        } else {
            selection.start < self.close.end && selection.end > self.open.start
        }
    }
}

#[derive(Clone, Debug)]
pub struct SemanticNode {
    pub kind: &'static str,
    pub source: Range<usize>,
    pub parent: Option<usize>,
}

#[derive(Clone)]
pub struct ParsedWindow {
    pub identity: WindowIdentity,
    pub source: Arc<str>,
    pub context: ParseContext,
    pub(super) content: Arc<ParsedContent>,
}

/// 两栏可以共用相同源码的局部解析结果。窗口身份和可重定位的上下文各自维护。
#[derive(Default)]
pub struct ParsedContent {
    image_leases: Vec<Arc<crate::embedded_images::Lease>>,
    pub image_bodies: Vec<crate::embedded_images::Body>,
    pub events: Vec<(Event<'static>, Range<usize>)>,
    pub inline: Vec<InlineSpan>,
    pub(super) styles: super::style_boundaries::StyleBoundaries,
    pub nodes: Vec<SemanticNode>,
    pub details: Vec<super::dialect::DetailsBlock>,
    pub html_tables: Vec<super::html_table::HtmlTable>,
    pub html_fragments: Vec<super::html_table::HtmlFragment>,
    /// 原文中额外空行对应的可编辑空段落锚点；普通块间分隔换行不额外占行。
    pub blank_paragraphs: Vec<usize>,
}

impl std::ops::Deref for ParsedWindow {
    type Target = ParsedContent;
    fn deref(&self) -> &Self::Target { &self.content }
}

/// Whole-object parsing runs on the document worker. Moving a ready window onto the UI
/// thread only assigns the actual view identity, so stale jobs cannot replace a new revision.
#[derive(Clone)]
pub struct PreparedWindow(pub(super) Arc<ParsedWindow>);
impl std::fmt::Debug for PreparedWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { self.0.identity.fmt(f) }
}
impl PartialEq for PreparedWindow { fn eq(&self, other: &Self) -> bool { Arc::ptr_eq(&self.0, &other.0) } }
impl Eq for PreparedWindow {}

impl ParsedWindow {
    /// 已解析的标题中，只有 Setext 会跨物理行。末行包含引用前缀、缩进和尾部空格。
    pub(super) fn setext_underline(&self, heading: &Range<usize>) -> Option<Range<usize>> {
        let raw = self.source[heading.clone()].trim_end_matches(['\r', '\n']);
        let start = raw.rfind('\n')? + 1;
        Some(heading.start + start..heading.start + raw.len())
    }

    pub fn parse(
        window: DocumentWindow,
        window_id: impl Into<String>,
        generation: u64,
        context: WindowContext,
    ) -> Result<Self, ControlError> {
        let mut context = match context {
            WindowContext::Prepared(prepared) => {
                let identity = WindowIdentity::from_window(&window, window_id, generation);
                if prepared.0.identity.revision != identity.revision || prepared.0.identity.document_id != identity.document_id
                    || prepared.0.identity.from_byte != identity.from_byte || prepared.0.identity.to_byte != identity.to_byte {
                    return Err(ControlError::Stale);
                }
                let mut parsed = Arc::unwrap_or_clone(prepared.0);
                parsed.identity = identity;
                return Ok(parsed);
            }
            WindowContext::Complete => ParseContext {
                structural_boundary: true,
                ..Default::default()
            },
            WindowContext::Resolved(context) if context.structural_boundary || context.source_only => context,
            WindowContext::Resolved(_) => {
                return Err(ControlError::NeedsContext(
                    "片段不在可独立解析的结构边界".into(),
                ));
            }
            WindowContext::Missing { reason } => return Err(ControlError::NeedsContext(reason)),
        };
        if window.to_byte.checked_sub(window.from_byte) != Some(window.text.len() as u64) {
            return Err(ControlError::InvalidRange);
        }
        if !context.source_only && (!crate::markdown_templates::valid_set(&window.inline_templates)
            || window
                .inline_templates
                .iter()
                .any(|t| !t.valid_in(&window.text, window.from_byte)))
        {
            return Err(ControlError::NeedsContext(
                "空模板范围或来源与窗口正文不一致".into(),
            ));
        }
        context.inline_templates = window.inline_templates.clone();
        let identity = WindowIdentity::from_window(&window, window_id, generation);
        Ok(Self::from_source_with_context(
            identity,
            Arc::from(window.text),
            context,
        ))
    }

    pub fn from_source(identity: WindowIdentity, source: Arc<str>) -> Self {
        Self::from_source_with_context(
            identity,
            source,
            ParseContext {
                structural_boundary: true,
                ..Default::default()
            },
        )
    }
    pub fn from_source_with_context(
        identity: WindowIdentity,
        source: Arc<str>,
        mut context: ParseContext,
    ) -> Self {
        context.unresolved_references.clear();
        if context.source_only {
            return Self { identity, source, context, content: Default::default() };
        }
        // 宿主索引与局部定义沿用同一大小写及空白折叠，避免已补齐的目标仍无法解析。
        context.references = std::mem::take(&mut context.references).into_iter()
            .map(|(key, target)| (crate::text_document::normalize_reference_label(&key), target)).collect();
        let masked = super::template_projection::masked_source(
            &source,
            identity.from_byte,
            &context.inline_templates,
        );
        let options = Options::ENABLE_TABLES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_MATH
            | Options::ENABLE_GFM
            | Options::ENABLE_SUPERSCRIPT
            | Options::ENABLE_SUBSCRIPT;
        let mut raw_events: Vec<(Event<'static>, Range<usize>)> = Vec::new();
        // 保留 String 容量后再转为事件；逐事件重建整个前缀会让长代码块变成平方复制。
        let mut pending_text: Option<(String, Range<usize>)> = None;
        let flush = |pending: &mut Option<(String, Range<usize>)>, output: &mut Vec<_>| {
            if let Some((text, range)) = pending.take() {
                output.push((Event::Text(text.into()), range));
            }
        };
        let mut details = Vec::new();
        let mut unresolved = Vec::new();
        let mut reference_keys = std::collections::BTreeSet::new();
        for (event, range) in super::dialect::window_events(
            &masked,
            0,
            identity.from_byte == 0,
            options,
            &context,
            &mut details,
            &mut unresolved,
            &mut reference_keys,
        ) {
            // 解析库可把普通 ~、^ 分成相邻事件；先合并连续且逐字节对应的文本。
            if let Event::Text(ref text) = event {
                if masked.get(range.clone()) == Some(text.as_ref()) {
                    if let Some((previous, previous_range)) = pending_text.as_mut() {
                        if previous_range.end == range.start {
                            previous_range.end = range.end;
                            previous.push_str(text);
                            continue;
                        }
                    }
                    flush(&mut pending_text, &mut raw_events);
                    pending_text = Some((text.to_string(), range));
                    continue;
                }
            }
            flush(&mut pending_text, &mut raw_events);
            raw_events.push((event.into_static(), range));
        }
        flush(&mut pending_text, &mut raw_events);
        unresolved.sort_unstable_by_key(|range| (range.start, range.end));
        unresolved.dedup();
        context.unresolved_references = unresolved;
        context.reference_keys = reference_keys.into_iter().collect();
        let raw_events = super::template_projection::restore_events(
            raw_events,
            &source,
            identity.from_byte,
            &context.inline_templates,
        );
        let mut events = Vec::with_capacity(raw_events.len());
        let mut in_code = false;
        for (event, range) in raw_events {
            match event {
                Event::Start(Tag::CodeBlock(_)) => in_code = true,
                Event::End(TagEnd::CodeBlock) => in_code = false,
                _ => {}
            }
            // Nomo 接受紧贴字母的上下标；pulldown-cmark 默认规则不会产生这些事件。
            if let Event::Text(ref text) = event {
                if !in_code && !text.is_empty() && source.get(range.clone()) == Some(text.as_ref())
                {
                    expand_script_text(&source, range, &mut events);
                    continue;
                }
            }
            events.push((event.into_static(), range));
        }
        // HardBreak 原始范围止于换行符。将解析器跳过的续行缩进和引用前缀
        // 并入同一个断行，命中、退格和 Delete 才能共用两个可见端点。
        for i in 1..events.len() {
            if matches!(events[i - 1].0, Event::HardBreak) {
                let end = events[i].1.start;
                let range = &mut events[i - 1].1;
                if end > range.end && source[range.end..end].bytes().all(|b| matches!(b, b' ' | b'\t' | b'>')) {
                    range.end = end;
                }
            }
        }
        let mut inline = Vec::new();
        let mut nodes = Vec::new();
        let mut parents = Vec::new();
        let mut styles = super::style_boundaries::Builder::default();
        let mut html_stack: Vec<(InlineFormat, Range<usize>)> = Vec::new();
        for (event, range) in &events {
            match event {
                Event::Start(tag) => {
                    let node = nodes.len();
                    nodes.push(SemanticNode {
                        kind: node_kind(tag),
                        source: range.clone(),
                        parent: parents.last().copied(),
                    });
                    parents.push(node);
                    let marker = match tag {
                        Tag::Strong => Some((InlineFormat::Strong, 2, 2)),
                        Tag::Emphasis => Some((InlineFormat::Emphasis, 1, 1)),
                        Tag::Strikethrough => Some((InlineFormat::Strike, 2, 2)),
                        Tag::Superscript => Some((InlineFormat::Superscript, 1, 1)),
                        Tag::Subscript => Some((InlineFormat::Subscript, 1, 1)),
                        _ => None,
                    };
                    if let Some((format, left, right)) = marker {
                        if range.len() >= left + right {
                            inline.push(InlineSpan {
                                format,
                                open: range.start..range.start + left,
                                content: range.start + left..range.end - right,
                                close: range.end - right..range.end,
                            });
                        }
                    }
                    if matches!(tag, Tag::Link { .. }) {
                        let raw = &source[range.clone()];
                        if let Some(end) = super::link_edit::label_end(raw)
                            .filter(|end| matches!(raw.as_bytes().get(end + 1), Some(b'(' | b'[')))
                        {
                            inline.push(InlineSpan {
                                format: InlineFormat::Link,
                                open: range.start..range.start + 1,
                                content: range.start + 1..range.start + end,
                                close: range.start + end..range.end,
                            });
                        } else if matches!(tag, Tag::Link { link_type: pulldown_cmark::LinkType::Autolink | pulldown_cmark::LinkType::Email, .. })
                            && raw.starts_with('<') && raw.ends_with('>') && raw.len() > 2
                        {
                            inline.push(InlineSpan {
                                format: InlineFormat::Link,
                                open: range.start..range.start + 1,
                                content: range.start + 1..range.end - 1,
                                close: range.end - 1..range.end,
                            });
                        }
                    }
                }
                Event::End(tag) => {
                    if matches!(tag, TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::TableCell) {
                        styles.end_block();
                    }
                    parents.pop();
                }
                Event::Code(_) => {
                    let raw = &source[range.clone()];
                    let ticks = raw.bytes().take_while(|b| *b == 96).count();
                    if ticks > 0 && range.len() >= 2 * ticks {
                        inline.push(InlineSpan {
                            format: InlineFormat::Code,
                            open: range.start..range.start + ticks,
                            content: range.start + ticks..range.end - ticks,
                            close: range.end - ticks..range.end,
                        });
                    }
                }
                Event::InlineHtml(html) => {
                    styles.observe(&source, range);
                    if let Some((format, close)) = html_format(html) {
                        if close {
                            if let Some(index) =
                                html_stack.iter().rposition(|(kind, _)| *kind == format)
                            {
                                let (_, open) = html_stack.remove(index);
                                inline.push(InlineSpan {
                                    format,
                                    content: open.end..range.start,
                                    open,
                                    close: range.clone(),
                                });
                            }
                        } else {
                            html_stack.push((format, range.clone()));
                        }
                    }
                }
                _ => {}
            }
        }
        let mut html_tables = Vec::new();
        let mut html_fragments = Vec::new();
        let mut parsed_through = 0;
        for (event, range) in &events {
            if !matches!(event, Event::Start(Tag::HtmlBlock) | Event::Html(_)) || range.end <= parsed_through {
                continue;
            }
            if matches!(event, Event::Start(Tag::HtmlBlock)) {
                if super::html_table::raw_block(&source[range.clone()]) {
                    parsed_through = range.end;
                    continue;
                }
                let table = if let Some(slice) = context.table_slice.as_ref().filter(|s| s.html) {
                    super::html_table::HtmlTable::parse_page(&source, &context.table_header, slice)
                } else { super::html_table::HtmlTable::parse(&source, range.clone()) };
                if let Some(table) = table {
                    inline.extend(table.cells.iter().flat_map(|cell| cell.spans.clone()));
                    html_tables.push(table);
                    parsed_through = range.end;
                    continue;
                }
            }
            // 成功时跳过重复的逐行事件，整块无法投影时仍能单独恢复完整行。
            if let Some(fragments) = super::html_table::HtmlFragment::parse_all(&source, range.clone()) {
                parsed_through = range.end;
                for mut fragment in fragments {
                    inline.extend(fragment.cells.iter().flat_map(|cell| cell.spans.clone()));
                    for table in std::mem::take(&mut fragment.tables) {
                        inline.extend(table.cells.iter().flat_map(|cell| cell.spans.clone()));
                        html_tables.push(table);
                    }
                    html_fragments.push(fragment);
                }
            }
        }
        inline.sort_by_key(|span| (span.open.start, std::cmp::Reverse(span.close.end)));
        let styles = styles.finish();
        let blank_paragraphs = blank_paragraphs(&source, &events, &details, &styles, context.has_following_block);
        let content = Arc::new(ParsedContent {
            image_leases: crate::embedded_images::leases(&source, &events),
            image_bodies: crate::embedded_images::bodies(&source, &events),
            events,
            inline,
            styles,
            nodes,
            details,
            html_tables,
            html_fragments,
            blank_paragraphs,
        });
        Self { identity, source, context, content }
    }

    pub fn html_cells(&self) -> impl Iterator<Item = &super::html_table::Cell> {
        self.html_tables.iter().flat_map(|table| &table.cells)
            .chain(self.html_fragments.iter().flat_map(|fragment| &fragment.cells))
    }

    pub fn html_cell_at(&self, at: usize) -> Option<&super::html_table::Cell> {
        self.html_cells().find(|cell| cell.content.start <= at && at <= cell.content.end)
    }

    pub fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<ParsedContent>() + self.source.len() + self.context.table_header.len() + std::mem::size_of_val(self.context.table_sample_widths.as_ref())
            + std::mem::size_of_val(self.context.table_fixed_widths.as_ref())
            + self.context.code_slice.as_ref().map_or(0, |s| s.language.capacity())
            + self.html_fragments.iter().map(super::html_table::HtmlFragment::estimated_bytes).sum::<usize>()
            + self.context.reference_keys.capacity() * std::mem::size_of::<String>()
            + self.context.reference_keys.iter().map(String::capacity).sum::<usize>()
            + self.context.unresolved_references.capacity() * std::mem::size_of::<Range<usize>>()
            + self.context.inline_templates.capacity()
                * std::mem::size_of::<super::protocol::InlineTemplate>()
            + self.image_bodies.capacity() * std::mem::size_of::<crate::embedded_images::Body>()
            + self.image_leases.capacity() * std::mem::size_of::<Arc<crate::embedded_images::Lease>>()
            + self.image_leases.iter().map(|i| i.cost(&self.source)).sum::<usize>()
            + self.styles.estimated_bytes()
            + self.blank_paragraphs.capacity() * std::mem::size_of::<usize>()
            + self.events.capacity() * std::mem::size_of::<(Event<'static>, Range<usize>)>()
            + self
                .events
                .iter()
                .map(|(event, _)| match event {
                    Event::Text(s)
                    | Event::Code(s)
                    | Event::Html(s)
                    | Event::InlineHtml(s)
                    | Event::InlineMath(s)
                    | Event::DisplayMath(s)
                    | Event::FootnoteReference(s) => s.len(),
                    Event::Start(Tag::CodeBlock(pulldown_cmark::CodeBlockKind::Fenced(info))) => {
                        info.len()
                    }
                    Event::Start(
                        Tag::Link {
                            dest_url,
                            title,
                            id,
                            ..
                        }
                        | Tag::Image {
                            dest_url,
                            title,
                            id,
                            ..
                        },
                    ) => dest_url.len() + title.len() + id.len(),
                    Event::Start(Tag::FootnoteDefinition(s)) => s.len(),
                    Event::Start(Tag::Table(columns)) => {
                        columns.capacity() * std::mem::size_of::<pulldown_cmark::Alignment>()
                    }
                    _ => 0,
                })
                .sum::<usize>()
            + self.inline.capacity() * std::mem::size_of::<InlineSpan>()
            + self.nodes.capacity() * std::mem::size_of::<SemanticNode>()
            + self.details.capacity() * std::mem::size_of::<super::dialect::DetailsBlock>()
            + self
                .context
                .references
                .iter()
                .map(|(key, value)| {
                    key.capacity()
                        + value.destination.capacity()
                        + value.title.capacity()
                        + std::mem::size_of_val(value)
                        + std::mem::size_of::<String>()
                        + 4 * std::mem::size_of::<usize>()
                })
                .sum::<usize>()
            + self.context.ancestors.capacity()
                * std::mem::size_of::<super::protocol::AncestorContainer>()
            + self
                .context
                .ancestors
                .iter()
                .map(|ancestor| match ancestor {
                    super::protocol::AncestorContainer::Details { summary, .. } => {
                        summary.capacity()
                    }
                    _ => 0,
                })
                .sum::<usize>()
            + self.html_tables.iter().map(super::html_table::HtmlTable::estimated_bytes).sum::<usize>()
    }

    pub fn markers_for(&self, selection: &Range<usize>) -> Vec<Range<usize>> {
        // 表格中的脚注等原子对象保留整体映射，链接与正文共用选区展开规则。
        let mut tables: Vec<_> = self.nodes.iter().filter(|node| node.kind == "table")
            .map(|node| &node.source).chain(self.html_tables.iter().map(|table| &table.source)).collect();
        tables.sort_unstable_by_key(|range| range.start);
        let mut markers: Vec<_> = self.inline
            .iter()
            .filter(|span| span.intersects(selection))
            .filter(|span| {
                let next = tables.partition_point(|range| range.start <= span.open.start);
                if span.format == InlineFormat::Link || next == 0 || tables[next - 1].end < span.close.end { return true; }
                !super::html_table::atom_at(&self.source, span.open.start)
                    .is_some_and(|run| run.source == span.range())
            })
            .flat_map(|span| [span.open.clone(), span.close.clone()])
            .collect();
        if selection.is_empty() {
            // 尚未配对的行内标签没有 InlineSpan；输入结束符后仍须保留真实落点。
            for (event, range) in &self.events {
                if range.start <= selection.start && selection.start <= range.end
                    && matches!(event, Event::InlineHtml(html) if html_format(html).is_some())
                    && !self.inline.iter().any(|span| span.open == *range || span.close == *range)
                    && !markers.contains(range)
                {
                    markers.push(range.clone());
                }
            }
        }
        markers
    }

    /// 显示投影仍保留语义事件；只在真实语法位置插入当前需要显示的符号。
    pub fn display_events(&self, revealed: &[Range<usize>]) -> Vec<(Event<'static>, Range<usize>)> {
        // 只在显示事件中用资源键代替地址，原事件仍供复制、属性编辑和导出读取。
        let display = |event: &Event<'static>, at: usize| {
            if let Event::Start(Tag::Image { link_type, dest_url, title, id }) = event
                && crate::embedded_images::is_data(dest_url)
                && let Ok(index) = self.image_leases.binary_search_by_key(&at, |lease| lease.event_at) {
                return Event::Start(Tag::Image { link_type: *link_type, title: title.clone(), id: id.clone(),
                    dest_url: self.image_leases[index].display_key().to_owned().into() });
            }
            event.clone()
        };
        if revealed.is_empty() {
            if self.image_leases.is_empty() { return self.events.clone(); }
            return self.events.iter().map(|(event,range)| (display(event,range.start), range.clone())).collect();
        }
        let mut output = Vec::with_capacity(self.events.len() + revealed.len());
        let mut emitted = std::collections::HashSet::new();
        let revealed: std::collections::HashSet<_> =
            revealed.iter().map(|r| (r.start, r.end)).collect();
        let mut spans: std::collections::HashMap<_, Vec<&InlineSpan>> =
            std::collections::HashMap::new();
        for span in &self.inline {
            spans
                .entry((span.open.start, span.close.end))
                .or_default()
                .push(span);
        }
        for (event, range) in &self.events {
            if matches!(event, Event::InlineHtml(_))
                && revealed.contains(&(range.start, range.end))
                && emitted.insert((range.start, range.end))
            {
                output.extend(self.marker_events(range.clone()));
            }
            let relevant = spans
                .get(&(range.start, range.end))
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let before = relevant.iter().filter_map(|span| match event {
                Event::Start(tag) if tag_format(tag) == Some(span.format) => {
                    Some(span.open.clone())
                }
                Event::End(tag) if end_format(tag) == Some(span.format) => Some(span.close.clone()),
                Event::Code(_) if span.format == InlineFormat::Code => Some(span.open.clone()),
                _ => None,
            });
            for marker in before {
                if revealed.contains(&(marker.start, marker.end))
                    && emitted.insert((marker.start, marker.end))
                {
                    output.extend(self.marker_events(marker));
                }
            }
            output.push((display(event,range.start), range.clone()));
            if matches!(event, Event::Code(_)) {
                for span in relevant
                    .iter()
                    .filter(|span| span.format == InlineFormat::Code)
                {
                    let marker = span.close.clone();
                    if revealed.contains(&(marker.start, marker.end))
                        && emitted.insert((marker.start, marker.end))
                    {
                        output.push((
                            Event::Text(self.source[marker.clone()].to_owned().into()),
                            marker,
                        ));
                    }
                }
            }
        }
        output
    }

    fn marker_events(&self, marker: Range<usize>) -> impl Iterator<Item = (Event<'static>, Range<usize>)> {
        super::link_display::marker_parts(&self.source, marker).map(|(range, text)| (Event::Text(text.into_static()), range))
    }

    /// 编辑投影补回解析器省略的行尾空白和空段落，语义事件及原文保持不变。
    pub fn with_blank_paragraphs(
        &self,
        input: Vec<(Event<'static>, Range<usize>)>,
    ) -> Vec<(Event<'static>, Range<usize>)> {
        let mut output = Vec::with_capacity(input.len() + self.blank_paragraphs.len() * 3);
        let mut blanks = self.blank_paragraphs.iter().copied().peekable();
        let mut covered = 0usize;
        let mut quotes = QuoteGaps::default();
        let mut details_depth = 0;
        let append = |at: usize, output: &mut Vec<_>| {
            output.push((Event::Start(Tag::Paragraph), at..at));
            let end = at + self.source[at..].bytes().take_while(|byte| matches!(byte, b' ' | b'\t')).count();
            if end > at && (end == self.source.len() || matches!(self.source.as_bytes()[end], b'\r' | b'\n')) {
                output.push((Event::Text(self.source[at..end].to_owned().into()), at..end));
            }
            output.push((Event::End(TagEnd::Paragraph), at..at));
        };
        for (event, range) in input {
            if matches!(event, Event::End(TagEnd::FootnoteDefinition))
                && matches!(output.last(), Some((Event::Start(Tag::FootnoteDefinition(_)), _)))
            {
                // 空脚注没有 Paragraph 事件。将插入点放回脚注标号旁，避免首字组字时才移动。
                let line = self.source[range.clone()].split(['\r', '\n']).next().unwrap_or_default();
                append(range.start + line.len(), &mut output);
            }
            let depth = quotes.depth;
            quotes.observe(&self.source, &event, &range, |at| append(at, &mut output));
            // 同类列表即使隔着多个空行也只有一个 List。在下一个 Item 开始前，
            // 上一项的缩进和标记已退出，正好可放置与列表同层的空段落。
            // 折叠块的直接子块也按顶层排版，尾部空段须在 </details> 之前发出。
            if depth == details_depth || matches!(event, Event::Start(Tag::Item)) {
                while blanks.peek().is_some_and(|at| *at <= range.start) {
                    append(blanks.next().unwrap(), &mut output);
                }
            }
            // 紧凑写法、列表中的空折叠块可能没有可用的分隔行。标题后尚无正文事件时，
            // 仍给第一次输入保留落点，避免和已投影的空段或 Shift+Enter 重复。
            if matches!(event, Event::Html(_))
                && let Some((Event::Html(_), previous)) = output.last()
                && let Ok(index) = self.details.binary_search_by_key(&previous.start, |block| block.summary.start)
                && let Some(at) = self.details[index].empty_body_caret(&self.source)
            {
                append(at, &mut output);
            }
            // 硬换行的行尾空格属于 Markdown 标记，不补成可见正文或独立删除位置。
            if matches!(event, Event::SoftBreak | Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item))
                && covered < range.end
            {
                // 只补可见内容之后、换行或块结束之前的空白；不显露列表前缀、围栏等隐藏语法。
                let remaining = &self.source[covered..range.end];
                let spaces = remaining.bytes().take_while(|byte| matches!(byte, b' ' | b'\t')).count();
                let end = covered + spaces;
                if spaces > 0 && (end == range.end || matches!(self.source.as_bytes()[end], b'\r' | b'\n')) {
                    output.push((Event::Text(self.source[covered..end].to_owned().into()), covered..end));
                }
            }
            covered = covered.max(if matches!(event, Event::Start(_)) { range.start } else { range.end });
            if details_frame(&self.details, &event, &range).is_some() {
                if matches!(event, Event::Start(_)) { details_depth += 1; }
                else { details_depth -= 1; }
            }
            output.push((event, range));
        }
        for at in blanks {
            append(at, &mut output);
        }
        output
    }
}

/// 结构索引与编辑布局共用同一套引用空段规则。
#[derive(Default)]
pub(crate) struct QuoteGaps {
    depth: usize,
    stack: Vec<QuoteProjection>,
}

impl QuoteGaps {
    pub(crate) fn observe(&mut self, source: &str, event: &Event<'_>, range: &Range<usize>, append: impl FnMut(usize)) {
        if matches!(event, Event::End(TagEnd::BlockQuote(_))) {
            if let Some(quote) = self.stack.pop() {
                quote.blank_anchors(source, range.end, true, append);
            }
        } else if let Some(quote) = self.stack.last_mut().filter(|quote| quote.depth == self.depth) {
            quote.blank_anchors(source, range.start, false, append);
            quote.tail = range.end;
            quote.has_child = true;
        }
        if let Event::Start(Tag::BlockQuote(kind)) = event {
            self.stack.push(QuoteProjection { depth: self.depth + 1, tail: range.start, has_child: false, callout: kind.is_some() });
        }
        match event {
            Event::Start(_) => self.depth += 1,
            Event::End(_) => self.depth = self.depth.saturating_sub(1),
            _ => {}
        }
    }
}

struct QuoteProjection {
    depth: usize,
    tail: usize,
    has_child: bool,
    callout: bool,
}

impl QuoteProjection {
    /// 只扫描直接子块之间的间隙。正文前的空行逐行显示，正文后的引用标记行交替充当分隔行和输入行。
    fn blank_anchors(&self, source: &str, end: usize, closing: bool, mut append: impl FnMut(usize)) {
        let Some(gap) = source.get(self.tail..end) else { return; };
        let mut offset = self.tail;
        let mut separator = self.has_child;
        let mut last_separator = None;
        let mut saw_blank = false;
        for line in gap.split_inclusive('\n') {
            if !closing && !line.ends_with('\n') { break; } // 下个子块所在行的前缀。
            let text = line.trim_end_matches(['\r', '\n']);
            let anchor = offset + text.len();
            offset += line.len();
            if !text.contains('>') || !text.bytes().all(|b| matches!(b, b'>' | b' ' | b'\t')) {
                last_separator = None;
                separator = self.has_child;
                continue;
            }
            saw_blank = true;
            if separator {
                last_separator = Some(anchor);
            } else {
                append(anchor);
                last_separator = None;
            }
            if self.has_child { separator = !separator; }
        }
        if closing {
            if let Some(anchor) = last_separator {
                append(anchor);
            } else if self.callout && !self.has_child && !saw_blank {
                append(self.tail + gap.trim_end_matches(['\r', '\n']).len());
            }
        }
    }
}

/// 只把已识别的折叠块正文当作独立的 Markdown 区域，普通 HTML 仍作为一个整体。
fn details_frame<'a>(
    details: &'a [super::dialect::DetailsBlock], event: &Event<'_>, range: &Range<usize>,
) -> Option<&'a super::dialect::DetailsBlock> {
    if !matches!(event, Event::Start(Tag::HtmlBlock) | Event::End(TagEnd::HtmlBlock)) { return None; }
    details.binary_search_by_key(&range.start, |b| b.source.start).ok()
        .map(|i| &details[i]).filter(|b| b.source == *range)
}

fn blank_paragraphs(
    source: &str,
    events: &[(Event<'static>, Range<usize>)],
    details: &[super::dialect::DetailsBlock],
    styles: &super::style_boundaries::StyleBoundaries,
    has_following_block: bool,
) -> Vec<usize> {
    let mut roots: Vec<(Range<usize>, bool)> = Vec::new();
    let mut result = Vec::new();
    let mut depth = 0usize;
    let mut previous_item = None;
    for (event, range) in events {
        if let Some(start) = previous_item.take()
            && matches!(event, Event::Start(Tag::Item))
        {
            // 单个分隔空行只表示松列表。四个换行之间才有一个完整的空段。
            let end = super::commands::line_start(source, range.start);
            if let Some(item) = source.get(start..end) {
                let prefix = &source[end..range.start];
                let tail = item.trim_end_matches([' ', '\t', '\r', '\n', '>']).len();
                let mut blanks = item[tail..].split_inclusive('\n');
                let mut pos = start + tail + blanks.next().map_or(0, str::len);
                let mut count = 0;
                let mut anchor = 0;
                for line in blanks {
                    let raw = line.trim_end_matches(['\r', '\n']);
                    if raw.trim_end() != prefix.trim_end() {
                        count = 0;
                    } else {
                        count += 1;
                        if count % 2 == 0 { anchor = pos + raw.len(); }
                        else if count > 1 { result.push(anchor); }
                    }
                    pos += line.len();
                }
            }
        }
        if matches!(event, Event::End(TagEnd::Item)) { previous_item = Some(range.start); }
        let frame = if depth == 0 { details_frame(details, event, range) } else { None };
        if depth == 0 && (frame.is_some() || matches!(event, Event::Start(_) | Event::Rule | Event::DisplayMath(_))) {
            let closing = matches!(event, Event::End(_));
            let mut root = match frame {
                Some(block) if closing => block.body.end..block.source.end,
                Some(block) => block.source.start..block.body.start,
                None => range.clone(),
            };
            if matches!(event, Event::Start(Tag::List(_))) {
                // 解析器把退出列表后的空行归入列表范围；投影仍须保留这些空段落。
                let tail = range.start + source[range.clone()].trim_end_matches([' ', '\t', '\r', '\n']).len();
                if let Some(newline) = source[tail..range.end].find('\n') {
                    root.end = tail + newline + 1;
                }
            }
            // 闭围栏和 </details> 的事件范围截止在标记末尾，而普通段落包含行末换行。
            // 统一分隔符起点，避免空段落落到紧挨闭合标记的第一行。
            if !source[..root.end].ends_with('\n') {
                let tail = &source[root.end..];
                if tail.starts_with("\r\n") { root.end += 2; }
                else if tail.starts_with('\n') { root.end += 1; }
            }
            roots.push((root, closing));
        }
        if frame.is_some() { continue; }
        if matches!(event, Event::Start(Tag::CodeBlock(_) | Tag::HtmlBlock) | Event::HardBreak) {
            // 代码/HTML 和显式断行后的续行缩进属于正文，不能在容器外重复生成段落。
            if let Some((root, _)) = roots.last_mut() { root.end = root.end.max(range.end); }
        }
        match event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    let mut end = 0;
    let append_spaced_lines = |range: Range<usize>, result: &mut Vec<usize>| {
        let mut at = range.start;
        for line in source[range.clone()].split_inclusive('\n') {
            let text = line.trim_end_matches(['\r', '\n']);
            if (at == 0 || source.as_bytes()[at - 1] == b'\n')
                && (line.ends_with('\n') || range.end == source.len())
                && !text.is_empty()
                && text.bytes().all(|byte| matches!(byte, b' ' | b'\t'))
            {
                result.push(at);
            }
            at += line.len();
        }
    };
    for (root, closing) in &roots {
        let gap = &source[end..root.start];
        if gap.trim().is_empty() {
            let lines: Vec<_> = gap
                .match_indices('\n')
                .map(|(at, _)| end + at + 1)
                .collect();
            let skip = if end == 0 { 0 } else { 1 };
            for i in (skip..lines.len()).step_by(2) {
                // 闭合标签只需独占下一行，末个空段不需要再和它隔一个空行。
                if *closing || i + 1 < lines.len() {
                    result.push(if i == 0 { end } else { lines[i - 1] });
                }
            }
            // 只有隐藏样式的段落没有文字映射，需要一个空段落落点。
            // 分段前若已有一次软换行，输入行在这次旧换行之前。
            if !styles.is_empty() && source.as_bytes().get(root.start) == Some(&b'<') {
                let after = styles.skip(root.start, true);
                if after > root.start && after <= root.end && source[after..root.end].trim_end_matches(['\r', '\n']).is_empty() {
                    let anchor = if lines.len() >= 2 && (lines.len() - skip) % 2 == 1 {
                        lines[lines.len() - 2]
                    } else { root.start };
                    result.push(anchor);
                }
            }
            append_spaced_lines(end..root.start, &mut result);
        }
        end = root.end.max(end);
    }
    if source[end..].trim().is_empty() {
        let lines: Vec<_> = source[end..]
            .match_indices('\n')
            .map(|(at, _)| end + at + 1)
            .collect();
        if roots.is_empty() {
            result.push(0);
        }
        if has_following_block {
            // 非末窗口的尾部仍是块间分隔，和同一窗口内两个根块之间的规则一致。
            let skip = if roots.is_empty() { 0 } else { 1 };
            for i in (skip..lines.len()).step_by(2) {
                if i + 1 < lines.len() {
                    result.push(if i == 0 { end } else { lines[i - 1] });
                }
            }
        } else {
            // 已有块的首个终止换行在 root 内；文档末尾保留下一段落的真实光标。
            let skip = if roots.is_empty() { 1 } else { 0 };
            for i in (skip..lines.len()).step_by(2) {
                result.push(lines[i]);
            }
        }
        append_spaced_lines(end..source.len(), &mut result);
    }
    result.sort_unstable();
    result.dedup();
    result
}

fn tag_format(tag: &Tag<'_>) -> Option<InlineFormat> {
    match tag {
        Tag::Strong => Some(InlineFormat::Strong),
        Tag::Emphasis => Some(InlineFormat::Emphasis),
        Tag::Strikethrough => Some(InlineFormat::Strike),
        Tag::Superscript => Some(InlineFormat::Superscript),
        Tag::Subscript => Some(InlineFormat::Subscript),
        Tag::Link { .. } => Some(InlineFormat::Link),
        _ => None,
    }
}
fn end_format(tag: &TagEnd) -> Option<InlineFormat> {
    match tag {
        TagEnd::Strong => Some(InlineFormat::Strong),
        TagEnd::Emphasis => Some(InlineFormat::Emphasis),
        TagEnd::Strikethrough => Some(InlineFormat::Strike),
        TagEnd::Superscript => Some(InlineFormat::Superscript),
        TagEnd::Subscript => Some(InlineFormat::Subscript),
        TagEnd::Link => Some(InlineFormat::Link),
        _ => None,
    }
}

fn node_kind(tag: &Tag<'_>) -> &'static str {
    match tag {
        Tag::Paragraph => "paragraph",
        Tag::Heading { .. } => "heading",
        Tag::BlockQuote(_) => "quote",
        Tag::CodeBlock(_) => "code",
        Tag::List(_) => "list",
        Tag::Item => "item",
        Tag::Table(_) => "table",
        Tag::TableHead => "table-head",
        Tag::TableRow => "table-row",
        Tag::TableCell => "table-cell",
        Tag::HtmlBlock => "html",
        Tag::FootnoteDefinition(_) => "footnote",
        Tag::Image { .. } => "image",
        Tag::Link { .. } => "link",
        _ => "inline",
    }
}
fn html_format(html: &str) -> Option<(InlineFormat, bool)> {
    let tag = html.trim().to_ascii_lowercase();
    let close = tag.starts_with("</");
    let name = tag
        .trim_start_matches('<')
        .trim_start_matches('/')
        .split([' ', '\t', '>'])
        .next()?;
    let format = match name {
        "a" => InlineFormat::Link,
        "strong" | "b" => InlineFormat::Strong,
        "em" | "i" => InlineFormat::Emphasis,
        "code" => InlineFormat::Code,
        "u" | "ins" => InlineFormat::Underline,
        "mark" => InlineFormat::Highlight,
        "sup" => InlineFormat::Superscript,
        "sub" => InlineFormat::Subscript,
        "del" | "s" | "strike" => InlineFormat::Strike,
        _ => return None,
    };
    Some((format, close))
}
pub(crate) fn expand_script_text(
    source: &str,
    range: Range<usize>,
    output: &mut Vec<(Event<'static>, Range<usize>)>,
) {
    let bytes = source.as_bytes();
    let mut at = range.start;
    let mut plain = at;
    while at < range.end {
        let marker = bytes[at];
        let escaped = at > 0
            && bytes[..at]
                .iter()
                .rev()
                .take_while(|b| **b == b'\\')
                .count()
                % 2
                == 1;
        // 双等号只在原样文本中配对，排除转义、连续等号和两端空白。
        // 复用 mark 的显示与选区映射，不把 HTML 写进文件。
        if marker == b'=' && !escaped && at + 4 < range.end
            && (at == 0 || bytes[at - 1] != b'=') && bytes[at + 1] == b'='
            && bytes[at + 2] != b'='
            && let Some(len) = source[at + 2..range.end].find("==")
        {
            let end = at + 2 + len;
            let body = &source[at + 2..end];
            if !body.is_empty() && body.trim() == body && !body.ends_with('\\')
                && bytes.get(end + 2) != Some(&b'=')
            {
                if at > plain {
                    output.push((Event::Text(source[plain..at].to_owned().into()), plain..at));
                }
                output.push((Event::InlineHtml("<mark>".into()), at..at + 2));
                output.push((Event::Text(body.to_owned().into()), at + 2..end));
                output.push((Event::InlineHtml("</mark>".into()), end..end + 2));
                at = end + 2;
                plain = at;
                continue;
            }
        }
        if (marker == b'^' || marker == b'~')
            && !escaped
            && !(at > range.start && bytes[at - 1] == marker)
            && bytes.get(at + 1) != Some(&marker)
        {
            let close = (at + 1..range.end).find(|end| bytes[*end] == marker);
            if let Some(end) = close {
                let body = &source[at + 1..end];
                if !body.is_empty()
                    && !body.chars().any(char::is_whitespace)
                    && !body.contains('\\')
                    && bytes.get(end + 1) != Some(&marker)
                {
                    if at > plain {
                        output.push((Event::Text(source[plain..at].to_owned().into()), plain..at));
                    }
                    let (start, stop) = if marker == b'^' {
                        (Tag::Superscript, TagEnd::Superscript)
                    } else {
                        (Tag::Subscript, TagEnd::Subscript)
                    };
                    output.push((Event::Start(start), at..end + 1));
                    output.push((Event::Text(body.to_owned().into()), at + 1..end));
                    output.push((Event::End(stop), at..end + 1));
                    at = end + 1;
                    plain = at;
                    continue;
                }
            }
        }
        at += 1;
    }
    if plain < range.end {
        output.push((
            Event::Text(source[plain..range.end].to_owned().into()),
            plain..range.end,
        ));
    }
}

#[cfg(test)]
pub fn fixture(text: &str) -> ParsedWindow {
    ParsedWindow::parse(
        DocumentWindow {
            inline_templates: Vec::new(),
            document_id: "doc".into(),
            revision: 4,
            from_byte: 100,
            to_byte: 100 + text.len() as u64,
            text: text.into(),
        },
        "window",
        2,
        WindowContext::Complete,
    )
    .unwrap()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_formats_have_real_delimiter_ranges() {
        let parsed = fixture("中**粗*斜*体** <u>下划线</u> `code`");
        assert_eq!(parsed.inline.len(), 4);
        for span in &parsed.inline {
            assert!(parsed.source.is_char_boundary(span.open.start));
            assert!(span.open.end <= span.content.start && span.content.end <= span.close.start);
        }
        let caret = parsed.source.find("斜").unwrap();
        assert_eq!(parsed.markers_for(&(caret..caret)).len(), 4);
    }
    #[test]
    fn nomo_script_dialect_excludes_code_and_escapes() {
        let parsed = fixture("H~2~O x^2^ `x^2^` \\^literal\\^");
        assert_eq!(
            parsed
                .inline
                .iter()
                .filter(|s| s.format == InlineFormat::Subscript)
                .count(),
            1
        );
        assert_eq!(
            parsed
                .inline
                .iter()
                .filter(|s| s.format == InlineFormat::Superscript)
                .count(),
            1
        );
    }
    #[test]
    fn incomplete_context_is_never_silently_parsed() {
        let input = DocumentWindow {
            inline_templates: Vec::new(),
            document_id: "doc".into(),
            revision: 1,
            from_byte: 9,
            to_byte: 10,
            text: "x".into(),
        };
        assert!(matches!(
            ParsedWindow::parse(
                input,
                "w",
                0,
                WindowContext::Missing {
                    reason: "缺少引用定义".into()
                }
            ),
            Err(ControlError::NeedsContext(_))
        ));
    }
    #[test]
    fn fenced_code_keeps_literal_script_markers_and_crlf() {
        let parsed = fixture("```text\r\nH~2~O x^2^ **literal**\r\n```\r\n");
        assert!(parsed.inline.is_empty());
        let body: String = parsed
            .events
            .iter()
            .filter_map(|(event, _)| match event {
                Event::Text(s) => Some(s.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(body, "H~2~O x^2^ **literal**\n");
    }
    #[test]
    fn additional_empty_paragraphs_have_real_source_anchors() {
        for (source, expected) in [
            ("a\n\nb", vec![]),
            ("a\n\n\n\nb", vec![3]),
            ("\r\n\r\nb", vec![0]),
            ("a\n\n", vec![3]),
            ("", vec![0]),
        ] {
            let parsed = fixture(source);
            assert_eq!(parsed.blank_paragraphs, expected, "{source:?}");
            let events = parsed.with_blank_paragraphs(parsed.display_events(&[]));
            assert_eq!(
                events
                    .iter()
                    .filter(|(e, r)| r.is_empty() && matches!(e, Event::Start(Tag::Paragraph)))
                    .count(),
                expected.len()
            );
        }
    }

    #[test]
    fn issue_258_details_only_projects_extra_paragraphs_inside_the_body() {
        for eol in ["\n", "\r\n"] {
            for body in [
                "甲\n\n乙", "甲\n\n乙\n", "¦\n\n甲", "甲\n\n¦", "甲\n\n¦\n\n乙",
                "甲  \n\n¦\n\n¦", "甲  \n\n¦\n\n乙", "~~~\n甲\n\n\n\n乙\n~~~",
                "<details>\n<summary>内层</summary>\n\n¦\n\n甲\n\n¦\n</details>\n\n乙",
            ] {
                let marked = format!("<details open>\n<summary>标题</summary>\n\n{body}\n</details>\n\n后文").replace('\n', eol);
                let expected: Vec<_> = marked.match_indices('¦').enumerate().map(|(i, (at, _))| at - i * '¦'.len_utf8()).collect();
                let parsed = fixture(&marked.replace('¦', ""));
                assert_eq!(parsed.blank_paragraphs, expected, "{marked:?}");
                let events = parsed.with_blank_paragraphs(parsed.display_events(&[]));
                let anchors: Vec<_> = events.iter().filter_map(|(event, range)| {
                    (matches!(event, Event::Start(Tag::Paragraph)) && range.is_empty()).then_some(range.start)
                }).collect();
                assert_eq!(anchors, expected, "{marked:?}");
            }
        }
    }

    #[test]
    fn issue_258_empty_details_keep_one_input_position() {
        for marked in [
            "<details><summary>标题</summary>¦</details>",
            "<details>\n<summary>标题</summary>\n\n¦\n</details>",
            "- <details>\n  <summary>标题</summary>\n\n¦\n  </details>\n",
        ] {
            let at = marked.find('¦').unwrap();
            let parsed = fixture(&marked.replace('¦', ""));
            let positions: Vec<_> = parsed.with_blank_paragraphs(parsed.display_events(&[])).into_iter()
                .filter_map(|(event, range)| matches!(event, Event::Start(Tag::Paragraph)).then_some(range)).collect();
            assert_eq!(positions, [at..at], "{marked:?}");
        }
    }

    #[test]
    fn editing_empty_child_lists_keeps_real_source_and_excludes_code_and_plain_text() {
        for (source, items) in [
            ("- Parent\n  - ", 2),
            ("- Parent\r\n  1. ", 2),
            ("- Parent\n  12. ", 2),
            ("> - Parent\n>   - ", 2),
            ("- Parent\n  - \n    - ", 3),
            ("- Parent\n  - \n- Tail", 3),
        ] {
            let parsed = fixture(source);
            assert_eq!(&*parsed.source, source);
            assert_eq!(parsed.nodes.iter().filter(|node| node.kind == "item").count(), items, "{source:?}");
            assert!(!parsed.events.iter().any(|(event, _)| matches!(event, Event::Text(text) if text.contains('x'))));
            assert!(parsed.events.iter().any(|(event, span)| matches!(event, Event::Text(text) if text.is_empty()) && span.is_empty()));
        }
        for source in ["plain\n  - ", "~~~\n- Parent\n  - \n~~~", "- Parent\n  ~~~md\n  - \n  ~~~"] {
            let parsed = fixture(source);
            assert!(!parsed.events.iter().any(|(event, _)| matches!(event, Event::Text(text) if text.is_empty())), "{source:?}");
        }
        let source = "- Parent\n  - \n\n# 中文\n\n[链接](https://example.test)";
        let parsed = fixture(source);
        let heading = parsed.nodes.iter().find(|node| node.kind == "heading").unwrap();
        assert_eq!(heading.source.start, source.find("# 中文").unwrap());
        let link = parsed.inline.iter().find(|span| span.format == InlineFormat::Link).unwrap();
        assert_eq!(&source[link.content.clone()], "链接");
        let source = "<details>\n<summary>Title</summary>\n\n- Parent\n  - \n\n</details>\n\nTail";
        let parsed = fixture(source);
        assert_eq!(parsed.nodes.iter().filter(|node| node.kind == "item").count(), 2);
        assert_eq!(&source[parsed.details[0].source.clone()].trim(), &source[..source.find("\n\nTail").unwrap()].trim());
    }
    #[test]
    fn host_reference_context_resolves_without_prefixing_or_moving_source() {
        let text = "[说明][ref]";
        let mut context = ParseContext {
            structural_boundary: true,
            ..Default::default()
        };
        context.references.insert(
            "ref".into(),
            super::super::protocol::ReferenceTarget {
                destination: "https://example.com".into(),
                title: "外部定义".into(),
            },
        );
        let parsed = ParsedWindow::parse(
            DocumentWindow {
                inline_templates: Vec::new(),
                document_id: "doc".into(),
                revision: 1,
                from_byte: 1000,
                to_byte: 1000 + text.len() as u64,
                text: text.into(),
            },
            "w",
            1,
            WindowContext::Resolved(context),
        )
        .unwrap();
        assert!(parsed.events.iter().any(|(event,range)|matches!(event,Event::Start(Tag::Link{dest_url,..})if dest_url.as_ref()=="https://example.com")&&range.start==0));
        assert_eq!(&*parsed.source, text);
    }
    #[test]
    fn reveal_keeps_semantic_nodes_and_emits_each_delimiter_once() {
        let parsed = fixture("**bold *nested***");
        let at = parsed.source.find("nested").unwrap();
        let events = parsed.display_events(&parsed.markers_for(&(at..at)));
        assert!(matches!(&events[0].0, Event::Start(Tag::Paragraph)));
        let display: String = events
            .iter()
            .filter_map(|(e, _)| {
                if let Event::Text(s) = e {
                    Some(s.as_ref())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(display, &*parsed.source);
        assert!(
            events
                .iter()
                .any(|(event, _)| matches!(event, Event::Start(Tag::Strong)))
        );
    }
}
