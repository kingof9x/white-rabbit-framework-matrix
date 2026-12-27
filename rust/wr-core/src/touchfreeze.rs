//! TouchFreeze (bloated download only): ignore the touchpad's taps and clicks for a moment after each
//! key press, so a palm brushing the touchpad while typing can't move the text cursor or click
//! something. The idea comes from Ivan Zhakov's TouchFreeze; this is White Rabbit's own code.
//!
//! Saved in settings.json as `"touchfreeze": {"enabled": true, "delay_ms": 700}`. The Windows part (the
//! keyboard and mouse hooks) is in `wr-monitor/src/touchfreeze.rs`; the decisions are here, so they can
//! be tested anywhere.

use serde_json::{json, Value};

/// The settings.json key.
pub const KEY: &str = "touchfreeze";
/// The choices on the TouchFreeze page, in milliseconds.
pub const DELAYS_MS: [u32; 6] = [300, 500, 700, 1000, 1500, 2000];

/// The TouchFreeze page's settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    /// How long after a key press taps and clicks are ignored.
    pub delay_ms: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { enabled: true, delay_ms: 700 }
    }
}

impl Settings {
    /// Reads `"touchfreeze"`; anything missing or odd keeps its default.
    pub fn from_value(v: &Value) -> Settings {
        let mut s = Settings::default();
        if let Some(b) = v.get("enabled").and_then(Value::as_bool) {
            s.enabled = b;
        }
        if let Some(n) = v.get("delay_ms").and_then(Value::as_f64) {
            if n.is_finite() {
                s.delay_ms = n.clamp(100.0, 5000.0) as u32;
            }
        }
        s
    }

    pub fn to_value(self) -> Value {
        json!({"enabled": self.enabled, "delay_ms": self.delay_ms})
    }
}

/// Which mouse button an event is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left = 0,
    Right = 1,
    Middle = 2,
}

/// Decides, event by event, which clicks to ignore. Times are Windows' millisecond tick counts (the
/// `time` of the hook events), which wrap around after 49 days, so differences use wrapping maths.
#[derive(Debug, Default)]
pub struct Gate {
    /// When the last key (other than Ctrl, Alt, Shift and Windows) was pressed.
    last_key: Option<u32>,
    /// The buttons whose press was ignored: their release is ignored too, whenever it comes, so no app
    /// ever sees a release without its press, or a press without its release (a stuck drag).
    held: [bool; 3],
}

impl Gate {
    /// A key was pressed at `time`.
    pub fn key(&mut self, time: u32) {
        self.last_key = Some(time);
    }

    /// A mouse button went down (`down`) or up at `time`. True means ignore it.
    pub fn button(&mut self, button: Button, down: bool, time: u32, delay_ms: u32) -> bool {
        let b = button as usize;
        if down {
            let typing = self.last_key.is_some_and(|k| time.wrapping_sub(k) < delay_ms);
            self.held[b] = typing;
            typing
        } else {
            std::mem::take(&mut self.held[b])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tap right after a key press is ignored, press and release both; one after the delay isn't.
    #[test]
    fn taps_while_typing_are_ignored() {
        let mut g = Gate::default();
        assert!(!g.button(Button::Left, true, 1000, 700), "no key pressed yet");
        assert!(!g.button(Button::Left, false, 1010, 700));
        g.key(2000);
        assert!(g.button(Button::Left, true, 2300, 700));
        assert!(g.button(Button::Left, false, 2900, 700), "the release of an ignored press is ignored too");
        let mut g = Gate::default();
        g.key(5000);
        assert!(!g.button(Button::Right, true, 5700, 700), "exactly the delay later counts as done typing");
        assert!(!g.button(Button::Right, false, 5710, 700));
    }

    /// A press let through keeps its release even if a key is pressed while the button is held.
    #[test]
    fn no_stuck_buttons() {
        let mut g = Gate::default();
        assert!(!g.button(Button::Left, true, 100, 700));
        g.key(150);
        assert!(!g.button(Button::Left, false, 200, 700), "its press went through, so its release must too");
    }

    /// The tick count wrapping around (every 49.7 days) doesn't break it.
    #[test]
    fn tick_wraparound() {
        let mut g = Gate::default();
        g.key(u32::MAX - 100);
        assert!(g.button(Button::Middle, true, 200, 700));
        assert!(g.button(Button::Middle, false, 250, 700));
    }

    /// The settings read back, with odd values kept in range and missing ones defaulted.
    #[test]
    fn settings_round_trip() {
        let s = Settings { enabled: false, delay_ms: 1500 };
        assert_eq!(Settings::from_value(&s.to_value()), s);
        assert_eq!(Settings::from_value(&json!({"delay_ms": 99999})).delay_ms, 5000);
        assert_eq!(Settings::from_value(&json!(null)), Settings::default());
    }
}
