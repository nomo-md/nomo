//! 窗口大纲的有界分页投影。正文和折叠树仍由文档会话及结构索引持有。
use super::*;
use crate::settings::{DocumentNavigationLayout, Settings};
use crate::text_document::{StructureIdentity, StructureQuery};
use crate::nomo_mark::session_window::structure_error;
use std::{collections::VecDeque, rc::Rc, time::{Duration, Instant}};

const MAX_PAGES: usize = 8;
const MAX_BYTES: usize = 4 * 1024 * 1024;
// 在总预算内预留候选页、反序列化与换帧期间的旧页引用。
const CACHE_BYTES: usize = MAX_BYTES - 1024 * 1024;

#[derive(Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutlineHeading {
    pub position: usize,
    pub block_id: String,
    pub block_heading_index: u64,
    pub byte: u64,
    pub to_byte: u64,
    pub line: u64,
    pub level: u8,
    #[serde(rename = "title")]
    pub text: String,
    pub collapsed: bool,
    pub has_children: bool,
}
impl OutlineHeading {
    pub fn key(&self) -> String { format!("{}:{}", self.block_id, self.block_heading_index) }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    view_id: String,
    view_generation: u64,
    visible_count: usize,
    projection_complete: bool,
    from_index: usize,
    has_collapsed: Option<bool>,
    has_expandable: Option<bool>,
    rows: Vec<OutlineHeading>,
}

#[derive(Clone)]
struct CachedPage { from: usize, rows: Rc<Vec<OutlineHeading>>, bytes: usize }

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActiveHeading {
    position: Option<usize>,
    byte: Option<u64>,
    until_byte: u64,
    visible_count: usize,
    projection_complete: bool,
}

#[derive(Clone, Default)]
pub(crate) struct OutlineSnapshot {
    pages: Vec<CachedPage>,
    pub count: usize,
    pub complete: bool,
    pub pending: bool,
    pub incomplete: bool,
    pub error: Option<String>,
    pub active_byte: Option<u64>,
    pub revision: u64,
    pub view_generation: u64,
    pub has_collapsed: bool,
    pub has_expandable: bool,
}
impl OutlineSnapshot {
    pub fn row(&self, index: usize) -> Option<&OutlineHeading> {
        self.pages.iter().find_map(|page| index.checked_sub(page.from).and_then(|i| page.rows.get(i)))
    }
    pub fn position(&self, key: &str) -> Option<usize> {
        self.pages.iter().flat_map(|page| page.rows.iter()).find(|row| row.key() == key).map(|row| row.position)
    }
}

#[derive(Default)]
pub(super) struct OutlineState {
    enabled: bool,
    docked: bool,
    fold_policy_dirty: bool,
    default_level: u8,
    reset_level: bool,
    identity: Option<StructureIdentity>,
    view_id: Option<String>,
    view_generation: u64,
    pages: VecDeque<CachedPage>,
    bytes: usize,
    count: usize,
    complete: bool,
    pending: bool,
    incomplete: bool,
    error: Option<String>,
    active_byte: Option<u64>,
    active_position: Option<usize>,
    active_range: std::ops::Range<u64>,
    anchor: Option<u64>,
    fold_anchor: Option<u64>,
    /// 大纲内移动章节后，保留刷新前的滚动位置与高亮锚点，避免大纲视图跳回顶部或自动居中。
    keep_scroll_after_move: Option<(u64, u64)>,
    reading_pane: Option<u64>,
    active_request: super::super::session_window::WindowRequest,
    active_task: Option<gpui::Task<()>>,
    serial: u64,
    has_collapsed: bool,
    has_expandable: bool,
    request: super::super::session_window::WindowRequest,
    refresh_task: Option<gpui::Task<()>>,
    requested_revision: Option<u64>,
    dirty_since: Option<Instant>,
    visible_rows: std::ops::Range<usize>,
    restore_scroll: Option<usize>,
    follow_scroll: Option<usize>,
    navigation_request: super::super::session_window::WindowRequest,
}
impl Drop for OutlineState { fn drop(&mut self) { self.request.cancel(); self.navigation_request.cancel(); self.active_request.cancel(); } }
impl OutlineState {
    fn cancel_active_lookup(&mut self) {
        self.active_request.cancel();
        self.active_task = None;
        self.anchor = None;
        self.fold_anchor = None;
    }
    fn reset_follow(&mut self) {
        self.cancel_active_lookup();
        self.follow_scroll = None;
        self.active_range = 0..0;
    }
    fn begin_fold(&mut self) {
        let anchor = self.anchor;
        self.reset_follow();
        // 折叠只改变标题的可见性。记住正文位置，异步查回父标题时只更新高亮，不打断当前滚动位置。
        self.fold_anchor = anchor;
        self.restore_scroll = None;
    }
    fn apply_active_heading(&mut self, heading: ActiveHeading, current: Option<u64>) {
        self.count = self.count.max(heading.visible_count);
        self.complete |= heading.projection_complete;
        let range = heading.byte.unwrap_or(0)..heading.until_byte;
        let Some(byte) = current.filter(|at| range.contains(at)) else {
            self.anchor = None;
            return;
        };
        self.anchor = Some(byte);
        self.active_range = range;
        self.active_byte = heading.byte;
        let keep_scroll = self.fold_anchor.take() == Some(byte);
        if self.active_position != heading.position {
            self.active_position = heading.position;
            if !keep_scroll {
                self.follow_scroll = heading.position.or_else(|| {
                    (self.reading_pane.is_some() && heading.visible_count > 0).then_some(0)
                });
            }
        }
    }
    fn clear_pages(&mut self) { self.pages.clear(); self.bytes = 0; self.count = 0; self.complete = false; self.has_collapsed = false; self.has_expandable = false; }
    fn insert(&mut self, page: Page) -> Result<(), ControlError> {
        let bytes = std::mem::size_of::<CachedPage>() + page.rows.capacity() * std::mem::size_of::<OutlineHeading>()
            + page.rows.iter().map(|h| h.text.capacity() + h.block_id.capacity()).sum::<usize>();
        if bytes > CACHE_BYTES { return Err(ControlError::NeedsContext("单页大纲超过缓存预算".into())); }
        if self.view_generation == page.view_generation {
            self.count = self.count.max(page.visible_count);
            self.complete |= page.projection_complete;
        } else {
            self.view_generation = page.view_generation;
            self.count = page.visible_count;
            self.complete = page.projection_complete;
        }
        if let Some(has_collapsed) = page.has_collapsed { self.has_collapsed = has_collapsed; }
        if let Some(has_expandable) = page.has_expandable { self.has_expandable = has_expandable; }
        if !page.rows.is_empty() {
            if let Some(i) = self.pages.iter().position(|p| p.from == page.from_index) {
                if let Some(old) = self.pages.remove(i) { self.bytes = self.bytes.saturating_sub(old.bytes); }
            }
            while self.pages.len() >= MAX_PAGES || self.bytes + bytes > CACHE_BYTES {
                if let Some(old) = self.pages.pop_front() { self.bytes = self.bytes.saturating_sub(old.bytes); } else { break; }
            }
            self.bytes += bytes;
            self.pages.push_back(CachedPage { from: page.from_index, rows: Rc::new(page.rows), bytes });
        } else if page.from_index < page.visible_count {
            return Err(ControlError::NeedsContext("大纲页没有返回可显示的标题".into()));
        }
        Ok(())
    }
    fn replace_page(&mut self, page: Page) -> Result<(), ControlError> {
        let mut next = Self::default();
        next.insert(page)?;
        // 候选页全部验证后交换；不把不同 revision 的分页混在同一列表。
        self.pages = std::mem::take(&mut next.pages);
        self.bytes = next.bytes;
        self.count = next.count;
        self.complete = next.complete;
        self.view_generation = next.view_generation;
        self.has_collapsed = next.has_collapsed;
        self.has_expandable = next.has_expandable;
        Ok(())
    }
}

