//! 图片的异步解码与有界缓存（GPUI 全局状态）。
//!
//! 解码前检查输入预算；普通图限制上传大小，长图在预览之上按可见区域请求高清块。
//! 缓存按估算字节淘汰最久未用的条目。解码完成后递增 `generation` 并刷新窗口，
//! 语义视图把 generation 纳入含图片块的布局缓存键，从而在尺寸就绪后重排。

use gpui::{App, Global, RenderImage, Task};
use image::{Frame, ImageDecoder};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

mod animation;
mod gif;
mod tiles;

/// 普通位图和整图预览的最长边上限，2× 屏下约 1200 逻辑像素。
const MAX_DECODE_WIDTH: u32 = 2400;
/// 共享 CPU 缓存上限，涵盖预览、长图原始像素和图块、压缩源、动画工作集。
const MAX_CACHE_BYTES: usize = 256 * 1024 * 1024;
pub(crate) const MAX_INPUT_BYTES: u64 = 32 * 1024 * 1024;
// GIF 合成画布和 SVG 栅格化仍按像素数保护。静态位图按实际颜色格式的字节数检查。
const MAX_INPUT_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_BITMAP_PIXELS: u64 = 4 * 1024 * 1024;
pub(crate) const MAX_SVG_BYTES: usize = 2 * 1024 * 1024;
const MAX_DECODERS: usize = 2;
// 两个后台解码槽各自限制缩放时同时存活的主要缓冲，不占用对方的额度。
const RESIZE_WORK_PER_JOB: u64 = 192 * 1024 * 1024 / MAX_DECODERS as u64;
const MAX_QUEUED: usize = 64;
const MAX_ENTRIES: usize = 512;
const MAX_METADATA_BYTES: usize = 512 * 1024;
// 路径元数据淘汰后仍记住近期失败，避免同一屏大量坏图片随每次完成重新排队。
const MAX_FAILURES: usize = 2048;
const HTTP_RETRY_DELAYS: [Duration; 3] = [Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(15)];
const HTTP_FAILURE_TTL: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug)]
enum Failure { Budget, Read, Missing, NotDownloaded, Decode }
impl Failure {
    fn message_key(self) -> &'static str {
        match self { Self::Budget => "editor.imageBudget", Self::Read => "editor.imageReadFailed", Self::Missing => "editor.imageMissing", Self::NotDownloaded => "editor.imageNotDownloaded", Self::Decode => "editor.imageDecodeFailed" }
    }
}

#[derive(Debug)]
struct LoadFailure {
    reason: Failure,
    retryable: bool,
    retry_after: Duration,
}

impl From<Failure> for LoadFailure {
    fn from(reason: Failure) -> Self {
        Self { reason, retryable: !matches!(reason, Failure::Budget), retry_after: Duration::ZERO }
    }
}

impl LoadFailure {
    fn permanent_read() -> Self { Self { retryable: false, ..Failure::Read.into() } }
}

#[derive(Clone, Copy)]
struct CachedFailure {
    reason: Failure,
    version: u64,
    expires: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp(u64, Option<SystemTime>);
impl From<std::fs::Metadata> for FileStamp {
    fn from(meta: std::fs::Metadata) -> Self { Self(meta.len(), meta.modified().ok()) }
}

fn file_failure(error: std::io::Error) -> Failure {
    match error.kind() {
        std::io::ErrorKind::NotFound => Failure::Missing,
        std::io::ErrorKind::NotConnected => Failure::NotDownloaded,
        _ => Failure::Read,
    }
}
type Decoded = (Arc<RenderImage>, u32, u32, usize);

/// 图块和动图在后台使用同一套计费。关闭资源后，最后一个在途任务退出时才归还额度。
struct Reservation {
    total: Arc<AtomicUsize>,
    bytes: usize,
}

impl Reservation {
    fn new(total: Arc<AtomicUsize>, bytes: usize) -> Arc<Self> {
        total.fetch_add(bytes, Ordering::Relaxed);
        Arc::new(Self { total, bytes })
    }
}

impl Drop for Reservation {
    fn drop(&mut self) { self.total.fetch_sub(self.bytes, Ordering::Relaxed); }
}

struct Loaded {
    bitmap: Decoded,
    stamp: Option<FileStamp>,
    gif: Option<gif::Source>,
    tiled: Option<tiles::Source>,
}
impl Loaded {
    fn cacheable_gif(&self) -> Option<&gif::Source> {
        self.gif.as_ref().filter(|source| {
            self.bitmap.3 + source.encoded_bytes() + source.playback_bytes() <= MAX_CACHE_BYTES
        })
    }
}
impl From<Decoded> for Loaded {
    fn from(bitmap: Decoded) -> Self { Self { bitmap, stamp: None, gif: None, tiled: None } }
}

enum Entry {
    Queued,
    Loading(u64),
    Retrying { at: Instant, attempt: usize },
    /// `used` 用 Cell 记录访问时钟，使绘制阶段只需共享借用即可更新 LRU 顺序。
    Ready { image: Arc<RenderImage>, width: u32, height: u32, bytes: usize, used: Cell<u64>, version: u64, stamp: Option<FileStamp>, notice: Option<Failure>, gif: Option<animation::CachedGif>, tiled: Option<Box<tiles::Tiled>> },
    Failed { failure: CachedFailure, used: Cell<u64> },
}

#[derive(Default)]
pub struct ImageStore {
    entries: HashMap<PathBuf, Entry>,
    bytes: usize,
    clock: Cell<u64>,
    metadata_bytes: usize,
    queued: VecDeque<PathBuf>,
    running: usize,
    next_request: u64,
    tile_queue: RefCell<VecDeque<PathBuf>>,
    tile_bytes: Arc<AtomicUsize>,
    animations: HashMap<PathBuf, animation::Playback>,
    animation_bytes: Arc<AtomicUsize>,
    animation_queue: RefCell<VecDeque<(PathBuf, u64)>>,
    waiting_animations: VecDeque<(PathBuf, u64)>,
    animation_scheduler: Rc<animation::Scheduler>,
    #[cfg(feature = "automation")]
    animation_frames: Cell<u64>,
    retired_images: Vec<Arc<RenderImage>>,
    failures: HashMap<u64, CachedFailure>,
    failure_order: VecDeque<(u64, u64)>,
    retry_wakeup: Option<(Instant, Task<()>)>,
    pub generation: u64,
    file_checks: std::collections::BTreeSet<PathBuf>,
    checking_files: bool,
    file_check_bytes: usize,
}

impl Global for ImageStore {}

impl ImageStore {
    #[cfg(feature = "automation")]
    pub(crate) fn automation_state(&self) -> serde_json::Value {
        serde_json::json!({"entries":self.entries.len(),"decodedBytes":self.bytes,"metadataBytes":self.metadata_bytes,
            "tiledBytes":self.tile_bytes.load(Ordering::Relaxed),"tileCount":self.entries.values().map(|e| match e {
                Entry::Ready { tiled: Some(tiled), .. } => tiled.count(), _ => 0
            }).sum::<usize>(),
            "animationReservedBytes":self.animation_bytes.load(Ordering::Relaxed),"animations":self.animations.len(),
            "animationFrames":self.animation_frames.get(),
            "visibleAnimations":self.animations.keys().filter(|path| self.gif(path).is_some_and(animation::CachedGif::is_visible)).count(),
            "gifPosters":self.entries.values().filter(|entry| matches!(entry, Entry::Ready { gif: Some(_), .. })).count(),
            "pending":self.running+self.queued.len()+self.tile_queue.borrow().len()+self.entries.values().filter(|e|matches!(e,Entry::Retrying{..})).count(),
            "failed":self.entries.values().filter(|e|matches!(e,Entry::Failed{..})).count(),
            "scope":"process CPU cache; decodedBytes covers previews and ordinary bitmaps; tiledBytes and animationReservedBytes include their sources and in-flight reservations; excludes GPU"})
    }
    fn cache_bytes(&self) -> usize {
        self.bytes + self.animation_bytes.load(Ordering::Relaxed) + self.tile_bytes.load(Ordering::Relaxed)
    }
    fn queue_full(&self) -> bool {
        self.queued.len() + self.animation_queue.borrow().len() + self.tile_queue.borrow().len() >= MAX_QUEUED
    }
    fn gif(&self, path: &Path) -> Option<&animation::CachedGif> {
        match self.entries.get(path) {
            Some(Entry::Ready { gif, .. }) => gif.as_ref(),
            _ => None,
        }
    }
    fn metadata_cost(path: &Path) -> usize { (path.as_os_str().len() + 256).saturating_mul(4) }
    fn path_key(path: &Path) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        path.hash(&mut hash);
        hash.finish()
    }
    fn remember_failure(&mut self, path: &Path, failure: CachedFailure) {
        let key = Self::path_key(path);
        while self.failure_order.len() >= MAX_FAILURES {
            if let Some((key,version)) = self.failure_order.pop_front() {
                if self.failures.get(&key).is_some_and(|record| record.version == version) { self.failures.remove(&key); }
            }
        }
        self.failures.insert(key, failure);
        self.failure_order.push_back((key, failure.version));
    }

