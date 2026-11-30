//! Where each input module sits in the Framework 16's top row, worked out from USB.
//!
//! The top row has five connectors, left to right. A LED Matrix (or a spacer) takes one, the RGB
//! macropad or the numpad two, and the keyboard three. Every connector is its own USB port, so each
//! module shows up on the port of the connector it is plugged into. The ports sit on two USB hubs:
//! the left side of the deck on root port 4 (`1-4.x`), the right side on root port 3 (`1-3.x`), with
//! the hub ports counting up from left to right on each (measured on Callum's Framework 16,
//! 2026-11-30: keyboard on the left at `1-4.2`, LED panels at `1-3.2` and `1-3.3`; with the keyboard
//! in the middle, the led-matrix README's example has the panels at `1-4.2` and `1-3.3`). So sorting the modules by hub (4 before 3),
//! then port, gives their order across the deck, and from the order and the widths, the connector
//! each one starts at.
//!
//! Spacers have no USB, so a layout with a spacer is ambiguous on its own; [`SLOT_PORTS`] (hub port
//! per connector, measured on a real laptop) settles it when it knows the ports, and otherwise the
//! keyboard is taken to be in the middle.

/// What a module is, from its USB product id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Panel,
    Keyboard,
    Macropad,
    Numpad,
}

impl Kind {
    /// How many of the five connectors the module covers.
    pub fn width(self) -> usize {
        match self {
            Kind::Panel => 1,
            Kind::Macropad | Kind::Numpad => 2,
            Kind::Keyboard => 3,
        }
    }

    /// Framework's USB product ids (vendor 32AC): LED Matrix 0x20, keyboards (ANSI, ISO, JIS) 0x12, 0x18,
    /// 0x19, RGB macropad 0x13, numpad 0x14.
    pub fn from_pid(pid: u16) -> Option<Kind> {
        Some(match pid {
            0x0020 => Kind::Panel,
            0x0012 | 0x0018 | 0x0019 => Kind::Keyboard,
            0x0013 => Kind::Macropad,
            0x0014 => Kind::Numpad,
            _ => return None,
        })
    }
}

/// One module found on USB: what it is, a name to know it by (the COM port for a panel) and its USB
/// position (`1-3.2`, or `1-3.2:x.0` for a panel's serial interface).
#[derive(Debug, Clone, PartialEq)]
pub struct Module {
    pub kind: Kind,
    pub id: String,
    pub location: String,
}

/// Hub port of each top-row connector, left to right, once measured on a real laptop; empty until
/// then. With it, a module's connector is read straight off its port, so layouts with spacers come
/// out right too.
pub const SLOT_PORTS: &[(&str, usize)] = &[("1-4.2", 0), ("1-3.2", 3), ("1-3.3", 4)];

/// The deck's USB hubs, left to right.
const HUBS_LEFT_TO_RIGHT: [&str; 2] = ["1-4", "1-3"];

/// A module and the connector (0..=4, left to right) it starts at.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    pub module: Module,
    pub slot: usize,
}

/// The USB position without the interface part (`1-3.2:x.0` -> `1-3.2`).
fn position(location: &str) -> &str {
    location.split(':').next().unwrap_or(location)
}

/// A USB position as numbers to sort by: `1-3.2` -> [1, 3, 2]. Text that isn't a number sorts last.
fn sort_key(location: &str) -> (usize, Vec<u32>) {
    let pos = position(location);
    // The hub's place across the deck; an unknown hub sorts after the known ones.
    let hub = HUBS_LEFT_TO_RIGHT
        .iter()
        .position(|h| pos.strip_prefix(h).is_some_and(|rest| rest.starts_with('.')))
        .unwrap_or(HUBS_LEFT_TO_RIGHT.len());
    (hub, pos.split(['-', '.']).map(|p| p.parse().unwrap_or(u32::MAX)).collect())
}

/// The connector a position is known to be, from [`SLOT_PORTS`].
fn known_slot(location: &str, table: &[(&str, usize)]) -> Option<usize> {
    let pos = position(location);
    table.iter().find(|(p, _)| *p == pos).map(|(_, s)| *s)
}

