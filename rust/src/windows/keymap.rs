// USB HID Keyboard/Keypad usages to Windows set-1 scan codes. Bit 8
// records the E0 prefix. Matches the existing Go protocol mapping.
const SCAN: [i16; 232] = [
    -1, -1, -1, -1, 30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20,
    22, 47, 17, 45, 21, 44, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 28, 1, 14, 15, 57, 12, 13, 26, 27, 43,
    86, 39, 40, 41, 51, 52, 53, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 87, 88, 311, 70, -1,
    338, 327, 329, 339, 335, 337, 333, 331, 336, 328, 69, 309, 55, 74, 78, 284, 79, 80, 81, 75, 76,
    77, 71, 72, 73, 82, 83, 86, 349, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 29, 42, 56, 347, 285, 54, 312, 348,
];

pub fn to_scan(hid: u16) -> Option<u16> {
    u16::try_from(*SCAN.get(usize::from(hid))?).ok()
}

pub fn from_scan(code: u16) -> Option<u16> {
    if code == 86 {
        return Some(100);
    }
    let code = i16::try_from(code).ok()?;
    SCAN.iter()
        .position(|&entry| entry == code)
        .map(|key| key as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_shift_and_extended_control_keys() {
        for (key, scan) in [(225, 42), (229, 54), (224, 29), (228, 0x11d), (100, 86)] {
            assert_eq!(to_scan(key), Some(scan));
            assert_eq!(from_scan(scan), Some(key));
        }
        assert_eq!(from_scan(u16::MAX), None);
    }
}
