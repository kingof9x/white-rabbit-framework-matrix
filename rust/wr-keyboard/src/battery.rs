//! The laptop's battery charge on the RGB macropad (Macropad page, "Battery charge").
//!
//! The PC draws it: the engine keeps the macropad in host mode and sends it a frame about ten times
//! a second (see `Engine::render_battery`), while the keyboard carries on with its own lighting.
//! Three looks, all lit from the bottom up:
//!
//! * Fill up: one key per 4% (24 keys), filling row by row from the bottom left.
//! * Bar graph: six rows of four, about 17% each; the top lit row fades out as it drains.
//! * Battery shape: the pad is drawn as a battery (the two outer top keys stay dark, the middle two
//!   are its tip). The empty part stays a very dim green so the outline is always there, and the
//!   charge drains from the top down.
//!
//! Colors: Fill up and Bar graph are solid bright green, the battery shape's green gets a little
//! darker as it drains. All three turn yellow at 30%, orange at 20% and red at 10%. While charging,
//! the next key or row pulses; the battery shape blinks below 10% on battery.

use crate::effects::Rgb;
use crate::protocol::LedPoint;

/// Which battery look the macropad shows, or none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BatteryLook {
    /// The macropad shows its normal lighting.
    #[default]
    Off,
    FillUp,
    BarGraph,
    Shape,
}

impl BatteryLook {
    pub const ALL: [BatteryLook; 4] =
        [BatteryLook::Off, BatteryLook::FillUp, BatteryLook::BarGraph, BatteryLook::Shape];

    /// The word in keyboard.txt.
    pub fn key(self) -> &'static str {
        match self {
            BatteryLook::Off => "off",
            BatteryLook::FillUp => "fill",
            BatteryLook::BarGraph => "bars",
            BatteryLook::Shape => "shape",
        }
    }

    /// Reads [`key`](Self::key)'s word.
    pub fn from_key(k: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|l| l.key() == k)
    }
}

/// What the battery says: charge 0..=100 and whether it is charging.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Charge {
    pub percent: u8,
    pub charging: bool,
}

/// Pure green, the same green the keyboard shows (the audio show's level-meter green). An earlier
/// [40, 255, 40] mixed in red and blue, which on the LEDs looked a washed-out mint.
const GREEN: Rgb = [0, 255, 0];
const YELLOW: Rgb = [255, 215, 0];
const ORANGE: Rgb = [255, 120, 0];
const RED: Rgb = [255, 30, 20];
/// The battery shape's empty part: very dim green, so the outline stays visible.
const EMPTY: Rgb = [0, 48, 0];
const OFF: Rgb = [0, 0, 0];

/// Yellow at 30% and below, orange at 20%, red at 10%; `green` above that.
fn warning(percent: u8, green: Rgb) -> Rgb {
    match percent {
        0..=10 => RED,
        11..=20 => ORANGE,
        21..=30 => YELLOW,
        _ => green,
    }
}

/// `c` at brightness `k` (0..1).
fn dim(c: Rgb, k: f32) -> Rgb {
    let k = k.clamp(0.0, 1.0);
    c.map(|v| (v as f32 * k).round() as u8)
}

/// From `a` towards `b` by `f` (0..1).
fn mix(a: Rgb, b: Rgb, f: f32) -> Rgb {
    let f = f.clamp(0.0, 1.0);
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * f).round() as u8)
}

/// The charging pulse, 0.25..1, about once a second.
fn pulse(t: f32) -> f32 {
    0.25 + 0.75 * (t * 3.0).sin().abs()
}

/// Each LED's (column, row) on the macropad's 4 x 6 grid, row 0 at the top, worked out from the LED
/// positions the macropad reports (each distinct x is a column, each distinct y a row).
pub fn grid(leds: &[LedPoint]) -> Vec<(usize, usize)> {
    let mut xs: Vec<u8> = leds.iter().map(|l| l.x).collect();
    let mut ys: Vec<u8> = leds.iter().map(|l| l.y).collect();
    xs.sort_unstable();
    xs.dedup();
    ys.sort_unstable();
    ys.dedup();
    leds.iter().map(|l| (xs.binary_search(&l.x).unwrap_or(0), ys.binary_search(&l.y).unwrap_or(0))).collect()
}

