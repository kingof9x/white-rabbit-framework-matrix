//! Midi Fighter style light shows on the RGB macropad (Macropad page, "Light shows").
//!
//! Callum plays Resolume with the macropad like a DJ TechTools Midi Fighter Spectra, whose lights
//! play a rainbow while idle, throw sparks when a button is pressed and sweep a white wave across
//! when the bank changes. This is the macropad's version:
//!
//! * An idle show (Rainbow, Pulse, Sparkle, Rain) plays while no key is pressed. It dims to a
//!   quarter while you play and comes back over a second once you stop.
//! * A key-press effect (Light up, Spark, Ripple, Cross) on top, in one color or cycling through two
//!   or three picked colors (each press takes the next one).
//! * A white wipe across the pad when the layer changes (the Spectra's "bank change").
//!
//! The PC draws it, like the battery picture: the engine keeps the macropad in host mode, polls it
//! for key presses over the lighting (raw HID) interface and sends a frame about 30 times a second.
//! The MIDI notes the keys send go out on the macropad's separate MIDI interface as always, so
//! Resolume never notices the show.
//!
//! Everything here works on the macropad's 4 x 6 grid in key units (column, row; row 0 at the top).
//! Random-looking parts (sparkles, rain, spark directions) come from a small hash, so a frame only
//! depends on the time and the presses, and tests can check it.

use crate::battery;
use crate::builtin::qmk_hsv;
use crate::effects::{hsv_to_rgb, Rgb};
use crate::protocol::LedPoint;

/// What plays while no key is pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IdleShow {
    /// Dark until a key is pressed.
    #[default]
    Off,
    /// A slow rainbow flowing across the pad (the Spectra's sleep rainbow).
    Rainbow,
    /// The whole pad breathes in the first press color.
    Pulse,
    /// Random keys twinkle in soft colors.
    Sparkle,
    /// Green lights fall down the columns.
    Rain,
}

impl IdleShow {
    /// Every show, in the order the Macropad page lists them.
    pub const ALL: [IdleShow; 5] =
        [IdleShow::Off, IdleShow::Rainbow, IdleShow::Pulse, IdleShow::Sparkle, IdleShow::Rain];

    /// The word in keyboard.txt.
    pub fn key(self) -> &'static str {
        match self {
            IdleShow::Off => "off",
            IdleShow::Rainbow => "rainbow",
            IdleShow::Pulse => "pulse",
            IdleShow::Sparkle => "sparkle",
            IdleShow::Rain => "rain",
        }
    }

    /// Reads [`key`](Self::key)'s word.
    pub fn from_key(k: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|l| l.key() == k)
    }
}

/// How a key press shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PressLook {
    #[default]
    Off,
    /// The pressed key flashes and fades.
    LightUp,
    /// Sparks fly out from the key (the Spectra's Spark).
    Spark,
    /// A ring spreads out from the key.
    Ripple,
    /// The key's row and column flash.
    Cross,
}

impl PressLook {
    /// Every look, in the order the Macropad page lists them.
    pub const ALL: [PressLook; 5] =
        [PressLook::Off, PressLook::LightUp, PressLook::Spark, PressLook::Ripple, PressLook::Cross];

    /// The word in keyboard.txt.
    pub fn key(self) -> &'static str {
        match self {
            PressLook::Off => "off",
            PressLook::LightUp => "light",
            PressLook::Spark => "spark",
            PressLook::Ripple => "ripple",
            PressLook::Cross => "cross",
        }
    }

    /// Reads [`key`](Self::key)'s word.
    pub fn from_key(k: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|l| l.key() == k)
    }

    /// How long a press shows, in seconds (a spark's last spark leaves a little later).
    fn life(self) -> f32 {
        match self {
            PressLook::Off => 0.0,
            PressLook::LightUp => 0.6,
            PressLook::Spark => 0.65,
            PressLook::Ripple => 0.8,
            PressLook::Cross => 0.7,
        }
    }
}

