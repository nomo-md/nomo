//! 将原版 Nomo 的结构边界适配成有真实源码范围的事件，布局阶段无需再次解析。
use super::{nomo_syntax, protocol::ParseContext};
use crate::text_document::normalize_reference_label;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use std::{cell::RefCell, collections::BTreeSet, ops::Range};

#[derive(Clone, Debug)]
pub struct DetailsBlock {
    pub source: Range<usize>,
    pub summary: Range<usize>,
    pub body: Range<usize>,
    pub default_open: bool,
}
impl DetailsBlock {
    /// summary 保留完整标签供结构解析使用；输入落点只能位于标签内。
    pub fn title(&self, source: &str) -> Range<usize> {
        let Some(open) = nomo_syntax::html_tag(source, self.summary.start)
            .filter(|tag| tag.name == "summary" && !tag.closing) else { return self.summary.start..self.summary.start; };
        let end = source[open.end..self.summary.end].to_ascii_lowercase().rfind("</summary")
            .map_or(open.end, |at| open.end + at);
        open.end..end
    }

    /// 空正文使用标题分隔行之后的同一落点绘制光标和接收输入。
    pub fn empty_body_caret(&self, source: &str) -> Option<usize> {
        let body = &source[self.body.clone()];
        body.trim().is_empty().then(|| {
            self.body.start + body.match_indices('\n').take(2).last().map_or(0, |(at, _)| at + 1)
        })
    }

    pub fn unwrapped(&self, source: &str) -> String {
        let eol = super::commands::line_ending(source, self.source.start);
        let title = source[self.title(source)].trim();
        let body = source[self.body.clone()].trim_matches(['\r', '\n']);
        match (title.is_empty(), body.is_empty()) {
            (true, _) => body.to_owned(),
            (_, true) => title.to_owned(),
            _ => format!("{title}{eol}{eol}{body}"),
        }
    }
}
pub fn window_events(
    source: &str, offset: usize, document_start: bool, options: Options, context: &ParseContext,
    details: &mut Vec<DetailsBlock>, unresolved: &mut Vec<Range<usize>>, reference_keys: &mut BTreeSet<String>,
) -> Vec<(Event<'static>, Range<usize>)> {
    if matches!(context.paged_object.as_deref(), Some("fence" | "math_display" | "front_matter")) {
        // 布局直接绘制对象状态或属性摘要，不把对象正文重新解释成 Markdown。
        return Vec::new();
    }
    if context.table_slice.as_ref().is_some_and(|slice| slice.html) {
        let range = 0..source.len();
        return vec![(Event::Start(Tag::HtmlBlock), range.clone()), (Event::Html(source.to_owned().into()), range.clone()),
            (Event::End(TagEnd::HtmlBlock), range)];
    }
    if let Some(slice) = &context.code_slice {
        let start = if slice.preceding_bytes == 0 { super::nomo_syntax::line_end(source, 0) } else { 0 };
        let end = if slice.continues { source.len() } else {
            let trimmed = source.trim_end_matches(['\r','\n']);
            let last = trimmed.rfind(['\r','\n']).map_or(0, |pos| pos + 1);
            let line = trimmed[last..].trim();
            if line.len() >= slice.marker_count && line.bytes().all(|b| b == slice.marker) { last } else { source.len() }
        }.max(start);
        let range = 0..source.len();
        let kind = pulldown_cmark::CodeBlockKind::Fenced(slice.language.clone().into());
        return vec![(Event::Start(Tag::CodeBlock(kind)), range.clone()),
            (Event::Text(source[start..end].replace("\r\n", "\n").replace('\r', "\n").into()), start..end), (Event::End(TagEnd::CodeBlock), range)];
    }
    if let Some(level) = context.heading_level {
        let marker = format!("{} ", "#".repeat(usize::from(level)));
        let prefix = marker.len();
        let projected = format!("{marker}{source}");
        let local = |r: &mut Range<usize>| { *r = r.start.saturating_sub(prefix)..r.end.saturating_sub(prefix); };
        let mut parsed = events(&projected, 0, false, options, context, details, unresolved, reference_keys);
        for (_, range) in &mut parsed { local(range); }
        for range in unresolved { local(range); }
        return parsed;
    }
    if !context.table_slice.as_ref().is_some_and(|slice| slice.preceding_bytes > 0) {
        let mut result = events(source, offset, document_start, options, context, details, unresolved, reference_keys);
        if let Some(start) = context.list_start
            && let Some((Event::Start(Tag::List(Some(number))), _)) = result.first_mut() {
            *number = start;
        }
        return result;
    }
    // Only the parser sees the header. All editable events use bytes of the real window.
    let slice = context.table_slice.as_ref().unwrap();
    let leading = crate::text_document::table_projection(&context.table_header, slice.column_offset);
    let prefix = leading.len();
    let projected = format!("{leading}{source}");
    let parsed = events(&projected, 0, false, options, context, details, unresolved, reference_keys);
    let local = |r: Range<usize>| r.start.saturating_sub(prefix)..r.end.saturating_sub(prefix);
    unresolved.retain_mut(|range| {
        if range.end <= prefix { return false; }
        *range = local(range.clone()); true
    });
    for block in details {
        block.source = local(block.source.clone());
        block.summary = local(block.summary.clone());
        block.body = local(block.body.clone());
    }
    parsed.into_iter().filter_map(|(event, range)| {
        (range.end > context.table_header.len()).then(|| (event, local(range)))
    }).collect()
}

