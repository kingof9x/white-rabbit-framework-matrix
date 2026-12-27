//! Everything that only exists on Windows.
//!
//! Always built (White Rabbit's tray app and window use these): the background thread that owns the
//! shortcut, the status the window reads, and the Windows settings changed while locked. Only with the
//! `lockscreen` feature (`WhiteRabbitLock.exe`): the lock screen and the walk-away camera watcher.

pub mod accessibility;
pub mod background;
pub mod ctrl_alt_del;
pub mod status;

#[cfg(feature = "lockscreen")]
pub mod away;
#[cfg(feature = "lockscreen")]
pub mod capture;
#[cfg(feature = "lockscreen")]
pub mod fingerprint;
#[cfg(feature = "lockscreen")]
pub mod guard;
#[cfg(feature = "lockscreen")]
pub mod hello;
#[cfg(feature = "lockscreen")]
pub mod live;
#[cfg(feature = "lockscreen")]
pub mod overlay;
#[cfg(feature = "lockscreen")]
pub mod wallpaper;

/// UTF-16, nul-terminated, for Win32 calls.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Work in real pixels on every monitor (needed for exact screen positions
/// and full-resolution captures). Must run before any window exists.
#[cfg(feature = "lockscreen")]
pub fn set_dpi_aware() {
    use windows_sys::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// The native window handle of an eframe window.
#[cfg(feature = "lockscreen")]
pub fn hwnd_of(cc: &eframe::CreationContext<'_>) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}
