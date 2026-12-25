//! Settings > Battery saving: fills the page from settings.json's "battery_saving" object and saves
//! every change straight back. The monitor reads settings.json again within a second of a change and
//! does the work (`wr_core::saving`, `wr-monitor/src/monitor.rs`), so nothing is sent to it.
//!
//! The page works in list positions (which item of each drop-down); `wr_core::saving` has the lists
//! of minutes, redraws a second and seconds those positions stand for.

use std::rc::Rc;

use slint::ComponentHandle;
use wr_core::saving::{Saving, IDLE_MINUTES, KEY, REDRAW_PER_SECOND, SENSOR_SECONDS};

use crate::app::Ctx;
use crate::{settings, AppWindow, PowerPage};

/// The saved choices (defaults for anything missing).
fn load() -> Saving {
    settings::get(KEY).map(|v| Saving::from_value(&v)).unwrap_or_default()
}

/// The position of `value` in `list`, or of the nearest entry, so a hand-edited value still shows.
fn position(list: &[u32], value: u32) -> i32 {
    (0..list.len()).min_by_key(|&i| list[i].abs_diff(value)).unwrap_or(0) as i32
}

/// The entry at `index` in `list` (the first one for a bad index).
fn entry(list: &[u32], index: i32) -> u32 {
    list.get(index.max(0) as usize).copied().unwrap_or(list[0])
}

/// "On battery now" / "Plugged in" for the page, or "" when Windows can't say (a desktop PC).
fn power_now() -> String {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
        // SAFETY: plain Win32 call filling a struct.
        let s = unsafe {
            let mut s: SYSTEM_POWER_STATUS = std::mem::zeroed();
            if GetSystemPowerStatus(&mut s) == 0 {
                return String::new();
            }
            s
        };
        match s.ACLineStatus {
            0 => "Right now: on battery, so these settings are working.".into(),
            1 => "Right now: plugged in, so everything is as you set it.".into(),
            _ => String::new(),
        }
    }
    #[cfg(not(windows))]
    {
        String::new()
    }
}

/// Copies the saved choices into the page.
fn show(app: &AppWindow) {
    let s = load();
    let page = app.global::<PowerPage>();
    page.set_off_when_locked(s.off_when_locked);
    page.set_dim_after_index(position(&IDLE_MINUTES, s.dim_after_minutes));
    page.set_off_after_index(position(&IDLE_MINUTES, s.off_after_minutes));
    page.set_dim_on_battery(s.dim_on_battery);
    page.set_battery_percent(s.dim_percent as f32);
    page.set_redraw_index(position(&REDRAW_PER_SECOND, s.redraw_per_second));
    page.set_sensors_index(position(&SENSOR_SECONDS, s.sensor_seconds));
    page.set_power_now(power_now().into());
}

/// Fills the page and saves each change. Runs once at start-up on the UI thread; the page is filled
/// again whenever it is opened, so it also shows whether the laptop is plugged in right now.
pub fn wire(ctx: &Rc<Ctx>, app: &AppWindow) {
    show(app);
    ctx.on_page.lock().unwrap().push(Box::new(|app, key| {
        if key == "power" {
            show(app);
        }
    }));
    let page = app.global::<PowerPage>();
    // `changed(key, value)`: one choice on the page changed (switches as 0/1, drop-downs as positions).
    page.on_changed(|key, value| {
        let mut s = load();
        match key.as_str() {
            "off_when_locked" => s.off_when_locked = value != 0,
            "dim_after_minutes" => s.dim_after_minutes = entry(&IDLE_MINUTES, value),
            "off_after_minutes" => s.off_after_minutes = entry(&IDLE_MINUTES, value),
            "dim_on_battery" => s.dim_on_battery = value != 0,
            "dim_percent" => s.dim_percent = value.clamp(10, 90) as u8,
            "redraw_index" => s.redraw_per_second = entry(&REDRAW_PER_SECOND, value),
            "sensors_index" => s.sensor_seconds = entry(&SENSOR_SECONDS, value),
            _ => return,
        }
        if !settings::set(KEY, s.to_value()) {
            wr_core::warn!("Couldn't save the battery saving settings");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// List positions and values go back and forth, and an odd saved value shows as the nearest choice.
    #[test]
    fn positions_and_values() {
        assert_eq!(position(&IDLE_MINUTES, 5), 3);
        assert_eq!(entry(&IDLE_MINUTES, 3), 5);
        assert_eq!(position(&REDRAW_PER_SECOND, 4), 1);
        assert_eq!(entry(&SENSOR_SECONDS, 99), 1);
    }
}