pub fn events(
    source: &str,
    offset: usize,
    document_start: bool,
    options: Options,
    context: &ParseContext,
    details: &mut Vec<DetailsBlock>,
    unresolved: &mut Vec<Range<usize>>,
    reference_keys: &mut BTreeSet<String>,
) -> Vec<(Event<'static>, Range<usize>)> {
    let details_body = details.last().is_some_and(|block| block.body.start == offset && block.body.end < block.source.end);
    let (projected, empty_items) = project_empty_inputs(source, options, document_start, details_body);
    if !empty_items.is_empty() {
        let details_from = details.len();
        let unresolved_from = unresolved.len();
        let mut projected_keys = BTreeSet::new();
        // 补齐父级空项后才可能识别下一层空子项。
        let mut result = events(&projected, offset, document_start, options, context, details, unresolved, &mut projected_keys);
        // 不完整的反引号、公式等可能跨过空行吞掉补位字符。只接受独立的文本事件。
        let mut targets = empty_items.iter().peekable();
        for (event, range) in &result {
            if let Some(target) = targets.peek()
                && range.start == offset + target.projected && range.len() == 1
                && matches!(event, Event::Text(t) if t.as_ref() == "x")
            { targets.next(); }
        }
        if targets.next().is_some() {
            details.truncate(details_from);
            unresolved.truncate(unresolved_from);
            return parse_events(source, offset, document_start, options, context, details, unresolved, reference_keys);
        }
        reference_keys.extend(projected_keys);
        let map = |at: usize| at - empty_items.partition_point(|item| offset + item.projected < at);
        for (event, range) in &mut result {
            if matches!(event, Event::Text(_)) {
                let index = empty_items.partition_point(|item| offset + item.projected < range.start);
                if let Some(item) = empty_items.get(index).filter(|item| offset + item.projected < range.end) {
                    *event = Event::Text("".into());
                    *range = offset + item.anchor..offset + item.anchor;
                    continue;
                }
            }
            *range = map(range.start)..map(range.end);
            if let Event::Start(Tag::List(Some(number))) = event {
                let index = empty_items.partition_point(|item| offset + item.marker < range.start);
                if let Some(original) = empty_items.get(index).filter(|item| offset + item.line <= range.start && range.start <= offset + item.marker)
                    .and_then(|item| item.number)
                { *number = original; }
            }
        }
        for block in &mut details[details_from..] {
            block.source = map(block.source.start)..map(block.source.end);
            block.summary = map(block.summary.start)..map(block.summary.end);
            block.body = map(block.body.start)..map(block.body.end);
        }
        for range in &mut unresolved[unresolved_from..] { *range = map(range.start)..map(range.end); }
        return result;
    }
    parse_events(source, offset, document_start, options, context, details, unresolved, reference_keys)
}

