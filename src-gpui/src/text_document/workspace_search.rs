//! 跨文件字面搜索。只保留一个解码块、跨块匹配余量和有上限的命中片段。
use super::{
    TextDocumentError, TextDocumentResult,
    markdown_search::{
        check_cancel,
        matcher::{literal, whole_match},
    },
};
use encoding_rs::{DecoderResult, Encoding, GBK, UTF_8};
use pulldown_cmark::{Event, Parser};
use std::{
    fs::File,
    hash::{DefaultHasher, Hash, Hasher},
    io::{Read, Seek, SeekFrom},
    ops::Range,
    path::Path,
    sync::atomic::AtomicBool,
};

// 片段有效载荷最多约 0.7 MiB（每项两个 96 B 上下文、160 B 高亮和省略号）。
pub(crate) const MAX_HITS: usize = 2000;
pub(crate) const MAX_QUERY_BYTES: usize = 8192;
const BLOCK: usize = 64 * 1024;
const CONTEXT: usize = 96;
const MARK: usize = 160;
// 仅为解释命中所在行保留额外源码；最终片段仍受 CONTEXT 和 MARK 约束。
const MARKDOWN_CONTEXT: usize = 4096;

#[derive(Clone)]
pub(crate) struct Hit {
    pub line: u64,
    pub range: Range<u64>,
    pub excerpt: String,
    pub highlight: Range<usize>,
    pub context: Range<u64>,
    pub fingerprint: u64,
}

pub(crate) fn fingerprint(text: &str) -> u64 {
    let mut state = DefaultHasher::new();
    text.hash(&mut state);
    state.finish()
}

#[derive(Default)]
pub(crate) struct FileMatches {
    pub total: u64,
    pub hits: Vec<Hit>,
}

pub(crate) type Progress<'a> = &'a mut dyn FnMut(&FileMatches);

pub(crate) struct Pattern {
    expression: regex::Regex,
    margin: usize,
    whole: bool,
}

impl Pattern {
    pub fn new(query: &str, case: bool, whole: bool) -> TextDocumentResult<Self> {
        if query.is_empty() || query.len() > MAX_QUERY_BYTES {
            return Err(TextDocumentError::new("search-query-invalid", "搜索词长度超出范围"));
        }
        Ok(Self {
            expression: literal(query, case)?,
            margin: query.chars().count() * 4 + 4,
            whole,
        })
    }

    pub fn title_matches(&self, title: &str) -> Vec<Range<usize>> {
        self.expression.find_iter(title)
            .filter(|m| !self.whole || whole_match(title, m.start(), m.end()))
            .map(|m| m.range())
            .collect()
    }

    pub fn file(
        &self,
        path: &Path,
        limit: usize,
        cancel: &AtomicBool,
        progress: Progress<'_>,
    ) -> TextDocumentResult<FileMatches> {
        let mut file = if crate::webdav::is_remote(path) {
            let mirror = crate::webdav::offline::Offline::for_path(path)?;
            let _location = crate::webdav::offline::LOCATION.read().unwrap();
            mirror.read_file(path)?
        } else { File::open(path)? };
        let mut prefix = [0; 3];
        let n = file.read(&mut prefix)?;
        let bom = Encoding::for_bom(&prefix[..n]);
        let (encoding, skip) = bom.unwrap_or((UTF_8, 0));
        file.seek(SeekFrom::Start(skip as u64))?;
        match self.scan(&mut file, encoding, Some(path), limit, cancel, progress) {
            Err(e) if bom.is_none() && e.code == "invalid-markdown-encoding" => {
                file.rewind()?;
                progress(&FileMatches::default());
                self.scan(file, GBK, Some(path), limit, cancel, progress)
            }
            result => result,
        }
    }