/// Places the modules in the top row, left to right. Modules that are not in the top row (none are
/// today) or that don't fit are left out.
pub fn place(modules: &[Module]) -> Vec<Placed> {
    place_with(modules, SLOT_PORTS)
}

/// [`place`] with a given port table (the tests try both).
pub fn place_with(modules: &[Module], table: &[(&str, usize)]) -> Vec<Placed> {
    let mut sorted: Vec<&Module> = modules.iter().collect();
    sorted.sort_by(|a, b| sort_key(&a.location).cmp(&sort_key(&b.location)).then(a.id.cmp(&b.id)));
    // Every module's place known from the table: use it.
    let known: Vec<Option<usize>> = sorted.iter().map(|m| known_slot(&m.location, table)).collect();
    if !sorted.is_empty() && known.iter().all(Option::is_some) {
        return sorted.iter().zip(known).map(|(m, s)| Placed { module: (*m).clone(), slot: s.unwrap_or(0) }).collect();
    }
    let used: usize = sorted.iter().map(|m| m.kind.width()).sum();
    let free = 5usize.saturating_sub(used);
    // The free connectors hold spacers. Where they go isn't on USB: put them so the keyboard ends up as
    // close to the middle (connector 1) as the order allows.
    let kb_index = sorted.iter().position(|m| m.kind == Kind::Keyboard);
    let mut gaps_before = vec![0usize; sorted.len() + 1];
    if free > 0 {
        match kb_index {
            Some(k) => {
                let before: usize = sorted[..k].iter().map(|m| m.kind.width()).sum();
                // Spacers before the keyboard to bring it to connector 1, as far as the free ones allow.
                let lead = 1usize.saturating_sub(before).min(free);
                gaps_before[k] += lead;
                gaps_before[sorted.len()] += free - lead;
            }
            None => {
                // No keyboard found: just the panels; take the first one as far left.
                gaps_before[sorted.len()] += free;
            }
        }
    }
    let mut out = Vec::new();
    let mut slot = 0;
    for (i, m) in sorted.iter().enumerate() {
        slot += gaps_before[i];
        if slot + m.kind.width() > 5 {
            break;
        }
        out.push(Placed { module: (*m).clone(), slot });
        slot += m.kind.width();
    }
    out
}

