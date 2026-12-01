//! GPUI 的 Windows 保存框只提供“所有文件”。文档保存需要 Shell 在确认覆盖前确定实际扩展名。
use super::{dialog_error, ControlError, ToolbarLocale, Window, WindowRequest};
use crate::ui::file_manager::explorer_path;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    cell::RefCell, ffi::OsString, os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};
use tokio::sync::oneshot;
use windows::{
    core::{Error, HRESULT, HSTRING, PCWSTR, Result, w},
    Win32::{
        Foundation::{ERROR_CANCELLED, E_HANDLE, HWND},
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemFree, CoUninitialize,
        },
        UI::{
            Shell::{
                Common::COMDLG_FILTERSPEC, FileSaveDialog, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT,
                IFileSaveDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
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
    let handle = HasWindowHandle::window_handle(window).map_err(|error| dialog_error(error, locale))?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err(dialog_error(Error::from_hresult(E_HANDLE), locale));
    };
    let owner = handle.hwnd;
    let (sender, receiver) = oneshot::channel();
    // Shell 的模态循环独占一个 STA，GPUI 主线程继续响应窗口消息。
    std::thread::Builder::new().name("nomo-save-dialog".into()).spawn(move || {
        let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }.and_then(|()| {
            let result = choose_path(HWND(owner.get() as _), &directory, &filename, locale, request);
            unsafe { CoUninitialize() };
            result
        });
        let _ = sender.send(result);
    }).map_err(|error| dialog_error(error, locale))?;
    Ok(receiver)
}

fn choose_path(
    owner: HWND, directory: &Path, filename: &str, locale: ToolbarLocale, request: WindowRequest,
) -> Result<Option<PathBuf>> {
    let dialog: IFileSaveDialog = unsafe { CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)? };
    let markdown = HSTRING::from(locale.app_text("save.markdownFiles"));
    let all = HSTRING::from(locale.app_text("save.allFiles"));
    let filters = [
        COMDLG_FILTERSPEC { pszName: PCWSTR(markdown.as_ptr()), pszSpec: w!("*.md") },
        COMDLG_FILTERSPEC { pszName: PCWSTR(all.as_ptr()), pszSpec: w!("*.*") },
    ];
    let is_md = Path::new(filename).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
    unsafe {
        dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT)?;
        dialog.SetFileTypes(&filters)?;
        dialog.SetFileTypeIndex(if is_md { 1 } else { 2 })?;
        // 由当前筛选器提供扩展名；通配符筛选器没有后备扩展名。
        dialog.SetDefaultExtension(w!(""))?;
        dialog.SetFileName(&HSTRING::from(filename))?;
    }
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
