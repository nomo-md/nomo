//! 可见绘制驱动的有界播放器。任务只持有资源键和解码状态，不持有文档或视图。
use super::{Entry, ImageStore, gif::{GifStream, Source}};
use gpui::{AnyWindowHandle, App, AsyncApp, ElementId, ImageId, RenderImage, Task, Window};
use image::Frame;
use std::{cell::{Cell, RefCell}, collections::VecDeque, path::Path, rc::Rc, sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}}, time::{Duration, Instant}};

const PREFETCH: usize = 2;
const MAX_WINDOWS: usize = 32;
const RETRY: Duration = Duration::from_millis(20);
#[cfg(windows)]
#[path = "animation_visibility_windows.rs"]
mod visibility;

#[derive(Default)]
pub(super) struct Scheduler {
    scheduled: Cell<bool>,
    waiting_for_budget: Cell<bool>,
    retry_waiting: Cell<bool>,
}

impl Scheduler {
    pub(super) fn budget_available(&self) {
        if self.waiting_for_budget.get() { self.retry_waiting.set(true); }
    }

    fn schedule(&self, cx: &AsyncApp) {
        if self.scheduled.replace(true) { return; }
        cx.spawn(async |cx| {
            cx.update(|cx| {
                cx.global::<ImageStore>().animation_scheduler.scheduled.set(false);
                super::start_pending(cx);
            });
        }).detach();
    }
}

pub(super) fn enqueue(store: &ImageStore, path: &Path, version: u64, cx: &App) -> bool {
    let mut queue = store.animation_queue.borrow_mut();
    if queue.len() + store.queued.len() >= super::MAX_QUEUED { return false; }
    queue.push_back((path.to_owned(), version));
    store.animation_scheduler.schedule(&cx.to_async());
    true
}

pub(super) struct CachedGif {
    source: Source,
    source_bytes: Arc<Reservation>,
    visible: Rc<()>,
    pub queued: Cell<bool>,
}

impl CachedGif {
    pub fn new(source: Source, bytes: Arc<AtomicUsize>) -> Self {
        let source_bytes = Reservation::new(bytes, source.encoded_bytes());
        Self { source, source_bytes, visible: Rc::new(()), queued: Cell::new(false) }
    }

    pub fn is_visible(&self) -> bool { Rc::strong_count(&self.visible) > 1 }

    pub fn observe(&self, store: &ImageStore, image: ImageId, window: &mut Window, cx: &App) {
        window.with_global_id(ElementId::named_usize("gif-visibility", image.0), |id, window| {
            window.with_element_state(id, |visible: Option<VisibleGif>, _| {
                // GPUI 丢弃下一帧未绘制的元素状态，多个窗口或正文/预览各自持有一个引用。
                ((), visible.unwrap_or_else(|| VisibleGif {
                    visible: self.visible.clone(), scheduler: store.animation_scheduler.clone(), cx: cx.to_async(),
                }))
            });
        });
    }
}

struct VisibleGif {
    visible: Rc<()>,
    scheduler: Rc<Scheduler>,
    cx: AsyncApp,
}

impl Drop for VisibleGif {
    fn drop(&mut self) {
        if Rc::strong_count(&self.visible) == 2 && self.scheduler.waiting_for_budget.get() {
            self.scheduler.budget_available();
            self.scheduler.schedule(&self.cx);
        }
    }
}

/// 关闭资源后，在途解码／待回收帧仍持有额度，直到最后一个持有者退出。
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

pub(super) struct Playback {
    state: RefCell<State>,
    reservation: Arc<Reservation>,
    cancelled: Arc<AtomicBool>,
}
struct State {
    stream: Option<GifStream>,
    current: Arc<RenderImage>,
    next: VecDeque<Frame>,
    deadline: Option<Instant>,
    timer: Option<Task<()>>,
    cover_probe: bool,
    windows: Vec<AnyWindowHandle>,
    all_windows: bool,
    queued: bool,
    decoding: bool,
    retiring: bool,
    ended: bool,
}

impl Drop for Playback {
    fn drop(&mut self) { self.cancelled.store(true, Ordering::Relaxed); }
}

