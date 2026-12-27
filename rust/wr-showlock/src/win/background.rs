//! Show Lock's always-on part, running on its own thread inside White Rabbit (WhiteRabbit.exe). It was
//! Show Lock's tray app; White Rabbit's tray icon, settings window and updates now do those jobs, so
//! this keeps only the locking: the shortcut, starting the lock screen and watching it.
//!
//! The lock screen (`WhiteRabbitLock.exe --overlay`) and the walk-away camera watcher
//! (`WhiteRabbitLock.exe --away`) are separate processes, so a crash in either can't take White Rabbit
//! down. While locked this keeps the PC and displays awake and turns off the accessibility shortcuts.
//! If the lock screen dies without being unlocked, it locks Windows for real; the lock screen does
//! the same if White Rabbit dies (neither can be ended alone to get in). If Windows itself gets locked
//! and then unlocked with the Windows password, that counts as unlocking.

use std::cell::RefCell;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};
use windows_sys::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use windows_sys::Win32::System::Shutdown::LockWorkStation;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::status::{WINDOW_CLASS, WM_AWAY_LOCK, WM_CONFIG_CHANGED, WM_LOCK_NOW};
use super::{accessibility, ctrl_alt_del, wide};
use crate::config::Config;
use crate::{EXIT_NO_PASSWORD, EXIT_UNLOCKED};

/// The helper exe holding the lock screen and the camera watcher, next to WhiteRabbit.exe.
pub const HELPER_EXE: &str = "WhiteRabbitLock.exe";

const WM_OVERLAY_EXIT: u32 = WM_APP + 2;
const WM_AWAY_EXIT: u32 = WM_APP + 4;
const WTS_SESSION_LOCK: usize = 0x7;
const WTS_SESSION_UNLOCK: usize = 0x8;
/// Reads the walk-away watcher's status, to tell White Rabbit when it can't work.
const TIMER_AWAY_STATUS: usize = 1;
/// Restarts the walk-away watcher after it stopped unexpectedly.
const TIMER_AWAY_RESTART: usize = 2;
const HOTKEY_ID: i32 = 1;

/// What White Rabbit gives Show Lock: a way to tell the user something (a tray notification) and a
/// way to open the Show Lock page of its window.
#[derive(Clone, Copy)]
pub struct Host {
    pub notify: fn(&str, &str),
    pub open_settings: fn(),
    /// White Rabbit's log
    pub log: fn(&str),
}

static HOST: OnceLock<Host> = OnceLock::new();

fn host() -> Host {
    *HOST.get().expect("Show Lock's background thread started without a host")
}

struct State {
    hwnd: HWND,
    config: Config,
    overlay: Option<Child>,
    /// Set when we end the lock screen ourselves (Windows was unlocked).
    disarming: bool,
    saved_accessibility: Option<accessibility::Saved>,
    /// The walk-away lock's camera watcher, while it runs.
    away: Option<Child>,
    /// Windows' own lock screen is up.
    windows_locked: bool,
    /// Why the walk-away lock isn't working, already told.
    away_told: Option<String>,
    /// How many times in a row the watcher stopped by itself.
    away_crashes: u32,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.borrow_mut().as_mut().map(f))
}

/// The helper exe's path (next to the running exe).
fn helper() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.with_file_name(HELPER_EXE))
}

/// Starts Show Lock's thread. Call once, from WhiteRabbit.exe.
pub fn spawn(host: Host) {
    if HOST.set(host).is_err() {
        return;
    }
    let _ = std::thread::Builder::new().name("show-lock".into()).spawn(run);
}

fn run() {
    let hwnd = unsafe { create_window() };
    if hwnd.is_null() {
        (host().log)("Show Lock: couldn't make its hidden window, so it is off");
        return;
    }
    let config = Config::load();
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            hwnd,
            config,
            overlay: None,
            disarming: false,
            saved_accessibility: None,
            away: None,
            windows_locked: false,
            away_told: None,
            away_crashes: 0,
        })
    });
    unsafe {
        WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
        // Stopped while locked last time (a power cut, say): put the Ctrl+Alt+Del options back.
        ctrl_alt_del::restore();
    }
    register_hotkey();
    sync_away();
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe fn create_window() -> HWND {
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        let class = wide(WINDOW_CLASS);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: module,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
        // A hidden top-level window (not message-only) so FindWindow finds it and it gets session
        // change notifications.
        CreateWindowExW(
            0,
            class.as_ptr(),
            wide("Show Lock").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            module,
            std::ptr::null(),
        )
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY if wparam as i32 == HOTKEY_ID => lock(),
        WM_LOCK_NOW => lock(),
        WM_OVERLAY_EXIT => overlay_exited(wparam as u32),
        WM_AWAY_EXIT => away_exited(lparam as u32),
        WM_AWAY_LOCK => away_lock(),
        WM_CONFIG_CHANGED => config_changed(),
        WM_TIMER if wparam == TIMER_AWAY_STATUS => away_status_tick(),
        WM_TIMER if wparam == TIMER_AWAY_RESTART => {
            unsafe { KillTimer(hwnd, TIMER_AWAY_RESTART) };
            sync_away();
        }
        WM_WTSSESSION_CHANGE if wparam == WTS_SESSION_LOCK => {
            with_state(|s| s.windows_locked = true);
            sync_away();
        }
        WM_WTSSESSION_CHANGE if wparam == WTS_SESSION_UNLOCK => {
            with_state(|s| s.windows_locked = false);
            disarm();
            sync_away();
        }
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    0
}

