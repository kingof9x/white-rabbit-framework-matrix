//! `settings.json` in `%APPDATA%\WhiteRabbit`, shared by the monitor and the window (and with the
//! Python version, which uses the same file): brightness, the lid, which keyboard shortcuts are on.
//! Only the keys the monitor reads; everything else is left alone.
//!
//! Who writes it: mostly the window (every page saves its own key). The monitor writes single keys
//! from the tray menu and the control commands with [`save_key`], which reads the file, changes one
//! key and writes it back through a temporary file and a rename, so a reader never sees half a file.
//! The monitor reads it again once a second (`monitor.rs`, `check_files`), so a change made in the
//! window reaches the panels within a second.
//!
//! Reading is forgiving on purpose: a missing file, broken JSON or a value of the wrong type gives
//! the default for that key (as Python's `bool()` / `clamp_level` would), never an error.

use serde_json::Value;
use std::path::Path;

/// The settings the monitor acts on, read from `settings.json` by `Settings::load`.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Copy the laptop screen's brightness onto the panels (otherwise `brightness_level` is used).
    pub follow_screen_brightness: bool,
    /// 0-100, used when not following the screen.
    pub brightness_level: u8,
    /// Turn the panels off while the lid is closed.
    pub turn_off_with_lid: bool,
    /// Turn the panels off when the laptop's own screen isn't in use (docked, "Second screen only").
    pub turn_off_when_screen_unused: bool,
    /// The letters of the keyboard shortcuts that are turned off (Ctrl+Alt+Shift + letter).
    pub shortcuts_off: Vec<char>,
    /// The old-TV effect when the panels turn off and back on.
    pub tv_effect: bool,
    /// The Battery saving page (`"battery_saving"` in the file); see [`crate::saving`].
    pub saving: crate::saving::Saving,
    /// TouchFreeze (`"touchfreeze"` in the file; bloated download only); see [`crate::touchfreeze`].
    pub touchfreeze: crate::touchfreeze::Settings,
}

impl Default for Settings {
    /// The values used for any key that is missing or unreadable; they match the Python defaults.
    fn default() -> Self {
        Settings {
            follow_screen_brightness: true,
            brightness_level: 70,
            turn_off_with_lid: true,
            turn_off_when_screen_unused: true,
            shortcuts_off: vec![],
            tv_effect: true,
            saving: crate::saving::Saving::default(),
            touchfreeze: crate::touchfreeze::Settings::default(),
        }
    }
}

/// The letters of the global Ctrl+Alt+Shift shortcuts that can be turned off one by one: `i` identify
/// the panels, `n` next app, `f` freeze, `u` unfreeze, `m` music on/off (handled in `wr-monitor/src/ui.rs`).
pub const SHORTCUT_LETTERS: [char; 5] = ['i', 'n', 'f', 'u', 'm'];

/// Python's `clamp_level`: a number from 0 to 100, or the default when it isn't a number.
///
/// Accepts numbers, numeric strings ("42.5") and booleans (as 0/1), rounds halves to even like Python,
/// and clamps to 0-100. Anything else (null, a list, NaN, unparseable text) gives the default 70.
fn clamp_level(v: &Value) -> u8 {
    let n = match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Bool(b) => Some(*b as u8 as f64),
        _ => None,
    };
    match n {
        Some(n) if n.is_finite() => n.round_ties_even().clamp(0.0, 100.0) as u8,
        _ => 70,
    }
}

