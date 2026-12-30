//! 语义块的键盘规则；只对当前完整结构提交局部补丁。
use super::{commands::{self, EditIntent, EditResult}, mapping::local_range, parse::ParsedWindow, protocol::*};
use std::ops::Range;

fn replace(parsed: &ParsedWindow, range: Range<usize>, text: String, caret: usize) -> EditResult {
    let base = parsed.identity.from_byte;
    EditResult { edits: vec![SourceEdit { from_byte: base + range.start as u64, to_byte: base + range.end as u64, inserted_text: text }],
        selection: DocumentSelection::caret(base + caret as u64), template_update: None }
}

/// 续写行和退格使用相同的判断，避免把并排图片中的最后一张当成正文里的行内图。
fn markdown_images_only(parsed: &ParsedWindow, range: Range<usize>) -> bool {
    let source = &*parsed.source;
    let mut end = range.start;
    for node in parsed.nodes.iter().filter(|node| node.kind == "image"
        && range.start <= node.source.start && node.source.end <= range.end)
    {
        if node.source.start < end { continue; }
        if !source[end..node.source.start].trim().is_empty() { return false; }
        let suffix = &source[node.source.end..range.end];
        let attributes = super::image_properties::markdown_attributes(suffix);
        end = node.source.end + attributes.map_or(0, |(length, _, _)| length);
    }
    end > range.start && source[end..range.end].trim().is_empty()
}

/// 文件尾部的编辑落点不改写原文；首次输入时才把必要分隔符并入同一事务。
pub(super) fn trailing_prefix(parsed: &ParsedWindow) -> Option<String> {
    use pulldown_cmark::{Event, Tag};
    if parsed.context.has_following_block || parsed.context.source_only || parsed.source.is_empty() { return None; }
    let source = &*parsed.source;
    let mut depth = 0usize;
    let mut last = None;
    for (event, range) in &parsed.events {
        if depth == 0 && matches!(event, Event::Start(_) | Event::Rule | Event::DisplayMath(_)) { last = Some((event, range)); }
        match event { Event::Start(_) => depth += 1, Event::End(_) => depth = depth.saturating_sub(1), _ => {} }
    }
    let (event, range) = last?;
    if parsed.blank_paragraphs.iter().any(|at| *at >= range.end) || !source[range.end..].trim().is_empty() { return None; }
    // 未换行的脚注定义仍可继续输入，包括刚打完冒号、空格和正在组字的状态。
    let special = matches!(event, Event::Rule | Event::DisplayMath(_) | Event::Start(Tag::Table(_) | Tag::HtmlBlock))
        || matches!(event, Event::Start(Tag::FootnoteDefinition(_))) && source.ends_with('\n')
        || matches!(event, Event::Start(Tag::CodeBlock(_)))
        || (matches!(event, Event::Start(Tag::Paragraph)) && {
            let raw = source[range.clone()].trim();
            if raw.starts_with("![") {
                markdown_images_only(parsed, range.clone())
            } else {
                super::image_properties::html_image_tag(source, range.clone()).is_some_and(|(image, _)| {
                    source[range.start..image.start].trim().is_empty() && source[image.end..range.end].trim().is_empty()
                })
            }
        });
    if !special { return None; }
    // CommonMark 会把独占一行的 <font>/<span> 开标签也解析成 HtmlBlock。
    // 行内 HTML 和尚未闭合的容器仍在输入中，不能把后续字符移到新段落。
    if matches!(event, Event::Start(Tag::HtmlBlock)) && !completed_html_block(&source[range.clone()]) { return None; }
    if matches!(event, Event::Start(Tag::CodeBlock(_))) {
        let raw = source[range.clone()].trim_end();
        let first = raw.lines().next()?.trim_start();
        let marker = first.chars().next()?;
        let count = first.chars().take_while(|c| *c == marker).count();
        if !matches!(marker, '`' | '~') || count < 3 || !raw.lines().last()?.trim().starts_with(&marker.to_string().repeat(count)) || !raw.contains('\n') { return None; }
    }
    let tail = &source[source.trim_end_matches(['\r', '\n']).len()..];
    Some(commands::line_ending(source, source.len()).repeat(2usize.saturating_sub(tail.bytes().filter(|b| *b == b'\n').count())))
}

/// 超长内嵌图单独成窗，紧邻空段的落点可能在下一窗口开头或首个换行后。
pub(super) fn leading_blank_boundary(parsed: &ParsedWindow, selection: DocumentSelection) -> Option<u64> {
    let base = parsed.identity.from_byte;
    if base == 0 || selection.anchor_byte != selection.head_byte || parsed.blank_paragraphs.first() != Some(&0) {
        return None;
    }
    let at = usize::try_from(selection.head_byte.checked_sub(base)?).ok()?;
    matches!(parsed.source.get(..at), Some("" | "\n" | "\r\n")).then_some(base)
}

