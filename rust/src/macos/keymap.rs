// USB HID Keyboard/Keypad usages to macOS virtual key codes. Keep the
// physical mappings aligned with internal/input/keymap.go.
const MAC: [i16; 232] = [
    -1, -1, -1, -1, 0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9,
    13, 7, 16, 6, 18, 19, 20, 21, 23, 22, 26, 28, 25, 29, 36, 53, 51, 48, 49, 27, 24, 33, 30, 42,
    -1, 41, 39, 50, 43, 47, 44, 57, 122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, -1, -1,
    -1, 114, 115, 116, 117, 119, 121, 124, 123, 125, 126, 71, 75, 67, 78, 69, 76, 83, 84, 85, 86,
    87, 88, 89, 91, 92, 82, 65, 10, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 59, 56, 58, 55, 62, 60, 61, 54,
];

pub fn to_mac(hid: u16) -> Option<u16> {
    u16::try_from(*MAC.get(usize::from(hid))?).ok()
}

pub fn from_mac(code: u16) -> Option<u16> {
    let code = i16::try_from(code).ok()?;
    MAC.iter()
        .position(|&entry| entry == code)
        .map(|key| key as u16)
}

#[derive(Clone, Copy)]
pub struct Modifier {
    pub left: u16,
    pub right: u16,
    pub group: u64,
    pub left_bit: u64,
    pub right_bit: u64,
}

// Device and aggregate flags from IOKit/hidsystem/IOLLEvent.h.
pub const MODIFIERS: [Modifier; 4] = [
    Modifier {
        left: 56,
        right: 60,
        group: 1 << 17,
        left_bit: 0x02,
        right_bit: 0x04,
    },
    Modifier {
        left: 59,
        right: 62,
        group: 1 << 18,
        left_bit: 0x01,
        right_bit: 0x2000,
    },
    Modifier {
        left: 58,
        right: 61,
        group: 1 << 19,
        left_bit: 0x20,
        right_bit: 0x40,
    },
    Modifier {
        left: 55,
        right: 54,
        group: 1 << 20,
        left_bit: 0x08,
        right_bit: 0x10,
    },
];

pub fn modifier_down(code: u16, flags: u64, was_down: bool) -> Option<bool> {
    let modifier = MODIFIERS
        .iter()
        .find(|m| code == m.left || code == m.right)?;
    let sides = modifier.left_bit | modifier.right_bit;
    if flags & sides != 0 {
        let bit = if code == modifier.left {
            modifier.left_bit
        } else {
            modifier.right_bit
        };
        Some(flags & bit != 0)
    } else {
        Some(flags & modifier.group != 0 && !was_down)
    }
}

pub fn modifier_flags(held: &[bool; 256]) -> u64 {
    let mut flags = 0;
    for m in MODIFIERS {
        if held[usize::from(m.left)] {
            flags |= m.group | m.left_bit;
        }
        if held[usize::from(m.right)] {
            flags |= m.group | m.right_bit;
        }
    }
    flags
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_sides_round_trip_and_release_independently() {
        assert_eq!((from_mac(56), from_mac(60)), (Some(225), Some(229)));
        assert_eq!((to_mac(225), to_mac(229)), (Some(56), Some(60)));
        assert_eq!(from_mac(u16::MAX), None);
        let mut held = [false; 256];
        held[56] = true;
        held[60] = true;
        assert_eq!(modifier_flags(&held), (1 << 17) | 0x06);
        held[56] = false;
        let remaining = modifier_flags(&held);
        assert_eq!(modifier_down(56, remaining, true), Some(false));
        assert_eq!(modifier_down(60, remaining, false), Some(true));
        held[60] = false;
        assert_eq!(modifier_flags(&held), 0);
        assert_eq!(modifier_down(60, 0, true), Some(false));
    }
}