fn query_error(error: impl std::fmt::Display) -> ControlError { ControlError::HostFailure(error.to_string()) }
fn read_page(port: &NativeWindowPort, identity: &StructureIdentity, view: &str, from: usize, generation: Option<u64>) -> Result<(Page, bool), ControlError> {
    let response = port.manager.query_structure(&port.owner, identity.clone(), StructureQuery::OutlineView {
        view_id: view.into(), from_index: from as u64, view_generation: generation,
    }).map_err(structure_error)?;
    let incomplete = !response.semantic_complete;
    let page = response.items.into_iter().next().ok_or_else(|| query_error("大纲页缺少结果"))?;
    Ok((serde_json::from_value(page).map_err(query_error)?, incomplete))
}

enum OutlinePageTarget {
    Refresh { from: usize, anchor: Option<(String, u64)> },
    Fold(std::ops::Range<usize>),
}

fn read_refresh_page(port: &NativeWindowPort, identity: &StructureIdentity, view: &str,
    target: OutlinePageTarget, request: &super::super::session_window::WindowRequest) -> Result<(Page, bool), ControlError> {
    let (page, incomplete) = read_page(port, identity, view, 0, None)?;
    let (mut target, anchor, required_end) = match target {
        OutlinePageTarget::Refresh { from, anchor } => (from, anchor, 0),
        // 单个标题收展不改变它及之前的行号。先覆盖原视口再换页，避免列表按首页高度跳回去。
        OutlinePageTarget::Fold(rows) => {
            if page.rows.len() >= rows.end || (page.projection_complete && page.rows.len() == page.visible_count) {
                return Ok((page, incomplete));
            }
            (rows.start, None, rows.end)
        }
    };
    if target == 0 || page.visible_count == 0 { return Ok((page, incomplete)); }
    let required_rows = required_end.saturating_sub(target);
    let flags = (page.has_collapsed, page.has_expandable);
    drop(page);
    let started = Instant::now();
    loop {
        request.check()?;
        if started.elapsed() > Duration::from_secs(30) { return Err(ControlError::NeedsContext("大纲定位尚未完成，可重试".into())); }
        if let Some((key, byte)) = &anchor {
            let located = port.manager.query_structure(&port.owner, identity.clone(), StructureQuery::LocateOutline {
                view_id: view.into(), heading_id: key.clone(), byte: *byte, parent: false,
            }).map_err(structure_error)?;
            if let Some(index) = located.items.first().and_then(|item| item["position"].as_u64()) {
                target = index as usize;
            } else if !located.items.first().is_some_and(|item| item["complete"] == true) { continue; }
        }
        let (mut page, incomplete) = read_page(port, identity, view, target, None)?;
        // 收起末尾子树会使视口上移，换页时一并取回补到顶部的标题。
        let last_start = page.visible_count.saturating_sub(required_rows.max(1));
        if page.projection_complete && target > last_start {
            target = last_start;
            continue;
        }
        if !page.projection_complete && (page.rows.is_empty() || page.visible_count < required_end) { continue; }
        page.has_collapsed = flags.0; page.has_expandable = flags.1;
        return Ok((page, incomplete));
    }
}

