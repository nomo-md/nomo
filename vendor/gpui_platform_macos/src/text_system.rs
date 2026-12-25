use anyhow::Result;
use gpui::{
    Bounds, DevicePixels, Font, FontId, FontMetrics, FontRun, FontStyle, GlyphId, Hsla, LineLayout,
    Pixels, PlatformTextSystem, RenderGlyphParams, ShapedRun, Size, TextRenderingMode, point, size,
};
use gpui_platform_apple::AppleTextSystem;
use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{Arc, RwLock},
};

/// 标记由平台合成斜体（synthetic oblique）的字体 ID。
/// GPUI 将 `FontId` 作为不透明哈希键使用，单独的高位可使直立与斜体字形在图集中完全隔离。
const SYNTHETIC_OBLIQUE_BIT: usize = 1usize << (usize::BITS - 2);
/// 约 13.5° 的倾斜切变系数（`tan(13.5°) ≈ 0.24`），兼顾中文与西文斜体辨识度。
const OBLIQUE_SHEAR: f32 = 0.24;
const MAX_CACHE_ENTRIES: usize = 2048;

#[derive(Clone, Copy)]
struct ItalicMeta {
    normal_base: FontId,
    synthetic: bool,
}

#[derive(Default)]
struct ItalicCache {
    /// 已解析过的斜体请求：`returned_font_id -> ItalicMeta`。
    fonts: HashMap<FontId, ItalicMeta>,
    /// CoreText 回退字体是否需要合成斜体：`(fallback_base_id, normal_base_id) -> needs_oblique`。
    fallbacks: HashMap<(FontId, FontId), bool>,
}

/// 包装 `AppleTextSystem`：保留原生斜体字体，同时为缺少物理斜体的字族（如 PingFang SC 等中文字体及回退字形）
/// 提供合成斜体，避免 macOS 上 `*斜体*` 退化为直立字体。
pub(crate) struct MacTextSystem {
    inner: AppleTextSystem,
    cache: RwLock<ItalicCache>,
}

impl MacTextSystem {
    pub(crate) fn new() -> Self {
        Self {
            inner: AppleTextSystem::new(),
            cache: RwLock::new(ItalicCache::default()),
        }
    }

    #[inline]
    fn is_oblique(font_id: FontId) -> bool {
        (font_id.0 & SYNTHETIC_OBLIQUE_BIT) != 0
    }

    #[inline]
    fn base_id(font_id: FontId) -> FontId {
        FontId(font_id.0 & !SYNTHETIC_OBLIQUE_BIT)
    }

    #[inline]
    fn with_oblique(font_id: FontId) -> FontId {
        FontId(font_id.0 | SYNTHETIC_OBLIQUE_BIT)
    }

    fn fallback_needs_oblique(
        &self,
        fallback_base: FontId,
        normal_base: FontId,
        sample: &str,
        font_size: Pixels,
    ) -> bool {
        let key = (fallback_base, normal_base);
        if let Ok(cache) = self.cache.read()
            && let Some(&needs) = cache.fallbacks.get(&key)
        {
            return needs;
        }
        // 用对应的常规基础字体对同一字符做一次轻量回退探测：
        // 若回退到完全相同的物理字体，说明该回退字体没有原生斜体变体，需施加合成斜体。
        let normal_run = [FontRun {
            len: sample.len(),
            font_id: normal_base,
        }];
        let probed = self.inner.layout_line(sample, font_size, &normal_run);
        let needs = probed
            .runs
            .first()
            .is_some_and(|run| run.font_id == fallback_base);
        if let Ok(mut cache) = self.cache.write() {
            if cache.fallbacks.len() >= MAX_CACHE_ENTRIES {
                cache.fallbacks.clear();
            }
            cache.fallbacks.insert(key, needs);
        }
        needs
    }
}

fn oblique_bounds(base: Bounds<DevicePixels>) -> Bounds<DevicePixels> {
    let w = base.size.width.0;
    let h = base.size.height.0;
    if w <= 0 || h <= 0 {
        return base;
    }
    let oy = base.origin.y.0;
    // 在屏幕 y 向下坐标系（基线在 y = 0）中，顶部 y <= 0 向右移（+x），底部 y >= 0 向左移（-x）。
    let max_shift = (-OBLIQUE_SHEAR * oy as f32).ceil() as i32;
    let min_shift = (-OBLIQUE_SHEAR * (oy + h) as f32).floor() as i32;
    let new_left = base.origin.x.0 + min_shift;
    let new_right = base.origin.x.0 + w + max_shift + 1;
    Bounds {
        origin: point(DevicePixels(new_left), base.origin.y),
        size: size(DevicePixels((new_right - new_left).max(0)), base.size.height),
    }
}

