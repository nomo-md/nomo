//! 检查官方 Release；MSIX 由 Microsoft Store 更新，安装版和便携版保留既有更新入口。
use super::{dialogs::{self, SecondaryDialog, SecondaryKind, SecondaryAction as A, Tone}, components::IconName, toolbar_i18n::{ToolbarLocale, UiMessage}};
use crate::settings::Settings;
use gpui::{App, AppContext, AnyWindowHandle, Entity, Global, Task, Window, IntoElement};
use serde::Deserialize;
use std::time::Duration;
mod notice;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod installer;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod install_ui;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) use install_ui::launch_after_close;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(super) use install_ui::{PanelPhase, panel_phase, panel_controls, panel_action, panel_closing};

#[derive(Default)]
struct Updates { started:bool, busy:bool, task:Option<Task<()>>, notice:Option<(AnyWindowHandle,Entity<notice::UpdateNotice>)>, pending:Option<(AnyWindowHandle,Pending)>,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))] install:install_ui::InstallState }
enum Pending { Release(Release,bool), Failure(UiMessage) }
impl Global for Updates {}
#[derive(Clone,Deserialize)]
struct Release {tag_name:String, html_url:String, body:Option<String>, published_at:Option<String>,#[serde(default)]assets:Vec<ReleaseAsset>,
    #[cfg(target_os = "linux")] #[serde(skip)] linux_package:Option<installer::LinuxPackage> }
#[derive(Clone,Deserialize)]
struct ReleaseAsset {name:String,browser_download_url:String, #[cfg(any(windows, target_os = "macos", target_os = "linux"))] #[serde(default)] size:u64, #[cfg(any(windows, target_os = "macos", target_os = "linux"))] digest:Option<String>}
fn installed_app(_release:&Release)->bool {
    #[cfg(target_os = "linux")] { installer::Candidate::from_release(_release).is_ok() }
    #[cfg(any(windows, target_os = "macos"))] { installer::installed() }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))] { false }
}
#[cfg(target_os = "macos")]
pub(crate) fn run_install_command()->Option<i32> { installer::run_command() }
fn portable_download(release:&Release)->Option<String>{
    let architecture=if cfg!(target_arch="aarch64"){["aarch64","arm64"]}else{["x64","x86_64"]};
    release.assets.iter().find_map(|asset|{
        let name=asset.name.to_ascii_lowercase();
        let platform=if cfg!(windows){name.ends_with(".zip")}else if cfg!(target_os="macos"){name.ends_with(".app.tar.gz")}else{false};
        if !platform||!name.starts_with("nomo")||!architecture.iter().any(|architecture|name.contains(architecture)){return None;}
        let url=url::Url::parse(&asset.browser_download_url).ok()?;
        (url.scheme()=="https"&&url.host_str()==Some("github.com")&&url.path().starts_with("/nomo-md/nomo/releases/download/")).then(||url.to_string())
    })
}
fn version(value:&str)->Option<(u64,u64,u64)> {let mut parts=value.trim_start_matches('v').split('.');let result=(parts.next()?.parse().ok()?,parts.next()?.parse().ok()?,parts.next()?.parse().ok()?);if parts.next().is_some(){None}else{Some(result)}}
pub(crate) fn busy(cx:&App)->bool {cx.try_global::<Updates>().is_some_and(|state|state.busy)}
pub(crate) fn chrome_state(cx:&App) -> Option<super::chrome::ChromeUpdateState> {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))] if let Some(stage) = install_ui::stage(cx) { return Some(stage); }
    cx.try_global::<Updates>()?.notice.as_ref().map(|_| super::chrome::ChromeUpdateState::Available)
}
pub(crate) fn action(window:&mut Window, cx:&mut App) {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))] if install_ui::handle_action(window,cx) { return; }
    check(window,cx,false);
}
pub(crate) fn startup(window:&mut Window,cx:&mut App) {
    if cx.try_global::<Updates>().is_some_and(|state|state.started){return;}
    if cx.try_global::<Updates>().is_none(){cx.set_global(Updates::default());}
    cx.global_mut::<Updates>().started=true;
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    cx.background_executor().spawn(async {
        if let Err(error) = installer::clean_stale() {
            crate::app_logger::warn("UpdateCache", &format!("旧更新包清理失败，已保留：{error}"));
        }
    }).detach();
    if cx.global::<Settings>().bool("softwareUpdateAutoCheckEnabled"){check(window,cx,true);}
}
pub(crate) fn check(window:&mut Window,cx:&mut App,startup:bool) {
    if busy(cx)||window.has_active_prompt(){return;}
    #[cfg(windows)]
    match crate::windows_integration::current_package_family_name() {
        Ok(Some(_)) => { if !startup { show_store_update(window,cx); } return; }
        Err(error) => { if startup { eprintln!("[Update] {error}"); } else { show_error(error,window,cx); } return; }
        Ok(None) => {},
    }
    if cx.try_global::<Updates>().is_none(){cx.set_global(Updates::default());}
    cx.global_mut::<Updates>().busy=true;
    let previous=cx.global::<Settings>().string("nativeReleaseNotesVersion");
    let just_updated= startup && !previous.is_empty() && version(&previous)<version(env!("CARGO_PKG_VERSION"));
    let endpoint=if just_updated {format!("https://api.github.com/repos/nomo-md/nomo/releases/tags/v{}",env!("CARGO_PKG_VERSION"))}else{"https://api.github.com/repos/nomo-md/nomo/releases/latest".into()};
    let task=cx.background_executor().spawn(async move {fetch(&endpoint)});
    let mut context=window.to_async(cx);
    let task=cx.spawn(async move |cx| {
        let result=task.await;
        cx.update(|cx|{cx.global_mut::<Updates>().busy=false;cx.refresh_windows();});
        let _=context.update(|window,cx| match result {
            Ok(release)=>{
                let newer=version(&release.tag_name)>version(env!("CARGO_PKG_VERSION"));
                if startup && !newer && !just_updated {Settings::set(cx,"nativeReleaseNotesVersion",serde_json::json!(env!("CARGO_PKG_VERSION")));return;}
                if startup && newer {
                    let dismissed=cx.global::<Settings>().string("softwareUpdateDismissedVersion");
                    if dismissed.trim_start_matches('v')==release.tag_name.trim_start_matches('v'){return;}
                    if !dismissed.is_empty(){Settings::set(cx,"softwareUpdateDismissedVersion",serde_json::json!(""));}
                    let notice=cx.new(|cx|notice::UpdateNotice::new(release,cx));
                    cx.global_mut::<Updates>().notice=Some((window.window_handle(),notice));cx.refresh_windows();return;
                }
                if window.has_active_prompt(){cx.global_mut::<Updates>().pending=Some((window.window_handle(),Pending::Release(release,just_updated)));return;}
                show_release(release,just_updated,window,cx);
            }
            Err(error)=>{if startup {eprintln!("[Update] {error}");}else if window.has_active_prompt(){cx.global_mut::<Updates>().pending=Some((window.window_handle(),Pending::Failure(error)));}else{show_error(error,window,cx);}}
        });
    });
    cx.global_mut::<Updates>().task=Some(task);
    cx.refresh_windows();
}
#[cfg(windows)]
fn show_store_update(window:&mut Window,cx:&mut App) {
    let title=UiMessage::new("updates.storeTitle");
    let message=UiMessage::new("updates.storeMessage");
    let open=UiMessage::new("updates.storeOpen");
    let dialog=SecondaryDialog {kind:SecondaryKind::Update,title:title.into(),message:message.into(),detail:Some(UiMessage::raw(format!("Nomo {}",env!("CARGO_PKG_VERSION")))),notes:None,
        actions:vec![A::new(UiMessage::toolbar("close"),IconName::Close,Tone::Normal).with_mnemonic('c'),A::new(open,IconName::ExternalLink,Tone::Primary).with_mnemonic('o')],cancel:0,remember:None,leading:Vec::new()};
    let response=dialogs::choose(dialog,window,cx);
    window.to_async(cx).spawn(async move |context| {let choice=response.await;if choice.index==1 {let _=context.update(|window,cx| {
        if let Err(error)=crate::windows_integration::open_store_updates(){show_error(error,window,cx);}
    });}}).detach();
}
pub(crate) fn present_pending(window:&mut Window,cx:&mut App)->bool {
    let matches=cx.try_global::<Updates>().and_then(|state|state.pending.as_ref()).is_some_and(|(owner,_)|*owner==window.window_handle());
    if !matches||window.has_active_prompt(){return false;}
    if let Some((_,pending))=cx.global_mut::<Updates>().pending.take(){match pending {Pending::Release(release,success)=>show_release(release,success,window,cx),Pending::Failure(error)=>show_error(error,window,cx)}return true;}
    false
}
pub(crate) fn defer_pending(window:&Window,cx:&mut App) {
    if !window.has_active_prompt() && cx.try_global::<Updates>().and_then(|state|state.pending.as_ref()).is_some_and(|(owner,_)|*owner==window.window_handle()) {
        window.defer(cx,|window,cx|{present_pending(window,cx);});
    }
}
// 保留原有的响应顺序（0 关闭，1 下载或打开），仅在发现新版本时追加跳过操作。
const SKIP_VERSION: usize = 2;

