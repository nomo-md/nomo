//! 文档批注随正文保存为文末的 Markdown 引用定义，坐标均为不含批注的 UTF-8 正文字节。
mod markdown;
pub(crate) use crate::review_action::{Change, Target};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, ops::Range, sync::atomic::{AtomicU64, Ordering}, time::SystemTime};

pub(crate) const MAX_REVIEWS: usize = 512;
pub(crate) const MAX_TAIL_BYTES: usize = 256 * 1024;
pub(crate) const MAX_BODY_BYTES: usize = 8192;
pub(crate) const MAX_QUOTE_BYTES: usize = 8192;
const CONTEXT: u64 = 64;
const SEARCH_RADIUS: u64 = 32 * 1024;
const SEARCH_BUDGET: u64 = 8 * 1024 * 1024;
// 摘录只在编辑期使用，限制所有可见引文和上下文的合计大小，独立于磁盘格式。
const MAX_ANCHOR_BYTES: usize = 256 * 1024;
static NEXT: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Review {
    pub id: String,
    pub body: String,
    #[serde(default, skip_serializing)]
    pub quote: String,
    #[serde(default, skip_serializing)]
    pub prefix: String,
    #[serde(default, skip_serializing)]
    pub suffix: String,
    pub from: u64,
    pub to: u64,
    pub created: u64,
    pub resolved: bool,
    pub paragraph: bool,
    pub detached: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Book {
    pub items: Vec<Review>,
    pub body_len: u64,
}

impl Review {
    pub(crate) fn range(&self) -> Option<Range<u64>> {
        (!self.detached && self.from < self.to).then_some(self.from..self.to)
    }

    pub(crate) fn detach(&mut self) {
        self.detached = true;
        self.quote = String::new();
        self.prefix = String::new();
        self.suffix = String::new();
    }

    fn context_bytes(&self) -> usize {
        self.prefix.len() + self.quote.len() + self.suffix.len()
    }

    // 为位置、指纹、状态及引用语法留足空间，避免正常编辑或重新关联后无法保存。
    fn reserved_bytes(&self, gbk: bool) -> usize {
        112 + self.id.len() + escaped_bytes(&self.body, gbk)
    }

    fn adopt(&mut self, anchor: Option<Anchor>, spare: &mut usize) {
        *spare += self.context_bytes();
        if let Some(anchor) = anchor {
            let bytes = anchor.quote.len() + anchor.prefix.len() + anchor.suffix.len();
            if bytes <= *spare {
                *spare -= bytes;
                self.from = anchor.from;
                self.to = anchor.from + anchor.quote.len() as u64;
                self.quote = anchor.quote;
                self.prefix = anchor.prefix;
                self.suffix = anchor.suffix;
                return;
            }
        }
        self.detach();
    }
}

fn escaped_bytes(text: &str, gbk: bool) -> usize {
    let size: usize = text.bytes().map(|byte| match byte {
        b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 8 | 12 => 2,
        0..=31 | b'<' | b'>' => 6,
        _ => 1,
    }).sum();
    if gbk && !text.is_ascii() { size + gbk_title(text).len() - text.len() } else { size }
}

impl Book {
    fn sort(&mut self) {
        self.items.sort_by(|a,b| (a.detached,a.from,a.to,a.created,&a.id)
            .cmp(&(b.detached,b.from,b.to,b.created,&b.id)));
    }

    fn spare(&self, gbk: bool) -> Option<usize> {
        (MAX_TAIL_BYTES - 128).checked_sub(self.items.iter().map(|r| r.reserved_bytes(gbk)).sum())
    }

    fn anchor_room(&self) -> usize {
        MAX_ANCHOR_BYTES.saturating_sub(self.items.iter().map(Review::context_bytes).sum())
    }

    fn validate(&self, gbk: bool) -> Result<(), String> {
        if self.items.len() > MAX_REVIEWS { return Err(format!("每篇文档最多添加 {MAX_REVIEWS} 条批注")); }
        let mut ids = HashSet::new();
        for r in &self.items {
            check_body(&r.body)?;
            if r.id.is_empty() || r.id.len() > 64 || !r.id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_'|b'-'))
                || !ids.insert(r.id.to_ascii_lowercase()) || r.from > r.to
                || (!r.detached && (r.from == r.to || r.to - r.from > MAX_QUOTE_BYTES as u64)) {
                return Err("批注记录无效".into());
            }
        }
        if self.spare(gbk).is_none() { return Err("批注总大小超过 256 KiB，请缩短批注".into()); }
        Ok(())
    }

    pub(crate) fn encode(&self, crlf: bool) -> Result<String, String> {
        self.encode_tail(crlf, false)
    }

    pub(crate) fn encode_gbk(&self, crlf: bool) -> Result<String, String> {
        self.encode_tail(crlf, true)
    }

    fn encode_tail(&self, crlf: bool, gbk: bool) -> Result<String, String> {
        if self.items.is_empty() { return Ok(String::new()); }
        self.validate(gbk)?;
        markdown::encode(&self.items, crlf, gbk)
    }

    #[cfg(test)]
    pub(crate) fn parse(source: &str) -> Self {
        let result: Result<_, std::convert::Infallible> = Self::read(source.len() as u64, |from, n| {
            Ok(source.as_bytes()[from as usize..from as usize + n].to_vec())
        }, false);
        result.unwrap()
    }

    pub(crate) fn read<E>(len: u64, mut read: impl FnMut(u64, usize) -> Result<Vec<u8>, E>, gbk: bool) -> Result<Self, E> {
        let empty = Self { body_len: len, items: Vec::new() };
        // 只探测文件尾。未通过格式和摘要校验的内容全部保留在正文。
        if len < markdown::FOOTER.len() as u64 { return Ok(empty); }
        let n = len.min(96);
        let probe = read(len - n, n as usize)?;
        let markdown_tail = probe.windows(markdown::FOOTER.len()).any(|s| s == markdown::FOOTER.as_bytes());
        let legacy_tail = probe.windows(markdown::LEGACY_DIGEST.len()).any(|s| s == markdown::LEGACY_DIGEST.as_bytes());
        if !markdown_tail && !legacy_tail { return Ok(empty); }
        let base = len.saturating_sub(MAX_TAIL_BYTES as u64);
        let tail = read(base, (len-base) as usize)?;
        let decoded = if markdown_tail { markdown::decode(&tail, base, gbk) }
            else { markdown::decode_legacy(&tail, base) };
        let Some((mut book, fingerprints)) = decoded else { return Ok(empty); };
        let mut spare = MAX_ANCHOR_BYTES;
        let mut budget = SEARCH_BUDGET;
        for (r, fingerprint) in book.items.iter_mut().zip(fingerprints) {
            if let Some(fingerprint) = fingerprint {
                let anchor = fingerprint.locate(r, book.body_len, &mut budget, &mut read)?;
                r.adopt(anchor, &mut spare);
            }
        }
        book.sort();
        Ok(book)
    }

    pub(crate) fn attach(&mut self, id: Option<&str>, selection: Range<u64>, paragraph: bool, body: &str,
        mut read: impl FnMut(u64,usize) -> Result<Vec<u8>,String>) -> Result<(),String> {
        let index = id.map(|id| self.items.iter().position(|r| r.id == id).ok_or("批注已不存在")).transpose()?;
        if index.is_none() {
            check_body(body)?;
            if self.items.len() >= MAX_REVIEWS { return Err(format!("每篇文档最多添加 {MAX_REVIEWS} 条批注")); }
        }
        let range = if paragraph && selection.start == selection.end {
            line_at(selection.start, self.body_len, &mut read)?
        } else { selection };
        if range.end.saturating_sub(range.start) > MAX_QUOTE_BYTES as u64 {
            return Err(format!("选区过长，请选择 {MAX_QUOTE_BYTES} 字节以内的内容"));
        }
        let anchor = capture(range, self.body_len, &mut read)?.ok_or("请选择有文字的段落或选区")?;
        let mut spare = self.anchor_room();
        let mut item = match index {
            Some(i) => self.items[i].clone(),
            None => {
                let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
                let serial = NEXT.fetch_add(1, Ordering::Relaxed);
                let seed = format!("{}:{}:{serial}", time.as_nanos(), std::process::id());
                let id = format!("{:x}", Sha256::digest(seed.as_bytes()))[..16].to_owned();
                let item = Review { id, body: body.to_owned(), created: time.as_secs(), ..Review::default() };
                if item.reserved_bytes(false) > self.spare(false).unwrap_or_default() {
                    return Err("批注总大小超过 256 KiB，请缩短批注".into());
                }
                item
            }
        };
        item.paragraph = paragraph;
        item.detached = false;
        item.adopt(Some(anchor), &mut spare);
        if item.detached { return Err("批注引文总大小超过 256 KiB，请缩短选区".into()); }
        match index { Some(i) => self.items[i] = item, None => self.items.push(item) }
        self.sort();
        Ok(())
    }

    /// 所有补丁的坐标均基于同一份旧正文，顺序不限。插入点恰在端点时不扩张选区。
    pub(crate) fn rebase<E>(&mut self, edits: &[(u64,u64,u64)],
        mut read_new: impl FnMut(u64,usize) -> Result<Vec<u8>,E>) -> Result<(),E> {
        let len = edits.iter().fold(i128::from(self.body_len), |len, &(a,b,n)| {
            len + i128::from(n) - i128::from(b.saturating_sub(a))
        });
        self.body_len = len.max(0) as u64;
        if self.items.is_empty() || edits.is_empty() { return Ok(()); }
        let mut spare = self.anchor_room();
        for i in 0..self.items.len() {
            let Some(range) = self.items[i].range() else { continue; };
            let (mapped, touched) = map_range(range, edits);
            let Some(mapped) = mapped else { self.items[i].adopt(None, &mut spare); continue; };
            if touched {
                let anchor = capture(mapped, self.body_len, &mut read_new)?;
                self.items[i].adopt(anchor, &mut spare);
            } else {
                self.items[i].from = mapped.start;
                self.items[i].to = mapped.end;
            }
        }
        self.sort();
        Ok(())
    }

    /// 整节移动、批量替换已经映射了坐标，只在新正文中更新引文和两侧短上下文。
    pub(crate) fn refresh<E>(&mut self, mut read_new: impl FnMut(u64,usize) -> Result<Vec<u8>,E>) -> Result<(),E> {
        let mut spare = self.anchor_room();
        for r in &mut self.items {
            if r.detached { continue; }
            let anchor = capture(r.from..r.to, self.body_len, &mut read_new)?;
            r.adopt(anchor, &mut spare);
        }
        self.sort();
        Ok(())
    }
}

// 保留能按 GBK 往返的文字，只对无法往返的字符使用 JSON 转义。
fn gbk_title(input: &str) -> String {
    use encoding_rs::{EncoderResult, GBK};
    use std::fmt::Write;
    fn escape(out: &mut String, ch: char) {
        for unit in ch.encode_utf16(&mut [0; 2]).iter() {
            write!(out, "\\u{unit:04x}").unwrap();
        }
    }
    let mut encoder = GBK.new_encoder();
    let mut buffer = [0u8; 8];
    let mut out = String::with_capacity(input.len());
    let mut start = 0;
    for (pos, ch) in input.char_indices() {
        if ch.is_ascii() { continue; }
        let end = pos + ch.len_utf8();
        let text = &input[pos..end];
        let (result, _, written) = encoder.encode_from_utf8_without_replacement(text, &mut buffer, false);
        // GB18030-2022 更新过部分私用区映射。例如 U+E791 可以编码，但会被
        // 解码成 U+FE14。若按普通字符写入，下一次打开就无法通过摘要校验。
        if result == EncoderResult::InputEmpty
            && (!('\u{e000}'..='\u{f8ff}').contains(&ch)
                || GBK.decode_without_bom_handling_and_without_replacement(&buffer[..written]).as_deref() == Some(text)) {
            continue;
        }
        out.push_str(&input[start..pos]);
        escape(&mut out, ch);
        start = end;
    }
    out.push_str(&input[start..]);
    out
}

fn check_body(body: &str) -> Result<(),String> {
    if body.trim().is_empty() { return Err("批注内容不能为空".into()); }
    if body.len() > MAX_BODY_BYTES { return Err(format!("批注内容不能超过 {MAX_BODY_BYTES} 字节")); }
    Ok(())
}

/// 普通事务和“全部替换”共用原文坐标映射。每个命中仅累加一次，无需存下所有命中。
pub(crate) struct RangeMap {
    original: Range<u64>,
    from: i128,
    to: i128,
    surviving: u64,
    touched: bool,
}

impl RangeMap {
    pub(crate) fn new(range: Range<u64>) -> Self {
        Self {
            from: i128::from(range.start),
            to: i128::from(range.end),
            surviving: range.end.saturating_sub(range.start),
            original: range,
            touched: false,
        }
    }

    pub(crate) fn apply(&mut self, a: u64, b: u64, n: u64) {
        let (left, right) = (self.original.start, self.original.end);
        let delta = i128::from(n) - i128::from(b.saturating_sub(a));
        self.touched |= a <= right.saturating_add(CONTEXT) && b >= left.saturating_sub(CONTEXT);
        if b <= left {
            self.from += delta;
            self.to += delta;
        } else if a < right {
            self.surviving = self.surviving.saturating_sub(b.min(right).saturating_sub(a.max(left)));
            if a < left { self.from += i128::from(a) + i128::from(n) - i128::from(left); }
            self.to += if b > right { i128::from(a) - i128::from(right) } else { delta };
        }
    }

    pub(crate) fn finish(&self) -> (Option<Range<u64>>, bool) {
        let valid = self.surviving != 0 && self.from >= 0 && self.to > self.from && self.to <= i128::from(u64::MAX);
        (valid.then_some(self.from as u64..self.to as u64), self.touched)
    }
}

fn map_range(range: Range<u64>, edits: &[(u64,u64,u64)]) -> (Option<Range<u64>>, bool) {
    let mut map = RangeMap::new(range);
    for &(a, b, n) in edits { map.apply(a, b, n); }
    map.finish()
}

struct Anchor { from: u64, quote: String, prefix: String, suffix: String }

// 读取窗口的两端可能截在 UTF-8 字符内部。仅去除不完整的边界，绝不插入替换字符。
fn clip(bytes: &[u8]) -> Option<(usize, &str)> {
    let first = bytes.iter().position(|b| b & 0xc0 != 0x80)?;
    let bytes = &bytes[first..];
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() => std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()?,
        Err(_) => return None,
    };
    Some((first,text))
}

