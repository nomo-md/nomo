#![cfg(target_os = "windows")]

mod clipboard;
mod destination_list;
mod dialog;
mod direct_manipulation;
mod direct_write;
mod dispatcher;
mod display;
mod events;
mod graphics;
mod keyboard;
mod platform;
mod selection_cursor;
mod system_notifications;
mod system_settings;
mod util;
mod vsync;
mod window;
mod wrapper;

pub(crate) use clipboard::*;
pub(crate) use destination_list::*;
pub(crate) use direct_write::*;
pub(crate) use dispatcher::*;
pub(crate) use display::*;
pub(crate) use events::*;
pub(crate) use keyboard::*;
pub(crate) use platform::*;
pub(crate) use system_notifications::*;
pub(crate) use system_settings::*;
pub(crate) use util::*;
pub(crate) use vsync::*;
pub(crate) use window::*;
pub(crate) use wrapper::*;

// GPUI 0.3.0 has no custom cursor slot. Nomo reserves the otherwise unused
// ContextualMenu style on this backend for its text selection margin.
pub const LINE_SELECTION_CURSOR: gpui::CursorStyle = gpui::CursorStyle::ContextualMenu;
#[cfg(feature = "d3d11")]
pub use gpui_renderer_d3d11::paint_animation_frame;
pub use platform::WindowsPlatform;

/// Use the native text backend in tests without creating a Windows platform or window.
#[cfg(feature = "test-support")]
pub fn test_text_system() -> anyhow::Result<gpui::TextSystem> {
    Ok(gpui::TextSystem::new(std::sync::Arc::new(DirectWriteTextSystem::new()?)))
}

pub(crate) use windows::Win32::Foundation::HWND;
