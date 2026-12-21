//! Markdown 字面量搜索：工作正文始终留在 Rust，检查点只保存可恢复的扫描位置。
use super::{SearchMatch, SearchQuery};
use crate::text_document::{TextDocumentError, TextDocumentResult, chunk_reader::DocumentSnapshot};
use regex::{Regex, RegexBuilder};
use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};

pub(super) const CHUNK_BYTES: usize = 64 * 1024;
pub(super) const CHECKPOINT_LIMIT: usize = 4096;

#[derive(Clone, Copy, Debug, Default)]
pub(in crate::text_document) struct Checkpoint {
    pub byte: u64,
    pub count: u64,
    images: ImageScan,
}

pub(in crate::text_document) struct Matcher {
    expression: Option<Regex>,
    margin: usize,
    whole_word: bool,
    source_mode: bool,
}
pub(in crate::text_document) struct ScanResult {
    pub count: u64,
    pub checkpoints: Vec<Checkpoint>,
}

pub(in crate::text_document) fn check_cancel(cancel: &AtomicBool) -> TextDocumentResult<()> {
    if cancel.load(Ordering::Acquire) {
        Err(TextDocumentError::new("task-cancelled", "搜索替换任务已取消"))
    } else {
        Ok(())
    }
}

fn word(c: char) -> bool {
    static WORD: OnceLock<Regex> = OnceLock::new();
    let mut bytes = [0; 4];
    WORD.get_or_init(|| Regex::new(r"^[\p{L}\p{N}_]$").expect("constant word class"))
        .is_match(c.encode_utf8(&mut bytes))
}

pub(in crate::text_document) fn literal(query: &str, case_sensitive: bool) -> TextDocumentResult<Regex> {
    RegexBuilder::new(&regex::escape(query))
        .case_insensitive(!case_sensitive)
        .unicode(true)
        .build()
        .map_err(|e| TextDocumentError::new("search-query-invalid", e.to_string()))
}

pub(in crate::text_document) fn whole_match(text: &str, start: usize, end: usize) -> bool {
    !text[..start].chars().next_back().is_some_and(word) && !text[end..].chars().next().is_some_and(word)
}

// 搜索、替换和格式检查共用扫描器。检查点记录跨页编码与代码围栏，不在每个结果页回扫文档。
#[derive(Clone, Copy, Default, Debug)]
pub(in crate::text_document) struct ImageScan {
    fence: Option<(u8, usize)>,
    inline_ticks: usize,
    line_started: bool,
    image: bool,
    reference: bool,
    html: bool,
    body: bool,
    header_remaining: usize,
}
impl ImageScan {
    pub(in crate::text_document) fn scan(&mut self, text: &str, mut at: usize, end: usize) -> Vec<std::ops::Range<usize>> {
        let mut hidden = Vec::new();
        let bytes = text.as_bytes();
        while at < end {
            if self.header_remaining > 0 {
                let n = self.header_remaining.min(end - at);
                at += n;
                self.header_remaining -= n;
                if self.header_remaining == 0 {
                    self.body = true;
                }
                continue;
            }
            if self.body {
                let n = bytes[at..]
                    .iter()
                    .take_while(|b| b.is_ascii_alphanumeric() || b"+/=".contains(b))
                    .count();
                if n > 0 {
                    hidden.push(at..at + n);
                }
                self.body = at + n >= end;
                at += n;
                if self.body {
                    break;
                }
            }
            let ch = bytes[at];
            if matches!(ch, b'\r' | b'\n') {
                *self = Self {
                    fence: self.fence,
                    ..Default::default()
                };
                at += 1;
                continue;
            }
            if !self.line_started && !matches!(ch, b' ' | b'\t') {
                self.line_started = true;
                self.reference = ch == b'[';
                if matches!(ch, 96 | b'~') {
                    let n = bytes[at..].iter().take_while(|&&b| b == ch).count();
                    if n >= 3 {
                        match self.fence {
                            Some((marker, size)) if marker == ch && n >= size => self.fence = None,
                            None => self.fence = Some((ch, n)),
                            _ => {}
                        }
                        at += n;
                        continue;
                    }
                }
            }
            if self.fence.is_some() {
                at += bytes[at..end]
                    .iter()
                    .position(|b| matches!(b, b'\r' | b'\n'))
                    .unwrap_or(end - at);
                continue;
            }
            if ch == 96 {
                let n = bytes[at..].iter().take_while(|&&b| b == ch).count();
                if self.inline_ticks == 0 {
                    self.inline_ticks = n;
                } else if self.inline_ticks == n {
                    self.inline_ticks = 0;
                }
                at += n;
                continue;
            }
            if self.inline_ticks == 0 {
                if ch == b'!' && bytes.get(at + 1) == Some(&b'[') {
                    self.image = true;
                }
                if ch == b'<'
                    && bytes
                        .get(at..at + 4)
                        .is_some_and(|b| b.eq_ignore_ascii_case(b"<img"))
                {
                    self.html = true;
                }
                if ch == b'>' {
                    self.html = false;
                }
                if matches!(ch, b'd' | b'D')
                    && (self.image || self.html || self.reference)
                    && let Some(url) = text.get(at..).filter(|url| crate::embedded_images::is_data(url))
                    && let Some(n) = url.as_bytes().iter().take(64).position(|&b| b == b',')
                    && crate::embedded_images::parts(&url[..=n]).is_some()
                {
                    let head = text[..at]
                        .trim_end_matches(['<', ' ', '\t', '"', '\''])
                        .trim_end();
                    if (self.image && head.ends_with("]("))
                        || (self.reference && head.ends_with("]:"))
                        || (self.html
                            && head
                                .strip_suffix('=')
                                .is_some_and(|s| s.trim_end().as_bytes().last_chunk::<3>().is_some_and(|part| part.eq_ignore_ascii_case(b"src"))))
                    {
                        self.header_remaining = n + 1;
                        continue;
                    }
                }
            }
            at += 1;
        }
        hidden
    }
}

