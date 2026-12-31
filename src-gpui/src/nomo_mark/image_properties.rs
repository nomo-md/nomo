//! 图片属性的局部往返。未修改时返回原字节；标题/表格保持单行 Markdown 属性写法。
use super::{html_table::{Cell, InlineAtom}, nomo_syntax::{HtmlTag, html_tag}, parse::ParsedWindow, protocol::ControlError};
use pulldown_cmark::{Event, Options, Parser, Tag};
use std::ops::Range;

/// 单击选图和右键菜单使用键盘删除的对象边界，包含已识别的 Markdown 图片属性。
pub(super) fn image_range_at(parsed: &ParsedWindow, at: usize) -> Option<Range<usize>> {
    let range = super::table_inline::atomic_range_at(parsed, at)?;
    let raw = &parsed.source[range.clone()];
    (raw.starts_with("![") || raw.as_bytes().get(..4).is_some_and(|tag| tag.eq_ignore_ascii_case(b"<img")))
        .then_some(range)
}

/// 只识别独立且仅有 align 属性的容器。不能吞掉链接、空标签或用户的其他属性。
fn alignment_container<'a>(parsed: &'a ParsedWindow, range: &Range<usize>) -> Option<(&'a Cell, HtmlTag)> {
    let source = &parsed.source;
    let fragment = parsed.html_fragments.iter().find(|fragment| fragment.source.contains(&range.start))?;
    let [cell] = fragment.cells.as_slice() else { return None; };
    if cell.source != fragment.source || cell.align.is_none()
        || range.start < cell.content.start || range.end > cell.content.end
        || !source[cell.content.start..range.start].trim_ascii().is_empty()
        || !source[range.end..cell.content.end].trim_ascii().is_empty()
    {
        return None;
    }
    let tag = html_tag(source, fragment.source.start)?;
    (tag.attrs.len() == 1 && tag.attrs.contains_key("align")).then_some((cell, tag))
}

/// 在对齐图片前回车会留下同样对齐的空 p。新图应独立使用自己的宽度和对齐。
pub(super) fn empty_alignment_paragraph(parsed: &ParsedWindow, range: &Range<usize>) -> Option<Range<usize>> {
    let (cell, tag) = alignment_container(parsed, range)?;
    (tag.name == "p" && parsed.source[range.clone()].trim_ascii().is_empty()).then(|| cell.source.clone())
}

pub(super) fn alignment_wrapper(parsed: &ParsedWindow, image: &Range<usize>) -> Option<Range<usize>> {
    if parsed.source.as_bytes().get(image.start) != Some(&b'<') { return None; }
    let (cell, tag) = alignment_container(parsed, image)?;
    let [run] = cell.runs.as_slice() else { return None; };
    (matches!(tag.name.as_str(), "p" | "div") && matches!(run.atom, Some(InlineAtom::Image { .. }))
        && run.source == *image).then(|| cell.source.clone())
}

/// 块级 HTML 图片的光标和删除共用实际标签范围，行尾换行及周围 HTML 留在原位。
pub(crate) fn html_image_tag(source: &str, range: Range<usize>) -> Option<(Range<usize>, HtmlTag)> {
    let offset = source.get(range.clone())?.as_bytes().windows(4)
        .position(|bytes| bytes.eq_ignore_ascii_case(b"<img"))?;
    let start = range.start + offset;
    let tag = html_tag(source, start)?;
    (tag.name == "img" && !tag.closing && tag.end <= range.end && tag.attrs.contains_key("src"))
        .then(|| (start..tag.end, tag))
}

