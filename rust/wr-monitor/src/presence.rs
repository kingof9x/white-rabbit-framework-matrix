//! The two facts Battery saving needs from Windows on every pass of the main loop: is the laptop on
//! battery, and how long since the last keyboard, mouse or touchpad input. Both are cheap calls that
//! only read values the kernel keeps (no performance counters, no WMI), so asking ten times a second
//! costs nothing worth measuring. Whether Windows is locked comes from the tray window instead
//! (WM_WTSSESSION_CHANGE, see `ui.rs`), stored in `Shared::locked`.
//!
//! "Idle" here is the same clock Windows uses for its own screen and lock timeouts
//! (GetLastInputInfo), but White Rabbit's "When I'm away" has its own minutes, so it can be shorter
//! or longer than the time Windows waits before locking.

/// (on battery, seconds since the last input). Plugged in or "can't tell" counts as not on battery,
/// so nothing is ever dimmed by mistake.
#[cfg(windows)]
pub fn facts() -> (bool, u64) {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    // SAFETY: both calls only fill in the structs we pass; zeroed structs are valid start values.
    unsafe {
        let mut status: SYSTEM_POWER_STATUS = std::mem::zeroed();
        // ACLineStatus: 0 = on battery, 1 = plugged in, 255 = unknown.
        let on_battery = GetSystemPowerStatus(&mut status) != 0 && status.ACLineStatus == 0;
        let mut info = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        let idle_ms = if GetLastInputInfo(&mut info) != 0 {
            // Both are milliseconds since boot that wrap every 49.7 days; wrapping_sub handles the wrap.
            GetTickCount().wrapping_sub(info.dwTime) as u64
        } else {
            0
        };
        (on_battery, idle_ms / 1000)
    }
}

/// Away from Windows (the tests): plugged in and in use.
#[cfg(not(windows))]
pub fn facts() -> (bool, u64) {
    (false, 0)
}
