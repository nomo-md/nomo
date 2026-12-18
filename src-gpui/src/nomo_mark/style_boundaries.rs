//! 易读模式中的纯样式标签不占光标步数。只记录当前窗口内配对的源码位置，
//! 不加入会在选中时显露标记的 InlineFormat，也不保存属性或正文副本。
use super::{nomo_syntax, protocol::DocumentSelection};
use std::ops::Range;

#[derive(Clone)]
struct Marker {
    range: Range<usize>,
    partner: usize,
}

#[derive(Clone, Default)]
pub(super) struct StyleBoundaries {
    markers: Vec<Marker>,
}

#[derive(Default)]
pub(super) struct Builder {
    tags: StyleBoundaries,
    stack: Vec<(&'static str, Option<usize>)>,
    overflow: usize,
}

impl Builder {
    pub fn observe(&mut self, source: &str, range: &Range<usize>) {
        let raw = source[range.clone()].trim_start_matches("</").trim_start_matches('<');
        let word = raw.split(['>', ' ', '\n', '\r', '\t']).next().unwrap_or_default();
        let Some(name) = ["span", "font", "kbd", "small", "big"].into_iter()
            .find(|name| word.eq_ignore_ascii_case(name)) else { return; };
        let Some(tag) = nomo_syntax::html_tag(source, range.start)
            .filter(|tag| tag.end == range.end && tag.name == name && !tag.self_closing)
        else { return; };
        let markers = &mut self.tags.markers;
        if tag.closing {
            if self.overflow > 0 {
                self.overflow -= 1;
                return;
            }
            let Some(index) = self.stack.iter().rposition(|(open, _)| *open == name) else { return; };
            let (_, opening) = self.stack[index];
            self.stack.truncate(index);
            if let Some(opening) = opening {
                markers[opening].partner = markers.len();
                markers.push(Marker { range: range.clone(), partner: opening });
            }
        } else if self.stack.len() >= 64 {
            self.overflow += 1;
        } else {
            let object = tag.attrs.get("class").is_some_and(|value| matches!(value.as_str(), "comment-inline" | "math-inline"));
            let opening = (!object).then(|| {
                let index = markers.len();
                markers.push(Marker { range: range.clone(), partner: index });
                index
            });
            self.stack.push((name, opening));
        }
    }

    pub fn end_block(&mut self) {
        self.stack.clear();
        self.overflow = 0;
    }

    pub fn finish(self) -> StyleBoundaries { self.tags }
}

// 仅新生成的右半段需要去除唯一锚点。已有标签保留原始属性顺序和引号。
pub(super) fn continue_tag(raw: &str, output: &mut String) {
    let Some(tag) = nomo_syntax::html_tag(raw, 0).filter(|tag| tag.attrs.contains_key("id")
        || tag.attrs.contains_key("name") || tag.attrs.keys().any(|key| key.starts_with("on")))
    else { output.push_str(raw); return; };
    output.push('<');
    output.push_str(&tag.name);
    for (key, value) in tag.attrs {
        if matches!(key.as_str(), "id" | "name") || key.starts_with("on") { continue; }
        output.push(' ');
        output.push_str(&key);
        output.push_str("=\"");
        output.push_str(&html_escape::encode_double_quoted_attribute(&value));
        output.push('"');
    }
    output.push('>');
}

impl StyleBoundaries {
    // HTML 容器内的样式与 Markdown 行内事件不同。只在分段、跨标签编辑及越过
    // 隐藏标记删除时，按当前单元格建立临时边界；常规键入不重新扫描标签。
    pub(super) fn for_cell(source: &str, content: Range<usize>) -> Option<Self> {
        let mut tags = Self::default();
        let mut stack = Vec::new();
        let mut at = content.start;
        while let Some(offset) = source[at..content.end].find('<') {
            let start = at + offset;
            if source[start..content.end].starts_with("<!--") {
                at = start + 4 + source[start + 4..content.end].find("-->")? + 3;
                continue;
            }
            let tag = nomo_syntax::html_tag(&source[..content.end], start)?;
            at = tag.end;
            if tag.self_closing || matches!(tag.name.as_str(), "br" | "wbr" | "img" | "source" | "input" | "p") { continue; }
            let index = tags.markers.len();
            let partner = if tag.closing {
                let (name, opening): (String, usize) = stack.pop()?;
                if name != tag.name { return None; }
                tags.markers[opening].partner = index;
                opening
            } else {
                if stack.len() >= 128 { return None; }
                stack.push((tag.name, index));
                index
            };
            tags.markers.push(Marker { range: start..at, partner });
        }
        stack.is_empty().then_some(tags)
    }

    pub fn estimated_bytes(&self) -> usize {
        self.markers.capacity() * std::mem::size_of::<Marker>()
    }

