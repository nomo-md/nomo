//! PNG 沿用原生字形与媒体位置，按带编码，不依赖窗口大小和显示器缩放。
use super::{
    Appearance, ExportReport, Job, MAX_OUTPUT_BYTES,
    layout::{self, Draw, ItemKind, Sheet, rgb_bytes},
    media::PreparedMedia, model::Model, pdf_fonts::Rasterizer,
};
use crate::{file_system, theme::Theme};
use resvg::tiny_skia::{Color, FilterQuality, Paint, Pixmap, PixmapPaint, Rect, Transform};
use std::{fs::File, io::{BufWriter, Write}, path::{Path, PathBuf}, time::SystemTime};
use tempfile::NamedTempFile;

// 排版器用点计量。按 3 px/pt 输出，默认正文 16 逻辑像素对应 36 像素。
const SCALE: f32 = 3.0;
const WIDTH: u32 = 1080;
const MAX_HEIGHT: u32 = 12_000;
const BAND: u32 = 512;
pub(super) const SHEET: Sheet = Sheet {
    width: WIDTH as f32 / SCALE, height: MAX_HEIGHT as f32 / SCALE, margin: 72.0 / SCALE,
};

pub(super) fn write(target: &Path, model: Model, mut media: PreparedMedia, appearance: &Appearance,
    job: &Job, report: &mut ExportReport) -> Result<(), String>
{
    let layout::Pages { fonts, pages, .. } = layout::paginate(&model, &media, appearance, SHEET, job, report)?;
    drop(model);
    job.check()?;
    let mut renderer = Renderer {
        raster: Rasterizer::new(&fonts)?, theme: &appearance.theme,
        media: &mut media, picture: None, job, bytes: 0,
    };
    let count = pages.len();
    let mut pages = pages.into_iter();
    let first = pages.next().ok_or("没有可导出的图片")?;
    let directory = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut extra = Vec::new();
    for (i, draws) in pages.enumerate() {
        job.check()?;
        let mut name = target.file_stem().ok_or("图片文件名无效")?.to_owned();
        name.push(format!("-{:02}.png", i + 2));
        let path = directory.join(name);
        let mut temp = NamedTempFile::new_in(directory).map_err(|e| e.to_string())?;
        renderer.page(temp.as_file_mut(), &draws)?;
        temp.as_file().sync_all().map_err(|e| e.to_string())?;
        extra.push((temp.into_temp_path(), path));
    }
    // 只有用户明确选中的路径可以替换。续图先全部暂存，在主图落盘前无覆盖发布。
    let mut published = Vec::new();
    let result = file_system::write_file_atomically_checked(target, |file| renderer.page(file, &first), || {
        for (temp, path) in extra {
            job.check()?;
            let image = Published::identify(&temp, path)?;
            let path = &image.path;
            temp.persist_noclobber(path).map_err(|e| {
                if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                    format!("分图文件 {} 已存在，请换个文件名再导出。", path.display())
                } else { format!("无法保存分图：{}", e.error) }
            })?;
            published.push(image);
        }
        job.check()
    });
    if let Err(error) = result {
        let mut leftover = None;
        for image in published {
            if image.rollback().is_err() { leftover = Some(image.path); }
        }
        if let Some(path) = leftover {
            return Err(format!("{error} 部分分图已变更或无法清理，请检查 {}。", path.display()));
        }
        return Err(error);
    }
    report.png_count = count;
    Ok(())
}

// 同步软件可能在发布后替换同名文件。保留原句柄，在回滚时核对身份和修改时间。
struct Published {
    path: PathBuf,
    handle: same_file::Handle,
    len: u64,
    modified: SystemTime,
}

impl Published {
    fn identify(temp: &Path, path: PathBuf) -> Result<Self, String> {
        let handle = same_file::Handle::from_path(temp).map_err(|e| e.to_string())?;
        let metadata = handle.as_file().metadata().map_err(|e| e.to_string())?;
        let modified = metadata.modified().map_err(|e| e.to_string())?;
        Ok(Self { path, handle, len: metadata.len(), modified })
    }

    fn rollback(&self) -> std::io::Result<()> {
        let metadata = match self.path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        if !metadata.is_file() || metadata.len() != self.len || metadata.modified()? != self.modified
            || same_file::Handle::from_path(&self.path)? != self.handle
        {
            return Err(std::io::Error::other("分图已变更"));
        }
        std::fs::remove_file(&self.path)
    }
}

struct Renderer<'a> {
    raster: Rasterizer<'a>,
    theme: &'a Theme,
    media: &'a mut PreparedMedia,
    // 只复用最近一张解码的插图，媒体准备阶段已经限制边长。
    picture: Option<(usize, Pixmap)>,
    job: &'a Job<'a>,
    bytes: u64,
}

fn png_error(error: impl std::fmt::Display) -> String {
    format!("PNG 编码失败：{error}")
}

#[test]
fn rollback_preserves_replaced_or_edited_images() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note-02.png");
    std::fs::write(&path, b"old").unwrap();
    let published = Published::identify(&path, path.clone()).unwrap();
    std::fs::rename(&path, dir.path().join("original.png")).unwrap();
    std::fs::write(&path, b"new").unwrap();
    assert!(published.rollback().is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
    let edited = Published::identify(&path, path.clone()).unwrap();
    std::fs::write(&path, b"changed").unwrap();
    assert!(edited.rollback().is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"changed");
}

