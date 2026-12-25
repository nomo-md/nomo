//! Nomo GPUI 原生入口。
//!
//! 用法：`nomo [文件或目录 ...]`。目录作为侧栏根目录打开，文件各开一个标签。

#![cfg_attr(all(target_os = "windows", not(debug_assertions), not(test)), windows_subsystem = "windows")]

mod snapshots;
mod clipboard;
#[cfg(test)]
mod document;
mod document_export;
mod editor;
mod nomo_mark;
mod open_profile;
mod frame_profile;
#[cfg(feature = "automation")]
mod automation;
#[cfg(windows)]
mod open_instance;
#[cfg(windows)]
mod windows_integration;
#[cfg(windows)]
mod windows_print_security;
mod embeds;
mod embedded_images;
mod images;
mod image_import;
mod kp;
mod layout;
mod markdown;
mod markdown_templates;
mod review_action;
mod reviews;
mod settings;
mod spell_check;
mod app_data;
mod legacy_records;
mod theme;
mod ui;
mod window_placement;

#[allow(dead_code)] // 仅接入现有会话 API，其余原版服务保留原实现。
mod text_boundary;
mod text_document;
mod models;
mod file_system;
mod webdav;
mod app_logger {
    pub fn warn(scope: &str, message: &str) { eprintln!("[{scope}] {message}"); }
}

// 会话既有异步测试共用一个 Tokio 运行时。
#[cfg(test)]
mod async_runtime {
    fn runtime() -> &'static tokio::runtime::Runtime {
        static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
        RUNTIME.get_or_init(|| tokio::runtime::Runtime::new().expect("test runtime"))
    }
    pub fn block_on<F: std::future::Future>(future:F)->F::Output { runtime().block_on(future) }
    pub fn spawn<F:std::future::Future+Send+'static>(future:F)->tokio::task::JoinHandle<F::Output>
        where F::Output:Send+'static { runtime().spawn(future) }
}

use gpui::{App, AppContext, Bounds, Menu, MenuItem, TitlebarOptions, WindowBounds, WindowOptions, point, px, size};
use std::path::PathBuf;
use ui::workspace::{self, Workspace};
use window_placement::WindowPlacement;

#[derive(Clone, Copy)]
enum QuitReason { Normal, Reset(app_data::Scope), #[cfg(any(windows, target_os = "macos", target_os = "linux"))] Install }
struct PendingQuit {
    reason: QuitReason,
    preferred_window: Option<gpui::AnyWindowHandle>,
    placement: Option<WindowPlacement>,
    windows: Vec<(u64, Option<WindowPlacement>)>,
}
struct QuitRequested(Option<PendingQuit>);
impl gpui::Global for QuitRequested {}
struct LastActiveWorkspace(gpui::AnyWindowHandle);
impl gpui::Global for LastActiveWorkspace {}

pub(crate) fn cancel_quit(cx:&mut App){
    cx.set_global(QuitRequested(None));
    #[cfg(windows)]
    if cx.has_global::<ui::tray::windows::SetupQuitCancelled>() {
        cx.remove_global::<ui::tray::windows::SetupQuitCancelled>().signal();
    }
}
pub(crate) fn quit_requires_save_confirmation(cx: &App) -> bool {
    #[cfg(windows)]
    if cx.has_global::<ui::tray::windows::SetupQuitCancelled>() { return true; }
    matches!(cx.try_global::<QuitRequested>().and_then(|request| request.0.as_ref()).map(|q| q.reason),
        Some(QuitReason::Reset(app_data::Scope::All | app_data::Scope::Usage)))
}
pub(crate) fn quit_workspaces(cx:&mut App){
    request_quit(QuitReason::Normal,cx);
}
fn workspaces_ready_to_quit(cx: &mut App) -> bool {
    cx.windows().into_iter().filter_map(|w| w.downcast::<Workspace>()).all(|handle|
        handle.update(cx, |workspace, window, cx| workspace.can_quit_to_install(window, cx)).unwrap_or(false))
}

#[cfg(windows)]
fn quit_for_setup(cancelled: ui::tray::windows::SetupQuitCancelled, cx: &mut App) {
    if cx.try_global::<QuitRequested>().is_some_and(|request| request.0.is_some()) || !workspaces_ready_to_quit(cx) {
        cancelled.signal();
        return;
    }
    cx.set_global(cancelled);
    quit_workspaces(cx);
}

pub(crate) fn quit_to_reset(scope: app_data::Scope, cx: &mut App) {
    if !workspaces_ready_to_quit(cx) { return; }
    request_quit(QuitReason::Reset(scope), cx);
}
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) fn quit_to_install(cx:&mut App){
    if !workspaces_ready_to_quit(cx) { return; }
    request_quit(QuitReason::Install,cx);
}
fn preferred_workspace(cx: &App) -> Option<gpui::WindowHandle<Workspace>> {
    let windows = cx.windows();
    let last_active = cx.try_global::<LastActiveWorkspace>().map(|last| last.0);
    cx.active_window().into_iter().chain(last_active)
        .filter(|handle| windows.contains(handle))
        .find_map(|handle| handle.downcast::<Workspace>())
        .or_else(|| windows.into_iter().find_map(|handle| handle.downcast::<Workspace>()))
}