fn parse_events(
    source: &str,
    offset: usize,
    document_start: bool,
    options: Options,
    context: &ParseContext,
    details: &mut Vec<DetailsBlock>,
    unresolved: &mut Vec<Range<usize>>,
    reference_keys: &mut BTreeSet<String>,
) -> Vec<(Event<'static>, Range<usize>)> {
    let mut result = Vec::new();
    let front = if document_start {
        nomo_syntax::front_matter_end(source)
    } else {
        None
    };
    let from = front.unwrap_or(0);
    if let Some(end) = front {
        let range = offset..offset + end;
        result.push((Event::Start(Tag::HtmlBlock), range.clone()));
        result.push((Event::Html(source[..end].to_owned().into()), range.clone()));
        result.push((Event::End(TagEnd::HtmlBlock), range));
    }
    let pending_target = |link_type| {
        context.pending_references
            && matches!(
                link_type,
                pulldown_cmark::LinkType::Reference | pulldown_cmark::LinkType::Collapsed
            )
    };
    let keys = RefCell::new(BTreeSet::new());
    let mut resolve = |link: pulldown_cmark::BrokenLink<'_>| {
        let key = normalize_reference_label(&link.reference);
        keys.borrow_mut().insert(key.clone());
        if let Some(target) = context.references.get(&key) {
            Some((target.destination.clone().into(), target.title.clone().into()))
        } else if pending_target(link.link_type) {
            // 让解析器保留标签及其行内格式。空地址只承载事件，交互以独立待定范围为准。
            Some(("".into(), "".into()))
        } else {
            // 单独的 [文字] 也可能只是字面文本，不能提前隐藏括号。
            None
        }
    };
    let projected = nomo_syntax::project_comment_paragraphs(&source[from..], options);
    let math =
        nomo_syntax::project_math_with_links(&projected, options, |label, link_type| {
            pending_target(link_type)
                || context.references.contains_key(&normalize_reference_label(label))
        });
    let images = super::image_paths::project(math.as_ref(), &projected, options);
    let parser =
        Parser::new_with_broken_link_callback(&images.text, options, Some(&mut resolve));
    let mut skip: Option<Range<usize>> = None;
    for (mut event, range) in parser.into_offset_iter() {
        let range = images.original(range);
        let range = from + range.start..from + range.end;
        event = nomo_syntax::restore_inline_comment(source, math.restore(event), &range);
        if skip
            .as_ref()
            .is_some_and(|skip| skip.start <= range.start && range.start < skip.end)
        {
            continue;
        }
        if let Event::Start(Tag::Link { link_type, id, dest_url, title } | Tag::Image { link_type, id, dest_url, title }) = &mut event {
            if !matches!(link_type, pulldown_cmark::LinkType::Inline | pulldown_cmark::LinkType::Autolink | pulldown_cmark::LinkType::Email | pulldown_cmark::LinkType::WikiLink { .. }) {
                let key = normalize_reference_label(id);
                if context.pending_references && !context.references.contains_key(&key)
                    && matches!(link_type, pulldown_cmark::LinkType::ReferenceUnknown | pulldown_cmark::LinkType::CollapsedUnknown)
                {
                    unresolved.push(offset + range.start..offset + range.end);
                }
                if let Some(target) = context.references.get(&key) {
                    // 跨窗定义遵守全文首次定义，不能由窗口内较晚的同名定义覆盖。
                    *dest_url = target.destination.clone().into();
                    *title = target.title.clone().into();
                }
                keys.borrow_mut().insert(key);
            }
        }
        if matches!(event, Event::Start(Tag::HtmlBlock)) {
            if let Some(tag) = nomo_syntax::html_tag(source, range.start)
                .filter(|tag| tag.name == "br" && !tag.closing && tag.end <= range.end
                    && source[tag.end..range.end].trim().is_empty())
            {
                // 空段落中的单个 <br> 会被解析成 HTML 块，仍应作为可编辑的段内换行。
                let absolute = offset + range.start..offset + range.end;
                result.push((Event::Start(Tag::Paragraph), absolute.clone()));
                result.push((
                    Event::InlineHtml(source[range.start..tag.end].to_owned().into()),
                    offset + range.start..offset + tag.end,
                ));
                result.push((Event::End(TagEnd::Paragraph), absolute));
                skip = Some(range);
                continue;
            }
            let block = nomo_syntax::details(source, range.start).or_else(|| {
                if offset != 0 && context.paged_object.as_deref() != Some("details_open") { return None; }
                let body_from = nomo_syntax::details_body_start(source, range.start)?;
                Some(nomo_syntax::Details { body_from, body_to: source.len(), end: source.len() })
            });
            if let Some(block) = block {
                if let Some(opening) = nomo_syntax::html_tag(source, range.start) {
                    let mut child_context = context.clone();
                    child_context.paged_object = None;
                    for (label, target) in parser_definitions(&source[from..], options) {
                        child_context.references.entry(label).or_insert(target);
                    }
                    let summary_start = opening.end + source[opening.end..block.body_from].len()
                        - source[opening.end..block.body_from].trim_start().len();
                    let whole = range.start..block.end;
                    details.push(DetailsBlock {
                        source: offset + whole.start..offset + whole.end,
                        summary: offset + summary_start..offset + block.body_from,
                        body: offset + block.body_from..offset + block.body_to,
                        default_open: opening.attrs.contains_key("open"),
                    });
                    let absolute = offset + whole.start..offset + whole.end;
                    result.push((Event::Start(Tag::HtmlBlock), absolute.clone()));
                    result.push((
                        Event::Html(source[range.start..opening.end].to_owned().into()),
                        offset + range.start..offset + opening.end,
                    ));
                    result.push((
                        Event::Html(source[summary_start..block.body_from].to_owned().into()),
                        offset + summary_start..offset + block.body_from,
                    ));
                    result.extend(events(
                        &source[block.body_from..block.body_to],
                        offset + block.body_from,
                        false,
                        options,
                        &child_context,
                        details,
                        unresolved,
                        reference_keys,
                    ));
                    result.push((
                        // Close the layout frame at EOF even while its source tag is unfinished.
                        Event::Html(if block.body_to == block.end { "</details>".into() }
                            else { source[block.body_to..block.end].to_owned().into() }),
                        offset + block.body_to..offset + block.end,
                    ));
                    result.push((Event::End(TagEnd::HtmlBlock), absolute));
                    skip = Some(whole);
                    continue;
                }
            }
        }
        result.push((
            event.into_static(),
            offset + range.start..offset + range.end,
        ));
    }
    reference_keys.extend(keys.into_inner());
    result
}

