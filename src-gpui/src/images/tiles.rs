//! 长图只占一个排版位置。首帧是整图预览，原尺寸像素只在后台转换成
//! 视口和相邻区的 BGRA 块，切换块不改变资源版本。
use super::{Entry, ImageStore, MAX_CACHE_BYTES, MAX_DECODE_WIDTH, Reservation};
use gpui::{App, Bounds, Corners, ElementId, Pixels, RenderImage, Window, point, px};
use image::{DynamicImage, GenericImageView, RgbaImage};
use std::{cell::Cell, path::Path, rc::Rc, sync::{Arc, atomic::AtomicUsize}};

const STRIP: u32 = 1024;
const BATCH_BYTES: usize = 24 * 1024 * 1024;

pub(super) fn needed(w: u32, h: u32) -> bool {
    w.max(h) > MAX_DECODE_WIDTH && w.max(h) >= 3 * w.min(h)
}

pub(super) struct Source {
    encoded: Vec<u8>,
    pixels: DynamicImage,
}

impl Source {
    pub(super) fn new(encoded: Vec<u8>, pixels: DynamicImage) -> Self {
        Self { encoded, pixels }
    }
    pub(super) fn bytes(&self) -> usize {
        self.encoded.capacity() + self.pixels.as_bytes().len()
    }
}

// 正在生成图块时关闭文档，原像素和在途块的额度跟随最后一个持有者释放。
struct Held<T> {
    data: T,
    _reservation: Arc<Reservation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rect {
    x: u32,
    y: u32,
    right: u32,
    bottom: u32,
}

impl Rect {
    fn padded(self, (w, h): (u32, u32)) -> Self {
        Self {
            x: self.x.saturating_sub(1),
            y: self.y.saturating_sub(1),
            right: (self.right + 1).min(w),
            bottom: (self.bottom + 1).min(h),
        }
    }

    fn bytes(self) -> usize {
        (self.right - self.x) as usize * (self.bottom - self.y) as usize * 4
    }

    fn render(self, pixels: &DynamicImage) -> Arc<RenderImage> {
        // 直接从只读原图取样，不为每块复制整图或分配第二份裁剪缓冲。
        let rgba = RgbaImage::from_fn(self.right - self.x, self.bottom - self.y,
            |x, y| pixels.get_pixel(self.x + x, self.y + y));
        super::render_image(rgba)
    }

    // 相邻块的边界必须用同一个原图坐标换算。各块独立累加高度会产生舍入误差。
    fn map(self, bounds: Bounds<Pixels>, (w, h): (u32, u32)) -> Bounds<Pixels> {
        let at = |x, y| point(
            bounds.left() + bounds.size.width * (x as f32 / w as f32),
            bounds.top() + bounds.size.height * (y as f32 / h as f32),
        );
        Bounds::from_corners(at(self.x, self.y), at(self.right, self.bottom))
    }

    fn corners(self, mut corners: Corners<Pixels>, (w, h): (u32, u32)) -> Corners<Pixels> {
        if self.x != 0 || self.y != 0 { corners.top_left = px(0.0); }
        if self.right != w || self.y != 0 { corners.top_right = px(0.0); }
        if self.x != 0 || self.bottom != h { corners.bottom_left = px(0.0); }
        if self.right != w || self.bottom != h { corners.bottom_right = px(0.0); }
        corners
    }
}

struct Tile {
    core: Rect,
    image: Option<Held<Arc<RenderImage>>>,
    // 由各窗口当帧的 GPUI 元素状态持有引用，滚走和关窗自动撤销需求。
    visible: Rc<()>,
    adjacent: Rc<()>,
}

impl Tile {
    fn visible(&self) -> bool { Rc::strong_count(&self.visible) > 1 }
    fn wanted(&self) -> bool { self.visible() || Rc::strong_count(&self.adjacent) > 1 }

