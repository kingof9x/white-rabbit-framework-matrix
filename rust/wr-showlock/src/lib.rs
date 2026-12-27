//! Show Lock inside White Rabbit (the bloated download): a lock screen for Windows that doesn't blank
//! your other screens. Based on kingof9x/show-lock (MIT).
//!
//! - White Rabbit's tray app (WhiteRabbit.exe) runs [`win::background`] on a thread: the shortcut,
//!   starting the lock screen and watching it.
//! - White Rabbit's window (WhiteRabbitWindow.exe) edits [`config::Config`] on its Show Lock page.
//! - `WhiteRabbitLock.exe` (the wr-lockscreen crate, with this crate's `lockscreen` feature) is the lock screen itself
//!   (`--overlay`), the walk-away camera watcher (`--away`) and a preview (`--preview`).

pub mod away;
pub mod config;
pub mod keys;
pub mod throttle;

#[cfg(feature = "lockscreen")]
pub mod blur;
#[cfg(feature = "lockscreen")]
pub mod lockscreen;
#[cfg(feature = "lockscreen")]
pub mod preview;
#[cfg(feature = "lockscreen")]
pub mod style;

#[cfg(windows)]
pub mod win;

/// The lock screen's exit code after a real unlock.
pub const EXIT_UNLOCKED: i32 = 0;
/// The lock screen's exit code when no password is set (White Rabbit opens the Show Lock page).
pub const EXIT_NO_PASSWORD: i32 = 2;