/// 返回紧随 Markdown 图片的属性长度及值，供可见边界和原子删除共用。
pub(crate) fn markdown_attributes(tail: &str) -> Option<(usize, &str, &str)> {
    let attributes = tail.trim_start_matches([' ', '\t']);
    let (body, _) = attributes.strip_prefix('{')?.split_once('}')?;
    if body.contains(['\r', '\n']) { return None; }
    let mut width = "";
    let mut align = "";
    for attribute in body.split_whitespace() {
        let (key, value) = attribute.split_once('=')?;
        let value = value.strip_prefix('"').and_then(|value| value.strip_suffix('"')).unwrap_or(value);
        match key {
            "width" if ImageWidth::parse(value).is_some() => width = value,
            "align" if matches!(value, "left" | "center" | "right") => align = value,
            _ => return None,
        }
    }
    if width.is_empty() && align.is_empty() { return None; }
    Some((tail.len() - attributes.len() + body.len() + 2, width, align))
}

#[derive(Clone,Copy,Debug)]
pub enum ImageWidth {Pixels(f32),Percent(f32)}
impl ImageWidth {
    pub fn parse(value:&str)->Option<Self> {
        let value=value.trim();let percent=value.ends_with('%');
        let number=if percent {value.strip_suffix('%')?}else{value.strip_suffix("px").unwrap_or(value)}.parse::<f32>().ok()?;
        if !number.is_finite() || number<=0.0 || (percent && number>100.0){return None;}
        Some(if percent{Self::Percent(number)}else{Self::Pixels(number)})
    }
    pub fn resolve(self,available:f32,zoom:f32)->f32 {match self{Self::Pixels(value)=>value*zoom,Self::Percent(value)=>available*value/100.0}}
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImageProperties {
    pub src: String,
    pub alt: String,
    pub title: String,
    pub width: String,
    pub align: String,
}
impl ImageProperties {
    pub fn read(raw: &str) -> Option<Self> {
        if let Some(at) = raw.find("<img") {
            let tag = html_tag(raw, at)?;
            if tag.name != "img"
                || tag
                    .attrs
                    .keys()
                    .any(|k| !["src", "alt", "title", "width", "align"].contains(&k.as_str()))
            {
                return None;
            }
            let value = |name: &str| {
                tag.attrs
                    .get(name)
                    .map(|v| html_escape::decode_html_entities(v).into_owned())
                    .unwrap_or_default()
            };
            let mut align = value("align");
            if let Some(p) = html_tag(raw, 0).filter(|p| p.name == "p") {
                if p.attrs.keys().any(|k| k != "align") {
                    return None;
                }
                if let Some(a) = p.attrs.get("align") {
                    align = a.clone();
                }
            }
            return Some(Self {
                src: value("src"),
                alt: value("alt"),
                title: value("title"),
                width: value("width"),
                align,
            });
        }
        let images = super::image_paths::project(raw, raw, Options::empty());
        let mut events = Parser::new(&images.text).into_offset_iter();
        while let Some((event, range)) = events.next() {
            if let Event::Start(Tag::Image {
                dest_url, title, ..
            }) = event
            {
                let mut alt = String::new();
                for (event, _) in events.by_ref() {
                    match event {
                        Event::Text(text) | Event::Code(text) => alt.push_str(&text),
                        Event::End(pulldown_cmark::TagEnd::Image) => break,
                        _ => {}
                    }
                }
                let mut width = String::new();
                let mut align = String::new();
                if let Some(attrs) = raw[images.original(range).end..]
                    .strip_prefix('{')
                    .and_then(|r| r.split_once('}').map(|(s, _)| s))
                {
                    for attr in attrs.split_whitespace() {
                        let (key, value) = attr.split_once('=')?;
                        match key {
                            "width" => width = value.into(),
                            "align" => align = value.into(),
                            _ => return None,
                        }
                    }
                }
                return Some(Self {
                    src: dest_url.into_string(),
                    alt,
                    title: title.into_string(),
                    width,
                    align,
                });
            }
        }
        None
    }
    pub fn write(&self, original: &str, inline: bool, eol: &str) -> Result<String, ControlError> {
        if Self::read(original).as_ref() == Some(self) {
            return Ok(original.into());
        }
        if self.src.is_empty() || self.src.chars().any(char::is_control) {
            return Err(ControlError::InvalidRange);
        }
        if !matches!(self.align.as_str(), "" | "left" | "center" | "right") {
            return Err(ControlError::InvalidRange);
        }
        if !self.width.is_empty() {
            if ImageWidth::parse(&self.width).is_none() {
                return Err(ControlError::InvalidRange);
            }
        }
        let mut text = if inline && !original.trim_start().starts_with('<') {
            let alt = self
                .alt
                .replace('\\', "\\\\")
                .replace('[', "\\[")
                .replace(']', "\\]")
                .replace('\n', "&#10;")
                .replace('\r', "&#13;");
            let title = if self.title.is_empty() {
                String::new()
            } else {
                format!(
                    " \"{}\"",
                    self.title.replace('\\', "\\\\").replace('"', "\\\"")
                )
            };
            let mut text = if crate::embedded_images::parts(&self.src).is_some()
                && !self.src.contains(['(', ')', ' ', '&', '<', '>']) {
                format!("![{alt}]({}{title})", self.src)
            } else {
                let target = self.src.replace('&', "&amp;").replace('<', "%3C").replace('>', "%3E");
                format!("![{alt}](<{target}>{title})")
            };
            let mut attrs = Vec::new();
            if !self.width.is_empty() {
                attrs.push(format!("width={}", self.width));
            }
            if !self.align.is_empty() {
                attrs.push(format!("align={}", self.align));
            }
            if !attrs.is_empty() {
                text.push_str(&format!("{{{}}}", attrs.join(" ")));
            }
            text
        } else {
            let img = self.html(inline);
            if !inline && !self.align.is_empty() {
                format!("<p align=\"{}\">{eol}  {img}{eol}</p>", self.align)
            } else {
                img
            }
        };
        // 对象范围可能含原块结束换行。不能让图片属性变化粘连下一段。
        let suffix = &original[original.trim_end_matches(['\r', '\n']).len()..];
        text.push_str(suffix);
        Ok(text)
    }