fn lock() {
    let ready = with_state(|s| {
        if s.overlay.is_some() {
            return None;
        }
        s.config = Config::load();
        Some((s.config.enabled, s.config.has_password()))
    })
    .flatten();
    match ready {
        None | Some((false, _)) => {}
        Some((true, false)) => {
            (host().notify)("Set a Show Lock password first", "Choose the password that unlocks the lock screen.");
            (host().open_settings)();
        }
        Some((true, true)) => start_overlay(),
    }
}

fn start_overlay() {
    let Some(exe) = helper() else {
        return;
    };
    // The camera is off while locked: it can only ever cause a lock.
    stop_away();
    let saved = accessibility::disable_shortcuts();
    ctrl_alt_del::hide();
    unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED) };
    match Command::new(&exe).arg("--overlay").arg(std::process::id().to_string()).spawn() {
        Ok(child) => {
            let hwnd = with_state(|s| s.hwnd as isize).unwrap_or(0);
            watch_process(&child, hwnd, WM_OVERLAY_EXIT);
            with_state(|s| {
                s.overlay = Some(child);
                s.disarming = false;
                s.saved_accessibility = Some(saved);
            });
            (host().log)("Show Lock: locked");
        }
        Err(e) => {
            accessibility::restore(&saved);
            ctrl_alt_del::restore();
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
            sync_away();
            (host().log)(&format!("Show Lock: couldn't start {} ({e}), so Windows was locked instead", exe.display()));
            // Couldn't show our lock screen: fall back to the Windows one.
            unsafe { LockWorkStation() };
        }
    }
}

/// Post `msg` (with the exit code and the process id) to our window when `child` exits.
fn watch_process(child: &Child, hwnd: isize, msg: u32) {
    let mut dup: HANDLE = std::ptr::null_mut();
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            child.as_raw_handle() as HANDLE,
            GetCurrentProcess(),
            &mut dup,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    } != 0;
    if !ok {
        return;
    }
    let dup = dup as isize;
    let pid = child.id() as LPARAM;
    std::thread::spawn(move || unsafe {
        let h = dup as HANDLE;
        WaitForSingleObject(h, INFINITE);
        let mut code = 1u32;
        GetExitCodeProcess(h, &mut code);
        CloseHandle(h);
        PostMessageW(hwnd as HWND, msg, code as WPARAM, pid);
    });
}

fn overlay_exited(code: u32) {
    let Some((disarming, saved)) = with_state(|s| {
        if let Some(mut child) = s.overlay.take() {
            let _ = child.wait();
        }
        (std::mem::take(&mut s.disarming), s.saved_accessibility.take())
    }) else {
        return;
    };
    if let Some(saved) = saved {
        accessibility::restore(&saved);
    }
    ctrl_alt_del::restore();
    unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    sync_away();
    if disarming || code == EXIT_UNLOCKED as u32 {
        (host().log)("Show Lock: unlocked");
        return;
    }
    if code == EXIT_NO_PASSWORD as u32 {
        (host().open_settings)();
        return;
    }
    // The lock screen died without an unlock (crashed or was killed): never leave the PC open.
    (host().log)(&format!("Show Lock: the lock screen ended without an unlock (code {code}), so Windows was locked"));
    unsafe { LockWorkStation() };
}

/// Windows was unlocked with the Windows password: end our lock screen too.
fn disarm() {
    with_state(|s| {
        if let Some(child) = s.overlay.as_mut() {
            s.disarming = true;
            let _ = child.kill();
        }
    });
}

/// The settings were saved: pick up the new shortcut and walk-away lock.
fn config_changed() {
    let restart = with_state(|s| {
        let old = (s.config.away_lock, s.config.away_lock_secs, s.config.away_model.clone());
        s.config = Config::load();
        s.away_crashes = 0;
        s.away_told = None;
        old != (s.config.away_lock, s.config.away_lock_secs, s.config.away_model.clone())
    })
    .unwrap_or(false);
    register_hotkey();
    if restart {
        // Start afresh with the new time or model.
        stop_away();
    }
    sync_away();
}