fn anchor_at(text: &str, base: u64, range: Range<usize>) -> Option<Anchor> {
    let quote = text.get(range.clone())?;
    let before = &text[..range.start];
    let after = &text[range.end..];
    if quote.trim().is_empty() || (before.ends_with('\r') && quote.starts_with('\n'))
        || (quote.ends_with('\r') && after.starts_with('\n')) { return None; }
    let prefix = &before[before.ceil_char_boundary(before.len().saturating_sub(CONTEXT as usize))..];
    let suffix = &after[..after.floor_char_boundary((CONTEXT as usize).min(after.len()))];
    Some(Anchor { from: base + range.start as u64, quote: quote.into(), prefix: prefix.into(), suffix: suffix.into() })
}

fn capture<E>(range: Range<u64>, len: u64, read: &mut impl FnMut(u64,usize) -> Result<Vec<u8>,E>) -> Result<Option<Anchor>,E> {
    if range.is_empty() || range.end > len || range.end-range.start > MAX_QUOTE_BYTES as u64 { return Ok(None); }
    let size = (range.end - range.start) as usize;
    capture_span(range.start, size, len, read, |_| Some(size))
}

// 选区在会话中按实际字节计数，文件里的长度统一按 LF 计数，重开时从小窗口恢复实际范围。
fn capture_span<E>(from: u64, max_size: usize, len: u64, read: &mut impl FnMut(u64,usize) -> Result<Vec<u8>,E>,
    measure: impl FnOnce(&str) -> Option<usize>) -> Result<Option<Anchor>,E> {
    if from >= len { return Ok(None); }
    let base = from.saturating_sub(CONTEXT);
    let end = from.saturating_add(max_size.min(MAX_QUOTE_BYTES) as u64 + CONTEXT).min(len);
    let bytes = read(base, (end-base) as usize)?;
    let Some((skip, text)) = clip(&bytes) else { return Ok(None); };
    let base = base + skip as u64;
    if from < base { return Ok(None); }
    let at = (from-base) as usize;
    let Some(size) = text.get(at..).and_then(measure) else { return Ok(None); };
    if size > MAX_QUOTE_BYTES { return Ok(None); }
    Ok(anchor_at(text, base, at..at+size))
}