    fn failure(&self, path: &Path) -> Option<CachedFailure> {
        let failure = match self.entries.get(path) {
            Some(Entry::Failed { failure, .. }) => *failure,
            Some(_) => return None,
            None => *self.failures.get(&Self::path_key(path))?,
        };
        failure.expires.is_none_or(|expires| expires > Instant::now()).then_some(failure)
    }

    pub fn version(&self, path: &Path) -> (u8, u64) {
        if Self::metadata_cost(path) > MAX_METADATA_BYTES { return (2,0); }
        match self.entries.get(path) {
            Some(Entry::Ready { version, .. }) => (1, *version),
            Some(Entry::Failed { .. }) | None => {
                self.failure(path).map_or((3, self.generation), |failure| (2, failure.version))
            }
            Some(_) => (0, 0),
        }
    }
    pub fn failure_key(&self, path: &Path) -> Option<&'static str> {
        if Self::metadata_cost(path) > MAX_METADATA_BYTES { return Some(Failure::Budget.message_key()); }
        self.failure(path).map(|failure| failure.reason.message_key())
    }
    /// 已解码图片的原始像素尺寸（缩放前）；未就绪返回 None。
    pub fn size(&self, path: &Path) -> Option<(u32, u32)> {
        match self.entries.get(path) {
            Some(Entry::Ready { width, height, .. }) => Some((*width, *height)),
            _ => None,
        }
    }

    pub fn image(&self, path: &Path) -> Option<Arc<RenderImage>> {
        self.clock.set(self.clock.get() + 1);
        match self.entries.get(path) {
            Some(Entry::Ready { image, used, .. }) => {
                used.set(self.clock.get());
                Some(image.clone())
            }
            _ => None,
        }
    }

    pub(crate) fn copy_png(&self, path: &Path) -> Option<impl FnOnce() -> Result<Vec<u8>, String> + Send + use<>> {
        let image = self.image(path)?;
        let original = match self.entries.get(path) {
            Some(Entry::Ready { tiled: Some(tiled), .. }) => Some(tiled.copy_png()),
            _ => None,
        };
        Some(move || {
            use image::ImageEncoder;
            if let Some(encode) = original { return encode(); }
            let bytes = image.as_bytes(0).ok_or("图片数据不可用")?;
            if bytes.len() > MAX_DECODE_BYTES as usize { return Err("图片超过复制预算（64 MiB）".into()); }
            let mut rgba = bytes.to_vec();
            for pixel in rgba.chunks_exact_mut(4) { pixel.swap(0, 2); }
            let size = image.size(0);
            let mut png = Vec::new();
            image::codecs::png::PngEncoder::new(&mut png)
                .write_image(&rgba, size.width.0 as u32, size.height.0 as u32, image::ExtendedColorType::Rgba8)
                .map_err(|_| "无法编码图片")?;
            Ok(png)
        })
    }

    /// 仅实际可见绘制调用，尺寸查询和静态预览不启动高清块或播放任务。
    pub fn paint_frame(&self, path: &Path, poster: Arc<RenderImage>, bounds: gpui::Bounds<gpui::Pixels>,
        corners: gpui::Corners<gpui::Pixels>, window: &mut gpui::Window, cx: &App) {
        if bounds.intersect(&window.content_mask().bounds).is_empty() { return; }
        if let Some(Entry::Ready { tiled: Some(tiled), .. }) = self.entries.get(path)
            && tiled.paint(&poster, bounds, corners, window)
        {
            if tiled.needs_work() && !self.queue_full() {
                self.tile_queue.borrow_mut().push_back(path.to_owned());
                tiled.queued.set(true);
                self.animation_scheduler.schedule(&cx.to_async());
            }
            return;
        }
        let image = if let Some(Entry::Ready { version, gif: Some(gif), .. }) = self.entries.get(path)
            && window.is_visible() && !crate::ui::popup::reduced_motion(cx)
        {
            gif.observe(self, poster.id, window, cx);
            let frame = if let Some(playback) = self.animations.get(path) {
                playback.image(self, path, *version, &poster, window, cx)
            } else {
                if !gif.queued.get() && animation::enqueue(self, path, *version, cx) {
                    gif.queued.set(true);
                }
                poster.clone()
            };
            #[cfg(windows)]
            if frame.id != poster.id {
                let _ = gpui_platform_windows::paint_animation_frame(poster.id, frame, bounds, corners, window);
                return;
            }
            frame
        } else { poster };
        let _ = window.paint_image(bounds, bounds, corners, image, 0, false);
    }

    pub fn notice_key(&self, path: &Path) -> Option<&'static str> {
        match self.entries.get(path) {
            Some(Entry::Ready { notice: Some(Failure::Budget), .. }) => Some("preview.animationBudget"),
            Some(Entry::Ready { notice: Some(_), .. }) => Some("preview.animationDecode"),
            _ => None,
        }
    }

    pub fn is_pending_or_known(&self, path: &Path) -> bool {
        match self.entries.get(path) {
            Some(Entry::Failed { .. }) | None => Self::metadata_cost(path) > MAX_METADATA_BYTES || self.failure(path).is_some(),
            Some(_) => true,
        }
    }

    fn remove(&mut self, path: &Path) -> Option<Entry> {
        let mut entry = self.entries.remove(path)?;
        if let Entry::Ready { tiled: Some(tiled), .. } = &mut entry {
            self.tile_queue.get_mut().retain(|key| key != path);
            tiled.retire(&mut self.retired_images);
        }
        if let Some(playback) = self.animations.remove(path) {
            let current = playback.current();
            if !matches!(&entry, Entry::Ready { image, .. } if Arc::ptr_eq(image, &current)) { self.retired_images.push(current); }
        }
        self.animation_queue.get_mut().retain(|(key, _)| key != path);
        self.waiting_animations.retain(|(key, _)| key != path);
        self.metadata_bytes = self.metadata_bytes.saturating_sub(Self::metadata_cost(path));
        if let Entry::Ready { bytes, .. } = &entry { self.bytes -= bytes; }
        Some(entry)
    }
    /// 关闭文档时移除无主资源，同时使排队和运行中的旧请求失效。
    pub(crate) fn retain(&mut self, keep: impl Fn(&Path) -> bool) -> Vec<Arc<RenderImage>> {
        let paths: Vec<_> = self.entries.keys().filter(|path| !keep(path)).cloned().collect();
        if paths.is_empty() { return Vec::new(); }
        let mut retired = Vec::new();
        for path in paths {
            if let Some(Entry::Ready { image, .. }) = self.remove(&path) { retired.push(image); }
        }
        self.queued.retain(|path| matches!(self.entries.get(path), Some(Entry::Queued)));
        if self.entries.is_empty() { self.failures.clear(); self.failure_order.clear(); }
        self.generation = self.generation.wrapping_add(1);
        retired.append(&mut self.retired_images);
        retired
    }
    fn complete_loaded(&mut self, path: PathBuf, request: u64, attempt: usize, loaded: Result<Loaded, LoadFailure>, now: Instant) -> Vec<Arc<RenderImage>> {
        if !matches!(self.entries.get(&path), Some(Entry::Loading(current)) if *current == request) { return Vec::new(); }
        let loaded = match loaded {
            Ok(loaded) => loaded,
            Err(error) => {
                let remote = is_http_image(&path);
                if remote && error.retryable
                    && let Some(delay) = HTTP_RETRY_DELAYS.get(attempt)
                    && let Some(at) = now.checked_add((*delay).max(error.retry_after))
                {
                    self.entries.insert(path, Entry::Retrying { at, attempt: attempt + 1 });
                    return Vec::new();
                }
                let expires = if remote { now.checked_add(HTTP_FAILURE_TTL.max(error.retry_after)) } else { None };
                return self.insert(path, Err((error.reason, expires)));
            }
        };
        let cacheable_gif = loaded.cacheable_gif().is_some();
        let mut retired = self.insert(path.clone(), Ok(loaded.bitmap));
        let free = MAX_CACHE_BYTES.saturating_sub(self.cache_bytes());
        if let Some(Entry::Ready { notice, stamp, gif, tiled, .. }) = self.entries.get_mut(&path) {
            *stamp = loaded.stamp;
            if let Some(source) = loaded.tiled {
                *tiled = Some(Box::new(tiles::Tiled::new(source, &self.tile_bytes, free)));
            }
            if let Some(source) = loaded.gif {
                if cacheable_gif {
                    *gif = Some(animation::CachedGif::new(source, self.animation_bytes.clone()));
                } else {
                    *notice = Some(Failure::Budget);
                }
            }
        }
        while self.cache_bytes() > MAX_CACHE_BYTES {
            if !self.evict_oldest(&mut retired) { break; }
        }
        retired.append(&mut self.retired_images);
        retired
    }
    fn next_retry(&self) -> Option<(Instant, &Path, usize)> {
        self.entries.iter().filter_map(|(path, entry)| match entry {
            Entry::Retrying { at, attempt } => Some((*at, path.as_path(), *attempt)),
            _ => None,
        }).min()
    }
    fn evict_oldest(&mut self, retired: &mut Vec<Arc<RenderImage>>) -> bool {
        let oldest = self.entries.iter().filter_map(|(path, entry)| match entry {
            Entry::Ready { used, .. } | Entry::Failed { used, .. } => Some((path.clone(), used.get())),
            _ => None,
        }).min_by_key(|(_, used)| *used);
        let Some((path, _)) = oldest else { return false; };
        if let Some(Entry::Ready { image, .. }) = self.remove(&path) { retired.push(image); }
        true
    }
    fn enqueue(&mut self, path: PathBuf, retired: &mut Vec<Arc<RenderImage>>) {
        if self.is_pending_or_known(&path) || self.queue_full() { return; }
        self.remove(&path);
        self.failures.remove(&Self::path_key(&path));
        let cost = Self::metadata_cost(&path);
        while self.entries.len() >= MAX_ENTRIES || self.metadata_bytes + cost > MAX_METADATA_BYTES {
            if !self.evict_oldest(retired) { return; }
        }
        self.metadata_bytes += cost;
        self.entries.insert(path.clone(), Entry::Queued);
        self.queued.push_back(path);
    }

    /// 返回已淘汰位图，由调用方同时释放各窗口的 GPU atlas 条目。
    fn insert(&mut self, path: PathBuf, decoded: Result<Decoded, (Failure, Option<Instant>)>) -> Vec<Arc<RenderImage>> {
        let mut retired = Vec::new();
        if let Some(Entry::Ready { image, .. }) = self.remove(&path) {
            retired.push(image);
        }
        self.clock.set(self.clock.get() + 1);
        self.metadata_bytes += Self::metadata_cost(&path);
        self.generation = self.generation.wrapping_add(1);
        match decoded {
            Ok((image, width, height, bytes)) => {
                self.failures.remove(&Self::path_key(&path));
                self.bytes += bytes;
                self.entries.insert(path, Entry::Ready { image, width, height, bytes, used: Cell::new(self.clock.get()), version: self.generation, stamp: None, notice: None, gif: None, tiled: None });
                while self.cache_bytes() > MAX_CACHE_BYTES {
                    if !self.evict_oldest(&mut retired) { break; }
                }
            }
            Err((reason, expires)) => {
                let failure = CachedFailure { reason, expires, version: self.generation };
                self.remember_failure(&path, failure);
                self.entries.insert(path, Entry::Failed { failure, used: Cell::new(self.clock.get()) });
            }
        }
        while self.entries.len() > MAX_ENTRIES || self.metadata_bytes > MAX_METADATA_BYTES {
            if !self.evict_oldest(&mut retired) { break; }
        }
        retired.append(&mut self.retired_images);
        retired
    }
}

