//! 超长 HTML 图片块。沿用 HTML 扫描器的块边界，确认闭合前不发布图片对象。
use super::parser::{self, syntax::html_tag};
use std::borrow::Cow;

// 占位仍是可匹配的地址，下一段从 Base64 中间开始时可连同上段一起缩短。
const IMAGE: &str = "data:image/png;base64,AAAA";

pub(super) struct ImageContainer {
    shell: String,
    line_start: usize,
    pub(super) hash: u32,
}

impl ImageContainer {
    pub(super) fn starts(source: &str) -> bool {
        let Some(tag) = source.trim_start().strip_prefix('<') else { return false; };
        let name = tag.split([' ', '\t', '\r', '\n', '>']).next().unwrap_or("");
        ["p", "div", "center"].iter().any(|s| name.eq_ignore_ascii_case(s))
    }

    pub(super) fn new() -> Self {
        Self { shell: String::new(), line_start: 0, hash: parser::source_hash("") }
    }

    pub(super) fn push(&mut self, part: &str, bytes: u64) -> bool {
        // embedded_image 在显示时作为一个整体读取，不能把任意大的 HTML 转成单个窗口。
        let image_budget = crate::images::MAX_INPUT_BYTES.div_ceil(3) * 4;
        if bytes > image_budget + parser::MAX_SEMANTIC_BYTES as u64 { return false; }
        self.hash = part.encode_utf16().fold(self.hash, |h, ch| (h ^ u32::from(ch)).wrapping_mul(16777619));
        self.shell.push_str(part);
        let line = &self.shell[self.line_start..];
        if let Cow::Owned(short) = crate::embedded_images::ADDRESS.replace_all(line, IMAGE) {
            self.shell.truncate(self.line_start);
            self.shell.push_str(&short);
        }
        if part.ends_with(['\r', '\n']) { self.line_start = self.shell.len(); }
        self.shell.len() <= parser::MAX_SEMANTIC_BYTES
    }

    pub(super) fn complete(&self) -> bool {
        let source = self.shell.trim();
        let Some(open) = html_tag(source, 0) else { return false; };
        if open.closing || open.self_closing { return false; }
        let mut rest = source[open.end..].trim_start();
        let mut has_image = false;
        while let Some(tag) = html_tag(rest, 0) {
            rest = rest[tag.end..].trim_start();
            if tag.closing {
                return has_image && tag.name == open.name && !tag.self_closing
                    && tag.attrs.is_empty() && rest.is_empty();
            }
            if tag.name != "img" || !tag.attrs.get("src").is_some_and(|src| src == IMAGE) {
                return false;
            }
            has_image = true;
        }
        false
    }
}
