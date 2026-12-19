//! GPUI 的 Windows 保存框只提供“所有文件”。文档保存需要 Shell 在确认覆盖前确定实际扩展名。
use super::{dialog_error, ControlError, ExportOption, ToolbarLocale, Window, WindowRequest};
use crate::ui::file_manager::explorer_path;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    cell::RefCell, ffi::OsString, os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};
use tokio::sync::oneshot;
use windows::{
    core::{Error, HRESULT, HSTRING, Interface, PCWSTR, Result, w},
    Win32::{
        Foundation::{ERROR_CANCELLED, E_HANDLE, HWND},
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemFree, CoUninitialize,
        },
        UI::{
            Shell::{
                Common::COMDLG_FILTERSPEC, FileSaveDialog, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT,
                IFileDialogCustomize, IFileSaveDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
            },
            WindowsAndMessaging::{KillTimer, SetTimer},
        },
    },
};

pub(crate) fn prompt(
    window: &Window,
    directory: PathBuf,
    filename: String,
    locale: ToolbarLocale,
    request: WindowRequest,
) -> std::result::Result<oneshot::Receiver<Result<Option<PathBuf>>>, ControlError> {
    with_dialog(window, locale, move |owner, dialog| {
        let markdown = HSTRING::from(locale.app_text("save.markdownFiles"));
        let all = HSTRING::from(locale.app_text("save.allFiles"));
        let filters = [
            COMDLG_FILTERSPEC { pszName: PCWSTR(markdown.as_ptr()), pszSpec: w!("*.md") },
            COMDLG_FILTERSPEC { pszName: PCWSTR(all.as_ptr()), pszSpec: w!("*.*") },
        ];
        let is_md = Path::new(&filename).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
        unsafe {
            dialog.SetFileTypes(&filters)?;
            dialog.SetFileTypeIndex(if is_md { 1 } else { 2 })?;
            // 由当前筛选器提供扩展名；通配符筛选器没有后备扩展名。
            dialog.SetDefaultExtension(w!(""))?;
        }
        choose_path(owner, dialog, &directory, &filename, request)
    })
}

const INCLUDE_OPTION: u32 = 1001;

fn export_controls(dialog: &IFileSaveDialog, locale: ToolbarLocale, option: ExportOption) -> Result<IFileDialogCustomize> {
    let controls: IFileDialogCustomize = dialog.cast()?;
    let label = HSTRING::from(locale.app_text(option.label_key()));
    let (name, pattern, extension) = match option {
        ExportOption::PdfReviews => (w!("PDF"), w!("*.pdf"), w!("pdf")),
        ExportOption::HtmlOutline => (w!("HTML"), w!("*.html;*.htm"), w!("html")),
    };
    unsafe {
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: name, pszSpec: pattern }])?;
        dialog.SetDefaultExtension(extension)?;
        controls.AddCheckButton(INCLUDE_OPTION, &label, false)?;
    }
    Ok(controls)
}

pub(crate) fn prompt_export(
    window: &Window,
    option: ExportOption,
    directory: PathBuf,
    filename: String,
    locale: ToolbarLocale,
    request: WindowRequest,
) -> std::result::Result<oneshot::Receiver<Result<Option<(PathBuf, bool)>>>, ControlError> {
    with_dialog(window, locale, move |owner, dialog| {
        let controls = export_controls(dialog, locale, option)?;
        let Some(path) = choose_path(owner, dialog, &directory, &filename, request)? else { return Ok(None); };
        let include = unsafe { controls.GetCheckButtonState(INCLUDE_OPTION)? }.as_bool();
        Ok(Some((path, include)))
    })
}

