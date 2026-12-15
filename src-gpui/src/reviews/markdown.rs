//! 每行一条未使用的 Markdown 引用定义。标题是 JSON 字符串，换行、引号等不会跳出标题。
//! [nomo-ID]: #起点.LF字节数.创建时间.定位指纹[.状态] "批注意见"
//! [nomo-reviews-摘要]: #条数
use super::{
    Anchor, Book, MAX_REVIEWS, MAX_TAIL_BYTES, Review, SEARCH_RADIUS, capture, capture_span, gbk_title,
};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, fmt::Write};

pub(super) const FOOTER: &str = "[nomo-reviews-";
pub(super) const LEGACY_DIGEST: &str = " sha256:";
const LEGACY_OPEN: &str = "<!-- nomo-reviews:v1 ";
const PREFIX: &str = "[nomo-";
// “批注”的 GBK 字节不是 UTF-8。仅在批注区可能被误判编码时加到未使用的页脚引用标题。
const GBK_TITLE: &str = " \"批注\"";
const PARAGRAPH: u8 = 1;
const RESOLVED: u8 = 2;

// 以 LF 计算每行的摘要。外部编辑器转换行尾后仍能校验整组记录。
fn checksum(lines: &str) -> String {
    let mut hash = Sha256::new();
    for line in lines.lines() {
        hash.update(line.as_bytes());
        hash.update(b"\n");
    }
    format!("{:x}", hash.finalize())[..32].to_owned()
}

pub(super) fn encode(items: &[Review], crlf: bool, gbk: bool) -> Result<String, String> {
    let nl = if crlf { "\r\n" } else { "\n" };
    let mut tail = format!("{nl}{nl}");
    let start = tail.len();
    for r in items {
        let quote = lf(&r.quote);
        let len = if r.detached { r.to - r.from } else { quote.len() as u64 };
        write!(tail, "{PREFIX}{}]: #{:x}.{len:x}.{:x}.", r.id, r.from, r.created).unwrap();
        if r.detached {
            tail.push('-');
        } else {
            if r.quote.trim().is_empty() || r.quote.len() as u64 != r.to - r.from {
                return Err("批注引文无效".into());
            }
            let key = Fingerprint::new(&quote, &lf(&r.prefix), &lf(&r.suffix));
            let (wide_left, wide_right) = key.wide.expect("new fingerprints include wider context");
            write!(tail, "{:08x}{:016x}{:08x}{:08x}{wide_left:08x}{wide_right:08x}", key.scan, key.text, key.left, key.right).unwrap();
        }
        let flags = (r.paragraph as u8) * PARAGRAPH | (r.resolved as u8) * RESOLVED;
        if flags != 0 { write!(tail, ".{flags}").unwrap(); }
        tail.push(' ');
        let title = serde_json::to_string(&r.body).map_err(|e| e.to_string())?
            .replace('<', "\\u003c").replace('>', "\\u003e");
        if gbk { tail.push_str(&gbk_title(&title)); } else { tail.push_str(&title); }
        tail.push_str(nl);
    }
    let rows = &tail[start..];
    let digest = checksum(rows);
    let title = if gbk && !rows.is_ascii() && std::str::from_utf8(&encoding_rs::GBK.encode(rows).0).is_ok() {
        GBK_TITLE
    } else { "" };
    write!(tail, "{FOOTER}{digest}]: #{}{title}{nl}", items.len()).unwrap();
    if tail.len() > MAX_TAIL_BYTES { return Err("批注总大小超过 256 KiB".into()); }
    Ok(tail)
}

fn parse_line(line: &str) -> Option<(Review, Option<Fingerprint>)> {
    let (id, rest) = line.strip_prefix(PREFIX)?.split_once("]: #")?;
    let (metadata, title) = rest.split_once(' ')?;
    let mut parts = metadata.split('.');
    let from = u64::from_str_radix(parts.next()?, 16).ok()?;
    let to = from.checked_add(u64::from_str_radix(parts.next()?, 16).ok()?)?;
    let created = u64::from_str_radix(parts.next()?, 16).ok()?;
    let key = match parts.next()? {
        "-" => None,
        text => Some(Fingerprint::parse(text)?),
    };
    let flags = parts.next().unwrap_or("0").parse::<u8>().ok()?;
    if parts.next().is_some() || flags & !(PARAGRAPH | RESOLVED) != 0 { return None; }
    let review = Review {
        id: id.into(), body: serde_json::from_str(title).ok()?, from, to, created,
        paragraph: flags & PARAGRAPH != 0, resolved: flags & RESOLVED != 0,
        detached: key.is_none(), ..Review::default()
    };
    Some((review, key))
}