    // 一屏中同图可重复出现。后绘制的预读区不能覆盖先绘制的可见区状态。
    fn interest(&self, index: usize, visible: bool) -> (ElementId, Rc<()>) {
        if visible {
            (ElementId::named_usize("visible", index), self.visible.clone())
        } else {
            (ElementId::named_usize("adjacent", index), self.adjacent.clone())
        }
    }
}

pub(super) struct Tiled {
    size: (u32, u32),
    encoded: Arc<Held<Vec<u8>>>,
    raw_len: usize,
    pixels: Option<Arc<Held<DynamicImage>>>,
    tiles: Vec<Tile>,
    pub(super) queued: Cell<bool>,
    working: bool,
    failed: bool,
}

impl Tiled {
    pub(super) fn new(source: Source, total: &Arc<AtomicUsize>, free: usize) -> Self {
        let (w, h) = source.pixels.dimensions();
        let raw_len = source.pixels.as_bytes().len();
        let pixels = (source.bytes() <= free).then(|| Arc::new(Held {
            data: source.pixels, _reservation: Reservation::new(total.clone(), raw_len),
        }));
        let encoded = Arc::new(Held {
            _reservation: Reservation::new(total.clone(), source.encoded.capacity()),
            data: source.encoded,
        });
        let (dx, dy) = if w > h { (STRIP, STRIP * 2) } else { (STRIP * 2, STRIP) };
        let mut tiles = Vec::new();
        for y in (0..h).step_by(dy as usize) {
            for x in (0..w).step_by(dx as usize) {
                tiles.push(Tile {
                    core: Rect { x, y, right: (x + dx).min(w), bottom: (y + dy).min(h) },
                    image: None, visible: Rc::new(()), adjacent: Rc::new(()),
                });
            }
        }
        Self { size: (w, h), encoded, raw_len, pixels, tiles, queued: Cell::new(false), working: false, failed: false }
    }

    #[cfg(any(test, feature = "automation"))]
    pub(super) fn count(&self) -> usize {
        self.tiles.iter().filter(|tile| tile.image.is_some()).count()
    }

    pub(super) fn needs_work(&self) -> bool {
        !self.working && !self.queued.get() && !self.failed
            && self.tiles.iter().any(|tile| tile.image.is_none() && tile.wanted())
    }

    // 显式复制时使用原生颜色格式，不把完整 RGB 长图展开成另一份 RGBA。
    pub(super) fn copy_png(&self) -> impl FnOnce() -> Result<Vec<u8>, String> + Send + use<> {
        let pixels = self.pixels.clone();
        let encoded = self.encoded.clone();
        move || {
            use image::ImageEncoder;
            let restored;
            let source = if let Some(pixels) = &pixels {
                &pixels.data
            } else {
                restored = super::decode_raster(&encoded.data).map_err(|_| "无法解码图片")?;
                &restored
            };
            let mut png = Vec::new();
            image::codecs::png::PngEncoder::new(&mut png)
                .write_image(source.as_bytes(), source.width(), source.height(), source.color().into())
                .map_err(|_| "无法编码图片")?;
            Ok(png)
        }
    }

    pub(super) fn paint(&self, poster: &Arc<RenderImage>, bounds: Bounds<Pixels>, corners: Corners<Pixels>, window: &mut Window) -> bool {
        let clip = window.content_mask().bounds;
        if !window.is_visible() { return false; }
        let preview = poster.size(0);
        let scale = window.scale_factor();
        if f32::from(bounds.size.width) * scale <= preview.width.0 as f32 + 1.0
            && f32::from(bounds.size.height) * scale <= preview.height.0 as f32 + 1.0
        { return false; }

        let (w, h) = self.size;
        let mut warm = clip;
        if h >= w {
            let margin = bounds.size.height * (STRIP as f32 / h as f32);
            warm.origin.y -= margin;
            warm.size.height += margin * 2.0;
        } else {
            let margin = bounds.size.width * (STRIP as f32 / w as f32);
            warm.origin.x -= margin;
            warm.size.width += margin * 2.0;
        }
        window.with_global_id(ElementId::named_usize("image-tiles", poster.id.0), |_, window| {
            for (index, tile) in self.tiles.iter().enumerate() {
                let core = tile.core.map(bounds, self.size);
                if core.intersect(&warm).is_empty() { continue; }
                let visible = !core.intersect(&clip).is_empty();
                let (id, interest) = tile.interest(index, visible);
                window.with_global_id(id, |id, window| {
                    window.with_element_state(id, |_: Option<Rc<()>>, _| ((), interest));
                });
                if !visible { continue; }
                // 透明图也只画一次。共用相邻像素用于插值，显示范围不重叠。
                let radii = tile.core.corners(corners, self.size);
                if let Some(image) = &tile.image {
                    let padded = tile.core.padded(self.size).map(bounds, self.size);
                    if window.paint_image(core, padded, radii, image.data.clone(), 0, false).is_ok() {
                        continue;
                    }
                }
                let _ = window.paint_image(core, bounds, radii, poster.clone(), 0, false);
            }
        });
        true
    }