/// 导入和手动重试同时作废位图、失败记录和在途解码请求。
pub(crate) fn invalidate(path: &Path, cx: &mut App) {
    let store = cx.global_mut::<ImageStore>();
    let entry = store.remove(path);
    let failed = store.failures.remove(&ImageStore::path_key(path)).is_some();
    if entry.is_none() && !failed { return; }
    store.queued.retain(|queued| queued != path);
    store.generation = store.generation.wrapping_add(1);
    let retired = std::mem::take(&mut store.retired_images);
    if let Some(Entry::Ready { image, .. }) = entry { cx.drop_image(image, None); }
    for image in retired { cx.drop_image(image, None); }
    cx.refresh_windows();
    resume_waiting_animations(cx);
}

#[derive(Clone, Copy)]
enum FileCheck { Ready(Option<FileStamp>), Failed(Failure) }

impl ImageStore {
    fn file_check(&self, path: &Path) -> Option<(u64, FileCheck)> {
        match self.entries.get(path) {
            Some(Entry::Ready { version, stamp, .. }) => Some((*version, FileCheck::Ready(*stamp))),
            _ => self.failure(path).map(|failure| (failure.version, FileCheck::Failed(failure.reason))),
        }
    }
}

/// 激活时合并可见分片的检查，仅在后台读取文件元数据。
pub(crate) fn check_files(paths: impl IntoIterator<Item = PathBuf>, cx: &mut App) {
    let store = cx.global_mut::<ImageStore>();
    for path in paths {
        if store.file_checks.len() >= MAX_ENTRIES { break; }
        let cost = ImageStore::metadata_cost(&path);
        if cost + store.file_check_bytes <= MAX_METADATA_BYTES && !is_http_image(&path) && !crate::embedded_images::is_key(&path)
            && store.file_check(&path).is_some() && store.file_checks.insert(path) {
            store.file_check_bytes += cost;
        }
    }
    if store.checking_files || store.file_checks.is_empty() { return; }
    store.checking_files = true;
    cx.defer(start_file_checks);
}

