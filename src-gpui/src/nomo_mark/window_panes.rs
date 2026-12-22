//! 同一会话的窗口化视图。双栏各自调度片段；事务和历史仍只有 DocumentHost 一个入口。
use super::*;
use crate::nomo_mark::line_numbers;
use crate::settings::{EditorMode, Settings};
use gpui::{Edges, Pixels};
use std::{sync::atomic::{AtomicU64, Ordering}, time::{Duration, Instant}};

fn mini_paper_gutter(width: f32) -> f32 { (width * 0.05).clamp(18.0, 30.0) }

fn paper_bottom_padding(padding: Edges<Pixels>, body_height: Pixels, viewport_height: Pixels) -> Pixels {
    if padding.top + body_height + padding.bottom >= viewport_height {
        padding.bottom.max(viewport_height * 0.5)
    } else {
        padding.bottom
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum OutlineLayout {
    Visible { shift_fraction: f32 },
    Hidden,
    ManualOverlay,
}

impl OutlineLayout {
    pub(crate) const RIGHT_INSET: f32 = 16.0;
    pub(super) const CENTERED: Self = Self::Visible { shift_fraction: 0.0 };

    pub(super) fn with_manual_open(self, open: bool) -> Self {
        if open { Self::ManualOverlay } else if self == Self::ManualOverlay { Self::Hidden } else { self }
    }

    fn for_area(self, width: f32, percent: f32, split: bool, outline_width: f32) -> Self {
        // 留白不足时保留当前浮层，留白充足时恢复正文避让。
        let when_narrow = if self == Self::ManualOverlay { Self::ManualOverlay } else { Self::Hidden };
        if split { return if width > 900.0 { Self::CENTERED } else { when_narrow }; }
        let right_margin = (width - width * percent) / 2.0;
        let missing = outline_width + Self::RIGHT_INSET + 12.0 - right_margin;
        let max_shift = (width * 0.03).min(48.0);
        // 恢复正文避让时多等 8px 余量，避免在临界宽度反复切换。
        let threshold = if matches!(self, Self::Visible { .. }) { max_shift } else { (max_shift - 8.0).max(0.0) };
        if missing > threshold { when_narrow } else { Self::Visible { shift_fraction: missing.max(0.0) / width } }
    }
}

#[test]
fn outline_content_column_preserves_percentage_and_outline_clearance() {
    use OutlineLayout::{Hidden, ManualOverlay, Visible};
    let initial = OutlineLayout::CENTERED;
    let panel = 220.0;
    for width in [420.0, 900.0, 1000.0, 1200.0, 1600.0, 4000.0] {
        for percent in 30..=100 {
            let fraction = percent as f32 / 100.0;
            let margin = (width - width * fraction) / 2.0;
            let max_shift = (width * 0.03_f32).min(48.0);
            match initial.for_area(width, fraction, false, panel) {
                Visible { shift_fraction } => {
                    let text_shift = width * shift_fraction;
                    assert!(text_shift <= max_shift + 0.01 && margin >= text_shift);
                    assert!((margin + text_shift) >= 248.0 - 0.01);
                }
                Hidden => assert!(margin + max_shift < 248.0),
                ManualOverlay => panic!("自动布局不能自行打开浮层"),
            }
        }
    }
    assert_eq!(initial.for_area(1200.0, 0.60, false, panel), Visible { shift_fraction: 8.0 / 1200.0 });
    let hidden = initial.for_area(1200.0, 0.75, false, panel);
    assert_eq!(hidden, Hidden);
    assert_eq!(initial.for_area(1600.0, 0.75, false, panel), Visible { shift_fraction: 48.0 / 1600.0 });
    assert_eq!(hidden.for_area(1600.0, 0.75, false, panel), Hidden);
    assert_eq!(hidden.for_area(1600.0, 0.74, false, panel), Visible { shift_fraction: 40.0 / 1600.0 });
    let manual = hidden.with_manual_open(true);
    assert_eq!(manual.for_area(1200.0, 0.90, false, panel), ManualOverlay);
    assert_eq!(manual.for_area(800.0, 0.60, true, panel), ManualOverlay);
    assert_eq!(manual.with_manual_open(false).for_area(1200.0, 0.90, false, panel), Hidden);
    let automatic = manual.for_area(1600.0, 0.60, false, panel);
    assert_eq!(automatic, initial);
    assert_eq!(automatic.for_area(1200.0, 0.90, false, panel), Hidden);
}

#[derive(Clone, Copy)]
enum ReadingEdge { Top, Bottom }
#[derive(Clone, Copy)]
struct OutlineScrollMotion { from: gpui::Pixels, previous: gpui::Pixels, started: Instant, duration: Duration }
// 只保存尚未显示的位移。图片测量等操作修正视口时，余程自然从新位置继续。
struct WheelScroll {
    remaining: gpui::Pixels,
    last_frame: Instant,
    deadline: Instant,
}

const WHEEL_EASE_DURATION: Duration = Duration::from_millis(80);

#[derive(Clone, Copy)]
pub(super) struct ReadingAnchor { byte: u64, fraction: f32, revision: Option<u64>, view_only: bool, edge: Option<ReadingEdge>, motion: Option<OutlineScrollMotion> }

impl ReadingAnchor {
    pub(super) fn at_drop(byte: u64, fraction: f32, revision: u64) -> Self {
        Self { byte, fraction, revision: Some(revision), view_only: false, edge: None, motion: None }
    }

    fn belongs_to(self, id: &WindowIdentity, total: u64) -> bool {
        // 连续撤销时旧修订可能仍在显示。交界处的光标归后一片段，文末除外。
        self.revision.is_none_or(|rev| rev == id.revision) && id.from_byte <= self.byte
            && (self.byte < id.to_byte || self.byte == total && self.byte == id.to_byte)
    }
}

// 只比较历史切换前后已加载的同起点片段，不读取全文或保留历史视图。
fn history_anchor(
    before: &str, after: &DocumentWindow, (old_total, new_total): (u64, u64), head: u64,
    edge: Option<ReadingAnchor>, visible_fraction: impl Fn(u64) -> Option<f32>,
    sample: impl Fn(f32) -> Option<u64>,
) -> Option<ReadingAnchor> {
    let base = after.from_byte;
    let restored = usize::try_from(head.checked_sub(base)?).ok()?;
    let text = after.text.as_str();
    if !text.is_char_boundary(restored) { return None; }
    let mut prefix = before.bytes().zip(text.bytes()).take_while(|(a, b)| a == b).count();
    while !before.is_char_boundary(prefix) || !text.is_char_boundary(prefix) { prefix -= 1; }
    let mut suffix = before.as_bytes()[prefix..].iter().rev().zip(text.as_bytes()[prefix..].iter().rev())
        .take_while(|(a, b)| a == b).count();
    while !before.is_char_boundary(before.len() - suffix) || !text.is_char_boundary(text.len() - suffix) { suffix -= 1; }
    let target = if restored <= prefix { restored }
        else if restored >= text.len() - suffix { before.len() - (text.len() - restored) }
        else { prefix };
    // 屏外修改仍导航到历史选区，不能用阅读位置把修改藏起来。
    let target_fraction = visible_fraction(base + target as u64)?;
    let revision = Some(after.revision);
    let at = |byte, fraction| ReadingAnchor { byte, fraction, revision, view_only: false, edge: None, motion: None };
    // 短文档重做多段输入时原文首仍可见，固定它会让新的文末光标落到屏外。
    if head > old_total && head == new_total && !matches!(edge.and_then(|a| a.edge), Some(ReadingEdge::Bottom)) {
        return Some(at(head, target_fraction));
    }
    if let Some(mut anchor) = edge {
        if matches!(anchor.edge, Some(ReadingEdge::Bottom)) { anchor.byte = new_total; }
        anchor.revision = revision;
        return Some(anchor);
    }

    // 优先固定上方未变化的可见文字，避免恢复公式等对象高度时带动整页。
    for fraction in [0.0, 0.08, 0.3] {
        let Some(byte) = sample(fraction) else { continue; };
        let Some(local) = byte.checked_sub(base).map(|v| v as usize) else { continue; };
        if local > before.len() { continue; }
        let mapped = if local <= prefix { byte }
            else if fraction == 0.3 && local >= before.len() - suffix
                && text.len() as i128 - before.len() as i128 == new_total as i128 - old_total as i128 {
                base + (text.len() - (before.len() - local)) as u64
            } else { continue; };
        if let Some(y) = visible_fraction(byte) { return Some(at(mapped, y)); }
    }
    // 取样处为裁切的图片、空白或邻窗时，沿用已确认可见的编辑行高度。
    (head < after.to_byte || head == new_total).then(|| at(head, target_fraction))
}

#[cfg(test)]
mod history_tests {
    use super::*;

    fn window(text: &str) -> DocumentWindow {
        DocumentWindow {
            document_id: "history".into(), revision: 4, from_byte: 899_900, to_byte: 899_900 + text.len() as u64,
            text: text.into(), inline_templates: Vec::new(),
        }
    }

    #[test]
    fn history_keeps_visible_last_line_below_image_on_undo_and_redo() {
        for (old, new) in [("图\n末行。1", "图\n末行。"), ("图\n末行。", "图\n末行。1")] {
            let after = window(new);
            let end = after.from_byte + old.len() as u64;
            let point = after.from_byte + old.len().min(new.len()) as u64;
            for sample in [None, Some(after.from_byte - 1), Some(after.from_byte)] {
                // 采样点分别为空白、邻窗和顶边被裁掉的图片，只有修改行可见。
                let anchor = history_anchor(old, &after, (end, after.to_byte), after.to_byte, None,
                    |byte| (byte == point).then_some(0.53), |_| sample).unwrap();
                assert_eq!((anchor.byte, anchor.fraction, anchor.revision), (after.to_byte, 0.53, Some(4)));
                let mut id = WindowIdentity::from_window(&after, "current", 0);
                assert!(anchor.belongs_to(&id, after.to_byte));
                assert!(!anchor.belongs_to(&id, after.to_byte + 1));
                id.revision -= 1;
                assert!(!anchor.belongs_to(&id, after.to_byte));
            }
        }
    }

    #[test]
    fn history_reveals_extended_end_when_redo_outgrows_short_document() {
        let mut after = window(&format!("甲{}", "\n\n恢复的段落".repeat(40)));
        after.from_byte = 0;
        after.to_byte = after.text.len() as u64;
        let base = after.from_byte;
        let old_end = base + "甲".len() as u64;
        let top = ReadingAnchor { byte: 0, fraction: 0.0, revision: None, view_only: false,
            edge: Some(ReadingEdge::Top), motion: None };
        let anchor = history_anchor("甲", &after, (old_end, after.to_byte), after.to_byte, Some(top),
            |byte| (byte == old_end).then_some(0.05), |_| Some(base)).unwrap();
        assert!(anchor.edge.is_none());
        assert_eq!((anchor.byte, anchor.fraction), (after.to_byte, 0.05));
    }

    #[test]
    fn history_prefers_stable_text_but_reveals_offscreen_changes() {
        let after = window("标题\n正文");
        let base = after.from_byte;
        let old = "标题\n正文1";
        let totals = (after.to_byte + 1, after.to_byte);
        let sample = |_| Some(base);
        let anchor = history_anchor(old, &after, totals, after.to_byte, None,
            |byte| Some(if byte == base { 0.08 } else { 0.62 }), sample).unwrap();
        assert_eq!((anchor.byte, anchor.fraction), (base, 0.08));
        assert!(history_anchor(old, &after, totals, after.to_byte, None,
            |byte| (byte == base).then_some(0.08), sample).is_none());
        let edge = ReadingAnchor { byte: totals.0, fraction: 1.0, revision: None, view_only: false,
            edge: Some(ReadingEdge::Bottom), motion: None };
        let anchor = history_anchor(old, &after, totals, after.to_byte, Some(edge), |_| Some(0.48), sample).unwrap();
        assert!(matches!(anchor.edge, Some(ReadingEdge::Bottom)));
        assert_eq!(anchor.byte, totals.1);
    }
}

const SCROLLBAR_EDGE_WIDTH: f32 = 20.0;
const SCROLLBAR_IDLE: Duration = Duration::from_millis(900);

#[derive(Default)]
struct ScrollbarActivity {
    last_offset: Option<gpui::Pixels>,
    visible_until: Option<Instant>,
    hide_timer: Option<gpui::Task<()>>,
}

pub(super) struct Pane {
    pub id: u64,
    pub control: Entity<NomoMark>,
    pub mode: ViewMode,
    /// 所属编辑器组；0 表示没有分组。
    pub group: u64,
    /// 所在组是左右拆分出的窄栏，按窄纸面排版。
    compact: bool,
    pub viewport: viewport_ui::Viewport,
    pub scroll: gpui::ScrollHandle,
    pub(super) review_hover: super::super::view::ReviewHover,
    wheel_scroll: Option<WheelScroll>,
    pub(super) scrollbar_drag: Option<f32>,
    scrollbar_activity: ScrollbarActivity,
    pub reveal_selection: bool,
    pub stale: bool,
    pub load_error: Option<String>,
    reading_restore: Option<ReadingAnchor>,
    pub(super) last_visible_position: Option<(u64, f32)>,
    sync_requested: bool,
    // 只在模式切换首帧使用，完成 prepaint 后释放。
    layout_width: Option<f32>,
}
impl Pane {
    pub fn new(control: Entity<NomoMark>, subscription: Subscription, mode: ViewMode) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self { id:NEXT.fetch_add(1,Ordering::Relaxed), control:control.clone(), mode,
            viewport:viewport_ui::Viewport::new(control,subscription), scroll:gpui::ScrollHandle::new(), wheel_scroll:None,
            review_hover: Default::default(), group:0, compact:false,
            scrollbar_drag:None, scrollbar_activity:ScrollbarActivity::default(), reveal_selection:false, stale:false, load_error:None, reading_restore:None, last_visible_position:None, sync_requested:false, layout_width:None }
    }

    fn advance_wheel(&mut self, now: Instant) {
        let Some(motion) = &mut self.wheel_scroll else { return; };
        // 预量布局已应用本帧的高度修正。继续滚动后，旧的阅读位置不能再把视口拉回去。
        if self.reading_restore.is_some_and(|anchor| anchor.view_only) { self.reading_restore = None; }
        let offset = self.scroll.offset();
        let target = (offset.y + motion.remaining).clamp(-self.scroll.max_offset().y, px(0.0));
        // 三次减速让位移集中在前几帧；按剩余时间比例推进，同向续滚时也能衔接上一帧。
        let left = motion.deadline.saturating_duration_since(now).as_secs_f32();
        let interval = (motion.deadline - motion.last_frame).as_secs_f32();
        let fraction = (left / interval).clamp(0.0, 1.0);
        let next = target - (target - offset.y) * fraction.powi(3);
        self.scroll.set_offset(gpui::point(offset.x, next));
        if next == target {
            self.wheel_scroll = None;
        } else {
            motion.remaining = target - next;
            motion.last_frame = now;
        }
    }

    fn recently_scrolled(&mut self, offset: gpui::Pixels, cx: &mut Context<DocumentHost>) -> bool {
        let activity = &mut self.scrollbar_activity;
        let now = Instant::now();
        if activity.last_offset.replace(offset).is_some_and(|previous| previous != offset) {
            activity.visible_until = Some(now + SCROLLBAR_IDLE);
        }
        let Some(delay) = activity.visible_until.and_then(|end| end.checked_duration_since(now)) else { return false; };
        // 连续滚动只延后截止时间。到期重绘时如果又滚过，再等待余下的时间。
        if activity.hide_timer.is_none() {
            let id = self.id;
            activity.hide_timer = Some(cx.spawn(async move |host, cx| {
                cx.background_executor().timer(delay).await;
                let _ = host.update(cx, |host, cx| {
                    if let Some(pane) = host.panes.iter_mut().find(|pane| pane.id == id) {
                        pane.scrollbar_activity.hide_timer = None;
                        cx.notify();
                    }
                });
            }));
        }
        true
    }

    pub(super) fn clear_scrollbar(&mut self) {
        self.scrollbar_drag = None;
        self.scrollbar_activity = ScrollbarActivity::default();
    }

    fn measured_bottom_padding(&self, padding: Edges<Pixels>) -> Pixels {
        // 滚动容器唯一的子元素是正文，自然高度不含纸面留白。
        let body_height = self.scroll.bounds_for_item(0).map_or(px(0.0), |body| body.size.height);
        paper_bottom_padding(padding, body_height, self.scroll.bounds().size.height)
    }
}

impl DocumentHost {
    pub(super) fn pane_for(&self, view: &Entity<NomoMark>) -> Option<usize> {
        self.panes.iter().position(|pane|pane.viewport.mounts.iter().any(|mount|mount.view==*view))
    }
    pub(super) fn pane_request_current(&self, pane:usize, id:u64, generation:u64) -> bool {
        !self.closed && !self.hidden && self.panes.get(pane).is_some_and(|p|p.id==id && p.viewport.generation==generation)
    }
    pub(super) fn update_resident_cost(&self, cx:&Context<Self>) {
        for pane in 0..self.panes.len() { self.update_pane_cost(pane,cx); }
    }
    pub(super) fn pause_viewport(&mut self, cx:&Context<Self>) {
        for pane in 0..self.panes.len() { self.pause_pane(pane,cx); }
    }
    pub(super) fn schedule_viewport(&mut self, ms:u64, cx:&mut Context<Self>) {
        for pane in 0..self.panes.len() { self.schedule_pane(pane,ms,cx); }
    }
    pub(super) fn reset_viewport(&mut self, cx:&mut Context<Self>) {
        self.panes[self.active_pane].control=self.control.clone();
        self.reset_pane(self.active_pane,cx);
    }
    pub(super) fn viewport_height(&mut self, view:&Entity<NomoMark>, stamp:&LayoutStamp, height:f32, cx:&mut Context<Self>) {
        if let Some(pane)=self.pane_for(view) {self.pane_height(pane,view,stamp,height,cx);}
    }
    pub(super) fn viewport_edited(&mut self, edits:&[SourceEdit], cx:&mut Context<Self>) {
        self.pane_edited(self.active_pane,edits,cx);
        self.request_pane_sync(self.active_pane);
        for (index,pane) in self.panes.iter_mut().enumerate() {
            if index==self.active_pane {continue;}
            if let Some(anchor)=&mut pane.reading_restore {
                let original=anchor.byte;
                let mut delta=0i128;
                for edit in edits {
                    if original<edit.from_byte {continue;}
                    if original<=edit.to_byte {
                        anchor.byte=(edit.from_byte as i128+delta+edit.inserted_text.len() as i128).max(0) as u64;
                        break;
                    }
                    delta+=edit.inserted_text.len() as i128-(edit.to_byte-edit.from_byte) as i128;
                    anchor.byte=(original as i128+delta).max(0) as u64;
                }
            }
        }
    }
    pub(super) fn sync_selection(&mut self, cx:&mut Context<Self>) {
        // 用户选择比尚未完成的滚动跟随更新；同修订号不能说明旧选择仍有效。
        self.cancel_pane_follow(self.active_pane,cx);
        self.request_pane_sync(self.active_pane);
        self.panes[self.active_pane].reading_restore=None;
        self.sync_selection_projections(cx);
    }
    pub(super) fn sync_selection_projections(&self, cx: &mut Context<Self>) {
        // 活动控件持有唯一可编辑的全文选区。只处理已挂载片段，不能跳过一整栏。
        let selection = self.selection(cx);
        for pane in &self.panes {
            if pane.stale { continue; }
            for mount in &pane.viewport.mounts {
                if mount.view == self.control { continue; }
                let local = &mount.view.read(cx).host;
                if local.selection == selection { continue; }
                if mount.view != pane.control
                    && local.selection.highlight_in(&local.parsed.identity) == selection.highlight_in(&local.parsed.identity)
                { continue; }
                mount.view.update(cx, |view, cx| {
                    if mount.view == pane.control {
                        view.restore_selection(selection, cx);
                    } else {
                        view.mirror_selection(selection, cx);
                    }
                });
            }
        }
    }
    pub(super) fn cancel_pane_follow(&mut self,pane:usize,cx:&mut Context<Self>) {
        self.panes[pane].wheel_scroll = None;
        if self.panes[pane].reading_restore.is_some() {
            self.pause_pane(pane,cx);
            self.panes[pane].reading_restore=None;
            self.schedule_pane(pane,16,cx);
        }
    }
    pub(super) fn cancel_pane_animation(&mut self, pane:usize) {
        self.panes[pane].wheel_scroll = None;
        if self.panes[pane].reading_restore.is_some_and(|anchor| anchor.motion.is_some()) {
            self.panes[pane].reading_restore=None;
        }
    }
    pub(super) fn animated_outline_byte(&self, pane:usize) -> Option<u64> {
        self.panes[pane].reading_restore.filter(|anchor| anchor.motion.is_some()).map(|anchor| anchor.byte)
    }
    pub(super) fn cancel_outline_navigation(&mut self, cx:&mut Context<Self>) {
        for pane in 0..self.panes.len() {
            if self.panes[pane].reading_restore.is_some_and(|anchor| anchor.revision.is_some()) {
                self.cancel_pane_follow(pane, cx);
            }
        }
    }
    pub(super) fn request_pane_sync(&mut self, source:usize) {
        // 同一帧内两栏都收到用户输入时，以最后的真实意图为准，防止互相回送旧锚点。
        for (index,pane) in self.panes.iter_mut().enumerate() {
            pane.sync_requested = index == source;
            if index != source { pane.wheel_scroll = None; }
        }
    }

    fn manual_pane_scroll(&mut self, pane: usize, vertical: bool, cx: &mut Context<Self>) {
        if vertical { self.outline_follow_reading(self.panes[pane].id); }
        self.cancel_pane_follow(pane, cx);
        self.panes[pane].reveal_selection = false;
        self.request_pane_sync(pane);
        self.schedule_pane(pane, 16, cx);
        cx.notify();
    }

    fn smooth_wheel(&mut self, pane: usize, delta: gpui::Pixels, cx: &mut Context<Self>) -> bool {
        let interaction = &self.control.read(cx).host.interaction;
        if self.navigating || self.split_dragging || self.panes[pane].scrollbar_drag.is_some()
            || interaction.composing || interaction.draft || interaction.dragging || crate::ui::popup::reduced_motion(cx) {
            return false;
        }
        let pending = self.panes[pane].wheel_scroll.take();
        self.manual_pane_scroll(pane, true, cx);
        let state = &mut self.panes[pane];
        let now = Instant::now();
        let same_direction = pending.filter(|motion| (motion.remaining > px(0.0)) == (delta > px(0.0)));
        let offset = state.scroll.offset().y;
        let distance = same_direction.as_ref().map_or(delta, |motion| motion.remaining + delta);
        let target = (offset + distance).clamp(-state.scroll.max_offset().y, px(0.0));
        if target != offset {
            state.wheel_scroll = Some(WheelScroll {
                remaining: target - offset,
                last_frame: same_direction.map_or(now, |motion| motion.last_frame),
                deadline: now + WHEEL_EASE_DURATION,
            });
        }
        true
    }
    pub(crate) fn workspace_reading_position(&self, cx: &gpui::App) -> Option<(u64, f32)> {
        self.panes[self.active_pane].reading_restore.or_else(|| self.reading_anchor(self.active_pane, cx))
            .map(|anchor| (anchor.byte, anchor.fraction))
            .or(self.panes[self.active_pane].last_visible_position)
    }
    pub(crate) fn restore_workspace_position(&mut self, byte:u64, fraction:f32, mut selection:DocumentSelection, cx:&mut Context<Self>) {
        selection.anchor_byte=selection.anchor_byte.min(self.total_bytes);
        selection.head_byte=selection.head_byte.min(self.total_bytes);
        self.control.update(cx,|view,cx|view.restore_session_selection(selection,cx));
        self.sync_selection_projections(cx);
        self.restore_file_viewport(byte.min(self.total_bytes), fraction.clamp(0.0, 1.0), cx);
    }
    /// 普通打开时光标已随首个窗口装载；双栏从同一行开始显示。
    pub(crate) fn restore_file_viewport(&mut self, byte: u64, fraction: f32, cx: &mut Context<Self>) {
        let edge = if byte == 0 && fraction == 0.0 { Some(ReadingEdge::Top) }
            else if byte == self.total_bytes && fraction == 1.0 { Some(ReadingEdge::Bottom) }
            else { None };
        let anchor = ReadingAnchor { byte, fraction, revision: None, view_only: false, edge, motion: None };
        for pane in &mut self.panes {
            pane.reveal_selection = false;
            pane.reading_restore = Some(anchor);
        }
        self.schedule_viewport(16, cx);
    }
    fn reading_edge(&self, pane:usize, cx:&gpui::App) -> Option<ReadingAnchor> {
        // 位于真正的文首/文末时跟随边缘，不能用中部锚点把尾行挤出视口。
        if self.panes[pane].scroll.offset().y>=px(-0.5) && self.visible_source_bounds(pane,0,cx).is_some() {
            return Some(ReadingAnchor {byte:0,fraction:0.0,revision:None,view_only:false,edge:Some(ReadingEdge::Top),motion:None});
        }
        let scroll = &self.panes[pane].scroll;
        if -scroll.offset().y >= scroll.max_offset().y - px(0.5) && self.visible_source_bounds(pane,self.total_bytes,cx).is_some() {
            return Some(ReadingAnchor {byte:self.total_bytes,fraction:1.0,revision:None,view_only:false,edge:Some(ReadingEdge::Bottom),motion:None});
        }
        None
    }
    fn reading_anchor(&self, pane:usize, cx:&gpui::App) -> Option<ReadingAnchor> {
        let bounds=self.panes[pane].scroll.bounds();
        let height=f32::from(bounds.size.height);
        if height<=0.0 {return None;}
        if let Some(edge) = self.reading_edge(pane, cx) { return Some(edge); }
        let y=f32::from(bounds.origin.y)+height*0.3;
        self.panes[pane].viewport.mounts.iter().find_map(|mount| {
            mount.view.read(cx).source_at_screen_y(y).map(|(byte,line_y)|ReadingAnchor {
                byte, fraction:((line_y-f32::from(bounds.origin.y))/height).clamp(0.0,1.0), revision:None, view_only:false, edge:None, motion:None
            })
        })
    }

    pub(super) fn outline_reading_byte(&self, pane: u64, cx: &gpui::App) -> Option<u64> {
        let index = self.panes.iter().position(|state| state.id == pane && !state.stale)?;
        self.reading_anchor(index, cx).map(|anchor| anchor.byte)
    }
    /// 尾部占位变为真实内容后，首帧按同一正文位置排版，避免估值到实测值的二次跳动。
    pub(super) fn anchor_published_content(&mut self, pane:usize, byte:u64) {
        if self.panes[pane].reading_restore.is_none() && !self.panes[pane].reveal_selection {
            self.panes[pane].reading_restore=Some(ReadingAnchor {byte,fraction:0.0,
                revision:Some(self.status().revision),view_only:true,edge:None,motion:None});
        }
    }
    fn visible_source_bounds(&self, pane:usize, byte:u64, cx:&gpui::App) -> Option<gpui::Bounds<gpui::Pixels>> {
        let viewport=self.panes[pane].scroll.bounds();
        self.panes[pane].viewport.mounts.iter().find_map(|mount| {
            let (_,bounds)=mount.view.read(cx).caret_bounds(byte)?;
            (bounds.top()>=viewport.top()-px(0.5) && bounds.bottom()<=viewport.bottom()+px(0.5)).then_some(bounds)
        })
    }
    /// 只用当前输入窗口的几何，避免把相邻片段的末端或旧修订当作当前光标。
    pub(super) fn history_reading_anchor(&self, loaded:&super::super::session_window::LoadedWindow, selection:Option<DocumentSelection>, cx:&Context<Self>) -> Option<ReadingAnchor> {
        let pane = self.active_pane;
        let before = self.control.read(cx);
        let old = &before.host.parsed;
        if old.identity.from_byte != loaded.input.from_byte { return None; }
        let viewport = self.panes[pane].scroll.bounds();
        let height = f32::from(viewport.size.height);
        if height <= 0.0 { return None; }
        let visible_fraction = |byte| {
            let (_, bounds) = before.caret_bounds(byte)?;
            if bounds.top() < viewport.top() - px(0.5) || bounds.bottom() > viewport.bottom() + px(0.5) {
                return None;
            }
            Some((f32::from(bounds.top() - viewport.top()) / height).clamp(0.0, 1.0))
        };
        history_anchor(
            &old.source, &loaded.input, (self.total_bytes, loaded.total_bytes), selection?.head_byte,
            self.reading_edge(pane, cx), visible_fraction,
            |fraction| before.source_at_screen_y(f32::from(viewport.top()) + height * fraction).map(|(byte, _)| byte),
        )
    }
    pub(super) fn restore_edit_reading(&mut self, anchor:ReadingAnchor) {
        self.panes[self.active_pane].reading_restore=Some(anchor);
        self.panes[self.active_pane].reveal_selection=false;
    }
    /// 缩放前只记录已挂载窗口的阅读位置，不读取全文或创建新 Pane。
    pub(crate) fn prepare_zoom(&mut self, pointer: Option<gpui::Point<gpui::Pixels>>, cx: &mut Context<Self>) {
        if self.hidden || self.closed { return; }
        for pane in 0..self.panes.len() {
            self.cancel_pane_animation(pane);
            let bounds = self.panes[pane].scroll.bounds();
            let height = f32::from(bounds.size.height);
            if height <= 0.0 { continue; }
            let y = pointer.filter(|point| bounds.contains(point)).map_or(
                f32::from(bounds.origin.y) + height * 0.5, |point| f32::from(point.y),
            );
            let anchor = self.panes[pane].viewport.mounts.iter().find_map(|mount| {
                mount.view.read(cx).source_at_screen_y(y).map(|(byte, line_y)| ReadingAnchor {
                    byte, fraction: ((line_y - f32::from(bounds.origin.y)) / height).clamp(0.0, 1.0),
                    revision: None, view_only: true, edge:None, motion:None,
                })
            });
            self.panes[pane].reading_restore = self.panes[pane].reading_restore.or(anchor);
            self.panes[pane].reveal_selection = false;
            self.panes[pane].sync_requested = false;
        }
        cx.notify();
    }
    fn prepare_paper_reflow(&mut self, cx: &mut Context<Self>) {
        let edges: Vec<_> = self.panes.iter().enumerate().map(|(i, pane)| {
            let offset = -pane.scroll.offset().y;
            if offset <= px(0.5) { Some(ReadingEdge::Top) }
            else if offset >= pane.scroll.max_offset().y - px(0.5) && self.visible_source_bounds(i, self.total_bytes, cx).is_some() {
                Some(ReadingEdge::Bottom)
            } else { None }
        }).collect();
        self.prepare_zoom(None, cx);
        // 文首和文末跟随纸面边缘，中间位置跟随原来可见的文字。
        for (pane, edge) in self.panes.iter_mut().zip(edges) {
            match edge {
                Some(ReadingEdge::Top) => { pane.reading_restore = None; pane.scroll.set_offset(gpui::point(px(0.0), px(0.0))); }
                Some(ReadingEdge::Bottom) => pane.reading_restore = Some(ReadingAnchor { byte: self.total_bytes, fraction: 1.0,
                    revision: None, view_only: true, edge, motion: None }),
                None => {}
            }
        }
    }

    /// 小窗只调整已挂载 Pane 的纸面留白，复用阅读锚点与窗口预算。
    pub(crate) fn set_mini_layout(&mut self, active: bool, cx: &mut Context<Self>) {
        // 迷你纸面只容纳一栏；正在组字等无法收起时保留现状。
        if active && let Err(error) = self.set_group_panes(&[], None, cx) { eprintln!("收起分屏：{error}"); }
        if self.mini_layout == active { return; }
        if self.mini_paper_padding.is_none() { self.prepare_paper_reflow(cx); }
        self.mini_paper_padding = None;
        self.mini_layout = active;
        self.suspend_outline_for_mini(active, cx);
        self.control.update(cx, |view, cx| view.dismiss_quick_insert(cx));
        cx.notify();
    }

    fn outline_column_shift(&self, settings: &Settings) -> f32 {
        if self.accepts_workspace_focus && settings.right_outline_open
            && settings.document_navigation_layout == crate::settings::DocumentNavigationLayout::RightOutline
            && let OutlineLayout::Visible { shift_fraction } = self.outline_layout { shift_fraction } else { 0.0 }
    }

    pub(crate) fn set_mini_paper_frame(&mut self, frame: Option<(gpui::Pixels, f32)>, cx: &mut Context<Self>) {
        // 原模式切换申请的首帧预量也用此帧宽度，之后走正常可视区布局。
        if let Some((width, _)) = frame && self.panes.len() == 1 && self.panes[0].layout_width.is_some() {
            self.panes[0].layout_width = Some(f32::from(width));
        }
        let padding = frame.map(|(width, progress)| {
            let width = f32::from(width);
            let settings = cx.global::<Settings>();
            let margin = (1.0 - settings.content_width_percent) * 0.5;
            let left = (margin - self.outline_column_shift(settings)).max(0.0);
            let mini = mini_paper_gutter(width);
            let mix = |a: f32, b: f32| px(a + (b - a) * progress);
            gpui::Edges { left: mix(width * left, mini), right: mix(width * (margin * 2.0 - left), mini),
                top: mix(32.0, 48.0), bottom: mix(32.0, 56.0) }
        });
        if self.mini_paper_padding == padding { return; }
        // 开始展开时在小窗里取一次锚点。滚动或输入若主动取消锚点，后续帧不重新捕获。
        if self.mini_paper_padding.is_none() && self.panes.iter().any(|p| p.reading_restore.is_none() && p.scroll.offset().y < px(-0.5)) {
            self.prepare_paper_reflow(cx);
        }
        self.mini_paper_padding = padding;
        cx.notify();
    }

    fn paper_padding(&self, pane: usize, width: f32) -> gpui::Edges<gpui::Pixels> {
        self.mini_paper_padding.unwrap_or_else(|| {
            let gutter = px(if self.mini_layout { mini_paper_gutter(width) } else if self.compact_pane(pane) { 32.0 } else { 0.0 });
            gpui::Edges { left: gutter, right: gutter, top: px(if self.mini_layout { 48.0 } else { 32.0 }),
                bottom: px(if self.mini_layout { 56.0 } else { 32.0 }) }
        })
    }
    fn number_inset(&self, pane: usize, width: f32, padding: Edges<Pixels>, settings: &Settings) -> f32 {
        if self.number_gutter == 0.0 { return 0.0; }
        let (left, available) = if self.mini_layout || self.compact_pane(pane) {
            (f32::from(padding.left), width - f32::from(padding.left + padding.right))
        } else {
            let margin = (1.0 - settings.content_width_percent) * 0.5;
            ((margin - self.outline_column_shift(settings)).max(0.0) * width, width * settings.content_width_percent)
        };
        line_numbers::inset(self.number_gutter, left, available)
    }

    fn sync_line_numbers(&mut self, cx: &mut Context<Self>) {
        let settings = cx.global::<Settings>();
        if !settings.document_line_numbers && self.number_gutter == 0.0 { return; }
        let typography = settings.typography;
        let gutter = if settings.document_line_numbers {
            let last = self.panes.iter().filter_map(|pane| pane.viewport.groups.iter().rev()
                .find(|g| !g.is_pending()).map(|g| g.lines.end)).max().unwrap_or(1);
            line_numbers::width(last, settings.zoom)
        } else { 0.0 };
        if gutter != self.number_gutter {
            if self.panes.iter().any(|p| p.reading_restore.is_none() && p.scroll.offset().y < px(-0.5)) {
                self.prepare_paper_reflow(cx);
            }
            self.number_gutter = gutter;
        }
        let revision = self.status().revision;
        for index in 0..self.panes.len() {
            let single = self.panes.len() == 1;
            let pane = &mut self.panes[index];
            let groups = &pane.viewport.groups;
            let continuous = gutter > 0.0 && single && pane.mode == ViewMode::Semantic;
            if continuous {
                let body = pane.viewport.body_index.get_or_insert_default();
                body.sync(groups, typography);
                // 挂载次序与文档次序无关。先按当前布局校准，再分配所有窗口的首号。
                for mount in &pane.viewport.mounts {
                    let view = mount.view.read(cx);
                    let id = &view.host.parsed.identity;
                    if id.revision != revision { continue; }
                    let Ok(i) = groups.binary_search_by_key(&id.from_byte, |g| g.from) else { continue; };
                    let group = &groups[i];
                    if group.is_pending() || group.code_part.is_some()
                        || !group.matches_mount(id, mount.view == pane.control) { continue; }
                    if let Some(rows) = view.measured_body_rows() { body.measure(i, rows); }
                }
            } else {
                pane.viewport.body_index = None;
            }
            let mut missing = None::<usize>;
            let active = pane.control.read(cx);
            let start = active.host.parsed.identity.from_byte;
            let shift = if !continuous && gutter > 0.0 && (pane.viewport.dirty || active.host.pending_count() != 0) {
                groups.binary_search_by_key(&start, |g| g.from).ok().and_then(|i| {
                    let lines = &groups[i].lines;
                    if i + 1 == groups.len() || lines.start == 0 || lines.end == 0 { return None; }
                    let source = &active.host.parsed.source;
                    Some((i, lines.end, lines.start + active.projected_line_breaks(), !source.ends_with(['\r', '\n'])))
                })
            } else { None };
            for mount in &pane.viewport.mounts {
                let view = mount.view.read(cx);
                let parsed = &view.host.parsed;
                let from = parsed.identity.from_byte;
                let mut origin = line_numbers::Origin::default();
                if gutter > 0.0 {
                    origin.gutter = gutter;
                    origin.continuous = continuous;
                    origin.continuation = parsed.context.starts_mid_line;
                    origin.last_window = !parsed.context.has_following_block;
                    origin.first = u64::from(from == 0);
                    if let Ok(i) = groups.binary_search_by_key(&from, |g| g.from) && !groups[i].is_pending() {
                        origin.first = if let Some(body) = &pane.viewport.body_index {
                            body.first(i)
                        } else {
                            if groups[i].lines.start == 0 || groups[i].lines.end == 0 {
                                missing = Some(missing.map_or(i, |previous| previous.max(i)));
                            }
                            groups[i].lines.start
                        };
                        origin.last_window = i + 1 == groups.len() && groups[i].to == self.total_bytes;
                        if let Some((index, old, new, continued)) = shift && i > index {
                            origin.first = line_numbers::shifted(origin.first, old, new);
                            if i == index + 1 { origin.continuation = continued; }
                        }
                    }
                }
                if origin != view.line_origin {
                    mount.view.update(cx, |view, cx| { view.line_origin = origin; cx.notify(); });
                }
            }
            self.resolve_page_lines(index, missing, cx);
        }
    }
    pub(super) fn invalidate_other_panes(&mut self, cx:&mut Context<Self>) {
        for pane in 0..self.panes.len() {
            if pane==self.active_pane {continue;}
            let anchor=self.reading_anchor(pane,cx);
            self.pause_pane(pane,cx);
            let state=&mut self.panes[pane];
            state.stale=true;
            state.load_error=None;
            state.reading_restore=state.reading_restore.or(anchor);
            for mount in &state.viewport.mounts {mount.view.update(cx,|v,_|v.host.set_readonly(true));}
            self.schedule_pane(pane,150,cx);
        }
    }
    pub(super) fn refresh_pending_references(&mut self, pane:usize, cx:&mut Context<Self>) {
        if self.panes[pane].stale || self.panes[pane].viewport.references_failed { return; }
        if !self.panes[pane].viewport.mounts.iter().any(|mount| mount.view.read(cx).host.parsed.context.pending_references) { return; }
        // 每栏至多一个短查询；与全文几何加载分开，不占用视口 loading 状态。
        self.schedule_pane(pane, 150, cx);
        if self.panes[pane].viewport.references_loading || Instant::now() < self.panes[pane].viewport.references_due { return; }
        let revision = self.status().revision;
        let windows: Vec<_> = self.panes[pane].viewport.mounts.iter().filter_map(|mount| {
            let view = mount.view.read(cx);
            (view.host.parsed.context.pending_references && view.host.parsed.identity.revision == revision
                && view.prepare_unmount().is_ok()).then(|| (view.host.parsed.identity.clone(), view.host.parsed.context.clone()))
        }).collect();
        if windows.is_empty() { return; }
        self.panes[pane].viewport.references_loading = true;
        self.panes[pane].viewport.references_due = Instant::now() + Duration::from_millis(150);
        let pane_id = self.panes[pane].id;
        let generation = self.panes[pane].viewport.generation;
        let request = self.panes[pane].viewport.request.clone();
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            let mut resolved = Vec::with_capacity(windows.len());
            for (identity, context) in windows {
                let context = port.refresh_references(revision, context, &request)?;
                resolved.push((identity, context));
            }
            Ok::<_, ControlError>(resolved)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                if !host.pane_request_current(pane, pane_id, generation) { return; }
                host.panes[pane].viewport.references_loading = false;
                if host.status().revision != revision { return; }
                let resolved = match result {
                    Ok(resolved) => resolved,
                    Err(ControlError::Stale) => { host.schedule_pane(pane, 150, cx); return; },
                    Err(error) => {
                        host.panes[pane].viewport.references_failed = true;
                        host.report(error, cx);
                        return;
                    }
                };
                let anchor = host.reading_anchor(pane, cx).map(|mut anchor| { anchor.view_only = true; anchor });
                let mut changed = false;
                for (identity, context) in resolved {
                    let Some(view) = host.panes[pane].viewport.mounts.iter()
                        .find(|mount| mount.view.read(cx).host.parsed.identity == identity).map(|mount| mount.view.clone()) else { continue; };
                    match view.update(cx, |view, cx| view.refresh_references(context, cx)) {
                        Ok(updated) => changed |= updated,
                        Err(ControlError::Busy | ControlError::Stale) => {},
                        Err(error) => {
                            host.panes[pane].viewport.references_failed = true;
                            host.report(error, cx);
                        }
                    }
                }
                if changed {
                    if !host.panes[pane].reveal_selection { host.panes[pane].reading_restore = host.panes[pane].reading_restore.or(anchor); }
                    host.update_pane_cost(pane, cx);
                    if pane == host.active_pane {
                        host.refresh_toolbar_marks(cx);
                        if !host.control.read(cx).host.parsed.context.pending_references { host.schedule_metadata(cx); }
                    }
                    cx.notify();
                }
            });
        }).detach();
    }
    pub(super) fn refresh_stale_pane(&mut self, pane:usize, cx:&mut Context<Self>) {
        if pane == self.active_pane && self.panes[pane].reveal_selection {
            let selection = self.control.read(cx).host.selection;
            self.refresh_pane_at(pane, selection.head_byte.min(self.total_bytes), Some(selection), cx);
            return;
        }
        let anchor=self.panes[pane].reading_restore.or_else(||self.reading_anchor(pane,cx));
        let byte=anchor.map_or(self.control.read(cx).host.selection.head_byte,|a|a.byte).min(self.total_bytes);
        self.refresh_pane_at(pane,byte,None,cx);
    }
    pub(super) fn refresh_pane_at(&mut self, pane:usize, byte:u64, selection:Option<DocumentSelection>, cx:&mut Context<Self>) {
        self.pause_pane(pane,cx);
        let state=&mut self.panes[pane];
        state.viewport.loading=true;
        state.load_error=None;
        let generation=state.viewport.generation;
        let id=state.id;
        let request=state.viewport.request.clone();
        let target=state.control.clone();
        let identity=target.read(cx).host.parsed.identity.clone();
        let resolving_references=target.read(cx).host.parsed.context.pending_references;
        let restore_reading=state.reading_restore.is_some();
        let port=self.port.clone();
        let revision=self.status().revision;
        let selected=selection.unwrap_or(self.control.read(cx).host.selection);
        let task=cx.background_executor().spawn(async move {
            let loaded=port.load_group(revision,byte,None,&request)?;
            // 阅读导航先准备完整占位坐标，再发布目标片段；不把片段边界临时当作文档边界。
            let groups=if restore_reading {
                Some(port.window_groups(revision,&[(loaded.input.from_byte,loaded.input.to_byte)],&request)?)
            } else {None};
            Ok::<_,ControlError>((loaded,groups))
        });
        cx.spawn(async move |this,cx| {
            let result=task.await;
            let _=this.update(cx,|host,cx| {
                if !host.pane_request_current(pane,id,generation) {return;}
                host.panes[pane].viewport.loading=false;
                if host.panes[pane].control!=target || target.read(cx).host.parsed.identity!=identity {
                    host.schedule_pane(pane,150,cx);return;
                }
                if host.status().revision!=revision {host.panes[pane].stale=true;host.schedule_pane(pane,150,cx);return;}
                let result=result.and_then(|(loaded,groups)| {
                    // 后台刷新另一栏时可能已在原栏重新选择，不能恢复请求发起时的旧范围。
                    let selected = if pane == host.active_pane { selected } else { host.selection(cx) };
                    target.update(cx,|view,cx| {
                        let generation=view.host.parsed.identity.view_generation+1;
                        view.update_window(loaded.input,generation,loaded.context,cx)?;
                        view.host.set_readonly(pane!=host.active_pane);
                        // 两栏的选区使用完整文档字节坐标；屏外端点无需截成局部坐标。
                        view.restore_selection(selected,cx);
                        Ok::<_,ControlError>(groups)
                    })
                });
                match result {
                    Ok(groups)=>{
                        host.panes[pane].stale=false;host.reset_pane(pane,cx);
                        if let Some(groups)=groups { host.replace_pane_groups(pane,groups,cx); }
                        if resolving_references && pane==host.active_pane {host.schedule_metadata(cx);}
                    }
                    Err(ControlError::Stale)=>{
                        host.panes[pane].stale=true;
                        host.schedule_pane(pane,crate::nomo_mark::session_window::policy().quiet_ms,cx);
                    }
                    Err(error)=>{host.panes[pane].stale=true;host.panes[pane].load_error=Some(error.to_string());host.report(error,cx);}
                }
                cx.notify();
            });
        }).detach();
    }
    pub(crate) fn change_mode(&mut self, mode:EditorMode, cx:&mut Context<Self>) -> Result<(),ControlError> {
        self.ready(cx)?;
        for pane in 0..self.panes.len() { self.cancel_pane_animation(pane); }
        let anchor=self.reading_anchor(self.active_pane,cx);
        let width=self.split_width();
        if mode==EditorMode::Split {
            // 语义 / 源码分栏与编辑器组互斥，分组期间由工作区禁用。
            if self.has_group_panes() { return Err(ControlError::Busy); }
            if self.panes.len()==2 {return Ok(());}
            let other_mode=if self.panes[0].mode==ViewMode::Source {ViewMode::Semantic}else{ViewMode::Source};
            self.open_pane(other_mode, anchor, cx)?;
        } else {
            let mode=if mode==EditorMode::Source {ViewMode::Source}else{ViewMode::Semantic};
            if self.has_group_panes() {
                // 各组的视图一起换模式，布局保持不变。
                for pane in 0..self.panes.len() {
                    self.panes[pane].reading_restore=self.reading_anchor(pane,cx);
                    self.panes[pane].reveal_selection=false;
                }
                self.pause_viewport(cx);
            } else {
                self.collapse_to_active_pane(cx)?;
            }
            for pane in &mut self.panes {
                pane.mode=mode;
                for mount in &pane.viewport.mounts {mount.view.update(cx,|v,cx|v.set_mode(mode,cx))?;}
            }
        }
        self.finish_pane_layout(anchor, width, cx);
        Ok(())
    }

    fn has_group_panes(&self) -> bool { self.panes.iter().any(|pane| pane.group != 0) }

    /// 语义 / 源码左右分栏。
    fn columns_mode(&self) -> bool { self.panes.len()==2 && !self.has_group_panes() }

    /// 左右并排的窄栏按窄纸面排版，不套用正文宽度百分比。
    fn compact_pane(&self, pane:usize) -> bool {
        let state=&self.panes[pane];
        if state.group != 0 { state.compact } else { self.panes.len()==2 }
    }

    /// 分栏时返回含分隔条的总宽度，否则返回活动栏宽度。
    fn split_width(&self) -> f32 {
        if self.columns_mode() { self.panes.iter().map(|pane|f32::from(pane.scroll.bounds().size.width)).sum::<f32>()+8.0 }
        else { f32::from(self.panes[self.active_pane].scroll.bounds().size.width) }
    }

    /// 窗格是否已经与 `groups`（组号、是否窄栏）一一对应。
    pub(crate) fn group_panes_match(&self, groups:&[(u64,bool)]) -> bool {
        if groups.is_empty() { return !self.has_group_panes(); }
        self.panes.len()==groups.len()
            && groups.iter().all(|&(group,compact)| self.panes.iter().any(|p|p.group==group && p.compact==compact))
    }

    /// 编辑器组模式：显示本文档的每个组各有一个窗格，空列表退回单窗格。
    /// 正在组字等暂时无法调整时返回错误，调用方下一帧再试。
    pub(crate) fn set_group_panes(&mut self, groups:&[(u64,bool)], focused:Option<u64>, cx:&mut Context<Self>) -> Result<(),ControlError> {
        if self.closed || self.group_panes_match(groups) { return Ok(()); }
        self.ready(cx)?;
        for pane in 0..self.panes.len() { self.cancel_pane_animation(pane); }
        let anchor=self.reading_anchor(self.active_pane,cx);
        if groups.is_empty() {
            self.collapse_to_active_pane(cx)?;
            self.finish_pane_layout(anchor, 0.0, cx);
            return Ok(());
        }
        // 语义 / 源码分栏先收起，再按组建立窗格。
        if self.columns_mode() { self.collapse_to_active_pane(cx)?; }
        for pane in 0..self.panes.len() {
            let current=self.reading_anchor(pane,cx);
            let state=&mut self.panes[pane];
            state.reading_restore=state.reading_restore.or(current);
            state.reveal_selection=false;
        }
        self.pause_viewport(cx);
        let wanted=|group:u64| groups.iter().any(|g|g.0==group);
        let preferred=focused.filter(|group|wanted(*group)).unwrap_or(groups[0].0);
        // 活动窗格没有归属时直接交给焦点组，避免多建一个视图。
        if !wanted(self.panes[self.active_pane].group) && !self.panes.iter().any(|p|p.group==preferred) {
            self.panes[self.active_pane].group=preferred;
        }
        for &(group,_) in groups {
            if self.panes.iter().any(|p|p.group==group) { continue; }
            self.open_pane(self.panes[self.active_pane].mode, anchor, cx)?;
            if let Some(pane)=self.panes.last_mut() { pane.group=group; }
        }
        // 活动窗格的组已经不在时，先把编辑控件交给保留的窗格。
        if !wanted(self.panes[self.active_pane].group) {
            let Some(view)=self.panes.iter().find(|p|p.group==preferred).map(|p|p.control.clone()) else { return Err(ControlError::Busy); };
            if !self.promote(&view, cx) { return Err(ControlError::Busy); }
        }
        let keep=self.panes[self.active_pane].id;
        let mut index=0;
        while index<self.panes.len() {
            if wanted(self.panes[index].group) { index+=1; continue; }
            // 离开的组立即回收窗口、请求及预算。
            for mount in &self.panes[index].viewport.mounts { mount.view.update(cx,|v,cx|v.detach(false,cx))?; }
            self.panes.remove(index);
        }
        self.active_pane=self.panes.iter().position(|p|p.id==keep).unwrap_or(0);
        for pane in &mut self.panes {
            if let Some(&(_,compact))=groups.iter().find(|g|g.0==pane.group) {
                pane.compact=compact;
                pane.layout_width=None;
            }
        }
        self.split_dragging=false;
        self.schedule_viewport(16,cx);
        let search = &self.queries.search;
        if !search.query.is_empty() && !search.replacing {
            self.set_search(search.query.clone(), search.case_sensitive, search.whole_word, cx);
        }
        cx.notify();
        Ok(())
    }

    /// 把唯一可编辑的控件交给指定组的窗格。
    pub(crate) fn focus_group_pane(&mut self, group:u64, cx:&mut Context<Self>) -> bool {
        let Some(index)=self.panes.iter().position(|p|p.group==group) else { return false; };
        if index==self.active_pane { return true; }
        let view=self.panes[index].control.clone();
        self.promote(&view, cx)
    }

    fn open_pane(&mut self, mode:ViewMode, anchor:Option<ReadingAnchor>, cx:&mut Context<Self>) -> Result<(),ControlError> {
        // 从阅读锚点所在的已挂载片段创建新栏；活动光标可能仍在远处的旧片段。
        let revision=self.control.read(cx).host.parsed.identity.revision;
        let seed=anchor.and_then(|anchor| self.panes[self.active_pane].viewport.mounts.iter().find(|mount| {
            let id=&mount.view.read(cx).host.parsed.identity;
            id.revision==revision && id.from_byte<=anchor.byte && (anchor.byte<id.to_byte || anchor.byte==self.total_bytes && anchor.byte==id.to_byte)
        })).map(|mount| &mount.view).unwrap_or(&self.control);
        let view=seed.read(cx);
        let identity=&view.host.parsed.identity;
        let input=self.port.read_window(identity.revision,identity.from_byte..identity.to_byte)?;
        let context=WindowContext::Resolved(view.host.parsed.context.clone());
        static NEXT_WINDOW:AtomicU64=AtomicU64::new(1);
        let window_id=format!("split-{}-{}",identity.window_id,NEXT_WINDOW.fetch_add(1,Ordering::Relaxed));
        let mut adapter=WindowHostAdapter::new(input,window_id,0,context)?;
        adapter.set_editing_locked(self.editing_locked());
        let base_dir=view.base_dir.clone();
        let selected=self.control.read(cx).host.selection;
        let control=cx.new(|cx| {let mut view=NomoMark::new(adapter,cx);view.code_view_port=Some(self.port.clone());view.mode=mode;view.base_dir=base_dir;view.workspace_hosted=self.embedded;view.windowed_navigation=self.production;view.host.set_readonly(true);view.host.selection=selected;view});
        let subscription=cx.subscribe(&control,Self::event);
        let mut pane=Pane::new(control,subscription,mode);
        pane.reading_restore=anchor;
        let current=&self.panes[self.active_pane];
        let mut neighbors=Vec::new();
        if !current.viewport.dirty && !current.viewport.groups.is_empty() {
            // 复用同修订的已发布分组；新栏不能先把尾部短片段当作整篇文档。
            pane.viewport.groups=current.viewport.groups.clone();
            pane.viewport.heights=super::super::viewport_model::Heights::new(pane.viewport.groups.iter().map(|group|group.estimate));
            pane.viewport.dirty=false;
            if !current.viewport.budget.pressured() {
                let visible=current.scroll.bounds();
                for mount in current.viewport.mounts.iter().filter(|mount|mount.view!=*seed).filter(|mount| {
                    mount.view.read(cx).content_bounds().is_some_and(|bounds|bounds.bottom()>visible.top() && bounds.top()<visible.bottom())
                }).take(2) {
                    let view=mount.view.read(cx);
                    let id=&view.host.parsed.identity;
                    if id.revision!=revision {continue;}
                    let input=self.port.read_window(revision,id.from_byte..id.to_byte)?;
                    let bytes=input.text.len();
                    let context=WindowContext::Resolved(view.host.parsed.context.clone());
                    let id=format!("split-{}-{}",id.window_id,NEXT_WINDOW.fetch_add(1,Ordering::Relaxed));
                    neighbors.push((WindowHostAdapter::new(input,id,0,context)?,view.base_dir.clone(),bytes));
                }
            }
        }
        self.panes.push(pane);
        let added=self.panes.len()-1;
        self.update_pane_cost(added,cx);
        // 最多提前创建两个原本可见的邻窗，受既有共享预算约束；屏外预取仍交给调度器。
        for (mut adapter,base_dir,bytes) in neighbors {
            if !self.panes[added].viewport.budget.reserve(super::super::resident_budget::Cost {views:1,source:bytes,layout:0},false) {break;}
            adapter.set_editing_locked(self.editing_locked());
            let view=cx.new(|cx| {let mut view=NomoMark::new(adapter,cx);view.code_view_port=Some(self.port.clone());view.mode=mode;view.base_dir=base_dir;view.workspace_hosted=self.embedded;view.windowed_navigation=self.production;view.host.set_readonly(true);view.host.selection=selected;view});
            let subscription=cx.subscribe(&view,Self::event);
            self.panes[added].viewport.mounts.push(viewport_ui::Mounted {view,_subscription:subscription,height:32.0});
            self.update_pane_cost(added,cx);
        }
        Ok(())
    }

    fn collapse_to_active_pane(&mut self, cx:&mut Context<Self>) -> Result<(),ControlError> {
        // 离开双栏立即回收另一栏的窗口、请求及预算，不留下隐藏的重复渲染。
        self.pause_viewport(cx);
        let keep=self.active_pane;
        for (index,pane) in self.panes.iter().enumerate() {
            if index!=keep {for mount in &pane.viewport.mounts {mount.view.update(cx,|v,cx|v.detach(false,cx))?;}}
        }
        let kept=self.panes.remove(keep);
        self.panes.clear();self.panes.push(kept);self.active_pane=0;
        self.panes[0].group=0;
        self.panes[0].compact=false;
        self.split_dragging=false;
        Ok(())
    }

    fn finish_pane_layout(&mut self, anchor:Option<ReadingAnchor>, width:f32, cx:&mut Context<Self>) {
        self.panes[self.active_pane].reading_restore=anchor;
        self.panes[self.active_pane].reveal_selection=false;
        if width>0.0 {
            let source_first=cx.global::<Settings>().split_source_first;
            let ratio=self.split_ratio;
            let full=!self.columns_mode();
            for pane in self.panes.iter_mut() {
                let first=(pane.mode==ViewMode::Source)==source_first;
                pane.layout_width=Some(if full {width} else if first {width*ratio} else {width*(1.0-ratio)-8.0});
            }
        }
        self.schedule_viewport(16,cx);
        let search = &self.queries.search;
        if !search.query.is_empty() && !search.replacing {
            self.set_search(search.query.clone(), search.case_sensitive, search.whole_word, cx);
        }
        cx.notify();
    }

    fn restore_reading(&mut self, pane:usize, cx:&mut Context<Self>) {
        let Some(anchor)=self.panes[pane].reading_restore else{return;};
        if anchor.revision.is_some_and(|revision| revision != self.status().revision) {
            self.cancel_pane_follow(pane, cx);
            return;
        }
        if self.panes[pane].stale || self.panes[pane].load_error.is_some() {
            if let Some(anchor)=&mut self.panes[pane].reading_restore { anchor.motion=None; }
            return;
        }
        if self.panes[pane].viewport.loading && !anchor.view_only && anchor.motion.is_none() {return;}
        let bounds=self.panes[pane].scroll.bounds();
        if let Some(edge)=anchor.edge {
            let ready=self.panes[pane].viewport.mounts.iter().any(|mount| {
                let view=mount.view.read(cx);
                let id=&view.host.parsed.identity;
                anchor.revision.is_none_or(|rev| rev == id.revision) && (match edge {ReadingEdge::Top=>id.from_byte==0,ReadingEdge::Bottom=>id.to_byte==self.total_bytes})
                    && view.measured_height().is_some_and(|height|(height-mount.height).abs()<0.5)
            });
            if !ready {
                if !self.panes[pane].viewport.dirty && !self.panes[pane].viewport.mounts.iter().any(|mount| {
                    let id=&mount.view.read(cx).host.parsed.identity;
                    id.from_byte<=anchor.byte && anchor.byte<=id.to_byte
                }) {self.refresh_pane_at(pane,anchor.byte.min(self.total_bytes),None,cx);}
                return;
            }
            let old=self.panes[pane].scroll.offset();
            let target=match edge {ReadingEdge::Top=>px(0.0),ReadingEdge::Bottom=>-self.panes[pane].scroll.max_offset().y.max(px(0.0))};
            if f32::from(target-old.y).abs()>0.5 {
                self.panes[pane].scroll.set_offset(gpui::point(old.x,target));
                self.schedule_pane(pane,16,cx);cx.notify();
            } else if self.mini_paper_padding.is_none() && self.pane_visible_ready(pane,cx) {self.panes[pane].reading_restore=None;}
            return;
        }
        let located=self.panes[pane].viewport.mounts.iter().find_map(|mount| {
            let view=mount.view.read(cx);
            let id=&view.host.parsed.identity;
            // 分组交界属于后一片段；前一片段的 EOF 光标不是该标题的屏幕位置。
            if !anchor.belongs_to(id, self.total_bytes) { return None; }
            view.caret_bounds(anchor.byte).map(|(_,caret)|(caret,view.measured_height().is_some()))
        });
        if let Some((caret,measured))=located {
            let delta=f32::from(caret.origin.y-bounds.origin.y)-f32::from(bounds.size.height)*anchor.fraction;
            let old=self.panes[pane].scroll.offset();
            // 使用本次 prepaint 后的真实可滚范围；首尾无法满足参考线时在边界结束。
            let max=self.panes[pane].scroll.max_offset().y.max(px(0.0));
            let target=(old.y-px(delta)).clamp(-max,px(0.0));
            if let Some(mut motion)=anchor.motion {
                // 屏外窗口高度修正会重基滚动位置，插值起点也同步移动，避免倒跳。
                motion.from+=old.y-motion.previous;
                let progress=(motion.started.elapsed().as_secs_f32()/motion.duration.as_secs_f32()).min(1.0);
                if progress<1.0 && f32::from(target-motion.from).abs()>=1.0 {
                    // 与旧版大纲一致的 easeOutCubic；目标随本帧实际布局校正。
                    let eased=1.0-(1.0-progress).powi(3);
                    let next=(motion.from+(target-motion.from)*eased).clamp(-max,px(0.0));
                    self.panes[pane].scroll.set_offset(gpui::point(old.x,next));
                    motion.previous=next;
                    if let Some(anchor)=&mut self.panes[pane].reading_restore { anchor.motion=Some(motion); }
                    self.schedule_pane(pane,16,cx);
                    return;
                }
                if let Some(anchor)=&mut self.panes[pane].reading_restore { anchor.motion=None; }
            }
            if f32::from(target-old.y).abs()>0.5 {
                self.panes[pane].scroll.set_offset(gpui::point(old.x,target));
                self.schedule_pane(pane,16,cx);cx.notify();
            } else if measured && self.mini_paper_padding.is_none() && (self.pane_visible_ready(pane,cx) || anchor.view_only) {
                self.panes[pane].reading_restore=None;
            }
        } else {
            // 目标被预算回收或布局失效后走既有加载定位，不继续穿过占位内容做动画。
            if let Some(anchor)=&mut self.panes[pane].reading_restore { anchor.motion=None; }
            if !self.panes[pane].viewport.dirty && !anchor.view_only {
                self.refresh_pane_at(pane,anchor.byte.min(self.total_bytes),None,cx);
            }
        }
    }
    /// 输入法在第一次预编辑回调前也会查询位置，故在纸面排好后就记录可见的跨片段起点。
    fn sync_replacement_start(&self, pane: usize, cx: &mut Context<Self>) {
        if pane != self.active_pane { return; }
        let view = self.control.read(cx);
        let range = view.host.selection.range();
        let origin = if !range.is_empty() && range.start < view.host.parsed.identity.from_byte {
            let clip = self.panes[pane].scroll.bounds();
            self.panes[pane].viewport.mounts.iter().find_map(|mount| {
                if mount.view == self.control { return None; }
                let other = mount.view.read(cx);
                let id = &other.host.parsed.identity;
                if id.revision != self.status().revision || !(id.from_byte..id.to_byte).contains(&range.start) { return None; }
                let (_, caret) = other.caret_bounds(range.start)?;
                (!clip.intersect(&caret).is_empty()).then_some((range.start, caret))
            })
        } else { None };
        if origin != view.foreign_caret {
            self.control.update(cx, |view, _| view.foreign_caret = origin);
        }
    }

    fn pane_prepainted(&mut self, pane:usize, window:&Window, cx:&mut Context<Self>) {
        if self.hidden || self.closed || pane>=self.panes.len() {return;}
        self.panes[pane].layout_width=None;
        self.sync_replacement_start(pane, cx);
        // 一个选区可以横跨多个控件，按整栏的输入焦点决定强度，不能只突出末段。
        let focused = self.active_pane == pane && self.control.focus_handle(cx).is_focused(window);
        for mount in &self.panes[pane].viewport.mounts { mount.view.read(cx).pane_focused.set(focused); }
        // 滚轮和滚动条以当前帧的正文阅读位置为准，编辑动作恢复光标跟随。
        if self.outline_follows_reading(self.panes[pane].id) { self.follow_outline(cx); }
        // 输入法与拖选只暂停跨栏跟随；活动输入区仍须保持候选位置/光标可见。
        if pane==self.active_pane {self.reveal_pane(pane,cx);}
        let interaction=&self.control.read(cx).host.interaction;
        if self.split_dragging || interaction.composing || interaction.draft || interaction.dragging {
            self.cancel_pane_animation(pane);
            return;
        }
        self.restore_reading(pane,cx);
        if self.columns_mode() && self.panes[pane].sync_requested && !self.panes[pane].reveal_selection && self.panes[pane].reading_restore.is_none() {
            if let Some(anchor)=self.reading_anchor(pane,cx) {
                self.panes[pane].sync_requested=false;
                let other=1-pane;
                self.panes[other].reading_restore=Some(anchor);
                self.panes[other].reveal_selection=false;
                self.schedule_pane(other,16,cx);cx.notify();
            }
        }
    }
    pub(crate) fn reveal_outline_heading(&mut self, byte: u64, revision: u64, cx: &mut Context<Self>) {
        if self.status().revision != revision || !self.ready_for_session_action(cx) { return; }
        let pane = self.active_pane;
        self.cancel_pane_follow(pane, cx);
        let state=&self.panes[pane];
        let loaded=(!state.stale && !state.viewport.dirty && state.load_error.is_none())
            .then(|| state.viewport.mounts.iter().find_map(|mount| {
                let view=mount.view.read(cx);
                let id=&view.host.parsed.identity;
                if id.revision!=revision || byte<id.from_byte || byte>=id.to_byte { return None; }
                view.measured_height()?;
                view.caret_bounds(byte)?;
                Some(mount.view.clone())
            })).flatten();
        let mode = self.panes[pane].mode;
        let target = loaded.and_then(|view| {
            let selection = super::session_actions::outline_heading_caret(mode, &view.read(cx).host.parsed, byte, self.total_bytes)?;
            Some((view, selection))
        });
        let Some((view, selection)) = target else {
            self.navigate_outline_window(byte, revision, cx);
            return;
        };
        if !self.promote(&view, cx) { return; }
        view.update(cx, |view, cx| view.restore_session_selection(selection, cx));
        self.selection_changed(true, cx);
        self.focus_pending = true;
        self.position_outline_heading(byte, revision, true, cx);
    }
    pub(super) fn position_outline_heading(&mut self, byte:u64, revision:u64, animate:bool, cx:&mut Context<Self>) {
        let pane=self.active_pane;
        let motion=animate.then(|| OutlineScrollMotion {
            from:self.panes[pane].scroll.offset().y, previous:self.panes[pane].scroll.offset().y, started:Instant::now(),
            duration:Duration::from_millis(if crate::ui::popup::reduced_motion(cx) {140}else{260}),
        });
        let fraction=if self.panes[pane].mode==ViewMode::Source {
            (40.0/f32::from(self.panes[pane].scroll.bounds().size.height).max(1.0)).min(0.9)
        } else {0.08};
        self.panes[pane].reveal_selection = false;
        self.panes[pane].reading_restore = Some(ReadingAnchor { byte, fraction, revision:Some(revision), view_only:false, edge:None, motion });
        self.request_pane_sync(pane);
        self.schedule_pane(pane, 16, cx);
        cx.notify();
    }
    fn paper_input_ready(&self, pane: usize, cx: &gpui::App) -> bool {
        !self.hidden && !self.closed && !self.navigating && !self.saving && !self.close_prompt
            && self.panes.get(pane).is_some_and(|pane| !pane.stale && pane.load_error.is_none())
            && !self.control.read(cx).host.interaction.protected()
    }

    fn paper_mouse_down(&mut self, pane: usize, event: &gpui::MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.modifiers.control || event.modifiers.platform || event.modifiers.alt
            || !self.paper_input_ready(pane, cx)
        { return; }
        let active = &self.control.read(cx).host;
        if event.button == gpui::MouseButton::Left
            && active.parsed.source.is_empty()
            && active.projected_document_length(self.total_bytes) == 0
        {
            let view = self.panes[pane].control.clone();
            if self.promote(&view, cx) {
                view.update(cx, |view, cx| view.focus_empty_document(window, cx));
            }
            return;
        }

        let viewport = &self.panes[pane].viewport;
        let candidate = viewport.mounts.iter().find_map(|mount| {
            let view = mount.view.read(cx);
            let identity = &view.host.parsed.identity;
            let index = if self.production && !viewport.groups.is_empty() {
                let index = viewport.groups.binary_search_by_key(&identity.from_byte, |group| group.from).ok()?;
                if !viewport.groups[index].matches_mount(identity, mount.view == self.panes[pane].control) { return None; }
                Some(index)
            } else { None };
            let bounds = view.content_bounds()?;
            if bounds.contains(&event.position) { return None; }
            let y = event.position.y;
            let above = y < bounds.origin.y;
            let below = y >= bounds.bottom();
            if (above && identity.from_byte != 0)
                || (below && index.is_some_and(|index| index + 1 != viewport.groups.len()))
            { return None; }
            Some(mount.view.clone())
        });
        if let Some(view) = candidate {
            if self.promote(&view, cx) {
                view.update(cx, |view, cx| {
                    if event.button == gpui::MouseButton::Right { view.open_context_menu(event.position, window, cx); }
                    else { view.start_paper_selection(event.position, event.modifiers.shift, window, cx); }
                });
            }
        }
    }

    fn paragraph_gutter_target(
        &self, pane: usize, id: u64, view: &Entity<NomoMark>, y: gpui::Pixels, cx: &gpui::App,
    ) -> Option<(std::ops::Range<usize>, std::ops::Range<gpui::Pixels>)> {
        let pane_state = self.panes.get(pane)?;
        if pane_state.id != id || pane_state.scrollbar_drag.is_some() || self.split_dragging
            || !self.paper_input_ready(pane, cx)
        {
            return None;
        }
        let target = view.read(cx);
        if *view != self.control && (pane_state.viewport.dirty
            || target.host.parsed.identity.revision != self.status().revision
            || self.control.read(cx).prepare_unmount().is_err()) {
            return None;
        }
        target.paragraph_at_y(y)
    }

    pub(super) fn paragraph_gutter(&self, pane: usize, view: &Entity<NomoMark>, cx: &Context<Self>) -> impl IntoElement {
        let id = self.panes[pane].id;
        let scroll = self.panes[pane].scroll.clone();
        let zoom = cx.global::<Settings>().zoom;
        let width = self.number_gutter.max(24.0 * zoom);
        let owner = cx.entity().downgrade();
        let view = view.downgrade();
        gpui::canvas(
            move |bounds, window, _| {
                let strip = bounds.intersect(&scroll.bounds()).intersect(&window.content_mask().bounds);
                (!strip.is_empty() && strip.size.width >= px(10.0 * zoom))
                    .then(|| window.insert_hitbox(strip, gpui::HitboxBehavior::Normal))
            },
            move |_, strip, window, cx| {
                let Some(strip) = strip else { return; };
                let position = window.mouse_position();
                let hovered = window.is_window_hovered() && window.is_window_active()
                    && strip.contains(&position) && strip.is_hovered(window)
                    && !window.modifiers().modified() && !cx.has_active_drag() && !window.has_active_prompt();
                if hovered && let Some(view) = view.upgrade()
                    && let Ok(Some((_, band))) = owner.read_with(cx, |host, cx| {
                        host.paragraph_gutter_target(pane, id, &view, position.y, cx)
                    })
                {
                    let top = band.start.max(strip.top());
                    let bottom = band.end.min(strip.bottom());
                    let height = (bottom - top - px(4.0 * zoom)).min(px(16.0 * zoom));
                    if height > px(0.0) {
                        let y = (position.y - height / 2.0).clamp(top, bottom - height);
                        let marker = gpui::Bounds::new(
                            gpui::point(strip.right() - px(4.0 * zoom), y), gpui::size(px(2.0 * zoom), height),
                        );
                        crate::layout::paint_box(marker, cx.global::<Theme>().accent, zoom, None, window);
                        window.set_cursor_style(crate::nomo_mark::view::GUTTER_CURSOR, &strip);
                    }
                }
                let repaint = window.current_view();
                let hover_strip = strip.clone();
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Capture { return; }
                    let over = hover_strip.contains(&event.position) && hover_strip.is_hovered(window)
                        && event.pressed_button.is_none() && !event.modifiers.modified()
                        && window.is_window_active() && window.is_window_hovered()
                        && !window.has_active_prompt() && !cx.has_active_drag();
                    if over != hovered || over && event.position.y != position.y { cx.notify(repaint); }
                });
                window.on_mouse_event(move |event: &gpui::MouseDownEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Bubble || event.button != gpui::MouseButton::Left
                        || event.modifiers.modified() || !strip.contains(&event.position) || !strip.is_hovered(window)
                        || window.has_active_prompt() || cx.has_active_drag()
                    { return; }
                    let Some(view) = view.upgrade() else { return; };
                    let _ = owner.update(cx, |host, cx| {
                        // 单击按最新排版重新命中，滚动和片段替换不会沿用悬停的字节坐标。
                        let Some((source, _)) = host.paragraph_gutter_target(pane, id, &view, event.position.y, cx) else {
                            return;
                        };
                        if host.promote(&view, cx) {
                            view.update(cx, |view, cx| view.start_gutter_selection(event.position, source, window, cx));
                            cx.stop_propagation();
                        }
                    });
                });
            },
        ).absolute().top_0().bottom_0().left(px(-width)).w(px(width - 4.0 * zoom))
    }

    fn drag_pane_scrollbar(&mut self, pane:usize, y:gpui::Pixels, track:gpui::Bounds<gpui::Pixels>, thumb_height:f32, cx:&mut Context<Self>) {
        let Some(grab) = self.panes[pane].scrollbar_drag else { return; };
        let travel = f32::from(track.size.height) - thumb_height;
        if travel <= 0.0 { return; }
        let fraction = ((f32::from(y - track.top()) - grab * thumb_height) / travel).clamp(0.0, 1.0);
        let scroll = &self.panes[pane].scroll;
        scroll.set_offset(gpui::point(scroll.offset().x, -scroll.max_offset().y * fraction));
        self.outline_follow_reading(self.panes[pane].id);
        self.panes[pane].reveal_selection = false;
        self.panes[pane].reading_restore = None;
        self.request_pane_sync(pane);
        self.schedule_pane(pane, 16, cx);
        cx.notify();
    }
    pub(super) fn pane_scrollbar(&self, pane:usize, cx:&Context<Self>) -> impl IntoElement {
        let id = self.panes[pane].id;
        let scroll = self.panes[pane].scroll.clone();
        let owner = cx.entity().downgrade();
        let observer = owner.clone();
        let color = cx.global::<Theme>().scrollbar;
        gpui::canvas(
            move |bounds, window, cx| {
                let max = f32::from(scroll.max_offset().y);
                let visible = f32::from(scroll.bounds().size.height);
                let track = gpui::Bounds::new(bounds.origin + gpui::point(px(0.0), px(2.0)),
                    gpui::size(bounds.size.width, (bounds.size.height - px(4.0)).max(px(0.0))));
                let height = f32::from(track.size.height);
                let offset = scroll.offset().y;
                let (scrolling, dragging) = observer.update(cx, |host, cx| {
                    if host.hidden || host.closed { return None; }
                    let state = host.panes.get_mut(pane).filter(|state| state.id == id)?;
                    if max <= 0.0 || visible <= 0.0 || height <= 0.0 {
                        state.clear_scrollbar();
                        return None;
                    }
                    if !window.is_window_active() { state.scrollbar_drag = None; }
                    Some((state.recently_scrolled(offset, cx), state.scrollbar_drag.is_some()))
                }).ok().flatten()?;
                let thumb_height = (height * visible / (visible + max)).clamp(24.0_f32.min(height), height);
                let top = (-f32::from(offset) / max).clamp(0.0, 1.0) * (height - thumb_height);
                let thumb = gpui::Bounds::new(track.origin + gpui::point(px(3.0), px(top)), gpui::size(px(6.0), px(thumb_height)));
                Some((window.insert_hitbox(bounds, gpui::HitboxBehavior::BlockMouseExceptScroll), track, thumb, scrolling, dragging))
            },
            move |bounds, geometry, window, _| {
                let released = owner.clone();
                window.on_mouse_event(move |event:&gpui::MouseUpEvent, phase, _, cx| {
                    if phase != gpui::DispatchPhase::Bubble || event.button != gpui::MouseButton::Left { return; }
                    let _ = released.update(cx, |host, cx| {
                        if host.panes.get(pane).is_some_and(|state| state.id == id) && host.panes[pane].scrollbar_drag.take().is_some() {
                            cx.stop_propagation(); cx.notify();
                        }
                    });
                });
                let Some((hitbox, track, thumb, scrolling, dragging)) = geometry else { return; };
                // 感应带只决定绘制。真正拦截点击的仍是原来的 12px 轨道。
                let edge = gpui::Bounds::new(gpui::point(bounds.right() - px(SCROLLBAR_EDGE_WIDTH), bounds.top()),
                    gpui::size(px(SCROLLBAR_EDGE_WIDTH), bounds.size.height));
                let near = window.is_window_hovered() && edge.contains(&window.mouse_position());
                if dragging { window.set_window_cursor_style(gpui::CursorStyle::ClosedHand); }
                else { window.set_cursor_style(gpui::CursorStyle::OpenHand, &hitbox); }
                if scrolling || near || dragging { crate::layout::paint_box(thumb, color, 3.0, None, window); }
                let pressed = owner.clone();
                window.on_mouse_event(move |event:&gpui::MouseDownEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Bubble || event.button != gpui::MouseButton::Left || !hitbox.is_hovered(window) { return; }
                    let _ = pressed.update(cx, |host, cx| {
                        if host.panes.get(pane).is_none_or(|state| state.id != id) || host.hidden || host.closed { return; }
                        host.cancel_pane_follow(pane, cx);
                        let height = f32::from(thumb.size.height);
                        let grab = if event.position.y >= thumb.top() && event.position.y <= thumb.bottom() {
                            f32::from(event.position.y - thumb.top()) / height
                        } else { 0.5 };
                        host.panes[pane].scrollbar_drag = Some(grab);
                        host.drag_pane_scrollbar(pane, event.position.y, track, height, cx);
                        cx.stop_propagation();
                    });
                });
                let moved = owner.clone();
                let view_id = window.current_view();
                window.on_mouse_event(move |event:&gpui::MouseMoveEvent, phase, window, cx| {
                    if phase == gpui::DispatchPhase::Capture {
                        if near != (window.is_window_hovered() && edge.contains(&event.position)) { cx.notify(view_id); }
                        return;
                    }
                    if !dragging && event.pressed_button != Some(gpui::MouseButton::Left) { return; }
                    let _ = moved.update(cx, |host, cx| {
                        if host.panes.get(pane).is_some_and(|state| state.id == id && state.scrollbar_drag.is_some()) && !host.hidden && !host.closed {
                            if event.pressed_button != Some(gpui::MouseButton::Left) {
                                host.panes[pane].scrollbar_drag = None;
                                cx.notify();
                                return;
                            }
                            host.drag_pane_scrollbar(pane, event.position.y, track, f32::from(thumb.size.height), cx);
                            cx.stop_propagation();
                        }
                    });
                });
            },
        ).absolute().right_0().top_0().w(px(12.0)).h_full()
    }
    pub(crate) fn update_outline_layout(&mut self, width: f32, percent: f32, outline_width: f32, cx: &mut Context<Self>) {
        // 左栏大纲不占正文留白，也不受右侧浮层的空间阈值控制。
        let settings = cx.global::<Settings>();
        if settings.document_navigation_layout != crate::settings::DocumentNavigationLayout::RightOutline { return; }
        let layout = match self.outline_layout.for_area(width, percent, self.columns_mode(), outline_width) {
            narrow @ (OutlineLayout::Hidden | OutlineLayout::ManualOverlay) => narrow.with_manual_open(settings.right_outline_open),
            visible => visible,
        };
        if layout != self.outline_layout {
            self.outline_layout = layout;
            cx.notify();
        }
    }

    fn render_pane(&self, pane:usize, cx:&Context<Self>) -> gpui::AnyElement {
        let host=cx.entity().downgrade();
        let id=self.panes[pane].id;
        let width=self.panes[pane].layout_width.unwrap_or_else(||f32::from(self.panes[pane].scroll.bounds().size.width));
        let settings=cx.global::<Settings>();
        let padding = self.paper_padding(pane, width);
        let inset = self.number_inset(pane, width, padding, settings);
        let bottom_padding = self.panes[pane].measured_bottom_padding(padding);
        let single_column = !self.mini_layout && !self.compact_pane(pane);
        let scroll_host = host.clone();
        let scroll = self.panes[pane].scroll.clone();
        // 注册在纸面内容之前：冒泡先经过代码块等子控件，再经过此处，最后才到 GPUI 默认滚动。
        // 命中整栏（含留白），不随正文位置移动；缩放仍在捕获阶段处理。
        let scroll_input = gpui::canvas(
            move |_, window, _| window.insert_hitbox(scroll.bounds(), gpui::HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                Self::install_selection_listeners(&scroll_host, pane, id, window);
                let host = scroll_host.clone();
                let line_height = window.line_height();
                window.on_mouse_event(move |event: &gpui::ScrollEvent, phase, window, cx| {
                    if !hitbox.should_handle_scroll(window) { return; }
                    if phase == gpui::DispatchPhase::Bubble {
                        let gpui::ScrollDelta::Lines(lines) = event.delta else { return; };
                        if event.source != gpui::ScrollSource::Pointer || event.modifiers.shift || lines.x != 0.0
                            || lines.y == 0.0 || event.modifiers.control || event.modifiers.platform { return; }
                        // XInput 的连续轴也可能上报行增量；保留细粒度事件的原始节奏。
                        #[cfg(target_os = "linux")]
                        if lines.y.fract() != 0.0 { return; }
                        if !cx.global::<Settings>().smooth_wheel_scrolling { return; }
                        let handled = host.update(cx, |host, cx| {
                            !host.hidden && !host.closed && host.panes.get(pane).is_some_and(|state| state.id == id)
                                && host.smooth_wheel(pane, line_height * lines.y, cx)
                        }).unwrap_or(false);
                        if handled { cx.stop_propagation(); }
                        return;
                    }
                    let settings = cx.global::<Settings>();
                    if !settings.ctrl_wheel_zoom || !(event.modifiers.control || event.modifiers.platform) { return; }
                    let delta = f32::from(event.delta.pixel_delta(px(16.0)).y);
                    let current = (settings.zoom * 100.0).round() as i64;
                    let next = (current + if delta > 0.5 { 5 } else if delta < -0.5 { -5 } else { 0 }).clamp(80, 160);
                    if next != current {
                        let _ = host.update(cx, |host, cx| {
                            if host.panes.get(pane).is_none_or(|state| state.id != id) || host.hidden || host.closed { return; }
                            host.prepare_zoom(Some(event.position), cx);
                            Settings::set(cx, "zoomPercent", serde_json::json!(next));
                        });
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                });
            },
        ).absolute().size_0();
        let overlay = host.clone();
        // 跨片段预编辑要在同一栏的正文上方绘制，不能被活动片段自己的边界裁掉。
        let preedit = gpui::canvas(|_,_,_| (), move |_, _, window, cx| {
            let Some(host) = overlay.upgrade() else { return; };
            let host = host.read(cx);
            let Some(state) = host.panes.get(pane).filter(|state| state.id == id) else { return; };
            let view = state.control.read(cx);
            if view.host.interaction.composing && view.windowed_navigation {
                let others = state.viewport.mounts.iter().filter(|mount| mount.view != state.control)
                    .map(|mount| mount.view.read(cx));
                view.paint_pane_composition(host.total_bytes, state.scroll.bounds(), others, &Theme::ui(cx), window);
            } else if let Some(caret) = view.transfer_caret() {
                crate::layout::paint_box(crate::ui::caret::snapped(caret, window), Theme::ui(cx).caret, 0., None, window);
            }
        }).absolute().size_0();
        let mut document_body = div().child(scroll_input).children(self.pane_children(pane,cx)).child(preedit)
            .w(gpui::relative(if single_column { settings.content_width_percent } else { 1.0 })).mx_auto();
        if inset > 0.0 { document_body = document_body.pl(px(inset)); }
        let shift = self.outline_column_shift(settings);
        if single_column && shift > 0.0 {
            let left = (1.0 - settings.content_width_percent) / 2.0 - shift;
            document_body = document_body.ml(gpui::relative(left.max(0.0)));
        }
        let content=div().on_children_prepainted(move |_,window,cx| {let _=host.update(cx,|host,cx| {
            if host.panes.get(pane).is_some_and(|p|p.id==id) {
                // 首次布局、换行或窗口缩放可能改变留白，按新的滚动范围恢复阅读位置。
                let allocated = f32::from(host.panes[pane].scroll.bounds().size.width);
                if (host.number_inset(pane, allocated, host.paper_padding(pane, allocated), cx.global::<Settings>()) - inset).abs() > 0.5 {
                    // 模式切换预量可能沿用旧栏宽，下一帧必须以实际分配的宽度为准。
                    host.panes[pane].layout_width = None;
                    cx.notify();
                    return;
                }
                if host.panes[pane].measured_bottom_padding(padding) != bottom_padding {
                    cx.notify();
                    return;
                }
                host.pane_prepainted(pane,window,cx);
                host.advance_selection_drag(pane, window, cx);
                if !host.hidden && !host.closed && host.animated_outline_byte(pane).is_some() { window.request_animation_frame(); }
            }
        });})
            .id(("document-pane",id)).size_full().min_w_0().min_h_0().overflow_y_scroll()
            .track_scroll(&self.panes[pane].scroll)
            .pt(padding.top).pb(bottom_padding).pl(padding.left).pr(padding.right)
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |host, event, window, cx| {
                host.paper_mouse_down(pane, event, window, cx);
            }))
            .on_mouse_down(gpui::MouseButton::Right, cx.listener(move |host, event, window, cx| {
                host.paper_mouse_down(pane, event, window, cx);
            }))
            .on_scroll(cx.listener(move |host, event: &gpui::ScrollEvent, _, cx| {
                let vertical = event.delta.pixel_delta(px(16.0)).y != px(0.0)
                    && !event.modifiers.shift && !event.modifiers.control && !event.modifiers.platform;
                host.manual_pane_scroll(pane, vertical, cx);
            })).child(document_body);
        let error=self.panes[pane].load_error.clone().map(|message| {
            div().flex().items_center().px_4().py_2().gap_2().child(div().flex_1().child(message))
                .child(crate::ui::components::button(("retry-pane",id),crate::ui::toolbar_i18n::ToolbarLocale::current(cx).text("reloadExternalShort"),None,crate::ui::components::ButtonKind::Secondary,cx.global::<Theme>())
                    .on_click(cx.listener(move |host,_,_,cx| {host.panes[pane].load_error=None;host.refresh_stale_pane(pane,cx);})))
        });
        let source_only=self.panes[pane].control.read(cx).host.parsed.context.source_only;
        let source_notice=source_only.then(|| div().px_4().py_1().text_size(px(12.0)).text_color(cx.global::<Theme>().muted)
            .child(crate::ui::toolbar_i18n::ToolbarLocale::current(cx).app_text("editor.sourceOnly")));
        div().size_full().flex().flex_col().children(error).children(source_notice)
            .child(div().relative().flex_1().min_h_0().child(content).child(self.pane_scrollbar(pane,cx))).into_any_element()
    }
    /// 模式切换、阅读导航及新邻窗在首帧前测量；只处理当前驻留窗口。
    fn prepare_reading_layouts(&mut self, window:&mut Window, cx:&mut Context<Self>) {
        for pane in 0..self.panes.len() {
            let Some(anchor)=self.panes[pane].reading_restore else {continue;};
            let width=self.panes[pane].layout_width;
            let unmeasured=self.panes[pane].viewport.mounts.iter().any(|mount| mount.view.read(cx).content_bounds().is_none());
            if width.is_none() && !unmeasured {continue;}
            let bounds=self.panes[pane].scroll.bounds();
            let height=if bounds.size.height>px(0.0) {f32::from(bounds.size.height)}
                else {self.panes.iter().map(|pane|f32::from(pane.scroll.bounds().size.height)).fold(0.0_f32,f32::max)};
            if height<=0.0 {continue;}
            let width=width.or_else(|| (bounds.size.width>px(0.0)).then_some(f32::from(bounds.size.width)));
            let settings=cx.global::<Settings>();
            let padding=self.paper_padding(pane, width.unwrap_or_default());
            let content_width=width.map(|width| {
                let content=if self.mini_layout || self.compact_pane(pane) {width-f32::from(padding.left+padding.right)}
                    else {width * settings.content_width_percent};
                let content = content - self.number_inset(pane, width, padding, settings);
                (content*window.scale_factor()).round()/window.scale_factor()
            });
            let views:Vec<_>=self.panes[pane].viewport.mounts.iter().map(|mount|mount.view.clone()).collect();
            let mut located=None;
            for view in views {
                if let Some((stamp,content_height,y))=view.update(cx,|view,cx|view.prepare_reading_layout(content_width,anchor.byte,window,cx)) {
                    self.pane_height(pane,&view,&stamp,content_height,cx);
                    let id=&stamp.identity;
                    if anchor.belongs_to(id, self.total_bytes) {
                        if let Some(y)=y {located=Some((id.from_byte,y));}
                    }
                }
            }
            self.update_pane_cost(pane,cx);
            // 已加载的大纲目标继续由逐帧插值定位，预量邻窗不能提前跳到动画终点。
            if anchor.motion.is_some() {continue;}
            let total=if self.panes[pane].viewport.groups.is_empty() {self.panes[pane].viewport.mounts.first().map_or(0.0,|mount|mount.height)}
                else {self.panes[pane].viewport.heights.total()};
            let padding_top=f32::from(padding.top);
            let padding_bottom=f32::from(paper_bottom_padding(padding, px(total), px(height)));
            let max=(total+padding_top+padding_bottom-height).max(0.0);
            let top=match anchor.edge {
                Some(ReadingEdge::Top)=>0.0,
                Some(ReadingEdge::Bottom)=>max,
                None=> {
                    let Some((from,y))=located else {continue;};
                    let prefix=self.panes[pane].viewport.groups.iter().position(|group|group.from==from)
                        .map_or(0.0,|index|self.panes[pane].viewport.heights.top(index));
                    (padding_top+prefix+y-height*anchor.fraction).clamp(0.0,max)
                }
            };
            self.panes[pane].scroll.set_offset(gpui::point(px(0.0),px(-top)));
        }
    }
    /// 一帧内只做一次：同步各窗格共享的投影，并推进滚轮动画。
    pub(crate) fn sync_panes_frame(&mut self, window:&mut Window, cx:&mut Context<Self>) {
        self.sync_line_numbers(cx);
        self.sync_code_projection(window,cx);
        self.sync_search_marks(cx);
        self.sync_review_marks(cx);
        self.prepare_reading_layouts(window,cx);
        // prepaint 前推进，子控件几何、双栏阅读锚点和预取看到的都是本帧实际位置。
        for pane in 0..self.panes.len() {
            if self.panes[pane].wheel_scroll.is_none() { continue; }
            if self.panes[pane].reveal_selection || self.split_dragging || !cx.global::<Settings>().smooth_wheel_scrolling {
                self.panes[pane].wheel_scroll = None;
                continue;
            }
            self.panes[pane].advance_wheel(Instant::now());
            self.request_pane_sync(pane);
            self.schedule_pane(pane, 16, cx);
            if self.panes[pane].wheel_scroll.is_some() { window.request_animation_frame(); }
        }
    }

    /// 指定组的窗格正文；窗格尚未建立时返回空。
    pub(super) fn group_pane_body(&self, group:u64, cx:&Context<Self>) -> Option<gpui::AnyElement> {
        let index=self.panes.iter().position(|p|p.group==group)?;
        Some(div().flex_1().min_h_0().min_w_0().child(self.render_pane(index,cx)).into_any_element())
    }

    pub(super) fn render_panes(&mut self, window:&mut Window, cx:&mut Context<Self>) -> gpui::AnyElement {
        self.sync_panes_frame(window,cx);
        // 分组期间由工作区逐组排版；这里只会画活动窗格。
        if self.panes.len()==1 || self.has_group_panes() {
            return div().flex_1().min_h_0().child(self.render_pane(self.active_pane,cx)).into_any_element();
        }
        let source_first=cx.global::<Settings>().split_source_first;
        let left=self.panes.iter().position(|p|(p.mode==ViewMode::Source)==source_first).unwrap_or(0);
        let (first,second)=(left,1-left);
        let theme=Theme::ui(cx);
        let divider=crate::ui::components::pane_divider("split-divider", &self.split_focus, self.split_dragging, false, &theme, window)
            .on_mouse_down(gpui::MouseButton::Left,cx.listener(|host,_,window,cx| {
                cx.stop_propagation();
                if host.control.read(cx).prepare_unmount().is_err() {return;}
                for pane in 0..host.panes.len() {host.panes[pane].reading_restore=host.reading_anchor(pane,cx);}
                host.split_dragging=true;window.focus(&host.split_focus, cx);cx.notify();
            }))
            .on_key_down(cx.listener(|host,event:&gpui::KeyDownEvent,_,cx| {
                let step=if event.keystroke.modifiers.shift {0.1}else{0.02};
                match event.keystroke.key.as_str() {
                    "left"=>host.split_ratio=(host.split_ratio-step).max(0.25),
                    "right"=>host.split_ratio=(host.split_ratio+step).min(0.75),
                    "home"=>host.split_ratio=0.25,"end"=>host.split_ratio=0.75,_=>return,
                }
                cx.stop_propagation();cx.notify();
            }));
        div().flex_1().min_h_0().flex().min_w_0()
            .on_mouse_move(cx.listener(move |host,event:&gpui::MouseMoveEvent,_,cx| {
                if !host.split_dragging {return;}
                let (Some(l),Some(r))=(host.panes.get(first),host.panes.get(second)) else {return;};
                let (l,r)=(l.scroll.bounds(),r.scroll.bounds());
                let width=f32::from(r.right()-l.left());
                if width>0.0 {host.split_ratio=(f32::from(event.position.x-l.left())/width).clamp(0.25,0.75);cx.notify();}
            }))
            .on_mouse_up(gpui::MouseButton::Left,cx.listener(|host,_,_,cx|{host.split_dragging=false;cx.notify();}))
            .on_mouse_up_out(gpui::MouseButton::Left,cx.listener(|host,_,_,cx|{host.split_dragging=false;cx.notify();}))
            .child(div().w(gpui::relative(self.split_ratio)).min_w_0().h_full().child(self.render_pane(first,cx)))
            .child(divider)
            .child(div().flex_1().min_w_0().h_full().child(self.render_pane(second,cx))).into_any_element()
    }
}