fn request_quit(reason: QuitReason,cx:&mut App){
    // 批量关闭会改变焦点。先选定窗口，确认关闭时再读取它的最终位置。
    let preferred_window = preferred_workspace(cx).map(gpui::AnyWindowHandle::from);
    cx.set_global(QuitRequested(Some(PendingQuit { reason, preferred_window, placement: None, windows: Vec::new() })));
    for handle in cx.windows().into_iter().filter_map(|window|window.downcast::<Workspace>()) {
        if cx.global::<QuitRequested>().0.is_none() { break; }
        let _=handle.update(cx,|workspace,window,cx|{if workspace.request_quit(window,cx){window.remove_window();}});
    }
    finish_quit(cx);
}
fn finish_quit(cx:&mut App){
    if !cx.try_global::<QuitRequested>().is_some_and(|request| request.0.is_some()) { return; }
    if cx.windows().iter().any(|window|window.downcast::<Workspace>().is_some()){return;}
    // 此时工作区已全部同意退出。外部安装器以进程退出为成功信号。
    let Some(PendingQuit { reason: _reason, placement, windows, .. }) = cx.global_mut::<QuitRequested>().0.take() else { return; };
    Workspace::remember_quit_windows(windows, cx);
    #[cfg(windows)]
    if cx.has_global::<ui::tray::windows::SetupQuitCancelled>() {
        cx.remove_global::<ui::tray::windows::SetupQuitCancelled>();
    }
    if let Some(placement) = placement { placement.save(); }
    if let QuitReason::Reset(scope) = _reason && let Err(error) = app_data::launch_after_close(scope) {
        app_data::show_error(&error);
        reopen_after_failed_quit(cx, |_, _| {});
        return;
    }
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    if matches!(_reason, QuitReason::Install) && let Err(error)=ui::updates::launch_after_close(cx) {
        reopen_after_failed_quit(cx, move |handle, cx| {
            let _ = handle.update(cx, |_, window, cx| ui::updates::show_error(error, window, cx));
        });
        return;
    }
    for handle in cx.windows(){let _=handle.update(cx,|_,window,_|window.remove_window());}
    cx.quit();
}

// 在最后一个窗口的关闭回调中安排异步重开时，先阻止 GPUI 自动退出。
fn reopen_after_failed_quit(cx: &mut App, ready: impl FnOnce(gpui::WindowHandle<Workspace>, &mut App) + 'static) {
    cx.set_quit_mode(gpui::QuitMode::Explicit);
    let opening = try_open_workspace(Vec::new(), cx);
    cx.spawn(async move |cx| {
        let result = opening.await;
        cx.update(|cx| {
            cx.set_quit_mode(gpui::QuitMode::Default);
            match result {
                Ok(handle) => ready(handle, cx),
                Err(error) => {
                    app_data::show_error(&format!("重新打开窗口失败：{error}"));
                    if cx.windows().is_empty() { cx.quit(); }
                }
            }
        });
    }).detach();
}

fn save_closing_workspace_placement(workspace: &Workspace, window: &gpui::Window, cx: &mut App) {
    let handle = window.window_handle();
    let last_window = !cx.windows().iter().any(|other| *other != handle && other.downcast::<Workspace>().is_some());
    let placement = workspace.window_placement(window, cx);
    if cx.try_global::<QuitRequested>().is_some_and(|request| request.0.is_some()) {
        let request = cx.global_mut::<QuitRequested>().0.as_mut().unwrap();
        let preferred = request.preferred_window == Some(handle);
        if preferred || (request.placement.is_none() && last_window) {
            request.placement = placement;
        }
        let entry = (workspace.layout_id(), placement);
        if preferred { request.windows.insert(0, entry); } else { request.windows.push(entry); }
    } else if last_window && let Some(placement) = placement {
        placement.save();
    }
}