struct EmptyInput {
    // 续行只补光标；空列表项还需检查父层并修正起号。
    continuation: bool,
    line: usize,
    marker: usize,
    insert: usize,
    anchor: usize,
    number: Option<u64>,
    projected: usize,
}

/// CommonMark 的空子项不能打断段落。临时补一个解析字符并映射回原文，维持编辑结构。
/// 仅有候选行时检查容器；投影及坐标表随本次窗口解析释放，不写回正文。
fn project_empty_inputs(
    source: &str, options: Options, document_start: bool, details_body: bool,
) -> (std::borrow::Cow<'_, str>, Vec<EmptyInput>) {
    if !source.contains('\n') { return (source.into(), Vec::new()); }
    let front = if document_start { nomo_syntax::front_matter_end(source).unwrap_or(0) } else { 0 };
    let mut candidates = Vec::new();
    let mut continuation_at: Option<usize> = None;
    let mut from = 0;
    for line in source.split_inclusive('\n') {
        let raw = line.trim_end_matches(['\r', '\n']);
        let prefix = raw.len() - raw.trim_start_matches([' ', '\t', '>']).len();
        let body = &raw[prefix..];
        let digits = body.bytes().take_while(u8::is_ascii_digit).count();
        let marker = if body.starts_with(['-', '+', '*']) { 1 }
            else if (1..=9).contains(&digits) && matches!(body.as_bytes().get(digits), Some(b'.' | b')')) { digits + 1 }
            else { 0 };
        // 上一行已为本行补位时，光标可能在缩进末尾，也可能在下一次断行的两空格前。
        // 两种情况都不能再把同一行识别成新的空段首行。
        let pending = continuation_at.take();
        let continued = pending.is_some_and(|at| from + prefix == at + 2);
        let empty_start = pending.is_none() && line.ends_with('\n') && raw.ends_with("  ") && from >= front
            && (marker > 0 && &body[marker..] == "   "
                // 空行可能只是已有 Markdown 的段间分隔，只在段首补首行。
                || body.is_empty() && (raw == "  " || raw.ends_with(">   ") || raw.ends_with(">  "))
                    && (from == 0 || source[..from - 1].rsplit('\n').next().unwrap_or("")
                        .trim_matches([' ', '\t', '\r', '>']).is_empty()));
        if empty_start {
            let anchor = from + raw.len() - 2;
            candidates.push(EmptyInput { continuation: true, line: from, marker: anchor,
                insert: anchor, anchor, number: None, projected: 0 });
        } else if from >= front && prefix > 0 && marker > 0 && body.len() > marker
            && body[marker..].bytes().all(|byte| matches!(byte, b' ' | b'\t'))
        {
            candidates.push(EmptyInput { continuation: false, line: from, marker: from + prefix, insert: from + prefix + marker + 1,
                anchor: from + raw.len(), number: if digits > 0 { body[..digits].parse().ok() } else { None }, projected: 0 });
        }
        // 空续行不会产生 HardBreak。只给编辑窗口的解析输入补一个字符，
        // 使尚未输入、中文预编辑、提交和取消时的段落与光标几何保持一致。
        let next = from + line.len();
        if from >= front && line.ends_with('\n') && raw.ends_with("  ")
            && (empty_start || continued || !body.is_empty() && (marker == 0 || !body[marker..].trim().is_empty()))
        {
            let following = source[next..].split(['\r', '\n']).next().unwrap_or("");
            let after = &source[next + following.len()..];
            let separator = if !following.is_empty() {
                false
            } else if details_body {
                // Enter 成对插入换行，Shift+Enter 只插入一个。当前换行之后，若空行
                // 延伸到正文末尾，还要算上模板为 </details> 保留的那次换行。
                let tail = after.trim_start_matches(['\r', '\n']);
                let breaks = after[..after.len() - tail.len()].matches('\n').count();
                if tail.is_empty() { breaks % 2 == 0 } else { breaks % 2 == 1 }
            } else {
                // 只有一个分隔空行时保留普通段界，不能把 a␠␠\n\nb 合并成一段。
                !after.is_empty() && !after.starts_with("\n\n") && !after.starts_with("\r\n\r\n")
            };
            if !separator && following.trim_matches([' ', '\t', '>']).is_empty()
                && raw[..prefix].matches('>').count() == following.matches('>').count()
            {
                let indent = if continued || empty_start && marker == 0 { prefix - 2 }
                    else if marker > 0 && body[marker..].starts_with(' ') {
                        let spaces = body[marker..].bytes().take_while(|b| *b == b' ').count();
                        prefix + marker + if empty_start || spaces > 4 { 1 } else { spaces }
                    } else { prefix };
                let keep = if following.len() == indent + 2 && following.ends_with("  ")
                    && !after.is_empty() { indent } else { following.len() };
                let anchor = next + keep;
                continuation_at = Some(anchor);
                candidates.push(EmptyInput { continuation: true, line: from, marker: from + raw.len() - 2,
                    insert: anchor, anchor, number: None, projected: 0 });
            }
        }
        from = next;
    }
    if candidates.is_empty() { return (source.into(), Vec::new()); }
    let math = nomo_syntax::project_math(source, options);
    enum Region { Item, Literal, Block }
    let mut literal_end = 0;
    let mut containers = Parser::new_ext(math.as_ref(), options).into_offset_iter().filter_map(|(event, range)| match event {
        Event::Start(Tag::Item) => Some((Region::Item, range)),
        Event::Start(Tag::CodeBlock(_)) => Some((Region::Literal, range)),
        Event::Start(Tag::HtmlBlock) if range.start >= literal_end => {
            // 折叠块正文由递归的 events 单独投影，外层不能抢先给空续行补位。
            literal_end = nomo_syntax::details(source, range.start).map_or(range.end, |block| block.end);
            Some((Region::Literal, range.start..literal_end))
        }
        // 未完成的子项 "- " 可能暂时被解析为 Setext 标题，仍需允许列表投影。
        Event::Start(Tag::Table(_) | Tag::Heading { .. }) | Event::DisplayMath(_) | Event::Code(_) => Some((Region::Block, range)),
        _ => None,
    }).peekable();
    let mut active = Vec::new();
    let mut items = Vec::new();
    for mut candidate in candidates {
        while containers.peek().is_some_and(|(_, range)| range.start <= candidate.insert) {
            let entry = containers.next().unwrap();
            if entry.1.end >= candidate.marker { active.push(entry); }
        }
        active.retain(|(_, range)| range.end >= candidate.marker);
        let inside = active.iter().any(|(item, range)| matches!(item, Region::Item) && range.start < candidate.line && candidate.marker < range.end);
        let covered = active.iter().any(|(item, range)| {
            match item {
                Region::Item => !candidate.continuation && super::commands::line_start(source, range.start) == candidate.line
                    && range.start <= candidate.marker && candidate.marker <= range.end,
                Region::Literal => range.contains(&candidate.marker),
                Region::Block => candidate.continuation && range.contains(&candidate.marker),
            }
        });
        if (inside || candidate.continuation) && !covered {
            candidate.projected = candidate.insert + items.len();
            items.push(candidate);
        }
    }
    drop(containers);
    // 只对不相交的源码范围做投影，冲突时仍可按原文解析。
    if items.is_empty() || items.windows(2).any(|pair| pair[0].insert > pair[1].marker) {
        return (source.into(), Vec::new());
    }
    let mut projected = String::with_capacity(source.len() + items.len());
    let mut from = 0;
    for item in &items {
        projected.push_str(&source[from..item.marker]);
        if item.number.is_some() {
            let digits = source[item.marker..].bytes().take_while(u8::is_ascii_digit).count();
            projected.push_str(&"0".repeat(digits - 1));
            projected.push('1');
            projected.push_str(&source[item.marker + digits..item.insert]);
        } else { projected.push_str(&source[item.marker..item.insert]); }
        projected.push('x');
        from = item.insert;
    }
    projected.push_str(&source[from..]);
    (projected.into(), items)
}
fn parser_definitions(
    source: &str,
    options: Options,
) -> Vec<(String, super::protocol::ReferenceTarget)> {
    let projected = nomo_syntax::project_comment_paragraphs(source, options);
    let math = nomo_syntax::project_math(&projected, options);
    let parser = Parser::new_ext(math.as_ref(), options);
    parser
        .reference_definitions()
        .iter()
        .map(|(label, target)| {
            (
                normalize_reference_label(label),
                super::protocol::ReferenceTarget {
                    destination: target.dest.to_string(),
                    title: target
                        .title
                        .as_ref()
                        .map(ToString::to_string)
                        .unwrap_or_default(),
                },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn latex_delimiters_render_through_editor_pipeline() {
        let source = "行内 \\(x_1+1\\)。\n\n\\[\n\\Phi_k=\\sum_{r=1}^4 p_k(r)u_r\n\\]\n";
        for source in [source.to_string(), format!("<details>\n<summary>公式</summary>\n\n{source}\n</details>\n")] {
            let parsed = crate::nomo_mark::parse::fixture(&source);
            assert_eq!(&*parsed.source, source);
            let mut inline = 0;
            let mut display = 0;
            for (event, range) in &parsed.events {
                let (tex, block) = match event {
                    Event::InlineMath(tex) => { inline += 1; (tex, false) },
                    Event::DisplayMath(tex) => { display += 1; (tex, true) },
                    _ => continue,
                };
                assert!(source[range.clone()].starts_with(if block { r"\[" } else { r"\(" }));
                assert!(source[range.clone()].ends_with(if block { r"\]" } else { r"\)" }));
                let (svg, depth) = crate::embeds::math_svg(tex, block, [0, 0, 0]).unwrap();
                assert!(depth.is_finite());
                let tree = resvg::usvg::Tree::from_str(&svg, &resvg::usvg::Options::default()).unwrap();
                let size = tree.size().to_int_size();
                let mut pixels = resvg::tiny_skia::Pixmap::new(size.width(), size.height()).unwrap();
                resvg::render(&tree, resvg::tiny_skia::Transform::identity(), &mut pixels.as_mut());
                assert!(pixels.pixels().iter().any(|pixel| pixel.alpha() != 0));
            }
            assert_eq!((inline, display), (1, 1));
        }
    }

    #[test]
    fn latex_delimiters_do_not_change_pending_reference_keys() {
        let source = r"[\(x\)][ref\(y\)]";
        let context = ParseContext { pending_references: true, ..Default::default() };
        let mut keys = BTreeSet::new();
        let parsed = events(source, 17, false, Options::ENABLE_MATH, &context,
            &mut Vec::new(), &mut Vec::new(), &mut keys);
        assert_eq!(keys, BTreeSet::from([normalize_reference_label(r"ref\(y\)")]));
        assert!(parsed.iter().any(|(event, range)| matches!(event, Event::InlineMath(tex) if tex.as_ref() == "x")
            && source[range.start - 17..range.end - 17] == *r"\(x\)"));
    }

    #[test]
    fn standalone_equal_formula_renders_through_editor_pipeline() {
        let formula = "$$\np_{\\theta,v}(z_v\\mid K,H,z_{<v})\n=\n\\frac{p_{0,v}(z_v\\mid z_{<v},K)\\exp f_\\theta(z_v;K,H,z_{<v})}{\\sum_{z\\in\\mathcal F_v}p_{0,v}(z\\mid z_{<v},K)\\exp f_\\theta(z;K,H,z_{<v})}\n$$\n";
        let quote = formula.lines().map(|line| format!("> {line}\n")).collect::<String>();
        let list = format!("- {}", formula.replace('\n', "\n  ").trim_end());
        for source in [
            formula.to_owned(), formula.replace('\n', "\r\n"), formula.replace('\n', "\r"), quote, list,
            format!("<details>\n<summary>Formula</summary>\n\n{formula}\n</details>\n"),
            format!("Real heading\n===\n\n{formula}\n"),
        ] {
            let parsed = crate::nomo_mark::parse::fixture(&source);
            assert_eq!(&*parsed.source, source);
            let math: Vec<_> = parsed.events.iter().filter_map(|(event, range)| match event {
                Event::DisplayMath(tex) => Some((tex.as_ref(), range)), _ => None,
            }).collect();
            assert_eq!(math.len(), 1, "{source:?}");
            assert!(math[0].0.contains('='));
            assert!(source[math[0].1.clone()].starts_with("$$"));
            assert!(source[math[0].1.clone()].ends_with("$$"));
            let (svg, depth) = crate::embeds::math_svg(math[0].0, true, [0, 0, 0])
                .expect("parsed formula must render through the native TeX engine");
            assert!(depth.is_finite());
            let tree = resvg::usvg::Tree::from_str(&svg, &resvg::usvg::Options::default()).unwrap();
            let size = tree.size().to_int_size();
            let mut pixels = resvg::tiny_skia::Pixmap::new(size.width() * 3, size.height() * 3).unwrap();
            pixels.fill(resvg::tiny_skia::Color::WHITE);
            resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(3.0, 3.0), &mut pixels.as_mut());
            assert!(pixels.pixels().iter().any(|pixel| pixel.alpha() != 0 && pixel.red() < 250));
            if source == formula {
                if let Some(out) = std::env::var_os("NOMO_EMBED_DUMP") {
                    let out = std::path::PathBuf::from(out);
                    std::fs::create_dir_all(&out).unwrap();
                    pixels.save_png(out.join("standalone-equals.png")).unwrap();
                }
            }
        }
    }

    #[test]
    fn math_control_space_in_markdown_preserves_source_and_spacing() {
        let expected = crate::embeds::math_svg(r"x\ y", true, [0; 3]).unwrap();
        for space in ["\n", "\r\n", "\r", "\t", " ", "\r\n       "] {
            let source = format!("$$\nx\\{space}y\n$$\n");
            let parsed = crate::nomo_mark::parse::fixture(&source);
            assert_eq!(parsed.source.as_ref(), source);
            let tex = parsed.events.iter().find_map(|(event, _)| match event {
                Event::DisplayMath(tex) => Some(tex.as_ref()), _ => None,
            }).unwrap();
            let actual = crate::embeds::math_svg(tex, true, [0; 3]).unwrap_or_else(|e| panic!("{tex:?}: {e}"));
            assert_eq!(actual, expected, "{space:?}");
        }
    }

    #[test]
    fn math_control_space_before_closing_delimiters() {
        for source in ["$$\nx\\\n$$\n", "$$\r\nx\\\r\n$$\r\n", "$$\nx\\ \n$$\n", r"\(x\ \)", "\\[\nx\\\n\\]\n"] {
            let parsed = crate::nomo_mark::parse::fixture(source);
            let tex = parsed.events.iter().find_map(|(event, _)| match event {
                Event::InlineMath(tex) | Event::DisplayMath(tex) => Some(tex.as_ref()), _ => None,
            }).unwrap_or_else(|| panic!("no formula in {source:?}"));
            assert!(crate::embeds::math_svg(tex, true, [0; 3]).is_ok(), "{source:?}: {tex:?}");
        }
    }

    #[test]
    fn math_projection_preserves_heading_inside_pending_reference_label() {
        let source = "[text][$$\nx\n=\ny\n$$]\n";
        let context = ParseContext {
            pending_references: true,
            ..Default::default()
        };
        let mut reference_keys = BTreeSet::new();
        let parsed = events(
            source,
            0,
            true,
            Options::ENABLE_MATH,
            &context,
            &mut Vec::new(),
            &mut Vec::new(),
            &mut reference_keys,
        );
        assert!(parsed.iter().any(|(event, range)| {
            matches!(event, Event::Start(Tag::Heading { .. }))
                && source[range.clone()].trim_end().ends_with('=')
        }));
        assert!(reference_keys.iter().all(|key| !key.chars().any(char::is_control)));
    }

    #[test]
    fn nested_details_use_original_boundaries_without_changing_source() {
        let mut text = "**中文**\r\n".to_owned();
        for _ in 0..12 {
            text = format!(
                "<details open>\r\n<summary>标题</summary>\r\n\r\n{text}\r\n</details>\r\n"
            );
        }
        let parsed = crate::nomo_mark::parse::fixture(&text);
        assert_eq!(parsed.details.len(), 12);
        assert_eq!(
            parsed
                .inline
                .iter()
                .filter(|span| span.format == crate::nomo_mark::parse::InlineFormat::Strong)
                .count(),
            1
        );
        assert_eq!(&*parsed.source, text);
        for block in &parsed.details {
            assert!(text[block.summary.clone()].starts_with("<summary>"));
            assert!(block.default_open);
        }
    }
    #[test]
    fn front_matter_is_recognized_only_at_document_start() {
        let source = "---\ntitle: test\n---\n\n# body\n";
        let input = crate::nomo_mark::protocol::DocumentWindow {
            inline_templates: Vec::new(),
            document_id: "d".into(),
            revision: 0,
            from_byte: 0,
            to_byte: source.len() as u64,
            text: source.into(),
        };
        let parsed = crate::nomo_mark::parse::ParsedWindow::parse(
            input,
            "w",
            0,
            crate::nomo_mark::protocol::WindowContext::Complete,
        )
        .unwrap();
        assert!(matches!(parsed.events[1].0, Event::Html(_)));
        assert_eq!(parsed.events[1].1, 0..20);
        assert!(
            parsed
                .events
                .iter()
                .any(|(event, _)| matches!(event, Event::Start(Tag::Heading { .. })))
        );
    }
}
