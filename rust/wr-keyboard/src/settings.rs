//! Remembers the user's setup, painted keys and effect choices between runs: a small text file,
//! keyboard.txt in White Rabbit's settings folder (%APPDATA%\WhiteRabbit). The window and the
//! monitor both read it. The first time, the Framework 16 Keyboard Control app's settings
//! (%APPDATA%\framework-16-keyboard-control\settings.txt) are copied in; that file is left alone.
//!
//! Format: one `key=value` per line, written by [`to_text`] and read by [`from_text`]. Reading is
//! forgiving on purpose: unknown keys, broken lines and bad values are skipped and the default is
//! kept, so a hand-edited or older file never stops the app. Values with several parts are
//! separated by spaces (`kb=b13 11 220 255 128` is effect, hue, saturation, brightness, speed).
//!
//! The caller chooses the path and when to save. Writing is a plain overwrite of the whole file,
//! with no locking between the window and the monitor.

use crate::audio::{AudioColors, AudioLook, KeyReact};
use crate::battery::BatteryLook;
use crate::deck::{Choice, Dev, KbType, Look, Setup};
use crate::effects::LinkedEffect;
use crate::keycodes::APP_SLOTS;
use crate::keys::SideModule;
use crate::lightshow::{IdleShow, LightShow, PressLook};
use crate::protocol::PaintMode;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Everything kept in keyboard.txt. Built with defaults, then overwritten by each line read.
#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    /// Keyboard type, side module and which side it is on.
    pub setup: Setup,
    /// How painted keys look while an effect runs.
    pub paint_mode: PaintMode,
    /// Lighting page: one effect across both devices (joined), or each its own.
    pub join: bool,
    /// Lighting page, when not joined: edit the keyboard (false) or the side module (true).
    pub edit_module: bool,
    /// The keyboard's look (or both devices' look when joined).
    pub kb: Look,
    /// The side module's look when not joined.
    pub module: Look,
    /// The Paint page's brush color: (hue, saturation), QMK 0..=255 scale.
    pub brush: (u8, u8),
    /// Painted keys: (device, key number) -> (hue, saturation). Also saved on the devices.
    pub paint: HashMap<(Dev, usize), (u8, u8)>,
    /// The window's look: "system", "light", "dark" or "classic".
    pub theme: String,
    /// Program each "Open an app" key starts (empty = not set).
    pub apps: Vec<String>,
    /// Closing the window keeps the app running in the notification area.
    pub tray: bool,
    /// Start with Windows. None = not chosen yet: on once an "Open an app" key is set up.
    pub autostart: Option<bool>,
    /// Keyboard type remembered per keyboard (USB serial number).
    pub kb_types: Vec<(String, KbType)>,
    /// Audio mode: which show, how sensitive (1..10), and the Ctrl+Alt+Shift+M shortcut.
    pub audio_look: AudioLook,
    pub audio_sensitivity: u8,
    pub audio_hotkey: bool,
    /// Audio mode listens to a microphone (`audio_device`, "" = default) instead of what the PC plays.
    pub audio_mic: bool,
    /// Which microphone ("" = the default one).
    pub audio_device: String,
    /// The audio show's palette.
    pub audio_colors: AudioColors,
    /// Key presses on top of the audio show.
    pub audio_keys: KeyReact,
    /// Look for a newer version when the app starts.
    pub auto_update: bool,
    /// Macropad page: show the laptop's battery charge on the macropad, and in which look.
    pub pad_battery: BatteryLook,
    /// How bright the battery picture is, 1..=255, whatever the Lighting page's brightness and LED
    /// power are set to.
    pub pad_battery_bright: u8,
    /// Macropad page: Midi Fighter style light shows (idle show, key-press effect, colors, layer wipe).
    /// Only one of this and `pad_battery` is on at a time (the window switches the other off).
    pub pad_lights: LightShow,
    /// The "LED power" slider for the keyboard and the side module, 0 = never set. Below the device's
    /// own drive current it dims every key evenly (see `wr-window`'s `cal_to_device`), and the
    /// device only stores the result, so the slider's own value is kept here.
    pub cal_power: [u8; 2],
}