fn shear_grayscale_bitmap(
    src: &[u8],
    src_size: Size<DevicePixels>,
    base_bounds: Bounds<DevicePixels>,
    dst_bounds: Bounds<DevicePixels>,
    dst_width: i32,
) -> (Size<DevicePixels>, Vec<u8>) {
    let src_w = src_size.width.0.max(0) as usize;
    let height = src_size.height.0.max(0) as usize;
    let dst_w = dst_width.max(0) as usize;
    let mut dst = vec![0u8; dst_w * height];
    if src_w == 0 || dst_w == 0 || height == 0 {
        return (
            size(DevicePixels(dst_w as i32), DevicePixels(height as i32)),
            dst,
        );
    }
    let left_offset = (dst_bounds.origin.x.0 - base_bounds.origin.x.0) as f32;
    let origin_y = base_bounds.origin.y.0 as f32;
    for row in 0..height {
        let y_down = origin_y + row as f32 + 0.5;
        let shift = -OBLIQUE_SHEAR * y_down;
        let src_row = &src[row * src_w..(row + 1) * src_w];
        let dst_row = &mut dst[row * dst_w..(row + 1) * dst_w];
        for (dst_col, out) in dst_row.iter_mut().enumerate() {
            let src_x = left_offset + dst_col as f32 - shift;
            let i0 = src_x.floor() as isize;
            let frac = src_x - i0 as f32;
            let a0 = if i0 >= 0 && (i0 as usize) < src_w {
                src_row[i0 as usize] as f32
            } else {
                0.0
            };
            let i1 = i0 + 1;
            let a1 = if i1 >= 0 && (i1 as usize) < src_w {
                src_row[i1 as usize] as f32
            } else {
                0.0
            };
            *out = (a0 * (1.0 - frac) + a1 * frac).round().clamp(0.0, 255.0) as u8;
        }
    }
    (
        size(DevicePixels(dst_w as i32), DevicePixels(height as i32)),
        dst,
    )
}