    pub fn scan(
        &self,
        mut reader: impl Read,
        encoding: &'static Encoding,
        path: Option<&Path>,
        limit: usize,
        cancel: &AtomicBool,
        progress: Progress<'_>,
    ) -> TextDocumentResult<FileMatches> {
        let mut decoder = encoding.new_decoder_without_bom_handling();
        let mut raw = vec![0; BLOCK];
        let mut text = String::new();
        let mut result = FileMatches::default();
        let (mut base, mut line, mut next) = (0u64, 1u64, 0usize);
        let markdown = path.is_none_or(|path| path.extension().and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")));
        let mut preview = markdown.then(MarkdownPreview::default);
        let preview_context = if markdown { MARKDOWN_CONTEXT } else { CONTEXT };
        loop {
            check_cancel(cancel)?;
            let n = reader.read(&mut raw)?;
            let done = n == 0;
            text.reserve(
                decoder
                    .max_utf8_buffer_length_without_replacement(n)
                    .unwrap_or(n * 4 + 8),
            );
            let (status, _) = decoder.decode_to_string_without_replacement(&raw[..n], &mut text, done);
            if status != DecoderResult::InputEmpty {
                return Err(TextDocumentError::new("invalid-markdown-encoding", "文件编码无效"));
            }
            if text.as_bytes().contains(&0) {
                return Err(TextDocumentError::new("binary-document", "二进制文件"));
            }
            let safe = if done {
                text.len()
            } else {
                text.floor_char_boundary(text.len().saturating_sub(self.margin + preview_context))
            };
            let mut counted = 0;
            let mut current_line = line;
            while let Some(m) = self.expression.find_at(&text, next) {
                if m.start() >= safe {
                    break;
                }
                next = m.end();
                if self.whole && !whole_match(&text, m.start(), m.end()) {
                    continue;
                }
                result.total += 1;
                if result.hits.len() < limit {
                    current_line += line_breaks(&text, counted..m.start());
                    counted = m.start();
                    let displayed = preview.as_mut().and_then(|preview| preview.excerpt(&text, m.range(), done));
                    result.hits.push(make_hit(&text, base, current_line, m.range(), displayed));
                }
            }
            if done {
                return Ok(result);
            }
            if result.total > 0 {
                progress(&result);
            }
            next = next.max(safe);
            let keep = text.floor_char_boundary(next.saturating_sub(preview_context + 4));
            if let Some(preview) = &mut preview { preview.discard(&text, keep); }
            line += line_breaks(&text, 0..keep);
            text.drain(..keep);
            base += keep as u64;
            next -= keep;
        }
    }
}

fn line_breaks(text: &str, range: Range<usize>) -> u64 {
    let bytes = text.as_bytes();
    range
        .filter(|&i| bytes[i] == b'\n' || (bytes[i] == b'\r' && bytes.get(i + 1) != Some(&b'\n')))
        .count() as u64
}

fn make_hit(text: &str, base: u64, line: u64, hit: Range<usize>, displayed: Option<(String, Range<usize>)>) -> Hit {
    let left = text.ceil_char_boundary(hit.start.saturating_sub(CONTEXT));
    let right = text.floor_char_boundary((hit.end + CONTEXT).min(text.len()));
    let (excerpt, highlight) = displayed.unwrap_or_else(|| {
        let before = text[left..hit.start].rsplit(['\r', '\n']).next().unwrap_or("");
        let after = text[hit.end..right].split(['\r', '\n']).next().unwrap_or("");
        bounded_excerpt(before, &text[hit.clone()], after)
    });
    let context = base + left as u64..base + right as u64;
    Hit {
        line,
        range: base + hit.start as u64..base + hit.end as u64,
        excerpt,
        highlight,
        context,
        fingerprint: fingerprint(&text[left..right]),
    }
}

fn bounded_excerpt(before: &str, matched: &str, after: &str) -> (String, Range<usize>) {
    let before = &before[before.ceil_char_boundary(before.len().saturating_sub(CONTEXT))..];
    let after = &after[..after.floor_char_boundary(after.len().min(CONTEXT))];
    let mut excerpt = String::from(before);
    let end = matched.floor_char_boundary(matched.len().min(MARK));
    excerpt.push_str(&matched[..end].replace(['\r', '\n'], " "));
    if end < matched.len() {
        excerpt.push('…');
    }
    let highlight = before.len()..excerpt.len();
    excerpt.push_str(after);
    (excerpt, highlight)
}

// 按扫描顺序记录行首及围栏状态，跨解码块时不把代码中的 Markdown 当成格式语法。
#[derive(Default)]
struct MarkdownPreview {
    line_start: usize,
    continued_line: bool,
    fence: Option<(u8, usize)>,
}

impl MarkdownPreview {
    fn advance(&mut self, text: &str, before: usize) {
        while self.line_start < before {
            let Some(offset) = text[self.line_start..before].find(['\r', '\n']) else { break; };
            let end = self.line_start + offset;
            if !self.continued_line {
                if let Some((marker, count, closing)) = super::structure_index::scanner::fence(&text[self.line_start..end]) {
                    match self.fence {
                        Some((old, length)) if marker == old && count >= length && closing => self.fence = None,
                        None => self.fence = Some((marker, count)),
                        _ => {}
                    }
                }
            }
            self.continued_line = false;
            self.line_start = end + 1 + usize::from(text.as_bytes().get(end..end + 2) == Some(b"\r\n"));
        }
    }

    fn discard(&mut self, text: &str, keep: usize) {
        self.advance(text, keep);
        if self.line_start < keep {
            self.continued_line = true;
            self.line_start = keep;
        }
        self.line_start -= keep;
    }