    fn prune(&mut self, retired: &mut Vec<Arc<RenderImage>>, pressure: bool) {
        for tile in &mut self.tiles {
            let keep = if pressure { tile.visible() } else { tile.wanted() };
            if !keep && let Some(image) = tile.image.take() {
                retired.push(image.data);
            }
        }
        if pressure && !self.tiles.iter().any(Tile::visible) { self.pixels = None; }
    }

    pub(super) fn retire(&mut self, retired: &mut Vec<Arc<RenderImage>>) {
        for tile in &mut self.tiles {
            if let Some(image) = tile.image.take() { retired.push(image.data); }
        }
    }
}

fn lookup<'a>(store: &'a mut ImageStore, path: &Path) -> Option<&'a mut Tiled> {
    match store.entries.get_mut(path)? {
        Entry::Ready { tiled: Some(tiled), .. } => Some(tiled),
        _ => None,
    }
}

/// 额度吃紧时先释放离屏高清块和整图像素，保留压缩源和预览，不触发下载或重排。
pub(super) fn reclaim(bytes: usize, cx: &mut App) {
    let store = cx.global_mut::<ImageStore>();
    if store.cache_bytes() + bytes <= MAX_CACHE_BYTES { return; }
    let mut retired = Vec::new();
    for entry in store.entries.values_mut() {
        if let Entry::Ready { tiled: Some(tiled), .. } = entry {
            tiled.prune(&mut retired, true);
        }
    }
    for image in retired { cx.drop_image(image, None); }
}

enum Input {
    Cached(Arc<Held<DynamicImage>>),
    Restore(Arc<Held<Vec<u8>>>, Arc<Reservation>),
}

struct Job {
    input: Input,
    parts: Vec<(usize, Rect, Arc<Reservation>)>,
}

struct Ready {
    pixels: Arc<Held<DynamicImage>>,
    parts: Vec<(usize, Held<Arc<RenderImage>>)>,
}

impl Job {
    fn prepare(tiled: &mut Tiled, total: Arc<AtomicUsize>, free: usize) -> Option<Self> {
        let restore_bytes = if tiled.pixels.is_none() { tiled.raw_len } else { 0 };
        let mut left = free.checked_sub(restore_bytes)?.min(BATCH_BYTES);
        let mut parts = Vec::new();
        // 先处理可见区，滚动期间合并同一图片的新需求，不为每条创建一个解码任务。
        for visible in [true, false] {
            for (index, tile) in tiled.tiles.iter().enumerate() {
                if tile.image.is_some() || !tile.wanted() || tile.visible() != visible { continue; }
                let rect = tile.core.padded(tiled.size);
                if rect.bytes() > left { continue; }
                left -= rect.bytes();
                parts.push((index, rect, Reservation::new(total.clone(), rect.bytes())));
            }
        }
        if parts.is_empty() { return None; }
        let input = match &tiled.pixels {
            Some(pixels) => Input::Cached(pixels.clone()),
            None => Input::Restore(tiled.encoded.clone(), Reservation::new(total, restore_bytes)),
        };
        tiled.working = true;
        Some(Self { input, parts })
    }

    fn run(self) -> Result<Ready, super::Failure> {
        let pixels = match self.input {
            Input::Cached(pixels) => pixels,
            Input::Restore(encoded, reservation) => {
                Arc::new(Held { data: super::decode_raster(&encoded.data)?, _reservation: reservation })
            }
        };
        let parts = self.parts.into_iter().map(|(index, rect, reservation)| {
            (index, Held { data: rect.render(&pixels.data), _reservation: reservation })
        }).collect();
        Ok(Ready { pixels, parts })
    }
}

fn finish(store: &mut ImageStore, path: &Path, version: u64, result: Result<Ready, super::Failure>) -> bool {
    if store.version(path) != (1, version) { return false; }
    let Some(tiled) = lookup(store, path) else { return false; };
    tiled.working = false;
    let Ok(ready) = result else {
        tiled.failed = true;
        return false;
    };
    if !tiled.tiles.iter().any(Tile::visible) { return false; }
    tiled.pixels = Some(ready.pixels);
    for (index, image) in ready.parts {
        if tiled.tiles[index].wanted() { tiled.tiles[index].image = Some(image); }
    }
    true
}