/// The Macropad page's light show choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LightShow {
    pub idle: IdleShow,
    pub press: PressLook,
    /// A white wipe across the pad when the layer changes.
    pub wipe: bool,
    /// The press colors as (hue, saturation), QMK's 0..=255 scales (as the color pickers use). Only the first `count` are used.
    pub colors: [(u8, u8); 3],
    /// 1 = one color, 2 or 3 = each press takes the next color.
    pub count: u8,
}

/// Off, with cyan, pink and yellow ready to pick.
impl Default for LightShow {
    fn default() -> Self {
        Self {
            idle: IdleShow::Off,
            press: PressLook::Off,
            wipe: true,
            colors: [(134, 255), (230, 215), (36, 255)],
            count: 1,
        }
    }
}

impl LightShow {
    /// The show draws the macropad: an idle show or a press effect is chosen. The wipe alone doesn't
    /// count, since it needs a show to sweep across.
    pub fn is_on(&self) -> bool {
        self.idle != IdleShow::Off || self.press != PressLook::Off
    }

    /// The press colors in use, as RGB at full brightness.
    pub fn palette(&self) -> Vec<Rgb> {
        let n = self.count.clamp(1, 3) as usize;
        self.colors[..n].iter().map(|&(h, s)| qmk_hsv(h as i32, s as i32, 255)).collect()
    }
}

/// One key press being shown.
#[derive(Debug, Clone, Copy)]
struct Press {
    col: f32,
    row: f32,
    born: f32,
    color: Rgb,
    /// Picks the spark directions.
    seed: u32,
}

/// A running light show: the choices plus the presses and wipes still on screen.
#[derive(Debug, Clone)]
pub struct Lights {
    show: LightShow,
    presses: Vec<Press>,
    /// When each wipe started.
    wipes: Vec<f32>,
    /// When the last key was pressed (seconds on the show's clock).
    last_press: Option<f32>,
    /// Presses so far: picks the next color and each spark's directions.
    count: u32,
}

/// How long a wipe takes to cross the pad, in seconds.
const WIPE_LIFE: f32 = 0.8;
/// The idle show's brightness while you play (a quarter), and how long after the last press it
/// starts coming back.
const PLAYING_DIM: f32 = 0.25;
const PLAYING_HOLD: f32 = 1.5;
/// Sparks per press.
const SPARKS: u32 = 7;

impl Lights {
    pub fn new(show: LightShow) -> Self {
        Self { show, presses: Vec::new(), wipes: Vec::new(), last_press: None, count: 0 }
    }

    /// The choices in use.
    pub fn show(&self) -> LightShow {
        self.show
    }

    /// New choices; presses already on screen finish in their own colors.
    pub fn set(&mut self, show: LightShow) {
        self.show = show;
    }

    /// A key was pressed at (`col`, `row`) at time `t`.
    pub fn press(&mut self, col: f32, row: f32, t: f32) {
        self.last_press = Some(t);
        if self.show.press == PressLook::Off {
            return;
        }
        let pal = self.show.palette();
        let color = pal[self.count as usize % pal.len()];
        self.presses.push(Press { col, row, born: t, color, seed: self.count.wrapping_mul(2_654_435_761) });
        self.count = self.count.wrapping_add(1);
    }

    /// The layer changed at time `t`.
    pub fn wipe(&mut self, t: f32) {
        if self.show.wipe {
            self.wipes.push(t);
        }
    }

    /// One color per LED (in the order of `leds`) at time `t` (seconds, from one steady clock).
    pub fn render(&mut self, leds: &[LedPoint], t: f32) -> Vec<Rgb> {
        let life = self.show.press.life();
        self.presses.retain(|p| t - p.born < life);
        self.wipes.retain(|&w| t - w < WIPE_LIFE);
        let cells = battery::grid(leds);
        let rows = cells.iter().map(|c| c.1).max().map_or(1, |r| r + 1);
        let cols = cells.iter().map(|c| c.0).max().map_or(1, |c| c + 1);
        let dim = self.idle_level(t);
        cells
            .iter()
            .map(|&(c, r)| {
                let (c, r) = (c as f32, r as f32);
                let base = idle_color(self.show, c, r, rows as f32, t).map(|v| (v as f32 * dim).round() as u8);
                let mut out = base;
                for p in &self.presses {
                    let w = press_weight(self.show.press, p, c, r, t);
                    if w > 0.0 {
                        out = lighten(out, p.color, w);
                    }
                }
                for &w0 in &self.wipes {
                    let w = wipe_weight(c, cols as f32, t - w0);
                    if w > 0.0 {
                        out = lighten(out, [255, 255, 255], w);
                    }
                }
                out
            })
            .collect()
    }