    fn excerpt(&mut self, text: &str, hit: Range<usize>, eof: bool) -> Option<(String, Range<usize>)> {
        self.advance(text, hit.start);
        if self.fence.is_some() || self.continued_line || self.line_start > hit.start
            || hit.start - self.line_start > MARKDOWN_CONTEXT || text[hit.clone()].contains(['\r', '\n']) {
            return None;
        }
        let right = text.floor_char_boundary((hit.end + MARKDOWN_CONTEXT).min(text.len()));
        let line_end = text[hit.end..right].find(['\r', '\n']).map(|offset| hit.end + offset)
            .or_else(|| (eof && right == text.len()).then_some(right))?;
        readable_line(&text[self.line_start..line_end], hit.start - self.line_start..hit.end - self.line_start)
    }
}

fn readable_line(line: &str, hit: Range<usize>) -> Option<(String, Range<usize>)> {
    let mut text = String::new();
    let mut highlight: Option<Range<usize>> = None;
    let options = super::structure_index::parser::options();
    for (event, source) in Parser::new_ext(line, options).into_offset_iter() {
        let value = match event {
            Event::Text(value) | Event::Code(value) | Event::InlineMath(value)
            | Event::DisplayMath(value) | Event::FootnoteReference(value) => value,
            _ => continue,
        };
        // 只有可直接回映到源码的文本才用于高亮。链接地址、标记和其他隐藏匹配保留原始片段。
        if let Some(offset) = line[source.clone()].find(value.as_ref()) {
            let start = source.start + offset;
            let from = hit.start.max(start);
            let to = hit.end.min(start + value.len());
            if from < to {
                let displayed = text.len() + from - start..text.len() + to - start;
                if let Some(range) = &mut highlight { range.end = displayed.end; }
                else { highlight = Some(displayed); }
            }
        }
        text.push_str(&value);
    }
    let highlight = highlight?;
    Some(bounded_excerpt(text[..highlight.start].trim_start(), &text[highlight.clone()], text[highlight.end..].trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search(source: &str, query: &str, path: &str) -> FileMatches {
        Pattern::new(query, false, false).unwrap().scan(
            source.as_bytes(), UTF_8, Some(Path::new(path)), MAX_HITS, &AtomicBool::new(false), &mut |_| {},
        ).unwrap()
    }

    #[test]
    fn readable_markdown_link_preview_keeps_original_highlight_and_source_range() {
        let label = "01_基础与节点/03_2000标题与目录.md";
        // 编码地址超出原来的 96 B 片段，搜索结果仍应显示完整的链接标签。
        let url = format!("01_{}/03_%E6%A0%87%E9%A2%98.md", "%E5%9F%BA%E7%A1%80".repeat(12));
        let row = format!("| [{label}]({url}) | **测试** |\r\n");
        let source = format!("{}\n{row}", "x".repeat(BLOCK - 20));
        let found = search(&source, "2000标题", "sample.md");
        assert_eq!(found.total, 1);
        let hit = &found.hits[0];
        assert_eq!(hit.line, 2);
        assert!(hit.excerpt.contains(label));
        assert!(!hit.excerpt.contains("%E5"));
        assert!(!hit.excerpt.contains("**"));
        assert_eq!(&hit.excerpt[hit.highlight.clone()], "2000标题");
        assert_eq!(&source[hit.range.start as usize..hit.range.end as usize], "2000标题");
        assert_eq!(hit.fingerprint, fingerprint(&source[hit.context.start as usize..hit.context.end as usize]));
    }

    #[test]
    fn literal_search_previews_preserve_hidden_matches_plain_files_and_fenced_code() {
        let source = "## **标题** `[代码]` [链接](https://example.com)\n";
        let headline = search(source, "标题", "sample.md");
        assert_eq!(headline.hits[0].excerpt, "标题 [代码] 链接");
        assert_eq!(&headline.hits[0].excerpt[headline.hits[0].highlight.clone()], "标题");
        let hidden = search(source, "example.com", "sample.md");
        assert_eq!(&hidden.hits[0].excerpt[hidden.hits[0].highlight.clone()], "example.com");
        assert!(hidden.hits[0].excerpt.contains("https://"));
        let plain = search(source, "标题", "manifest.json");
        assert!(plain.hits[0].excerpt.contains("**标题**"));

        let fenced = format!("```md\n{}\n[标题](url)\n```\n[标题](url)\n", "x".repeat(BLOCK + 16));
        let found = search(&fenced, "标题", "sample.md");
        assert_eq!(found.total, 2);
        assert_eq!(found.hits[0].excerpt, "[标题](url)");
        assert_eq!(found.hits[1].excerpt, "标题");
    }
}
