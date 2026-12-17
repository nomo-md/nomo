//! 本地图片的异步解码与有界缓存（GPUI 全局状态）。
//!
//! 解码前检查输入预算；后台任务和排队数量有界，按最长边和像素数缩小后上传；
//! 缓存按估算字节淘汰最久未用的条目。解码完成后递增 `generation` 并刷新窗口，
//! 语义视图把 generation 纳入含图片块的布局缓存键，从而在尺寸就绪后重排。

use gpui::{App, Global, RenderImage};
use image::{Frame, ImageDecoder, imageops::FilterType};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

mod animation;
mod gif;

/// 解码宽度上限：2× 视网膜屏下约 1200 逻辑像素，足够正文宽度使用。
const MAX_DECODE_WIDTH: u32 = 2400;
/// 位图缓存总量上限（BGRA 字节）。
const MAX_CACHE_BYTES: usize = 256 * 1024 * 1024;
pub(crate) const MAX_INPUT_BYTES: u64 = 32 * 1024 * 1024;
pub(crate) const MAX_INPUT_PIXELS: u64 = 16 * 1024 * 1024;
pub(crate) const MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_BITMAP_PIXELS: u64 = 4 * 1024 * 1024;
pub(crate) const MAX_SVG_BYTES: usize = 2 * 1024 * 1024;
const MAX_DECODERS: usize = 2;
const MAX_QUEUED: usize = 64;
const MAX_ENTRIES: usize = 512;
const MAX_METADATA_BYTES: usize = 512 * 1024;
// 路径元数据淘汰后仍记住近期失败，避免同一屏大量坏图片随每次完成重新排队。
const MAX_FAILURES: usize = 2048;

