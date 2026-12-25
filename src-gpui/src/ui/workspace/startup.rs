//! 只在首次打开时等待布局和首篇文档。后续切换标签仍显示当前页面。
use super::*;

pub(crate) enum WindowStart {
    Open(Vec<PathBuf>),
    ParentFolder { root: PathBuf, child: std::ffi::OsString },
    /// 等待其他窗口交付已保存的布局或移交的文档，精简模式也不预建空白标签。
    Restored,
}

impl From<Vec<PathBuf>> for WindowStart {
    fn from(paths: Vec<PathBuf>) -> Self { Self::Open(paths) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Startup {
    WaitingForLayout,
    Opening,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorkspacePage {
    Waiting,
    Home,
    Empty,
    Document(EditorMode),
}

impl WindowStart {
    pub(super) fn initial(&self, restore: bool) -> Startup {
        match self {
            Self::Restored | Self::ParentFolder { .. } => Startup::Opening,
            Self::Open(_) if restore => Startup::WaitingForLayout,
            Self::Open(paths) if paths.is_empty() => Startup::Ready,
            Self::Open(_) => Startup::Opening,
        }
    }
}

impl WorkspacePage {
    pub(super) fn needs_blank(self, compact: bool) -> bool {
        compact && matches!(self, Self::Home | Self::Empty)
    }

    pub(super) fn has_workspace(self) -> bool {
        matches!(self, Self::Empty | Self::Document(_))
    }
}

impl Startup {
    fn finish(&mut self, pending: bool, mode: Option<EditorMode>, has_folder: bool) -> Option<WorkspacePage> {
        if *self != Self::Opening || pending {
            return None;
        }
        *self = Self::Ready;
        Some(self.page(mode.is_none() && !has_folder, mode))
    }

    pub(super) fn page(self, home_visible: bool, mode: Option<EditorMode>) -> WorkspacePage {
        match self {
            Self::WaitingForLayout | Self::Opening => WorkspacePage::Waiting,
            Self::Ready if home_visible => WorkspacePage::Home,
            Self::Ready => mode.map_or(WorkspacePage::Empty, WorkspacePage::Document),
        }
    }
}

impl Workspace {
    pub(crate) fn request_interface_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_requests.layout_prompt_pending = true;
        self.drain_open_requests(window, cx);
    }

    pub(super) fn choose_initial_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 预览只刷新首窗。全局设置会让其他窗口也切换，并可能在主页创建真实的空白文档。
        let preview = cx.listener(|workspace, compact: &bool, _, cx| {
            workspace.layout_preview = Some(*compact);
            cx.notify();
        });
        let choice = crate::ui::dialogs::choose_interface_layout(Box::new(preview), window, cx);
        // 此时首窗已实际弹出选择框。和用户是否改过 compactMode、应用版本无关。
        Settings::set(cx, crate::settings::INTERFACE_LAYOUT_PROMPT_SHOWN, true.into());
        cx.spawn_in(window, async move |this, cx| {
            let selection = choice.await;
            let _ = this.update_in(cx, |workspace, window, cx| {
                workspace.layout_preview = None;
                if let Some(compact) = selection {
                    Settings::set(cx, "compactMode", compact.into());
                }
                if selection == Some(false) && !workspace.home_visible && workspace.can_preview_home(cx)
                    && workspace.open_requests.pending.is_empty() && workspace.opening.is_empty()
                {
                    workspace.start_blank = false;
                    workspace.show_home(window, cx);
                }
                // 弹窗期间收到的外部文件请求继续按原顺序处理。
                workspace.drain_open_requests(window, cx);
                cx.notify();
            });
        }).detach();
    }

    // 自动补的白纸可能还在等待创建，也可能已有文档宿主。普通标签、草稿和文件夹始终原地预览。
    fn can_preview_home(&self, cx: &App) -> bool {
        self.tree.is_none() && ((self.comparison.items.is_empty() && self.tabs.is_empty()) || self.is_blank_page(cx))
    }

    pub(super) fn displayed_page(&self, cx: &App) -> WorkspacePage {
        let page = self.startup.page(self.home_visible, self.tab().map(|tab| tab.mode));
        match self.layout_preview {
            Some(true) if page == WorkspacePage::Home => WorkspacePage::Empty,
            Some(false) if self.can_preview_home(cx) => WorkspacePage::Home,
            _ => page,
        }
    }

    /// 只等打开队列实际请求的文档，布局里尚未选中的标签继续按需加载。
    pub(super) fn finish_startup(&mut self, cx: &mut Context<Self>) {
        if self.startup != Startup::Opening { return; }
        let pending = !self.opening.is_empty() || !self.open_requests.pending.is_empty()
            || self.folder_open_pending() || self.application_dialogs.busy || self.pending_document_transition.is_some();
        // 显式打开的文件夹本身就是有效工作区。仅由失效文件推断的目录不算。
        let has_folder = self.tree.as_ref().is_some_and(|tree| !tree.inferred_from_file);
        let mode = self.tab().map(|tab| tab.mode);
        let Some(page) = self.startup.finish(pending, mode, has_folder) else { return; };
        // 等恢复和显式打开都完成，再为精简模式的空窗口补一张白纸。
        if page.needs_blank(cx.global::<Settings>().compact_mode) {
            self.start_blank = true;
        } else if page == WorkspacePage::Home {
            self.home_visible = true;
            self.rendered_home_visible = true;
            self.home.update(cx, |home, cx| home.set_active(true, cx));
        }
        cx.notify();
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_start_opens_a_blank_only_when_there_is_no_document_to_restore() {
        let start = WindowStart::Open(Vec::new());
        let empty = start.initial(false).page(true, None);
        assert!(empty.needs_blank(true));
        assert!(!empty.needs_blank(false));
        let waiting = start.initial(true).page(true, None);
        assert!(!waiting.needs_blank(true));

        let mut restoring = WindowStart::Restored.initial(false);
        assert!(!restoring.page(false, None).needs_blank(true));
        let document = restoring.finish(false, Some(EditorMode::Semantic), false).unwrap();
        assert!(!document.needs_blank(true));
        for has_folder in [false, true] {
            let mut loading = Startup::Opening;
            let fallback = loading.finish(false, None, has_folder).unwrap();
            assert!(fallback.needs_blank(true));
            assert!(!fallback.needs_blank(false));
        }
    }

    #[test]
    fn startup_restore_never_shows_home_or_empty_between_frames() {
        let mut startup = WindowStart::Open(vec![]).initial(true);
        assert_eq!(startup, Startup::WaitingForLayout);
        assert_eq!(startup.page(true, None), WorkspacePage::Waiting);
        assert_eq!(startup.finish(false, None, false), None);

        startup = Startup::Opening;
        assert_eq!(startup.finish(true, None, true), None);
        assert_eq!(startup.page(false, None), WorkspacePage::Waiting);
        // 对比标签只挂载了一侧时也不能提前露出编辑区。
        let mode = Some(EditorMode::Semantic);
        assert_eq!(startup.finish(true, mode, true), None);
        assert!(!startup.page(false, mode).has_workspace());
        let document = WorkspacePage::Document(EditorMode::Semantic);
        assert_eq!(startup.finish(false, mode, true), Some(document));
        assert_eq!(startup.page(false, mode), document);
        assert_eq!(startup.finish(false, None, false), None);
        assert_eq!(startup.page(true, None), WorkspacePage::Home);
    }

    #[test]
    fn startup_explicit_files_and_restored_windows_wait_for_their_document() {
        let file = WindowStart::Open(vec!["note.md".into()]);
        assert_eq!(file.initial(true), Startup::WaitingForLayout);
        for mut startup in [file.initial(false), WindowStart::Restored.initial(false)] {
            assert_eq!(startup.page(false, None), WorkspacePage::Waiting);
            assert_eq!(startup.finish(true, None, false), None);
            let mode = EditorMode::Source;
            assert_eq!(startup.finish(false, Some(mode), false), Some(WorkspacePage::Document(mode)));
        }
    }

    #[test]
    fn startup_falls_back_to_home_but_preserves_a_real_empty_folder() {
        let home = WindowStart::Open(vec![]).initial(false);
        assert_eq!(home.page(true, None), WorkspacePage::Home);
        let mut failed = Startup::Opening;
        assert_eq!(failed.finish(false, None, false), Some(WorkspacePage::Home));
        let mut folder = Startup::Opening;
        assert_eq!(folder.finish(true, None, false), None);
        assert_eq!(folder.finish(false, None, true), Some(WorkspacePage::Empty));
        assert_eq!(folder.page(false, None), WorkspacePage::Empty);
    }
}
