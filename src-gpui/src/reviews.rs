//! 传阅批注是文档的一部分，只在磁盘上编码成独立的文末注释。
//! 坐标均为不含注释区的 UTF-8 正文字节，正文和批注由同一会话提交与撤销。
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
const OPEN: &str = "<!-- nomo-reviews:v1 ";
const CHECKSUM: &str = " sha256:";
const CLOSE: &str = " -->";
static NEXT: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Review {
    pub id: String,
    pub body: String,
    pub quote: String,
    pub prefix: String,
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

    fn context_bytes(&self, gbk: bool) -> usize {
        escaped_bytes(&self.prefix, gbk) + escaped_bytes(&self.quote, gbk) + escaped_bytes(&self.suffix, gbk)
    }

    // 预留三个最长 u64、布尔值和 JSON 字段名的空间。位置位数增加、解决和恢复
    // 均不需要额外预算，批注正文也不会因输入或保存时空间不足被截断。
    fn reserved_bytes(&self, gbk: bool) -> usize {
        208 + escaped_bytes(&self.id, gbk) + escaped_bytes(&self.body, gbk) + self.context_bytes(gbk)
    }

    fn adopt(&mut self, anchor: Option<Anchor>, spare: &mut usize, gbk: bool) {
        if let Some(anchor) = anchor {
            let available = *spare + self.context_bytes(gbk);
            let bytes = escaped_bytes(&anchor.quote, gbk) + escaped_bytes(&anchor.prefix, gbk) + escaped_bytes(&anchor.suffix, gbk);
            if bytes <= available {
                *spare = available - bytes;
                self.from = anchor.from;
                self.to = anchor.from + anchor.quote.len() as u64;
                self.quote = anchor.quote;
                self.prefix = anchor.prefix;
                self.suffix = anchor.suffix;
                return;
            }
        }
        // 被删除、扩大到超预算或不再能唯一确认时保留上一次摘录，供手动重新关联。
        self.detached = true;
    }
}

fn escaped_bytes(text: &str, gbk: bool) -> usize {
    let size: usize = text.bytes().map(|byte| match byte {
        b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 8 | 12 => 2,
        0..=31 | b'<' | b'>' | b'-' => 6,
        _ => 1,
    }).sum();
    if gbk && !text.is_ascii() { size + gbk_expand(text, None) } else { size }
}

impl Book {
    fn sort(&mut self) {
        self.items.sort_by(|a,b| (a.detached,a.from,a.to,a.created,&a.id)
            .cmp(&(b.detached,b.from,b.to,b.created,&b.id)));
    }

    fn spare(&self, gbk: bool) -> Option<usize> {
        (MAX_TAIL_BYTES - 128).checked_sub(self.items.iter().map(|r| r.reserved_bytes(gbk)).sum())
    }