impl Saved {
    /// Whether to start with Windows: the user's choice, or, until they choose, on as soon as any
    /// "Open an app" key has a program (those keys need the app running to work).
    pub fn autostart_on(&self) -> bool {
        self.autostart.unwrap_or_else(|| self.apps.iter().any(|a| !a.is_empty()))
    }
}

/// A first run: clear RGB keyboard with a macropad on the right, joined, cycle left-right.
impl Default for Saved {
    fn default() -> Self {
        let look = |choice, hue, sat, val, speed| Look { choice, hue, sat, val, speed };
        Self {
            setup: Setup::default(),
            paint_mode: PaintMode::Follow,
            join: true,
            edit_module: false,
            kb: look(Choice::Builtin(13), 11, 220, 255, 128),
            module: look(Choice::Builtin(13), 128, 255, 230, 100),
            brush: (128, 255),
            paint: HashMap::new(),
            theme: "system".into(),
            apps: vec![String::new(); APP_SLOTS],
            tray: true,
            autostart: None,
            kb_types: vec![],
            audio_look: AudioLook::Spectrum,
            audio_sensitivity: 5,
            audio_hotkey: true,
            audio_mic: false,
            audio_device: String::new(),
            audio_colors: AudioColors::Auto,
            audio_keys: KeyReact::Off,
            auto_update: true,
            pad_battery: BatteryLook::Off,
            pad_battery_bright: 128,
            pad_lights: LightShow::default(),
            cal_power: [0, 0],
        }
    }
}

/// The folder that holds per-user settings: %APPDATA% on Windows, else $XDG_CONFIG_HOME or
/// ~/.config (so tests and Linux builds have somewhere to look). None if none is set.
pub fn config_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
}

/// Where the Framework 16 Keyboard Control app kept its settings (and before that, when it was called
/// "Framework 16 Lights").
fn old_paths() -> Vec<PathBuf> {
    let Some(dir) = config_dir() else { return vec![] };
    vec![dir.join("framework-16-keyboard-control").join("settings.txt"), dir.join("f16-lights").join("settings.txt")]
}

/// The settings word for an effect choice: "paint", "b<id>" or "pc-<name>".
pub fn choice_str(c: Choice) -> String {
    match c {
        Choice::PaintOnly => "paint".into(),
        Choice::Builtin(id) => format!("b{id}"),
        Choice::Pc(LinkedEffect::Wave) => "pc-wave".into(),
        Choice::Pc(LinkedEffect::RainbowSweep) => "pc-rainbow".into(),
        Choice::Pc(LinkedEffect::Ripple) => "pc-ripple".into(),
    }
}

/// Reads [`choice_str`]'s word; None for anything else, including built-in ids outside 1..=44.
pub fn parse_choice(s: &str) -> Option<Choice> {
    Some(match s {
        "paint" => Choice::PaintOnly,
        "pc-wave" => Choice::Pc(LinkedEffect::Wave),
        "pc-rainbow" => Choice::Pc(LinkedEffect::RainbowSweep),
        "pc-ripple" => Choice::Pc(LinkedEffect::Ripple),
        _ => Choice::Builtin(s.strip_prefix('b')?.parse().ok().filter(|id| (1..=44).contains(id))?),
    })
}

/// A look as "choice hue sat val speed".
fn look_str(l: &Look) -> String {
    format!("{} {} {} {} {}", choice_str(l.choice), l.hue, l.sat, l.val, l.speed)
}

/// Reads [`look_str`]'s text; None unless there are exactly five valid parts.
fn parse_look(s: &str) -> Option<Look> {
    let p: Vec<&str> = s.split_whitespace().collect();
    if p.len() != 5 {
        return None;
    }
    Some(Look {
        choice: parse_choice(p[0])?,
        hue: p[1].parse().ok()?,
        sat: p[2].parse().ok()?,
        val: p[3].parse().ok()?,
        speed: p[4].parse().ok()?,
    })
}