pub(crate) fn ensure_tls_provider() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

fn main() {
    ensure_tls_provider();
    if let Some(code) = app_data::run_command() { std::process::exit(code); }
    #[cfg(target_os = "macos")]
    if let Some(code) = ui::updates::run_install_command() { std::process::exit(code); }
    #[cfg(feature = "nomo-mark-demo")]
    let nomo_mark_demo = std::env::args().any(|argument| matches!(argument.as_str(), "--nomo-mark-demo" | "--editor-control-demo"));
    #[cfg(feature = "nomo-mark-demo")]
    let nomo_mark_file = std::env::args().any(|argument| matches!(argument.as_str(), "--nomo-mark" | "--editor-control"));
    let paths: Vec<PathBuf> = std::env::args().skip(1).filter(|argument| !matches!(argument.as_str(), "--nomo-mark-demo" | "--nomo-mark" | "--editor-control-demo" | "--editor-control")).map(PathBuf::from).collect();
    let development_entry = cfg!(feature = "nomo-mark-demo") && std::env::args().any(|argument| matches!(argument.as_str(), "--nomo-mark" | "--nomo-mark-demo" | "--editor-control" | "--editor-control-demo"));
    #[cfg(feature = "automation")]
    if let Err(error) = automation::initialize(&paths) {
        eprintln!("自动化隔离校验失败：{error}");
        std::process::exit(2);
    }
    // 整个进程持有共享租约；退出后清理进程取得独占租约才可删除资料。
    let _data_lease = match app_data::start() {
        Ok(lease) => lease,
        Err(error) => { app_data::show_error(&error); return; }
    };
    #[cfg(windows)]
    let instance=if !development_entry {
        match open_instance::start(&paths) {
            Ok(open_instance::Startup::Forwarded)=>return,
            Ok(open_instance::Startup::Primary(instance))=>Some(instance),
            Err(error)=>{open_instance::show_error(&error);return;}
        }
    }else{None};
    #[cfg(not(windows))]
    let application = gpui_platform::application();
    #[cfg(windows)]
    let _print_com = windows_print_security::initialize().unwrap_or_else(|error| {
        eprintln!("[print] 初始化系统打印回调权限失败：{error}");
        None
    });
    #[cfg(windows)]
    let application = gpui::Application::with_platform(std::rc::Rc::new(
        gpui_platform_windows::WindowsPlatform::new(false).expect("初始化 Windows 平台"),
    ));
    let application = application.with_assets(ui::components::Assets);
    // 平台可能在启动完成前送达文件 URL；只暂存尚未交给 Workspace 的路径。
    let open_state = std::rc::Rc::new(std::cell::RefCell::new((None::<gpui::AsyncApp>, Vec::<PathBuf>::new())));
    if !development_entry {
        let state = open_state.clone();
        application.on_open_urls(move |urls| {
            let paths: Vec<PathBuf> = urls.into_iter().filter_map(|raw| {
                match url::Url::parse(&raw).ok().and_then(|url| url.to_file_path().ok()) {
                    Some(path) => Some(path),
                    None => { eprintln!("忽略非本地文件打开请求"); None }
                }
            }).collect();
            let context = {
                let mut state = state.borrow_mut();
                match &state.0 {
                    Some(context) => context.clone(),
                    None => { state.1.extend(paths); return; }
                }
            };
            if !paths.is_empty() {
                context.update(|cx| open_paths(paths, cx));
            }
        });
        let state = open_state.clone();
        application.on_reopen(move |cx| {
            if state.borrow().0.is_some() { open_paths(Vec::new(), cx); }
        });
    }
    application.run(move |cx: &mut App| {
        // 先放浅色主题占位，窗口创建后按系统外观立即校正。
        cx.set_global(theme::Theme::light());
        cx.set_global(ui::motion::MotionPreference::default());
        let settings = settings::Settings::load();
        webdav::activate(webdav::saved(settings.value("webdav")));
        cx.set_global(settings);
        theme::set_font_overrides(cx);
        theme::catalog::init(cx);
        cx.set_global(images::ImageStore::default());
        cx.set_global(embeds::EmbedStore::default());
        ui::reload_key_bindings(cx);
        ui::dialogs::init(cx);
        cx.on_action(|_: &workspace::Quit,cx|quit_workspaces(cx));
        cx.on_window_closed(|cx,_|{
            // 结束本轮关闭通知后再联动设置窗口，让它也完整走过关闭与释放回调。
            cx.defer(ui::settings_window::close_if_orphaned);
            ui::updates::prune_closed_windows(cx);
            #[cfg(windows)]
            cx.defer(ui::tray::windows::refresh_icon);
            #[cfg(target_os = "macos")]
            if !cx.windows().iter().any(|window| window.downcast::<Workspace>().is_some()) {
                ui::chrome::ViewMenuState::from_settings(cx.global::<settings::Settings>()).sync_native(cx);
            }
            finish_quit(cx);
        }).detach();
        cx.on_action(|_: &workspace::OpenSettings, cx| ui::settings_window::open(cx));
        cx.on_action(|_: &workspace::OpenCommunity, cx| {
            cx.open_url(ui::community_url(ui::toolbar_i18n::ToolbarLocale::current(cx)));
        });
        cx.on_action(|_: &workspace::ReportIssue, cx| cx.open_url(ui::ISSUE_URL));
        set_menus(cx);

        #[cfg(feature = "nomo-mark-demo")]
        if nomo_mark_demo || nomo_mark_file {
            cx.on_window_closed(|cx, _| { if cx.windows().is_empty() { cx.quit(); } }).detach();
            let bounds = Bounds::centered(None, size(px(1100.0), px(800.0)), cx);
            let opening = cx.open_window(WindowOptions { app_id: Some("com.nomo.desktop".into()), window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {title:Some("NomoMark · 开发".into()),..Default::default()}),..Default::default()},
                move |window,cx| {theme::Theme::apply(window.appearance(),cx);cx.new(|cx| if nomo_mark_file { nomo_mark::demo::NomoMarkDemo::file(paths.first().cloned(), window, cx) } else { nomo_mark::demo::NomoMarkDemo::new(window,cx) })});
            cx.spawn(async move |cx| {
                opening.await.expect("打开 NomoMark 开发窗口");
                cx.update(|cx| cx.activate(true));
            }).detach();
            return;
        }

        // 系统直接请求退出时仍可读取当前窗口。应用内退出已在关闭路径保存。
        cx.on_app_quit(|cx| {
            #[cfg(windows)]
            ui::tray::windows::shutdown(cx);
            if let Some(handle) = preferred_workspace(cx)
                && let Ok(Some(placement)) = handle.update(cx, |workspace, window, cx| workspace.window_placement(window, cx))
            {
                placement.save();
            }
            std::future::ready(())
        }).detach();
        let mut paths = paths;
        paths.append(&mut open_state.borrow_mut().1);
        // 只给直接启动的首窗安排提示。打开指定文件或目录时，留到下次直接启动。
        let choose_layout = paths.is_empty() && !cx.global::<settings::Settings>().bool(settings::INTERFACE_LAYOUT_PROMPT_SHOWN);
        let opening = try_open_workspace(paths, cx);
        cx.spawn(async move |cx| {
            let handle = match opening.await {
                Ok(handle) => handle,
                Err(error) => {
                    app_data::show_error(&format!("打开窗口失败：{error}"));
                    cx.update(|cx| cx.quit());
                    return;
                }
            };
            cx.update(|cx| {
                #[cfg(windows)]
                if let Err(error) = ui::tray::windows::install(cx) {
                    app_logger::warn("Tray", &error);
                }
                // 等待首窗时收到的系统请求仍交给首窗处理。
                open_state.borrow_mut().0 = Some(cx.to_async());
                let pending = std::mem::take(&mut open_state.borrow_mut().1);
                if !pending.is_empty() {
                    open_paths(pending, cx);
                } else if choose_layout {
                    let _ = handle.update(cx, Workspace::request_interface_layout);
                }
                #[cfg(windows)]
                if let Some(mut instance)=instance {
                    let mut receiver=instance.receiver.take().expect("instance receiver");
                    cx.set_global(instance);
                    cx.spawn(async move |cx| {
                        while let Some(paths)=receiver.recv().await {
                            cx.update(|cx| open_paths(paths, cx));
                        }
                    }).detach();
                }
                cx.activate(true);
            });
        }).detach();
    });
}

