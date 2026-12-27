//! The bloated download's extras, running inside WhiteRabbit.exe:
//!
//! - **Show Lock** (`wr-showlock`): its thread owns the lock shortcut and starts the lock screen
//!   (WhiteRabbitLock.exe). White Rabbit gives it the tray notifications, the log and the window's
//!   Show Lock page.
//! - **TouchFreeze**: ignores touchpad taps and clicks for a moment after each key press. A thread with
//!   a low-level keyboard hook (to see when you type) and a low-level mouse hook (to drop the clicks);
//!   the decisions are `wr_core::touchfreeze::Gate`. The hooks are only there while it is on.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

use windows_sys::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use wr_core::settings::Settings;
use wr_core::touchfreeze::{Button, Gate};
use wr_core::{info, warn};

use crate::{launch, paths, ui};

/// Starts both extras. Called once, early in `app::run`.
pub fn start() {
    wr_showlock::win::background::spawn(wr_showlock::win::background::Host {
        notify: ui::notify,
        open_settings: || {
            launch::open_window(&["--window", "--tab", "showlock"]);
        },
        log: |line| info!("{line}"),
    });
    let _ = std::thread::Builder::new().name("touchfreeze".into()).spawn(touchfreeze);
}

/// The tray menu's Show Lock item, with the shortcut.
pub fn lock_menu_text() -> String {
    let config = wr_showlock::config::Config::load();
    if config.enabled {
        format!("Lock screen (Show Lock)\t{}", config.hotkey.label())
    } else {
        "Lock screen (Show Lock)".into()
    }
}

/// Tray menu > Lock screen: lock now, or open the Show Lock page if it is off.
pub fn lock_now() {
    if wr_showlock::config::Config::load().enabled {
        wr_showlock::win::status::lock_now();
    } else {
        launch::open_window(&["--window", "--tab", "showlock"]);
    }
}

// ---- TouchFreeze ---------------------------------------------------------------

/// How long after a key press clicks are ignored, in ms (the hooks read it).
static DELAY_MS: AtomicU32 = AtomicU32::new(700);
/// How many presses were ignored, for the log.
static IGNORED: AtomicU32 = AtomicU32::new(0);
/// The keyboard hook's flag for a key Windows says was sent by a program, not typed.
const LLKHF_INJECTED: u32 = 0x10;
/// The same for the mouse hook.
const LLMHF_INJECTED: u32 = 0x01;
/// Settings are checked this often (only read again when the file changed).
const CHECK_MS: u32 = 1000;

thread_local! {
    /// The hooks run on the thread that set them (this one), one event at a time.
    static GATE: RefCell<Gate> = RefCell::new(Gate::default());
}

/// The TouchFreeze thread: puts the hooks in while it is on, takes them out while it is off, and
/// keeps a message loop running (Windows calls low-level hooks through it).
fn touchfreeze() {
    let file = paths::settings_file();
    let mut seen: Option<SystemTime> = None;
    let mut hooks: Option<(HHOOK, HHOOK)> = None;
    let mut last_logged = 0;
    // SAFETY: a timer for this thread (no window); the message loop below receives its WM_TIMER.
    unsafe { SetTimer(std::ptr::null_mut(), 0, CHECK_MS, None) };
    // Check the settings straight away, then on every timer tick
    let mut check = |hooks: &mut Option<(HHOOK, HHOOK)>| {
        let modified = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
        if seen.is_some() && modified == seen {
            return;
        }
        seen = modified;
        let s = Settings::load(&file).touchfreeze;
        DELAY_MS.store(s.delay_ms, Ordering::SeqCst);
        match (s.enabled, hooks.is_some()) {
            (true, false) => {
                *hooks = install();
                if hooks.is_some() {
                    info!("TouchFreeze on: clicks ignored for {} ms after a key press", s.delay_ms);
                }
            }
            (false, true) => {
                if let Some((k, m)) = hooks.take() {
                    // SAFETY: the hooks were set by this thread and are removed once.
                    unsafe {
                        UnhookWindowsHookEx(k);
                        UnhookWindowsHookEx(m);
                    }
                }
                info!("TouchFreeze off");
            }
            _ => {}
        }
    };
    check(&mut hooks);
    // SAFETY: a standard message loop for this thread.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if msg.message == WM_TIMER {
                check(&mut hooks);
                let n = IGNORED.load(Ordering::Relaxed);
                // A line now and then, so the log shows it working without a line per tap
                if n >= last_logged + 50 {
                    last_logged = n;
                    info!("TouchFreeze has ignored {n} clicks and taps so far");
                }
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Sets both hooks, or neither.
fn install() -> Option<(HHOOK, HHOOK)> {
    // SAFETY: low-level hooks need this module's handle and a message loop on this thread (above).
    unsafe {
        let module: HINSTANCE = GetModuleHandleW(std::ptr::null());
        let k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), module, 0);
        let m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), module, 0);
        if k.is_null() || m.is_null() {
            warn!("TouchFreeze couldn't watch the keyboard and touchpad, so it is off");
            if !k.is_null() {
                UnhookWindowsHookEx(k);
            }
            if !m.is_null() {
                UnhookWindowsHookEx(m);
            }
            // Tried again when the settings change (turning it off and on)
            return None;
        }
        Some((k, m))
    }
}

/// Ctrl, Alt, Shift and the Windows keys don't count as typing (so Ctrl+click works).
fn modifier(vk: u32) -> bool {
    [
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
        VK_SHIFT,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LWIN,
        VK_RWIN,
    ]
    .iter()
    .any(|&k| k as u32 == vk)
}

/// Notes the time of each typed key press. Never blocks a key.
unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && (wparam as u32 == WM_KEYDOWN || wparam as u32 == WM_SYSKEYDOWN) {
        // SAFETY: for HC_ACTION, lparam points to a KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        if k.flags & LLKHF_INJECTED == 0 && !modifier(k.vkCode) {
            GATE.with(|g| g.borrow_mut().key(k.time));
        }
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// Drops a button press (and its release) that comes too soon after a key press. Pointer movement and
/// scrolling always go through.
unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let event = match wparam as u32 {
            WM_LBUTTONDOWN => Some((Button::Left, true)),
            WM_LBUTTONUP => Some((Button::Left, false)),
            WM_RBUTTONDOWN => Some((Button::Right, true)),
            WM_RBUTTONUP => Some((Button::Right, false)),
            WM_MBUTTONDOWN => Some((Button::Middle, true)),
            WM_MBUTTONUP => Some((Button::Middle, false)),
            _ => None,
        };
        if let Some((button, down)) = event {
            // SAFETY: for HC_ACTION, lparam points to a MSLLHOOKSTRUCT.
            let m = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
            if m.flags & LLMHF_INJECTED == 0 {
                let delay = DELAY_MS.load(Ordering::Relaxed);
                if GATE.with(|g| g.borrow_mut().button(button, down, m.time, delay)) {
                    if down {
                        IGNORED.fetch_add(1, Ordering::Relaxed);
                    }
                    // Non-zero: Windows drops the event
                    return 1;
                }
            }
        }
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}
