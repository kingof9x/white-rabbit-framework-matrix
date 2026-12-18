//! Battery saving (Settings > Battery saving): what the lights should do right now, from the user's
//! choices and three facts from Windows: on battery or plugged in, locked or not, and how long since
//! the last keyboard, mouse or touchpad input.
//!
//! Everything here only applies while the laptop runs on battery. Plugged in, [`Saving::now`] always
//! gives [`Now::NORMAL`], so the panels, keyboard and macropad go straight back to how the user set
//! them (Callum's rule, 2026-12-16).
//!
//! Stored in settings.json as one object:
//! `"battery_saving": {"off_when_locked": true, "dim_after_minutes": 0, "off_after_minutes": 0,
//!  "dim_on_battery": false, "dim_percent": 50, "redraw_per_second": 10, "sensor_seconds": 1}`.
//! Read forgivingly: a missing or odd value keeps its default. The monitor does the work (the panels
//! in `monitor.rs`, the keyboard in `keyboard.rs`); the window only edits the object.

use serde_json::{json, Value};

/// The settings.json key holding the object.
pub const KEY: &str = "battery_saving";
/// The choices offered for the two "When I'm away" timers, in minutes (0 = never).
pub const IDLE_MINUTES: [u32; 7] = [0, 1, 2, 5, 10, 15, 30];
/// The choices offered for "LED panels redraw", in redraws a second.
pub const REDRAW_PER_SECOND: [u32; 4] = [10, 5, 2, 1];
/// The choices offered for "Read sensors", in seconds.
pub const SENSOR_SECONDS: [u32; 4] = [1, 2, 5, 10];

/// On the lock screen, a key press or touch brings the lights back for this long (so the password can
/// be typed on a lit keyboard), then they go dark again.
pub const LOCKED_WAKE_SECONDS: u64 = 30;

/// Whether "When Windows is locked" should keep the lights dark right now. `locked_seconds`: how long
/// Windows has been locked (None = not locked). `idle_seconds`: time since the last input. Input in
/// the first 2 seconds after locking (letting go of Win+L) doesn't count.
pub fn lock_keeps_dark(locked_seconds: Option<u64>, idle_seconds: u64) -> bool {
    match locked_seconds {
        None => false,
        Some(locked) => !(idle_seconds + 2 < locked && idle_seconds < LOCKED_WAKE_SECONDS),
    }
}

/// The user's choices on the Battery saving page.
#[derive(Clone, Debug, PartialEq)]
pub struct Saving {
    /// Lights off while Windows is locked.
    pub off_when_locked: bool,
    /// Minutes without input before the lights dim to `dim_percent`; 0 = never.
    pub dim_after_minutes: u32,
    /// Minutes without input before the lights go dark; 0 = never.
    pub off_after_minutes: u32,
    /// Dim the whole time the laptop is on battery.
    pub dim_on_battery: bool,
    /// How bright "dimmed" is, in percent of the normal brightness (10-90).
    pub dim_percent: u8,
    /// Panel redraws a second on battery (1-10; 10 is the normal speed).
    pub redraw_per_second: u32,
    /// Seconds between sensor readings on battery (1-10; 1 is the normal speed).
    pub sensor_seconds: u32,
}

impl Default for Saving {
    fn default() -> Self {
        Saving {
            off_when_locked: true,
            dim_after_minutes: 0,
            off_after_minutes: 0,
            dim_on_battery: false,
            dim_percent: 50,
            redraw_per_second: 10,
            sensor_seconds: 1,
        }
    }
}

/// What the lights should do right now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Now {
    /// Panels, keyboard and macropad off.
    pub off: bool,
    /// Brightness in percent of the user's own (100 = as set).
    pub percent: u8,
    /// Panel redraws a second.
    pub redraw_per_second: u32,
    /// Seconds between sensor readings (at least).
    pub sensor_seconds: u32,
}

impl Now {
    /// Everything as the user set it.
    pub const NORMAL: Now = Now { off: false, percent: 100, redraw_per_second: 10, sensor_seconds: 1 };

    /// A short English description for the log, e.g. "off (locked)".
    pub fn describe(&self, why: &str) -> String {
        if self.off {
            format!("lights off ({why})")
        } else if self.percent < 100 {
            format!("lights at {}% ({why})", self.percent)
        } else {
            "lights as set".into()
        }
    }
}

/// A whole number from a JSON value, or None.
fn number(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|n| n.is_finite())
}

impl Saving {
    /// Reads the `"battery_saving"` object; anything missing or odd keeps its default.
    pub fn from_value(v: &Value) -> Saving {
        let mut s = Saving::default();
        let Value::Object(m) = v else { return s };
        if let Some(b) = m.get("off_when_locked") {
            s.off_when_locked = crate::settings::truthy(b);
        }
        if let Some(n) = number(m.get("dim_after_minutes")) {
            s.dim_after_minutes = n.clamp(0.0, 24.0 * 60.0) as u32;
        }
        if let Some(n) = number(m.get("off_after_minutes")) {
            s.off_after_minutes = n.clamp(0.0, 24.0 * 60.0) as u32;
        }
        if let Some(b) = m.get("dim_on_battery") {
            s.dim_on_battery = crate::settings::truthy(b);
        }
        if let Some(n) = number(m.get("dim_percent")) {
            s.dim_percent = n.round().clamp(10.0, 90.0) as u8;
        }
        if let Some(n) = number(m.get("redraw_per_second")) {
            s.redraw_per_second = n.round().clamp(1.0, 10.0) as u32;
        }
        if let Some(n) = number(m.get("sensor_seconds")) {
            s.sensor_seconds = n.round().clamp(1.0, 10.0) as u32;
        }
        s
    }