impl Playback {
    fn new(bytes: usize, first: Arc<RenderImage>, total: Arc<AtomicUsize>) -> Self {
        Self {
            state: RefCell::new(State { stream: None, current: first, next: VecDeque::new(), deadline: None,
                timer: None, cover_probe: false, windows: Vec::new(), all_windows: false, queued: false, decoding: false, retiring: false, ended: false }),
            reservation: Reservation::new(total, bytes), cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn current(&self) -> Arc<RenderImage> { self.state.borrow().current.clone() }

    fn can_reclaim(&self) -> bool {
        let state = self.state.borrow();
        !state.decoding && !state.retiring
    }

    pub fn image(&self, store: &ImageStore, path: &Path, version: u64, poster: &Arc<RenderImage>, window: &Window, cx: &App) -> Arc<RenderImage> {
        let mut state = self.state.borrow_mut();
        let handle = window.window_handle();
        // 后台状态提示等也可能触发绘制。让遮挡探测负责恢复，避免这些绘制推进解码。
        #[cfg(windows)]
        if state.cover_probe && state.windows.contains(&handle) && !window.is_window_active() {
            return state.current.clone();
        }
        if !state.windows.contains(&handle) {
            if state.windows.len() < MAX_WINDOWS { state.windows.push(handle); } else { state.all_windows = true; }
        }
        let now = Instant::now();
        if state.deadline.is_none() { state.deadline = Some(now + delay(&state.current)); }
        if state.deadline.is_some_and(|deadline| deadline <= now) && !state.retiring {
            if let Some(next) = state.next.pop_front() {
                let previous = std::mem::replace(&mut state.current, Arc::new(RenderImage::new(vec![next])));
                #[cfg(feature = "automation")]
                store.animation_frames.set(store.animation_frames.get().wrapping_add(1));
                state.deadline = Some(now + delay(&state.current));
                if !Arc::ptr_eq(&previous, poster) {
                    state.retiring = true;
                    let path = path.to_owned();
                    let reservation = self.reservation.clone();
                    // 在本次绘制退出后清理所有窗口，不能只释放 CPU Arc 或在 paint 中改 atlas。
                    cx.spawn(async move |cx| {
                        cx.update(|cx| {
                            cx.drop_image(previous, None);
                            drop(reservation);
                            let store = cx.global::<ImageStore>();
                            if store.version(&path) == (1, version) {
                                if let Some(playback) = store.animations.get(&path) { playback.state.borrow_mut().retiring = false; }
                            }
                            if store.animation_scheduler.waiting_for_budget.get()
                                && !store.gif(&path).is_some_and(CachedGif::is_visible)
                            {
                                store.animation_scheduler.budget_available();
                                super::start_pending(cx);
                            }
                        });
                    }).detach();
                }
            }
        }
        if !state.ended && !state.decoding && !state.queued && state.next.len() < PREFETCH
            && enqueue(store, path, version, cx)
        {
            state.queued = true;
        }
        // 定时器只唤醒一次绘制。若图片已离开视口，新的 paint 不会到这里，也不会续订。
        // 到期还没解出下一帧时等待任务完成唤醒，避免在慢解码期间轮询刷新。
        let deadline = state.deadline.unwrap();
        let waiting = state.next.is_empty() && (state.decoding || state.queued);
        if (state.timer.is_none() || state.cover_probe) && (!state.ended || !state.next.is_empty()) && (deadline > now || !waiting) {
            let wait = if deadline > now { deadline - now } else { RETRY };
            state.cover_probe = false;
            state.timer = Some(wake_after(path, version, wait, cx));
        }
        state.current.clone()
    }
}

fn delay(image: &RenderImage) -> Duration {
    let (n, d) = image.delay(0).numer_denom_ms();
    Duration::from_millis((u64::from(n) / u64::from(d.max(1))).max(20))
}

fn wake_after(path: &Path, version: u64, wait: Duration, cx: &App) -> Task<()> {
    let path = path.to_owned();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(wait).await;
        cx.update(|cx| wake(&path, version, cx));
    })
}