fn start_file_checks(cx: &mut App) {
    let store = cx.global_mut::<ImageStore>();
    store.file_check_bytes = 0;
    let checks: Vec<_> = std::mem::take(&mut store.file_checks).into_iter()
        .filter_map(|path| store.file_check(&path).map(|(version, state)| (path, version, state))).collect();
    if checks.is_empty() { store.checking_files = false; return; }
    let task = cx.background_executor().spawn(async move {
        checks.into_iter().filter_map(|(path, version, state)| {
            let metadata = if crate::webdav::is_remote(&path) {
                crate::webdav::offline::local_path(&path).and_then(std::fs::metadata)
            } else { std::fs::metadata(&path) };
            let changed = match (state, metadata) {
                (FileCheck::Ready(stamp), Ok(meta)) => stamp != Some(meta.into()),
                (FileCheck::Ready(_), Err(_)) => true,
                (FileCheck::Failed(Failure::Missing | Failure::NotDownloaded | Failure::Read), Ok(_)) => true,
                (FileCheck::Failed(Failure::Read), Err(e)) => e.kind() == std::io::ErrorKind::NotFound && !crate::webdav::is_remote(&path),
                _ => false,
            };
            changed.then_some((path, version))
        }).collect::<Vec<_>>()
    });
    cx.spawn(async move |cx| {
        let changed = task.await;
        cx.update(|cx| {
            for (path, version) in changed {
                if cx.global::<ImageStore>().file_check(&path).is_some_and(|(current, _)| current == version) { invalidate(&path, cx); }
            }
            start_file_checks(cx);
        });
    }).detach();
}

/// 请求解码一批图片；已在缓存或正在解码的路径会被跳过。
pub fn request(paths: Vec<PathBuf>, cx: &mut App) {
    let mut retired = Vec::new();
    for path in paths {
        cx.global_mut::<ImageStore>().enqueue(path, &mut retired);
    }
    retired.append(&mut cx.global_mut::<ImageStore>().retired_images);
    for image in retired { cx.drop_image(image, None); }
    start_pending(cx);
}

fn make_room(bytes: usize, cx: &mut App) -> bool {
    tiles::reclaim(bytes, cx);
    animation::make_room(bytes, cx)
}

