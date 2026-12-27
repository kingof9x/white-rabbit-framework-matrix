//! The bloated download's pages: Show Lock and TouchFreeze (below Settings in the menu).
//!
//! - Show Lock's settings are its own file (`wr_showlock::config::Config`, %APPDATA%\WhiteRabbit\ShowLock\
//!   config.toml), which the lock screen (WhiteRabbitLock.exe) reads too. Each change is saved at once
//!   and Show Lock's thread in WhiteRabbit.exe is told to read it again.
//! - TouchFreeze's are `"touchfreeze"` in settings.json; WhiteRabbit.exe notices the change by itself.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, SharedString};
use wr_core::touchfreeze::{self, DELAYS_MS};
use wr_showlock::config::{Background, Config, Hotkey, HOTKEY_TAKEN_FILE};

use crate::app::Ctx;
use crate::{settings, AppWindow, ShowLockPage, TouchFreezePage};

/// "Hide the password box" choices, in seconds (the page's list in the same order).
const PROMPT_SECS: [u32; 5] = [10, 30, 60, 120, 300];
/// "Lock when nobody is seen" choices, in seconds.
const AWAY_SECS: [u32; 5] = [15, 30, 60, 120, 300];
/// "The laptop screen shows" choices.
const BACKGROUNDS: [Background; 4] = [Background::Blur, Background::Still, Background::Wallpaper, Background::Live];

/// The position of `value` in `list`, or of the nearest entry, so a hand-edited value still shows.
fn position(list: &[u32], value: u32) -> i32 {
    (0..list.len()).min_by_key(|&i| list[i].abs_diff(value)).unwrap_or(0) as i32
}

/// The entry at `index` in `list` (the first one for a bad index).
fn entry(list: &[u32], index: i32) -> u32 {
    list.get(index.max(0) as usize).copied().unwrap_or(list[0])
}

