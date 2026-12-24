//! PNG 使用排版时已经选定的字体、字形及其位置。字体文件与排版器共享。
use super::{Fonts, Job, KrillaGlyph};
use resvg::tiny_skia::{ColorU8, Pixmap};
use std::collections::HashMap;
use swash::{FontRef, scale::{Render, ScaleContext, Source, StrikeWith, image::Content}, zeno::Vector};

const MAX_GLYPHS: usize = 2048;
const MAX_GLYPH_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct Key {
    face: usize,
    glyph: u16,
    size: u32,
    quarter: u8,
    color: [u8; 3],
}

struct Tile {
    left: i32,
    top: i32,
    pixels: Pixmap,
}

impl Tile {
    // 字形已按目标像素栅格化。直接裁剪并叠加预乘 RGBA，避免跨带时把边缘像素
    // 再采样到下一行（尤其是字形下边缘刚好落在带边界时）。
    fn paint(&self, canvas: &mut Pixmap, x: i32, baseline: i32) {
        let x = x + self.left;
        let y = baseline - self.top;
        let left = x.max(0);
        let right = (x + self.pixels.width() as i32).min(canvas.width() as i32);
        if left >= right { return; }
        let count = (right - left) as usize * 4;
        let stride = canvas.width() as usize;
        for row in y.max(0)..(y + self.pixels.height() as i32).min(canvas.height() as i32) {
            let src = ((row - y) as usize * self.pixels.width() as usize + (left - x) as usize) * 4;
            let dst = (row as usize * stride + left as usize) * 4;
            let pixels = self.pixels.data()[src..src + count].chunks_exact(4);
            for (s, d) in pixels.zip(canvas.data_mut()[dst..dst + count].chunks_exact_mut(4)) {
                match s[3] {
                    0 => continue,
                    255 => d.copy_from_slice(s),
                    a => {
                        let inverse = u16::from(255 - a);
                        for (out, &ink) in d.iter_mut().zip(s) {
                            *out = ink.saturating_add(((u16::from(*out) * inverse + 127) / 255) as u8);
                        }
                    }
                }
            }
        }
    }
}

pub(in crate::document_export) struct Rasterizer<'a> {
    fonts: Vec<FontRef<'a>>,
    context: ScaleContext,
    tiles: HashMap<Key, Option<Tile>>,
    bytes: usize,
}

impl<'a> Rasterizer<'a> {
    pub fn new(fonts: &'a Fonts) -> Result<Self, String> {
        let fonts = fonts.faces.iter().map(|f| {
            FontRef::from_index(&f.bytes, f.index as usize).ok_or("无法读取图片导出字体")
        }).collect::<Result<_, _>>()?;
        Ok(Self { fonts, context: ScaleContext::new(), tiles: HashMap::new(), bytes: 0 })
    }

    pub fn draw(&mut self, canvas: &mut Pixmap, band_top: i32, face: usize, glyphs: &[KrillaGlyph],
        mut x: f32, mut baseline: f32, size: f32, color: [u8; 3], job: &Job) -> Result<(), String>
    {
        for glyph in glyphs {
            job.check()?;
            // 水平方向保留 1/4 像素精度。字形坐标向上为正，位图向下为正。
            let qx = ((x + glyph.x_offset * size) * 4.0).round() as i32;
            // 先按整张图取整，避免同一个半像素基线在两条带中分别向上、向下舍入。
            let y = (baseline - glyph.y_offset * size).round() as i32 - band_top;
            let id = u16::try_from(glyph.glyph_id.to_u32()).map_err(|_| "字形编号无效")?;
            let key = Key { face, glyph: id, size: size.to_bits(), quarter: qx.rem_euclid(4) as u8, color };
            let mut paint = |tile: &Option<Tile>| {
                if let Some(tile) = tile {
                    tile.paint(canvas, qx.div_euclid(4), y);
                }
            };
            if let Some(tile) = self.tiles.get(&key) {
                paint(tile);
            } else {
                let tile = self.rasterize(key)?;
                paint(&tile);
                // 任务内缓存，满后不再新增；空白字形也计入条数，退出导出即释放。
                let cost = tile.as_ref().map_or(0, |t| t.pixels.data().len()) +
                    std::mem::size_of::<(Key, Option<Tile>)>() + 32;
                if self.tiles.len() < MAX_GLYPHS && self.bytes + cost <= MAX_GLYPH_BYTES {
                    self.tiles.insert(key, tile);
                    self.bytes += cost;
                }
            }
            x += glyph.x_advance * size;
            baseline -= glyph.y_advance * size;
        }
        Ok(())
    }