impl DocumentHost {
    pub(crate) fn outline_snapshot(&self) -> OutlineSnapshot {
        let s = &self.queries.outline_state;
        OutlineSnapshot { pages: s.pages.iter().cloned().collect(), count: s.count, complete: s.complete,
            pending: s.pending, incomplete: s.incomplete, error: s.error.clone(), active_byte: s.active_byte,
            revision: s.identity.as_ref().map_or(0, |id| id.revision), view_generation: s.view_generation,
            has_collapsed: s.has_collapsed, has_expandable: s.has_expandable }
    }
    pub(crate) fn set_outline_enabled(&mut self, enabled: bool, level: u8, cx: &mut Context<Self>) {
        let level = level.clamp(1, 6);
        let changed = self.queries.outline_state.enabled != enabled;
        let level_changed = self.queries.outline_state.default_level != 0 && self.queries.outline_state.default_level != level;
        self.queries.outline_state.enabled = enabled;
        self.queries.outline_state.default_level = level;
        if level_changed { self.queries.outline_state.reset_level = true; }
        if !enabled {
            if changed { self.suspend_outline(cx); }
            return;
        }
        let docked = cx.global::<Settings>().document_navigation_layout != DocumentNavigationLayout::RightOutline;
        let layout_changed = self.queries.outline_state.docked != docked;
        if layout_changed {
            self.suspend_outline(cx);
            let state = &mut self.queries.outline_state;
            state.docked = docked;
            state.fold_policy_dirty = true;
            state.requested_revision = None;
            state.active_byte = None;
            state.active_position = None;
        }
        if self.hidden || self.closed || self.mini_layout || self.queries.outline_state.pending { return; }
        if changed || layout_changed || (self.queries.outline_state.identity.is_none() && self.queries.outline_state.error.is_none()) {
            self.schedule_outline_refresh(true, cx);
        }
        // 复用同修订缓存时不会走刷新回调，仍需应用隐藏期间变更的默认层级。
        if self.queries.outline_state.reset_level && !self.queries.outline_state.pending
            && self.queries.outline_state.identity.as_ref().is_some_and(|id| id.revision == self.status().revision) {
            self.queries.outline_state.reset_level = false;
            self.set_outline_level(level, cx);
        }
    }