pub(super) fn decode(tail: &[u8], base: u64, gbk: bool) -> Option<(Book, Vec<Option<Fingerprint>>)> {
    // 从最后一行按条数反推边界，不能吞掉用户自己的引用定义或空行。
    let tail = tail.strip_suffix(b"\r\n").or_else(|| tail.strip_suffix(b"\n")).unwrap_or(tail);
    let mut breaks = tail.iter().enumerate().rev().filter_map(|(i, b)| (*b == b'\n').then_some(i));
    let end = breaks.next()? + 1;
    let footer = std::str::from_utf8(&tail[end..]).ok()?;
    let (digest, count) = footer.strip_prefix(FOOTER)?.split_once("]: #")?;
    let count = count.strip_suffix(GBK_TITLE).unwrap_or(count).parse::<usize>().ok()?;
    if !(1..=MAX_REVIEWS).contains(&count) || digest.len() != 32 { return None; }
    let start = breaks.nth(count - 1)? + 1;
    let before = &tail[..start];
    let body = before.strip_suffix(b"\r\n\r\n").or_else(|| before.strip_suffix(b"\n\n"))?;
    let rows = std::str::from_utf8(&tail[start..end]).ok()?;
    if checksum(rows) != digest { return None; }
    let mut book = Book { body_len: base + body.len() as u64, items: Vec::with_capacity(count) };
    let mut keys = Vec::with_capacity(count);
    for row in rows.lines() {
        let (review, key) = parse_line(row)?;
        book.items.push(review);
        keys.push(key);
    }
    book.validate(gbk).ok()?;
    Some((book, keys))
}

/// 旧分支写入的是带完整 SHA-256 的 HTML 注释。读入后使用同一套定位逻辑，保存时采用引用定义。
pub(super) fn decode_legacy(tail: &[u8], base: u64) -> Option<(Book, Vec<Option<Fingerprint>>)> {
    let start = tail.windows(LEGACY_OPEN.len()).rposition(|w| w == LEGACY_OPEN.as_bytes())?;
    let before = &tail[..start];
    let body = before.strip_suffix(b"\r\n\r\n").or_else(|| before.strip_suffix(b"\n\n"))?;
    let comment = std::str::from_utf8(&tail[start + LEGACY_OPEN.len()..]).ok()?;
    let comment = comment.strip_suffix("\r\n").or_else(|| comment.strip_suffix('\n')).unwrap_or(comment);
    let (json, digest) = comment.strip_suffix(" -->")?.rsplit_once(LEGACY_DIGEST)?;
    if digest.len() != 64 || json.contains("--") || json.contains(['<', '>', '\r', '\n'])
        || format!("{:x}", Sha256::digest(json.as_bytes())) != digest { return None; }

    let mut book = Book { body_len: base + body.len() as u64, items: serde_json::from_str(json).ok()? };
    if book.items.is_empty() { return None; }
    book.validate(false).ok()?;
    let mut keys = Vec::with_capacity(book.items.len());
    for review in &mut book.items {
        let quote = std::mem::take(&mut review.quote);
        let prefix = std::mem::take(&mut review.prefix);
        let suffix = std::mem::take(&mut review.suffix);
        if review.detached {
            keys.push(None);
            continue;
        }
        if quote.trim().is_empty() || review.to - review.from != quote.len() as u64 { return None; }
        let quote = lf(&quote);
        review.to = review.from + quote.len() as u64;
        keys.push(Some(Fingerprint::new(&quote, &lf(&prefix), &lf(&suffix))));
    }
    Some((book, keys))
}

fn lf(text: &str) -> Cow<'_, str> {
    if text.contains("\r\n") { text.replace("\r\n", "\n").into() } else { text.into() }
}

// 从按 LF 计量的字节数恢复实际字节数，不能将光标放到 CRLF 中间。
fn raw_len(text: &str, size: usize) -> Option<usize> {
    let mut end = size;
    for (at, _) in text.match_indices("\r\n") {
        if at >= end { break; }
        end += 1;
    }
    (end <= text.len()).then_some(end)
}

// 滚动值只筛选候选位置，不能单独用于确认原文。再校验选区和两侧各自的摘要。
const BASE: u32 = 16_777_619;
fn scan_key(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0u32, |hash, &b| hash.wrapping_mul(BASE).wrapping_add(b.into()))
}

fn text_key(bytes: &[u8]) -> u64 {
    u64::from_be_bytes(Sha256::digest(bytes)[..8].try_into().unwrap())
}

fn context_key(text: &str) -> u32 {
    if text.is_empty() { 0 } else { text_key(text.as_bytes()) as u32 }
}

