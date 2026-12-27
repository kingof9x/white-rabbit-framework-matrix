//! What White Rabbit's window and tray need to know about Show Lock while it runs: the walk-away
//! watcher's last status (shared memory the watcher writes), the messages the background thread
//! understands, and how to ask it to lock now. No window toolkit is needed for any of this.

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_APP};

use super::wide;
use crate::away::{Status, STATUS_BYTES};

/// The shared memory the walk-away watcher writes its status into.
pub(crate) const STATUS_NAME: &str = "Local\\WhiteRabbit.ShowLock.AwayStatus";
/// The background thread's hidden window class (one per signed-in user session).
pub const WINDOW_CLASS: &str = "WhiteRabbitShowLock";
/// Posted to the background window: "nobody's there, lock" (from the walk-away watcher).
pub const WM_AWAY_LOCK: u32 = WM_APP + 10;
/// Posted to the background window: the settings file changed (from White Rabbit's window).
pub const WM_CONFIG_CHANGED: u32 = WM_APP + 5;
/// Posted to the background window: lock now (White Rabbit's tray menu or window).
pub const WM_LOCK_NOW: u32 = WM_APP + 6;

/// Post `msg` to the background thread's window, if White Rabbit is running it. False if it isn't.
fn post(msg: u32) -> bool {
    let class = wide(WINDOW_CLASS);
    // SAFETY: plain Win32 calls with a nul-terminated class name.
    unsafe {
        let hwnd = FindWindowW(class.as_ptr(), std::ptr::null());
        !hwnd.is_null() && PostMessageW(hwnd, msg, 0, 0) != 0
    }
}

/// Lock now, as the shortcut does. False if Show Lock isn't running.
pub fn lock_now() -> bool {
    post(WM_LOCK_NOW)
}

/// Tell the running background thread that the settings were saved, so a new shortcut or walk-away
/// setting applies at once.
pub fn settings_saved() {
    post(WM_CONFIG_CHANGED);
}

/// What the watcher last said, if one is running.
pub fn read_status() -> Option<Status> {
    let name = wide(STATUS_NAME);
    unsafe {
        let h = OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr());
        if h.is_null() {
            return None;
        }
        let view = MapViewOfFile(h, FILE_MAP_READ, 0, 0, STATUS_BYTES);
        let mut out = None;
        if !view.Value.is_null() {
            let src = view.Value.cast::<u8>();
            // Read twice and keep it only if both agree (it may be mid-write).
            for _ in 0..3 {
                let mut a = [0u8; STATUS_BYTES];
                let mut b = [0u8; STATUS_BYTES];
                std::ptr::copy_nonoverlapping(src, a.as_mut_ptr(), STATUS_BYTES);
                std::ptr::copy_nonoverlapping(src, b.as_mut_ptr(), STATUS_BYTES);
                if a == b {
                    out = Status::decode(&a);
                    break;
                }
            }
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.Value });
        }
        CloseHandle(h);
        out
    }
}