impl Matcher {
    pub fn new(query: &SearchQuery) -> TextDocumentResult<Self> {
        let expression = if query.query.is_empty() {
            None
        } else {
            Some(literal(&query.query, query.case_sensitive)?)
        };
        // Unicode simple folding 一对一映射标量，但 UTF-8 字节长度可能改变。
        let margin = query.query.chars().count().saturating_mul(4).saturating_add(8);
        Ok(Self {
            expression,
            margin: margin.max(64),
            whole_word: query.whole_word,
            source_mode: query.source_mode,
        })
    }

    pub fn scan(
        &self,
        snapshot: &DocumentSnapshot,
        start: Checkpoint,
        cancel: &AtomicBool,
        collect_checkpoints: bool,
        end_byte: u64,
        mut found: impl FnMut(SearchMatch, &str) -> TextDocumentResult<bool>,
        mut progress: impl FnMut(u64, u64),
    ) -> TextDocumentResult<ScanResult> {
        let mut result = ScanResult {
            count: start.count,
            checkpoints: vec![],
        };
        let Some(expression) = &self.expression else {
            progress(snapshot.len(), 0);
            return Ok(result);
        };
        let stride = CHUNK_BYTES as u64;
        let stride = stride.max(snapshot.len().div_ceil((CHECKPOINT_LIMIT - 1) as u64));
        let mut next_checkpoint = start.byte.saturating_add(stride);
        if collect_checkpoints {
            result.checkpoints.push(start);
        }
        // 保留图片地址前缀与全词匹配所需的少量上下文。
        let prefix = start.byte.saturating_sub(64);
        let prefix_bytes = snapshot.read_range(prefix, (start.byte - prefix) as usize)?;
        let skip = prefix_bytes
            .iter()
            .position(|b| b & 0xc0 != 0x80)
            .unwrap_or(prefix_bytes.len());
        let mut buffer = prefix_bytes[skip..].to_vec();
        let mut base = prefix + skip as u64;
        let mut read = start.byte;
        let mut next = start.byte;
        let mut images = start.images;
        loop {
            check_cancel(cancel)?;
            if read < snapshot.len() {
                let bytes = snapshot.read_range(read, CHUNK_BYTES)?;
                if bytes.is_empty() {
                    return Err(TextDocumentError::new("unexpected-eof", "搜索快照提前结束"));
                }
                read += bytes.len() as u64;
                buffer.extend_from_slice(&bytes);
            }
            let complete = read == snapshot.len();
            let valid = match std::str::from_utf8(&buffer) {
                Ok(_) => buffer.len(),
                Err(e) if !complete && e.error_len().is_none() => e.valid_up_to(),
                Err(_) => {
                    return Err(TextDocumentError::new(
                        "invalid-markdown-encoding",
                        "搜索快照不是 UTF-8",
                    ));
                }
            };
            let text = std::str::from_utf8(&buffer[..valid]).expect("validated UTF-8");
            let mut safe_end = if complete {
                valid
            } else {
                valid.saturating_sub(self.margin)
            };
            while !text.is_char_boundary(safe_end) {
                safe_end -= 1;
            }
            let mut consumed = (next - base) as usize;
            let hidden = if self.source_mode {
                Vec::new()
            } else {
                images.scan(text, consumed, safe_end.max(consumed))
            };
            let mut checked = 0;
            while let Some(m) = expression.find_at(text, consumed) {
                if !complete && m.start() >= safe_end {
                    break;
                }
                if base + m.start() as u64 >= end_byte {
                    return Ok(result);
                }
                let i = hidden.partition_point(|r| r.end <= m.start());
                if let Some(r) = hidden.get(i).filter(|r| r.start < m.end()) {
                    consumed = r.end.min(safe_end);
                    continue;
                }
                consumed = m.end();
                checked += 1;
                if checked % 256 == 0 {
                    check_cancel(cancel)?;
                }
                if self.whole_word && !whole_match(text, m.start(), m.end()) {
                    continue;
                }
                let prefix = m.as_str().starts_with('\n')
                    && text.as_bytes().get(m.start().wrapping_sub(1)) == Some(&b'\r');
                let suffix = m.as_str().ends_with('\r') && text.as_bytes().get(m.end()) == Some(&b'\n');
                let item = SearchMatch {
                    index: result.count,
                    from_byte: base + m.start() as u64 - u64::from(prefix),
                    to_byte: base + m.end() as u64 + u64::from(suffix),
                    preserved_prefix: if prefix { "\r".into() } else { String::new() },
                    preserved_suffix: if suffix { "\n".into() } else { String::new() },
                };
                result.count += 1;
                if !found(item, m.as_str())? {
                    return Ok(result);
                }
            }
            if !self.source_mode && consumed > safe_end {
                images.scan(text, safe_end, consumed);
            }
            consumed = consumed.max(safe_end);
            next = base + consumed as u64;
            if collect_checkpoints && next >= next_checkpoint && result.checkpoints.len() < CHECKPOINT_LIMIT {
                result.checkpoints.push(Checkpoint {
                    byte: next,
                    count: result.count,
                    images,
                });
                next_checkpoint = next.saturating_add(stride);
            }
            progress(read, result.count);
            if complete || next >= end_byte {
                check_cancel(cancel)?;
                return Ok(result);
            }
            let mut keep = consumed.saturating_sub(64);
            while !text.is_char_boundary(keep) {
                keep += 1;
            }
            buffer.drain(..keep);
            base += keep as u64;
        }
    }
}
