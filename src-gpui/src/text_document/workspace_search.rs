//! 跨文件字面搜索。只保留一个解码块、跨块匹配余量和有上限的命中片段。
use super::{
    TextDocumentError, TextDocumentResult,
    markdown_search::{
        check_cancel,
        matcher::{literal, whole_match},
    },
};
use encoding_rs::{DecoderResult, Encoding, GBK, UTF_8};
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
            margin: query.chars().count() * 4 + CONTEXT + 4,
            whole,
        })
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
        match self.scan(&mut file, encoding, limit, cancel, progress) {
            Err(e) if bom.is_none() && e.code == "invalid-markdown-encoding" => {
                file.rewind()?;
                progress(&FileMatches::default());
                self.scan(file, GBK, limit, cancel, progress)
            }
            result => result,
        }
    }

    pub fn scan(
        &self,
        mut reader: impl Read,
        encoding: &'static Encoding,
        limit: usize,
        cancel: &AtomicBool,
        progress: Progress<'_>,
    ) -> TextDocumentResult<FileMatches> {
        let mut decoder = encoding.new_decoder_without_bom_handling();
        let mut raw = vec![0; BLOCK];
        let mut text = String::new();
        let mut result = FileMatches::default();
        let (mut base, mut line, mut next) = (0u64, 1u64, 0usize);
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
                text.floor_char_boundary(text.len().saturating_sub(self.margin))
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
                    result.hits.push(make_hit(&text, base, current_line, m.range()));
                }
            }
            if done {
                return Ok(result);
            }
            if result.total > 0 {
                progress(&result);
            }
            next = next.max(safe);
            let keep = text.floor_char_boundary(next.saturating_sub(CONTEXT + 4));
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

fn make_hit(text: &str, base: u64, line: u64, hit: Range<usize>) -> Hit {
    let left = text.ceil_char_boundary(hit.start.saturating_sub(CONTEXT));
    let right = text.floor_char_boundary((hit.end + CONTEXT).min(text.len()));
    let before = text[left..hit.start].rsplit(['\r', '\n']).next().unwrap_or("");
    let after = text[hit.end..right].split(['\r', '\n']).next().unwrap_or("");
    let matched = &text[hit.clone()];
    let mut excerpt = String::from(before);
    let end = matched.floor_char_boundary(matched.len().min(MARK));
    excerpt.push_str(&matched[..end].replace(['\r', '\n'], " "));
    if end < matched.len() {
        excerpt.push('…');
    }
    let highlight = before.len()..excerpt.len();
    excerpt.push_str(after);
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