/// The settings word for a keyboard type.
fn kb_str(t: KbType) -> &'static str {
    match t {
        KbType::ClearRgb => "clear",
        KbType::BlackRgb => "black-rgb",
        KbType::White => "white",
    }
}

/// The keyboard type for a settings word; anything unknown is a clear RGB keyboard.
fn parse_kb(v: &str) -> KbType {
    match v {
        "black-rgb" => KbType::BlackRgb,
        "white" => KbType::White,
        _ => KbType::ClearRgb,
    }
}

/// The whole file as text. Painted keys are sorted so the file doesn't change order between
/// saves; empty app slots and an unchosen autostart are left out.
pub fn to_text(s: &Saved) -> String {
    let mut out = String::new();
    // Lines are written in a fixed order; the order doesn't matter when reading back.
    let kb = kb_str(s.setup.kb);
    let side = match s.setup.side {
        SideModule::None => "none",
        SideModule::Macropad => "macropad",
        SideModule::Numpad => "numpad",
    };
    let mode = match s.paint_mode {
        PaintMode::Steady => "steady",
        PaintMode::Follow => "follow",
        PaintMode::Tint => "tint",
    };
    out += &format!(
        "keyboard={kb}\nside={side}\nleft={}\npaint-mode={mode}\njoin={}\nedit-module={}\n",
        s.setup.module_left, s.join, s.edit_module
    );
    // One "keyboard-of=<type> <serial>" line per keyboard the user has told us about.
    for (serial, t) in &s.kb_types {
        out += &format!("keyboard-of={} {serial}\n", kb_str(*t));
    }
    out += &format!("kb={}\nmodule={}\nbrush={} {}\n", look_str(&s.kb), look_str(&s.module), s.brush.0, s.brush.1);
    out += &format!(
        "theme={}\ntray={}\nauto-update={}\naudio={} {} {}\n",
        s.theme,
        s.tray,
        s.auto_update,
        s.audio_look.key(),
        s.audio_sensitivity,
        s.audio_hotkey
    );
    // The device name goes last on the line, since it may contain spaces.
    out += &format!("audio-input={} {}\n", if s.audio_mic { "mic" } else { "playback" }, s.audio_device);
    out += &format!("audio-colors={}\naudio-keys={}\n", s.audio_colors.key(), s.audio_keys.key());
    out += &format!("pad-battery={}\npad-battery-brightness={}\n", s.pad_battery.key(), s.pad_battery_bright);
    out += &format!("pad-lights={}\n", lights_text(&s.pad_lights));
    out += &format!("led-power={} {}\n", s.cal_power[0], s.cal_power[1]);
    if let Some(a) = s.autostart {
        out += &format!("autostart={a}\n");
    }
    for (i, a) in s.apps.iter().enumerate() {
        if !a.is_empty() {
            out += &format!("app={} {a}\n", i + 1);
        }
    }
    let mut keys: Vec<_> = s.paint.iter().collect();
    keys.sort();
    for ((dev, i), (h, sat)) in keys {
        out += &format!("paint={} {i} {h} {sat}\n", if *dev == Dev::Keyboard { "kb" } else { "module" });
    }
    out
}