    /// The idle show's brightness: full when nobody plays, a quarter while you play.
    fn idle_level(&self, t: f32) -> f32 {
        match self.last_press {
            None => 1.0,
            Some(last) => {
                let since = t - last;
                if since < PLAYING_HOLD {
                    PLAYING_DIM
                } else {
                    (PLAYING_DIM + (since - PLAYING_HOLD) * (1.0 - PLAYING_DIM)).min(1.0)
                }
            }
        }
    }
}

/// Blends `c` towards `to` by `w` (0..1), never darkening a channel.
fn lighten(c: Rgb, to: Rgb, w: f32) -> Rgb {
    let w = w.clamp(0.0, 1.0);
    let mut out = c;
    for k in 0..3 {
        let v = c[k] as f32 + (to[k] as f32 - c[k] as f32) * w;
        out[k] = c[k].max(v.round().clamp(0.0, 255.0) as u8);
    }
    out
}

/// A number in 0..1 from two whole numbers: the same pair always gives the same number.
fn hash(a: u32, b: u32) -> f32 {
    let mut x = a.wrapping_mul(0x9E37_79B9) ^ b.wrapping_mul(0x85EB_CA6B) ^ 0x2545_F491;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    x = x.wrapping_mul(0x297A_2D39);
    x ^= x >> 15;
    (x >> 8) as f32 / (1u32 << 24) as f32
}

/// The idle show's color at cell (`c`, `r`) at time `t`, at full brightness.
fn idle_color(show: LightShow, c: f32, r: f32, rows: f32, t: f32) -> Rgb {
    match show.idle {
        IdleShow::Off => [0, 0, 0],
        // A full trip round the colors takes about 7 seconds; neighbouring keys are a little apart
        IdleShow::Rainbow => hsv_to_rgb(t * 0.15 + (c + r) * 0.07, 1.0, 0.9),
        // One breath every 2 seconds, never quite dark
        IdleShow::Pulse => {
            let (h, s) = show.colors[0];
            let v = 0.15 + 0.85 * (0.5 - 0.5 * (std::f32::consts::TAU * t / 2.0).cos());
            qmk_hsv(h as i32, s as i32, (v * 255.0).round() as i32)
        }
        // Each key gets a turn every 2.4 seconds (staggered), and twinkles in about a third of them
        IdleShow::Sparkle => {
            let cell = (r as u32) * 8 + c as u32;
            let period = 2.4;
            let shifted = t + hash(cell, 7) * period;
            let slot = (shifted / period).floor();
            let age = shifted - slot * period;
            let back = hsv_to_rgb(0.62, 1.0, 0.12);
            if hash(cell, slot as u32) < 0.35 && age < 0.8 {
                let w = (std::f32::consts::PI * age / 0.8).sin();
                lighten(back, hsv_to_rgb(hash(cell, slot as u32 + 999), 0.6, 1.0), w)
            } else {
                back
            }
        }
        // One drop per column at a time, each column at its own speed, with a fading tail
        IdleShow::Rain => {
            let col = c as u32;
            let speed = 3.0 + 2.0 * hash(col, 1);
            let span = rows + 4.0;
            let head = (t * speed + hash(col, 2) * span) % span - 1.0;
            let d = head - r;
            let back = hsv_to_rgb(0.33, 1.0, 0.04);
            if (0.0..3.0).contains(&d) {
                // The head is pale, the tail deep green
                lighten(back, hsv_to_rgb(0.33, if d > 0.6 { 1.0 } else { 0.2 }, 1.0 - d / 3.0), 1.0)
            } else {
                back
            }
        }
    }
}