    fn suspend_outline(&mut self, cx: &mut Context<Self>) {
        self.cancel_outline_navigation(cx);
        let state = &mut self.queries.outline_state;
        // 在途查询可能已经修改磁盘折叠投影；重新显示时必须核对，不能只看正文修订。
        if state.pending || state.error.is_some() { state.requested_revision = None; }
        state.request.cancel(); state.request = Default::default(); state.serial += 1;
        state.navigation_request.cancel(); state.navigation_request = Default::default();
        state.refresh_task = None; state.dirty_since = None;
        state.reset_follow();
        state.pending = false; state.error = None;
        // 隐藏只停任务，保留原有页数/字节预算内的标题和滚动位置；关闭文档才释放。
    }
    pub(crate) fn retry_outline(&mut self, cx: &mut Context<Self>) {
        self.queries.outline_state.error = None;
        self.queries.outline_state.requested_revision = None;
        self.schedule_outline_refresh(true, cx);
    }
    pub(crate) fn take_outline_scroll(&mut self) -> Option<usize> { self.queries.outline_state.restore_scroll.take() }
    pub(crate) fn take_outline_follow_scroll(&mut self) -> Option<usize> { self.queries.outline_state.follow_scroll.take() }
    pub(super) fn suspend_outline_for_mini(&mut self, active: bool, cx: &mut Context<Self>) {
        let revision = self.status().revision;
        let state = &mut self.queries.outline_state;
        if active {
            // 保留原有页数/字节预算内的投影，隐藏期间取消查询与定位，不额外复制正文。
            if state.pending { state.requested_revision = None; }
            state.request.cancel(); state.request = Default::default(); state.serial += 1;
            state.navigation_request.cancel(); state.navigation_request = Default::default();
            state.refresh_task = None; state.pending = false;
            state.reset_follow();
        } else if state.enabled && (state.identity.is_none() || state.requested_revision != Some(revision)) {
            self.schedule_outline_refresh(true, cx);
        }
    }
    pub(super) fn close_outline(&mut self, cx: &mut Context<Self>) {
        self.cancel_outline_navigation(cx);
        let state = &mut self.queries.outline_state;
        state.request.cancel(); state.serial += 1; state.reset_follow();
        state.navigation_request.cancel(); state.refresh_task = None; state.requested_revision = None;
        state.dirty_since = None; state.visible_rows = 0..0; state.restore_scroll = None; state.keep_scroll_after_move = None;
        state.pending = false; state.identity = None; state.error = None; state.active_byte = None; state.active_position = None; state.reset_level = false;
        state.clear_pages();
        if let Some(view) = state.view_id.take() {
            let port = self.port.clone();
            cx.background_executor().spawn(async move { let _ = port.manager.close_structure_outline(&port.owner, &port.document_id, &view); }).detach();
        }
    }
    pub(super) fn refresh_outline(&mut self, cx: &mut Context<Self>) {
        self.schedule_outline_refresh(false, cx);
    }
    fn schedule_outline_refresh(&mut self, immediate: bool, cx: &mut Context<Self>) {
        if self.hidden || self.closed || self.mini_layout || !self.queries.outline_state.enabled { return; }
        let revision = self.status().revision;
        if self.queries.outline_state.requested_revision == Some(revision) { return; }
        let waiting = self.control.read(cx).host.parsed.context.pending_references;
        let state = &mut self.queries.outline_state;
        state.request.cancel(); state.request = Default::default(); state.serial += 1;
        state.navigation_request.cancel(); state.refresh_task = None;
        state.reset_follow(); state.error = None;
        state.pending = true;
        // 主动打开不等待无关的首屏引用，也不走输入防抖；查询仍在后台按需执行。
        if !immediate && waiting && state.identity.is_none() { state.requested_revision = None; return; }
        state.requested_revision = Some(revision);
        if state.keep_scroll_after_move.is_some_and(|(rev, _)| rev != revision) {
            state.keep_scroll_after_move = None;
        }
        let immediate = immediate || state.keep_scroll_after_move.is_some_and(|(rev, _)| rev == revision);
        if immediate || state.identity.is_none() {
            state.dirty_since = None;
            self.load_outline_refresh(cx);
            cx.notify();
            return;
        }
        let serial = state.serial;
        let dirty = *state.dirty_since.get_or_insert_with(Instant::now);
        let delay = Duration::from_millis(300).min(Duration::from_millis(900).saturating_sub(dirty.elapsed()));
        state.refresh_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |host, cx| {
                if host.hidden || host.closed || host.status().revision != revision || host.queries.outline_state.serial != serial { return; }
                host.queries.outline_state.dirty_since = Some(Instant::now());
                host.load_outline_refresh(cx);
            });
        }));
        cx.notify();
    }
    fn load_outline_refresh(&mut self, cx: &mut Context<Self>) {
        let state = &self.queries.outline_state;
        let request = state.request.clone(); let serial = state.serial;
        let old_view = state.view_id.clone(); let level = state.default_level;
        let docked = state.docked;
        let apply_fold_policy = state.fold_policy_dirty || (docked && old_view.is_none());
        let from = state.visible_rows.start;
        let revision = self.status().revision;
        let preserve_scroll = state.keep_scroll_after_move.is_some_and(|(rev, _)| rev == revision);
        let anchor = (!preserve_scroll).then(|| {
            state.pages.iter().find_map(|page| from.checked_sub(page.from).and_then(|i| page.rows.get(i)))
                .map(|row| (row.key(), row.byte))
        }).flatten();
        let active = state.active_byte;
        let active_key = state.pages.iter().flat_map(|page| page.rows.iter()).find(|row| Some(row.byte) == active).map(OutlineHeading::key);
        let port = self.port.clone();
        cx.spawn(async move |this, cx| {
            let worker_port = port.clone();
            let task = cx.background_executor().spawn(async move {
                request.check()?;
                let identity = worker_port.ready_index(revision, &request)?;
                let created = old_view.is_none();
                let view = if let Some(view) = old_view { view } else {
                    let response = worker_port.manager.query_structure(&worker_port.owner, identity.clone(), StructureQuery::OpenOutline { default_level: level }).map_err(structure_error)?;
                    response.items.first().and_then(|item| item["viewId"].as_str()).ok_or_else(|| query_error("大纲视图缺少身份"))?.to_owned()
                };
                let result = (|| {
                    request.check()?;
                    if apply_fold_policy {
                        worker_port.manager.query_structure(&worker_port.owner, identity.clone(), StructureQuery::SetOutlineRootFoldable {
                            view_id: view.clone(), foldable: !docked, serial,
                        }).map_err(structure_error)?;
                        request.check()?;
                    }
                    let target = OutlinePageTarget::Refresh { from, anchor };
                    let (page, incomplete) = read_refresh_page(&worker_port, &identity, &view, target, &request)?;
                    request.check()?;
                    Ok::<_, ControlError>((identity, page, incomplete))
                })();
                if result.is_err() && created { let _ = worker_port.manager.close_structure_outline(&worker_port.owner, &worker_port.document_id, &view); }
                result.map(|value| (value, created))
            });
            let result = task.await;
            let cleanup = result.as_ref().ok().filter(|(_, created)| *created).map(|((_, page, _), _)| page.view_id.clone());
            let accepted = this.update(cx, |host, cx| {
                if host.hidden || host.closed || !host.queries.outline_state.enabled || host.queries.outline_state.serial != serial || host.status().revision != revision { return false; }
                if host.queries.outline_state.visible_rows.start != from {
                    host.queries.outline_state.requested_revision = None;
                    host.refresh_outline(cx);
                    return false;
                }
                let state = &mut host.queries.outline_state; state.pending = false;
                match result {
                    Ok(((identity, page, incomplete), _)) => {
                        let view = page.view_id.clone(); let restored = page.from_index;
                        let active = active_key.as_ref().and_then(|key| page.rows.iter().find(|row| row.key() == *key)).map(|row| row.byte);
                        state.view_id = Some(view);
                        match state.replace_page(page) {
                            Ok(()) => {
                                state.identity = Some(identity); state.incomplete = incomplete;
                                state.fold_policy_dirty = false;
                                state.active_byte = active; state.anchor = None; state.dirty_since = None;
                                let moved = state.keep_scroll_after_move.take().filter(|(rev, _)| *rev == revision);
                                if let Some((_, moved_byte)) = moved {
                                    // 大纲移动章节后保持原滚动位置；仅在总行数减少导致原顶行越界时向上夹紧。
                                    state.fold_anchor = Some(moved_byte);
                                    if restored < from { state.restore_scroll = Some(restored); }
                                } else if restored != from {
                                    state.restore_scroll = Some(restored);
                                }
                            }
                            Err(error) => state.error = Some(error.to_string()),
                        }
                    }
                    Err(ControlError::Stale) => {},
                    Err(error) => state.error = Some(error.to_string()),
                }
                let reset = state.reset_level && state.identity.is_some();
                let level = state.default_level; state.reset_level = false;
                if reset { host.set_outline_level(level, cx); }
                cx.notify(); true
            }).unwrap_or(false);
            if !accepted { if let Some(view) = cleanup { cx.background_executor().spawn(async move { let _ = port.manager.close_structure_outline(&port.owner, &port.document_id, &view); }).await; } }
        }).detach();
    }
    pub(crate) fn request_outline_page(&mut self, from: usize, visible_rows: usize, cx: &mut Context<Self>) {
        let revision = self.status().revision;
        let s = &mut self.queries.outline_state;
        s.visible_rows = from..from.saturating_add(visible_rows);
        if s.pending || !s.enabled || s.error.is_some() || self.hidden || self.mini_layout { return; }
        let end = s.visible_rows.end.min(s.count);
        let missing = (from..end).find(|index| !s.pages.iter().any(|p| *index >= p.from && *index < p.from + p.rows.len()));
        let from = match missing {
            Some(index) => index,
            None if !s.complete && from.saturating_add(visible_rows.max(20)) >= s.count => s.count,
            None => return,
        };
        let (Some(identity), Some(view)) = (s.identity.clone(), s.view_id.clone()) else { return; };
        if identity.revision != revision { return; }
        let serial = s.serial; let generation = s.view_generation; let request = s.request.clone(); let revision = identity.revision; s.pending = true;
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move { request.check()?; let result = read_page(&port, &identity, &view, from, Some(generation))?; request.check()?; Ok::<_, ControlError>(result) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                if host.hidden || host.closed || host.status().revision != revision || host.queries.outline_state.serial != serial { return; }
                let s = &mut host.queries.outline_state; s.pending = false;
                match result { Ok((page, incomplete)) => { s.incomplete = incomplete; if let Err(error) = s.insert(page) { s.error = Some(error.to_string()); } }, Err(ControlError::Stale) => {}, Err(error) => s.error = Some(error.to_string()) }
                let reset = s.reset_level; let level = s.default_level; s.reset_level = false;
                if reset { host.set_outline_level(level, cx); }
                cx.notify();
            });
        }).detach();
    }
    pub(crate) fn set_outline_fold(&mut self, heading: &OutlineHeading, cx: &mut Context<Self>) {
        if self.queries.outline_state.docked && heading.level == 1 { return; }
        self.mutate_outline(StructureQuery::SetOutlineFold { view_id: self.queries.outline_state.view_id.clone().unwrap_or_default(), heading_id: heading.key(), collapsed: !heading.collapsed }, cx);
    }
    pub(crate) fn navigate_outline_entry(&mut self, heading: &OutlineHeading, revision: u64, cx: &mut Context<Self>) {
        let state = &mut self.queries.outline_state;
        state.navigation_request.cancel(); state.navigation_request = Default::default();
        if self.status().revision == revision { self.reveal_outline_heading(heading.byte, revision, cx); return; }
        if self.hidden || self.closed || !self.ready_for_session_action(cx) { return; }
        // 旧投影解析会复核滚动位置，先停下上次动画，避免把程序滚动误判为用户取消。
        self.cancel_pane_animation(self.active_pane);
        self.cancel_outline_navigation(cx);
        // 刷新期间仍可点击旧标题，但必须在当前索引按身份解析，绝不沿用旧字节坐标。
        let request = self.queries.outline_state.navigation_request.clone();
        let completion = request.clone();
        let revision = self.status().revision; let key = heading.key(); let port = self.port.clone();
        let pane = self.active_pane; let pane_id = self.panes[pane].id;
        let selection = self.selection(cx); let offset = self.panes[pane].scroll.offset();
        let task = cx.background_executor().spawn(async move {
            let identity = port.ready_index(revision, &request)?;
            request.check()?;
            let response = port.manager.query_structure(&port.owner, identity,
                StructureQuery::Resolve { namespace: "heading".into(), key }).map_err(structure_error)?;
            request.check()?;
            let byte = response.items.first().and_then(|item| item["fromByte"].as_u64());
            Ok::<_, ControlError>(byte)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                if completion.check().is_err() || host.hidden || host.closed || host.status().revision != revision || host.active_pane != pane
                    || host.panes[pane].id != pane_id || host.panes[pane].scroll.offset() != offset || host.selection(cx) != selection { return; }
                match result {
                    Ok(Some(byte)) => host.reveal_outline_heading(byte, revision, cx),
                    Ok(None) => host.report(ControlError::NeedsContext("标题已变化，请在更新后的大纲中选择".into()), cx),
                    Err(ControlError::Stale) => {},
                    Err(error) => host.report(error, cx),
                }
            });
        }).detach();
    }
    pub(crate) fn move_outline_section(&mut self, source: &OutlineHeading, target: &OutlineHeading, placement: crate::text_document::markdown_session::OutlinePlacement, revision: u64, cx: &mut Context<Self>) {
        use crate::text_document::markdown_session::OutlinePlacement;
        if self.status().revision != revision { self.report(ControlError::Stale, cx); return; }
        let destination = match placement { OutlinePlacement::Before => target.byte, _ => target.to_byte };
        if source.level == target.level + u8::from(matches!(placement, OutlinePlacement::Inside))
            && (destination == source.byte || destination == source.to_byte) { return; }
        if !self.ready_for_session_action(cx) { self.report(ControlError::NeedsContext("编辑器正忙，暂时不能移动章节。".into()), cx); return; }
        if self.control.read(cx).host.presentation != Presentation::Editable { self.report(ControlError::ReadOnly, cx); return; }
        let Some(identity) = self.queries.outline_state.identity.clone().filter(|id| id.revision == revision) else { self.report(ControlError::Stale, cx); return; };
        let selected = self.selection(cx);
        let operation = format!("outline-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
        let move_request = crate::text_document::markdown_session::OutlineMove { identity, source: source.key(), target: target.key(), placement, operation,
            selection: Some(crate::text_document::MarkdownSelection { anchor_byte: selected.anchor_byte, head_byte: selected.head_byte }) };
        let request = self.begin_session_action(cx);
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            request.check()?;
            let moved = match port.manager.move_outline_section(&port.owner, move_request) {
                Ok(moved) => moved,
                Err(error) if error.code == "outline-no-change" => return Ok(None),
                Err(error) => return Err(query_error(error)),
            };
            let loaded = port.load_group(moved.status.revision, moved.byte, None, &request)?;
            Ok::<_, ControlError>(Some((loaded, moved.byte)))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                host.navigating = false;
                match result.and_then(|moved| moved.map(|(loaded, byte)| {
                    host.queries.outline_state.keep_scroll_after_move = Some((loaded.input.revision, byte));
                    host.install(loaded, Some(DocumentSelection::caret(byte)), cx)
                }).transpose()) {
                    Ok(Some(())) => host.message = "章节已移动".into(),
                    Ok(None) => {},
                    Err(error) => { host.queries.outline_state.keep_scroll_after_move = None; host.refresh_status(cx); host.action_failed(error, cx); },
                }
                cx.notify();
            });
        }).detach();
    }
    pub(crate) fn set_outline_level(&mut self, level: u8, cx: &mut Context<Self>) {
        self.mutate_outline(StructureQuery::SetOutlineLevel { view_id: self.queries.outline_state.view_id.clone().unwrap_or_default(), level: level.clamp(1, 6) }, cx);
    }
    fn mutate_outline(&mut self, query: StructureQuery, cx: &mut Context<Self>) {
        let revision = self.status().revision;
        let s = &mut self.queries.outline_state;
        if s.pending || self.hidden { return; }
        let (Some(identity), Some(view)) = (s.identity.clone(), s.view_id.clone()) else { return; };
        if identity.revision != revision { return; }
        // 折叠查询期间继续显示旧投影，成功后再一次性交换，避免整张大纲闪为空状态。
        s.begin_fold();
        let rows = if matches!(query, StructureQuery::SetOutlineFold { .. }) {
            // 与过渡动画比较新旧标题时的前后一行缓冲对齐。
            s.visible_rows.start.saturating_sub(1)..s.visible_rows.end.saturating_add(1)
        } else { 0..0 };
        s.serial += 1; let serial = s.serial; let request = s.request.clone(); let revision = identity.revision; s.pending = true; s.error = None;
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            request.check()?;
            port.manager.query_structure(&port.owner, identity.clone(), query).map_err(structure_error)?;
            request.check()?;
            let result = read_refresh_page(&port, &identity, &view, OutlinePageTarget::Fold(rows), &request)?;
            request.check()?;
            Ok::<_, ControlError>(result)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                if host.hidden || host.closed || host.status().revision != revision || host.queries.outline_state.serial != serial { return; }
                let s = &mut host.queries.outline_state; s.pending = false;
                match result { Ok((page, incomplete)) => { if let Err(error) = s.replace_page(page) { s.error = Some(error.to_string()); } else { s.incomplete = incomplete; } }, Err(ControlError::Stale) => {}, Err(error) => s.error = Some(error.to_string()) }
                let reset = s.reset_level; let level = s.default_level; s.reset_level = false;
                if reset { host.set_outline_level(level, cx); }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }
    pub(super) fn outline_follow_reading(&mut self, pane: u64) {
        let state = &mut self.queries.outline_state;
        if state.reading_pane != Some(pane) {
            state.reading_pane = Some(pane);
            state.cancel_active_lookup();
            state.follow_scroll = None;
        }
    }

    pub(super) fn outline_follow_input(&mut self) {
        let state = &mut self.queries.outline_state;
        if state.reading_pane.take().is_some() {
            state.cancel_active_lookup();
            state.follow_scroll = None;
        }
    }

    pub(super) fn outline_follows_reading(&self, pane: u64) -> bool {
        self.queries.outline_state.enabled && self.queries.outline_state.reading_pane == Some(pane)
    }

    pub(crate) fn follow_outline(&mut self, cx: &mut Context<Self>) {
        if let Some(pane) = self.queries.outline_state.reading_pane {
            if !self.panes.iter().any(|state| state.id == pane) {
                self.outline_follow_reading(self.panes[self.active_pane].id);
            }
        }
        let Some(byte) = self.outline_follow_byte(cx) else { return; };
        let revision = self.status().revision;
        let s = &mut self.queries.outline_state;
        if !s.enabled || self.hidden || self.closed || self.mini_layout || s.error.is_some()
            || s.anchor == Some(byte) { return; }
        let (Some(identity), Some(view_id)) = (s.identity.clone(), s.view_id.clone()) else { return; };
        if identity.revision != revision { return; }
        if s.pending && s.active_task.is_none() { return; }
        if s.active_range.contains(&byte) {
            s.cancel_active_lookup();
            s.anchor = Some(byte);
            if s.reading_pane.is_none() { s.follow_scroll = s.active_position; }
            return;
        }
        // 连续滚动时只保留一个查询；完成后核对最新的阅读位置。
        s.anchor = Some(byte);
        if s.active_task.is_some() { return; }
        s.active_request = Default::default();
        let request = s.active_request.clone();
        let completion = request.clone();
        let view_generation = s.view_generation;
        let port = self.port.clone();
        let task = cx.spawn(async move |this, cx| {
            let task = cx.background_executor().spawn(async move {
                let started = Instant::now();
                while started.elapsed() < Duration::from_secs(30) {
                    request.check()?;
                    let response = port.manager.query_structure(&port.owner, identity.clone(), StructureQuery::OutlineAtByte {
                        view_id: view_id.clone(), view_generation, byte,
                    }).map_err(structure_error)?;
                    if let Some(item) = response.items.into_iter().next() {
                        return serde_json::from_value::<ActiveHeading>(item).map_err(query_error).map(Some);
                    }
                }
                Ok(None)
            });
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                let current = host.outline_follow_byte(cx);
                let s = &mut host.queries.outline_state;
                if completion.is_cancelled() || host.hidden || host.closed || host.metadata.status.revision != revision
                    || s.view_generation != view_generation { return; }
                s.active_task = None;
                if let Ok(Some(heading)) = result {
                    s.apply_active_heading(heading, current);
                } else if current != Some(byte) {
                    s.anchor = None;
                }
                cx.notify();
            });
        });
        self.queries.outline_state.active_task = Some(task);
    }

    fn outline_follow_byte(&self, cx: &gpui::App) -> Option<u64> {
        match self.queries.outline_state.reading_pane {
            Some(pane) => self.outline_reading_byte(pane, cx),
            None => Some(self.selection(cx).head_byte),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floating_outline_fold_updates_highlight_without_scrolling_until_the_document_moves() {
        let mut state = OutlineState::default();
        state.anchor = Some(45);
        state.active_position = Some(4);
        state.active_byte = Some(40);
        state.follow_scroll = Some(4);
        let heading = |position, byte, until_byte, visible_count| ActiveHeading {
            position: Some(position), byte: Some(byte), until_byte, visible_count, projection_complete: true,
        };
        for (position, byte, until, count) in [(2, 20, 80, 3), (4, 40, 50, 8)] {
            state.begin_fold();
            assert_eq!(state.follow_scroll, None);
            state.apply_active_heading(heading(position, byte, until, count), Some(45));
            assert_eq!(state.active_position, Some(position));
            assert_eq!(state.active_byte, Some(byte));
            assert_eq!(state.follow_scroll, None);
        }
        // 查询还在进行时正文已滚到别的标题，仍应跟随新的阅读位置。
        state.begin_fold();
        state.apply_active_heading(heading(4, 40, 50, 8), Some(75));
        assert_eq!(state.anchor, None);
        state.apply_active_heading(heading(7, 70, 80, 8), Some(75));
        assert_eq!(state.follow_scroll, Some(7));
    }

    #[test]
    fn outline_move_keeps_scroll_position_until_user_navigates() {
        let mut state = OutlineState::default();
        state.active_position = Some(12);
        state.active_byte = Some(120);
        // 移动后设置 fold_anchor 指向新光标字节：高亮更新到新位置，但不触发大纲自动滚动。
        state.fold_anchor = Some(300);
        state.apply_active_heading(
            ActiveHeading {
                position: Some(30),
                byte: Some(300),
                until_byte: 350,
                visible_count: 60,
                projection_complete: true,
            },
            Some(300),
        );
        assert_eq!(state.active_position, Some(30));
        assert_eq!(state.active_byte, Some(300));
        assert_eq!(state.follow_scroll, None);
    }

    #[test]
    fn floating_outline_fold_keeps_the_visible_rows_across_page_boundaries() {
        let root = tempfile::tempdir().unwrap();
        let mut source = String::new();
        for index in 0..550 {
            source.push_str(&format!("# Heading {index}\n\n"));
            if index == 515 { source.push_str("## Child\n\n"); }
        }
        let port = NativeWindowPort::open(root.path().to_owned(), "outline-fold".into(), None, Some(source)).unwrap();
        let request = Default::default();
        let identity = port.ready_index(port.status().unwrap().revision, &request).unwrap();
        let query = |query| port.manager.query_structure(&port.owner, identity.clone(), query).unwrap();
        let view = query(StructureQuery::OpenOutline { default_level: 6 }).items[0]["viewId"].as_str().unwrap().to_owned();
        let read = || read_refresh_page(&port, &identity, &view, OutlinePageTarget::Fold(505..525), &request).unwrap().0;
        let before = read();
        assert_eq!(before.from_index, 505);
        assert_eq!(before.rows[10].text, "Heading 515");
        assert_eq!(before.rows[11].text, "Child");
        query(StructureQuery::SetOutlineFold {
            view_id: view.clone(), heading_id: before.rows[10].key(), collapsed: true,
        });
        let after = read();
        assert_eq!(after.from_index, 505);
        assert_eq!(after.rows[10].key(), before.rows[10].key());
        assert_eq!(after.rows[11].text, "Heading 516");
        assert_eq!(after.has_collapsed, Some(true));
        port.close(true).unwrap();
    }

    #[test]
    fn outline_heading_caret_uses_title_content_in_semantic_mode() {
        use super::super::session_actions::outline_heading_caret;
        let source = "Intro\r\n\r\n  ## 中文 **Bold** ###\r\n\r\nSetext Title\r\n============\r\n";
        let base = 8192;
        let total = base + source.len() as u64;
        let parsed = crate::nomo_mark::parse::ParsedWindow::parse(DocumentWindow {
            document_id: "outline-caret".into(), revision: 0, from_byte: base, to_byte: total,
            text: source.into(), inline_templates: Vec::new(),
        }, "outline-caret", 0, WindowContext::Complete).unwrap();
        let atx = base + source.find("  ##").unwrap() as u64;
        let setext = base + source.find("Setext Title").unwrap() as u64;
        assert_eq!(outline_heading_caret(ViewMode::Semantic, &parsed, atx, total), Some(DocumentSelection::caret(base + source.find(" ###").unwrap() as u64)));
        assert_eq!(outline_heading_caret(ViewMode::Source, &parsed, atx, total), Some(DocumentSelection::caret(base + source.find("###\r").unwrap() as u64 + 3)));
        assert_eq!(outline_heading_caret(ViewMode::Semantic, &parsed, setext, total), Some(DocumentSelection::caret(setext + "Setext Title".len() as u64)));
    }

    #[test]
    fn outline_read_from_before_a_list_edit_is_stale_instead_of_a_host_failure() {
        use std::{fs, path::PathBuf, time::{SystemTime, UNIX_EPOCH}};
        let base=PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
            .join(".artifacts/list-followup-20261102/outline-tests");
        fs::create_dir_all(&base).unwrap();
        let root=base.join(format!("stale-{}-{}",std::process::id(),SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        let source="# Heading\n\n1. Alpha\n2. Bravo\n3. Charlie";
        let port=NativeWindowPort::open(root.clone(),"outline-list-test".into(),None,Some(source.into())).unwrap();
        let revision=port.status().unwrap().revision;
        let identity=port.ready_index(revision,&Default::default()).unwrap();
        let response=port.manager.query_structure(&port.owner,identity.clone(),StructureQuery::OpenOutline {default_level:6}).unwrap();
        let view=response.items[0]["viewId"].as_str().unwrap();
        assert!(read_page(&port,&identity,view,0,None).is_ok());
        let parsed=crate::nomo_mark::parse::ParsedWindow::parse(port.read_window(revision,0..source.len() as u64).unwrap(),
            "outline-list-test",0,WindowContext::Complete).unwrap();
        let before=DocumentSelection::caret(source.find("Bravo").unwrap() as u64);
        let change=crate::nomo_mark::commands::apply_semantic(&parsed,before,
            crate::nomo_mark::commands::EditIntent::LinePrefix("1. ".into())).unwrap();
        port.submit(DocumentTransaction {base_revision:revision,operation_id:"cancel-list".into(),history_group_id:"cancel-list".into(),
            edits:change.edits,selection_before:before,selection_after:change.selection,template_update:change.template_update}).unwrap();
        assert!(matches!(read_page(&port,&identity,view,0,None),Err(ControlError::Stale)));
        port.close(true).unwrap();
        drop(port);
        let resolved=root.canonicalize().unwrap();
        assert!(resolved.starts_with(base.canonicalize().unwrap()));
        fs::remove_dir_all(resolved).unwrap();
    }

    fn page(index: usize, title_bytes: usize) -> Page {
        Page { view_id: "test".into(), view_generation: 1, visible_count: 20,
            projection_complete: true, from_index: index, has_collapsed: None, has_expandable: None,
            rows: vec![OutlineHeading { position: index, block_id: format!("block-{index}"), block_heading_index: 0,
                byte: index as u64, to_byte: index as u64 + 1, line: index as u64 + 1, level: 1,
                text: "a".repeat(title_bytes), collapsed: false, has_children: false }] }
    }

    #[test]
    fn outline_cache_enforces_page_and_byte_limits() {
        let mut state = OutlineState::default();
        for index in 0..9 { state.insert(page(index, 16)).unwrap(); }
        assert_eq!(state.pages.len(), MAX_PAGES);
        assert_eq!(state.pages.front().unwrap().from, 1);
        for index in 9..18 { state.insert(page(index, 600_000)).unwrap(); }
        assert!(state.pages.len() <= MAX_PAGES);
        assert!(state.bytes <= MAX_BYTES);
        assert_eq!(state.pages.back().unwrap().from, 17);
        assert!(state.insert(page(19, MAX_BYTES)).is_err());
        state.clear_pages();
        assert!(state.pages.is_empty());
        assert_eq!(state.bytes, 0);
    }
}