fn start_pending(cx: &mut App) {
    loop {
        if cx.global::<ImageStore>().running >= MAX_DECODERS { break; }
        if tiles::start_pending(cx) { continue; }
        let store = cx.global_mut::<ImageStore>();
        let job = store.queued.pop_front().map(|path| (path, 0)).or_else(|| {
            store.next_retry().filter(|(at, _, _)| *at <= Instant::now())
                .map(|(_, path, attempt)| (path.to_path_buf(), attempt))
        });
        let Some((path, attempt)) = job else {
            if animation::start_pending(cx) { continue; }
            break;
        };
        store.next_request = store.next_request.wrapping_add(1);
        let request = store.next_request;
        store.entries.insert(path.clone(), Entry::Loading(request));
        store.running += 1;
        let decode_path = path.clone();
        let lease = if crate::embedded_images::is_key(&path) {
            let Some(lease) = crate::embedded_images::lookup(&path) else {
                store.running -= 1;
                store.remove(&path);
                continue;
            };
            Some(lease)
        } else { None };
        let task = cx.background_executor().spawn(async move {
            let _lease = lease;
            decode(&decode_path)
        });
        cx.spawn(async move |cx| {
            let decoded = task.await;
            cx.update(|cx| {
                let old_cache_bytes = cx.global::<ImageStore>().cache_bytes();
                if let Ok(loaded) = &decoded
                    && matches!(cx.global::<ImageStore>().entries.get(&path), Some(Entry::Loading(current)) if *current == request)
                {
                    let bytes = loaded.bitmap.3 + loaded.cacheable_gif().map_or(0, gif::Source::encoded_bytes)
                        + loaded.tiled.as_ref().map_or(0, tiles::Source::bytes);
                    make_room(bytes, cx);
                }
                let store = cx.global_mut::<ImageStore>();
                store.running -= 1;
                let retired = store.complete_loaded(path, request, attempt, decoded, Instant::now());
                // 此处在 App 任务中，所有窗口都在 App 内，可完整移除纹理。
                for image in retired { cx.drop_image(image, None); }
                let store = cx.global::<ImageStore>();
                if store.cache_bytes() < old_cache_bytes { store.animation_scheduler.budget_available(); }
                start_pending(cx);
                cx.refresh_windows();
            });
        })
        .detach();
    }
    let store = cx.global_mut::<ImageStore>();
    let next = if store.running < MAX_DECODERS { store.next_retry().map(|(at, _, _)| at) } else { None };
    if next == store.retry_wakeup.as_ref().map(|(at, _)| *at) { return; }
    let wakeup = next.map(|at| (at, cx.spawn(async move |cx| {
        cx.background_executor().timer(at.saturating_duration_since(Instant::now())).await;
        cx.update(|cx| {
            cx.global_mut::<ImageStore>().retry_wakeup.take();
            start_pending(cx);
        });
    })));
    cx.global_mut::<ImageStore>().retry_wakeup = wakeup;
}

pub(crate) fn resume_waiting_animations(cx: &mut App) {
    cx.global::<ImageStore>().animation_scheduler.budget_available();
    start_pending(cx);
}

pub(crate) fn is_http_image(path: &Path) -> bool {
    path.to_str().is_some_and(|p| p.starts_with("http://") || p.starts_with("https://"))
}

/// 有些富文本粘贴会把图片地址写成 ![]([说明](https://…))。只在读取资源时
/// 解开一个完整的行内链接，不改变图片属性、源码范围或普通文件路径。
pub(crate) fn nested_image_url(source: &str) -> Option<url::Url> {
    use pulldown_cmark::{Event, LinkType, Parser, Tag};
    if !source.starts_with('[') || !source.ends_with(')') || source.len() > MAX_METADATA_BYTES / 4
        || !source.contains("://") || source.chars().any(char::is_control)
    {
        return None;
    }
    let mut events = Parser::new(source).into_offset_iter();
    let (Event::Start(Tag::Paragraph), _) = events.next()? else { return None };
    let (Event::Start(Tag::Link { link_type: LinkType::Inline, dest_url, .. }), range) = events.next()? else { return None };
    if range != (0..source.len()) || dest_url.chars().any(char::is_control) { return None; }
    // URL 解析器会自动补全 "https:相对路径"，仅接受目标本身带有双斜线的网络地址。
    if !dest_url.split_once(':')?.1.starts_with("//") { return None; }
    let url = url::Url::parse(&dest_url).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.has_host()
        && url.username().is_empty() && url.password().is_none()).then_some(url)
}

/// 资源管理的磁盘扫描和含空格的本地 Markdown 图片共用同一组扩展名。
pub(crate) fn is_image_extension(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "avif" | "ico"
        )
    })
}

pub(crate) fn resolve_source(source: &str, base: Option<&Path>) -> Option<PathBuf> {
    if crate::embedded_images::is_data(source) { return Some(crate::embedded_images::key(source)); }
    if source.contains('\0') { return None; }
    if let Some(url) = nested_image_url(source) { return Some(PathBuf::from(url.as_str())); }
    if let Ok(url) = url::Url::parse(source) {
        if matches!(url.scheme(), "http" | "https") { return Some(PathBuf::from(url.as_str())); }
        if url.scheme() == "file" { return if base.is_some_and(crate::webdav::is_remote) { None } else { url.to_file_path().ok() }; }
    }
    if source.contains("://") || source.starts_with("data:") { return None; }
    if let Some(base) = base.filter(|p| crate::webdav::is_remote(p)) { return crate::webdav::resolve(base, source); }
    let decoded = crate::markdown::render::percent_decode(source);
    if decoded.contains('\0') { return None; }
    let path = Path::new(&decoded);
    if path.is_absolute() { Some(path.into()) } else { base.map(|base| base.join(path)) }
}

fn retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse() { return Some(Duration::from_secs(seconds)); }
    let until = SystemTime::from(chrono::DateTime::parse_from_rfc2822(value).ok()?);
    Some(until.duration_since(now).unwrap_or_default())
}

async fn download(source: &str) -> Result<Vec<u8>, LoadFailure> {
    crate::ensure_tls_provider();
    let client = reqwest::Client::builder()
        .user_agent(concat!("Nomo/", env!("CARGO_PKG_VERSION")))
        .referer(false)
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::limited(3))
        .build().map_err(|_| LoadFailure::permanent_read())?;
    let mut response = client.get(source)
        .header(reqwest::header::ACCEPT, "image/*")
        .send().await.map_err(|error| {
            if error.is_builder() || crate::webdav::certificate_error(&error).is_some() {
                LoadFailure::permanent_read()
            } else { Failure::Read.into() }
        })?;
    if response.error_for_status_ref().is_err() {
        let retry_after = response.headers().get(reqwest::header::RETRY_AFTER)
            .and_then(|value| retry_after(value.to_str().ok()?, SystemTime::now())).unwrap_or_default();
        return Err(LoadFailure { retry_after, ..Failure::Read.into() });
    }
    if response.content_length().is_some_and(|length| length > MAX_INPUT_BYTES) { return Err(Failure::Budget.into()); }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Read)? {
        if bytes.len() as u64 + chunk.len() as u64 > MAX_INPUT_BYTES { return Err(Failure::Budget.into()); }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn decode(path: &Path) -> Result<Loaded, LoadFailure> {
    if crate::embedded_images::is_key(path) {
        let data = crate::embedded_images::lookup(path).ok_or(Failure::Missing)?;
        return Ok(decode_bytes(data.bytes().map_err(|_| Failure::Decode)?)?);
    }
    let source = path.to_string_lossy();
    let mut stamp = None;
    let encoded = if source.starts_with("http://") || source.starts_with("https://") {
        tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|_| LoadFailure::permanent_read())?
            .block_on(download(&source))?
    } else if crate::webdav::is_remote(path) {
        let mut bytes = Vec::new();
        crate::webdav::offline::Offline::for_path(path).and_then(|dav| dav.download(path, &mut bytes, MAX_INPUT_BYTES)).map_err(file_failure)?;
        stamp = crate::webdav::offline::local_path(path).ok().and_then(|p| std::fs::metadata(p).ok()).map(FileStamp::from);
        bytes
    } else {
        let file = std::fs::File::open(path).map_err(file_failure)?;
        let meta = file.metadata().map_err(file_failure)?;
        if meta.len() > MAX_INPUT_BYTES { return Err(Failure::Budget.into()); }
        let mut bytes = Vec::new();
        stamp = Some(meta.into());
        file.take(MAX_INPUT_BYTES + 1).read_to_end(&mut bytes).map_err(|_| Failure::Read)?;
        bytes
    };
    let mut loaded = decode_bytes(encoded)?;
    loaded.stamp = stamp;
    Ok(loaded)
}