/// How strongly press `p` shows at cell (`c`, `r`) at time `t` (0..1).
fn press_weight(look: PressLook, p: &Press, c: f32, r: f32, t: f32) -> f32 {
    let age = t - p.born;
    if age < 0.0 || age >= look.life() {
        return 0.0;
    }
    let d = ((c - p.col).powi(2) + (r - p.row).powi(2)).sqrt();
    match look {
        PressLook::Off => 0.0,
        PressLook::LightUp => {
            if d < 0.1 {
                1.0 - age / 0.6
            } else {
                0.0
            }
        }
        // A ring growing at 5.5 keys a second, about a key wide
        PressLook::Ripple => (1.0 - (d - age * 5.5).abs() / 0.8).max(0.0) * (1.0 - age / 0.8),
        // The key flashes, and seven sparks fly off in their own directions at 5..9 keys a second
        PressLook::Spark => {
            let mut w: f32 = if d < 0.1 && age < 0.25 { 1.0 - age / 0.25 } else { 0.0 };
            for i in 0..SPARKS {
                let ang = hash(p.seed, i * 3) * std::f32::consts::TAU;
                let speed = 5.0 + 4.0 * hash(p.seed, i * 3 + 1);
                let a = age - 0.1 * hash(p.seed, i * 3 + 2);
                if (0.0..0.5).contains(&a) {
                    let (x, y) = (p.col + ang.cos() * speed * a, p.row + ang.sin() * speed * a);
                    let dd = ((c - x).powi(2) + (r - y).powi(2)).sqrt();
                    if dd < 0.75 {
                        w = w.max((1.0 - dd / 0.75) * (1.0 - a / 0.5));
                    }
                }
            }
            w
        }
        // The key's row and column, fading with distance from the key
        PressLook::Cross => {
            if (c - p.col).abs() < 0.1 || (r - p.row).abs() < 0.1 {
                let far = (c - p.col).abs() + (r - p.row).abs();
                (1.0 - age / 0.7) * if d < 0.1 { 1.0 } else { (1.0 - far / 4.0).max(0.0) }
            } else {
                0.0
            }
        }
    }
}

