//! 预览只复用标签位置。文档会话、控件和回调始终属于各自的文件。
use super::*;
use crate::text_document::markdown_session::{CloseDisposition, MarkdownStatus, SessionMember};

impl Workspace {
    pub(crate) fn pin_preview_tabs(cx: &mut App) {
        for window in cx.windows().into_iter().filter_map(|handle| handle.downcast::<Workspace>()) {
            let _ = window.update(cx, |workspace, _, cx| {
                for tab in &mut workspace.tabs { tab.preview = false; }
                for open in &mut workspace.opening { open.preview = false; }
                for request in &mut workspace.open_requests.pending { request.preview = false; }
                cx.notify();
            });
        }
    }

    pub(super) fn mount_opened_tab(&mut self, tab: Tab, window: &Window, cx: &mut Context<Self>) -> usize {
        // 文件、模式和阅读位置已准备完毕，才允许释放旧预览。
        if tab.preview && let Some((index, position)) = self.take_preview_slot(tab.key, window, cx) {
            // 拖动排序和组合标签会使展示顺序与宿主下标不同。
            self.comparison.items.insert(position, TabItem::Single(tab.key));
            self.tabs.insert(index, tab);
            return index;
        }
        if self.comparison.item(tab.key).is_none() {
            self.comparison.items.push(TabItem::Single(tab.key));
        }
        self.tabs.push(tab);
        self.tabs.len() - 1
    }

    fn take_preview_slot(&mut self, new: u64, window: &Window, cx: &mut Context<Self>) -> Option<(usize, usize)> {
        let index = self.tabs.iter().position(|tab| tab.preview)?;
        let tab = &mut self.tabs[index];
        // 加载期间可能发生编辑、组合或保存。无法安全释放时保留旧标签并固定。
        tab.preview = false;
        let key = tab.key;
        let item = self.comparison.item(key);
        let document = tab.document.clone();
        // 拆分窗口时只接替焦点组独有的预览，另一侧正在看的文件保留并固定。
        if !self.group_owns_only(key) { return None; }
        let host = document.read(cx);
        if self.tab_interaction_busy(window) || self.pending_document_transition.is_some()
            || self.review_ui.has_draft(&document) || self.exporting_document(&document)
            || self.pending_saves.iter().any(|save| save.document == document)
            || host.is_dirty(cx) || host.ready(cx).is_err()
        {
            return None;
        }
        let reading = Self::file_reading_position(host, cx);
        match close_preview_session(item, host.status(), host.port()) {
            Ok(true) => {}
            Ok(false) => return None,
            Err(error) => {
                self.failure_notice = Some(error.into());
                return None;
            }
        }
        if let Err(error) = document.update(cx, |host, cx| host.release_closed_view(false, cx)) {
            self.failure_notice = Some(error.to_string().into());
        }
        if let Some(reading) = reading { self.remember_positions(vec![reading], cx); }
        self.groups_replace(key, new);
        let position = self.remove_closed_tab(&document, false, cx)?;
        self.group_next = None;
        Some((index, position))
    }
}

fn close_preview_session(item: Option<TabItem>, status: &MarkdownStatus, port: NativeWindowPort) -> Result<bool, String> {
    if !matches!(item, Some(TabItem::Single(_))) || status.dirty || status.can_undo || status.can_redo {
        return Ok(false);
    }
    // 在会话锁内再核对归属、修订和未保存状态。失败时旧控件和会话必须仍可用。
    let member = SessionMember { document_id: port.document_id, owner: port.owner, revision: Some(status.revision) };
    port.manager.close_documents(vec![(member, CloseDisposition::Clean)], || Ok(()))
        .map_err(|error| error.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nomo_mark::protocol::{DocumentSelection, DocumentTransaction, SourceEdit};

    fn open(root: &Path) -> NativeWindowPort {
        let path = root.join("a.md");
        std::fs::write(&path, "a").unwrap();
        NativeWindowPort::open(root.join("sessions"), "preview".into(), Some(path), None).unwrap()
    }

    #[test]
    fn only_an_independent_preview_releases_its_session() {
        let root = tempfile::tempdir().unwrap();
        let port = open(root.path());
        let status = port.status().unwrap();
        let pair = TabItem::Pair(comparison::Pair { left: 1, right: 2, focused: 2, ratio: 0.4 });
        assert!(!close_preview_session(Some(pair), &status, port.clone()).unwrap());
        assert!(port.status().is_ok());
        assert!(close_preview_session(Some(TabItem::Single(1)), &status, port.clone()).unwrap());
        assert!(port.status().is_err());
    }

    #[test]
    fn preview_preserves_undo_redo_even_when_the_document_is_clean() {
        let root = tempfile::tempdir().unwrap();
        let port = open(root.path());
        let item = Some(TabItem::Single(1));
        let initial = port.status().unwrap();
        let edited = port.submit(DocumentTransaction {
            base_revision: initial.revision, operation_id: "edit".into(), history_group_id: "type".into(),
            edits: vec![SourceEdit { from_byte: 1, to_byte: 1, inserted_text: "b".into() }],
            selection_before: DocumentSelection::caret(1), selection_after: DocumentSelection::caret(2),
            template_update: None,
        }).unwrap();
        assert!(!close_preview_session(item, &port.status().unwrap(), port.clone()).unwrap());
        let (undone, _) = port.history(edited, false).unwrap();
        let status = port.status().unwrap();
        assert!(!status.dirty && status.can_redo && !status.can_undo);
        assert!(!close_preview_session(item, &status, port.clone()).unwrap());
        // 加载中的预览拿到的是编辑前的状态，修订过期时也不能关闭。
        assert!(close_preview_session(item, &initial, port.clone()).is_err());
        let (redone, _) = port.history(undone, true).unwrap();
        assert_eq!(port.read_window(redone, 0..2).unwrap().text, "ab");
        port.save_current(false).unwrap();
        let saved = port.status().unwrap();
        assert!(!saved.dirty && saved.can_undo && !saved.can_redo);
        assert!(!close_preview_session(item, &saved, port.clone()).unwrap());
        let (undo, _) = port.history(saved.revision, false).unwrap();
        assert_eq!(port.read_window(undo, 0..1).unwrap().text, "a");
        port.close(true).unwrap();
    }
}
