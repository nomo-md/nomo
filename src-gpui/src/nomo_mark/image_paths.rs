//! 仅在解析输入中给含空格的本地图片地址补尖括号。所有事件仍指向原文字节。
use pulldown_cmark::{Event, LinkType, Options, Parser, Tag};
use std::{borrow::Cow, ops::Range, path::Path};

pub(crate) struct ImagePaths<'a> {
    pub text: Cow<'a, str>,
    // 图片地址中间没有子事件，只需在地址结束时校准一次偏移。
    ends: Vec<(usize, usize)>,
}

impl<'a> ImagePaths<'a> {
    pub fn original(&self, range: Range<usize>) -> Range<usize> {
        if self.ends.is_empty() { return range; }
        let map = |at| {
            let n = self.ends.partition_point(|&(projected, _)| projected <= at);
            if n == 0 { return at; }
            let (projected, original) = self.ends[n - 1];
            original + (at - projected)
        };
        map(range.start)..map(range.end)
    }

    fn wrap(input: &'a str, source: &str, paths: &[(usize, Range<usize>)]) -> Self {
        if paths.is_empty() {
            return Self { text: Cow::Borrowed(input), ends: Vec::new() };
        }
        let mut text = String::with_capacity(input.len() + 2 * paths.len());
        let mut ends = Vec::with_capacity(paths.len());
        let mut from = 0;
        for (_, path) in paths {
            text.push_str(&input[from..path.start]);
            text.push('<');
            // 路径中的反斜杠转义（如 \(1\)）不能继承公式投影。
            let raw = &source[path.clone()];
            if raw.contains(r"\ ") {
                text.push_str(&raw.replace(r"\ ", " "));
            } else {
                text.push_str(raw);
            }
            text.push('>');
            ends.push((text.len(), path.end));
            from = path.end;
        }
        text.push_str(&input[from..]);
        Self { text: Cow::Owned(text), ends }
    }
}

/// input 可以是等长的公式投影，source 为同一片段的原文。
pub(crate) fn project<'a>(input: &'a str, source: &str, options: Options) -> ImagePaths<'a> {
    debug_assert_eq!(input.len(), source.len());
    let mut paths = Vec::new();
    let mut starts = source.match_indices("![").peekable();
    while let Some((start, _)) = starts.next() {
        // 下一处图片开头截断未闭合的输入，避免重复扫描后缀。
        let end = starts.peek().map_or(source.len(), |&(next, _)| next);
        let label = &source[start + 1..end];
        let Some(close) = super::link_edit::label_end(label) else { continue };
        let Some(tail) = label[close + 1..].strip_prefix('(') else { continue };
        let tail = tail.trim_start_matches([' ', '\t']);
        if let Some(len) = local_path_len(tail) {
            let at = end - tail.len();
            paths.push((start, at..at + len));
        }
    }

    let wrapped = ImagePaths::wrap(input, source, &paths);
    if paths.is_empty() {
        return wrapped;
    }
    // 由 Markdown 解析器确认图片边界。代码、注释、转义文本和未闭合的标题不能被改写。
    let mut images = Parser::new_ext(&wrapped.text, options)
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            Event::Start(Tag::Image { link_type: LinkType::Inline, .. }) => Some(wrapped.original(range)),
            _ => None,
        })
        .peekable();
    let count = paths.len();
    paths.retain(|(start, path)| {
        while images.peek().is_some_and(|span| span.start < *start) {
            images.next();
        }
        images.peek().is_some_and(|span| span.start == *start && span.end > path.end)
    });
    drop(images);
    if paths.len() == count { return wrapped; }
    drop(wrapped);
    ImagePaths::wrap(input, source, &paths)
}

fn local_path_len(tail: &str) -> Option<usize> {
    let bytes = tail.as_bytes();
    if tail.starts_with('<') || tail.starts_with("//") {
        return None;
    }
    let mut depth = 0;
    let mut paren_title = None;
    let mut at = 0;
    let end = loop {
        let ch = *bytes.get(at)?;
        let separated = depth == 0 && at > 0 && matches!(bytes[at - 1], b' ' | b'\t');
        match ch {
            b'\\' if bytes.get(at + 1).is_some_and(u8::is_ascii_punctuation) => at += 1,
            b'"' | b'\'' if separated => break at,
            b'\t' | b'\r' | b'\n' if depth == 0 => break at,
            b'(' => {
                if depth == 0 { paren_title = separated.then_some(at); }
                depth += 1;
            }
            b')' if depth == 0 => break at,
            b')' => {
                depth -= 1;
                // 区分文件名中的 “ (1).png” 和末尾的 “ (标题))”。
                if depth == 0 && let Some(start) = paren_title
                    && tail[at + 1..].trim_start_matches([' ', '\t']).starts_with(')')
                {
                    break start;
                }
            }
            b':' if at == 1 && bytes[0].is_ascii_alphabetic()
                && matches!(bytes.get(2), Some(b'/' | b'\\')) && !tail[2..].starts_with("//") => {}
            b':' | b'<' | b'>' | b'"' | 0..=31 => return None,
            _ => {}
        }
        at += 1;
    };
    // 只放宽资源管理支持的本地图片，避免把未加引号的说明当成文件名。
    let path = tail[..end].trim_end_matches([' ', '\t']);
    (path.contains(' ') && crate::images::is_image_extension(Path::new(path))).then_some(path.len())
}