impl Settings {
    /// Reads the settings from the text of `settings.json`. Never fails: text that is not a JSON object
    /// gives all defaults, and each key that is missing keeps its default.
    pub fn from_json(text: &str) -> Settings {
        let mut s = Settings::default();
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) else { return s };
        if let Some(v) = map.get("follow_screen_brightness") {
            s.follow_screen_brightness = truthy(v);
        }
        if let Some(v) = map.get("brightness_level") {
            s.brightness_level = clamp_level(v);
        }
        if let Some(v) = map.get("turn_off_with_lid") {
            s.turn_off_with_lid = truthy(v);
        }
        if let Some(v) = map.get("turn_off_when_screen_unused") {
            s.turn_off_when_screen_unused = truthy(v);
        }
        if let Some(v) = map.get("tv_effect") {
            s.tv_effect = truthy(v);
        }
        if let Some(v) = map.get(crate::saving::KEY) {
            s.saving = crate::saving::Saving::from_value(v);
        }
        if let Some(v) = map.get(crate::touchfreeze::KEY) {
            s.touchfreeze = crate::touchfreeze::Settings::from_value(v);
        }
        if let Some(Value::Object(sc)) = map.get("shortcuts") {
            // The file stores `"shortcuts": {"m": false, ...}` (true = on). A letter is off only when
            // its key is present and false-ish; a missing letter stays on.
            s.shortcuts_off = SHORTCUT_LETTERS
                .iter()
                .copied()
                .filter(|l| sc.get(&l.to_string()).map(|v| !truthy(v)).unwrap_or(false))
                .collect();
        }
        s
    }

    /// Missing or unreadable file: the defaults, as in Python.
    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path).map(|t| Settings::from_json(&t)).unwrap_or_default()
    }

    /// True unless the user turned off the Ctrl+Alt+Shift shortcut for `letter`.
    pub fn shortcut_on(&self, letter: char) -> bool {
        !self.shortcuts_off.contains(&letter)
    }
}

/// Python's `bool(value)` for JSON values.
///
/// So `0`, `""`, `[]`, `{}` and `null` are false, as in Python, and the file stays compatible with
/// values the Python version wrote.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Changes one key in settings.json and keeps every other key as it is (the window writes other keys).
///
/// A missing or broken file (or one whose top level is not an object) is replaced by a new object
/// holding just this key. The new text goes to `settings.json.tmp` first and is then renamed over the
/// real file, so a reader (the window, or the monitor's once-a-second check) never sees a half-written
/// file. Returns an I/O error if the folder or file cannot be written. Not locked against the window
/// writing at the same moment: the last writer wins.
pub fn save_key(path: &Path, key: &str, value: Value) -> std::io::Result<()> {
    let mut root = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| Value::Object(Default::default()));
    // Cannot panic: `root` was filtered to be an object above, or is a new empty object.
    root.as_object_mut().unwrap().insert(key.to_string(), value);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&root).unwrap())?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Proves each key is read, loose values are coerced Python-style ("42.5" -> 42, 0 -> false, 900 ->
    /// 100), unknown keys are ignored and broken JSON gives the defaults.
    #[test]
    fn reads_the_keys_the_monitor_uses() {
        let s = Settings::from_json(
            r#"{"follow_screen_brightness": false, "brightness_level": "42.5",
            "turn_off_with_lid": 0, "turn_off_when_screen_unused": false, "shortcuts": {"m": false, "i": true}, "music": {"style": "bars"}}"#,
        );
        assert!(!s.follow_screen_brightness);
        assert_eq!(s.brightness_level, 42);
        assert!(!s.turn_off_with_lid);
        assert!(!s.turn_off_when_screen_unused);
        assert!(Settings::default().turn_off_when_screen_unused);
        assert!(!s.shortcut_on('m'));
        assert!(s.shortcut_on('i') && s.shortcut_on('n'));
        assert_eq!(Settings::from_json("not json"), Settings::default());
        assert_eq!(Settings::from_json(r#"{"brightness_level": 900}"#).brightness_level, 100);
    }

    /// Proves `save_key` changes only its key and keeps keys the window owns (here `music`).
    #[test]
    fn saving_one_key_keeps_the_others() {
        let dir = std::env::temp_dir().join(format!("wr-settings-{}", std::process::id()));
        let path = dir.join("settings.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, r#"{"music": {"style": "bars"}, "turn_off_with_lid": true}"#).unwrap();
        save_key(&path, "turn_off_with_lid", Value::Bool(false)).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["music"]["style"], "bars");
        assert_eq!(v["turn_off_with_lid"], false);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
