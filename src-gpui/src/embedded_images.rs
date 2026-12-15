//! Markdown 内嵌图片。路径键只包含摘要，原始数据随解析窗口释放。
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageDecoder, ImageFormat};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{Cursor, Read},
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, Weak},
};

pub const STRATEGY: &str = "embed-base64";
pub fn is_data(s: &str) -> bool {
    s.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("data:"))
}

pub fn parts(src: &str) -> Option<(&'static str, &str)> {
    let (head, body) = src.split_once(',')?;
    let mime = match head.to_ascii_lowercase().as_str() {
        "data:image/png;base64" => "image/png",
        "data:image/jpg;base64" | "data:image/jpeg;base64" => "image/jpeg",
        "data:image/gif;base64" => "image/gif",
        "data:image/webp;base64" => "image/webp",
        "data:image/bmp;base64" => "image/bmp",
        "data:image/svg+xml;base64" => "image/svg+xml",
        _ => return None,
    };
    Some((mime, body))
}

pub fn extension(mime: &str) -> &str {
    match mime {
        "image/jpeg" => "jpg",
        "image/svg+xml" => "svg",
        _ => mime.trim_start_matches("image/"),
    }
}

fn inspect(bytes: &[u8]) -> Result<&'static str, String> {
    use crate::images::{MAX_DECODE_BYTES, MAX_INPUT_BYTES, MAX_INPUT_PIXELS};
    if bytes.is_empty() || bytes.len() as u64 > MAX_INPUT_BYTES {
        return Err("图片为空或超过现有图片输入预算".into());
    }
    let (mime, format) = match image::guess_format(bytes) {
        Ok(f @ ImageFormat::Png) => ("image/png", f),
        Ok(f @ ImageFormat::Jpeg) => ("image/jpeg", f),
        Ok(f @ ImageFormat::Gif) => ("image/gif", f),
        Ok(f @ ImageFormat::WebP) => ("image/webp", f),
        Ok(f @ ImageFormat::Bmp) => ("image/bmp", f),
        _ => {
            let xml = std::str::from_utf8(bytes).map_err(|_| "图片格式不支持")?;
            if !xml.trim_start_matches('\u{feff}').trim_start().starts_with('<') {
                return Err("图片格式不支持".into());
            }
            crate::images::validate_svg(bytes)?;
            return Ok("image/svg+xml");
        }
    };
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    reader.limits(limits);
    let decoder = reader.into_decoder().map_err(|_| "图片内容损坏")?;
    let (w, h) = decoder.dimensions();
    if w == 0
        || h == 0
        || u64::from(w) * u64::from(h) > MAX_INPUT_PIXELS
        || decoder.total_bytes() > MAX_DECODE_BYTES
    {
        return Err("图片超过现有尺寸或解码资源预算".into());
    }
    Ok(mime)
}

pub fn decode(src: &str, budget: usize) -> Result<Vec<u8>, String> {
    let (mime, body) = parts(src).ok_or("不支持的内嵌图片格式")?;
    if body.len() > budget.div_ceil(3) * 4 {
        return Err("图片超过现有资源预算".into());
    }
    let bytes = STANDARD.decode(body).map_err(|_| "图片 Base64 编码无效")?;
    if bytes.len() > budget {
        return Err("图片超过现有资源预算".into());
    }
    if inspect(&bytes)? != mime {
        return Err("图片类型与内容不符".into());
    }
    Ok(bytes)
}
pub fn original(src: &str) -> Result<Vec<u8>, String> {
    decode(src, crate::images::MAX_INPUT_BYTES as usize)
}

pub fn encode(bytes: &[u8]) -> Result<String, String> {
    let mime = inspect(bytes)?;
    let mut result = format!("data:{mime};base64,");
    STANDARD.encode_string(bytes, &mut result);
    Ok(result)
}
pub fn from_path(path: &Path) -> Result<String, String> {
    let mut bytes = Vec::new();
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("无法读取图片文件".into());
    }
    file.take(crate::images::MAX_INPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    encode(&bytes)
}

// NUL 不可能出现在实际文件路径中。用户传来的字符串不能直接作为内部键。
const PREFIX: &str = "\0nomo-image:";
pub fn is_key(path: &Path) -> bool {
    path.to_str().is_some_and(|s| s.starts_with(PREFIX))
}
pub fn key(src: &str) -> PathBuf {
    format!("{PREFIX}{:x}", Sha256::digest(src.as_bytes())).into()
}

pub struct Lease {
    pub event_at: usize,
    key: PathBuf,
    source: Arc<str>,
    range: Range<usize>,
}
type Registry = HashMap<PathBuf, Vec<Weak<Lease>>>;
static LIVE: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);
impl Drop for Lease {
    fn drop(&mut self) {
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entries) = live.get_mut(&self.key) {
            entries.retain(|lease| lease.strong_count() != 0);
            if entries.is_empty() {
                live.remove(&self.key);
            }
        }
    }
}
impl Lease {
    pub fn display_key(&self) -> &str {
        self.key.to_str().expect("ASCII image key")
    }
    fn attach(event_at: usize, source: Arc<str>, range: Range<usize>) -> Arc<Self> {
        let key = key(&source[range.clone()]);
        let lease = Arc::new(Self {
            event_at,
            key: key.clone(),
            source,
            range,
        });
        LIVE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_default()
            .push(Arc::downgrade(&lease));
        lease
    }
    pub fn cost(&self, source: &Arc<str>) -> usize {
        std::mem::size_of::<Self>()
            + self.key.as_os_str().len()
            + if Arc::ptr_eq(&self.source, source) {
                0
            } else {
                self.source.len()
            }
    }
    pub fn bytes(&self) -> Result<Vec<u8>, String> {
        original(&self.source[self.range.clone()])
    }
}
pub fn lookup(key: &Path) -> Option<Arc<Lease>> {
    LIVE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)?
        .iter()
        .find_map(Weak::upgrade)
}