fn wake(path: &Path, version: u64, cx: &mut App) {
    let store = cx.global::<ImageStore>();
    if store.version(path) != (1, version) { return; }
    let Some(playback) = store.animations.get(path) else { return; };
    let (windows, all_windows) = {
        let mut state = playback.state.borrow_mut();
        state.timer = None;
        state.cover_probe = false;
        (std::mem::take(&mut state.windows), std::mem::take(&mut state.all_windows))
    };
    let windows = if all_windows { cx.windows() } else { windows };
    if crate::ui::popup::reduced_motion(cx) { return; }
    #[cfg(windows)]
    let mut covered = Vec::new();
    for handle in windows {
        let _ = handle.update(cx, |_, window, _| {
            if !window.is_visible() { return; }
            #[cfg(windows)]
            if visibility::fully_covered(window) {
                covered.push(handle);
                return;
            }
            window.refresh();
        });
    }
    // 别的窗口移开时，Nomo 可能仍未获得焦点。沿用本动图唯一的计时器来恢复，
    // 等待期间不解码、不请求绘制，窗口关闭或图片淘汰后结束。
    #[cfg(windows)]
    if !covered.is_empty() && let Some(playback) = cx.global::<ImageStore>().animations.get(path) {
        let mut state = playback.state.borrow_mut();
        state.all_windows = covered.len() > MAX_WINDOWS;
        covered.truncate(MAX_WINDOWS);
        state.windows = covered;
        state.cover_probe = true;
        state.timer = Some(wake_after(path, version, Duration::from_millis(300), cx));
    }
}

pub(super) fn make_room(bytes: usize, cx: &mut App) -> bool {
    loop {
        let store = cx.global_mut::<ImageStore>();
        if store.cache_bytes() + bytes <= super::MAX_CACHE_BYTES { return true; }
        let path = store.animations.iter().filter_map(|(path, playback)| {
            let Entry::Ready { used, gif: Some(gif), .. } = store.entries.get(path)? else { return None; };
            (!gif.is_visible() && playback.can_reclaim()).then(|| (path.clone(), used.get()))
        }).min_by_key(|(_, used)| *used).map(|(path, _)| path);
        let Some(path) = path else { return false; };
        let playback = store.animations.remove(&path).unwrap();
        // 已排队的预读请求仍可在滚回后用于重新启动，避免再提交同一路径。
        store.gif(&path).unwrap().queued.set(playback.state.borrow().queued);
        let current = playback.current();
        if !matches!(store.entries.get(&path), Some(Entry::Ready { image, .. }) if Arc::ptr_eq(image, &current)) {
            cx.drop_image(current, None);
        }
        // 总额度在画布、预读帧及当前纹理一起释放之后才可再次申请。
        drop(playback);
    }
}

