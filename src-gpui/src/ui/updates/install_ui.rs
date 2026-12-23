use super::*;
use super::installer::{Candidate, DownloadCancel, Verified};
use crate::ui::chrome::ChromeUpdateState;
use std::sync::Arc;

#[cfg(target_os = "linux")]
mod linux;

struct Transfer { owner: AnyWindowHandle, cancel: Arc<DownloadCancel>, percent: u8 }
impl Drop for Transfer { fn drop(&mut self) { self.cancel.cancel(); } }

#[derive(Default)]
pub(super) struct InstallState {
    release: Option<Release>,
    panel_owner: Option<AnyWindowHandle>,
    panel_closing: bool,
    transfer: Option<Transfer>,
    ready: Option<Verified>,
    failure: Option<UiMessage>,
    #[cfg(target_os = "linux")]
    linux: linux::State,
}
impl InstallState {
    pub(super) fn owner_closed(&mut self, windows: &[AnyWindowHandle]) {
        if self.panel_owner.is_some_and(|owner| !windows.contains(&owner)) {
            self.panel_owner = None;
            self.panel_closing = false;
        }
        if let Some(t) = &mut self.transfer && !windows.contains(&t.owner) {
            // 关闭设置窗口不丢失整个应用的下载；退出所有窗口才取消。
            if let Some(owner) = windows.first() { t.owner = *owner; } else { t.cancel.cancel(); }
        }
    }