thread_local! {
    /// Refreshes the walk-away status line while the Show Lock page is open.
    static AWAY_TIMER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

/// Saves Show Lock's settings and tells White Rabbit's Show Lock thread.
fn save(config: &Config) -> Result<(), String> {
    config.save()?;
    #[cfg(windows)]
    wr_showlock::win::status::settings_saved();
    Ok(())
}

/// What's under the shortcut: a problem with it, or "".
fn shortcut_problem(hk: &Hotkey) -> String {
    if let Err(e) = hk.validate() {
        return e.to_string();
    }
    match std::fs::read_to_string(Config::folder().join(HOTKEY_TAKEN_FILE)) {
        Ok(label) if label.trim() == hk.label() => {
            format!("{} is used by another app, so it doesn't lock. Pick another shortcut.", hk.label())
        }
        _ => String::new(),
    }
}

/// The walk-away watcher's latest status line.
fn away_status() -> String {
    #[cfg(windows)]
    {
        match wr_showlock::win::status::read_status() {
            Some(s) => s.text(),
            None => "Not watching right now (White Rabbit isn't running, the screen is locked, or no password is set)."
                .into(),
        }
    }
    #[cfg(not(windows))]
    {
        "Only works on Windows.".into()
    }
}

/// Copies Show Lock's saved settings into its page.
fn show_lock(app: &AppWindow) {
    let c = Config::load();
    let page = app.global::<ShowLockPage>();
    page.set_enabled(c.enabled);
    page.set_has_password(c.has_password());
    page.set_hello(c.windows_hello);
    page.set_background_index(BACKGROUNDS.iter().position(|b| *b == c.background).unwrap_or(0) as i32);
    page.set_prompt_index(position(&PROMPT_SECS, c.prompt_timeout_secs));
    page.set_ctrl(c.hotkey.ctrl);
    page.set_alt(c.hotkey.alt);
    page.set_shift(c.hotkey.shift);
    page.set_win(c.hotkey.win);
    page.set_key_index(Hotkey::KEYS.chars().position(|k| k == c.hotkey.key).unwrap_or(0) as i32);
    page.set_shortcut(c.hotkey.label().into());
    page.set_shortcut_error(shortcut_problem(&c.hotkey).into());
    page.set_away(c.away_lock);
    page.set_away_index(position(&AWAY_SECS, c.away_lock_secs));
    page.set_away_status(away_status().into());
}

/// Copies TouchFreeze's saved settings into its page.
fn show_touchfreeze(app: &AppWindow) {
    let s = settings::get(touchfreeze::KEY).map(|v| touchfreeze::Settings::from_value(&v)).unwrap_or_default();
    let page = app.global::<TouchFreezePage>();
    page.set_enabled(s.enabled);
    page.set_delay_index(position(&DELAYS_MS, s.delay_ms));
}

/// Fills both pages and saves each change. Runs once at start-up on the UI thread; each page is filled
/// again whenever it is opened.
pub fn wire(ctx: &Rc<Ctx>, app: &AppWindow) {
    show_lock(app);
    show_touchfreeze(app);
    let weak = app.as_weak();
    ctx.on_page.lock().unwrap().push(Box::new(move |app, key| {
        if key == "showlock" {
            show_lock(app);
            app.global::<ShowLockPage>().set_status(SharedString::new());
            app.global::<ShowLockPage>().set_password_status(SharedString::new());
            // The walk-away status changes by itself, so it is read again every second
            let weak = weak.clone();
            let timer = slint::Timer::default();
            timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
                if let Some(app) = weak.upgrade() {
                    app.global::<ShowLockPage>().set_away_status(away_status().into());
                }
            });
            AWAY_TIMER.with(|t| *t.borrow_mut() = Some(timer));
        } else {
            AWAY_TIMER.with(|t| *t.borrow_mut() = None);
        }
        if key == "touchfreeze" {
            show_touchfreeze(app);
        }
    }));

    let page = app.global::<ShowLockPage>();
    let weak = app.as_weak();
    // `changed(key, value)`: one choice changed (switches as 0/1, drop-downs as positions).
    page.on_changed(move |key, value| {
        let Some(app) = weak.upgrade() else { return };
        let mut c = Config::load();
        let on = value != 0;
        match key.as_str() {
            "showlock_enabled" => c.enabled = on,
            "showlock_hello" => c.windows_hello = on,
            "showlock_background" => c.background = BACKGROUNDS[(value.max(0) as usize).min(BACKGROUNDS.len() - 1)],
            "showlock_prompt" => c.prompt_timeout_secs = entry(&PROMPT_SECS, value),
            "showlock_ctrl" => c.hotkey.ctrl = on,
            "showlock_alt" => c.hotkey.alt = on,
            "showlock_shift" => c.hotkey.shift = on,
            "showlock_win" => c.hotkey.win = on,
            "showlock_key" => {
                if let Some(k) = Hotkey::KEYS.chars().nth(value.max(0) as usize) {
                    c.hotkey.key = k;
                }
            }
            "showlock_away" => c.away_lock = on,
            "showlock_away_after" => c.away_lock_secs = entry(&AWAY_SECS, value),
            _ => return,
        }
        let page = app.global::<ShowLockPage>();
        match save(&c) {
            Ok(()) => page.set_status(SharedString::new()),
            Err(e) => {
                wr_core::warn!("Couldn't save the Show Lock settings: {e}");
                page.set_status(format!("Couldn't save: {e}").into());
            }
        }
        page.set_shortcut(c.hotkey.label().into());
        page.set_shortcut_error(shortcut_problem(&c.hotkey).into());
        // The shortcut is registered again a moment later; check whether another app has it
        let weak = app.as_weak();
        slint::Timer::single_shot(Duration::from_millis(600), move || {
            if let Some(app) = weak.upgrade() {
                let c = Config::load();
                app.global::<ShowLockPage>().set_shortcut_error(shortcut_problem(&c.hotkey).into());
            }
        });
    });

    let weak = app.as_weak();
    page.on_set_password(move |first, second| {
        let Some(app) = weak.upgrade() else { return };
        let page = app.global::<ShowLockPage>();
        if first != second {
            page.set_password_error(true);
            page.set_password_status("The two boxes don't match. Type the password again in both.".into());
            return;
        }
        let mut c = Config::load();
        let result = c.set_password(&first).and_then(|()| save(&c));
        match result {
            Ok(()) => {
                page.set_password_error(false);
                page.set_password_status(format!("Password saved. Press {} to lock.", c.hotkey.label()).into());
                page.set_has_password(true);
            }
            Err(e) => {
                page.set_password_error(true);
                page.set_password_status(e.into());
            }
        }
    });

    let weak = app.as_weak();
    page.on_lock_now(move || {
        let Some(app) = weak.upgrade() else { return };
        #[cfg(windows)]
        let locked = wr_showlock::win::status::lock_now();
        #[cfg(not(windows))]
        let locked = false;
        if !locked {
            app.global::<ShowLockPage>().set_status(
                "White Rabbit's tray app isn't running, so it can't lock. Start White Rabbit and try again.".into(),
            );
        }
    });

    let page = app.global::<TouchFreezePage>();
    page.on_changed(|key, value| {
        let mut s = settings::get(touchfreeze::KEY).map(|v| touchfreeze::Settings::from_value(&v)).unwrap_or_default();
        match key.as_str() {
            "touchfreeze_enabled" => s.enabled = value != 0,
            "touchfreeze_delay" => s.delay_ms = entry(&DELAYS_MS, value),
            _ => return,
        }
        if !settings::set(touchfreeze::KEY, s.to_value()) {
            wr_core::warn!("Couldn't save the TouchFreeze settings");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The page's lists line up with the settings they stand for.
    #[test]
    fn lists_match() {
        assert_eq!(entry(&PROMPT_SECS, position(&PROMPT_SECS, 30)), 30);
        assert_eq!(position(&AWAY_SECS, 45), 1);
        assert_eq!(Hotkey::KEYS.chars().nth(11), Some('L'));
        assert_eq!(position(&DELAYS_MS, 700), 2);
    }
}