/// 与首次图片解码共用 MAX_DECODERS，不为每张 GIF 启动常驻线程。
pub(super) fn start_pending(cx: &mut App) -> bool {
    let reduced = crate::ui::popup::reduced_motion(cx);
    let store = cx.global::<ImageStore>();
    let queued = store.animation_queue.borrow().len();
    store.animation_scheduler.waiting_for_budget.set(!store.waiting_animations.is_empty());
    let waiting = if store.animation_scheduler.retry_waiting.replace(false) {
        store.waiting_animations.len()
    } else {
        0
    };
    for index in 0..queued + waiting {
        let store = cx.global_mut::<ImageStore>();
        let request = if index < queued {
            store.animation_queue.get_mut().pop_front()
        } else {
            store.waiting_animations.pop_front()
        };
        store.animation_scheduler.waiting_for_budget.set(!store.waiting_animations.is_empty());
        let Some((path, version)) = request else { continue; };
        if store.version(&path) != (1, version) { continue; }
        let Some(gif) = store.gif(&path) else { continue; };
        gif.queued.set(false);
        if let Some(playback) = store.animations.get(&path) { playback.state.borrow_mut().queued = false; }
        if reduced || !gif.is_visible() { continue; }
        let starting = !store.animations.contains_key(&path);
        let bytes = gif.source.playback_bytes();
        if starting && !make_room(bytes, cx) {
            let store = cx.global_mut::<ImageStore>();
            store.gif(&path).unwrap().queued.set(true);
            store.waiting_animations.push_back((path, version));
            store.animation_scheduler.waiting_for_budget.set(true);
            continue;
        }

        let store = cx.global_mut::<ImageStore>();
        let Some(Entry::Ready { image, gif: Some(gif), .. }) = store.entries.get(&path) else { continue; };
        let source = starting.then(|| gif.source.clone());
        let source_bytes = gif.source_bytes.clone();
        // 首帧和压缩源已计入共享缓存。先登记其余工作集，再启动会创建画布的任务。
        if starting {
            store.animations.insert(path.clone(), Playback::new(bytes, image.clone(), store.animation_bytes.clone()));
        }
        let playback = &store.animations[&path];
        let (stream, count, cancelled, reservation) = {
            let mut state = playback.state.borrow_mut();
            if state.decoding || state.ended { continue; }
            let stream = state.stream.take();
            state.decoding = true;
            (stream, PREFETCH.saturating_sub(state.next.len()), playback.cancelled.clone(), playback.reservation.clone())
        };
        if waiting > 0 && index + 1 < queued + waiting {
            store.animation_scheduler.retry_waiting.set(true);
        }
        store.running += 1;
        let task = cx.background_executor().spawn(async move {
            if cancelled.load(Ordering::Relaxed) { return None; }
            let mut stream = match source {
                Some(source) => match source.start() {
                    Ok(stream) => stream,
                    Err(error) => return Some(Err(error)),
                },
                None => stream.expect("continuing playback must have a stream"),
            };
            let mut frames = VecDeque::new();
            let mut ended = false;
            for _ in 0..count {
                if cancelled.load(Ordering::Relaxed) { return None; }
                match stream.next_frame() {
                    Ok(Some(frame)) => frames.push_back(frame),
                    Ok(None) => { ended = true; break; },
                    Err(error) => return Some(Err(error)),
                }
            }
            if cancelled.load(Ordering::Relaxed) { return None; }
            Some(Ok(((!ended).then_some(stream), frames, ended)))
        });
        cx.spawn(async move |cx| {
            let decoded = task.await;
            cx.update(|cx| {
                let store = cx.global_mut::<ImageStore>();
                store.running -= 1;
                let mut retired = None;
                let mut refresh = false;
                if store.version(&path) == (1, version) {
                    if let (Some(playback), Some(decoded)) = (store.animations.get(&path), decoded) {
                        match decoded {
                            Ok((stream, frames, ended)) => {
                                let mut state = playback.state.borrow_mut();
                                state.stream = stream;
                                state.next.extend(frames);
                                state.decoding = false;
                                state.ended = ended;
                                refresh = state.deadline.is_some_and(|deadline| deadline <= Instant::now());
                                if ended && state.next.is_empty() && matches!(store.entries.get(&path), Some(Entry::Ready { image, .. }) if Arc::ptr_eq(image, &state.current)) {
                                    retired = Some(state.current.clone());
                                }
                            },
                            Err(reason) => {
                                // 保留可解码首帧和原因，不能因后续坏帧将整图替换成失败占位。
                                retired = Some(playback.current());
                                if let Some(Entry::Ready { notice, .. }) = store.entries.get_mut(&path) { *notice = Some(reason); }
                                refresh = true;
                            },
                        }
                    }
                }
                if refresh { wake(&path, version, cx); }
                if let Some(image) = retired {
                    let store = cx.global_mut::<ImageStore>();
                    store.animations.remove(&path);
                    if let Some(Entry::Ready { gif, .. }) = store.entries.get_mut(&path) { *gif = None; }
                    let poster = store.image(&path);
                    if !poster.is_some_and(|poster| Arc::ptr_eq(&poster, &image)) { cx.drop_image(image, None); }
                }
                drop(reservation);
                drop(source_bytes);
                let store = cx.global::<ImageStore>();
                if !store.gif(&path).is_some_and(CachedGif::is_visible) {
                    store.animation_scheduler.budget_available();
                }
                if starting { cx.refresh_windows(); }
                super::start_pending(cx);
            });
        }).detach();
        return true;
    }
    false
}