fn image_before_empty_paragraph(parsed: &ParsedWindow, at: usize) -> Option<usize> {
    if parsed.blank_paragraphs.binary_search(&at).is_err()
        && (at != parsed.source.len() || parsed.context.has_following_block)
    {
        return None;
    }
    standalone_image_end(parsed, at, 2)
}

pub(super) fn shared_image_prefix(parsed: &ParsedWindow) -> Option<String> {
    let end = parsed.source.len();
    if parsed.context.has_following_block || standalone_image_end(parsed, end, 0) != Some(end) { return None; }
    trailing_prefix(parsed)
}

/// 空续写段落与紧邻的独立图片之间至多隔着一组段落分隔符。
pub(super) fn standalone_image_end(parsed: &ParsedWindow, at: usize, max_breaks: usize) -> Option<usize> {
    let source = &*parsed.source;
    let before = source[..at].trim_end_matches([' ', '\t', '\r', '\n']);
    let end = before.len();
    if !before.ends_with([')', ']', '}', '>'])
        || source[end..at].bytes().filter(|byte| *byte == b'\n').nth(max_breaks).is_some()
    {
        return None;
    }
    if let Some(image) = super::image_properties::image_range_at(parsed, end - 1)
        && image.end == end
    {
        let start = commands::line_start(source, image.start);
        let prefix = source[start..image.start].trim_start();
        if prefix.is_empty() || (prefix.starts_with("![") && markdown_images_only(parsed, start..end)) {
            return Some(end);
        }
    }

    // 对齐的 HTML 图片落在段落标签内，空续写行位于结束标签之外。
    let fragment = parsed.html_fragments.iter().find(|fragment| fragment.source.end == end && fragment.label == "<p>")?;
    let [cell] = fragment.cells.as_slice() else { return None; };
    let [run] = cell.runs.as_slice() else { return None; };
    matches!(run.atom, Some(super::html_table::InlineAtom::Image { .. })).then_some(run.source.end)
}

