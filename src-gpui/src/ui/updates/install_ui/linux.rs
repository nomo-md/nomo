use super::*;

// 安装事务由整个应用持有。只有下载阶段随最后一个窗口关闭而取消。
#[derive(Default)]
pub(super) enum State {
    #[default]
    Ready,
    Installing,
    Failed(UiMessage),
    Installed(String),
}

pub(super) fn ready_controls(install: &InstallState, later: A) -> (Option<UiMessage>, Vec<A>) {
    let detail = match &install.linux {
        State::Failed(error) => error.clone().context("updates.installFailedDetail"),
        _ => UiMessage::new("updates.linuxInstallHint"),
    };
    (Some(detail), vec![
        later,
        A::new(UiMessage::new("updates.linuxInstall"), IconName::Download, Tone::Primary).with_mnemonic('i'),
        A::new(UiMessage::new("updates.linuxShowPackage"), IconName::ExternalLink, Tone::Normal).with_mnemonic('o'),
    ])
}

pub(super) fn ready_action(index: usize, window: &Window, cx: &mut App) {
    match index {
        1 => start_install(window, cx),
        2 => {
            if let Some(ready) = &mut cx.global_mut::<Updates>().install.ready {
                ready.keep_for_manual_install();
                let path = ready.path().to_owned();
                cx.reveal_path(&path);
            }
        }
        _ => {}
    }
}

fn start_install(window: &Window, cx: &mut App) {
    let state = &mut cx.global_mut::<Updates>().install;
    let Some(mut ready) = state.ready.take() else {
        return;
    };
    state.linux = State::Installing;
    let owner = window.window_handle();
    cx.refresh_windows();
    let work = cx.background_executor().spawn(async move {
        ready.verify_file()?;
        let result = ready.install().await;
        Ok::<_, UiMessage>((ready, result))
    });
    let task = cx.spawn(async move |cx| {
        let result = work.await;
        cx.update(|cx| {
            let state = &mut cx.global_mut::<Updates>().install;
            let message = match result {
                Ok((ready, Ok(()))) => {
                    let version = ready.version.clone();
                    state.linux = State::Installed(version.clone());
                    Settings::set(
                        cx,
                        "nativeReleaseNotesVersion",
                        serde_json::json!(env!("CARGO_PKG_VERSION")),
                    );
                    UiMessage::toolbar("softwareUpdateInstalledTitle").arg("version", version)
                }
                Ok((mut ready, Err(error))) => {
                    ready.keep_for_manual_install();
                    state.ready = Some(ready);
                    state.linux = State::Failed(error);
                    UiMessage::new("updates.linuxInstallFailed")
                }
                Err(error) => {
                    state.linux = State::Ready;
                    state.failure = Some(error);
                    UiMessage::new("updates.downloadFailedNotice")
                }
            };
            notify_result(owner, message, cx);
            cx.refresh_windows();
        });
    });
    cx.global_mut::<Updates>().task = Some(task);
}

pub(super) fn restart(cx: &App) -> Result<(), String> {
    if !matches!(cx.global::<Updates>().install.linux, State::Installed(_)) {
        return Err(ToolbarLocale::current(cx)
            .app_text("installer.noVerified")
            .to_owned());
    }
    installer::restart().map_err(|message| message.render(ToolbarLocale::current(cx)))
}