    /// The object as stored in settings.json.
    pub fn to_value(&self) -> Value {
        json!({
            "off_when_locked": self.off_when_locked,
            "dim_after_minutes": self.dim_after_minutes,
            "off_after_minutes": self.off_after_minutes,
            "dim_on_battery": self.dim_on_battery,
            "dim_percent": self.dim_percent,
            "redraw_per_second": self.redraw_per_second,
            "sensor_seconds": self.sensor_seconds,
        })
    }

    /// What the lights should do now, and why (for the log).
    ///
    /// `on_battery`: Windows says the laptop is unplugged. `locked`: the session is locked.
    /// `idle_seconds`: time since the last keyboard, mouse or touchpad input.
    pub fn now(&self, on_battery: bool, locked: bool, idle_seconds: u64) -> (Now, &'static str) {
        if !on_battery {
            return (Now::NORMAL, "plugged in");
        }
        let mut now = Now {
            off: false,
            percent: if self.dim_on_battery { self.dim_percent } else { 100 },
            redraw_per_second: self.redraw_per_second.clamp(1, 10),
            sensor_seconds: self.sensor_seconds.clamp(1, 10),
        };
        let mut why = if self.dim_on_battery { "on battery" } else { "on battery, lights as set" };
        if self.off_when_locked && locked {
            now.off = true;
            why = "Windows locked";
        } else if self.off_after_minutes > 0 && idle_seconds >= self.off_after_minutes as u64 * 60 {
            now.off = true;
            why = "nobody using the PC";
        } else if self.dim_after_minutes > 0 && idle_seconds >= self.dim_after_minutes as u64 * 60 {
            now.percent = now.percent.min(self.dim_percent);
            why = "nobody using the PC for a while";
        }
        (now, why)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plugged in, every option is ignored: the lights are exactly as the user set them.
    #[test]
    fn plugged_in_is_always_normal() {
        let s = Saving { dim_on_battery: true, off_after_minutes: 1, ..Saving::default() };
        assert_eq!(s.now(false, true, 99_999).0, Now::NORMAL);
    }

    /// Locked: dark, but touched on the lock screen the lights come back for a while.
    #[test]
    fn the_lock_screen_lights_up_when_touched() {
        assert!(!lock_keeps_dark(None, 0));
        assert!(lock_keeps_dark(Some(1), 0), "Win+L itself doesn't count");
        assert!(lock_keeps_dark(Some(600), 600), "nobody touched it");
        assert!(!lock_keeps_dark(Some(600), 5), "a key was pressed 5 s ago");
        assert!(lock_keeps_dark(Some(600), LOCKED_WAKE_SECONDS), "and it goes dark again");
    }

    /// On battery: locked turns off, away dims or turns off, dimming uses the chosen percentage, and
    /// the redraw and sensor speeds come from the settings.
    #[test]
    fn on_battery_the_choices_apply() {
        let s = Saving {
            dim_on_battery: true,
            dim_percent: 40,
            redraw_per_second: 2,
            sensor_seconds: 5,
            ..Saving::default()
        };
        let (n, _) = s.now(true, false, 0);
        assert_eq!(n, Now { off: false, percent: 40, redraw_per_second: 2, sensor_seconds: 5 });
        assert!(s.now(true, true, 0).0.off);
        assert!(!Saving { off_when_locked: false, ..s.clone() }.now(true, true, 0).0.off);
        let away = Saving { dim_after_minutes: 5, off_after_minutes: 15, dim_on_battery: false, ..s.clone() };
        assert_eq!(away.now(true, false, 299).0.percent, 100);
        assert_eq!(away.now(true, false, 300).0.percent, 40);
        assert!(!away.now(true, false, 899).0.off);
        assert!(away.now(true, false, 900).0.off);
        // Turn off without dimming first
        assert!(Saving { dim_after_minutes: 0, ..away }.now(true, false, 900).0.off);
    }

    /// The stored object reads back the same, and odd values are clamped or ignored.
    #[test]
    fn reads_and_writes_the_object() {
        let s = Saving {
            dim_after_minutes: 2,
            off_after_minutes: 10,
            dim_percent: 30,
            redraw_per_second: 5,
            ..Saving::default()
        };
        assert_eq!(Saving::from_value(&s.to_value()), s);
        let odd = Saving::from_value(&json!({"dim_percent": 300, "redraw_per_second": 0, "sensor_seconds": "x"}));
        assert_eq!((odd.dim_percent, odd.redraw_per_second, odd.sensor_seconds), (90, 1, 1));
        assert_eq!(Saving::from_value(&json!(null)), Saving::default());
    }
}