    fn rasterize(&mut self, key: Key) -> Result<Option<Tile>, String> {
        let font = self.fonts[key.face];
        let mut scaler = self.context.builder(font).size(f32::from_bits(key.size)).build();
        let [r, g, b] = key.color;
        let image = Render::new(&[
            Source::ColorOutline(0), Source::ColorBitmap(StrikeWith::BestFit), Source::Outline,
        ])
            .offset(Vector::new(f32::from(key.quarter) / 4.0, 0.0))
            .default_color([r, g, b, 255])
            .render(&mut scaler, key.glyph);
        let Some(image) = image else {
            // 部分字体为空白字符保留了 advance，但没有可绘制的轮廓。
            let cmap = font.charmap();
            if [' ', '\u{a0}', '\u{3000}'].iter().any(|&ch| cmap.map(ch) == key.glyph) { return Ok(None); }
            return Err(format!("无法绘制字形 {}，已取消导出。", key.glyph));
        };
        let p = image.placement;
        if p.width == 0 || p.height == 0 { return Ok(None); }
        let mut pixels = Pixmap::new(p.width, p.height).ok_or("无法分配字形位图")?;
        match image.content {
            Content::Mask => {
                for (pixel, a) in pixels.pixels_mut().iter_mut().zip(image.data) {
                    *pixel = ColorU8::from_rgba(r, g, b, a).premultiply();
                }
            }
            // swash 合成 COLR 图层时已预乘透明度，嵌入字体的 PNG 仍是直通 RGBA。
            Content::Color if matches!(image.source, Source::ColorOutline(_)) => {
                pixels.data_mut().copy_from_slice(&image.data);
            }
            Content::Color => {
                for (pixel, rgba) in pixels.pixels_mut().iter_mut().zip(image.data.chunks_exact(4)) {
                    *pixel = ColorU8::from_rgba(rgba[0], rgba[1], rgba[2], rgba[3]).premultiply();
                }
            }
            Content::SubpixelMask => return Err("不支持子像素字形位图".into()),
        }
        Ok(Some(Tile { left: p.left, top: p.top, pixels }))
    }
}

#[test]
fn png_glyph_offsets_and_clipped_bands_match_whole_text() {
    use crate::document_export::{Appearance, Format, Theme, WindowRequest, model::Style};
    let request = WindowRequest::default();
    let job = Job::new(&request, Format::Png);
    let mut fonts = Fonts::new(&Appearance {
        print_sheet: None, theme: Theme::light(), font: "Microsoft YaHei".into(), mono: "Consolas".into(),
        size: 16.0, line_height: 1.75, width: 0.6, justify: false, line_numbers: false, outline_title: "",
    });
    let face = fonts.select("Ag ", &Style::default(), &job).unwrap();
    let (mut glyphs, _) = fonts.shape(face, "A g", 40.0, false).unwrap();
    let mut raster = Rasterizer::new(&fonts).unwrap();
    let mut whole = Pixmap::new(128, 64).unwrap();
    raster.draw(&mut whole, 0, face, &glyphs, 16.25, 31.5, 40.0, [255, 0, 0], &job).unwrap();
    assert!(whole.pixels().iter().any(|p| p.red() == p.alpha() && (1..255).contains(&p.alpha())));
    // 改变起点，用 em 单位的字形偏移抵消，分两次绘制同一行。
    for glyph in &mut glyphs {
        glyph.x_offset += 0.25;
        glyph.y_offset += 0.25;
    }
    for (top, expected) in [0, 32].into_iter().zip(whole.data().chunks_exact(128 * 32 * 4)) {
        let mut band = Pixmap::new(128, 32).unwrap();
        raster.draw(&mut band, top, face, &glyphs, 6.25, 41.5, 40.0, [255, 0, 0], &job).unwrap();
        assert!(band.data() == expected, "glyph origin or clipping changed at row {top}");
    }
}