// 仅用于已知图片、HTML 标签及引用定义内的地址定位，不把普通文本当作图片。
pub static ADDRESS: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i-u)data:image/(?:png|jpe?g|gif|webp|bmp|svg\+xml);base64,[A-Za-z0-9+/]+=*")
        .unwrap()
});

pub fn leases(source: &Arc<str>, events: &[(pulldown_cmark::Event<'_>, Range<usize>)]) -> Vec<Arc<Lease>> {
    use pulldown_cmark::{Event, Tag};
    let mut images = Vec::new();
    for (event, span) in events {
        match event {
            Event::Start(Tag::Image { dest_url, .. }) if is_data(dest_url) => {
                if let Some(at) = source[span.clone()].find(dest_url.as_ref()) {
                    let at = span.start + at;
                    images.push(Lease::attach(span.start, source.clone(), at..at + dest_url.len()));
                } else {
                    images.push(Lease::attach(
                        span.start,
                        Arc::from(dest_url.as_ref()),
                        0..dest_url.len(),
                    ));
                }
            }
            Event::InlineHtml(_) | Event::Html(_) => {
                for addr in ADDRESS.find_iter(&source[span.clone()]) {
                    images.push(Lease::attach(
                        span.start,
                        source.clone(),
                        span.start + addr.start()..span.start + addr.end(),
                    ));
                }
            }
            _ => {}
        }
    }
    images.sort_by_key(|i| i.event_at);
    images
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Body {
    pub range: Range<usize>,
    pub mime: &'static str,
    pub bytes: usize,
}

pub fn bodies(source: &str, events: &[(pulldown_cmark::Event<'_>, Range<usize>)]) -> Vec<Body> {
    use pulldown_cmark::{Event, Tag};
    if !ADDRESS.is_match(source) {
        return Vec::new();
    }
    let mut bodies = Vec::new();
    let mut add = |span: Range<usize>, url: &str| {
        let Some((mime, data)) = parts(url) else {
            return;
        };
        let Some(pos) = source.get(span.clone()).and_then(|s| s.find(url)) else {
            return;
        };
        if data.is_empty()
            || !data
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        {
            return;
        }
        let end = span.start + pos + url.len();
        bodies.push(Body {
            range: end - data.len()..end,
            mime,
            bytes: data.trim_end_matches('=').len() * 3 / 4,
        });
    };
    for (event, span) in events {
        match event {
            Event::Start(Tag::Image { dest_url, .. }) => add(span.clone(), dest_url),
            Event::InlineHtml(_) | Event::Html(_) => {
                let mut at = span.start;
                while let Some((tag, html)) =
                    crate::nomo_mark::image_properties::html_image_tag(source, at..span.end)
                {
                    at = tag.end;
                    add(tag, &html.attrs["src"]);
                }
            }
            _ => {}
        }
    }
    if source.contains("]:") {
        for (_, def) in pulldown_cmark::Parser::new(source).reference_definitions().iter() {
            add(def.span.clone(), &def.dest);
        }
    }
    bodies.sort_unstable_by_key(|body| body.range.start);
    bodies.dedup_by_key(|body| body.range.start);
    bodies
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn base64_supported_formats_and_restricted_svg() {
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Gif,
            ImageFormat::WebP,
            ImageFormat::Bmp,
        ] {
            let mut out = Cursor::new(Vec::new());
            image::DynamicImage::new_rgb8(3, 2)
                .write_to(&mut out, format)
                .unwrap();
            let data = out.into_inner();
            let url = encode(&data).unwrap();
            assert_eq!(original(&url).unwrap(), data);
            if format == ImageFormat::Jpeg {
                assert_eq!(original(&url.replace("jpeg", "JPG")).unwrap(), data);
            }
        }
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><circle r="2"/></svg>"#;
        assert_eq!(original(&encode(svg).unwrap()).unwrap(), svg);
        let external = br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><image href="other.png" width="4" height="4"/></svg>"#;
        assert!(encode(external).is_err());
    }
    #[test]
    fn base64_large_batch_uses_existing_import_budget() {
        use crate::image_import::{ImageInput, ImageSettings, defaults, import_inputs};
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(1700, 1700)
            .write_to(&mut out, ImageFormat::Bmp)
            .unwrap();
        let bytes: Arc<[u8]> = out.into_inner().into();
        assert!(bytes.len() > 8 * 1024 * 1024);
        let input = ImageInput::Bytes {
            name: "large.bmp".into(),
            bytes: bytes.clone(),
        };
        let mut settings = ImageSettings::read(&defaults());
        settings.strategy = STRATEGY.into();
        let result = import_inputs(
            vec![input.clone(), input],
            Path::new(""),
            &settings,
            &Default::default(),
        )
        .unwrap();
        assert_eq!(result.images.len(), 2);
        assert_eq!(original(&result.images[1].src).unwrap(), bytes.as_ref());
    }
}
