use gpui::{Div, InteractiveElement, Stateful, Styled, Window, WindowControlArea, div, px};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            GWL_STYLE, GetWindowLongPtrW, HTCAPTION, SC_MAXIMIZE, SWP_FRAMECHANGED,
            SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW,
            SetWindowPos, WM_NCDESTROY, WM_NCLBUTTONDBLCLK, WM_SYSCOMMAND, WS_MAXIMIZEBOX,
        },
    },
};

const NO_MAXIMIZE_SUBCLASS: usize = 0x4e4f4d58;

/// Windows 在标题栏拖动区和按钮之间切换时也会发出离开事件。
/// 仅在 GPUI 报告移出时复核指针下的窗口，避免把顶栏内的移动误判为离开。
pub(crate) fn cursor_over_window(window: &Window) -> bool {
    use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging::{GetCursorPos, WindowFromPoint}};

    let Ok(handle) = HasWindowHandle::window_handle(window) else { return false };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return false };
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: 使用栈上可写的坐标，仅比较窗口句柄，不保存或解引用系统返回的句柄。
    unsafe { GetCursorPos(&mut point) != 0 && WindowFromPoint(point) == handle.hwnd.get() as HWND }
}

pub(crate) fn disable_maximize(window: &Window) -> Result<(), String> {
    let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window)
        .map_err(|error| error.to_string())?.as_raw()
    else {
        return Err("不是 Windows 窗口".into());
    };
    let hwnd = handle.hwnd.get() as HWND;
    // GPUI 将缩放边框与最大化一起开启。只移除最大化样式，并拦截系统命令和标题栏双击。
    // SAFETY: 只在创建窗口的 UI 线程调用，回调不引用 Rust 状态。
    unsafe {
        if SetWindowSubclass(hwnd, Some(block_maximize), NO_MAXIMIZE_SUBCLASS, 0) == 0 {
            return Err("注册窗口回调失败".into());
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        // 创建时的样式包含 WS_MAXIMIZEBOX，写入成功时返回非零的旧样式。
        if SetWindowLongPtrW(hwnd, GWL_STYLE, style & !(WS_MAXIMIZEBOX as isize)) == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        if SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0,
            SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER) == 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
    }
    Ok(())
}

unsafe extern "system" fn block_maximize(
    hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, id: usize, _: usize,
) -> LRESULT {
    if (message == WM_SYSCOMMAND && (wparam & 0xfff0) == SC_MAXIMIZE as usize)
        || (message == WM_NCLBUTTONDBLCLK && wparam == HTCAPTION as usize)
    {
        return 0;
    }
    // SAFETY: 使用系统传入的窗口句柄和消息，销毁时移除这个窗口的回调。
    unsafe {
        if message == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(block_maximize), id);
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}

/// 将空白标题栏交给 Windows；遮挡父视图避免焦点处理阻止系统拖动。
pub(crate) fn drag_surface(id: &'static str) -> Stateful<Div> {
    div().id(id).absolute().top_0().right_0().bottom_0().left_0()
        .occlude().window_control_area(WindowControlArea::Drag)
}

/// GPUI 的 Windows 命中测试把客户区顶部作为缩放边缘；不能让标题栏焦点吞掉该事件。
pub(crate) fn top_resize_guard(window: &Window) -> Stateful<Div> {
    use windows_sys::Win32::UI::{HiDpi::GetSystemMetricsForDpi, WindowsAndMessaging::SM_CYFRAME};

    let scale = window.scale_factor().max(0.1);
    let dpi = (96.0 * scale).round() as u32;
    // SAFETY: 查询当前 DPI 的系统指标不持有窗口或其他资源。
    let frame = unsafe { GetSystemMetricsForDpi(SM_CYFRAME, dpi) };
    let height = if frame > 0 { (frame as f32 + 1.0) / scale } else { 9.0 };
    div().id("window-top-resize-guard").absolute().top_0().right_0().left_0()
        .h(px(height)).occlude()
}