/// How strongly a wipe `age` seconds old shows in column `c` of `cols`: a white band sweeping left
/// to right.
fn wipe_weight(c: f32, cols: f32, age: f32) -> f32 {
    if !(0.0..WIPE_LIFE).contains(&age) {
        return 0.0;
    }
    let x = age / WIPE_LIFE * (cols + 2.0) - 1.0;
    (1.0 - (c - x).abs() / 1.2).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The macropad's 24 LEDs, 4 columns by 6 rows, like the real one reports them.
    fn pad() -> Vec<LedPoint> {
        (0..6u8).flat_map(|r| (0..4u8).map(move |c| LedPoint { x: 28 + c * 56, y: 5 + r * 11, flags: 4 })).collect()
    }

    fn on(idle: IdleShow, press: PressLook) -> LightShow {
        LightShow { idle, press, ..Default::default() }
    }

    fn total(c: Rgb) -> u32 {
        c.iter().map(|&v| v as u32).sum()
    }

    #[test]
    fn words_round_trip() {
        for s in IdleShow::ALL {
            assert_eq!(IdleShow::from_key(s.key()), Some(s));
        }
        for p in PressLook::ALL {
            assert_eq!(PressLook::from_key(p.key()), Some(p));
        }
        assert_eq!(IdleShow::from_key("disco"), None);
    }

    #[test]
    fn only_a_show_or_press_effect_turns_it_on() {
        assert!(!LightShow::default().is_on());
        assert!(!LightShow { wipe: true, ..Default::default() }.is_on());
        assert!(on(IdleShow::Rain, PressLook::Off).is_on());
        assert!(on(IdleShow::Off, PressLook::Spark).is_on());
    }

    /// Every idle show lights the pad (Off stays dark), and Rainbow changes over time.
    #[test]
    fn idle_shows_draw_something() {
        let leds = pad();
        for idle in IdleShow::ALL {
            let mut l = Lights::new(on(idle, PressLook::Off));
            let frame = l.render(&leds, 1.3);
            assert_eq!(frame.len(), 24);
            let lit = frame.iter().any(|&c| total(c) > 0);
            assert_eq!(lit, idle != IdleShow::Off, "{idle:?}");
        }
        let mut l = Lights::new(on(IdleShow::Rainbow, PressLook::Off));
        assert_ne!(l.render(&leds, 0.0), l.render(&leds, 2.0));
    }

    /// Every press effect lights the pressed key at once, and is gone a second later.
    #[test]
    fn presses_light_the_key_then_fade() {
        let leds = pad();
        for press in PressLook::ALL.into_iter().skip(1) {
            let mut l = Lights::new(on(IdleShow::Off, press));
            l.press(1.0, 2.0, 5.0);
            let frame = l.render(&leds, 5.02);
            // LED 9 is column 1, row 2
            assert!(total(frame[9]) > 300, "{press:?} lights the key: {:?}", frame[9]);
            let later = l.render(&leds, 6.1);
            assert!(later.iter().all(|&c| total(c) == 0), "{press:?} is gone");
        }
    }

    /// One color: every press in it. Three colors: each press takes the next one.
    #[test]
    fn presses_cycle_through_the_picked_colors() {
        let leds = pad();
        let show = LightShow { press: PressLook::LightUp, count: 3, ..Default::default() };
        let pal = show.palette();
        assert_eq!(pal.len(), 3);
        let mut l = Lights::new(show);
        let keys = [(0.0, 0.0), (1.0, 0.0), (2.0, 0.0), (3.0, 0.0)];
        for (i, &(c, r)) in keys.iter().enumerate() {
            l.press(c, r, 1.0 + i as f32 * 0.001);
        }
        let frame = l.render(&leds, 1.004);
        // Fresh presses show (almost) their own color
        let near = |a: Rgb, b: Rgb| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 2);
        assert!(near(frame[0], pal[0]), "{:?} vs {:?}", frame[0], pal[0]);
        assert!(near(frame[1], pal[1]));
        assert!(near(frame[2], pal[2]));
        assert!(near(frame[3], pal[0]), "the fourth press starts again");

        let one = LightShow { press: PressLook::LightUp, count: 1, ..Default::default() };
        let mut l = Lights::new(one);
        l.press(0.0, 0.0, 1.0);
        l.press(1.0, 0.0, 1.0);
        let frame = l.render(&leds, 1.0);
        assert_eq!(frame[0], frame[1]);
    }

    /// The idle show dims while you play and comes back once you stop.
    #[test]
    fn the_idle_show_dims_while_playing() {
        let leds = pad();
        let mut l = Lights::new(on(IdleShow::Pulse, PressLook::Off));
        // Pulse is brightest at t = 1 (every 2 s)
        let before = l.render(&leds, 1.0);
        l.press(0.0, 0.0, 2.5);
        let playing = l.render(&leds, 3.0);
        let after = l.render(&leds, 5.0);
        assert!(total(playing[23]) * 3 < total(before[23]), "{:?} vs {:?}", playing[23], before[23]);
        assert_eq!(after[23], before[23]);
    }

    /// A layer change sweeps white from the left edge to the right; turned off, it doesn't.
    #[test]
    fn the_wipe_crosses_left_to_right() {
        let leds = pad();
        let mut l = Lights::new(on(IdleShow::Off, PressLook::LightUp));
        l.wipe(0.0);
        let early = l.render(&leds, 0.15);
        let late = l.render(&leds, 0.6);
        assert!(total(early[0]) > total(early[3]));
        assert!(total(late[3]) > total(late[0]));
        assert!(l.render(&leds, 1.0).iter().all(|&c| total(c) == 0));

        let mut l = Lights::new(LightShow { wipe: false, ..on(IdleShow::Off, PressLook::LightUp) });
        l.wipe(0.0);
        assert!(l.render(&leds, 0.15).iter().all(|&c| total(c) == 0));
    }
}
