//! 文档级键盘导航沿用会话请求、取消和窗口加载，不建立全文编辑镜像。
use super::*;
use crate::nomo_mark::{navigation::CursorUnit, session_window::WindowRequest};

/// 只读导航任务的结果只能交给发起它的那次选择。已提交的编辑仍必须走会话确认。
pub(super) struct NavigationOrigin {
    identity: WindowIdentity,
    selection: DocumentSelection,
    view: gpui::EntityId,
}

impl NavigationOrigin {
    pub(super) fn capture(host: &DocumentHost, cx: &Context<DocumentHost>) -> Self {
        let control = host.control.read(cx);
        Self { identity: control.host.parsed.identity.clone(), selection: control.host.selection, view: host.control.entity_id() }
    }

    pub(super) fn accept(&self, host: &mut DocumentHost, request: &WindowRequest, cx: &mut Context<DocumentHost>) -> bool {
        if host.closed || request.is_cancelled() { return false; }
        host.navigating = false;
        let current = host.control.read(cx);
        if current.host.parsed.identity == self.identity && self.view == host.control.entity_id()
            && current.host.selection == self.selection && !host.hidden { return true; }
        if current.host.parsed.identity.revision != host.status().revision {
            host.action_failed(ControlError::Stale, cx);
        } else {
            let stale = host.panes[host.active_pane].stale;
            host.control.update(cx, |v, cx| { v.host.set_readonly(stale); cx.notify(); });
            host.message.clear();
            host.schedule_pane(host.active_pane, 0, cx);
            cx.notify();
        }
        false
    }
}

impl DocumentHost {
    // 连续方向键优先交接给已经测量好的相邻窗口，不重复读盘和重新建立视口。
    fn mounted_neighbor(&self, byte: u64, cx: &Context<Self>) -> Option<Entity<NomoMark>> {
        let pane = &self.panes[self.active_pane];
        if pane.stale || pane.viewport.dirty { return None; }
        let revision = self.status().revision;
        pane.viewport.mounts.iter().find_map(|mount| {
            if mount.view == self.control { return None; }
            let view = mount.view.read(cx);
            let id = &view.host.parsed.identity;
            if id.revision != revision || !(id.from_byte..id.to_byte).contains(&byte) || view.content_bounds().is_none() { return None; }
            let index = pane.viewport.groups.binary_search_by_key(&id.from_byte, |g| g.from).ok()?;
            pane.viewport.groups[index].matches_mount(id, false).then(|| mount.view.clone())
        })
    }

    fn mounted_boundary(&self, end: bool, cx: &Context<Self>) -> Option<Entity<NomoMark>> {
        let pane = &self.panes[self.active_pane];
        if pane.stale || pane.viewport.dirty { return None; }
        let revision = self.status().revision;
        pane.viewport.mounts.iter().find_map(|mount| {
            if mount.view == self.control { return None; }
            let view = mount.view.read(cx);
            let id = &view.host.parsed.identity;
            let at_edge = if end { id.to_byte >= self.total_bytes } else { id.from_byte == 0 };
            if id.revision != revision || !at_edge || view.content_bounds().is_none() { return None; }
            let index = pane.viewport.groups.binary_search_by_key(&id.from_byte, |g| g.from).ok()?;
            pane.viewport.groups[index].matches_mount(id, false).then(|| mount.view.clone())
        })
    }

    pub(super) fn document_boundary(&mut self, end: bool, extend: bool, cx: &mut Context<Self>) {
        if !self.ready_for_session_action(cx) { return; }
        let pane = self.active_pane;
        let revision = self.status().revision;
        let current_at_edge = {
            let view = self.control.read(cx);
            let id = &view.host.parsed.identity;
            !self.panes[pane].stale && id.revision == revision
                && if end { id.to_byte >= self.total_bytes } else { id.from_byte == 0 }
        };
        if current_at_edge {
            self.cancel_pane_animation(pane);
            self.control.update(cx, |v, cx| v.move_to_window_edge(end, extend, cx));
            return;
        }
        if let Some(neighbor) = self.mounted_boundary(end, cx) && self.promote(&neighbor, cx) {
            self.cancel_pane_animation(pane);
            neighbor.update(cx, |v, cx| v.move_to_window_edge(end, extend, cx));
            self.focus_pending = true;
            cx.notify();
            return;
        }
        let byte = if end { self.total_bytes } else { 0 };
        let anchor_byte = if extend { self.control.read(cx).host.selection.anchor_byte } else { byte };
        self.load_at(byte, Some(DocumentSelection { anchor_byte, head_byte: byte }), cx);
    }