impl PlatformTextSystem for MacTextSystem {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.inner.add_fonts(fonts)
    }

    fn set_missing_glyph_sink(&self, sink: Option<Arc<dyn gpui::MissingGlyphSink>>) {
        self.inner.set_missing_glyph_sink(sink)
    }

    fn all_font_names(&self) -> Vec<String> {
        self.inner.all_font_names()
    }

    fn font_id(&self, descriptor: &Font) -> Result<FontId> {
        let id = self.inner.font_id(descriptor)?;
        if !matches!(descriptor.style, FontStyle::Italic | FontStyle::Oblique) {
            return Ok(id);
        }
        let mut normal = descriptor.clone();
        normal.style = FontStyle::Normal;
        let normal_id = self.inner.font_id(&normal).ok();
        let synthetic = normal_id == Some(id);
        let returned = if synthetic { Self::with_oblique(id) } else { id };
        if let Ok(mut cache) = self.cache.write() {
            if cache.fonts.len() >= MAX_CACHE_ENTRIES {
                cache.fonts.clear();
            }
            cache.fonts.insert(
                returned,
                ItalicMeta {
                    normal_base: normal_id.unwrap_or(id),
                    synthetic,
                },
            );
        }
        Ok(returned)
    }

    fn prewarm_fonts(&self, font_ids: &[FontId]) {
        let stripped: Vec<FontId> = font_ids.iter().copied().map(Self::base_id).collect();
        self.inner.prewarm_fonts(&stripped);
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        self.inner.font_metrics(Self::base_id(font_id))
    }

    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        self.inner.typographic_bounds(Self::base_id(font_id), glyph_id)
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        self.inner.advance(Self::base_id(font_id), glyph_id)
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.inner.glyph_for_char(Self::base_id(font_id), ch)
    }

    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        if !Self::is_oblique(params.font_id) || params.is_emoji {
            let base = RenderGlyphParams {
                font_id: Self::base_id(params.font_id),
                ..*params
            };
            return self.inner.glyph_raster_bounds(&base);
        }
        let base_params = RenderGlyphParams {
            font_id: Self::base_id(params.font_id),
            ..*params
        };
        let base = self.inner.glyph_raster_bounds(&base_params)?;
        Ok(oblique_bounds(base))
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        let base_params = RenderGlyphParams {
            font_id: Self::base_id(params.font_id),
            ..*params
        };
        if !Self::is_oblique(params.font_id) || params.is_emoji {
            return self.inner.rasterize_glyph(&base_params, raster_bounds);
        }
        let base_bounds = self.inner.glyph_raster_bounds(&base_params)?;
        let (src_size, src_bytes) = self.inner.rasterize_glyph(&base_params, base_bounds)?;
        let dst_width = raster_bounds.size.width.0 + i32::from(params.subpixel_variant.x > 0);
        Ok(shear_grayscale_bitmap(
            &src_bytes,
            src_size,
            base_bounds,
            raster_bounds,
            dst_width,
        ))
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        let mut italic_spans: Vec<(usize, usize, FontId, ItalicMeta)> = Vec::new();
        let mut stripped_runs: Vec<FontRun> = Vec::with_capacity(runs.len());
        let mut offset = 0usize;
        {
            let cache = self.cache.read().ok();
            for run in runs {
                let start = offset;
                let end = offset + run.len;
                offset = end;
                let base = Self::base_id(run.font_id);
                stripped_runs.push(FontRun {
                    len: run.len,
                    font_id: base,
                });
                if let Some(meta) = cache
                    .as_ref()
                    .and_then(|c| c.fonts.get(&run.font_id).copied())
                    .or_else(|| {
                        Self::is_oblique(run.font_id).then_some(ItalicMeta {
                            normal_base: base,
                            synthetic: true,
                        })
                    })
                {
                    italic_spans.push((start, end, base, meta));
                }
            }
        }
        let mut line = self.inner.layout_line(text, font_size, &stripped_runs);
        if italic_spans.is_empty() {
            return line;
        }
        let mut remapped: Vec<ShapedRun> = Vec::with_capacity(line.runs.len());
        for run in line.runs.drain(..) {
            for glyph in run.glyphs.into_iter() {
                let mut font_id = run.font_id;
                if !glyph.is_emoji
                    && let Some((_, _, input_base, meta)) = italic_spans
                        .iter()
                        .find(|(start, end, _, _)| glyph.index >= *start && glyph.index < *end)
                {
                    let needs = if font_id == *input_base {
                        meta.synthetic
                    } else if let Some(ch) = text.get(glyph.index..).and_then(|s| s.chars().next())
                    {
                        let mut buf = [0u8; 4];
                        let sample = ch.encode_utf8(&mut buf);
                        self.fallback_needs_oblique(font_id, meta.normal_base, sample, font_size)
                    } else {
                        meta.synthetic
                    };
                    if needs {
                        font_id = Self::with_oblique(font_id);
                    }
                }
                if let Some(last) = remapped.last_mut()
                    && last.font_id == font_id
                {
                    last.glyphs.push(glyph);
                } else {
                    let mut glyphs = gpui::ShapedGlyphs::with_capacity(1);
                    glyphs.push(glyph);
                    remapped.push(ShapedRun { font_id, glyphs });
                }
            }
        }
        line.runs = remapped;
        line
    }

    fn recommended_rendering_mode(
        &self,
        font_id: FontId,
        font_size: Pixels,
    ) -> TextRenderingMode {
        self.inner
            .recommended_rendering_mode(Self::base_id(font_id), font_size)
    }

    fn glyph_dilation_for_color(&self, color: Hsla) -> u8 {
        self.inner.glyph_dilation_for_color(color)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oblique_shear_tilts_top_pixels_rightward() {
        // 构造一个 3x10 的竖线位图（基线在底边，origin.y = -10）
        let base_bounds = Bounds {
            origin: point(DevicePixels(0), DevicePixels(-10)),
            size: size(DevicePixels(3), DevicePixels(10)),
        };
        let mut src = vec![0u8; 3 * 10];
        for row in 0..10 {
            src[row * 3 + 1] = 255;
        }
        let dst_bounds = oblique_bounds(base_bounds);
        let (dst_size, dst) = shear_grayscale_bitmap(
            &src,
            base_bounds.size,
            base_bounds,
            dst_bounds,
            dst_bounds.size.width.0,
        );
        let w = dst_size.width.0 as usize;
        let center_of = |row: usize| -> f32 {
            let slice = &dst[row * w..(row + 1) * w];
            let sum: f32 = slice.iter().map(|&v| v as f32).sum();
            let weighted: f32 = slice
                .iter()
                .enumerate()
                .map(|(i, &v)| (dst_bounds.origin.x.0 as f32 + i as f32) * v as f32)
                .sum();
            weighted / sum.max(1.0)
        };
        let top_x = center_of(0);
        let bottom_x = center_of(9);
        assert!(top_x > bottom_x + 1.5, "top_x={top_x}, bottom_x={bottom_x}");
    }

    #[test]
    fn pingfang_and_mixed_cjk_keep_distinct_italic_and_bold_italic_faces() {
        let system = gpui::WindowTextSystem::new(Arc::new(gpui::TextSystem::new(Arc::new(
            MacTextSystem::new(),
        ))));
        for family in ["PingFang SC", "Georgia"] {
            for text in ["italic", "中文"] {
                let face = |font| {
                    let run = gpui::TextRun {
                        len: text.len(),
                        font,
                        color: Hsla::black(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    system
                        .layout_line(text, gpui::px(16.), &[run], None)
                        .runs[0]
                        .font_id
                };
                let regular = gpui::font(family);
                let italic = regular.clone().italic();
                assert_ne!(face(regular.clone()), face(italic.clone()), "{family}/{text}");
                let bold_italic = face(italic.clone().bold());
                assert_ne!(face(regular.bold()), bold_italic, "{family}/{text}");
                assert_ne!(face(italic), bold_italic, "{family}/{text}");
            }
        }
    }
}
