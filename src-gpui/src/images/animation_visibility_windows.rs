use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::{
        Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        Gdi::{GetWindowRgnBox, SIMPLEREGION},
    },
    UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowRect, IsWindowVisible, IsZoomed,
        GWL_EXSTYLE, GW_HWNDPREV, WS_EX_LAYERED, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TRANSPARENT,
    },
};

fn contains(outer: &RECT, inner: &RECT) -> bool {
    inner.left < inner.right && inner.top < inner.bottom && outer.left <= inner.left
        && outer.top <= inner.top && outer.right >= inner.right && outer.bottom >= inner.bottom
}

fn frame(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    let result = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS as u32,
        (&raw mut rect).cast(), size_of::<RECT>() as u32) };
    (result >= 0).then_some(rect)
}

/// 仅确认一个不透明的前台窗口完整盖住目标。无法证明遮挡时让并排窗口继续播放。
pub(super) fn fully_covered(window: &Window) -> bool {
    if window.is_window_active() { return false; }
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return false; };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return false; };
    let target = handle.hwnd.get() as HWND;
    unsafe {
        let front = GetForegroundWindow();
        if front.is_null() || front == target || IsWindowVisible(front) == 0 { return false; }
        if GetWindowLongW(front, GWL_EXSTYLE) as u32
            & (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP) != 0 { return false; }
        let (Some(target_frame), Some(mut cover)) = (frame(target), frame(front)) else { return false; };
        // DWM can round a normal window's corners outside its Win32 region. Require
        // an interior rectangle in that case; maximized windows have square corners.
        if IsZoomed(front) == 0 {
            let dpi = windows_sys::Win32::UI::HiDpi::GetDpiForWindow(front);
            let inset = (dpi.max(96) / 6) as i32;
            cover.left += inset;
            cover.top += inset;
            cover.right -= inset;
            cover.bottom -= inset;
        }
        if !contains(&cover, &target_frame) { return false; }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(front, DWMWA_CLOAKED as u32, (&raw mut cloaked).cast(),
            size_of::<u32>() as u32) < 0 || cloaked != 0 { return false; }
        let mut shape = RECT::default();
        match GetWindowRgnBox(front, &mut shape) {
            0 => {} // Standard rectangular window, no application-defined region.
            SIMPLEREGION => {
                let mut origin = RECT::default();
                if GetWindowRect(front, &mut origin) == 0 { return false; }
                shape.left += origin.left;
                shape.right += origin.left;
                shape.top += origin.top;
                shape.bottom += origin.top;
                if !contains(&shape, &target_frame) { return false; }
            }
            _ => return false,
        }
        // An always-on-top target can overlap the foreground window from above.
        // Bound the walk because top-level windows can disappear or reorder during it.
        let mut above = target;
        for _ in 0..128 {
            above = GetWindow(above, GW_HWNDPREV);
            if above == front { return true; }
            if above.is_null() { break; }
        }
    }
    false
}
