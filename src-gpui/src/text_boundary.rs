//! 交互位置按扩展字素簇划分。所有返回值均为 UTF-8 字节偏移。
use icu_segmenter::WordSegmenter;
use std::ops::Range;
use unicode_segmentation::GraphemeCursor;

pub fn utf16_to_utf8(text: &str, offset: usize) -> usize {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        if units + ch.len_utf16() > offset {
            return byte;
        }
        units += ch.len_utf16();
    }
    text.len()
}

pub fn utf8_to_utf16(text: &str, offset: usize) -> usize {
    let mut end = offset.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].encode_utf16().count()
}

pub(crate) fn next(text: &str, at: usize) -> usize {
    let at = text.floor_char_boundary(at.min(text.len()));
    GraphemeCursor::new(at, text.len(), true).next_boundary(text, 0).ok().flatten().unwrap_or(text.len())
}

// 长中文段落不能在每次鼠标移动时从段首分词。取足够的双向上下文，
// 切口落在拉丁标识符上时延伸到词边界，不拆开长标识符。
fn context(text: &str, at: usize) -> Range<usize> {
    const SIDE: usize = 1024;
    let mut start = floor(text, at.saturating_sub(SIDE));
    let mut end = ceil(text, at.saturating_add(SIDE).min(text.len()));
    let identifier = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'\'');
    while start > 0 && identifier(text.as_bytes()[start - 1]) {
        start -= 1;
    }
    while end < text.len() && identifier(text.as_bytes()[end]) {
        end += 1;
    }
    start..end
}

/// 双击、按词移动和删除共用同一个词典。只返回原文上的范围。
pub(crate) fn word_at(text: &str, at: usize) -> Range<usize> {
    let at = floor(text, at);
    if at == text.len() {
        return at..at;
    }
    let span = context(text, at);
    let segmenter = WordSegmenter::new_dictionary(Default::default());
    let mut start = span.start;
    for boundary in segmenter.segment_str(&text[span.clone()]).skip(1) {
        let end = span.start + boundary;
        if end > at {
            return floor(text, start)..ceil(text, end);
        }
        start = end;
    }
    at..next(text, at)
}

fn spacing(ch: char) -> bool {
    ch.is_whitespace() && ch != '\n' && ch != '\r'
}

pub(crate) fn word_edge(text: &str, at: usize, forward: bool) -> usize {
    word_edge_for_platform(text, at, forward, cfg!(target_os = "windows"))
}

fn word_edge_for_platform(text: &str, at: usize, forward: bool, next_start: bool) -> usize {
    let at = floor(text, at);
    if !forward {
        let end = text[..at].trim_end_matches(spacing).len();
        if end == 0 {
            return 0;
        }
        let probe = previous(text, end);
        if at > end && text[probe..end].starts_with(['\r', '\n']) {
            return end;
        }
        return word_at(text, probe).start;
    }
    if at == text.len() {
        return at;
    }
    if text[at..].starts_with(['\r', '\n']) {
        return next(text, at);
    }
    let skip = |from| text.len() - text[from..].trim_start_matches(spacing).len();
    if next_start {
        let next = skip(at);
        if next > at {
            return next;
        }
        skip(word_at(text, at).end)
    } else {
        let start = skip(at);
        if text[start..].starts_with(['\r', '\n']) {
            return start;
        }
        word_at(text, start).end
    }
}

#[test]
fn selection_dictionary_matches_mixed_browser_examples() {
    for (text, ch, word) in [
        ("今天我们一起研究人工智能的发展。", "智", "智能"),
        ("今天我们一起研究人工智能的发展。", "研", "研究"),
        ("你好Nomo123工作", "m", "Nomo123"),
        ("a 3.14 5", ".", "3.14"),
        ("A foo_bar B", "_", "foo_bar"),
        ("foo-bar", "-", "-"),
        ("foo-bar", "b", "bar"),
        ("hello@example.org", "x", "example.org"),
        ("I don't", "'", "don't"),
        ("U.S.A.", "S", "U.S.A"),
        ("👩‍👩‍👦‍👦!", "👩", "👩‍👩‍👦‍👦"),
        ("e\u{301}cho", "e", "e\u{301}cho"),
    ] {
        assert_eq!(&text[word_at(text, text.find(ch).unwrap())], word, "{text}");
    }
    let long = format!("{} {} abc", "中".repeat(10_000), "N".repeat(6000));
    assert_eq!(word_at(&long, 33_001), 30_001..36_001);
}

#[test]
fn selection_word_edges_preserve_space_conventions_and_crlf() {
    let text = "First alpha   beta\r\n  你好世界";
    for next_start in [false, true] {
        let step = |at, forward| word_edge_for_platform(text, at, forward, next_start);
        assert_eq!(step(0, true), if next_start { 6 } else { 5 });
        assert_eq!(step(8, true), if next_start { 14 } else { 11 });
        assert_eq!(step(14, false), 6);
        assert_eq!(step(18, true), 20);
        assert_eq!(step(20, false), 18);
        assert_eq!(step(text.len(), false), text.find("世界").unwrap());
    }
}

pub(crate) fn floor(text: &str, at: usize) -> usize {
    let at = text.floor_char_boundary(at.min(text.len()));
    let mut cursor = GraphemeCursor::new(at, text.len(), true);
    if cursor.is_boundary(text, 0).unwrap_or(false) {
        at
    } else {
        cursor.prev_boundary(text, 0).ok().flatten().unwrap_or(0)
    }
}

pub(crate) fn ceil(text: &str, at: usize) -> usize {
    let at = text.ceil_char_boundary(at.min(text.len()));
    let mut cursor = GraphemeCursor::new(at, text.len(), true);
    if cursor.is_boundary(text, 0).unwrap_or(false) {
        at
    } else {
        cursor.next_boundary(text, 0).ok().flatten().unwrap_or(text.len())
    }
}

pub(crate) fn previous(text: &str, at: usize) -> usize {
    let at = text.ceil_char_boundary(at.min(text.len()));
    GraphemeCursor::new(at, text.len(), true).prev_boundary(text, 0).ok().flatten().unwrap_or(0)
}

#[test]
fn hit_boundary_does_not_split_composed_text_or_windows_newlines() {
    for cluster in ["\r\n", "e\u{301}", "👨‍👩‍👧‍👦", "👍🏽", "🇨🇳", "中", "क्ष"] {
        let text = format!("a{cluster}b");
        let end = 1 + cluster.len();
        for at in 2..end {
            assert_eq!(floor(&text, at), 1, "{text} at {at}");
            assert_eq!(ceil(&text, at), end, "{text} at {at}");
        }
        assert_eq!(previous(&text, end), 1);
    }
}