/// The connectors' names for the Home list, by connector (0..=4).
pub fn slot_name(slot: usize) -> &'static str {
    match slot {
        0 => "far left",
        1 => "second from the left",
        2 => "middle",
        3 => "second from the right",
        _ => "far right",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(kind: Kind, id: &str, location: &str) -> Module {
        Module { kind, id: id.into(), location: location.into() }
    }

    fn slots(p: &[Placed]) -> Vec<(&str, usize)> {
        p.iter().map(|p| (p.module.id.as_str(), p.slot)).collect()
    }

    #[test]
    fn keyboard_in_the_middle_with_a_panel_each_side() {
        let found = [
            m(Kind::Keyboard, "kb", "1-3.3"),
            m(Kind::Panel, "COM5", "1-3.5:x.0"),
            m(Kind::Panel, "COM4", "1-3.1:x.0"),
        ];
        assert_eq!(slots(&place_with(&found, &[])), [("COM4", 0), ("kb", 1), ("COM5", 4)]);
    }

    #[test]
    fn both_panels_on_the_right_of_the_keyboard() {
        let found = [
            m(Kind::Panel, "COM4", "1-3.4:x.0"),
            m(Kind::Panel, "COM5", "1-3.5:x.0"),
            m(Kind::Keyboard, "kb", "1-3.1"),
        ];
        assert_eq!(slots(&place_with(&found, &[])), [("kb", 0), ("COM4", 3), ("COM5", 4)]);
    }

    #[test]
    fn both_panels_on_the_left_of_the_keyboard() {
        let found = [
            m(Kind::Panel, "COM4", "1-3.1:x.0"),
            m(Kind::Panel, "COM5", "1-3.2:x.0"),
            m(Kind::Keyboard, "kb", "1-3.3"),
        ];
        assert_eq!(slots(&place_with(&found, &[])), [("COM4", 0), ("COM5", 1), ("kb", 2)]);
    }

    #[test]
    fn macropad_on_either_side() {
        let left = [m(Kind::Macropad, "pad", "1-3.1"), m(Kind::Keyboard, "kb", "1-3.3")];
        assert_eq!(slots(&place_with(&left, &[])), [("pad", 0), ("kb", 2)]);
        let right = [m(Kind::Macropad, "pad", "1-3.4"), m(Kind::Keyboard, "kb", "1-3.1")];
        assert_eq!(slots(&place_with(&right, &[])), [("kb", 0), ("pad", 3)]);
    }

    #[test]
    fn numbers_sort_as_numbers_not_text() {
        let found =
            [m(Kind::Panel, "B", "1-3.10:x.0"), m(Kind::Panel, "A", "1-3.9:x.0"), m(Kind::Keyboard, "kb", "1-3.11")];
        assert_eq!(slots(&place_with(&found, &[])), [("A", 0), ("B", 1), ("kb", 2)]);
    }

    #[test]
    fn one_panel_and_a_spacer_keeps_the_keyboard_in_the_middle() {
        let found = [m(Kind::Panel, "COM4", "1-3.1:x.0"), m(Kind::Keyboard, "kb", "1-3.3")];
        assert_eq!(slots(&place_with(&found, &[])), [("COM4", 0), ("kb", 1)]);
        let found = [m(Kind::Keyboard, "kb", "1-3.3"), m(Kind::Panel, "COM4", "1-3.5:x.0")];
        assert_eq!(slots(&place_with(&found, &[])), [("kb", 1), ("COM4", 4)]);
    }

    #[test]
    fn a_measured_table_settles_spacers() {
        let table = [("1-3.1", 0), ("1-3.2", 1), ("1-3.3", 2), ("1-3.4", 3), ("1-3.5", 4)];
        // Spacer far left, panel next to it, keyboard on the right: order alone would say otherwise.
        let found = [m(Kind::Panel, "COM4", "1-3.2:x.0"), m(Kind::Keyboard, "kb", "1-3.3")];
        assert_eq!(slots(&place_with(&found, &table)), [("COM4", 1), ("kb", 2)]);
    }

    #[test]
    fn product_ids() {
        assert_eq!(Kind::from_pid(0x20), Some(Kind::Panel));
        assert_eq!(Kind::from_pid(0x13), Some(Kind::Macropad));
        assert_eq!(Kind::from_pid(0x18), Some(Kind::Keyboard));
        assert_eq!(Kind::from_pid(0x99), None);
    }

    /// Callum's laptop, 2026-11-30: keyboard on the left, both panels to its right.
    #[test]
    fn callums_laptop_keyboard_left_panels_right() {
        let found = [
            m(Kind::Panel, "COM5", "1-3.3:x.0"),
            m(Kind::Panel, "COM4", "1-3.2:x.0"),
            m(Kind::Keyboard, "kb", "1-4.2"),
        ];
        assert_eq!(slots(&place(&found)), [("kb", 0), ("COM4", 3), ("COM5", 4)]);
        // Without the table, the hub order alone gets it right too
        assert_eq!(slots(&place_with(&found, &[])), [("kb", 0), ("COM4", 3), ("COM5", 4)]);
    }

    /// The keyboard in the middle: the panels on the far left (left hub) and far right (right hub).
    #[test]
    fn keyboard_in_the_middle_across_both_hubs() {
        let found =
            [m(Kind::Panel, "R", "1-3.3:x.0"), m(Kind::Panel, "L", "1-4.2:x.0"), m(Kind::Keyboard, "kb", "1-4.3")];
        assert_eq!(slots(&place_with(&found, &[])), [("L", 0), ("kb", 1), ("R", 4)]);
    }
}