fn with_dialog<T: Send + 'static>(
    window: &Window,
    locale: ToolbarLocale,
    show: impl FnOnce(HWND, &IFileSaveDialog) -> Result<Option<T>> + Send + 'static,
) -> std::result::Result<oneshot::Receiver<Result<Option<T>>>, ControlError> {
    let handle = HasWindowHandle::window_handle(window).map_err(|error| dialog_error(error, locale))?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err(dialog_error(Error::from_hresult(E_HANDLE), locale));
    };
    let owner = handle.hwnd;
    let (sender, receiver) = oneshot::channel();
    // Shell 的模态循环独占一个 STA，GPUI 主线程继续响应窗口消息。
    std::thread::Builder::new().name("nomo-save-dialog".into()).spawn(move || {
        let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }.and_then(|()| {
            let result = unsafe { CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER) }
                .and_then(|dialog: IFileSaveDialog| {
                    unsafe { dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT)?; }
                    show(HWND(owner.get() as _), &dialog)
                });
            unsafe { CoUninitialize() };
            result
        });
        let _ = sender.send(result);
    }).map_err(|error| dialog_error(error, locale))?;
    Ok(receiver)
}

fn choose_path(
    owner: HWND, dialog: &IFileSaveDialog, directory: &Path, filename: &str, request: WindowRequest,
) -> Result<Option<PathBuf>> {
    unsafe { dialog.SetFileName(&HSTRING::from(filename))?; }
    let folder = explorer_path(directory)?;
    let folder = unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(folder.as_ptr()), None) };
    if let Err(error) = folder.and_then(|folder| unsafe { dialog.SetFolder(&folder) }) {
        // 工作区目录可能已被移走，仍允许用户在系统保存框中选择其他位置。
        eprintln!("设置保存对话框的初始目录失败：{error}");
    }
    if request.is_cancelled() { return Ok(None); }
    let timer = unsafe { SetTimer(None, 0, 100, Some(close_if_cancelled)) };
    if timer == 0 { return Err(Error::from_thread()); }
    ACTIVE_DIALOG.with(|slot| slot.replace(Some((request, dialog.clone()))));
    let shown = unsafe { dialog.Show(Some(owner)) };
    ACTIVE_DIALOG.with(|slot| slot.take());
    unsafe { KillTimer(None, timer)? };
    match shown {
        Err(error) if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => Ok(None),
        Err(error) => Err(error),
        Ok(()) => unsafe {
            let raw = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = OsString::from_wide(raw.as_wide());
            CoTaskMemFree(Some(raw.0.cast()));
            Ok(Some(PathBuf::from(path)))
        },
    }
}

// 文档隐藏或关闭时，让正在运行原生消息循环的 STA 自行关闭并释放对话框。
thread_local! {
    static ACTIVE_DIALOG: RefCell<Option<(WindowRequest, IFileSaveDialog)>> = const { RefCell::new(None) };
}

unsafe extern "system" fn close_if_cancelled(_: HWND, _: u32, _: usize, _: u32) {
    let dialog = ACTIVE_DIALOG.with(|slot| slot.borrow().as_ref()
        .filter(|(request, _)| request.is_cancelled()).map(|(_, dialog)| dialog.clone()));
    if let Some(dialog) = dialog {
        let _ = unsafe { dialog.Close(HRESULT::from_win32(ERROR_CANCELLED.0)) };
    }
}

#[test]
fn export_native_checkbox_starts_clear_for_each_dialog() -> Result<()> {
    // 仅创建控件并读取状态，不调用 Show 或写入文件。
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?; }
    struct Apartment;
    impl Drop for Apartment { fn drop(&mut self) { unsafe { CoUninitialize(); } } }
    let _apartment = Apartment;
    for option in [ExportOption::PdfReviews, ExportOption::HtmlOutline].repeat(2) {
        let dialog: IFileSaveDialog = unsafe { CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)? };
        let controls = export_controls(&dialog, ToolbarLocale::fallback(), option)?;
        unsafe {
            assert!(!controls.GetCheckButtonState(INCLUDE_OPTION)?.as_bool());
            controls.SetCheckButtonState(INCLUDE_OPTION, true)?;
            assert!(controls.GetCheckButtonState(INCLUDE_OPTION)?.as_bool());
        }
    }
    Ok(())
}