fn completed_html_block(source: &str) -> bool {
    let raw = source.trim();
    if raw.starts_with("<!--") { return raw.ends_with("-->"); }
    let Some(first) = super::nomo_syntax::html_tag(raw, 0) else { return false; };
    if first.closing { return false; }
    if matches!(first.name.as_str(), "hr" | "img") { return first.end == raw.len(); }
    if !matches!(first.name.as_str(), "table" | "details" | "div" | "p" | "blockquote" | "pre" | "ul" | "ol"
        | "section" | "article" | "aside" | "figure" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6") { return false; }
    let mut depth = 1usize;
    let mut cursor = first.end;
    while let Some(relative) = raw[cursor..].find('<') {
        let at = cursor + relative;
        if raw[at..].starts_with("<!--") {
            let Some(end) = raw[at..].find("-->") else { return false; };
            cursor = at + end + 3;
        } else if let Some(tag) = super::nomo_syntax::html_tag(raw, at) {
            cursor = tag.end;
            if tag.name == first.name {
                if tag.closing {
                    depth -= 1;
                    if depth == 0 { return cursor == raw.len(); }
                } else { depth += 1; }
            }
        } else { cursor = at + 1; }
    }
    false
}

fn move_to(parsed: &ParsedWindow, at: usize) -> EditResult {
    EditResult { edits: Vec::new(), selection: DocumentSelection::caret(parsed.identity.from_byte + at as u64), template_update: None }
}

/// 分隔线后的虚拟落点和回车落实的首个空段都允许退格，不能跨过额外空段。
fn delete_adjacent_rule(parsed: &ParsedWindow, at: usize) -> Option<EditResult> {
    let source = &*parsed.source;
    let before = source[..at].trim_end_matches(['\r', '\n']);
    if !before.trim_end_matches([' ', '\t']).ends_with(['-', '*', '_']) { return None; }
    let end = before.len();
    if end != at {
        let eof = at == source.len() && !parsed.context.has_following_block;
        if !eof && parsed.blank_paragraphs.binary_search(&at).is_err() { return None; }
        if source[end..at].bytes().filter(|&b| b == b'\n').nth(2).is_some() { return None; }
    }
    // Rule 的范围可能包含行末换行。只删到光标，保留后文的段落分隔。
    let (_, span) = parsed.events.iter().rfind(|(event, span)| matches!(event, pulldown_cmark::Event::Rule)
        && span.start < end && span.start + source[span.clone()].trim_end_matches(['\r', '\n']).len() == end)?;
    Some(replace(parsed, span.start..at, String::new(), span.start))
}

fn empty_heading(parsed: &ParsedWindow, at: usize) -> Option<(&super::parse::SemanticNode, usize)> {
    let source = &*parsed.source;
    if !source[..at].ends_with(['#', ' ', '\t']) && !source[at..].starts_with(['#', ' ', '\t']) { return None; }
    let node = parsed.nodes.iter().rfind(|node| node.kind == "heading" && node.source.start <= at && at <= node.source.end)?;
    let raw = source[node.source.clone()].trim_end_matches(['\r', '\n']);
    let end = node.source.start + raw.len();
    let raw = raw.trim_start_matches([' ', '\t']);
    let hashes = raw.bytes().take_while(|b| *b == b'#').count();
    let title = raw[hashes..].trim_matches([' ', '\t']);
    (at <= end && (1..=6).contains(&hashes) && title.bytes().all(|b| b == b'#')).then_some((node, end))
}

/// 删除一个标题只需两侧最多两个换行以及紧邻字符，跨窗口时宿主读取同一修订的相邻字节。
pub(super) fn remove_heading_line(mut cut: Range<u64>, before: &str, after: &str) -> EditResult {
    fn strip_eol(text: &str) -> Option<&str> {
        text.strip_prefix("\r\n").or_else(|| text.strip_prefix('\n'))
    }
    let mut separator = "";
    if cut.start == 0 {
        let mut rest = after;
        for _ in 0..2 {
            let Some(next) = strip_eol(rest) else { break };
            rest = next;
        }
        cut.end += (after.len() - rest.len()) as u64;
    } else {
        let mut rest = before;
        for _ in 0..2 {
            let Some(prev) = rest.strip_suffix('\n') else { break };
            rest = prev.strip_suffix('\r').unwrap_or(prev);
        }
        cut.start -= (before.len() - rest.len()) as u64;
        // 紧凑写法 A / ### / B 删除标题后，仍须保留 A、B 之间的段落边界。
        if cut.start > 0 && !rest.ends_with('\n')
            && strip_eol(after).is_some_and(|next| !next.is_empty() && strip_eol(next).is_none()) {
            separator = if before.ends_with("\r\n") { "\r\n" } else { "\n" };
        }
    }
    EditResult { edits: vec![SourceEdit { from_byte: cut.start, to_byte: cut.end, inserted_text: separator.into() }],
        selection: DocumentSelection::caret(cut.start), template_update: None }
}

fn delete_empty_heading(parsed: &ParsedWindow, at: usize) -> Option<EditResult> {
    let source = &*parsed.source;
    let (node, end) = empty_heading(parsed, at)?;
    if node.parent.is_some() {
        // 保留引用或列表自身的前缀和输入落点。
        return Some(replace(parsed, node.source.start..end, String::new(), node.source.start));
    }
    let start = commands::line_start(source, node.source.start);
    let base = parsed.identity.from_byte;
    Some(remove_heading_line(base + start as u64..base + end as u64, &source[..start], &source[end..]))
}

pub(super) fn window_edge_heading(parsed: &ParsedWindow, selection: DocumentSelection) -> Option<Range<u64>> {
    let base = parsed.identity.from_byte;
    if base == 0 && !parsed.context.has_following_block { return None; }
    let at = local_range(&parsed.source, base, selection.range()).ok()?;
    if !at.is_empty() { return None; }
    // 只有窗口首尾的根块可能缺少分隔符，普通退格不额外遍历节点。
    if ![parsed.nodes.first(), parsed.nodes.last()].into_iter().flatten().any(|node|
        node.kind == "heading" && node.parent.is_none() && node.source.start <= at.start && at.start <= node.source.end
    ) { return None; }
    let (node, end) = empty_heading(parsed, at.start)?;
    let start = commands::line_start(&parsed.source, node.source.start);
    (node.parent.is_none() && ((base > 0 && start < 5)
        || (parsed.context.has_following_block && parsed.source.len() - end < 5)))
        .then_some(base + start as u64..base + end as u64)
}

/// 引用正文边界需要同时保留可输入的行和相邻段落的 Markdown 分隔行。
fn quote_boundary_edit(parsed: &ParsedWindow, at: usize, quote: Range<usize>, body: usize, eol: &str, intent: &EditIntent) -> Option<EditResult> {
    let source = &*parsed.source;
    let start = commands::line_start(source, at);
    let before = &source[start..at];
    let (tail, following) = source[at..quote.end].split_once('\n').unwrap_or((&source[at..quote.end], ""));
    let at_end = tail.trim().is_empty();
    let at_start = before.bytes().all(|b| matches!(b, b'>' | b' ' | b'\t'));
    // 列表、标题等子块沿用自己的 Enter 规则；只在普通段落或引用自身的空行上补分隔。
    if parsed.nodes.iter().any(|node| node.kind != "paragraph" && node.source.contains(&at)
        && node.parent.is_some_and(|p| parsed.nodes[p].kind == "quote" && parsed.nodes[p].source.start == quote.start)) {
        return None;
    }
    let raw_prefix = commands::continuation(before);
    if source.as_bytes().get(quote.start) != Some(&b'>') { return None; }
    let opening_end = quote.start + 1 + source[quote.start + 1..].bytes().take_while(|b| matches!(b, b' ' | b'\t')).count();
    let opening = &source[commands::line_start(source, quote.start)..opening_end];
    // 懒续行可省略一层或多层 >；原段被拆开后，新段及后续正文都需要显式前缀。
    let missing_prefix = |line: &str| {
        let markers = line.bytes().take_while(|b| matches!(b, b'>' | b' ' | b'\t')).filter(|b| *b == b'>').count();
        opening.match_indices('>').nth(markers).filter(|_| opening.bytes().all(|b| matches!(b, b'>' | b' ' | b'\t')))
            .map_or("", |(i, _)| &opening[i..])
    };
    let missing = missing_prefix(before);
    if !at_start && !at_end && missing.is_empty() { return None; }
    let prefix = format!("{raw_prefix}{missing}");
    if !prefix.contains('>') || !prefix.bytes().all(|b| matches!(b, b'>' | b' ' | b'\t')) { return None; }
    let has_text = |s: &str| !s.trim_matches(['>', ' ', '\t', '\r', '\n']).is_empty();
    let line = format!("{eol}{prefix}");
    if at_start {
        let preceding = source.get(body..start).unwrap_or("");
        let leading = !has_text(preceding);
        if let EditIntent::Replace(text) = intent {
            let blanks = following.lines().position(has_text)?;
            if !leading && blanks > 0 { return None; }
            // 填入文字后，右侧原有的每个开头空段也需要一个分隔行。沿用各行自己的前缀，补丁大小与原间隙成正比。
            let mut inserted = format!("{text}{line}");
            for blank in following.lines().take(blanks) {
                inserted.push_str(eol);
                inserted.push_str(blank);
            }
            return Some(replace(parsed, at..at, inserted, at + text.len()));
        }
        if at_end && !has_text(following) {
            // 段尾 Enter 生成一行分隔和一行输入位置，退出时一并收回。只退出当前引用层。
            if following.is_empty() && let Some(previous) = source[..start].strip_suffix('\n') {
                let previous = previous.strip_suffix('\r').unwrap_or(previous);
                let previous_start = commands::line_start(previous, previous.len());
                if previous_start >= commands::line_start(source, body)
                    && let Some(marker) = before.rfind('>')
                    && previous[previous_start..].trim_end_matches([' ', '\t']) == before.trim_end_matches([' ', '\t'])
                {
                    let outer = &before[..marker];
                    let text = format!("{outer}{eol}{outer}");
                    let caret = previous_start + text.len();
                    return Some(replace(parsed, previous_start..quote.end, text, caret));
                }
            }
            return None;
        }
        let count = if leading { 1 }
            else if !at_end && preceding.lines().next_back().is_some_and(has_text) { 3 }
            else { 2 };
        let text = format!("{missing}{}", line.repeat(count));
        let caret = at + text.len();
        return Some(replace(parsed, at..at, text, caret));
    }
    // 下一行原本紧跟正文时，在新光标之后也补一个分隔行，输入后两侧仍各自成段。
    let next = following.lines().next().filter(|next| at_end && has_text(next));
    let caret = at + line.len() * 2;
    if let Some(next) = next {
        let next_start = quote.end - following.len();
        let text = format!("{}{}{}", line.repeat(3), &source[at..next_start], missing_prefix(next));
        Some(replace(parsed, at..next_start, text, caret))
    } else if !missing.is_empty() {
        Some(replace(parsed, at..at, line.repeat(2), caret))
    } else {
        None
    }
}

/// 仅将文首独立的 --- 作为属性入口，已有属性、其它窗口和源码输入不参与。
pub(super) fn starts_front_matter(parsed: &ParsedWindow, at: usize) -> bool {
    at == 3 && !parsed.context.source_only && parsed.identity.from_byte == 0 && parsed.source.starts_with("---")
        && (at == parsed.source.len() || parsed.source[at..].starts_with(['\r', '\n']))
        && super::nomo_syntax::front_matter_end(&parsed.source).is_none()
}

fn typed_block(parsed: &ParsedWindow, at: usize, eol: &str) -> Option<EditResult> {
    let source = &*parsed.source;
    if !source[at..].is_empty() && !source[at..].starts_with(['\r', '\n']) { return None; }
    let start = commands::line_start(source, at);
    let line = &source[start..at];
    if line.eq_ignore_ascii_case("[toc]") && parsed.nodes.iter().any(|n| {
        n.kind == "paragraph" && n.parent.is_none() && n.source.start == start
            && at <= n.source.end && source[at..n.source.end].trim().is_empty()
    }) && !parsed.inline.iter().any(|span| span.range().contains(&start)) {
        // 生成已有的自动目录容器，内容仍由后台大纲索引维护。
        let text = format!("<!-- toc -->{eol}<!-- /toc -->{eol}{eol}");
        let caret = start + text.len();
        return Some(replace(parsed, start..at, text, caret));
    }
    if !matches!(line, "---" | "***" | "___") || !parsed.events.iter().any(|(event, span)|
        matches!(event, pulldown_cmark::Event::Rule) && span.start == start && span.end >= at)
    { return None; }
    if starts_front_matter(parsed, at) {
        let existing = source[at..].bytes().take_while(|b| matches!(b, b'\r' | b'\n'))
            .filter(|&b| b == b'\n').take(2).count();
        let text = format!("{eol}---{}", eol.repeat(2 - existing));
        return Some(replace(parsed, at..at, text, at + eol.len()));
    }
    // 分隔线已有虚拟的块后落点，回车只需落实这一段。
    if at == source.len() {
        return Some(replace(parsed, at..at, eol.repeat(2), at + 2 * eol.len()));
    }
    None
}

pub(super) fn semantic(parsed: &ParsedWindow, selection: DocumentSelection, intent: &EditIntent) -> Option<EditResult> {
    let range = local_range(&parsed.source, parsed.identity.from_byte, selection.range()).ok()?;
    if !range.is_empty() { return None; }
    let at = range.start;
    let source = &*parsed.source;
    if matches!(intent, EditIntent::Backspace) {
        if let Some(result) = delete_adjacent_rule(parsed, at) { return Some(result); }
        if let Some(end) = image_before_empty_paragraph(parsed, at) {
            return Some(move_to(parsed, end));
        }
        if let Some(result) = delete_empty_heading(parsed, at) { return Some(result); }
    }
    let eol = commands::line_ending(source, at);
    if matches!(intent, EditIntent::ParagraphBreak) && let Some(result) = typed_block(parsed, at, eol) {
        return Some(result);
    }
    if at == source.len() {
        if let Some(prefix) = trailing_prefix(parsed) {
            let text = match intent {
                EditIntent::Replace(text) if !text.is_empty() => Some(format!("{prefix}{text}")),
                EditIntent::ParagraphBreak | EditIntent::Newline | EditIntent::SoftBreak => Some(format!("{prefix}{eol}{eol}")),
                EditIntent::Backspace | EditIntent::Delete => return Some(move_to(parsed, at)),
                _ => None,
            };
            if let Some(text) = text { let caret = at + text.len(); return Some(replace(parsed, at..at, text, caret)); }
        }
    }
    // 模板已留有块后空段时，直接移入该段，保留后续段落间距。
    if matches!(intent, EditIntent::InsertParagraph { before: false })
        && let Some(block) = parsed.nodes.iter().find(|n| n.parent.is_none() && n.source.contains(&at)
            && matches!(n.kind, "code" | "html"))
        && let Some(&after) = parsed.blank_paragraphs.iter().find(|&&pos| pos >= block.source.end)
        && source[block.source.end..after].bytes().all(|b| matches!(b, b'\r' | b'\n'))
    {
        return Some(move_to(parsed, after));
    }
    // 从内向外处理折叠块，退出只离开当前这一层。
    if let Some(block) = parsed.details.iter().filter(|b| b.source.start <= at && at < b.source.end).min_by_key(|b| b.source.len()) {
        let summary = block.title(source);
        let in_summary = summary.start <= at && at <= summary.end;
        if in_summary && matches!(intent, EditIntent::Newline | EditIntent::ParagraphBreak | EditIntent::SoftBreak) {
            let first = parsed.nodes.iter().filter(|n| n.source.start >= block.body.start && n.source.end <= block.body.end && matches!(n.kind, "paragraph" | "heading" | "code"))
                .min_by_key(|n| n.source.start);
            return Some(move_to(parsed, first.map_or_else(|| block.empty_body_caret(source).unwrap_or(block.body.start), |n| {
                if n.kind == "code" { source[n.source.clone()].find('\n').map_or(n.source.start, |p| n.source.start + p + 1) } else { n.source.start }
            })));
        }
        if in_summary && at == summary.start && matches!(intent, EditIntent::Backspace) {
            if source[summary.clone()].trim().is_empty() && source[block.body.clone()].trim().is_empty() {
                return Some(replace(parsed, block.source.clone(), String::new(), block.source.start));
            }
            return Some(move_to(parsed, at));
        }
        if in_summary && at == summary.end && matches!(intent, EditIntent::Delete) { return Some(move_to(parsed, at)); }
        if block.body.start <= at && at <= block.body.end {
            if source[block.body.start..at].trim().is_empty() && matches!(intent, EditIntent::Backspace) {
                return Some(move_to(parsed, summary.end));
            }
            let line = commands::line_start(source, at).max(block.body.start);
            if matches!(intent, EditIntent::ParagraphBreak | EditIntent::Newline)
                && source[line..at].trim().is_empty() && source[at..block.body.end].trim().is_empty() {
                let tail = &source[block.source.end..];
                let mut breaks = 0;
                let mut existing = 0;
                for (offset, byte) in tail.bytes().enumerate() {
                    if byte == b'\n' {
                        breaks += 1;
                        existing = offset + 1;
                        if breaks == 2 { break; }
                    } else if byte != b'\r' { break; }
                }
                let text = eol.repeat(2usize.saturating_sub(breaks));
                // 复用的换行也属于退出落点，不能把后续输入留在 </details> 后。
                let caret = block.source.end + text.len() + existing;
                return Some(replace(parsed, block.source.end..block.source.end, text, caret));
            }
        }
    }
    let fill_quote_line = matches!(source.as_bytes().get(at), Some(b'\r' | b'\n'))
        && matches!(at.checked_sub(1).and_then(|idx| source.as_bytes().get(idx)), Some(b'>' | b' ' | b'\t'))
        && matches!(intent, EditIntent::Replace(text) if !text.is_empty() && !text.contains(['\r', '\n']))
        && {
            let prefix = &source[commands::line_start(source, at)..at];
            prefix.contains('>') && prefix.bytes().all(|b| matches!(b, b'>' | b' ' | b'\t'))
        };
    if fill_quote_line || matches!(intent, EditIntent::ParagraphBreak | EditIntent::Newline | EditIntent::Backspace | EditIntent::Delete) {
        let quote = parsed.events.iter().filter_map(|(event, span)| {
            let pulldown_cmark::Event::Start(pulldown_cmark::Tag::BlockQuote(kind)) = event else { return None; };
            let end = span.start + source[span.clone()].trim_end_matches(['\r', '\n']).len();
            (span.start <= at && at <= end).then_some((kind, span.start..end))
        }).min_by_key(|(_, span)| span.len());
        if let Some((kind, span)) = quote {
            if kind.is_some() && at == span.end && !source[span.clone()].contains('\n')
                && matches!(intent, EditIntent::ParagraphBreak | EditIntent::Newline)
            {
                // 手写提示标记后的第一次 Enter 进入正文，已有空正文行才执行退出。
                let before = &source[commands::line_start(source, at)..at];
                let text = format!("{eol}{}", commands::continuation(before));
                let caret = at + text.len();
                return Some(replace(parsed, at..at, text, caret));
            }
            // 提示类型是容器标记；空正文退出或删除时一并移除，避免留下不可删除的标题。
            let body = if kind.is_some() {
                source[span.clone()].find('\n').map_or(span.end, |line| span.start + line + 1)
            } else { span.start };
            if fill_quote_line { return quote_boundary_edit(parsed, at, span, body, eol, intent); }
            // 检查原文，保留解析事件中不可见的引用定义、注释等用户内容。
            if source[body..span.end].bytes().all(|byte| matches!(byte, b'>' | b' ' | b'\t' | b'\r' | b'\n')) {
                let caret = span.start;
                return Some(replace(parsed, span, String::new(), caret));
            }
            if matches!(intent, EditIntent::ParagraphBreak) && at >= body
                && let Some(result) = quote_boundary_edit(parsed, at, span, body, eol, intent) {
                return Some(result);
            }
        }
    }
    if matches!(intent, EditIntent::ParagraphBreak | EditIntent::Newline) {
        if let Some(definition) = parsed.nodes.iter().find(|n| n.kind == "paragraph" && n.source.start == at)
            .and_then(|p| p.parent).map(|i| &parsed.nodes[i])
            .filter(|n| n.kind == "footnote" && n.parent.is_none() && commands::line_start(source, at) == n.source.start)
        {
            let start = definition.source.start;
            return Some(replace(parsed, start..start, eol.repeat(2), start));
        }
        if let Some(node) = parsed.nodes.iter().find(|n| n.kind == "heading" && n.source.start <= at && at <= n.source.end) {
            let raw = &source[node.source.clone()];
            let marker = raw.bytes().take_while(|b| *b == b'#').count();
            let content = node.source.start + marker + raw[marker..].len() - raw[marker..].trim_start_matches([' ', '\t']).len();
            if marker > 0 && at == content {
                return Some(replace(parsed, node.source.start..node.source.start, eol.repeat(2), node.source.start));
            }
        }
    }
    None
}

pub(super) fn indent(parsed: &ParsedWindow, selection: DocumentSelection, outdent: bool, unit: &str) -> Result<EditResult, ControlError> {
    if !matches!(unit, "  " | "    " | "\t") { return Err(ControlError::InvalidRange); }
    let range = local_range(&parsed.source, parsed.identity.from_byte, selection.range())?;
    let edits = commands::selected_lines(&parsed.source, range).into_iter().map(|line| {
        let text = &parsed.source[line.clone()];
        let trim = if !outdent { 0 } else if text.starts_with('\t') { 1 } else { text.bytes().take_while(|b| *b == b' ').count().min(unit.len()) };
        SourceEdit { from_byte: parsed.identity.from_byte + line.start as u64, to_byte: parsed.identity.from_byte + (line.start + trim) as u64,
            inserted_text: if outdent { String::new() } else { unit.into() } }
    }).collect::<Vec<_>>();
    Ok(EditResult { selection: commands::map_selection(selection, &edits), edits, template_update: None })
}

pub(super) fn adjust_heading(parsed: &ParsedWindow, selection: DocumentSelection, increase: bool) -> Result<EditResult, ControlError> {
    let range = local_range(&parsed.source, parsed.identity.from_byte, selection.range())?;
    let mut edits = Vec::new();
    for line in commands::selected_lines(&parsed.source, range) {
        if parsed.nodes.iter().any(|n| matches!(n.kind, "code" | "table" | "html") && n.source.contains(&line.start)) { continue; }
        let raw = &parsed.source[line.clone()];
        let hashes = raw.bytes().take_while(|b| *b == b'#').count();
        let level = if (1..=6).contains(&hashes) && raw.as_bytes().get(hashes).is_none_or(|b| b.is_ascii_whitespace()) { hashes } else { 0 };
        if !increase && level == 0 { continue; }
        let next = if increase { if level == 0 { 1 } else { level.saturating_sub(1).max(1) } } else { (level + 1).min(6) };
        if next == level { continue; }
        let consumed = if level > 0 { hashes + raw[hashes..].len() - raw[hashes..].trim_start_matches([' ', '\t']).len() } else { 0 };
        edits.push(SourceEdit { from_byte: parsed.identity.from_byte + line.start as u64, to_byte: parsed.identity.from_byte + (line.start + consumed) as u64, inserted_text: format!("{} ", "#".repeat(next)) });
    }
    Ok(EditResult { selection: commands::map_selection(selection, &edits), edits, template_update: None })
}

pub(super) fn toggle_rule(parsed: &ParsedWindow, selection: DocumentSelection) -> Result<EditResult, ControlError> {
    let range = local_range(&parsed.source, parsed.identity.from_byte, selection.range())?;
    for (event, span) in &parsed.events {
        if !matches!(event, pulldown_cmark::Event::Rule) { continue; }
        let selected = range.start <= span.start && span.end <= range.end;
        let adjacent = range.is_empty() && if range.start >= span.end { parsed.source[span.end..range.start].trim().is_empty() }
            else if range.start <= span.start { parsed.source[range.start..span.start].trim().is_empty() } else { true };
        if selected || adjacent { return Ok(replace(parsed, span.clone(), String::new(), span.start)); }
    }
    commands::apply(parsed, selection, EditIntent::InsertBlock("---".into()))
}

pub(super) fn triple_selection(parsed: &ParsedWindow, range: Range<usize>, source_mode: bool) -> Range<usize> {
    if source_mode {
        // 每个源码文本项是一条逻辑行；其末尾的真实换行也属于选区。
        let tail = &parsed.source[range.end..];
        let ending = if tail.starts_with("\r\n") { 2 } else { usize::from(tail.starts_with('\n')) };
        return range.start..range.end + ending;
    }
    if range.is_empty() { return range; }
    // 正文可能因硬换行或行内对象拆成多个排版项，按最内层文本块扩选。
    let node = parsed.nodes.iter().filter(|node| {
        matches!(node.kind, "paragraph" | "heading")
            && node.source.start <= range.start && range.end <= node.source.end
    }).min_by_key(|node| node.source.len());
    // 代码块每项是一条逻辑行，表格单元格也有自己的正文范围。
    node.map_or(range, |node| text_block_selection(parsed, &node.source))
}

/// 超长逻辑行可能被宿主拆成若干有界窗口，只在当前选区触及截断端时查询其余部分。
pub(super) fn logical_line_continuations(parsed: &ParsedWindow, range: &Range<usize>, source_mode: bool) -> (bool, bool) {
    if source_mode {
        return (parsed.context.starts_mid_line && range.start == 0,
            parsed.context.has_following_block && range.end == parsed.source.len() && !parsed.source.ends_with('\n'));
    }
    if let Some(slice) = &parsed.context.code_slice {
        return (slice.starts_mid_line && range.start == slice.body_start,
            slice.continues && range.end == slice.body_end && !parsed.source[..slice.body_end].ends_with('\n'));
    }
    (false, false)
}

pub(super) fn text_block_selection(parsed: &ParsedWindow, source: &Range<usize>) -> Range<usize> {
    use pulldown_cmark::{Event, Tag};
    let mut spans = parsed.events.iter().filter_map(|(event, range)| {
        if range.start < source.start || range.end > source.end { return None; }
        matches!(event, Event::Text(_) | Event::Code(_) | Event::InlineMath(_)
            | Event::Start(Tag::Image { .. }) | Event::FootnoteReference(_) | Event::InlineHtml(_)).then_some(range)
    });
    let Some(first) = spans.next() else { return source.clone(); };
    first.start..spans.fold(first.end, |end, range| end.max(range.end))
}

#[cfg(test)]
mod multi_click_tests {
    use super::*;

    #[test]
    fn triple_click_expands_text_to_its_paragraph_and_not_the_next_paragraph() {
        let paragraph = "hello **world**  \r\nsecond line";
        let source = format!("{paragraph}\r\n\r\nnext paragraph");
        let parsed = super::super::parse::fixture(&source);
        let hard_break = source.find("second line").unwrap();
        assert_eq!(triple_selection(&parsed, 0..11, false), 0..paragraph.len());
        assert_eq!(triple_selection(&parsed, hard_break..paragraph.len(), false), 0..paragraph.len());
        let next = source.find("next paragraph").unwrap();
        assert_eq!(triple_selection(&parsed, next..source.len(), false), next..source.len());
    }

    #[test]
    fn triple_click_source_keeps_logical_lines_and_complete_line_endings() {
        let source = "# heading\r\nhello_world\n\r\nlast";
        let parsed = super::super::parse::fixture(source);
        let second = source.find("hello_world").unwrap();
        let empty = second + "hello_world\n".len();
        let last = source.find("last").unwrap();
        assert_eq!(triple_selection(&parsed, 0..second - 2, true), 0..second);
        assert_eq!(triple_selection(&parsed, second..empty - 1, true), second..empty);
        assert_eq!(triple_selection(&parsed, empty..empty, true), empty..last);
        assert_eq!(triple_selection(&parsed, last..source.len(), true), last..source.len());
    }

    #[test]
    fn triple_click_semantic_code_range_does_not_expand_to_the_fence() {
        let source = "```\r\nhello_world\r\nsecond\r\n```";
        let parsed = super::super::parse::fixture(source);
        let start = source.find("hello_world").unwrap();
        let second = source.find("second").unwrap();
        let end = second + "second".len();
        assert_eq!(triple_selection(&parsed, start..second, false), start..second);
        assert_eq!(triple_selection(&parsed, second..end, false), second..end);
    }

    #[test]
    fn triple_click_extends_only_logical_lines_cut_by_window_boundaries() {
        let mut parsed = super::super::parse::fixture("fragment");
        parsed.context.starts_mid_line = true;
        parsed.context.has_following_block = true;
        assert_eq!(logical_line_continuations(&parsed, &(0..8), true), (true, true));
        assert_eq!(logical_line_continuations(&parsed, &(1..7), true), (false, false));
        assert_eq!(logical_line_continuations(&parsed, &(0..8), false), (false, false));

        parsed.context.code_slice = Some(crate::text_document::CodeSlice {
            preceding_bytes: 32_768, line_offset: 1, marker: b'`', marker_count: 3,
            language: "text".into(), body_start: 0, body_end: 8, starts_mid_line: true, continues: true,
        });
        assert_eq!(logical_line_continuations(&parsed, &(0..8), false), (true, true));
        assert_eq!(logical_line_continuations(&parsed, &(0..7), false), (true, false));
    }
}