/// Reads settings text. Never fails: see the file header. Later lines win over earlier ones,
/// except `keyboard-of`, `paint` and `app` lines, which add up.
pub fn from_text(text: &str) -> Saved {
    let mut s = Saved::default();
    for line in text.lines() {
        // Split at the first '=' only, so values (program paths) may contain '='.
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k {
            // Each arm parses one key; a bad value keeps the default (or the previous line's value).
            "keyboard" => {
                s.setup.kb = match v {
                    "black-rgb" => KbType::BlackRgb,
                    "white" => KbType::White,
                    _ => KbType::ClearRgb,
                }
            }
            "side" => {
                s.setup.side = match v {
                    "none" => SideModule::None,
                    "numpad" => SideModule::Numpad,
                    _ => SideModule::Macropad,
                }
            }
            "left" => s.setup.module_left = v == "true",
            // older versions: an on/off switch
            "follow" => s.paint_mode = if v == "false" { PaintMode::Steady } else { PaintMode::Follow },
            "paint-mode" => {
                s.paint_mode = match v {
                    "steady" => PaintMode::Steady,
                    "tint" => PaintMode::Tint,
                    _ => PaintMode::Follow,
                }
            }
            "join" => s.join = v == "true",
            "edit-module" => s.edit_module = v == "true",
            "keyboard-of" => {
                if let Some((t, serial)) = v.split_once(' ') {
                    s.kb_types.push((serial.to_string(), parse_kb(t)));
                }
            }
            "theme" => s.theme = v.to_string(),
            "tray" => s.tray = v != "false",
            "auto-update" => s.auto_update = v != "false",
            "audio-keys" => s.audio_keys = KeyReact::from_key(v).unwrap_or_default(),
            "pad-battery" => s.pad_battery = BatteryLook::from_key(v).unwrap_or_default(),
            "pad-lights" => s.pad_lights = parse_lights(v),
            "pad-battery-brightness" => {
                if let Ok(b) = v.parse::<u8>() {
                    s.pad_battery_bright = b.max(1);
                }
            }
            "led-power" => {
                for (slot, n) in s.cal_power.iter_mut().zip(v.split_whitespace()) {
                    *slot = n.parse().unwrap_or(0);
                }
            }
            "audio-colors" => s.audio_colors = AudioColors::from_key(v).unwrap_or_default(),
            "audio-input" => {
                let (kind, name) = v.split_once(' ').unwrap_or((v, ""));
                s.audio_mic = kind == "mic";
                s.audio_device = name.trim().to_string();
            }
            // "audio=<look> <sensitivity 1..10> <shortcut on>", all three or nothing.
            "audio" => {
                let p: Vec<&str> = v.split_whitespace().collect();
                if let [look, sens, hotkey] = p[..] {
                    s.audio_look = AudioLook::from_key(look).unwrap_or_default();
                    s.audio_sensitivity = sens.parse::<u8>().unwrap_or(5).clamp(1, 10);
                    s.audio_hotkey = hotkey != "false";
                }
            }
            "autostart" => s.autostart = Some(v == "true"),
            // "app=N path": N is 1-based in the file, 0-based in `apps`; out-of-range slots are ignored.
            "app" => {
                if let Some((n, path)) = v.split_once(' ') {
                    if let Some(slot) = n.parse::<usize>().ok().and_then(|n| n.checked_sub(1)) {
                        if slot < APP_SLOTS {
                            s.apps[slot] = path.trim().to_string();
                        }
                    }
                }
            }
            "kb" => s.kb = parse_look(v).unwrap_or(s.kb),
            "module" => s.module = parse_look(v).unwrap_or(s.module),
            "brush" => {
                let p: Vec<u8> = v.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                if p.len() == 2 {
                    s.brush = (p[0], p[1]);
                }
            }
            "paint" => {
                let p: Vec<&str> = v.split_whitespace().collect();
                if p.len() == 4 {
                    // "paint=kb|module key hue sat".
                    let dev = if p[0] == "kb" { Dev::Keyboard } else { Dev::Module };
                    if let (Ok(i), Ok(h), Ok(sat)) = (p[1].parse(), p[2].parse(), p[3].parse()) {
                        s.paint.insert((dev, i), (h, sat));
                    }
                }
            }
            _ => {}
        }
    }
    s
}

/// The settings in `path` (keyboard.txt in White Rabbit's settings folder). When it doesn't exist
/// yet, the keyboard app's settings are copied in, so everything chosen there carries over.
///
/// Errors are never returned: a missing or unreadable file gives the defaults. Side effect: on
/// the first run with old settings, writes the new file straight away.
pub fn load(path: &Path) -> Saved {
    // The new file wins. Otherwise try the old app's files, newest name first.
    if let Ok(text) = std::fs::read_to_string(path) {
        return from_text(&text);
    }
    match old_paths().into_iter().find_map(|p| std::fs::read_to_string(p).ok()) {
        Some(text) => {
            let s = from_text(&text);
            save(path, &s);
            s
        }
        None => Saved::default(),
    }
}