pub(crate) fn raster_limits(max_side: u32) -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    limits.max_image_width = Some(max_side);
    limits.max_image_height = Some(max_side);
    limits
}

pub(crate) fn fits_raster_budget(decoder: &impl ImageDecoder, format: Option<image::ImageFormat>) -> bool {
    let (width, height) = decoder.dimensions();
    (1..=32_768).contains(&width) && (1..=32_768).contains(&height)
        && decoder.total_bytes() <= MAX_DECODE_BYTES
        && (format != Some(image::ImageFormat::Gif) || u64::from(width) * u64::from(height) <= MAX_INPUT_PIXELS)
}

/// image 的 Triangle 会先分配原宽 × 目标高的四通道浮点中间图。
/// 空间不足时用直接按区域取平均的缩略算法，不因临时缓冲过大而拒绝原图。
pub(crate) fn downsample(image: &image::DynamicImage, width: u32, height: u32) -> image::DynamicImage {
    let pixels = u64::from(width) * u64::from(height);
    let scratch = u64::from(image.width()) * u64::from(height) * 16;
    let output = pixels * u64::from(image.color().bytes_per_pixel());
    if image.as_bytes().len() as u64 + scratch + output <= RESIZE_WORK_PER_JOB {
        image.resize_exact(width, height, image::imageops::FilterType::Triangle)
    } else {
        image.thumbnail_exact(width, height)
    }
}

fn decode_raster(encoded: &[u8]) -> Result<image::DynamicImage, Failure> {
    let mut reader = image::ImageReader::new(Cursor::new(encoded)).with_guessed_format().map_err(|_| Failure::Decode)?;
    reader.limits(raster_limits(32_768));
    let format = reader.format();
    let error = |error| if matches!(error, image::ImageError::Limits(_)) { Failure::Budget } else { Failure::Decode };
    let decoder = reader.into_decoder().map_err(error)?;
    if !fits_raster_budget(&decoder, format) { return Err(Failure::Budget); }
    image::DynamicImage::from_decoder(decoder).map_err(error)
}

fn decode_bytes(encoded: Vec<u8>) -> Result<Loaded, Failure> {
    if encoded.len() as u64 > MAX_INPUT_BYTES { return Err(Failure::Budget); }
    if encoded.starts_with(b"GIF87a") || encoded.starts_with(b"GIF89a") {
        return decode_gif(encoded);
    }
    if std::str::from_utf8(&encoded).is_ok_and(|text| text.trim_start_matches('\u{feff}').trim_start().starts_with('<')) {
        return decode_svg(&encoded).map(Loaded::from);
    }
    let image = decode_raster(&encoded)?;
    let (width, height) = (image.width(), image.height());
    let pixels = u64::from(width) * u64::from(height);
    let scale = (MAX_DECODE_WIDTH as f64 / width.max(height) as f64).min((MAX_BITMAP_PIXELS as f64 / pixels as f64).sqrt()).min(1.0);
    let (preview, tiled) = if scale < 1.0 {
        let w = (width as f64 * scale).floor().max(1.0) as u32;
        let h = (height as f64 * scale).floor().max(1.0) as u32;
        if tiles::needed(width, height) {
            let preview = image.thumbnail_exact(w, h);
            (preview, Some(tiles::Source::new(encoded, image)))
        } else {
            (downsample(&image, w, h), None)
        }
    } else { (image, None) };
    let bytes = preview.width() as usize * preview.height() as usize * 4;
    Ok(Loaded { bitmap: (render_image(preview.into_rgba8()), width, height, bytes), stamp: None, gif: None, tiled })
}

fn render_image(mut buffer: image::RgbaImage) -> Arc<RenderImage> {
    for pixel in buffer.chunks_exact_mut(4) { pixel.swap(0, 2); }
    Arc::new(RenderImage::new(vec![Frame::new(buffer)]))
}

fn decode_gif(encoded: Vec<u8>) -> Result<Loaded, Failure> {
    let gif = gif::decode(encoded)?;
    let bytes = gif.first.buffer().len();
    Ok(Loaded { stamp: None, bitmap: (Arc::new(RenderImage::new(vec![gif.first])), gif.width, gif.height, bytes), gif: Some(gif.source), tiled: None })
}

fn svg_tree(encoded: &[u8]) -> Result<resvg::usvg::Tree, Failure> {
    if encoded.len() > MAX_SVG_BYTES { return Err(Failure::Budget); }
    let refused = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (data_refused, path_refused) = (refused.clone(), refused.clone());
    let options = resvg::usvg::Options { fontdb: crate::embeds::font_database(),
        image_href_resolver: resvg::usvg::ImageHrefResolver {
            resolve_data: Box::new(move |_, _, _| { data_refused.store(true, std::sync::atomic::Ordering::Relaxed); None }),
            resolve_string: Box::new(move |_, _| { path_refused.store(true, std::sync::atomic::Ordering::Relaxed); None }),
        }, ..Default::default() };
    let tree = resvg::usvg::Tree::from_data(encoded, &options).map_err(|_| Failure::Decode)?;
    let size = tree.size();
    if refused.load(std::sync::atomic::Ordering::Relaxed) { return Err(Failure::Decode); }
    if size.width() > 32_768.0 || size.height() > 32_768.0 || size.width() * size.height() > MAX_INPUT_PIXELS as f32 { return Err(Failure::Budget); }
    Ok(tree)
}

pub(crate) fn validate_svg(encoded: &[u8]) -> Result<(), String> {
    svg_tree(encoded).map(|_| ()).map_err(|reason| crate::ui::toolbar_i18n::ToolbarLocale::fallback().app_text(reason.message_key()).to_owned())
}