fn line_at(at: u64, len: u64, read: &mut impl FnMut(u64,usize) -> Result<Vec<u8>,String>) -> Result<Range<u64>,String> {
    if at > len { return Err("批注位置已失效".into()); }
    let radius = MAX_QUOTE_BYTES as u64 + 2;
    let base = at.saturating_sub(radius);
    let end = at.saturating_add(radius).min(len);
    let bytes = read(base, (end-base) as usize)?;
    let pos = (at-base) as usize;
    if pos > bytes.len() || bytes.get(pos).is_some_and(|b| b & 0xc0 == 0x80)
        || (pos > 0 && bytes.get(pos) == Some(&b'\n') && bytes[pos-1] == b'\r') {
        return Err("批注位置已失效".into());
    }
    let start = bytes[..pos].iter().rposition(|&b| b == b'\n').map_or(0, |p| p+1);
    let mut stop = bytes[pos..].iter().position(|&b| b == b'\n').map_or(bytes.len(), |p| p+pos);
    if stop > start && bytes[stop-1] == b'\r' { stop -= 1; }
    Ok(base + start as u64..base + stop as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reader(s: &str) -> impl FnMut(u64,usize) -> Result<Vec<u8>,String> + '_ {
        move |start, n| Ok(s.as_bytes()[start as usize..start as usize+n].to_vec())
    }

    fn note(source: &str, quote: &str) -> Book {
        let mut book = Book::parse(source);
        let start = source.find(quote).unwrap() as u64;
        book.attach(None, start..start + quote.len() as u64, false, "请复核", reader(source)).unwrap();
        book
    }

    #[test]
    fn tail_round_trip_keeps_original_bytes_and_escapes_markup() {
        for original in ["a中文", "a中文\n", "a中文\r\n", "a中文\r\n\r\n", "a中文\r"] {
            let mut book = note(original, "中文");
            book.items[0].body = "多行\r\n<!-- 决定 --> --- > \"\\u002d\"\t".into();
            book.items[0].resolved = true;
            let tail = book.encode(original.contains("\r\n")).unwrap();
            assert!(!tail.contains("<!--") && !tail.contains("-->"));
            assert!(!tail.contains("中文"));
            assert_eq!(tail.lines().filter(|line| !line.is_empty()).count(), 2);
            assert!(tail.trim_start().starts_with("[nomo-"));
            assert!(tail.lines().last().unwrap().starts_with(markdown::FOOTER));
            assert_eq!(book.items[0].id.len(), 16);
            assert_eq!(pulldown_cmark::Parser::new(&tail).count(), 0);
            let persisted = format!("{original}{tail}");
            let mut loaded = Book::parse(&persisted);
            assert_eq!(loaded, book);
            loaded.items.clear();
            assert_eq!(format!("{}{}", &persisted[..loaded.body_len as usize], loaded.encode(false).unwrap()), original);
        }
    }

    #[test]
    fn gbk_keeps_chinese_and_round_trips_unmappable_and_legacy_characters() {
        use encoding_rs::GBK;
        let source = "正文\r\n";
        let mut book = note(source, "正文");
        assert_eq!(book.encode_gbk(true).unwrap(), book.encode(true).unwrap());
        book.items[0].body = format!("{}中文🙂\u{e5e5}\u{e791}\u{fe14}<!-- -->🙂", "a".repeat(5000));
        let tail = book.encode_gbk(true).unwrap();
        assert!(tail.contains("中文\\ud83d\\ude42\\ue5e5\\ue791\u{fe14}"));
        let persisted = format!("{source}{tail}");
        let (gbk, _, errors) = GBK.encode(&persisted);
        assert!(!errors);
        let decoded = GBK.decode_without_bom_handling_and_without_replacement(&gbk).unwrap();
        assert_eq!(Book::parse(&decoded), book);
        assert!(!book.encode(true).unwrap().contains("\\ud83d\\ude42"));
    }

    #[test]
    fn gbk_ambiguous_notes_keep_the_existing_storage_budget() {
        use encoding_rs::GBK;
        let source = "X";
        let mut book = Book::parse(source);
        let opinion = "删".repeat(2700);
        for _ in 0..17 {
            book.attach(None, 0..1, false, &opinion, reader(source)).unwrap();
        }
        let tail = book.encode_gbk(false).unwrap();
        let saved = format!("{source}{tail}");
        let (bytes, _, had_errors) = GBK.encode(&saved);
        assert!(!had_errors && std::str::from_utf8(&bytes).is_err());
        let decoded = GBK.decode_without_bom_handling_and_without_replacement(&bytes).unwrap();
        assert_eq!(Book::read(decoded.len() as u64, reader(&decoded), true).unwrap(), book);
    }

    #[test]
    fn gbk_expansion_counts_towards_the_tail_limit() {
        let mut book = Book::parse("a");
        let body = "🙂".repeat(MAX_BODY_BYTES / 4);
        for _ in 0..11 {
            book.attach(None, 0..1, false, &body, reader("a")).unwrap();
        }
        assert!(book.encode(false).is_ok());
        assert!(book.encode_gbk(false).is_err());
    }

    #[test]
    fn gbk_quote_growth_does_not_use_the_notes_storage_budget() {
        let mut book = Book::parse("ab");
        let body = "🙂".repeat(MAX_BODY_BYTES / 4);
        for _ in 0..10 {
            book.attach(None, 0..2, false, &body, reader("ab")).unwrap();
        }
        let original = format!("ab{}", book.encode_gbk(false).unwrap());
        let mut book = Book::read(original.len() as u64, reader(&original), true).unwrap();
        assert_eq!(book.items.len(), 10);
        let expanded = format!("a{}b", "x".repeat(5000));
        book.rebase(&[(1,1,5000)], reader(&expanded)).unwrap();
        assert!(book.items.iter().all(|r| r.body == body));
        assert!(book.items.iter().all(|r| !r.detached && r.quote == expanded));
        assert!(!book.encode_gbk(false).unwrap().contains(&expanded));
        let saved = format!("{expanded}{}", book.encode_gbk(false).unwrap());
        assert_eq!(Book::read(saved.len() as u64, reader(&saved), true).unwrap(), book);
    }

    #[test]
    fn streamed_replacements_keep_partial_changes_and_detach_after_total_coverage() {
        let mut mapping = RangeMap::new(2..5);
        mapping.apply(0, 1, 2);
        mapping.apply(2, 3, 2);
        assert_eq!(mapping.finish(), (Some(3..7), true));
        mapping.apply(3, 5, 1);
        assert_eq!(mapping.finish(), (None, true));
        assert_eq!(mapping.finish(), map_range(2..5, &[(3,5,1), (2,3,2), (0,1,2)]));
    }

    #[test]
    fn only_complete_verified_envelopes_are_removed_from_the_body() {
        let original = "正文\n\n<!-- 普通注释 -->\n<!-- toc -->";
        let tail = note(original, "正文").encode(false).unwrap();
        for suffix in [tail.replace("请复核","被改动"), tail.replace(markdown::FOOTER, "[other-"),
            tail.replace("]: #1\n", "]: #2\n"), format!("{tail}正文"), format!("{tail}\n"),
            "\n\n[nomo-abc]: # \"普通引用\"\n".to_string(), "\n\n<!-- nomo-reviews:v1 [] -->".to_string()] {
            let text = format!("{original}{suffix}");
            assert_eq!(Book::parse(&text), Book { items: Vec::new(), body_len: text.len() as u64 });
        }
        let mut bytes = 0;
        let len = 1u64 << 40;
        let book: Result<_,String> = Book::read(len, |start,n| {
            assert_eq!(start+n as u64, len);
            bytes += n;
            Ok(vec![b'x';n])
        }, false);
        assert_eq!(book.unwrap().body_len, len);
        assert_eq!(bytes, 96);
    }

    #[test]
    fn legacy_review_comment_round_trips_as_markdown_references() {
        let quote = "原文第一行\r\n原文第二行";
        let source = format!("前文\r\n{quote}\r\n后文");
        let from = source.find(quote).unwrap();
        let to = from + quote.len();
        let json = serde_json::json!([{
            "id": "old-1", "body": "旧意见", "quote": quote,
            "prefix": &source[..from], "suffix": &source[to..],
            "from": from, "to": to, "created": 42,
            "resolved": true, "paragraph": false, "detached": false
        }, {
            "id": "old-2", "body": "待定位的意见", "quote": "已经删掉的文字",
            "prefix": "", "suffix": "", "from": 0, "to": 0, "created": 43,
            "resolved": false, "paragraph": false, "detached": true
        }]).to_string();
        let digest = Sha256::digest(json.as_bytes());
        let original = format!("{source}\r\n\r\n<!-- nomo-reviews:v1 {json} sha256:{digest:x} -->\r\n");
        let book = Book::parse(&original);
        assert_eq!(book.body_len, source.len() as u64);
        assert_eq!(book.items.len(), 2);
        assert_eq!(book.items[0].range(), Some(from as u64..to as u64));
        assert_eq!(book.items[0].quote, quote);
        assert!(book.items[0].resolved);
        assert!(book.items[1].detached && book.items[1].quote.is_empty());
        assert_eq!(book.items[1].body, "待定位的意见");

        let migrated = book.encode(true).unwrap();
        assert!(!migrated.contains("原文第一行") && !migrated.contains("已经删掉的文字"));
        assert_eq!(Book::parse(&format!("{source}{migrated}")), book);
        let tampered = original.replace("旧意见", "改过的意见");
        assert_eq!(Book::parse(&tampered), Book { items: Vec::new(), body_len: tampered.len() as u64 });
    }

    #[test]
    fn attachment_obeys_utf8_crlf_and_line_boundaries() {
        let source = "前\r\n选中🙂\r\n\r\n";
        let mut book = Book::parse(source);
        book.attach(None, 8..8, true, "段落意见", reader(source)).unwrap();
        assert_eq!(book.items[0].quote, "选中🙂");
        assert_eq!(book.items[0].range(), Some(5..15));
        for bad in [1..5, 0..4, 4..8, 17..17, 6..6] {
            assert!(book.attach(None, bad.clone(), bad.is_empty(), "无效", reader(source)).is_err());
        }
        assert_eq!(book.items.len(), 1);
        let long = "语".repeat(100);
        let mut book = Book::parse(&long);
        book.attach(None, 120..123, false, "一", reader(&long)).unwrap();
        assert_eq!(book.items[0].prefix, "语".repeat(21));
        assert_eq!(book.items[0].suffix, "语".repeat(21));
    }

    #[test]
    fn edits_keep_edges_outside_and_reattaching_preserves_identity() {
        let mut book = note("0abcd9", "abcd");
        let id = book.items[0].id.clone();
        book.rebase(&[(5,5,1),(1,1,2),(3,3,3)], reader("0XXab中cdY9")).unwrap();
        assert_eq!(book.items[0].range(), Some(3..10));
        assert_eq!(book.items[0].quote, "ab中cd");
        book.rebase(&[(3,10,3)], reader("0XX新Y9")).unwrap();
        assert_eq!(book.items[0].range(), None);
        assert!(book.items[0].quote.is_empty() && book.items[0].prefix.is_empty() && book.items[0].suffix.is_empty());
        let detached = book.encode(false).unwrap();
        assert!(!detached.contains("ab中cd"));
        assert_eq!(Book::parse(&format!("0XX新Y9{detached}")), book);
        book.attach(Some(&id), 3..6, false, "", reader("0XX新Y9")).unwrap();
        assert_eq!(book.items[0].id, id);
        assert_eq!(book.items[0].quote, "新");
        assert_eq!(book.items[0].body, "请复核");
        assert_eq!(book.items[0].range(), Some(3..6));
    }

    #[test]
    fn movement_outside_context_needs_no_quote_read_and_refresh_sorts() {
        let original = format!("{}abc 123", "0".repeat(100));
        let mut book = note(&original, "123");
        book.attach(None, 100..103, false, "other", reader(&original)).unwrap();
        book.rebase::<String>(&[(0,0,2)], |_,_| panic!("不应读取引文")).unwrap();
        assert_eq!(book.items[0].range(), Some(102..105));
        book.body_len = 7;
        book.items[0].from = 4;
        book.items[0].to = 7;
        book.items[1].from = 0;
        book.items[1].to = 3;
        book.refresh(reader("123 abc")).unwrap();
        assert_eq!(book.items[0].quote, "123");
        assert_eq!(book.items[1].prefix, "123 ");
        assert_eq!(book.items[1].body, "other");
    }

    #[test]
    fn external_changes_relocate_by_context_without_guessing_duplicate_quotes() {
        let book = note("甲：日期，待确认。乙：日期，待核对。", "日期");
        let tail = book.encode(false).unwrap();
        let inserted = "说明\n甲：日期，待确认。乙：日期，待核对。";
        let relocated = Book::parse(&format!("{inserted}{tail}"));
        assert_eq!(relocated.items[0].range(), Some(13..19));
        let ambiguous = Book::parse(&format!("x日期 y日期 z{tail}"));
        assert_eq!(ambiguous.items[0].range(), None);
        let gone = Book::parse(&format!("只剩正文{tail}"));
        assert_eq!(gone.items[0].range(), None);
        assert_eq!(gone.items[0].body, "请复核");

        let tail = note("X old", "X").encode(false).unwrap();
        let shifted = Book::parse(&format!("X new\nX old\n{tail}"));
        assert_eq!(shifted.items[0].range(), Some(6..7));
        let changed = Book::parse(&format!("X new\nX other\n{tail}"));
        assert_eq!(changed.items[0].range(), None);
    }

    #[test]
    fn inserted_duplicate_at_the_old_offset_does_not_capture_the_note() {
        let original = "原段 0123456789abcdef X 0123456789abcdef\n";
        let tail = note(original, "X").encode(false).unwrap();
        let changed = format!("另段 0123456789abcdef X 0123456789abcdef\n{original}");
        let book = Book::parse(&format!("{changed}{tail}"));
        let at = changed.rfind('X').unwrap() as u64;
        assert_eq!(book.items[0].range(), Some(at..at + 1));
    }

    #[test]
    fn entire_file_line_ending_changes_preserve_single_and_multiline_anchors() {
        for (old, new) in [("\r\n", "\n"), ("\n", "\r\n")] {
            let original = format!("甲{old}X{old}乙{old}下一行");
            let mut book = note(&original, "X");
            let start = original.find('X').unwrap() as u64;
            let end = original.find('乙').unwrap() as u64 + 3;
            book.attach(None, start..end, false, "跨行", reader(&original)).unwrap();
            let file = format!("{original}{}", book.encode(old == "\r\n").unwrap());
            assert_eq!(Book::parse(&file), book);
            let converted = file.replace(old, new);
            let loaded = Book::parse(&converted);
            assert_eq!(loaded.body_len, original.replace(old, new).len() as u64);
            let at = converted.find('X').unwrap() as u64;
            assert_eq!(loaded.items[0].range(), Some(at..at+1));
            assert_eq!(loaded.items[1].quote, format!("X{new}乙"));
            assert_eq!(loaded.items[1].range(), Some(at..at+4+new.len() as u64));
        }
    }

    #[test]
    fn overflowing_quote_or_metadata_preserves_the_note_and_saveability() {
        let mut book = note("ab", "ab");
        book.rebase::<String>(&[(1,1,MAX_QUOTE_BYTES as u64)], |_,_| panic!("不应读取超长选区")).unwrap();
        assert!(book.items[0].detached);
        assert!(book.items[0].quote.is_empty());
        assert_eq!(book.items[0].body, "请复核");
        assert!(book.encode(true).is_ok());
        let mut book = Book::parse("ab");
        let text = "<".repeat(MAX_BODY_BYTES);
        for _ in 0..5 {
            book.attach(None, 0..2, false, &text, reader("ab")).unwrap();
        }
        let before = book.clone();
        assert!(book.attach(None, 0..2, false, &text, reader("ab")).is_err());
        assert_eq!(book, before);
        let expanded = format!("a{}b", ">".repeat(4096));
        book.rebase(&[(1,1,4096)], reader(&expanded)).unwrap();
        assert!(book.items.iter().all(|r| !r.detached && r.body == text && r.quote == expanded));
        assert!(book.encode(true).unwrap().len() <= MAX_TAIL_BYTES);
    }

    #[test]
    fn bounded_live_quotes_never_turn_into_saved_copies() {
        let mut book = Book::parse("ab");
        for _ in 0..40 { book.attach(None, 0..2, false, "意见", reader("ab")).unwrap(); }
        let expanded = format!("a{}b", "x".repeat(MAX_QUOTE_BYTES-2));
        book.rebase(&[(1,1,(MAX_QUOTE_BYTES-2) as u64)], reader(&expanded)).unwrap();
        assert!(book.items.iter().any(|r| r.detached && r.quote.is_empty()));
        assert!(book.items.iter().any(|r| r.quote == expanded));
        assert!(book.items.iter().map(Review::context_bytes).sum::<usize>() <= MAX_ANCHOR_BYTES);
        let tail = book.encode(false).unwrap();
        assert!(!tail.contains("xxxx"));
        assert_eq!(Book::parse(&format!("{expanded}{tail}")), book);
    }

    #[test]
    fn compact_references_are_invisible_and_do_not_consume_user_definitions() {
        let source = "普通 [链接][ref]\n\n[ref]: https://example.com\n[nomo-original]: # \"用户的引用\"";
        let mut book = note(source, "链接");
        let body = "行一 \\\n行二 \"a\" [ref]: # \r\n</p>🙂\\";
        book.items[0].body = body.into();
        book.attach(None, 0..0, true, "段落批注", reader(source)).unwrap();
        let tail = book.encode(false).unwrap();
        let persisted = format!("{source}{tail}");
        let events = |s: &str| format!("{:?}", pulldown_cmark::Parser::new(s).collect::<Vec<_>>());
        assert_eq!(events(&persisted), events(source));
        assert!(tail.len() < 400);
        assert!(!tail.contains("用户的引用") && !tail.contains("example.com") && !tail.contains("链接"));
        assert_eq!(Book::parse(&persisted), book);
        assert_eq!(Book::parse(&format!("{source}{}", tail.replace('\n', "\r\n"))), book);
        let first = book.items.remove(0);
        let reduced = book.encode(false).unwrap();
        assert!(!reduced.contains(&first.id) && !reduced.contains("段落批注"));
        assert_eq!(Book::parse(&format!("{source}{reduced}")), book);
    }
}