fn color([r, g, b]: [u8; 3]) -> Color { Color::from_rgba8(r, g, b, 255) }

fn rect(canvas: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, rgb: [u8; 3]) {
    if let Some(bounds) = Rect::from_xywh(x, y, w, h) {
        let mut paint = Paint::default();
        paint.set_color(color(rgb));
        canvas.fill_rect(bounds, &paint, Transform::identity(), None);
    }
}

impl Renderer<'_> {
    fn page(&mut self, file: &mut File, draws: &[Draw]) -> Result<(), String> {
        self.job.check()?;
        let bottom = draws.iter().fold(SHEET.margin, |bottom, draw| bottom.max(match draw {
            Draw::Rect { y, h, .. } => y + h,
            Draw::Item { y, item, .. } => y + item.height,
        }));
        // 最后一行以下只保留页边距，表格底边可能额外占半个点。
        let height = (((bottom + SHEET.margin) * SCALE).ceil() as u32).min(MAX_HEIGHT);
        let mut output = BufWriter::new(&mut *file);
        let mut encoder = ::png::Encoder::new(&mut output, WIDTH, height);
        encoder.set_color(::png::ColorType::Rgba);
        encoder.set_depth(::png::BitDepth::Eight);
        encoder.set_compression(::png::Compression::Fast);
        let mut writer = encoder.write_header().map_err(png_error)?;
        let mut stream = writer.stream_writer_with_size(64 * 1024).map_err(png_error)?;
        // 一条带至多约 2.1 MiB。按绘制次序裁剪，跨带字形、图片、表格不会断开。
        for top in (0..height).step_by(BAND as usize) {
            self.job.check()?;
            let rows = (height - top).min(BAND);
            let mut canvas = Pixmap::new(WIDTH, rows).ok_or("无法分配图片导出画布")?;
            canvas.fill(color(rgb_bytes(self.theme.document_bg)));
            for draw in draws {
                self.draw(&mut canvas, top as f32, draw)?;
            }
            stream.write_all(canvas.data()).map_err(png_error)?;
        }
        stream.finish().map_err(png_error)?;
        writer.finish().map_err(png_error)?;
        output.flush().map_err(png_error)?;
        drop(output);
        self.bytes += file.metadata().map_err(png_error)?.len();
        if self.bytes > MAX_OUTPUT_BYTES { return Err("PNG 输出合计超过 128 MiB，已有文件未改动。".into()); }
        self.job.check()
    }

    fn draw(&mut self, canvas: &mut Pixmap, top: f32, draw: &Draw) -> Result<(), String> {
        let height = canvas.height() as f32;
        match draw {
            Draw::Rect { x, y, w, h, color } => {
                let y = y * SCALE - top;
                if y < height && y + h * SCALE > 0.0 {
                    rect(canvas, x * SCALE, y, w * SCALE, h * SCALE, *color);
                }
            }
            Draw::Item { item, x, y } => {
                let page_y = y * SCALE;
                let (x, y) = (x * SCALE, page_y - top);
                let (w, h) = (item.width * SCALE, item.height * SCALE);
                match &item.kind {
                    ItemKind::Image(id) => {
                        if y >= height || y + h <= 0.0 { return Ok(()); }
                        if self.picture.as_ref().map(|p| p.0) != Some(*id) {
                            self.picture = None;
                            let mut png = Vec::with_capacity(self.media.png_len(*id));
                            self.media.copy_png(*id, &mut png, self.job)?;
                            let pixels = Pixmap::decode_png(&png).map_err(|e| format!("无法绘制插图：{e}"))?;
                            self.picture = Some((*id, pixels));
                        }
                        let pixels = &self.picture.as_ref().unwrap().1;
                        let transform = Transform::from_scale(w / pixels.width() as f32, h / pixels.height() as f32)
                            .post_translate(x, y);
                        let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
                        canvas.draw_pixmap(0, 0, pixels.as_ref(), &paint, transform, None);
                    }
                    ItemKind::Text { glyphs, font, size, style, .. } => {
                        let size = size * SCALE;
                        if y - size >= height || y + h + size <= 0.0 { return Ok(()); }
                        let color = style.foreground_rgb(self.theme).or(style.color).unwrap_or_else(|| {
                            rgb_bytes(if style.link.is_some() { self.theme.link }
                                else if style.mono { self.theme.inline_code_fg } else { self.theme.fg })
                        });
                        let background = style.background_rgb(self.theme).or_else(|| {
                            if style.highlight { Some(super::model::composite(self.theme.mark_bg, rgb_bytes(self.theme.document_bg))) }
                            else if style.mono && !style.code_block { Some(rgb_bytes(self.theme.inline_code_bg)) }
                            else { None }
                        });
                        if let Some(bg) = background { rect(canvas, x, y, w, h, bg); }
                        let baseline = page_y + h * 0.78 - f32::from(style.shift) * size * 0.28;
                        self.raster.draw(canvas, top as i32, *font, glyphs, x, baseline, size, color, self.job)?;
                        let baseline = baseline - top;
                        if style.underline || style.link.is_some() {
                            rect(canvas, x, baseline + size * 0.12, w, 0.55 * SCALE, color);
                        }
                        if style.strike { rect(canvas, x, baseline - size * 0.28, w, 0.55 * SCALE, color); }
                    }
                }
            }
        }
        Ok(())
    }
}