pub(super) fn start_pending(cx: &mut App) -> bool {
    loop {
        let store = cx.global_mut::<ImageStore>();
        let Some(path) = store.tile_queue.get_mut().pop_front() else { return false; };
        let (_, version) = store.version(&path);
        let Some(tiled) = lookup(store, &path) else { continue; };
        tiled.queued.set(false);
        if !tiled.needs_work() || !tiled.tiles.iter().any(Tile::visible) { continue; }
        let mut retired = Vec::new();
        tiled.prune(&mut retired, false);
        let visible_bytes = tiled.tiles.iter().filter(|tile| tile.visible() && tile.image.is_none())
            .map(|tile| tile.core.padded(tiled.size).bytes()).sum::<usize>();
        let needed = if tiled.pixels.is_none() { tiled.raw_len } else { 0 };
        for image in retired { cx.drop_image(image, None); }
        // 仅为缺少的可见块让出空间；预读不能挤走另一个视口正在预读的块。
        if visible_bytes != 0 { super::make_room(needed + visible_bytes.min(BATCH_BYTES), cx); }
        let store = cx.global_mut::<ImageStore>();
        let free = MAX_CACHE_BYTES.saturating_sub(store.cache_bytes());
        let total = store.tile_bytes.clone();
        let Some(tiled) = lookup(store, &path) else { continue; };
        let Some(job) = Job::prepare(tiled, total, free) else { continue; };
        store.running += 1;
        let task = cx.background_executor().spawn(async move { job.run() });
        cx.spawn(async move |cx| {
            let result = task.await;
            cx.update(|cx| {
                let store = cx.global_mut::<ImageStore>();
                store.running -= 1;
                let refresh = finish(store, &path, version, result);
                store.animation_scheduler.budget_available();
                super::start_pending(cx);
                if refresh { cx.refresh_windows(); }
            });
        }).detach();
        return true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::images::{self, Failure};
    use std::{sync::atomic::Ordering, time::Instant};

    fn make_store(width: u32, height: u32) -> ImageStore {
        let mut png = Vec::new();
        let pixels = RgbaImage::from_fn(width, height, |x, y| image::Rgba([x as u8, y as u8, 73, 123]));
        image::ImageEncoder::write_image(image::codecs::png::PngEncoder::new(&mut png), &pixels,
            width, height, image::ExtendedColorType::Rgba8).unwrap();
        let mut store = ImageStore::default();
        store.entries.insert("test".into(), Entry::Loading(1));
        let decoded = images::decode_bytes(png).unwrap();
        store.complete_loaded("test".into(), 1, 0, Ok(decoded), Instant::now());
        store
    }

    #[test]
    fn repeated_image_prefetch_keeps_the_other_visible_occurrence() {
        let mut store = make_store(64, 5050);
        let tiled = lookup(&mut store, Path::new("test")).unwrap();
        let tile = &tiled.tiles[1];
        // 与 GPUI 的当帧状态相同，同一个元素 ID 只保留最后写入的需求。
        let mut frame = std::collections::HashMap::new();
        for visible in [true, false, false] {
            let (id, demand) = tile.interest(1, visible);
            frame.insert(id, demand);
        }
        assert!(tile.visible());
        assert_eq!(frame.len(), 2);
        frame.remove(&tile.interest(1, true).0);
        assert!(!tile.visible() && tile.wanted());
        drop(frame);
        assert!(!tile.wanted());
    }

    #[test]
    fn only_visible_and_adjacent_strips_use_full_resolution_without_relayout() {
        let path = Path::new("test");
        for (w, h) in [(64, 5050), (5050, 64)] {
            let mut store = make_store(w, h);
            let (_, version) = store.version(path);
            let total = store.tile_bytes.clone();
            let tiled = lookup(&mut store, path).unwrap();
            assert_eq!(tiled.tiles.len(), 5);
            let visible = tiled.tiles[2].visible.clone();
            let adjacent = tiled.tiles[1].adjacent.clone();
            let core = tiled.tiles[2].core;
            let rect = core.padded((w, h));
            let job = Job::prepare(tiled, total.clone(), rect.bytes()).unwrap();
            assert_eq!(job.parts.len(), 1);
            assert_eq!(job.parts[0].0, 2);
            assert!(finish(&mut store, path, version, job.run()));
            let tiled = lookup(&mut store, path).unwrap();
            let pixels = tiled.tiles[2].image.as_ref().unwrap().data.as_bytes(0).unwrap();
            assert_eq!(pixels.len(), rect.bytes());
            assert_eq!(&pixels[..4], &[73, rect.y as u8, rect.x as u8, 123]);
            let job = Job::prepare(tiled, total, BATCH_BYTES).unwrap();
            assert!(finish(&mut store, path, version, job.run()));
            assert_eq!(store.version(path), (1, version));
            let tiled = lookup(&mut store, path).unwrap();
            assert_eq!(tiled.count(), 2);
            let mut retired = Vec::new();
            tiled.prune(&mut retired, true);
            assert_eq!(retired.len(), 1);
            assert!(tiled.tiles[2].image.is_some());
            drop((visible, adjacent));
            tiled.prune(&mut retired, true);
            assert_eq!(retired.len(), 2);
            assert!(tiled.pixels.is_none());
            assert_eq!(store.size(path), Some((w, h)));
            let png = store.copy_png(path).unwrap()().unwrap();
            let copy = image::load_from_memory(&png).unwrap();
            assert_eq!(copy.dimensions(), (w, h));
            assert_eq!(copy.get_pixel(w - 1, h - 1).0, [(w - 1) as u8, (h - 1) as u8, 73, 123]);
            assert_eq!(store.retain(|_| false).len(), 1);
            assert_eq!(store.cache_bytes(), 0);
        }
    }

    #[test]
    fn stale_tile_batch_holds_credit_until_dropped_and_cannot_replace_reloaded_image() {
        let mut store = make_store(64, 6000);
        let path = Path::new("test");
        let (_, version) = store.version(path);
        let total = store.tile_bytes.clone();
        let tiled = lookup(&mut store, path).unwrap();
        tiled.prune(&mut Vec::new(), true);
        let _visible = tiled.tiles[3].visible.clone();
        assert!(Job::prepare(tiled, total.clone(), tiled.raw_len).is_none());
        let job = Job::prepare(tiled, total.clone(), MAX_CACHE_BYTES).unwrap();
        store.tile_queue.get_mut().push_back(path.to_owned());
        assert_eq!(store.retain(|_| false).len(), 1);
        assert!(store.tile_queue.get_mut().is_empty());
        assert!(total.load(Ordering::Relaxed) > 0);
        store.insert(path.to_owned(), Err((Failure::Read, None)));
        let reloaded = store.version(path);
        let result = job.run().unwrap();
        assert_eq!(result.pixels.data.dimensions(), (64, 6000));
        assert!(!finish(&mut store, path, version, Ok(result)));
        assert_eq!(store.version(path), reloaded);
        assert_eq!(store.cache_bytes(), 0);
    }

    #[test]
    fn native_rgb_can_exceed_old_pixel_cap_but_not_the_byte_or_dimension_limits() {
        use crate::image_import::{self, ImageInput, ImageSettings};
        let (w, h) = (1146, 16380);
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(&vec![45; (w * h * 3) as usize], w, h, image::ExtendedColorType::Rgb8).unwrap();
        let decoded = images::decode_bytes(jpeg.clone()).unwrap();
        let source = decoded.tiled.unwrap();
        assert_eq!((decoded.bitmap.1, decoded.bitmap.2), (w, h));
        assert_eq!(source.pixels.as_bytes().len(), 56_314_440);
        let total = Arc::new(AtomicUsize::new(0));
        let tiled = Tiled::new(source, &total, MAX_CACHE_BYTES);
        assert_eq!(tiled.tiles.len(), 16);
        assert_eq!(tiled.tiles[0].core.right, w);
        assert_eq!(tiled.tiles[15].core.bottom, h);
        assert_eq!(tiled.count(), 0);
        drop(tiled);
        let encoded = crate::embedded_images::encode(&jpeg).unwrap();
        assert_eq!(crate::embedded_images::original(&encoded).unwrap(), jpeg);
        let dir = tempfile::tempdir().unwrap();
        let input = ImageInput::Bytes { name: "long.jpg".into(), bytes: jpeg.clone().into() };
        let imported = image_import::import_inputs(vec![input], &dir.path().join("a.md"),
            &ImageSettings::read(&image_import::defaults()), &Default::default()).unwrap();
        assert_eq!(imported.images.len(), 1);
        // 只调整 JPEG 的 SOF 尺寸；超限必须在像素解码前被拒绝。
        let sof = jpeg.windows(2).position(|p| p == [0xff, 0xc0]).unwrap();
        for (w, h) in [(2048u16, 16380u16), (100, 32769)] {
            jpeg[sof + 5..sof + 7].copy_from_slice(&h.to_be_bytes());
            jpeg[sof + 7..sof + 9].copy_from_slice(&w.to_be_bytes());
            assert!(matches!(images::decode_bytes(jpeg.clone()), Err(Failure::Budget)));
            assert!(crate::embedded_images::encode(&jpeg).is_err());
        }
    }
}