    pub(super) fn complete_line_selection(&mut self, selection: DocumentSelection, before: bool, after: bool,
        include_ending: bool, cx: &mut Context<Self>) {
        if self.control.read(cx).host.selection != selection || !self.ready_for_session_action(cx) { return; }
        let identity = self.control.read(cx).host.parsed.identity.clone();
        let revision = identity.revision;
        let request = self.begin_session_action(cx);
        let worker_request = request.clone();
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            let selection = port.complete_logical_line(revision, selection, before, after, include_ending, &worker_request)?;
            let loaded = port.load_nearby_group(revision, selection.head_byte, &worker_request)?;
            Ok::<_, ControlError>((loaded, selection))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |host, cx| {
                if host.closed || request.is_cancelled() { return; }
                host.navigating = false;
                let view = host.control.read(cx);
                if view.host.parsed.identity != identity || view.host.selection != selection {
                    host.action_failed(ControlError::Stale, cx);
                    return;
                }
                if let Err(error) = result.and_then(|(loaded, selection)| host.install_window(loaded, Some(selection), true, cx)) {
                    host.action_failed(error, cx);
                }
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn keyboard_boundary(&mut self, unit: CursorUnit, forward: bool, extend: bool, delete: bool, cx: &mut Context<Self>) {
        if (delete && self.editing_locked()) || !self.ready_for_session_action(cx) { return; }
        let before = self.control.read(cx).host.selection;
        if (forward && before.head_byte >= self.total_bytes) || (!forward && before.head_byte == 0) { return; }
        let revision = self.control.read(cx).host.parsed.identity.revision;
        let semantic = self.control.read(cx).effective_mode() == ViewMode::Semantic;
        // 语义布局耗尽可见落点后只能进入邻窗，逐字查询会倒退到本窗隐藏的 #、> 或列表标记里。
        let id = &self.control.read(cx).host.parsed.identity;
        let semantic_target = if semantic && !delete && (id.from_byte..=id.to_byte).contains(&before.head_byte) {
            let identity = &self.control.read(cx).host.parsed.identity;
            if forward {
                if identity.to_byte >= self.total_bytes { return; }
                Some(identity.to_byte)
            } else {
                if identity.from_byte == 0 { return; }
                Some(identity.from_byte - 1)
            }
        } else { None };
        if let Some(next) = semantic_target && let Some(neighbor) = self.mounted_neighbor(next, cx)
            && self.promote(&neighbor, cx) {
            neighbor.update(cx, |v, cx| {
                v.move_to_window_edge(!forward, extend, cx);
                if !extend { v.pending_block_entry = Some(forward); }
            });
            self.focus_pending = true;
            cx.notify();
            return;
        }
        let origin = NavigationOrigin::capture(self, cx);
        let request = self.begin_session_action(cx);
        let pending = request.clone();
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            let next = match semantic_target {
                Some(next) => next,
                None => port.cursor_boundary(revision, before.head_byte, unit, forward, &request)?,
            };
            let mut after = if delete { DocumentSelection::caret(before.head_byte.min(next)) }
                else { DocumentSelection { anchor_byte: if extend { before.anchor_byte } else { next }, head_byte: next } };
            let revision = if delete && next != before.head_byte {
                let selection = DocumentSelection { anchor_byte: before.head_byte, head_byte: next };
                let loaded = port.load_nearby_group(revision, selection.range().start, &request)?;
                let source_only = matches!(&loaded.context, WindowContext::Resolved(context) if context.source_only);
                let (edits,template_update) = if semantic && !source_only {
                    let parsed = crate::nomo_mark::parse::ParsedWindow::parse(loaded.input, "keyboard-delete", 0, loaded.context)?;
                    let edit = crate::nomo_mark::commands::apply_semantic(&parsed, selection, EditIntent::Backspace)?;
                    after = edit.selection;
                    (edit.edits,edit.template_update)
                } else {
                    (vec![SourceEdit { from_byte: selection.range().start, to_byte: selection.range().end, inserted_text: String::new() }],None)
                };
                request.check()?;
                let operation = format!("keyboard-{}-{}",port.document_id,std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
                port.submit(DocumentTransaction { base_revision: revision, operation_id: operation.clone(), history_group_id: operation,
                    edits, selection_before: before, selection_after: after, template_update })?
            } else { revision };
            Ok::<_,ControlError>((port.load_nearby_group(revision,after.head_byte,&request)?,after))
        });
        cx.spawn(async move |this,cx| {
            let result = task.await;
            let _ = this.update(cx,|host,cx| {
                if delete {
                    if host.closed || pending.is_cancelled() { return; }
                    host.navigating = false;
                } else if !origin.accept(host, &pending, cx) { return; }
                match result.and_then(|(loaded,after)|host.install_window(loaded,Some(after),!delete,cx)) {
                    Ok(()) if semantic && !delete => host.control.update(cx, |view, cx| {
                        view.defer_navigation_caret(cx);
                        if !extend { view.pending_block_entry = Some(forward); }
                    }),
                    Ok(()) => {}
                    Err(error) => host.action_failed(error,cx),
                }
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn keyboard_page(&mut self, down: bool, extend: bool, page: bool, cx: &mut Context<Self>) {
        if !self.ready_for_session_action(cx) { return; }
        let Some((x,y,line_height)) = self.control.read(cx).page_origin() else { return; };
        let pane = &self.panes[self.active_pane];
        let identity = &self.control.read(cx).host.parsed.identity;
        if !page && ((down && identity.to_byte >= self.total_bytes) || (!down && identity.from_byte == 0)) {
            self.control.update(cx, |v,cx| v.move_to_window_edge(down, extend, cx));
            return;
        }
        let (byte, limit, fraction) = if page {
            let Ok(current) = pane.viewport.groups.binary_search_by_key(&identity.from_byte, |group| group.from) else {
                self.adjacent(down,extend,cx); return;
            };
            let distance = (f32::from(pane.scroll.bounds().size.height) - line_height).max(line_height);
            let target = (pane.viewport.heights.top(current) + y + if down { distance } else { -distance }).clamp(0.0,(pane.viewport.heights.total()-line_height).max(0.0));
            let index = pane.viewport.heights.at(target);
            let local_y = target - pane.viewport.heights.top(index);
            if index == current {
                self.control.update(cx,|view,cx| view.move_page_to(x,local_y,extend,cx));
                return;
            }
            let Some(group) = pane.viewport.groups.get(index) else { return; };
            let height = (pane.viewport.heights.top(index+1)-pane.viewport.heights.top(index)).max(1.0);
            (group.from, None, (local_y/height).clamp(0.0,1.0))
        } else {
            // 本片段的视觉行已耗尽。估算高度可能仍含尾部留白，不能用它再次选中当前片段。
            let edge = if down { identity.to_byte } else { identity.from_byte };
            let probe = if down {
                if edge >= self.total_bytes { return; }
                edge
            } else {
                let Some(previous) = edge.checked_sub(1) else { return; };
                previous
            };
            let index = pane.viewport.groups.partition_point(|group| group.to <= probe);
            let neighbor = pane.viewport.groups.get(index).filter(|g| !g.is_pending() && g.contains(probe)
                && if down { g.from == edge } else { g.to == edge });
            let (byte, limit) = neighbor.map_or((probe, None), |g| (g.from, Some(g.to)));
            (byte, limit, if down { 0.0 } else { 1.0 })
        };
        let current_start = identity.from_byte;
        let anchor = extend.then_some(self.control.read(cx).host.selection.anchor_byte);
        let revision = self.control.read(cx).host.parsed.identity.revision;
        if let Some(neighbor) = self.mounted_neighbor(byte, cx) && self.promote(&neighbor, cx) {
            neighbor.update(cx, |v, cx| {
                v.defer_page_cursor(x, fraction, anchor, cx);
                if !extend && !page { v.pending_block_entry = Some(down); }
            });
            self.focus_pending = true;
            cx.notify();
            return;
        }
        let origin = NavigationOrigin::capture(self, cx);
        let request: WindowRequest = self.begin_session_action(cx);
        let pending = request.clone();
        let port = self.port.clone();
        let task = cx.background_executor().spawn(async move {
            let loaded = port.load_group(revision, byte, limit, &request)?;
            if !page && !down && loaded.input.to_byte > current_start {
                return port.load_group(revision, loaded.input.from_byte, Some(current_start), &request);
            }
            Ok(loaded)
        });
        cx.spawn(async move |this,cx| {
            let result = task.await;
            let _ = this.update(cx,|host,cx| {
                if !origin.accept(host, &pending, cx) { return; }
                match result.and_then(|loaded|host.install_window(loaded,None,true,cx)) {
                    Ok(()) => host.control.update(cx,|view,cx| {
                        view.defer_page_cursor(x,fraction,anchor,cx);
                        if !extend && !page { view.pending_block_entry = Some(down); }
                    }),
                    Err(error) => host.action_failed(error,cx),
                }
                cx.notify();
            });
        }).detach();
    }
}