/// One color per macropad LED (in the order of `leds`) for this look, charge and time `t` (seconds).
/// `Off` gives black everywhere (the caller doesn't draw then).
pub fn render(look: BatteryLook, leds: &[LedPoint], charge: Charge, t: f32) -> Vec<Rgb> {
    let cells = grid(leds);
    let cols = cells.iter().map(|c| c.0 + 1).max().unwrap_or(1);
    let rows = cells.iter().map(|c| c.1 + 1).max().unwrap_or(1);
    let p = charge.percent.min(100) as f32 / 100.0;
    let ch = charge.charging;
    cells
        .iter()
        .map(|&(col, row)| {
            // Counted from the bottom row up
            let up = rows - 1 - row;
            match look {
                BatteryLook::Off => OFF,
                BatteryLook::FillUp => {
                    let c = warning(charge.percent, GREEN);
                    let n = up * cols + col;
                    let lit = (p * (rows * cols) as f32) as usize;
                    // The first key stays lit down to 0%, so the pad never looks switched off.
                    if n < lit || n == 0 {
                        c
                    } else if n == lit && ch {
                        dim(c, 0.5 + 0.5 * (t * 6.0).sin().abs())
                    } else {
                        OFF
                    }
                }
                BatteryLook::BarGraph => {
                    let c = warning(charge.percent, GREEN);
                    let lit = p * rows as f32;
                    let full = lit as usize;
                    if up < full {
                        c
                    } else if up == full {
                        let mut f = lit - full as f32;
                        if up == 0 {
                            f = f.max(0.6);
                        }
                        if ch {
                            f = 0.3 + 0.6 * (t * 4.0).sin().abs();
                        }
                        if f > 0.05 {
                            dim(c, f)
                        } else {
                            OFF
                        }
                    } else {
                        OFF
                    }
                }
                BatteryLook::Shape => {
                    // The two outer keys of the top row are not part of the battery.
                    if row == 0 && (col == 0 || col == cols - 1) {
                        return OFF;
                    }
                    // Green, a little darker as it drains (100% bright, 30% about 70%)
                    let k = 0.7 + 0.3 * ((p - 0.3) / 0.7).clamp(0.0, 1.0);
                    let c = warning(charge.percent, dim(GREEN, k));
                    // Below 10% on battery the charged part blinks.
                    let blink = if !ch && charge.percent <= 10 && (t * 8.0).sin() < 0.0 { 0.25 } else { 1.0 };
                    let lit = p * rows as f32;
                    let full = lit as usize;
                    let mut f = if up < full {
                        1.0
                    } else if up == full {
                        let part = lit - full as f32;
                        if up == 0 {
                            part.max(0.6)
                        } else {
                            part
                        }
                    } else {
                        0.0
                    };
                    if ch && up == full {
                        f = f.max(pulse(t));
                    }
                    if f > 0.0 {
                        mix(EMPTY, c, f * blink)
                    } else {
                        EMPTY
                    }
                }
            }
        })
        .collect()
}

/// The picture at `bright` (1..=255) on the LEDs, whatever the macropad's own brightness is.
///
/// The macropad dims every frame the PC sends twice: by its brightness `val` (Lighting page) and by
/// its LED calibration gains (where the "LED power" slider dims evenly). So each color is scaled up
/// by both first. Only the strongest gain counts, so the red/green/blue balance stays as calibrated.
/// A color that would go past 255 is capped as a whole, keeping its hue.
pub fn at_brightness(colors: &[Rgb], bright: u8, val: u8, gains: Option<[u8; 3]>) -> Vec<Rgb> {
    let gain = gains.map(|g| g.into_iter().max().unwrap_or(255)).unwrap_or(255).max(1) as f32;
    let k = (bright.max(1) as f32 / 255.0) * (255.0 / val.max(1) as f32) * (255.0 / gain);
    colors
        .iter()
        .map(|c| {
            let top = c.iter().copied().max().unwrap_or(0) as f32 * k;
            let k = if top > 255.0 { 255.0 / c.iter().copied().max().unwrap_or(1) as f32 } else { k };
            c.map(|v| (v as f32 * k).round().min(255.0) as u8)
        })
        .collect()
}

