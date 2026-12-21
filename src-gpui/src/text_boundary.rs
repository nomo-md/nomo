//! 交互位置按扩展字素簇划分。所有返回值均为 UTF-8 字节偏移。
use unicode_segmentation::GraphemeCursor;

pub(crate) fn floor(text: &str, at: usize) -> usize {
    let at = text.floor_char_boundary(at.min(text.len()));
    let mut cursor = GraphemeCursor::new(at, text.len(), true);
    if cursor.is_boundary(text, 0).unwrap_or(false) { at }
    else { cursor.prev_boundary(text, 0).ok().flatten().unwrap_or(0) }
}

pub(crate) fn ceil(text: &str, at: usize) -> usize {
    let at = text.ceil_char_boundary(at.min(text.len()));
    let mut cursor = GraphemeCursor::new(at, text.len(), true);
    if cursor.is_boundary(text, 0).unwrap_or(false) { at }
    else { cursor.next_boundary(text, 0).ok().flatten().unwrap_or(text.len()) }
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