/// Writes the settings to `path`, creating its folder if needed. Errors (disk full, no access)
/// are ignored: losing a settings change is not worth interrupting the user for.
pub fn save(path: &Path, s: &Saved) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, to_text(s));
}

/// The light show as one keyboard.txt value: "<idle> <press> <wipe> <count> h:s h:s h:s".
fn lights_text(l: &LightShow) -> String {
    let colors: Vec<String> = l.colors.iter().map(|(h, sat)| format!("{h}:{sat}")).collect();
    format!("{} {} {} {} {}", l.idle.key(), l.press.key(), l.wipe as u8, l.count, colors.join(" "))
}

/// Reads [`lights_text`]'s value; anything missing or unreadable keeps its default.
fn parse_lights(v: &str) -> LightShow {
    let mut l = LightShow::default();
    let w: Vec<&str> = v.split_whitespace().collect();
    if let Some(x) = w.first().and_then(|k| IdleShow::from_key(k)) {
        l.idle = x;
    }
    if let Some(x) = w.get(1).and_then(|k| PressLook::from_key(k)) {
        l.press = x;
    }
    if let Some(x) = w.get(2) {
        l.wipe = *x != "0";
    }
    if let Some(n) = w.get(3).and_then(|n| n.parse::<u8>().ok()) {
        l.count = n.clamp(1, 3);
    }
    for (slot, c) in l.colors.iter_mut().zip(w.iter().skip(4)) {
        if let Some((h, sat)) = c.split_once(':') {
            if let (Ok(h), Ok(sat)) = (h.parse(), sat.parse()) {
                *slot = (h, sat);
            }
        }
    }
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every field survives writing and reading back.
    #[test]
    fn settings_round_trip() {
        let mut s = Saved {
            setup: Setup { kb: KbType::BlackRgb, side: SideModule::Numpad, module_left: true, kb_slot: 1 },
            ..Default::default()
        };
        s.join = false;
        s.edit_module = true;
        s.paint_mode = PaintMode::Tint;
        s.kb.choice = Choice::Pc(LinkedEffect::Ripple);
        s.module.choice = Choice::PaintOnly;
        s.kb_types.push(("FRAKDEBZ0812".into(), KbType::BlackRgb));
        s.audio_look = AudioLook::BassRipples;
        s.audio_sensitivity = 8;
        s.audio_hotkey = false;
        s.audio_mic = true;
        s.audio_colors = AudioColors::One(170.0 / 255.0, 1.0);
        s.audio_keys = KeyReact::Ripple;
        s.pad_battery = BatteryLook::Shape;
        s.pad_battery_bright = 60;
        s.pad_lights = LightShow {
            idle: IdleShow::Sparkle,
            press: PressLook::Spark,
            wipe: false,
            colors: [(10, 20), (200, 255), (0, 0)],
            count: 2,
        };
        s.cal_power = [90, 40];
        s.audio_device = "Microphone (Realtek(R) Audio)".into();
        s.paint.insert((Dev::Keyboard, 30), (128, 255));
        s.paint.insert((Dev::Module, 3), (0, 0));
        s.apps[2] = r"C:\Program Files\Resolume Arena\Arena.exe".into();
        s.tray = false;
        s.autostart = Some(false);
        assert_eq!(from_text(&to_text(&s)), s);
    }

    /// Bad values and unknown lines are ignored; the old "follow" switch still reads.
    #[test]
    fn junk_falls_back_to_defaults() {
        let s = from_text("kb=b99 1 2 3 4\nside=?\nnonsense\nfollow=false\n");
        assert_eq!(s.kb, Saved::default().kb);
        assert_eq!(s.paint_mode, PaintMode::Steady);
        assert_eq!(s.setup.side, SideModule::Macropad);
    }
}