#[derive(Clone, Copy, Debug)]
enum Failure { Budget, Read, Missing, NotDownloaded, Decode }
impl Failure {
    fn message_key(self) -> &'static str {
        match self { Self::Budget => "editor.imageBudget", Self::Read => "editor.imageReadFailed", Self::Missing => "editor.imageMissing", Self::NotDownloaded => "editor.imageNotDownloaded", Self::Decode => "editor.imageDecodeFailed" }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp(u64, Option<std::time::SystemTime>);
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
struct Loaded {
    bitmap: Decoded,
    stamp: Option<FileStamp>,
    gif: Option<gif::Source>,
}
impl Loaded {
    fn cacheable_gif(&self) -> Option<&gif::Source> {
        self.gif.as_ref().filter(|source| {
            self.bitmap.3 + source.encoded_bytes() + source.playback_bytes() <= MAX_CACHE_BYTES
        })
    }
}
impl From<Decoded> for Loaded {
    fn from(bitmap: Decoded) -> Self { Self { bitmap, stamp: None, gif: None } }
}

enum Entry {
    Queued,
    Loading(u64),
    /// `used` 用 Cell 记录访问时钟，使绘制阶段只需共享借用即可更新 LRU 顺序。
    Ready { image: Arc<RenderImage>, width: u32, height: u32, bytes: usize, used: Cell<u64>, version: u64, stamp: Option<FileStamp>, notice: Option<Failure>, gif: Option<animation::CachedGif> },
    Failed { reason: Failure, used: Cell<u64>, version: u64 },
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
    animations: HashMap<PathBuf, animation::Playback>,
    animation_bytes: Arc<AtomicUsize>,
    animation_queue: RefCell<VecDeque<(PathBuf, u64)>>,
    waiting_animations: VecDeque<(PathBuf, u64)>,
    animation_scheduler: Rc<animation::Scheduler>,
    #[cfg(feature = "automation")]
    animation_frames: Cell<u64>,
    retired_animations: Vec<Arc<RenderImage>>,
    failures: HashMap<u64, (Failure, u64)>,
    failure_order: VecDeque<(u64, u64)>,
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
            "animationReservedBytes":self.animation_bytes.load(Ordering::Relaxed),"animations":self.animations.len(),
            "animationFrames":self.animation_frames.get(),
            "visibleAnimations":self.animations.keys().filter(|path| self.gif(path).is_some_and(animation::CachedGif::is_visible)).count(),
            "gifPosters":self.entries.values().filter(|entry| matches!(entry, Entry::Ready { gif: Some(_), .. })).count(),
            "pending":self.running+self.queued.len(),"failed":self.entries.values().filter(|e|matches!(e,Entry::Failed{..})).count(),
            "scope":"process CPU cache; decodedBytes is static/poster bitmaps; animationReservedBytes includes bounded working sets and compressed sources; excludes GPU"})
    }
    fn cache_bytes(&self) -> usize { self.bytes + self.animation_bytes.load(Ordering::Relaxed) }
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
    fn remember_failure(&mut self, path: &Path, failure: Failure) {
        let key = Self::path_key(path);
        if let Some((stored,version)) = self.failures.get_mut(&key) {
            if *version == self.generation { *stored = failure; return; }
        }
        while self.failure_order.len() >= MAX_FAILURES {
            if let Some((key,version)) = self.failure_order.pop_front() {
                if self.failures.get(&key).is_some_and(|(_,current)| *current == version) { self.failures.remove(&key); }
            }
        }
        self.failures.insert(key,(failure,self.generation));
        self.failure_order.push_back((key,self.generation));
    }

    pub fn version(&self, path: &Path) -> (u8, u64) {
        if Self::metadata_cost(path) > MAX_METADATA_BYTES { return (2,0); }
        match self.entries.get(path) {
            Some(Entry::Ready { version, .. }) => (1, *version),
            Some(Entry::Failed { version, .. }) => (2, *version),
            Some(_) => (0, 0),
            None => self.failures.get(&Self::path_key(path)).map_or((3,self.generation), |(_,version)| (2,*version)),
        }
    }
    pub fn failure_key(&self, path: &Path) -> Option<&'static str> {
        if Self::metadata_cost(path) > MAX_METADATA_BYTES { return Some(Failure::Budget.message_key()); }
        match self.entries.get(path) { Some(Entry::Failed { reason, .. }) => Some(reason.message_key()), Some(_) => None,
            None => self.failures.get(&Self::path_key(path)).map(|(reason,_)| reason.message_key()) }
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

    /// 仅实际可见绘制调用；尺寸／复制等查询继续使用 image() 的静态首帧。
    pub fn paint_frame(&self, path: &Path, poster: Arc<RenderImage>, bounds: gpui::Bounds<gpui::Pixels>,
        corners: gpui::Corners<gpui::Pixels>, window: &mut gpui::Window, cx: &App) {
        let image = if let Some(Entry::Ready { version, gif: Some(gif), .. }) = self.entries.get(path)
            && window.is_visible() && !crate::ui::popup::reduced_motion(cx)
            && !bounds.intersect(&window.content_mask().bounds).is_empty()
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
                let _ = gpui_windows::paint_animation_frame(poster.id, frame, bounds, corners, window);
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
        self.entries.contains_key(path) || Self::metadata_cost(path) > MAX_METADATA_BYTES || self.failures.contains_key(&Self::path_key(path))
    }

    fn remove(&mut self, path: &Path) -> Option<Entry> {
        let entry = self.entries.remove(path)?;
        if let Some(playback) = self.animations.remove(path) {
            let current = playback.current();
            if !matches!(&entry, Entry::Ready { image, .. } if Arc::ptr_eq(image, &current)) { self.retired_animations.push(current); }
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
        retired.append(&mut self.retired_animations);
        retired
    }
    fn complete_loaded(&mut self, path: PathBuf, request: u64, loaded: Result<Loaded, Failure>) -> Vec<Arc<RenderImage>> {
        if !matches!(self.entries.get(&path), Some(Entry::Loading(current)) if *current == request) { return Vec::new(); }
        let loaded = match loaded { Ok(loaded) => loaded, Err(error) => return self.complete(path, request, Err(error)) };
        let cacheable_gif = loaded.cacheable_gif().is_some();
        let mut retired = self.complete(path.clone(), request, Ok(loaded.bitmap));
        if let Some(Entry::Ready { notice, stamp, gif, .. }) = self.entries.get_mut(&path) {
            *stamp = loaded.stamp;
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
        retired.append(&mut self.retired_animations);
        retired
    }
    fn complete(&mut self, path: PathBuf, request: u64, decoded: Result<Decoded, Failure>) -> Vec<Arc<RenderImage>> {
        if !matches!(self.entries.get(&path), Some(Entry::Loading(current)) if *current == request) { return Vec::new(); }
        let failure = decoded.as_ref().err().copied();
        let retired = self.insert(path.clone(), decoded.ok());
        if let (Some(reason), Some(Entry::Failed { reason: stored, .. })) = (failure, self.entries.get_mut(&path)) { *stored = reason; }
        if let Some(reason) = failure { self.remember_failure(&path, reason); }
        retired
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
        if self.is_pending_or_known(&path) || self.queued.len() + self.animation_queue.borrow().len() >= MAX_QUEUED { return; }
        let cost = Self::metadata_cost(&path);
        if cost > MAX_METADATA_BYTES { return; }
        while self.entries.len() >= MAX_ENTRIES || self.metadata_bytes + cost > MAX_METADATA_BYTES {
            if !self.evict_oldest(retired) { return; }
        }
        self.metadata_bytes += cost;
        self.entries.insert(path.clone(), Entry::Queued);
        self.queued.push_back(path);
    }

    /// 返回已淘汰位图，由调用方同时释放各窗口的 GPU atlas 条目。
    fn insert(&mut self, path: PathBuf, decoded: Option<Decoded>) -> Vec<Arc<RenderImage>> {
        let mut retired = Vec::new();
        if let Some(Entry::Ready { image, .. }) = self.remove(&path) {
            retired.push(image);
        }
        self.clock.set(self.clock.get() + 1);
        self.metadata_bytes += Self::metadata_cost(&path);
        self.generation = self.generation.wrapping_add(1);
        match decoded {
            Some((image, width, height, bytes)) => {
                self.failures.remove(&Self::path_key(&path));
                self.bytes += bytes;
                self.entries.insert(path, Entry::Ready { image, width, height, bytes, used: Cell::new(self.clock.get()), version: self.generation, stamp: None, notice: None, gif: None });
                while self.cache_bytes() > MAX_CACHE_BYTES {
                    if !self.evict_oldest(&mut retired) { break; }
                }
            }
            None => {
                self.remember_failure(&path,Failure::Decode);
                self.entries.insert(path, Entry::Failed { reason: Failure::Decode, used: Cell::new(self.clock.get()), version: self.generation });
            }
        }
        while self.entries.len() > MAX_ENTRIES || self.metadata_bytes > MAX_METADATA_BYTES {
            if !self.evict_oldest(&mut retired) { break; }
        }
        retired.append(&mut self.retired_animations);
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
    let retired = std::mem::take(&mut store.retired_animations);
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
            Some(Entry::Failed { version, reason, .. }) => Some((*version, FileCheck::Failed(*reason))),
            Some(_) => None,
            None => self.failures.get(&Self::path_key(path)).map(|(reason, v)| (*v, FileCheck::Failed(*reason))),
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
    retired.append(&mut cx.global_mut::<ImageStore>().retired_animations);
    for image in retired { cx.drop_image(image, None); }
    start_pending(cx);
}

fn start_pending(cx: &mut App) {
    loop {
        let store = cx.global_mut::<ImageStore>();
        if store.running >= MAX_DECODERS { break; }
        let Some(path) = store.queued.pop_front() else {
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
                    let bytes = loaded.bitmap.3 + loaded.cacheable_gif().map_or(0, gif::Source::encoded_bytes);
                    animation::make_room(bytes, cx);
                }
                let store = cx.global_mut::<ImageStore>();
                store.running -= 1;
                let retired = store.complete_loaded(path, request, decoded);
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
}

pub(crate) fn resume_waiting_animations(cx: &mut App) {
    cx.global::<ImageStore>().animation_scheduler.budget_available();
    start_pending(cx);
}

pub(crate) fn is_http_image(path: &Path) -> bool {
    path.to_str().is_some_and(|p| p.starts_with("http://") || p.starts_with("https://"))
}

pub(crate) fn resolve_source(source: &str, base: Option<&Path>) -> Option<PathBuf> {
    if crate::embedded_images::is_data(source) { return Some(crate::embedded_images::key(source)); }
    if source.contains('\0') { return None; }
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

async fn download(source: &str) -> Result<Vec<u8>, Failure> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("Nomo/", env!("CARGO_PKG_VERSION")))
        .referer(false)
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::limited(3))
        .build().map_err(|_| Failure::Read)?;
    let mut response = client.get(source)
        .header(reqwest::header::ACCEPT, "image/*")
        .send().await.map_err(|_| Failure::Read)?
        .error_for_status().map_err(|_| Failure::Read)?;
    if response.content_length().is_some_and(|length| length > MAX_INPUT_BYTES) { return Err(Failure::Budget); }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Read)? {
        if bytes.len() as u64 + chunk.len() as u64 > MAX_INPUT_BYTES { return Err(Failure::Budget); }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn decode(path: &Path) -> Result<Loaded, Failure> {
    if crate::embedded_images::is_key(path) {
        let data = crate::embedded_images::lookup(path).ok_or(Failure::Missing)?;
        return decode_bytes(data.bytes().map_err(|_| Failure::Decode)?);
    }
    let source = path.to_string_lossy();
    let mut stamp = None;
    let encoded = if source.starts_with("http://") || source.starts_with("https://") {
        tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|_| Failure::Read)?
            .block_on(download(&source))?
    } else if crate::webdav::is_remote(path) {
        let mut bytes = Vec::new();
        crate::webdav::offline::Offline::for_path(path).and_then(|dav| dav.download(path, &mut bytes, MAX_INPUT_BYTES)).map_err(file_failure)?;
        stamp = crate::webdav::offline::local_path(path).ok().and_then(|p| std::fs::metadata(p).ok()).map(FileStamp::from);
        bytes
    } else {
        let file = std::fs::File::open(path).map_err(file_failure)?;
        let meta = file.metadata().map_err(file_failure)?;
        if meta.len() > MAX_INPUT_BYTES { return Err(Failure::Budget); }
        let mut bytes = Vec::new();
        stamp = Some(meta.into());
        file.take(MAX_INPUT_BYTES + 1).read_to_end(&mut bytes).map_err(|_| Failure::Read)?;
        bytes
    };
    let mut loaded = decode_bytes(encoded)?;
    loaded.stamp = stamp;
    Ok(loaded)
}

fn decode_bytes(encoded: Vec<u8>) -> Result<Loaded, Failure> {
    if encoded.len() as u64 > MAX_INPUT_BYTES { return Err(Failure::Budget); }
    if encoded.starts_with(b"GIF87a") || encoded.starts_with(b"GIF89a") {
        return decode_gif(encoded);
    }
    if std::str::from_utf8(&encoded).is_ok_and(|text| text.trim_start_matches('\u{feff}').trim_start().starts_with('<')) {
        return decode_svg(&encoded).map(Loaded::from);
    }
    let mut reader = image::ImageReader::new(Cursor::new(encoded)).with_guessed_format().map_err(|_| Failure::Decode)?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    limits.max_image_width = Some(32_768);
    limits.max_image_height = Some(32_768);
    reader.limits(limits);
    let error = |error| if matches!(error, image::ImageError::Limits(_)) { Failure::Budget } else { Failure::Decode };
    let decoder = reader.into_decoder().map_err(error)?;
    let (width, height) = decoder.dimensions();
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 || pixels > MAX_INPUT_PIXELS || decoder.total_bytes() > MAX_DECODE_BYTES { return Err(Failure::Budget); }
    let image = image::DynamicImage::from_decoder(decoder).map_err(error)?;
    let scale = (MAX_DECODE_WIDTH as f64 / width.max(height) as f64).min((MAX_BITMAP_PIXELS as f64 / pixels as f64).sqrt()).min(1.0);
    let image = if scale < 1.0 { image.resize_exact((width as f64 * scale).floor().max(1.0) as u32, (height as f64 * scale).floor().max(1.0) as u32, FilterType::Triangle) } else { image };
    let mut buffer = image.into_rgba8();
    // GPUI 的图片纹理为 BGRA。
    for pixel in buffer.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let bytes = buffer.len();
    let render = RenderImage::new(vec![Frame::new(buffer)]);
    Ok((Arc::new(render), width, height, bytes).into())
}

fn decode_gif(encoded: Vec<u8>) -> Result<Loaded, Failure> {
    let gif = gif::decode(encoded)?;
    let bytes = gif.first.buffer().len();
    Ok(Loaded { stamp: None, bitmap: (Arc::new(RenderImage::new(vec![gif.first])), gif.width, gif.height, bytes), gif: Some(gif.source) })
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

    fn bitmap() -> Arc<RenderImage> {
        Arc::new(RenderImage::new(vec![Frame::new(image::RgbaImage::new(1, 1))]))
    }

    #[test]
    fn closed_resources_release_textures_and_ignore_late_decode() {
        let mut store = ImageStore::default();
        store.insert("shared".into(), Some((bitmap(), 1, 1, 4)));
        store.insert("closed".into(), Some((bitmap(), 1, 1, 4)));
        store.enqueue("pending".into(), &mut Vec::new());
        store.entries.insert("pending".into(), Entry::Loading(1));
        store.queued.clear();
        store.enqueue("queued".into(), &mut Vec::new());
        assert_eq!(store.retain(|path| path == Path::new("shared")).len(), 1);
        assert!(store.queued.is_empty());
        assert_eq!(store.bytes, 4);
        assert_eq!(store.metadata_bytes, ImageStore::metadata_cost(Path::new("shared")));
        store.complete("pending".into(), 1, Ok((bitmap(), 1, 1, 4)));
        assert!(!store.is_pending_or_known(Path::new("pending")));
        store.enqueue("pending".into(), &mut Vec::new());
        store.entries.insert("pending".into(), Entry::Loading(2));
        store.complete("pending".into(), 1, Err(Failure::Read));
        assert!(matches!(store.entries.get(Path::new("pending")), Some(Entry::Loading(2))));
        store.complete("pending".into(), 2, Ok((bitmap(), 1, 1, 4)));
        assert_eq!(store.bytes, 8);
        assert_eq!(store.retain(|_| false).len(), 2);
        assert_eq!((store.bytes, store.metadata_bytes, store.entries.len()), (0, 0, 0));
    }

    #[test]
    fn cache_eviction_returns_only_lru_texture_and_allows_reload() {
        let mut store = ImageStore::default();
        let images = [bitmap(), bitmap(), bitmap()];
        let bytes = MAX_CACHE_BYTES / 2;
        assert!(store.insert("a".into(), Some((images[0].clone(), 1, 1, bytes))).is_empty());
        assert!(store.insert("b".into(), Some((images[1].clone(), 1, 1, bytes))).is_empty());
        store.image(Path::new("a"));
        let retired = store.insert("c".into(), Some((images[2].clone(), 1, 1, bytes)));
        assert_eq!(retired.len(), 1);
        assert!(Arc::ptr_eq(&retired[0], &images[1]));
        assert!(!store.is_pending_or_known(Path::new("b")));
        assert!(store.image(Path::new("a")).is_some());
        assert_eq!(store.bytes, MAX_CACHE_BYTES);
        let retired = store.insert("b".into(), Some((images[1].clone(), 1, 1, bytes)));
        assert_eq!(retired.len(), 1);
        assert!(store.image(Path::new("b")).is_some());
        assert_eq!(store.bytes, MAX_CACHE_BYTES);
    }

    #[test]
    fn cache_eviction_replacement_and_failure_release_old_texture_once() {
        let mut store = ImageStore::default();
        let old = bitmap();
        let new = bitmap();
        store.insert("a".into(), Some((old.clone(), 1, 1, 4)));
        let retired = store.insert("a".into(), Some((new.clone(), 1, 1, 4)));
        assert_eq!(retired.len(), 1);
        assert!(Arc::ptr_eq(&retired[0], &old));
        assert_eq!(store.bytes, 4);
        let retired = store.insert("a".into(), None);
        assert_eq!(retired.len(), 1);
        assert!(Arc::ptr_eq(&retired[0], &new));
        assert_eq!(store.bytes, 0);
        assert!(store.insert("a".into(), None).is_empty());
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