    fn validate(&self, gbk: bool) -> Result<(), String> {
        if self.items.len() > MAX_REVIEWS { return Err(format!("每篇文档最多添加 {MAX_REVIEWS} 条批注")); }
        let mut ids = HashSet::new();
        for r in &self.items {
            check_body(&r.body)?;
            if r.id.is_empty() || r.id.len() > 64 || !r.id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_'|b'-'))
                || !ids.insert(&r.id) || r.quote.trim().is_empty() || r.quote.len() > MAX_QUOTE_BYTES
                || r.prefix.len() > CONTEXT as usize || r.suffix.len() > CONTEXT as usize
                || (!r.detached && r.to.checked_sub(r.from) != Some(r.quote.len() as u64)) {
                return Err("批注记录无效".into());
            }
        }
        if self.spare(gbk).is_none() { return Err("批注总大小超过 256 KiB，请缩短批注或选区".into()); }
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
        let eol = if crlf { "\r\n" } else { "\n" };
        // 不能让用户输入结束 HTML 注释或注入另一个标签。JSON 解码会还原原字节。
        let json = serde_json::to_string(&self.items).map_err(|e| e.to_string())?
            .replace('<', "\\u003c").replace('>', "\\u003e").replace("--", "\\u002d\\u002d");
        let json = if gbk {
            let mut escaped = String::with_capacity(json.len());
            gbk_expand(&json, Some(&mut escaped));
            escaped
        } else { json };
        let digest = Sha256::digest(json.as_bytes());
        let tail = format!("{eol}{eol}{OPEN}{json}{CHECKSUM}{digest:x}{CLOSE}{eol}");
        if tail.len() > MAX_TAIL_BYTES { return Err("批注总大小超过 256 KiB".into()); }
        Ok(tail)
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
        // 普通 Markdown 只探测固定长度的尾标。未通过格式和摘要校验的内容全部保留在正文。
        if len < 96 { return Ok(empty); }
        let probe = read(len - 96, 96)?;
        if !probe.windows(CHECKSUM.len()).any(|s| s == CHECKSUM.as_bytes()) {
            return Ok(empty);
        }
        let base = len.saturating_sub(MAX_TAIL_BYTES as u64);
        let tail = read(base, (len-base) as usize)?;
        let Some(mut book) = decode(&tail, base) else { return Ok(empty); };
        // 旧文件通过了摘要和格式校验就保留。新增的转义预算只限制锚点扩张。
        let mut spare = book.spare(gbk).unwrap_or_default();
        let mut budget = SEARCH_BUDGET;
        for r in &mut book.items {
            if r.detached { continue; }
            let anchor = locate(r, book.body_len, &mut budget, &mut read)?;
            r.adopt(anchor, &mut spare, gbk);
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
        let mut spare = self.spare(false).unwrap_or_default();
        let mut item = match index {
            Some(i) => self.items[i].clone(),
            None => {
                let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
                let serial = NEXT.fetch_add(1, Ordering::Relaxed);
                let seed = format!("{}:{}:{serial}", time.as_nanos(), std::process::id());
                let id = format!("{:x}", Sha256::digest(seed.as_bytes()))[..32].to_owned();
                let item = Review { id, body: body.to_owned(), created: time.as_secs(), ..Review::default() };
                spare = spare.checked_sub(item.reserved_bytes(false)).ok_or("批注总大小超过 256 KiB，请缩短批注或选区")?;
                item
            }
        };
        item.paragraph = paragraph;
        item.detached = false;
        item.adopt(Some(anchor), &mut spare, false);
        if item.detached { return Err("批注总大小超过 256 KiB，请缩短批注或选区".into()); }
        match index { Some(i) => self.items[i] = item, None => self.items.push(item) }
        self.sort();
        Ok(())
    }

    /// 所有补丁的坐标均基于同一份旧正文，顺序不限。插入点恰在端点时不扩张选区。
    pub(crate) fn rebase<E>(&mut self, edits: &[(u64,u64,u64)],
        mut read_new: impl FnMut(u64,usize) -> Result<Vec<u8>,E>, gbk: bool) -> Result<(),E> {
        let len = edits.iter().fold(i128::from(self.body_len), |len, &(a,b,n)| {
            len + i128::from(n) - i128::from(b.saturating_sub(a))
        });
        self.body_len = len.max(0) as u64;
        if self.items.is_empty() || edits.is_empty() { return Ok(()); }
        let mut spare = None;
        for i in 0..self.items.len() {
            let Some(range) = self.items[i].range() else { continue; };
            let (mapped, touched) = map_range(range, edits);
            let Some(mapped) = mapped else { self.items[i].detached = true; continue; };
            if touched {
                let room = spare.get_or_insert_with(|| self.spare(gbk).unwrap_or_default());
                let anchor = capture(mapped, self.body_len, &mut read_new)?;
                self.items[i].adopt(anchor, room, gbk);
            } else {
                self.items[i].from = mapped.start;
                self.items[i].to = mapped.end;
            }
        }
        self.sort();
        Ok(())
    }

    /// 整节移动、批量替换已经映射了坐标，只在新正文中更新引文和两侧短上下文。
    pub(crate) fn refresh<E>(&mut self, mut read_new: impl FnMut(u64,usize) -> Result<Vec<u8>,E>, gbk: bool) -> Result<(),E> {
        let mut spare = self.spare(gbk).unwrap_or_default();
        for r in &mut self.items {
            if r.detached { continue; }
            let anchor = capture(r.from..r.to, self.body_len, &mut read_new)?;
            r.adopt(anchor, &mut spare, gbk);
        }
        self.sort();
        Ok(())
    }
}

// 保留 GBK 能表示的原文，只对无法编码的字符生成 JSON 转义。保存和编辑预算
// 使用同一套字节计量。正文变化只需计算增量，不必重新构造整个注释区。
fn gbk_expand(input: &str, mut json: Option<&mut String>) -> usize {
    use encoding_rs::{EncoderResult, GBK};
    use std::fmt::Write;
    let mut encoder = GBK.new_encoder();
    let mut buffer = [0u8; 8];
    let mut growth = 0;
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
        growth += 6 * ch.len_utf16() - ch.len_utf8();
        if let Some(out) = json.as_deref_mut() {
            out.push_str(&input[start..pos]);
            for unit in ch.encode_utf16(&mut [0; 2]).iter() {
                write!(out, "\\u{unit:04x}").unwrap();
            }
        }
        start = end;
    }
    if let Some(out) = json { out.push_str(&input[start..]); }
    growth
}

