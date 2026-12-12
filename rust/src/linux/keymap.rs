// The Go protocol uses USB HID Keyboard/Keypad usages. X11 uses the
// corresponding evdev keycode plus eight.
const X11: [i16; 232] = [
    -1, -1, -1, -1, 38, 56, 54, 40, 26, 41, 42, 43, 31, 44, 45, 46, 58, 57, 32, 33, 24, 27, 39, 28,
    30, 55, 25, 53, 29, 52, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 36, 9, 22, 23, 65, 20, 21, 34,
    35, 51, 94, 47, 48, 49, 59, 60, 61, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 95, 96, 107,
    78, 127, 118, 110, 112, 119, 115, 117, 114, 113, 116, 111, 77, 106, 63, 82, 86, 104, 87, 88,
    89, 83, 84, 85, 79, 80, 81, 90, 91, 94, 135, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 37, 50, 64, 133, 105, 62, 108, 134,
];

pub fn to_x11(hid: u16) -> Option<u8> {
    u8::try_from(*X11.get(usize::from(hid))?).ok()
}

pub fn from_x11(code: u32) -> Option<u16> {
    let code = i16::try_from(code).ok()?;
    // Both non-US usages map to KEY_102ND. The Go backend also captures it as 100.
    if code == 94 {
        return Some(100);
    }
    X11.iter()
        .position(|&key| key == code)
        .map(|usage| usage as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_both_shift_scan_codes_and_the_iso_key() {
        for (hid, code) in [(225, 50), (229, 62), (100, 94)] {
            assert_eq!(to_x11(hid), Some(code));
            assert_eq!(from_x11(u32::from(code)), Some(hid));
        }
        assert_eq!(from_x11(0), None);
    }
}
