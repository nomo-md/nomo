//! 外部变更、恢复、打开位置及关闭选择；只保存身份和弱生命周期任务，不保存正文。
use super::*;
use crate::text_document::markdown_session::{ExternalChange, RecoveryCandidate};
use crate::ui::{dialogs::{ExternalKind, SecondaryDialog, SecondaryKind, SecondaryAction as A, Tone}, toolbar_i18n::{ToolbarLocale, UiMessage}};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Clone)]
pub(super) enum OpenSource { File, NewFile, BlankPage, Layout(u64,Option<RecoveryCandidate>), Reload(Entity<DocumentHost>,u64), Recovery(RecoveryCandidate,bool,Option<Entity<DocumentHost>>,u64), DiskRecovery(RecoveryCandidate,Option<Entity<DocumentHost>>,u64) }
#[derive(Default)]
pub(super) struct ApplicationDialogs {
    pub close_approved: bool,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    tray: Option<crate::ui::tray::TrayIcon>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    tray_start: Option<Task<()>>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    tray_events: Option<Task<()>>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    tray_visibility: Option<Task<()>>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    tray_generation: u64,
    pub(super) tray_hidden: bool,
    visibility_subscription: Option<Subscription>,
    watch: Option<Task<()>>,
    resume_pending: bool,
    probe: Option<Task<()>>,
    /// 只记录最近一次失败的身份摘要，避免每 1.2 秒的检查反复弹出相同错误。
    probe_failure: Option<u64>,
    generation: u64,
    pub(super) busy: bool,
    pub(super) ignored: HashMap<String,ExternalChange>,
    pub(super) mini_deferred: std::collections::HashSet<String>,
}


fn spec(kind:SecondaryKind,title:UiMessage,message:UiMessage,actions:Vec<A>,cancel:usize)->SecondaryDialog {
    SecondaryDialog {kind,title,message,detail:None,notes:None,actions,cancel,remember:None,leading:Vec::new()}
}
fn display(path:&Path)->String { super::explorer_actions::display_tree_path(path) }
fn open_in_new_window(path: PathBuf, folder_child: Option<std::ffi::OsString>, cx: &mut App) {
    if let Some(child) = folder_child {
        crate::open_workspace(WindowStart::ParentFolder { root: path, child }, cx);
    } else {
        crate::open_workspace(vec![path], cx);
    }
}
pub(super) fn clear_external_after_save(workspace:&mut Workspace,document:&Entity<DocumentHost>,cx:&App){
    let id=&document.read(cx).status().document_id;
    workspace.application_dialogs.ignored.remove(id);
    workspace.application_dialogs.mini_deferred.remove(id);
    workspace.application_dialogs.generation=workspace.application_dialogs.generation.wrapping_add(1);
}
pub(super) fn mark_recovered_change(workspace:&mut Workspace,document:&Entity<DocumentHost>,source:&OpenSource,cx:&App){
    if let OpenSource::Recovery(candidate,false,_,_) | OpenSource::Layout(_,Some(candidate))=source {if let Some(change)=&candidate.change {workspace.application_dialogs.ignored.insert(document.read(cx).status().document_id.clone(),change.clone());}}
}