fn open_paths(paths: Vec<PathBuf>, cx: &mut App) {
    let handle = if paths.is_empty() {
        preferred_workspace(cx)
    } else {
        cx.active_window().and_then(|window| window.downcast::<Workspace>())
            .or_else(|| cx.windows().into_iter().find_map(|window| window.downcast::<Workspace>()))
    };
    if let Some(handle) = handle {
        if let Err(error) = handle.update(cx, |workspace, window, cx| {
            if paths.is_empty() {
                workspace.reveal_window(window, cx);
            } else {
                workspace.open_paths(paths, window, cx);
            }
        }) { eprintln!("打开文档窗口失败：{error}"); }
    } else {
        open_workspace(paths, cx);
    }
    cx.activate(true);
}

fn open_workspace(start: impl Into<workspace::WindowStart>, cx: &mut App) {
    let opening = try_open_workspace(start, cx);
    cx.spawn(async move |_| {
        if let Err(error) = opening.await { app_data::show_error(&format!("打开窗口失败：{error}")); }
    }).detach();
}
fn try_open_workspace(start: impl Into<workspace::WindowStart>, cx: &mut App) -> gpui::Task<gpui::Result<gpui::WindowHandle<Workspace>>> {
    let first_workspace = !cx.windows().iter().any(|window| window.downcast::<Workspace>().is_some());
    let placement = if first_workspace { WindowPlacement::restore(cx) } else { None };
    open_workspace_window(start.into(), placement, true, cx)
}