/// The battery right now; None on a PC without a battery or when Windows can't say.
#[cfg(windows)]
pub fn read() -> Option<Charge> {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    // SAFETY: GetSystemPowerStatus only fills in the struct we pass; zeroed is a valid start value.
    let s = unsafe {
        let mut s: SYSTEM_POWER_STATUS = std::mem::zeroed();
        if GetSystemPowerStatus(&mut s) == 0 {
            return None;
        }
        s
    };
    // 128: no battery; 255: unknown charge
    if s.BatteryFlag & 128 != 0 || s.BatteryLifePercent > 100 {
        return None;
    }
    Some(Charge { percent: s.BatteryLifePercent, charging: s.ACLineStatus == 1 && s.BatteryLifePercent < 100 })
}

/// No battery reading outside Windows.
#[cfg(not(windows))]
pub fn read() -> Option<Charge> {
    None
}

/// A made-up battery for `--demo` and the tests: drains from 100% to 5% over a minute, then charges
/// back up over 20 seconds.
pub fn demo(t: f32) -> Charge {
    let c = t % 80.0;
    if c < 60.0 {
        Charge { percent: (100.0 - 95.0 * c / 60.0).round() as u8, charging: false }
    } else {
        Charge { percent: (5.0 + 95.0 * (c - 60.0) / 20.0).round() as u8, charging: true }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{firmware_leds, MACROPAD_LEDS};

    fn leds() -> Vec<LedPoint> {
        firmware_leds(&MACROPAD_LEDS)
    }

    /// Colors on the 4 x 6 grid, row 0 at the top.
    fn on_grid(look: BatteryLook, percent: u8, charging: bool) -> [[Rgb; 4]; 6] {
        let l = leds();
        let colors = render(look, &l, Charge { percent, charging }, 0.0);
        let mut g = [[OFF; 4]; 6];
        for (c, (col, row)) in colors.iter().zip(grid(&l)) {
            g[row][col] = *c;
        }
        g
    }

    fn lit(g: &[[Rgb; 4]; 6]) -> usize {
        g.iter().flatten().filter(|c| **c != OFF).count()
    }

    #[test]
    fn the_macropad_is_four_wide_and_six_tall() {
        let cells = grid(&leds());
        assert_eq!(cells.iter().map(|c| c.0).max(), Some(3));
        assert_eq!(cells.iter().map(|c| c.1).max(), Some(5));
        let mut seen = cells.clone();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 24, "every LED has its own key");
    }

    #[test]
    fn colors_change_at_30_20_and_10_percent() {
        assert_eq!(warning(31, GREEN), GREEN);
        assert_eq!(warning(30, GREEN), YELLOW);
        assert_eq!(warning(21, GREEN), YELLOW);
        assert_eq!(warning(20, GREEN), ORANGE);
        assert_eq!(warning(11, GREEN), ORANGE);
        assert_eq!(warning(10, GREEN), RED);
        assert_eq!(warning(0, GREEN), RED);
    }

    #[test]
    fn brightness_is_independent_of_the_lighting_sliders() {
        // Full brightness, no dimming on the device: unchanged.
        assert_eq!(at_brightness(&[GREEN], 255, 255, None), vec![GREEN]);
        // Half brightness asked: half the green.
        assert_eq!(at_brightness(&[GREEN], 128, 255, Some([255; 3])), vec![[0, 128, 0]]);
        // The device's brightness at half doubles what is sent, so the LEDs end up the same.
        assert_eq!(at_brightness(&[GREEN], 64, 128, None), vec![[0, 128, 0]]);
        // LED power dimmed to half through the gains: doubled too; the color balance is kept.
        assert_eq!(at_brightness(&[[0, 100, 0]], 255, 255, Some([128, 128, 120])), vec![[0, 199, 0]]);
        // Can't go past full: capped, keeping the hue.
        assert_eq!(at_brightness(&[[255, 30, 20]], 255, 64, None), vec![[255, 30, 20]]);
    }

    #[test]
    fn fill_up_lights_one_key_per_four_percent_from_the_bottom() {
        let g = on_grid(BatteryLook::FillUp, 100, false);
        assert_eq!(lit(&g), 24);
        assert!(g.iter().flatten().all(|c| *c == GREEN));
        let g = on_grid(BatteryLook::FillUp, 50, false);
        assert_eq!(lit(&g), 12);
        assert_eq!(g[5], [GREEN; 4], "the bottom row fills first");
        assert_eq!(g[0], [OFF; 4]);
        // Solid green right down to 31%, not a sliding color
        assert!(on_grid(BatteryLook::FillUp, 31, false).iter().flatten().all(|c| *c == GREEN || *c == OFF));
        assert_eq!(on_grid(BatteryLook::FillUp, 1, false)[5][0], RED, "one key stays lit when nearly empty");
    }

    #[test]
    fn bar_graph_is_one_solid_color() {
        let g = on_grid(BatteryLook::BarGraph, 100, false);
        assert!(g.iter().flatten().all(|c| *c == GREEN));
        let g = on_grid(BatteryLook::BarGraph, 50, false);
        assert_eq!(g[5], [GREEN; 4]);
        assert_eq!(g[3], [GREEN; 4]);
        assert_eq!(g[0], [OFF; 4]);
        let g = on_grid(BatteryLook::BarGraph, 25, false);
        assert_eq!(g[5], [YELLOW; 4]);
        let g = on_grid(BatteryLook::BarGraph, 8, false);
        assert!(g[5].iter().all(|c| c[0] > 100 && c[1] < 40), "the last row stays visibly red: {:?}", g[5]);
    }

    #[test]
    fn the_battery_shape_keeps_its_outline_as_it_drains() {
        for percent in [100, 60, 28, 17, 8, 0] {
            let g = on_grid(BatteryLook::Shape, percent, false);
            assert_eq!(g[0][0], OFF, "{percent}%: top left is not part of the battery");
            assert_eq!(g[0][3], OFF, "{percent}%: top right is not part of the battery");
            assert_eq!(lit(&g), 22, "{percent}%: the whole battery outline is lit");
        }
        // Full: bright green everywhere, tip included
        let g = on_grid(BatteryLook::Shape, 100, false);
        assert_eq!(g[0][1], GREEN);
        assert_eq!(g[5][2], GREEN);
        // Half: the top is the dim empty green, the bottom is charged
        let g = on_grid(BatteryLook::Shape, 50, false);
        assert_eq!(g[0][1], EMPTY);
        assert_eq!(g[1][0], EMPTY);
        assert!(g[5][0][1] > 150, "{:?}", g[5][0]);
        // Draining green is darker than full green
        assert!(g[5][0][1] < GREEN[1]);
        // Low: orange at the bottom, dim green above
        let g = on_grid(BatteryLook::Shape, 17, false);
        assert_eq!(g[5][0], ORANGE);
        assert_eq!(g[2][0], EMPTY);
    }

    #[test]
    fn charging_pulses_the_next_row() {
        let l = leds();
        let at = |t| render(BatteryLook::BarGraph, &l, Charge { percent: 40, charging: true }, t);
        assert_ne!(at(0.0), at(0.3), "the row being filled changes over time");
    }

    #[test]
    fn keys_round_trip() {
        for l in BatteryLook::ALL {
            assert_eq!(BatteryLook::from_key(l.key()), Some(l));
        }
        assert_eq!(BatteryLook::from_key("nonsense"), None);
    }

    #[test]
    fn the_demo_battery_drains_then_charges() {
        assert_eq!(demo(0.0), Charge { percent: 100, charging: false });
        assert!(demo(30.0).percent < 60);
        assert!(demo(70.0).charging);
    }
}