fn decode_svg(encoded: &[u8]) -> Result<Decoded, Failure> {
    let tree = svg_tree(encoded)?;
    let size = tree.size();
    let (width, height) = (size.width().ceil() as u32, size.height().ceil() as u32);
    let scale = (MAX_DECODE_WIDTH as f32 / size.width().max(size.height()))
        .min((MAX_BITMAP_PIXELS as f32 / (size.width() * size.height())).sqrt()).min(2.0);
    let (w, h) = ((size.width() * scale).floor().max(1.0) as u32, (size.height() * scale).floor().max(1.0) as u32);
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h).ok_or(Failure::Budget)?;
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let mut data = pixmap.take();
    for pixel in data.chunks_exact_mut(4) { pixel.swap(0, 2); }
    let bytes = data.len();
    let buffer = image::RgbaImage::from_raw(w, h, data).ok_or(Failure::Decode)?;
    Ok((Arc::new(RenderImage::new(vec![Frame::new(buffer)])), width, height, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_265_editor_resolves_and_decodes_local_image_with_spaces() {
        use crate::nomo_mark::parse::fixture;
        use pulldown_cmark::{Event, Tag};

        let dir = tempfile::tempdir().unwrap();
        let src = "./My Image.assets/image-20260820230216064.png";
        let path = dir.path().join(src);
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        image::RgbaImage::new(3, 2).save(&path).unwrap();
        let source = format!("![image-20260820230216064]({src})");
        let parsed = fixture(&source);
        assert_eq!(&*parsed.source, source);
        let events = parsed.display_events(&[]);
        let (dest, range) = events.iter().find_map(|(event, range)| match event {
            Event::Start(Tag::Image { dest_url, .. }) => Some((dest_url.as_ref(), range.clone())),
            _ => None,
        }).expect("missing image in editor");
        assert_eq!(range, 0..source.len());
        assert_eq!(dest, src);
        let resolved = resolve_source(dest, Some(dir.path())).unwrap();
        assert_eq!(resolved, path);
        let loaded = decode(&resolved).unwrap();
        assert_eq!((loaded.bitmap.1, loaded.bitmap.2), (3, 2));
    }

    #[test]
    fn nested_remote_destination_resolves_without_changing_markdown() {
        use crate::nomo_mark::image_properties::ImageProperties;
        let url = "https://pic4.zhimg.com/v2-66fa0fd4d67434a546cb6b78cf8208ef_r.jpg";
        for label in [url, "古籍", ""] {
            let src = format!("[{label}]({url})");
            let raw = format!("![图]({src} \"原题\"){{width=640}}");
            let properties = ImageProperties::read(&raw).unwrap();
            assert_eq!(properties.src, src);
            assert_eq!(resolve_source(&properties.src, None), resolve_source(url, None));
            assert_eq!(properties.write(&raw, true, "\r\n").unwrap(), raw);
        }
        let url = "https://example.org/a_(b).png?size=2&v=3#p";
        assert_eq!(nested_image_url(&format!("[图]({url})")).unwrap().as_str(), url);
        assert_eq!(nested_image_url(&format!("[https://example.org/other.jpg]({url})")).unwrap().as_str(), url);
        assert_eq!(resolve_source("images/[v1](draft).png", Some(Path::new("doc"))).unwrap(), Path::new("doc").join("images/[v1](draft).png"));
        for invalid in [
            "[a](file:///secret)", "[a](data:image/png;base64,AA==)", "[a](../secret)",
            "[a](https://user:password@example.org/image)", "[a](javascript:alert(1))",
            "[https://example.org/image](https:relative)",
            "[a](https://example.org/a)[b](https://example.org/b)", "[a](https://example.org/a) extra",
            "prefix[a](https://example.org/a)", "[a]([b](https://example.org/b))",
        ] {
            assert!(nested_image_url(invalid).is_none(), "{invalid}");
        }
    }

    fn bitmap() -> Arc<RenderImage> {
        Arc::new(RenderImage::new(vec![Frame::new(image::RgbaImage::new(1, 1))]))
    }

    #[test]
    fn closed_resources_release_textures_and_ignore_late_decode() {
        let mut store = ImageStore::default();
        store.insert("shared".into(), Ok((bitmap(), 1, 1, 4)));
        store.insert("closed".into(), Ok((bitmap(), 1, 1, 4)));
        store.enqueue("pending".into(), &mut Vec::new());
        store.entries.insert("pending".into(), Entry::Loading(1));
        store.queued.clear();
        store.enqueue("queued".into(), &mut Vec::new());
        assert_eq!(store.retain(|path| path == Path::new("shared")).len(), 1);
        assert!(store.queued.is_empty());
        assert_eq!(store.bytes, 4);
        assert_eq!(store.metadata_bytes, ImageStore::metadata_cost(Path::new("shared")));
        store.complete_loaded("pending".into(), 1, 0, Ok((bitmap(), 1, 1, 4).into()), Instant::now());
        assert!(!store.is_pending_or_known(Path::new("pending")));
        store.enqueue("pending".into(), &mut Vec::new());
        store.entries.insert("pending".into(), Entry::Loading(2));
        store.complete_loaded("pending".into(), 1, 0, Err(Failure::Read.into()), Instant::now());
        assert!(matches!(store.entries.get(Path::new("pending")), Some(Entry::Loading(2))));
        store.complete_loaded("pending".into(), 2, 0, Ok((bitmap(), 1, 1, 4).into()), Instant::now());
        assert_eq!(store.bytes, 8);
        assert_eq!(store.retain(|_| false).len(), 2);
        assert_eq!((store.bytes, store.metadata_bytes, store.entries.len()), (0, 0, 0));
    }

    #[test]
    fn cache_eviction_returns_only_lru_texture_and_allows_reload() {
        let mut store = ImageStore::default();
        let images = [bitmap(), bitmap(), bitmap()];
        let bytes = MAX_CACHE_BYTES / 2;
        assert!(store.insert("a".into(), Ok((images[0].clone(), 1, 1, bytes))).is_empty());
        assert!(store.insert("b".into(), Ok((images[1].clone(), 1, 1, bytes))).is_empty());
        store.image(Path::new("a"));
        let retired = store.insert("c".into(), Ok((images[2].clone(), 1, 1, bytes)));
        assert_eq!(retired.len(), 1);
        assert!(Arc::ptr_eq(&retired[0], &images[1]));
        assert!(!store.is_pending_or_known(Path::new("b")));
        assert!(store.image(Path::new("a")).is_some());
        assert_eq!(store.bytes, MAX_CACHE_BYTES);
        let retired = store.insert("b".into(), Ok((images[1].clone(), 1, 1, bytes)));
        assert_eq!(retired.len(), 1);
        assert!(store.image(Path::new("b")).is_some());
        assert_eq!(store.bytes, MAX_CACHE_BYTES);
    }

    #[test]
    fn cache_eviction_replacement_and_failure_release_old_texture_once() {
        let mut store = ImageStore::default();
        let old = bitmap();
        let new = bitmap();
        store.insert("a".into(), Ok((old.clone(), 1, 1, 4)));
        let retired = store.insert("a".into(), Ok((new.clone(), 1, 1, 4)));
        assert_eq!(retired.len(), 1);
        assert!(Arc::ptr_eq(&retired[0], &old));
        assert_eq!(store.bytes, 4);
        let retired = store.insert("a".into(), Err((Failure::Decode, None)));
        assert_eq!(retired.len(), 1);
        assert!(Arc::ptr_eq(&retired[0], &new));
        assert_eq!(store.bytes, 0);
        assert!(store.insert("a".into(), Err((Failure::Decode, None))).is_empty());
    }

    #[test]
    fn exhausted_http_failure_expires_after_one_minute() {
        let path = PathBuf::from("https://example.invalid/badge.svg");
        let mut store = ImageStore::default();
        store.enqueue(path.clone(), &mut Vec::new());
        store.queued.clear();
        let now = Instant::now();
        for (attempt, delay) in HTTP_RETRY_DELAYS.into_iter().enumerate() {
            store.entries.insert(path.clone(), Entry::Loading(1));
            store.complete_loaded(path.clone(), 1, attempt, Err(Failure::Read.into()), now);
            assert_eq!(store.next_retry(), Some((now + delay, path.as_path(), attempt + 1)));
            assert!(store.is_pending_or_known(&path));
            assert!(store.failure_key(&path).is_none());
        }
        store.entries.insert(path.clone(), Entry::Loading(1));
        store.complete_loaded(path.clone(), 1, 3, Err(Failure::Read.into()), now);
        assert!(store.next_retry().is_none());
        assert_eq!(store.failure(&path).unwrap().expires, Some(now + Duration::from_secs(60)));
        assert!(store.is_pending_or_known(&path));

        store.entries.insert(path.clone(), Entry::Loading(2));
        store.complete_loaded(path.clone(), 2, 3, Err(Failure::Read.into()), now - Duration::from_secs(60));
        assert_eq!(store.version(&path).0, 3);
        assert!(store.failure_key(&path).is_none());
        assert!(!store.is_pending_or_known(&path));
        store.enqueue(path.clone(), &mut Vec::new());
        assert_eq!(store.queued.front(), Some(&path));
        assert_eq!(store.metadata_bytes, ImageStore::metadata_cost(&path));
    }

    #[test]
    fn retry_after_accepts_seconds_and_http_date() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_446_540_000);
        assert_eq!(retry_after("60", now), Some(Duration::from_secs(60)));
        assert_eq!(retry_after("Tue, 03 Nov 2015 08:44:00 GMT", now), Some(Duration::from_secs(240)));
        assert_eq!(retry_after("invalid", now), None);
    }

    #[cfg(windows)]
    #[test]
    fn readme_badge_recovers_after_three_failed_attempts() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let release = include_str!("../../README.md").lines()
            .find(|line| line.contains("img.shields.io/github/v/release/")).unwrap();
        let source = format!("<p align=\"center\">\n{}\n</p>", release.replace("https://img.shields.io", &origin));
        let parsed = crate::nomo_mark::parse::fixture(&source);
        let path = parsed.html_cells().flat_map(|cell| &cell.runs).find_map(|run| {
            match &run.atom {
                Some(crate::nomo_mark::html_table::InlineAtom::Image { src, .. }) => resolve_source(src, None),
                _ => None,
            }
        }).unwrap();
        let server = std::thread::spawn(move || {
            let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="20"><rect width="80" height="20" fill="#ea7233"/></svg>"##;
            let responses = [("503 Service Unavailable", "Retry-After: 3\r\n", ""), ("404 Not Found", "", ""),
                ("200 OK", "", "invalid SVG"), ("200 OK", "Content-Type: image/svg+xml\r\n", svg)];
            let mut received = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(35);
            for (status, headers, body) in responses {
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(error) => panic!("received {} requests: {error}", received.len()),
                    }
                };
                // Windows 接受的连接会继承监听器的非阻塞模式，读请求前恢复阻塞以使用下面的超时。
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.starts_with("GET /github/v/release/nomo-md/nomo?style=flat-square&label=release&color=ea7233 "));
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" { break; }
                }
                received.push(Instant::now());
                write!(stream, "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
            received
        });

        let app = gpui::Application::with_platform(Rc::new(gpui_platform_windows::WindowsPlatform::new(true).unwrap()));
        let result = Rc::new(Cell::new(None));
        let image_size = result.clone();
        app.run(move |cx| {
            cx.set_global(ImageStore::default());
            request(vec![path.clone(), path.clone()], cx);
            cx.spawn(async move |cx| {
                let deadline = Instant::now() + Duration::from_secs(34);
                loop {
                    let ready = cx.update(|cx| cx.global::<ImageStore>().size(&path));
                    if ready.is_some() || Instant::now() >= deadline {
                        image_size.set(ready);
                        cx.update(|cx| cx.quit());
                        break;
                    }
                    cx.background_executor().timer(Duration::from_millis(20)).await;
                }
            }).detach();
        });
        let received = server.join().unwrap();
        assert_eq!(result.get(), Some((80, 20)));
        for (pair, seconds) in received.windows(2).zip([3, 5, 15]) {
            assert!(pair[1] - pair[0] >= Duration::from_secs(seconds));
        }
    }
}

#[test]
fn base64_image_store_loads_and_releases_shared_source() {
    use image::ImageEncoder;
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png).write_image(&[10,20,30,255],1,1,image::ExtendedColorType::Rgba8).unwrap();
    let url = crate::embedded_images::encode(&png).unwrap();
    let key = resolve_source(&url, None).unwrap();
    assert!(key.as_os_str().len()<100);
    {
        let parsed = crate::nomo_mark::parse::fixture(&format!("![]({url})"));
        let second = crate::nomo_mark::parse::fixture(&format!("<img src=\"{url}\">"));
        drop(parsed);
        let loaded = decode(&key).unwrap();
        assert_eq!((loaded.bitmap.1,loaded.bitmap.2), (1,1));
        drop(second);
    }
    assert!(crate::embedded_images::lookup(&key).is_none());
    assert!(crate::embedded_images::original(&url.replace("png","jpeg")).is_err());
    assert!(crate::embedded_images::original("data:image/png;base64,!!xx").is_err());
    assert!(crate::embedded_images::original("data:text/html;base64,QUJD").is_err());
}