fn open_workspace_window(
    start: workspace::WindowStart, placement: Option<(WindowBounds, gpui::DisplayId)>, focus: bool, cx: &mut App,
) -> gpui::Task<gpui::Result<gpui::WindowHandle<Workspace>>> {
    let (window_bounds, display_id) = placement.map_or_else(
        || (WindowBounds::Windowed(Bounds::centered(None, size(px(1280.0), px(820.0)), cx)), None),
        |(bounds, display)| (bounds, Some(display)),
    );
    // Windows 先创建隐藏窗口，让 GPUI 记录最大化状态，再直接按该状态显示。
    let show = !cfg!(windows) || !matches!(window_bounds, WindowBounds::Maximized(_));
    let options = WindowOptions {
        focus,
        show,
        app_id: Some("com.nomo.desktop".into()),
        window_bounds: Some(window_bounds),
        display_id,
        #[cfg(target_os = "linux")]
        window_decorations: Some(gpui::WindowDecorations::Client),
        titlebar: Some(TitlebarOptions { title: Some("Nomo".into()), appears_transparent: true, traffic_light_position: Some(point(px(14.0), px(13.0))) }),
        window_min_size: Some(size(px(640.0), px(420.0))),
        ..Default::default()
    };
    cx.open_window(options, move |window, cx| {
        if !show { window.activate_window(); }
        theme::Theme::apply(window.appearance(), cx);
        // 跟随系统深浅色：外观变化时重新应用主题（手动指定模式时 apply 会忽略外观）。
        window.observe_window_appearance(|window, cx| theme::Theme::apply(window.appearance(), cx)).detach();
        #[cfg(windows)]
        window.observe_window_visibility(|_, _, cx| cx.defer(ui::tray::windows::refresh_icon)).detach();
        cx.new(|cx| Workspace::new(start, window_bounds.get_bounds(), window, cx))
    })
}