    pub fn is_empty(&self) -> bool { self.markers.is_empty() }

    // 同一个画面位置可跨过多个隐藏标签。删除向目标字符靠拢，选区向内靠拢。
    pub fn skip(&self, mut at: usize, forward: bool) -> usize {
        if forward {
            let first = self.markers.partition_point(|m| m.range.end <= at);
            for marker in &self.markers[first..] {
                if marker.range.start > at { break; }
                at = marker.range.end;
            }
        } else {
            let end = self.markers.partition_point(|m| m.range.start < at);
            for marker in self.markers[..end].iter().rev() {
                if marker.range.end < at { break; }
                at = marker.range.start;
            }
        }
        at
    }

    pub fn snap(&self, at: usize) -> usize {
        let index = self.markers.partition_point(|m| m.range.end <= at);
        if let Some(marker) = self.markers.get(index).filter(|m| m.range.start < at) {
            return if marker.partner > index { marker.range.end } else { marker.range.start };
        }
        at
    }

    // 长标签在画面上宽度为零。若按源码距离找到了上一行，先找标签另一侧的同一落点。
    pub fn nearest_caret(&self, at: usize, nearest: impl Fn(usize) -> Option<usize>) -> Option<usize> {
        let at = self.snap(at);
        let candidate = nearest(at)?;
        if candidate == at || self.is_empty() { return Some(candidate); }
        let other = self.skip(at, candidate < at);
        if other != at && nearest(other) == Some(other) { return Some(other); }
        Some(candidate)
    }

    pub fn input_range(&self, range: Range<usize>) -> Range<usize> {
        if range.is_empty() {
            let at = self.snap(range.start);
            return at..at;
        }
        let start = self.skip(range.start, true);
        let end = self.skip(range.end, false);
        if start >= end { return end..end; }
        // 显式选中整对标签时（如全选），替换范围应包含它们。
        let first = self.markers.partition_point(|m| m.range.end <= range.start);
        let last = self.markers.partition_point(|m| m.range.start < range.end);
        let left = self.markers[first..last].iter().take_while(|m| m.range.end <= start)
            .find(|m| m.range.start >= range.start && (first..last).contains(&m.partner));
        let right = self.markers[first..last].iter().rev().take_while(|m| m.range.start >= end)
            .find(|m| m.range.end <= range.end && (first..last).contains(&m.partner));
        left.map_or(start, |m| m.range.start)..right.map_or(end, |m| m.range.end)
    }

    pub fn selection(&self, selection: DocumentSelection, base: u64) -> DocumentSelection {
        let range = selection.range();
        if self.is_empty() || range.start < base { return selection; }
        let cut = self.input_range((range.start - base) as usize..(range.end - base) as usize);
        let (start, end) = (base + cut.start as u64, base + cut.end as u64);
        if selection.anchor_byte < selection.head_byte {
            DocumentSelection { anchor_byte: start, head_byte: end }
        } else {
            DocumentSelection { anchor_byte: end, head_byte: start }
        }
    }

    // 分段时整组结束标记归左，起始标记归右。两段相邻样式之间只保留一个落点。
    pub fn break_at(&self, at: usize) -> usize {
        let mut boundary = self.skip(at, false);
        let first = self.markers.partition_point(|m| m.range.end <= boundary);
        for (index, marker) in self.markers.iter().enumerate().skip(first) {
            if marker.range.start != boundary || marker.partner >= index { break; }
            boundary = marker.range.end;
        }
        boundary
    }

    // 原样复用属性、实体及大小写。跨样式选区只补回仍有正文的一侧所需的标签。
    pub fn balance(&self, source: &str, cut: Range<usize>, text: &mut String, paragraph: bool) -> usize {
        if self.is_empty() || (!paragraph && cut.is_empty()) { return 0; }
        let first = self.markers.partition_point(|m| m.range.end <= cut.start);
        let end = self.markers.partition_point(|m| m.range.start < cut.end);
        if paragraph {
            let mut closing = String::new();
            for marker in self.markers[..first].iter().rev() {
                if marker.partner >= first {
                    closing.push_str(&source[self.markers[marker.partner].range.clone()]);
                }
            }
            text.insert_str(0, &closing);
            let before_opening = text.len();
            for marker in &self.markers[..end] {
                if marker.partner >= end {
                    let raw = &source[marker.range.clone()];
                    if marker.range.end <= cut.start {
                        continue_tag(raw, text);
                    } else {
                        // 开标签本身被选区覆盖时只移动一次，原锚点随右侧文字保留。
                        text.push_str(raw);
                    }
                }
            }
            return closing.len() + text.len() - before_opening;
        }
        for marker in &self.markers[first..end] {
            if !(first..end).contains(&marker.partner) {
                text.push_str(&source[marker.range.clone()]);
            }
        }
        0
    }
}