fn check_body(body: &str) -> Result<(),String> {
    if body.trim().is_empty() { return Err("批注内容不能为空".into()); }
    if body.len() > MAX_BODY_BYTES { return Err(format!("批注内容不能超过 {MAX_BODY_BYTES} 字节")); }
    Ok(())
}

fn decode(tail: &[u8], base: u64) -> Option<Book> {
    let start = tail.windows(OPEN.len()).rposition(|w| w == OPEN.as_bytes())?;
    let separator = if tail[..start].ends_with(b"\r\n\r\n") { 4 }
        else if tail[..start].ends_with(b"\n\n") { 2 } else { return None; };
    let source = std::str::from_utf8(&tail[start+OPEN.len()..]).ok()?;
    let source = source.strip_suffix("\r\n").or_else(|| source.strip_suffix('\n')).unwrap_or(source);
    let (json, hash) = source.strip_suffix(CLOSE)?.rsplit_once(CHECKSUM)?;
    if hash.len() != 64 || json.contains("--") || json.contains(['<','>','\r','\n'])
        || format!("{:x}", Sha256::digest(json.as_bytes())) != hash { return None; }
    let book = Book { body_len: base + (start-separator) as u64, items: serde_json::from_str(json).ok()? };
    if book.items.is_empty() { return None; }
    book.validate(false).ok()?;
    Some(book)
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
    let base = range.start.saturating_sub(CONTEXT);
    let end = range.end.saturating_add(CONTEXT).min(len);
    let bytes = read(base, (end-base) as usize)?;
    let Some((skip, text)) = clip(&bytes) else { return Ok(None); };
    let base = base + skip as u64;
    if range.start < base { return Ok(None); }
    Ok(anchor_at(text, base, (range.start-base) as usize..(range.end-base) as usize))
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

fn locate<E>(r: &Review, len: u64, budget: &mut u64,
    read: &mut impl FnMut(u64,usize) -> Result<Vec<u8>,E>) -> Result<Option<Anchor>,E> {
    if let Some(anchor) = capture(r.from..r.to, len, read)?
        && anchor.quote == r.quote && anchor.prefix == r.prefix && anchor.suffix == r.suffix {
        return Ok(Some(anchor));
    }
    // 外部编辑后不能把旧坐标或遇到的第一段相同文字当作身份。只在有限邻域中
    // 比较完整引文，并以两侧连续相同的字符消歧。候选并列或扫描超预算均待定位。
    let base = r.from.saturating_sub(SEARCH_RADIUS);
    let end = r.to.saturating_add(SEARCH_RADIUS).min(len);
    if base >= end || *budget < end-base { return Ok(None); }
    *budget -= end-base;
    let bytes = read(base, (end-base) as usize)?;
    let Some((skip, text)) = clip(&bytes) else { return Ok(None); };
    let base = base + skip as u64;
    let mut best = None;
    let mut tied = false;
    let mut start = 0;
    let mut hits = 0;
    while let Some(pos) = text[start..].find(&r.quote) {
        hits += 1;
        if hits > 512 { return Ok(None); }
        let at = start + pos;
        let after = at + r.quote.len();
        let left = text[..at].chars().rev().zip(r.prefix.chars().rev())
            .take_while(|(a,b)| a == b).filter(|(ch,_)| !ch.is_whitespace()).count();
        let right = text[after..].chars().zip(r.suffix.chars())
            .take_while(|(a,b)| a == b).filter(|(ch,_)| !ch.is_whitespace()).count();
        let score = left + right;
        match best {
            Some((high, _)) if high > score => {}
            Some((high, _)) if high == score => tied = true,
            _ => { best = Some((score,at)); tied = false; }
        }
        start = at + r.quote.chars().next().unwrap().len_utf8();
    }
    let Some((score,at)) = best else { return Ok(None); };
    let from = base + at as u64;
    let to = from + r.quote.len() as u64;
    let edge = (r.prefix.is_empty() && from == 0) || (r.suffix.is_empty() && to == len);
    if tied || (score == 0 && !edge && !(r.prefix.is_empty() && r.suffix.is_empty())) { return Ok(None); }
    capture(from..to, len, read)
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
            assert_eq!(tail.matches("<!--").count(), 1);
            assert_eq!(tail.matches("-->").count(), 1);
            assert_eq!(tail.matches("--").count(), 2);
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
    fn gbk_growth_detaches_only_the_quotes_that_exhaust_the_remaining_budget() {
        let mut book = Book::parse("ab");
        let body = "🙂".repeat(MAX_BODY_BYTES / 4);
        for _ in 0..10 {
            book.attach(None, 0..2, false, &body, reader("ab")).unwrap();
        }
        let original = format!("ab{}", book.encode_gbk(false).unwrap());
        let mut book = Book::read(original.len() as u64, reader(&original), true).unwrap();
        assert_eq!(book.items.len(), 10);
        let expanded = format!("a{}b", "x".repeat(5000));
        book.rebase(&[(1,1,5000)], reader(&expanded), true).unwrap();
        assert!(book.items.iter().all(|r| r.body == body));
        assert!(book.items.iter().any(|r| !r.detached && r.quote == expanded));
        assert!(book.items.iter().any(|r| r.detached && r.quote == "ab"));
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
        for suffix in [tail.replace("请复核","被改动"), tail.replace("v1","v2"), format!("{tail}正文"),
            format!("{tail}\n"), "\n\n<!-- nomo-reviews:v1 [] -->".to_string()] {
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
        book.rebase(&[(5,5,1),(1,1,2),(3,3,3)], reader("0XXab中cdY9"), false).unwrap();
        assert_eq!(book.items[0].range(), Some(3..10));
        assert_eq!(book.items[0].quote, "ab中cd");
        book.rebase(&[(3,10,3)], reader("0XX新Y9"), false).unwrap();
        assert_eq!(book.items[0].range(), None);
        assert_eq!(book.items[0].quote, "ab中cd");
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
        book.rebase::<String>(&[(0,0,2)], |_,_| panic!("不应读取引文"), false).unwrap();
        assert_eq!(book.items[0].range(), Some(102..105));
        book.body_len = 7;
        book.items[0].from = 4;
        book.items[0].to = 7;
        book.items[1].from = 0;
        book.items[1].to = 3;
        book.refresh(reader("123 abc"), false).unwrap();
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
    }

    #[test]
    fn overflowing_quote_or_metadata_preserves_the_note_and_saveability() {
        let mut book = note("ab", "ab");
        book.rebase::<String>(&[(1,1,MAX_QUOTE_BYTES as u64)], |_,_| panic!("不应读取超长选区"), false).unwrap();
        assert!(book.items[0].detached);
        assert_eq!(book.items[0].quote, "ab");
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
        book.rebase(&[(1,1,4096)], reader(&expanded), false).unwrap();
        assert!(book.items.iter().all(|r| r.detached && r.body == text && r.quote == "ab"));
        assert!(book.encode(true).unwrap().len() <= MAX_TAIL_BYTES);
    }
}