fn skip_action() -> A {
    A::new(UiMessage::toolbar("softwareUpdateDismissVersion"), IconName::Close, Tone::Quiet).with_mnemonic('k')
}

fn skip_version(tag: &str, cx: &mut App) {
    Settings::set(cx, "softwareUpdateDismissedVersion", serde_json::json!(tag.trim_start_matches('v')));
}

fn show_release(release:Release,success:bool,window:&mut Window,cx:&mut App) {
    let newer=version(&release.tag_name)>version(env!("CARGO_PKG_VERSION"));
    let installed=newer && installed_app(&release);
    let in_app=installed && newer && !success;
    let download=if newer && !installed {portable_download(&release)}else{None};
    let primary=download.clone().unwrap_or_else(||release.html_url.clone());
    let tag = release.tag_name.trim_start_matches('v');
    let title = if success {
        UiMessage::toolbar("softwareUpdateInstalledTitle").arg("version", tag)
    } else if newer {
        UiMessage::new("compact.update.release").arg("version", tag)
    } else {
        UiMessage::new("compact.update.current")
    };
    let body = release.body.as_deref().unwrap_or_default();
    let message = if success || newer {
        let highlight = notice::notice_summary(body);
        if highlight.is_empty() { UiMessage::toolbar("softwareUpdateReleaseFallback") }
        else { UiMessage::raw(highlight) }
    } else {
        UiMessage::raw(format!("Nomo v{}", env!("CARGO_PKG_VERSION")))
    };
    let dismiss = if success || !newer { "compact.update.done" } else { "compact.update.later" };
    let dismiss_key = if success { 's' } else if newer { 'l' } else { 'c' };
    let mut actions=vec![A::new(UiMessage::new(dismiss),if success{IconName::Check}else{IconName::Close},if success || !newer{Tone::Primary}else{Tone::Normal}).with_mnemonic(dismiss_key)];
    if newer && !success {
        let (label, key) = if in_app { ("nativeUpdateDownload", 'd') } else if download.is_some() {
            ("softwareUpdateDownloadPortable", 'd')
        } else {
            ("nativeViewRelease", 'v')
        };
        actions.push(A::new(UiMessage::toolbar(label), if in_app { IconName::Download } else { IconName::ExternalLink }, Tone::Primary).with_mnemonic(key));
        actions.push(skip_action());
    }
    let date = release.published_at.as_deref().and_then(|date| date.split('T').next()).unwrap_or_default();
    let summary = update_summary(body);
    let locale = ToolbarLocale::current(cx);
    let notes = format!("{}\n\n{}  {}  [{}]({})",
        if summary.is_empty() { locale.text("softwareUpdateReleaseFallback") } else { summary },
        release.tag_name, date, locale.text("softwareUpdateFullReleaseNotes"), release.html_url);
    // 安装版的操作提示由实时阶段提供，手动替换包必须标出平台步骤。
    let detail = download.as_ref().map(|_| UiMessage::new(if cfg!(target_os="macos") {
        "updates.macosManualHint"
    } else {
        "updates.portableHint"
    }));
    let dialog=SecondaryDialog {kind:if success {SecondaryKind::UpdateSuccess}else{SecondaryKind::Update},title,message,detail,notes:Some(notes),actions,cancel:0,remember:None,leading:Vec::new()};
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    if in_app { install_ui::show(release,dialog,window,cx); return; }
    let response=dialogs::choose(dialog,window,cx);
    window.to_async(cx).spawn(async move |context| {let choice=response.await;let _=context.update(|_,cx| {
        if success {Settings::set(cx,"nativeReleaseNotesVersion",serde_json::json!(env!("CARGO_PKG_VERSION")));}
        if choice.index == SKIP_VERSION { skip_version(&release.tag_name, cx); }
        if choice.index==1 {
            cx.open_url(&primary);
        }
    });}).detach();
}
pub(crate) fn show_error(error:impl Into<UiMessage>,window:&mut Window,cx:&mut App) {
    let dialog=SecondaryDialog {kind:SecondaryKind::Update,title:UiMessage::toolbar("nativeUpdateFailed"),message:error.into(),detail:None,notes:None,actions:vec![
        A::new(UiMessage::toolbar("close"), IconName::Close, Tone::Normal).with_mnemonic('c'),
        A::new(UiMessage::new("compact.update.retry"), IconName::RefreshCw, Tone::Primary).with_mnemonic('r'),
    ],cancel:0,remember:None,leading:Vec::new()};
    let response=dialogs::choose(dialog,window,cx);
    window.to_async(cx).spawn(async move |context| {let choice=response.await;if choice.index==1 {let _=context.update(|window,cx|action(window,cx));}}).detach();
}
pub(crate) fn render_notice(window:&Window,cx:&App)->Option<gpui::AnyElement> {
    let (owner,notice)=cx.try_global::<Updates>()?.notice.as_ref()?;
    if *owner!=window.window_handle(){return None;}
    Some(notice.clone().into_any_element())
}
pub(crate) fn prune_closed_windows(cx:&mut App) {
    let windows=cx.windows();
    if cx.try_global::<Updates>().is_some() {
        let state=cx.global_mut::<Updates>();
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))] state.install.owner_closed(&windows);
        if state.notice.as_ref().is_some_and(|(owner,_)|!windows.contains(owner)){state.notice=None;}
        if state.pending.as_ref().is_some_and(|(owner,_)|!windows.contains(owner)){state.pending=None;}
    }
}
// 发布正文保留完整内容；应用优先读取显式摘要，旧版正文继续沿用安装包前的内容。
fn update_summary(source:&str)->&str {
    source.split_once("<!-- nomo-update-summary:start -->")
        .and_then(|(_,rest)|rest.split_once("<!-- nomo-update-summary:end -->"))
        .map(|(summary,_)|summary.trim()).filter(|summary|!summary.is_empty())
        .unwrap_or_else(||strip_packages(source).trim())
}
fn strip_packages(source:&str)->&str {
    let mut offset=0;
    for line in source.split_inclusive('\n') {
        let trimmed=line.trim();let heading=trimmed.trim_start_matches('#');let level=trimmed.len()-heading.len();
        let lower=heading.to_lowercase();
        if (1..=6).contains(&level)&&heading.starts_with(char::is_whitespace)&&["安装包","安裝包","installation package","download"].iter().any(|word|lower.contains(word)){return &source[..offset];}
        offset+=line.len();
    }
    source
}
struct FetchError { message:UiMessage, retryable:bool }
impl FetchError {
    fn terminal(message:impl Into<UiMessage>)->Self {Self{message:message.into(),retryable:false}}
}
fn metadata_proxy_url(endpoint:&str)->Option<String> {
    let url=url::Url::parse(endpoint).ok()?;
    let expected_tag=format!("/repos/nomo-md/nomo/releases/tags/v{}",env!("CARGO_PKG_VERSION"));
    let allowed=url.scheme()=="https"&&url.host_str()==Some("api.github.com")
        &&(matches!(url.path(),"/repos/nomo-md/nomo/releases/latest")||url.path()==expected_tag);
    let valid=allowed&&url.username().is_empty()&&url.password().is_none()&&url.port().is_none()&&url.query().is_none()&&url.fragment().is_none();
    valid.then(||format!("https://gh-proxy.com/{endpoint}"))
}
fn metadata_status_allows_mirror(status:reqwest::StatusCode)->bool {
    use reqwest::StatusCode as S;
    // A known-good, fixed Release GET can receive an HTML 400 on the official route.
    // Try the allowlisted mirror once; do not resend the rejected request to GitHub.
    matches!(status,S::BAD_REQUEST|S::FORBIDDEN|S::REQUEST_TIMEOUT|S::TOO_MANY_REQUESTS)||status.is_server_error()
}
fn metadata_error(error:reqwest::Error)->FetchError {
    let retryable=error.status().map(metadata_status_allows_mirror).unwrap_or_else(||!error.is_builder());
    FetchError{message:UiMessage::raw(error.without_url()),retryable}
}
async fn fetch_once(client:&reqwest::Client,endpoint:&str)->Result<Release,FetchError> {
    let mut response=client.get(endpoint).header("User-Agent",concat!("Nomo/",env!("CARGO_PKG_VERSION"))).header("Accept","application/vnd.github+json").send().await.map_err(metadata_error)?.error_for_status().map_err(metadata_error)?;
    let mut bytes=Vec::new();
    while let Some(chunk)=response.chunk().await.map_err(metadata_error)? {if bytes.len()+chunk.len()>1024*1024{return Err(FetchError::terminal(UiMessage::new("update.metadataBudget")));}bytes.extend_from_slice(&chunk);}
    let mut release:Release=serde_json::from_slice(&bytes).map_err(|error|FetchError::terminal(UiMessage::raw(error.to_string())))?;
    if version(&release.tag_name).is_none(){return Err(FetchError::terminal(UiMessage::new("update.invalidVersion")));}
    let url=url::Url::parse(&release.html_url).map_err(|error|FetchError::terminal(UiMessage::raw(error.to_string())))?;
    if url.scheme()!="https"||url.host_str()!=Some("github.com")||!url.path().starts_with("/nomo-md/nomo/releases/tag/"){return Err(FetchError::terminal(UiMessage::new("update.invalidSource")));}
    if let Some(body)=&mut release.body {let mut end=body.len().min(64*1024);while !body.is_char_boundary(end){end-=1;}body.truncate(end);}
    Ok(release)
}
fn fetch(endpoint:&str)->Result<Release,UiMessage> {
    let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|error|error.to_string())?;
    runtime.block_on(async {
        crate::ensure_tls_provider();
        let client=reqwest::Client::builder().timeout(Duration::from_secs(15)).redirect(reqwest::redirect::Policy::none()).build().map_err(|error|error.to_string())?;
        match fetch_once(&client,endpoint).await {
            Ok(release)=>{
                #[cfg(target_os = "linux")]
                let release = {
                    let mut release = release;
                    if version(&release.tag_name) > version(env!("CARGO_PKG_VERSION")) {
                        release.linux_package = installer::LinuxPackage::detect();
                    }
                    release
                };
                Ok(release)
            },
            Err(error) if error.retryable=>{
                let proxy=metadata_proxy_url(endpoint).ok_or_else(||UiMessage::new("update.invalidSource"))?;
                fetch_once(&client,&proxy).await.map(|release|{crate::app_logger::warn("Update","官方 Release API 不可用，本次元数据来自 gh-proxy");release}).map_err(|proxy_error|proxy_error.message)
            },
            Err(error)=>Err(error.message),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::metadata_proxy_url;

    #[test]
    fn bad_request_allows_mirror_but_missing_release_does_not() {
        assert!(super::metadata_status_allows_mirror(reqwest::StatusCode::BAD_REQUEST));
        assert!(!super::metadata_status_allows_mirror(reqwest::StatusCode::NOT_FOUND));
    }

    #[test]
    #[ignore = "queries the public release service"]
    fn live_latest_release_metadata() {
        let release=super::fetch("https://api.github.com/repos/nomo-md/nomo/releases/latest").unwrap();
        println!("Latest release: {} ({} assets)",release.tag_name,release.assets.len());
    }

    #[test]
    fn metadata_proxy_is_limited_to_nomos_release_endpoints() {
        let latest="https://api.github.com/repos/nomo-md/nomo/releases/latest";
        assert_eq!(metadata_proxy_url(latest),Some(format!("https://gh-proxy.com/{latest}")));
        let tag=format!("https://api.github.com/repos/nomo-md/nomo/releases/tags/v{}",env!("CARGO_PKG_VERSION"));
        assert!(metadata_proxy_url(&tag).is_some());
        assert!(metadata_proxy_url("https://example.com/repos/nomo-md/nomo/releases/latest").is_none());
        assert!(metadata_proxy_url("https://api.github.com/repos/nomo-md/other/releases/latest").is_none());
        assert!(metadata_proxy_url("https://api.github.com/repos/nomo-md/nomo/releases/latest?x=1").is_none());
        assert!(metadata_proxy_url("https://api.github.com/repos/nomo-md/nomo/releases/tags/v9.9.9").is_none());
    }
}