pub(crate) fn refresh_interface_locales(cx: &mut App) {
    #[cfg(windows)]
    if let Err(error) = crate::ui::tray::windows::refresh_locale(cx) {
        crate::app_logger::warn("Tray", &error);
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let locale = ToolbarLocale::current(cx);
    for handle in cx.windows().into_iter().filter_map(|handle| handle.downcast::<Workspace>()) {
        let _ = handle.update(cx, |workspace, window, cx| {
            if let Some(document) = workspace.document() { window.set_window_title(&format!("{} — Nomo", document.read(cx).display_title(cx))); }
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            if let Some(tray) = &mut workspace.application_dialogs.tray {
                if let Err(error) = tray.set_locale(locale, cx) { workspace.failure_notice = Some(tray_error(error, cx)); cx.notify(); }
            }
        });
    }
}

fn tray_error(error: impl std::fmt::Display, cx: &App) -> SharedString {
    ToolbarLocale::current(cx).app_format("tray.operationFailed", &[("error", &error.to_string())]).into()
}

impl Workspace {
    pub(crate) fn reveal_window(&mut self,window:&mut Window,cx:&mut Context<Self>) {
        #[cfg(windows)]
        if let Err(error) = crate::ui::tray::windows::show_hidden_window(window) {
            self.failure_notice = Some(tray_error(error, cx));
            cx.notify();
            return;
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            self.application_dialogs.tray_generation = self.application_dialogs.tray_generation.wrapping_add(1);
            self.application_dialogs.tray_start = None;
            // macOS 还需要恢复用户手动最小化的窗口，并激活应用；操作在主线程任务中合并。
            if self.application_dialogs.tray_hidden || cfg!(target_os = "macos") {
                self.application_dialogs.tray_visibility = None;
                match crate::ui::tray::restore_window(window,cx) {
                    Ok(task) => self.application_dialogs.tray_visibility = task,
                    Err(error) => {
                        self.failure_notice = Some(tray_error(error, cx));
                        cx.notify();
                        return;
                    }
                }
            }
        }
        self.application_dialogs.tray_hidden = false;
        self.sync_application_watch(window, cx);
        #[cfg(not(target_os = "macos"))]
        window.activate_window();
        if let Some(document)=self.document(){let _=document.update(cx,|host,cx|host.set_active(true,cx));}
    }
    pub(super) fn start_application_dialogs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_recovery_catalog(cx);
        self.application_dialogs.visibility_subscription = Some(cx.observe_window_visibility(window, |workspace, _, window, cx| {
            workspace.sync_application_watch(window, cx);
        }));
        self.sync_application_watch(window, cx);
        crate::ui::updates::startup(window, cx);
    }

    fn sync_application_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 托盘隐藏可能先于平台可见性通知。释放任务，避免隐藏期间定时唤醒或弹出旧探测结果。
        if self.application_dialogs.tray_hidden || !window.is_visible() {
            self.application_dialogs.watch.take();
            self.application_dialogs.probe.take();
            self.application_dialogs.resume_pending = true;
            return;
        }
        if self.application_dialogs.watch.is_some() { return; }
        let resume = self.application_dialogs.resume_pending;
        self.application_dialogs.watch = Some(cx.spawn_in(window, async move |this, cx| {
            // 在当前打开请求处理完后补查，避免恢复窗口时重入打开队列。
            if resume && this.update_in(cx, Self::resume_application_dialogs).is_err() { return; }
            loop {
                cx.background_executor().timer(Duration::from_millis(1200)).await;
                if this.update_in(cx, Self::poll_application_dialogs).is_err() { break; }
            }
        }));
    }

    pub(super) fn resume_application_dialogs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.application_dialogs.resume_pending && self.application_dialogs.watch.is_some() {
            self.poll_application_dialogs(window, cx);
        }
    }

    fn poll_application_dialogs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 显示和激活可能分两次到达，活动文档的补查留到窗口获得焦点。
        if window.is_window_active() { self.application_dialogs.resume_pending = false; }
        if self.application_dialogs.busy || window.has_active_prompt() || self.closing_window
            || self.comparison.closing.is_some() || !self.opening.is_empty() { return; }
        self.update_sync_indicator(window.is_window_active(), cx);
        self.continue_folder_open(window, cx);
        self.drain_open_requests(window, cx);
        if self.application_dialogs.busy || window.has_active_prompt() || !self.opening.is_empty()
            || self.pending_document_transition.is_some() || self.folder_open_pending() { return; }
        if self.offer_document_recovery(window, cx) { return; }
        if crate::ui::updates::present_pending(window, cx) { return; }
        if window.is_window_active() { self.check_external_change(window, cx); }
    }

    pub(super) fn route_open_request(&mut self,mut request:OpenRequest,window:&mut Window,cx:&mut Context<Self>) {
        let Some(path)=request.path.take() else {self.open_request_here(request,window,cx);return;};
        let foreground = request.generation == self.open_requests.generation;
        if request.new_window { open_in_new_window(path, request.folder_child, cx); return; }
        if request.favorite_folder {
            self.open_favorite_folder(path, foreground, window, cx);
            return;
        }
        let path = crate::webdav::document_path(&path);
        let path = self.services.as_ref().and_then(|manager| manager.resolve_document_path(&path).ok()).unwrap_or(path);
        request.path=Some(path.clone());
        if let Some(origin) = self.mini.origin()
            && self.document().and_then(|doc| doc.read(cx).path()).as_ref() != Some(&path)
        {
            self.forward_mini_open(origin, request, window, cx);
            return;
        }
        if request.folder_child.is_some() || path.is_dir() {
            // 新窗口的初始请求和弹窗选定的当前窗口已确定目标，不能再次改派。
            if !request.choose_window {self.open_request_here(request,window,cx);return;}
            let reveal = request.folder_child.as_ref().map(|child| path.join(child));
            if !request.home_folder && self.reuse_open_folder(&path, reveal.as_deref(), foreground, window, cx) {return;}
        }
        if self.reuse_open_document(&request,window,cx) {return;}
        let current=window.window_handle();
        let mut directory_windows=Vec::new();
        for handle in cx.windows().into_iter().filter_map(|handle|handle.downcast::<Workspace>()) {
            if gpui::AnyWindowHandle::from(handle)==current {continue;}
            if let Ok(Some(root))=handle.update(cx,|workspace,_,_|workspace.tree.as_ref().filter(|tree|path.starts_with(&tree.root)).map(|tree|tree.root.clone())) {directory_windows.push((handle,root));}
        }
        let reusable=self.tabs.is_empty() && self.opening.is_empty();
        let belongs=request.home_file_root.as_ref().is_some_and(|root| path.starts_with(root))
            || self.tree.as_ref().is_some_and(|tree|path.starts_with(&tree.root));
        let already=self.saved_path_key(&path).is_some() || self.tabs.iter().any(|tab|tab.document.read(cx).path().as_ref()==Some(&path));
        let preference=cx.global::<Settings>().string("openDefaultBehavior");
        if !request.choose_window || (!request.home_folder && (reusable || belongs || already)) || preference=="current-window" {self.open_request_here(request,window,cx);return;}
        if preference=="new-window" {open_in_new_window(path, request.folder_child, cx);return;}
        if request.reveal_target {
            self.reveal_window(window, cx);
            request.reveal_target = false;
        }
        let name=path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
        let mut actions = directory_windows.iter().map(|(_, root)| {
            let label = root.file_name().unwrap_or(root.as_os_str()).to_string_lossy();
            A::new(UiMessage::raw(label), IconName::FolderOpen, Tone::Normal)
        }).collect::<Vec<_>>();
        let current_index=actions.len();
        actions.extend([
            A::new(UiMessage::toolbar("openInCurrentWindow"), IconName::FileText, Tone::Primary).with_mnemonic('o'),
            A::new(UiMessage::new("compact.newWindow"), IconName::ExternalLink, Tone::Normal).with_mnemonic('n'),
            A::new(UiMessage::toolbar("cancel"), IconName::Close, Tone::Normal).with_mnemonic('c'),
        ]);
        let mut dialog=spec(SecondaryKind::Folder,UiMessage::new("compact.openTitle").arg("name", &name),UiMessage::raw(display(&path)),actions,current_index+2);
        dialog.remember=Some(UiMessage::new("compact.remember"));
        dialog.leading=directory_windows.iter().map(|(_,root)|UiMessage::raw(display(root))).collect();
        self.application_dialogs.busy=true;
        let response=dialogs::choose(dialog,window,cx);
        cx.spawn_in(window,async move |this,cx| {
            let choice=response.await;
            let _=this.update_in(cx,|workspace,window,cx| {
                workspace.application_dialogs.busy=false;
                if choice.index<current_index {
                    if let Some((handle,_))=directory_windows.get(choice.index) {let _=handle.update(cx,|target,window,cx|{
                        target.enqueue_open_request(OpenRequest {
                            path: Some(path), external: request.external, folder_child: request.folder_child, ..Default::default()
                        }, cx);
                        target.drain_open_requests(window,cx);target.reveal_window(window,cx);
                    });}
                } else if choice.index==current_index {
                    if choice.remember {Settings::set(cx,"openDefaultBehavior",serde_json::json!("current-window"));}
                    if !workspace.reuse_open_document(&request,window,cx) {workspace.open_requests.pending.push_front(OpenRequest {choose_window:false,..request});}
                } else if choice.index==current_index+1 {
                    if choice.remember {Settings::set(cx,"openDefaultBehavior",serde_json::json!("new-window"));}
                    if !workspace.reuse_open_document(&request,window,cx) {open_in_new_window(path, request.folder_child, cx);}
                }
                workspace.drain_open_requests(window,cx);
                cx.notify();
            });
        }).detach();
    }
    // 保存先于定时轮询发现冲突时，使旧探测失效，暂停此标签的定时写入。
    pub(super) fn pause_conflicting_save(&mut self, document: &Entity<DocumentHost>, window: &mut Window, cx: &mut Context<Self>) {
        self.application_dialogs.generation = self.application_dialogs.generation.wrapping_add(1);
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.document == *document) { tab.autosave = None; }
        if self.document().as_ref() == Some(document) && window.is_window_active() {
            self.check_external_change(window, cx);
        }
    }

    pub(super) fn check_external_change(&mut self,window:&mut Window,cx:&mut Context<Self>) {
        if self.application_dialogs.probe.is_some() || window.has_active_prompt() || self.application_dialogs.busy {return;}
        let Some(document)=self.document() else {return;};
        if document.read(cx).ready(cx).is_err() || document.read(cx).path().is_none() {return;}
        let port=document.read(cx).port();
        self.application_dialogs.ignored.retain(|id,change|self.tabs.iter().any(|tab|{let host=tab.document.read(cx);host.status().document_id==*id&&host.path().as_ref()==Some(&change.path)}));
        self.application_dialogs.mini_deferred.retain(|id| self.application_dialogs.ignored.contains_key(id));
        let generation=self.application_dialogs.generation;
        let previous = self.application_dialogs.ignored.get(&port.document_id).cloned();
        let save_conflict = document.read(cx).save_conflict();
        let task=cx.background_executor().spawn(async move {port.manager.external_change(&port.owner,&port.document_id,previous,save_conflict)});
        self.application_dialogs.probe=Some(cx.spawn_in(window,async move |this,cx| {
            let result=task.await;
            let _=this.update_in(cx,|workspace,window,cx| {
                workspace.application_dialogs.probe = None;
                if generation!=workspace.application_dialogs.generation || workspace.document().as_ref()!=Some(&document) || window.has_active_prompt() || workspace.application_dialogs.busy || !workspace.opening.is_empty() || workspace.pending_document_transition.is_some() || document.read(cx).ready(cx).is_err() {return;}
                // 侧栏编辑尚未提交，待草稿收尾后再由下一轮检测处理外部变更。
                if workspace.review_ui.has_draft(&document) { return; }
                if result.is_ok() { workspace.application_dialogs.probe_failure = None; }
                match result {
                    Ok(None) if workspace.external_save_blocked(&document, cx) => {
                        // 同步程序已恢复到上次保存的原文，可以继续自动保存。
                        clear_external_after_save(workspace, &document, cx);
                        document.update(cx, |host, _| host.clear_save_conflict());
                        if document.read(cx).is_dirty(cx) {
                            workspace.schedule_autosave(document, window, cx);
                        }
                        cx.notify();
                    }
                    Ok(Some(change)) if document.read(cx).status().revision==change.revision && document.read(cx).path().as_ref()==Some(&change.path) => {
                        let id=document.read(cx).status().document_id.clone();
                        // 必须先消费延迟标记；磁盘令牌改变时也不能被 || 短路留到下一轮。
                        let deferred = !workspace.mini.active() && workspace.application_dialogs.mini_deferred.remove(&id);
                        if workspace.application_dialogs.ignored.get(&id).map(|change|&change.token)!=Some(&change.token) || deferred {
                            if workspace.mini.active() {
                                workspace.application_dialogs.mini_deferred.insert(id.clone());
                                workspace.application_dialogs.ignored.insert(id,change);
                                cx.notify();
                            } else if !workspace.apply_external_preference(&document, &change, window, cx) {workspace.choose_external(document,change,window,cx);}
                        }
                    }
                    Err(error)=>{
                        let message = crate::ui::toolbar_i18n::UiMessage::new("dialog.externalCheckFailed").arg("error", error);
                        let mut hash = DefaultHasher::new();
                        (document.entity_id(), document.read(cx).path(), &message).hash(&mut hash);
                        let key = hash.finish();
                        if workspace.application_dialogs.probe_failure != Some(key) {
                            workspace.application_dialogs.probe_failure = Some(key);
                            workspace.failure_notice = Some(message.render(ToolbarLocale::current(cx)).into());
                            cx.notify();
                        }
                    },
                    _=>{}
                }
            });
        }));
    }

    /// 原版仅在没有本地修改时自动处理；忽略仍保留保存冲突，覆盖仍验证检测到的磁盘身份。
    fn apply_external_preference(&mut self, document: &Entity<DocumentHost>, change: &ExternalChange, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if change.deleted || document.read(cx).is_dirty(cx) { return false; }
        let preference = cx.global::<Settings>().string("externalFileChangeBehavior");
        if !matches!(preference.as_str(), "reload-external" | "overwrite-external" | "ignore") { return false; }
        self.pending_saves.retain(|pending| pending.document != *document);
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.document == *document) { tab.autosave = None; }
        self.application_dialogs.ignored.insert(document.read(cx).status().document_id.clone(), change.clone());
        match preference.as_str() {
            "reload-external" => {
                let generation = self.next_open_intent();
                self.open_document_from(Some(change.path.clone()), false, None, OpenSource::Reload(document.clone(), change.revision), generation, window, cx);
            }
            "overwrite-external" => self.overwrite_external(document.clone(), change.clone(), window, cx),
            _ => self.notice = Some(ToolbarLocale::current(cx).text("externalChangeKeptCurrent").to_owned().into()),
        }
        cx.notify();
        true
    }

    fn choose_external(&mut self,document:Entity<DocumentHost>,change:ExternalChange,window:&mut Window,cx:&mut Context<Self>) {
        if !self.leave_mini(window,cx) {return;}
        self.cancel_close(cx);
        let deleted=change.deleted;
        let name = change.path.file_name().unwrap_or(change.path.as_os_str()).to_string_lossy();
        let dirty = document.read(cx).is_dirty(cx);
        let (kind, title, message, actions) = if deleted {
            (ExternalKind::Missing, "compact.missingTitle", "compact.missingBody", vec![
                A::new(UiMessage::toolbar("saveAs"), IconName::Save, Tone::Primary).with_mnemonic('s'),
                A::new(UiMessage::new("compact.recreate"), IconName::Upload, Tone::Normal).with_mnemonic('r'),
                A::new(UiMessage::new("compact.dropClose"), IconName::Trash2, Tone::Normal).with_mnemonic('d'),
                A::new(UiMessage::toolbar("keepTemporarily"), IconName::Clock3, Tone::Quiet).with_mnemonic('k'),
            ])
        } else {
            let (kind, message, reload, copy, overwrite, ignore) = if dirty {
                (ExternalKind::Conflict, "compact.externalDirty", UiMessage::new("compact.keepDisk"),
                 UiMessage::new("compact.copy"), UiMessage::new("compact.keepCurrent"), UiMessage::new("compact.later"))
            } else {
                (ExternalKind::Clean, "compact.externalClean", UiMessage::toolbar("reloadExternalShort"),
                 UiMessage::toolbar("saveAs"), UiMessage::new("compact.overwrite"), UiMessage::toolbar("ignoreExternalChange"))
            };
            (kind, "compact.externalTitle", message, vec![
                A::new(reload, IconName::Download, if dirty { Tone::Normal } else { Tone::Primary }).with_mnemonic('r'),
                A::new(copy, IconName::Save, if dirty { Tone::Primary } else { Tone::Normal }).with_mnemonic('s'),
                A::new(overwrite, IconName::Upload, Tone::Normal).with_mnemonic('o'),
                A::new(ignore, IconName::Close, Tone::Quiet).with_mnemonic('i'),
            ])
        };
        let dialog = spec(SecondaryKind::External(kind), UiMessage::new(title).arg("name", name), UiMessage::new(message), actions, 3);
        self.application_dialogs.busy=true;
        self.pending_saves.retain(|pending|pending.document!=document);
        if let Some(tab)=self.tabs.iter_mut().find(|tab|tab.document==document){tab.autosave=None;}
        let response=dialogs::choose(dialog,window,cx);
        cx.spawn_in(window,async move |this,cx| {
            let choice=response.await;
            let _=this.update_in(cx,|workspace,window,cx| {
                workspace.application_dialogs.busy=false;
                if !workspace.tabs.iter().any(|tab|tab.document==document) || document.read(cx).path().as_ref()!=Some(&change.path) {return;}
                if document.read(cx).status().revision!=change.revision {workspace.failure_notice=Some(ToolbarLocale::current(cx).app_text("dialog.externalChanged").into());cx.notify();return;}
                let id=document.read(cx).status().document_id.clone();
                // 忽略只记住本次文件身份；普通保存仍由原服务拒绝覆盖未确认的外部内容。
                workspace.application_dialogs.ignored.insert(id,change.clone());
                match (deleted,choice.index) {
                    (false,0)=>{let generation=workspace.next_open_intent();workspace.open_document_from(Some(change.path.clone()),false,None,OpenSource::Reload(document,change.revision),generation,window,cx);},
                    (false,1)|(true,0)=>workspace.save_document(&document,true,false,window,cx),
                    (false,2)|(true,1)=>workspace.overwrite_external(document,change,window,cx),
                    (true,2)=>workspace.remove_tab(&document,true,window,cx),
                    _=>{},
                }
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn external_save_blocked(&self, document: &Entity<DocumentHost>, cx: &App) -> bool {
        let host = document.read(cx);
        host.save_conflict() || self.application_dialogs.ignored.get(&host.status().document_id)
            .is_some_and(|change| host.path().as_ref() == Some(&change.path))
    }
    pub(super) fn resolve_external_before_save(&mut self,document:&Entity<DocumentHost>,window:&mut Window,cx:&mut Context<Self>)->bool {
        let Some(mut change)=self.application_dialogs.ignored.get(&document.read(cx).status().document_id).cloned() else{return false;};
        if document.read(cx).path().as_ref()!=Some(&change.path){self.application_dialogs.ignored.remove(&document.read(cx).status().document_id);return false;}
        change.revision=document.read(cx).status().revision;
        self.choose_external(document.clone(),change,window,cx);true
    }
    fn overwrite_external(&mut self,document:Entity<DocumentHost>,change:ExternalChange,window:&mut Window,cx:&mut Context<Self>) {
        let (port,snapshot)=match document.update(cx,|host,cx|host.begin_save(cx)) {Ok(value)=>value,Err(error)=>{self.failure_notice=Some(error.to_string().into());cx.notify();return;}};
        let before=cx.global::<Settings>().snapshot_before_save;
        let task=cx.background_executor().spawn(async move {port.save_external_captured(snapshot,&change,before)});
        cx.spawn_in(window,async move |this,cx| {let result=task.await;let _=this.update_in(cx,|workspace,_,cx| {if document.update(cx,|host,cx|host.finish_save(result,cx)) {clear_external_after_save(workspace,&document,cx);workspace.refresh_tree(cx);}cx.notify();});}).detach();
    }

    pub(super) fn choose_close_behavior(&mut self,window:&mut Window,cx:&mut Context<Self>) {
        let preference=cx.global::<Settings>().string("closeWindowBehavior");
        if preference=="close-window" {self.application_dialogs.close_approved=true;if self.request_close_window(window,cx){window.remove_window();}return;}
        if preference=="close-to-tray" && crate::ui::tray::supported(window) {self.begin_hide_to_tray(false,window,cx);return;}
        let current = window.window_handle();
        let multiple = cx.windows().iter().any(|other| *other != current && other.downcast::<Workspace>().is_some());
        let (title, message, close) = if multiple {
            ("compact.closeTitle", UiMessage::new("compact.otherWindows"), UiMessage::toolbar("closeWindow"))
        } else {
            ("compact.quitTitle", UiMessage::raw(""), UiMessage::new("compact.quit"))
        };
        let mut actions = vec![A::new(close, IconName::Close, Tone::Primary).with_mnemonic('w')];
        if crate::ui::tray::supported(window) {
            actions.push(A::new(UiMessage::new("compact.tray"), IconName::Minus, Tone::Normal).with_mnemonic('t'));
        }
        let cancel = actions.len();
        let mut dialog = spec(SecondaryKind::Close, UiMessage::new(title), message, actions, cancel);
        if preference=="close-to-tray" && let Some(reason)=crate::ui::tray::unavailable_reason_key(window) {
            // 旧配置可能来自 X11；说明限制后仍可选择正常关闭，不让关闭按钮失效。
            dialog.detail=Some(UiMessage::new(reason));
        }
        dialog.remember=Some(UiMessage::new("compact.remember"));
        let response=dialogs::choose(dialog,window,cx);
        cx.spawn_in(window,async move |this,cx| {let choice=response.await;let _=this.update_in(cx,|workspace,window,cx| {
            if choice.index==0 {if choice.remember{Settings::set(cx,"closeWindowBehavior",serde_json::json!("close-window"));}workspace.application_dialogs.close_approved=true;if workspace.request_close_window(window,cx){window.remove_window();}}
            else if choice.index==1 && crate::ui::tray::supported(window) {workspace.begin_hide_to_tray(choice.remember,window,cx);}
        });}).detach();
    }
    fn begin_hide_to_tray(&mut self,remember:bool,window:&mut Window,cx:&mut Context<Self>) {
        if let Some(reason) = crate::ui::tray::unavailable_reason_key(window) {
            self.failure_notice = Some(ToolbarLocale::current(cx).app_text(reason).into());
            cx.notify();
            return;
        }
        #[cfg(windows)]
        if self.hide_to_tray(window,cx) && remember {Settings::set(cx,"closeWindowBehavior",serde_json::json!("close-to-tray"));}
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        self.start_native_tray(remember,window,cx);
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        let _ = remember;
    }

    #[cfg(windows)]
    fn hide_to_tray(&mut self,window:&mut Window,cx:&mut Context<Self>)->bool {
        if let Err(error) = crate::ui::tray::windows::install(cx) {
            self.failure_notice = Some(tray_error(error, cx));
            cx.notify();
            return false;
        }
        if let Some(document)=self.document(){if let Err(error)=document.update(cx,|host,cx|host.set_active(false,cx)){self.failure_notice=Some(error.to_string().into());cx.notify();return false;}}
        let result = crate::ui::tray::windows::hide_window(window, cx);
        if let Err(error)=result {self.failure_notice=Some(tray_error(error, cx));if let Some(document)=self.document(){let _=document.update(cx,|host,cx|host.set_active(true,cx));}cx.notify();return false;}
        self.application_dialogs.tray_hidden = true;
        self.sync_application_watch(window, cx);
        true
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn start_native_tray(&mut self, remember:bool, window:&mut Window, cx:&mut Context<Self>) {
        if self.application_dialogs.tray_start.is_some() { return; }
        self.application_dialogs.tray_generation = self.application_dialogs.tray_generation.wrapping_add(1);
        let generation = self.application_dialogs.tray_generation;
        if self.application_dialogs.tray.is_some() {
            self.hide_native_tray(generation,remember,window,cx);
            return;
        }
        let task = match crate::ui::tray::TrayIcon::start(window,cx) {
            Ok(task) => task,
            Err(error) => { self.failure_notice=Some(tray_error(error, cx));cx.notify();return; }
        };
        let document = self.document().map(|document| (document.entity_id(), document.read(cx).status().revision));
        let home = self.home_visible;
        self.application_dialogs.tray_start=Some(cx.spawn_in(window,async move |this,cx| {
            let result=task.await;
            let _=this.update_in(cx,|workspace,window,cx| {
                if generation != workspace.application_dialogs.tray_generation { return; }
                workspace.application_dialogs.tray_start=None;
                let current = workspace.document().map(|document| (document.entity_id(), document.read(cx).status().revision));
                if current != document || workspace.home_visible != home {
                    workspace.notice=Some(ToolbarLocale::current(cx).app_text("tray.documentChanged").into());
                    cx.notify();return;
                }
                match result {
                    Ok(mut tray) => {
                        if let Err(error) = tray.set_locale(ToolbarLocale::current(cx), cx) { workspace.failure_notice = Some(tray_error(error, cx)); }
                        let events=tray.events();
                        workspace.application_dialogs.tray=Some(tray);
                        workspace.application_dialogs.tray_events=Some(cx.spawn_in(window,async move |this,cx| {
                            loop {
                                let event=events.next().await;
                                let keep=this.update_in(cx,|workspace,window,cx| {
                                    use crate::ui::tray::TrayEvent;
                                    match event {
                                        TrayEvent::Restore => workspace.reveal_window(window,cx),
                                        TrayEvent::Quit => cx.defer(crate::quit_workspaces),
                                        TrayEvent::Unavailable => {
                                            if workspace.application_dialogs.tray_hidden { workspace.reveal_window(window,cx); }
                                            workspace.application_dialogs.tray=None;
                                            workspace.application_dialogs.tray_events=None;
                                            if !workspace.application_dialogs.tray_hidden {
                                                workspace.failure_notice=Some(ToolbarLocale::current(cx).app_text("tray.hostUnavailable").into());
                                            }
                                            cx.notify();return false;
                                        }
                                    }
                                    true
                                }).unwrap_or(false);
                                if !keep { break; }
                            }
                        }));
                        workspace.hide_native_tray(generation,remember,window,cx);
                    }
                    Err(error) => {workspace.failure_notice=Some(tray_error(error, cx));cx.notify();}
                }
            });
        }));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn hide_native_tray(&mut self, generation:u64, remember:bool, window:&mut Window, cx:&mut Context<Self>) {
        if generation != self.application_dialogs.tray_generation { return; }
        if window.has_active_prompt() || self.closing_window || self.application_dialogs.close_approved
            || self.application_dialogs.busy || self.mini.active() || !self.opening.is_empty()
            || !self.open_requests.pending.is_empty() || !self.pending_saves.is_empty() {
            self.notice=Some(ToolbarLocale::current(cx).app_text("tray.operationBusy").into());cx.notify();return;
        }
        if let Some(document)=self.document() {
            if !self.prepare_document_transition(&document,true,window,cx,move |workspace,window,cx| {
                workspace.hide_native_tray(generation,remember,window,cx);
            }) { return; }
            if let Err(error)=document.update(cx,|host,cx|host.set_active(false,cx)) {
                self.failure_notice=Some(error.to_string().into());cx.notify();return;
            }
        }
        self.application_dialogs.tray_visibility=None;
        let result=self.application_dialogs.tray.as_ref().ok_or_else(||ToolbarLocale::current(cx).app_text("tray.invalid").to_owned())
            .and_then(|tray|tray.hide_again(window,cx));
        match result {
            Ok(task) => {
                self.application_dialogs.tray_visibility=task;
                self.application_dialogs.tray_hidden=true;
                self.sync_application_watch(window, cx);
                if remember {Settings::set(cx,"closeWindowBehavior",serde_json::json!("close-to-tray"));}
            }
            Err(error) => {
                // 即使平台在 unmap 后的回滚失败，也保留可重试恢复的身份状态。
                self.application_dialogs.tray_hidden=true;
                match crate::ui::tray::restore_window(window,cx) {
                    Ok(task) => {
                        self.application_dialogs.tray_visibility=task;
                        self.application_dialogs.tray_hidden=false;
                        #[cfg(not(target_os = "macos"))]
                        window.activate_window();
                        if let Some(document)=self.document(){let _=document.update(cx,|host,cx|host.set_active(true,cx));}
                        self.failure_notice=Some(tray_error(error, cx));
                    }
                    Err(restore) => {
                        self.sync_application_watch(window, cx);
                        eprintln!("关闭到托盘失败，恢复窗口也失败：{restore}");
                        self.failure_notice=Some(ToolbarLocale::current(cx).app_format("tray.restoreFailed", &[("error", &error), ("restore", &restore)]).into());
                    }
                }
                cx.notify();
            }
        }
    }
}