fn set_menus(cx: &mut App) {
    use workspace::*;
    let locale = ui::toolbar_i18n::ToolbarLocale::current(cx);
    let mut exports = vec![
        MenuItem::action(locale.app_text("menu.exportHtml"), ExportHtml),
        MenuItem::action(locale.app_text("menu.exportPdf"), ExportPdf),
        MenuItem::action(locale.app_text("menu.exportWord"), ExportWord),
        MenuItem::action(locale.app_text("menu.exportImage"), ExportImage),
    ];
    if cx.global::<settings::Settings>().reviews_enabled {
        exports.push(MenuItem::separator());
        exports.push(MenuItem::action(locale.app_text("review.cleanMarkdown"), ExportCleanMarkdown));
    }
    cx.set_menus(vec![
        Menu { disabled: false, name: "Nomo".into(), items: vec![MenuItem::action(locale.app_text("menu.openSettings"), OpenSettings), MenuItem::separator(), MenuItem::action(locale.app_text("menu.quit"), Quit)] },
        Menu { disabled: false,
            name: locale.app_text("menu.file").into(),
            items: vec![
                MenuItem::action(locale.app_text("menu.newFile"), NewFile),
                MenuItem::action(locale.app_text("menu.openFile"), OpenFile),
                MenuItem::action(locale.app_text("menu.openFolder"), OpenFolder),
                MenuItem::action(locale.app_text("menu.recoverDocuments"), RecoverDocuments),
                MenuItem::separator(),
                MenuItem::action(locale.app_text("menu.save"), Save),
                MenuItem::action(locale.app_text("menu.saveAs"), SaveAs),
                MenuItem::submenu(Menu::new(locale.app_text("chrome.export")).items(exports)),
                MenuItem::action(locale.app_text("menu.print"), PrintDocument),
                MenuItem::separator(),
                MenuItem::action(locale.app_text("menu.closeTab"), CloseTab),
            ],
        },
        Menu { disabled: false,
            name: locale.app_text("menu.edit").into(),
            items: vec![
                MenuItem::action(locale.app_text("menu.undo"), editor::Undo),
                MenuItem::action(locale.app_text("menu.redo"), editor::Redo),
                MenuItem::separator(),
                MenuItem::action(locale.app_text("menu.cut"), editor::Cut),
                MenuItem::action(locale.app_text("menu.copy"), editor::Copy),
                MenuItem::action(locale.app_text("menu.copyAsMarkdown"), editor::CopyMarkdown),
                MenuItem::action(locale.app_text("menu.paste"), editor::Paste),
                MenuItem::action(locale.app_text("shortcuts.pastePlain"), nomo_mark::view::PastePlain),
                MenuItem::action(locale.app_text("menu.selectAll"), editor::SelectAll),
                MenuItem::separator(),
                // 菜单保持显式打开语义，键盘仍可切换面板；提示读取同一命令表。
                MenuItem::action(format!("{}  {}", locale.app_text("menu.find"), ui::shortcuts::current("find", cx)).trim_end().to_owned(), Find),
                MenuItem::action(format!("{}  {}", locale.app_text("menu.findReplace"), ui::shortcuts::current("replace", cx)).trim_end().to_owned(), FindReplace),
                MenuItem::action(locale.app_text("menu.findNext"), FindNext),
                MenuItem::action(locale.app_text("menu.findPrev"), FindPrev),
                MenuItem::separator(),
                ui::chrome::native_edit_lock_item(cx),
            ],
        },
        Menu { disabled: false,
            name: locale.app_text("menu.format").into(),
            items: vec![
                MenuItem::action(locale.app_text("menu.bold"), Bold),
                MenuItem::action(locale.app_text("menu.italic"), Italic),
                MenuItem::action(locale.app_text("menu.strike"), Strike),
                MenuItem::action(locale.app_text("menu.inlineCode"), InlineCode),
                MenuItem::action(locale.app_text("menu.link"), Link),
                MenuItem::separator(),
                MenuItem::action(locale.app_text("menu.heading1"), Heading1),
                MenuItem::action(locale.app_text("menu.heading2"), Heading2),
                MenuItem::action(locale.app_text("menu.heading3"), Heading3),
                MenuItem::action(locale.app_text("menu.paragraph"), Paragraph),
                MenuItem::separator(),
                MenuItem::action(locale.app_text("menu.quote"), Quote),
                MenuItem::action(locale.app_text("menu.bulletList"), BulletList),
                MenuItem::action(locale.app_text("menu.orderedList"), OrderedList),
                MenuItem::action(locale.app_text("menu.taskList"), TaskList),
                MenuItem::separator(),
                MenuItem::action(locale.app_text("menu.codeBlock"), CodeBlock),
                MenuItem::action(locale.app_text("menu.table"), Table),
                MenuItem::action(locale.app_text("chrome.imageMenu"), InsertImage),
                MenuItem::action(locale.app_text("chrome.footnote"), InsertFootnote),
                MenuItem::action(locale.app_text("chrome.toc"), InsertToc),
                MenuItem::action(locale.app_text("menu.mathBlock"), MathBlock),
                MenuItem::action(locale.app_text("menu.blockComment"), BlockComment),
                MenuItem::action(locale.app_text("menu.editFrontMatter"), EditFrontMatter),
                MenuItem::action(locale.app_text("menu.rule"), Rule),
            ],
        },
        ui::chrome::native_view_menu(cx),
        Menu { disabled: false,
            name: locale.app_text("menu.help").into(),
            items: vec![
                MenuItem::action(locale.app_text("menu.community"), OpenCommunity),
                MenuItem::action(locale.app_text("settings.issue"), ReportIssue),
            ],
        },
    ]);
    #[cfg(target_os = "macos")]
    ui::chrome::ViewMenuState::native_menu_installed(cx);
}