    pub(crate) fn html(&self, inline: bool) -> String {
        let attr = |s: &str| html_escape::encode_double_quoted_attribute(s).into_owned();
        let mut img = format!("<img src=\"{}\" alt=\"{}\"", attr(&self.src), attr(&self.alt));
        if !self.title.is_empty() { img.push_str(&format!(" title=\"{}\"", attr(&self.title))); }
        if !self.width.is_empty() { img.push_str(&format!(" width=\"{}\"", attr(&self.width))); }
        if inline && !self.align.is_empty() { img.push_str(&format!(" align=\"{}\"", attr(&self.align))); }
        img.push('>');
        img
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn base64_width_and_alignment_keep_single_line_markdown() {
        let src = format!("data:image/png;base64,{}", "aBcD".repeat(2500));
        let mut p = ImageProperties { src, alt: "示例 [图]".into(), title: "标题".into(),
            width: "25%".into(), align: "center".into() };
        let text = p.write("",true,"\r\n").unwrap();
        assert!(text.contains("](data:image/png;base64,") && !text.contains(['\r','\n']));
        assert_eq!(ImageProperties::read(&text).unwrap(),p);
        p.width = "320px".into();
        let updated = p.write(&text,true,"\r\n").unwrap();
        assert_eq!(ImageProperties::read(&updated).unwrap(),p);
    }
    #[test]
    fn untouched_images_keep_bytes_and_changed_properties_keep_nomo_forms() {
        let raw = "![说明](a.png \"原题\"){width=320 align=center}";
        let mut p = ImageProperties::read(raw).unwrap();
        assert_eq!(p.write(raw, true, "\r\n").unwrap(), raw);
        p.width = "480".into();
        p.title = "引号\"&".into();
        let inline = p.write(raw, true, "\r\n").unwrap();
        assert_eq!(ImageProperties::read(&inline).unwrap(), p);
        let block = p.write(raw, false, "\r\n").unwrap();
        assert!(block.starts_with("<p align=\"center\">\r\n"));
        assert!(block.contains("&quot;&amp;"));
        assert_eq!(ImageProperties::read(&block).unwrap(), p);
        p.width = "NaN".into();
        assert!(p.write(raw, false, "\n").is_err());
    }
}
