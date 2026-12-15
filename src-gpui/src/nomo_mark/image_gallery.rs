//! 按文档位置收集预览目标。仅在查看器打开期间持有地址，不读取图片内容。
use super::{
    native_port::NativeWindowPort, nomo_syntax::html_tag,
    parse::ParsedWindow, protocol::ControlError, session_window::WindowRequest,
};
use pulldown_cmark::{Event, Tag, TagEnd};
use std::mem::size_of;

pub(super) struct GalleryImage {
    pub byte: u64,
    pub src: Box<str>,
    pub embedded: Option<std::path::PathBuf>,
}

impl GalleryImage {
    fn new(byte: u64, src: &str) -> Self {
        let embedded = crate::embedded_images::is_data(src).then(|| crate::embedded_images::key(src));
        Self { byte, src: if embedded.is_some() { "Base64".into() } else { src.into() }, embedded }
    }
    fn size(&self) -> usize {
        self.src.len() + self.embedded.as_ref().map_or(0, |p| p.as_os_str().len())
    }
}

#[derive(Default)]
pub(super) struct ImageList {
    pub images: Vec<GalleryImage>,
    address_bytes: usize,
}

impl ImageList {
    pub fn single(byte: u64, src: String) -> Self {
        let image = GalleryImage::new(byte, &src);
        Self { address_bytes: image.size(), images: vec![image] }
    }

    pub fn estimated_bytes(&self) -> usize {
        self.images.capacity() * size_of::<GalleryImage>() + self.address_bytes
    }

    fn push(&mut self, byte: u64, src: &str) -> Result<(), ControlError> {
        let image = GalleryImage::new(byte, src);
        // 包括 Vec 扩容余量及全部地址；关闭浮层释放整份列表。
        if (self.images.len() + 1).max(4) * 2 * size_of::<GalleryImage>() + self.address_bytes + image.size() > 8 * 1024 * 1024 {
            return Err(ControlError::NeedsContext("文档图片列表超过 8 MiB 预览预算".into()));
        }
        self.address_bytes += image.size();
        self.images.push(image);
        Ok(())
    }

    fn append_window(&mut self, parsed: &ParsedWindow) -> Result<(), ControlError> {
        let base = parsed.identity.from_byte;
        // pulldown 可把多行 HTML 注释和原始文本元素拆成多个事件。
        // 只读真实起始标签，并让跳过状态跨越这些事件。
        let mut in_comment = false;
        let mut raw_element = None;
        let mut depth = 0usize;
        for (event, range) in &parsed.events {
            match event {
                Event::Start(Tag::Image { dest_url, .. }) => {
                    if depth == 0 && raw_element.is_none() && !in_comment && !parsed.context.reference_target_pending(range) {
                        self.push(base + range.start as u64, dest_url)?;
                    }
                    depth += 1;
                }
                Event::End(TagEnd::Image) => depth = depth.saturating_sub(1),
                Event::Html(_) | Event::InlineHtml(_) if depth == 0 => {
                    let html = &parsed.source[range.clone()];
                    if base == 0 && range.start == 0 && super::nomo_syntax::front_matter_end(html).is_some() { continue; }
                    let mut at = 0;
                    while at < html.len() {
                        if in_comment {
                            let Some(end) = html[at..].find("-->") else { break; };
                            at += end + 3;
                            in_comment = false;
                            continue;
                        }
                        let Some(next) = html[at..].find('<') else { break; };
                        let start = at + next;
                        at = start + 1;
                        if raw_element.is_none() && html[start..].starts_with("<!--") {
                            in_comment = true;
                            at = start + 4;
                            continue;
                        }
                        if raw_element.is_some() && !html[start..].starts_with("</") { continue; }
                        let Some(tag) = html_tag(html, start) else { continue; };
                        at = tag.end;
                        if let Some(name) = &raw_element {
                            if tag.closing && &tag.name == name { raw_element = None; }
                        } else if !tag.closing {
                            match tag.name.as_str() {
                                "script" | "style" | "textarea" | "pre" | "code" => raw_element = Some(tag.name),
                                "img" => if let Some(src) = tag.attrs.get("src") {
                                    self.push(base + (range.start + start) as u64, &html_escape::decode_html_entities(src))?;
                                },
                                _ => {}
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn collect(port: Option<&NativeWindowPort>, opened: &ParsedWindow, request: &WindowRequest) -> Result<Self, ControlError> {
        let mut list = Self::default();
        if let Some(port) = port {
            let revision = opened.identity.revision;
            let status = port.status()?;
            if status.revision != revision { return Err(ControlError::Stale); }
            if opened.identity.from_byte == 0 && opened.identity.to_byte == status.byte_length && !opened.context.pending_references {
                list.append_window(opened)?;
            } else {
                let index = port.ready_index(revision, request)?;
                let mut from = 0;
                while from < status.byte_length {
                    request.check()?;
                    let group = port.group_from_index(revision, from, None, request, index.clone())?;
                    if group.input.from_byte != from || group.input.to_byte <= from { return Err(ControlError::InvalidRange); }
                    from = group.input.to_byte;
                    if !group.input.text.contains(['!', '<']) { continue; }
                    let parsed = ParsedWindow::parse(group.input, "image-gallery", 0, group.context)?;
                    list.append_window(&parsed)?;
                }
            }
        } else {
            list.append_window(opened)?;
        }
        request.check()?;
        // 按源位置定位；不同位置引用同一地址仍然是不同张。
        list.images.sort_unstable_by_key(|image| image.byte);
        list.images.dedup_by(|later, earlier| {
            if later.byte != earlier.byte { return false; }
            list.address_bytes -= later.size();
            true
        });
        Ok(list)
    }
}