fn context_keys(before: &str, after: &str, bytes: usize) -> (u32, u32) {
    let left = before.ceil_char_boundary(before.len().saturating_sub(bytes));
    let right = after.floor_char_boundary(after.len().min(bytes));
    (context_key(before[left..].trim_start()), context_key(after[..right].trim_end()))
}

fn wide_context(before: &str, after: &str) -> (u32, u32) {
    // 摘录每侧最多取 64 个原始字节，留一半空间兼容 CRLF 转成 LF。
    context_keys(before, after, 32)
}

#[derive(PartialEq, Eq)]
pub(super) struct Fingerprint {
    scan: u32,
    text: u64,
    left: u32,
    right: u32,
    wide: Option<(u32, u32)>,
}

impl Fingerprint {
    fn new(quote: &str, before: &str, after: &str) -> Self {
        let (left, right) = context_keys(before, after, 16);
        Self {
            scan: scan_key(quote.as_bytes()),
            text: text_key(quote.as_bytes()),
            left, right, wide: Some(wide_context(before, after)),
        }
    }

    fn parse(s: &str) -> Option<Self> {
        if !matches!(s.len(), 40 | 56) || !s.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
        Some(Self {
            scan: u32::from_str_radix(&s[..8], 16).ok()?,
            text: u64::from_str_radix(&s[8..24], 16).ok()?,
            left: u32::from_str_radix(&s[24..32], 16).ok()?,
            right: u32::from_str_radix(&s[32..40], 16).ok()?,
            wide: if s.len() == 56 {
                Some((u32::from_str_radix(&s[40..48], 16).ok()?, u32::from_str_radix(&s[48..56], 16).ok()?))
            } else { None },
        })
    }

    pub(super) fn locate<E>(
        &self, r: &Review, len: u64, budget: &mut u64,
        read: &mut impl FnMut(u64, usize) -> Result<Vec<u8>, E>,
    ) -> Result<Option<Anchor>, E> {
        let size = (r.to - r.from) as usize;
        if let Some(anchor) = capture_span(r.from, 2 * size, len, read, |s| raw_len(s, size))? {
            let mut candidate = Self::new(&lf(&anchor.quote), &lf(&anchor.prefix), &lf(&anchor.suffix));
            if self.wide.is_none() { candidate.wide = None; }
            if *self == candidate { return Ok(Some(anchor)); }
        }
        let base = r.from.saturating_sub(SEARCH_RADIUS);
        let end = r.to.saturating_add(SEARCH_RADIUS).min(len);
        if end.saturating_sub(base) < size as u64 || *budget < end - base { return Ok(None); }
        *budget -= end - base;
        let bytes = read(base, (end - base) as usize)?;
        let Some((skip, text)) = super::clip(&bytes) else { return Ok(None); };
        let Some(at) = self.search(&lf(text), size, budget) else { return Ok(None); };
        let Some(start) = raw_len(text, at) else { return Ok(None); };
        let Some(stop) = raw_len(text, at + size) else { return Ok(None); };
        let origin = base + skip as u64;
        capture(origin + start as u64..origin + stop as u64, len, read)
    }

    // 外部编辑后只扫描旧位置附近。重复引文按上下文消歧，并列或超出预算时留待重新关联。
    fn search(&self, text: &str, size: usize, budget: &mut u64) -> Option<usize> {
        let bytes = text.as_bytes();
        let mut scan = scan_key(bytes.get(..size)?);
        let factor = BASE.wrapping_pow(size as u32);
        let (mut best, mut high, mut tied) = (None, 0, false);
        for (at, window) in bytes.windows(size).enumerate() {
            if at > 0 {
                scan = scan.wrapping_mul(BASE)
                    .wrapping_sub(factor.wrapping_mul(bytes[at-1] as u32))
                    .wrapping_add(window[size-1] as u32);
            }
            if scan != self.scan { continue; }
            let Some(quote) = text.get(at..at+size) else { continue; };
            *budget = budget.checked_sub(size as u64 + 64)?;
            let candidate = Self::new(quote, &text[..at], &text[at+size..]);
            if candidate.text != self.text { continue; }
            let near = u8::from(self.left != 0 && candidate.left == self.left)
                + u8::from(self.right != 0 && candidate.right == self.right);
            let wider = self.wide.zip(candidate.wide).map_or(0, |((left, right), (actual_left, actual_right))| {
                u8::from(left != 0 && left == actual_left) + u8::from(right != 0 && right == actual_right)
            });
            let score = wider * 3 + near;
            if best.is_none() || score > high {
                (best, high, tied) = (Some(at), score, false);
            } else if score == high {
                tied = true;
            }
        }
        if tied || (high == 0 && (self.left != 0 || self.right != 0)) { None } else { best }
    }
}