// ---- walk-away lock ------------------------------------------------------------
//
// The camera watcher runs only while the feature is on and the screen is unlocked, and it can only
// ask for a lock (`WM_AWAY_LOCK`), never unlock.

/// Start or stop the watcher to match the settings and the lock state.
fn sync_away() {
    let Some((wanted, running, hwnd)) = with_state(|s| {
        (
            s.config.enabled
                && s.config.away_lock
                && s.config.has_password()
                && s.overlay.is_none()
                && !s.windows_locked,
            s.away.is_some(),
            s.hwnd,
        )
    }) else {
        return;
    };
    if !wanted {
        stop_away();
        return;
    }
    if running {
        return;
    }
    let Some(exe) = helper() else {
        return;
    };
    if let Ok(child) =
        Command::new(exe).arg("--away").arg(std::process::id().to_string()).arg((hwnd as isize).to_string()).spawn()
    {
        watch_process(&child, hwnd as isize, WM_AWAY_EXIT);
        with_state(|s| s.away = Some(child));
        unsafe { SetTimer(hwnd, TIMER_AWAY_STATUS, 2000, None) };
    }
}

fn stop_away() {
    with_state(|s| {
        if let Some(mut child) = s.away.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        unsafe { KillTimer(s.hwnd, TIMER_AWAY_STATUS) };
    });
}

/// The watcher asks for a lock. Only acted on if the feature is still on and nothing is locked; it
/// never unlocks anything.
fn away_lock() {
    let ok = with_state(|s| s.config.enabled && s.config.away_lock && s.overlay.is_none() && s.away.is_some())
        .unwrap_or(false);
    if ok {
        lock();
    }
}

/// A watcher process ended. If it was ours and we didn't end it, restart it a little later (and less
/// often each time).
fn away_exited(pid: u32) {
    let Some(crashes) = with_state(|s| {
        if s.away.as_ref().map(Child::id) != Some(pid) {
            return None;
        }
        if let Some(mut child) = s.away.take() {
            let _ = child.wait();
        }
        s.away_crashes += 1;
        Some(s.away_crashes)
    })
    .flatten() else {
        return;
    };
    (host().log)("Show Lock: the walk-away camera watcher stopped unexpectedly; restarting it");
    let hwnd = with_state(|s| s.hwnd).unwrap_or(std::ptr::null_mut());
    if crashes == 3 {
        (host().notify)(
            "Walk-away lock isn't working",
            "Its camera watcher keeps stopping. Show Lock still locks with the shortcut.",
        );
    }
    let delay = (10_000u32 << crashes.min(5)).min(600_000);
    unsafe { SetTimer(hwnd, TIMER_AWAY_RESTART, delay, None) };
}

fn away_status_tick() {
    let status = super::status::read_status();
    let tell = with_state(|s| {
        s.away.as_ref()?;
        if matches!(status, Some(crate::away::Status::SeeYou | crate::away::Status::CantSeeYou(_))) {
            s.away_crashes = 0;
        }
        match &status {
            Some(crate::away::Status::Broken(why)) if s.away_told.as_deref() != Some(why) => {
                s.away_told = Some(why.clone());
                Some(why.clone())
            }
            _ => None,
        }
    })
    .flatten();
    if let Some(why) = tell {
        (host().log)(&format!("Show Lock: walk-away lock can't work: {why}"));
        (host().notify)("Walk-away lock can't work", &why);
    }
}

fn register_hotkey() {
    let taken = with_state(|s| unsafe {
        UnregisterHotKey(s.hwnd, HOTKEY_ID);
        if !s.config.enabled {
            return None;
        }
        let hk = s.config.hotkey;
        let mut mods = MOD_NOREPEAT;
        if hk.ctrl {
            mods |= MOD_CONTROL;
        }
        if hk.alt {
            mods |= MOD_ALT;
        }
        if hk.shift {
            mods |= MOD_SHIFT;
        }
        if hk.win {
            mods |= MOD_WIN;
        }
        // Letters and digits have the same virtual-key codes as their ASCII.
        let ok = hk.validate().is_ok() && RegisterHotKey(s.hwnd, HOTKEY_ID, mods, hk.key as u32) != 0;
        (!ok).then(|| hk.label())
    })
    .flatten();
    // The window shows this file's text under the shortcut
    let file = Config::folder().join(crate::config::HOTKEY_TAKEN_FILE);
    match taken {
        Some(label) => {
            (host().log)(&format!("Show Lock: the shortcut {label} is used by another app"));
            let _ = std::fs::create_dir_all(Config::folder());
            let _ = std::fs::write(&file, &label);
        }
        None => {
            let _ = std::fs::remove_file(&file);
        }
    }
}