    fn phase(&self) -> PanelPhase {
        if let Some(transfer) = &self.transfer {
            return if transfer.cancel.cancelled() { PanelPhase::Cancelling }
                else { PanelPhase::Downloading(transfer.percent) };
        }
        #[cfg(target_os = "linux")]
        match &self.linux {
            linux::State::Installing => return PanelPhase::Installing,
            linux::State::Installed(_) => return PanelPhase::Restart,
            _ => {}
        }
        if self.ready.is_some() { PanelPhase::Ready }
        else if self.failure.is_some() { PanelPhase::Failed }
        else { PanelPhase::Available }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PanelPhase {
    Available,
    Downloading(u8),
    Cancelling,
    Ready,
    Failed,
    #[cfg(target_os = "linux")]
    Installing,
    #[cfg(target_os = "linux")]
    Restart,
}
impl PanelPhase {
    pub(crate) fn same_controls(self, other: Self) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }
}

pub(crate) fn panel_phase(cx: &App) -> PanelPhase {
    cx.global::<Updates>().install.phase()
}

pub(crate) fn panel_closing(cx: &mut App) {
    cx.global_mut::<Updates>().install.panel_closing = true;
}

fn notify_result(owner: AnyWindowHandle, message: UiMessage, cx: &mut App) {
    let install = &cx.global::<Updates>().install;
    if install.panel_owner.is_some() && !install.panel_closing { return; }
    let Some(release) = &install.release else { return; };
    let version = release.tag_name.clone();
    let windows = cx.windows();
    let Some(owner) = cx.active_window().filter(|window| windows.contains(window))
        .or_else(|| windows.contains(&owner).then_some(owner)).or_else(|| windows.first().copied()) else { return; };
    let notice = cx.new(|cx|notice::UpdateNotice::result(version,message,cx));
    cx.global_mut::<Updates>().notice = Some((owner,notice));
    cx.refresh_windows();
}

pub(super) fn stage(cx: &App) -> Option<ChromeUpdateState> {
    let install = &cx.try_global::<Updates>()?.install;
    install.release.as_ref()?;
    Some(match install.phase() {
        PanelPhase::Downloading(100) => ChromeUpdateState::Verifying,
        PanelPhase::Downloading(percent) => ChromeUpdateState::Downloading(percent),
        PanelPhase::Cancelling => ChromeUpdateState::Cancelling,
        PanelPhase::Ready => ChromeUpdateState::Downloaded,
        #[cfg(target_os = "linux")]
        PanelPhase::Installing => ChromeUpdateState::Installing,
        #[cfg(target_os = "linux")]
        PanelPhase::Restart => ChromeUpdateState::RestartRequired,
        PanelPhase::Available => ChromeUpdateState::Available,
        PanelPhase::Failed => ChromeUpdateState::Failed,
    })
}

pub(super) fn show(release: Release, mut dialog: SecondaryDialog, window: &mut Window, cx: &mut App) {
    let owner = window.window_handle();
    if let Some(existing) = cx.global::<Updates>().install.panel_owner {
        if existing != owner { let _ = existing.update(cx, |_, window, _| window.activate_window()); }
        return;
    }
    if window.has_active_prompt() { return; }
    let state = cx.global_mut::<Updates>();
    state.notice = None;
    state.install.release = Some(release);
    state.install.panel_owner = Some(owner);
    state.install.panel_closing = false;
    dialog.kind = SecondaryKind::UpdateFlow;
    let reply = dialogs::choose(dialog, window, cx);
    cx.spawn(async move |cx| {
        let choice = reply.await;
        cx.update(|cx| {
            let state = &mut cx.global_mut::<Updates>().install;
            let mut skipped = None;
            if state.panel_owner == Some(owner) {
                state.panel_owner = None;
                state.panel_closing = false;
                if state.phase() == PanelPhase::Available {
                    let release = state.release.take();
                    if choice.index == SKIP_VERSION { skipped = release; }
                }
            }
            if let Some(release) = skipped { skip_version(&release.tag_name, cx); }
            if choice.index == 1 { cx.defer(crate::quit_to_install); }
            cx.refresh_windows();
        });
    }).detach();
}

pub(super) fn handle_action(window: &mut Window, cx: &mut App) -> bool {
    let Some(release) = cx.try_global::<Updates>().and_then(|state|state.install.release.clone()) else { return false; };
    show_release(release, false, window, cx);
    true
}

pub(crate) fn panel_controls(phase: PanelPhase, cx: &App) -> (UiMessage, Option<UiMessage>, Vec<A>) {
    let install = &cx.global::<Updates>().install;
    let version = install.release.as_ref().map(|release| release.tag_name.trim_start_matches('v')).unwrap_or_default();
    let title = match phase {
        PanelPhase::Available => UiMessage::new("compact.update.release").arg("version", version),
        PanelPhase::Downloading(_) => UiMessage::new("compact.update.download").arg("version", version),
        PanelPhase::Cancelling => UiMessage::new("updates.cancelling"),
        PanelPhase::Failed => UiMessage::new("updates.downloadFailedNotice"),
        PanelPhase::Ready => UiMessage::toolbar("nativeUpdateReady").arg("version", install.ready.as_ref().map(|ready|ready.version.as_str()).unwrap_or_default()),
        #[cfg(target_os = "linux")]
        PanelPhase::Installing => UiMessage::new("updates.linuxInstalling"),
        #[cfg(target_os = "linux")]
        PanelPhase::Restart => match &install.linux {
            linux::State::Installed(version) => UiMessage::toolbar("softwareUpdateInstalledTitle").arg("version", version),
            _ => unreachable!("restart phase requires installed package"),
        },
    };
    let (detail,actions) = controls(install, phase);
    (title,detail,actions)
}

fn controls(install: &InstallState, phase: PanelPhase) -> (Option<UiMessage>, Vec<A>) {
    let close = A::new(UiMessage::toolbar("close"), IconName::Close, Tone::Normal).with_mnemonic('c');
    let later = A::new(UiMessage::new("compact.update.later"), IconName::Close, Tone::Normal).with_mnemonic('l');
    let download = A::new(UiMessage::toolbar("nativeUpdateDownload"), IconName::Download, Tone::Primary).with_mnemonic('d');
    match phase {
        PanelPhase::Available => (Some(if cfg!(target_os = "linux") { UiMessage::new("updates.linuxDownloadHint") } else { UiMessage::toolbar("nativeUpdateDownloadHint") }), vec![later, download, skip_action()]),
        PanelPhase::Downloading(percent) => {
            let status = if percent == 0 { UiMessage::new("updates.connecting") }
                else if percent == 100 { UiMessage::new("updates.verifying") }
                else { UiMessage::new("updates.downloadProgress").arg("percent", percent) };
            let background = A::new(UiMessage::new("compact.update.background"), IconName::Close, Tone::Quiet).with_mnemonic('c');
            (Some(status), vec![background, A::new(UiMessage::toolbar("nativeUpdateCancel"), IconName::Close, Tone::Normal).with_mnemonic('d')])
        }
        PanelPhase::Cancelling => (None, vec![close]),
        PanelPhase::Failed => (install.failure.clone(), vec![close, A::new(UiMessage::new("updates.retryDownload"), IconName::RefreshCw, Tone::Primary).with_mnemonic('r')]),
        PanelPhase::Ready => {
            #[cfg(target_os = "linux")]
            return linux::ready_controls(install, later);
            #[cfg(not(target_os = "linux"))]
            (Some(UiMessage::toolbar("nativeUpdateRestartHint")), vec![later, A::new(UiMessage::toolbar("nativeUpdateInstall"), IconName::RefreshCw, Tone::Primary).with_mnemonic('i')])
        }
        #[cfg(target_os = "linux")]
        PanelPhase::Installing => (None, vec![close]),
        #[cfg(target_os = "linux")]
        PanelPhase::Restart => (Some(UiMessage::new("updates.linuxRestartHint")), vec![later, A::new(UiMessage::new("updates.linuxRestart"), IconName::RefreshCw, Tone::Primary).with_mnemonic('r')]),
    }
}

// 只有关闭或确认重启才结束提示，其他操作在原提示视图中完成。
pub(crate) fn panel_action(phase: PanelPhase, index: usize, window: &mut Window, cx: &mut App) -> bool {
    if index == 0 { return false; }
    if !phase.same_controls(panel_phase(cx)) { return true; }
    match phase {
        PanelPhase::Available if index == SKIP_VERSION => return false,
        PanelPhase::Available | PanelPhase::Failed => start(window, cx),
        PanelPhase::Downloading(_) => {
            if let Some(transfer) = &cx.global::<Updates>().install.transfer { transfer.cancel.cancel(); }
            cx.refresh_windows();
        }
        #[cfg(target_os = "linux")]
        PanelPhase::Ready => linux::ready_action(index, window, cx),
        #[cfg(not(target_os = "linux"))]
        PanelPhase::Ready => return false,
        #[cfg(target_os = "linux")]
        PanelPhase::Restart => return false,
        _ => {}
    }
    true
}

fn start(window: &mut Window, cx: &mut App) {
    let state = &cx.global::<Updates>().install;
    if !matches!(state.phase(), PanelPhase::Available | PanelPhase::Failed) || busy(cx) { return; }
    let Some(release) = &state.release else { return; };
    let candidate = match Candidate::from_release(release) {
        Ok(candidate) => candidate,
        Err(error) => {
            cx.global_mut::<Updates>().install.failure = Some(error);
            cx.refresh_windows();
            return;
        }
    };
    let owner = window.window_handle();
    let cancel = Arc::new(DownloadCancel::default());
    let state = cx.global_mut::<Updates>();
    state.install.failure = None;
    state.install.transfer = Some(Transfer { owner, cancel: cancel.clone(), percent: 0 });
    state.notice = None;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let work = cx.background_executor().spawn(async move {
        installer::download(candidate, &cancel, |p| { let _ = tx.send(p); })
    });
    let task = cx.spawn(async move |cx| {
        while let Some(p) = rx.recv().await {
            cx.update(|cx| {
                if let Some(t) = &mut cx.global_mut::<Updates>().install.transfer { t.percent = p; }
                cx.refresh_windows();
            });
        }
        let result = work.await;
        cx.update(|cx| {
            let state = &mut cx.global_mut::<Updates>().install;
            let Some(t) = state.transfer.take() else { return; };
            if t.cancel.cancelled() {
                if state.panel_owner.is_none() { state.release = None; }
                cx.refresh_windows();
                return;
            }
            let message = match result {
                Ok(verified) => { state.ready = Some(verified); UiMessage::new("updates.readyNotice") }
                Err(error) => { state.failure = Some(error); UiMessage::new("updates.downloadFailedNotice") }
            };
            notify_result(t.owner, message, cx);
            cx.refresh_windows();
        });
    });
    cx.global_mut::<Updates>().task = Some(task);
    cx.refresh_windows();
}

pub(crate) fn launch_after_close(cx: &mut App) -> Result<(),String> {
    #[cfg(target_os = "linux")]
    linux::restart(cx)?;
    #[cfg(not(target_os = "linux"))]
    let ready = cx.try_global::<Updates>().and_then(|s| s.install.ready.as_ref()).ok_or_else(|| ToolbarLocale::current(cx).app_text("installer.noVerified").to_owned())?;
    #[cfg(not(target_os = "linux"))]
    ready.launch().map_err(|message| message.render(ToolbarLocale::current(cx)))?;
    Settings::set(cx,"nativeReleaseNotesVersion",serde_json::json!(env!("CARGO_PKG_VERSION")));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_panel_controls_follow_live_download_and_completion() {
        let install = InstallState::default();
        let locale = ToolbarLocale::fallback();
        let (_, available) = controls(&install, PanelPhase::Available);
        assert_eq!(available[1].label.render(locale), locale.text("nativeUpdateDownload"));
        assert_eq!(available[SKIP_VERSION].label.render(locale), locale.text("softwareUpdateDismissVersion"));
        let (progress, downloading) = controls(&install, PanelPhase::Downloading(42));
        assert!(progress.unwrap().render(locale).contains("42%"));
        assert_eq!(downloading[0].label.render(locale), locale.app_text("compact.update.background"));
        assert_eq!(downloading[1].label.render(locale), locale.text("nativeUpdateCancel"));
        let (verification, _) = controls(&install, PanelPhase::Downloading(100));
        assert_eq!(verification.unwrap().render(locale), locale.app_text("updates.verifying"));
        let (_, ready) = controls(&install, PanelPhase::Ready);
        #[cfg(target_os = "linux")]
        assert_eq!(ready[1].label.render(locale), locale.app_text("updates.linuxInstall"));
        #[cfg(not(target_os = "linux"))]
        assert_eq!(ready[1].label.render(locale), locale.text("nativeUpdateInstall"));
        assert_eq!(controls(&install, PanelPhase::Cancelling).1.len(), 1);
        // 旧的取消点击不能在下载完成后触发安装。
        assert!(PanelPhase::Downloading(42).same_controls(PanelPhase::Downloading(100)));
        assert!(!PanelPhase::Downloading(99).same_controls(PanelPhase::Ready));
    }

    #[test]
    fn failed_download_keeps_a_retry_action() {
        let install = InstallState { failure: Some(UiMessage::raw("fixture failure")), ..Default::default() };
        let locale = ToolbarLocale::fallback();
        assert_eq!(install.phase(), PanelPhase::Failed);
        let (detail, actions) = controls(&install, install.phase());
        assert!(detail.unwrap().render(locale).contains("fixture failure"));
        assert_eq!(actions[1].label.render(locale), locale.app_text("updates.retryDownload"));
    }
}
