//! Keys between the facade and X11: the portable `skydive::Key` (a virtual-key code) as an X
//! keysym, a character as the keysym that types it, and the server's keyboard map that turns a
//! keysym into a keycode. Plain tables, built and tested on every OS.

/// `NoSymbol`: an empty slot in the keyboard map.
pub const NO_SYMBOL: u32 = 0;
/// `Shift_L`, pressed for keysyms in a keycode's second column.
pub const SHIFT_L: u32 = 0xffe1;

/// The X keysym for a virtual-key code (`skydive::Key::vk`); `None` for codes with no X key.
///
/// Letters map to their lower-case keysym (the unshifted key, as a virtual key is), digits to
/// the digit, and the US punctuation keys (`VK_OEM_*`) to their unshifted character.
#[must_use]
pub const fn keysym(vk: u16) -> Option<u32> {
    let sym = match vk {
        0x08 => 0xff08,                             // BackSpace
        0x09 => 0xff09,                             // Tab
        0x0C => 0xff0b,                             // Clear
        0x0D => 0xff0d,                             // Return
        0x10 | 0xA0 => SHIFT_L,                     // Shift, left Shift
        0xA1 => 0xffe2,                             // Shift_R
        0x11 | 0xA2 => 0xffe3,                      // Control, left Control
        0xA3 => 0xffe4,                             // Control_R
        0x12 | 0xA4 => 0xffe9,                      // Alt, left Alt
        0xA5 => 0xffea,                             // Alt_R
        0x13 => 0xff13,                             // Pause
        0x14 => 0xffe5,                             // Caps_Lock
        0x1B => 0xff1b,                             // Escape
        0x20 => 0x0020,                             // space
        0x21 => 0xff55,                             // Prior (Page Up)
        0x22 => 0xff56,                             // Next (Page Down)
        0x23 => 0xff57,                             // End
        0x24 => 0xff50,                             // Home
        0x25 => 0xff51,                             // Left
        0x26 => 0xff52,                             // Up
        0x27 => 0xff53,                             // Right
        0x28 => 0xff54,                             // Down
        0x2C => 0xff61,                             // Print
        0x2D => 0xff63,                             // Insert
        0x2E => 0xffff,                             // Delete
        0x30..=0x39 => vk as u32,                   // 0-9
        0x41..=0x5A => vk as u32 + 0x20,            // a-z
        0x5B => 0xffeb,                             // Super_L
        0x5C => 0xffec,                             // Super_R
        0x5D => 0xff67,                             // Menu
        0x60..=0x69 => 0xffb0 + (vk as u32 - 0x60), // KP_0-KP_9
        0x6A => 0xffaa,                             // KP_Multiply
        0x6B => 0xffab,                             // KP_Add
        0x6C => 0xffac,                             // KP_Separator
        0x6D => 0xffad,                             // KP_Subtract
        0x6E => 0xffae,                             // KP_Decimal
        0x6F => 0xffaf,                             // KP_Divide
        0x70..=0x87 => 0xffbe + (vk as u32 - 0x70), // F1-F24
        0x90 => 0xff7f,                             // Num_Lock
        0x91 => 0xff14,                             // Scroll_Lock
        0xBA => 0x003b,                             // semicolon
        0xBB => 0x003d,                             // equal
        0xBC => 0x002c,                             // comma
        0xBD => 0x002d,                             // minus
        0xBE => 0x002e,                             // period
        0xBF => 0x002f,                             // slash
        0xC0 => 0x0060,                             // grave
        0xDB => 0x005b,                             // bracketleft
        0xDC => 0x005c,                             // backslash
        0xDD => 0x005d,                             // bracketright
        0xDE => 0x0027,                             // apostrophe
        _ => return None,
    };
    Some(sym)
}

/// The keysym that types `c`: Latin-1 characters are their own keysym, a tab is `Tab`, and
/// anything else is the Unicode keysym (`0x0100_0000` plus the code point).
#[must_use]
pub const fn char_keysym(c: char) -> u32 {
    match c {
        '\t' => 0xff09,
        ' '..='~' | '\u{a0}'..='\u{ff}' => c as u32,
        _ => 0x0100_0000 + c as u32,
    }
}

/// The server's keyboard map (`GetKeyboardMapping`): which keycode, with or without Shift, gives a
/// keysym, and a keycode with no symbols to borrow for one that no key gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    min_keycode: u8,
    per_keycode: usize,
    keysyms: Vec<u32>,
}

/// Where a keysym is on the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub keycode: u8,
    /// The keysym is in the keycode's second column: hold Shift for it.
    pub shift: bool,
}

impl Keymap {
    /// The map as the server sends it: `per_keycode` keysyms for each keycode from `min_keycode` on.
    #[must_use]
    pub fn new(min_keycode: u8, per_keycode: u8, keysyms: Vec<u32>) -> Keymap {
        Keymap { min_keycode, per_keycode: usize::from(per_keycode.max(1)), keysyms }
    }

    /// Keysyms per keycode.
    #[must_use]
    pub fn per_keycode(&self) -> u8 {
        u8::try_from(self.per_keycode).unwrap_or(u8::MAX)
    }

    fn rows(&self) -> impl Iterator<Item = (u8, &[u32])> {
        self.keysyms.chunks_exact(self.per_keycode).enumerate().map(|(i, row)| {
            let keycode = usize::from(self.min_keycode) + i;
            (u8::try_from(keycode).unwrap_or(u8::MAX), row)
        })
    }

    /// The first keycode that gives `keysym` unshifted, else the first that gives it with Shift.
    /// Only the first group's two columns count. A letter listed alone (`B`, no second column)
    /// stands for both cases, as X reads it: `b` unshifted and `B` with Shift.
    #[must_use]
    pub fn find(&self, keysym: u32) -> Option<Place> {
        if keysym == NO_SYMBOL {
            return None;
        }
        let columns = |row: &[u32]| {
            let (first, second) = (row.first().copied().unwrap_or(NO_SYMBOL), row.get(1).copied().unwrap_or(NO_SYMBOL));
            match (second, letter_cases(first)) {
                (NO_SYMBOL, Some(cases)) => cases,
                _ => (first, second),
            }
        };
        let unshifted = self.rows().find(|(_, row)| columns(row).0 == keysym);
        if let Some((keycode, _)) = unshifted {
            return Some(Place { keycode, shift: false });
        }
        self.rows().find(|(_, row)| columns(row).1 == keysym).map(|(keycode, _)| Place { keycode, shift: true })
    }

    /// The highest keycode with no symbols at all: one to borrow for a keysym no key gives.
    #[must_use]
    pub fn spare(&self) -> Option<u8> {
        self.rows().filter(|(_, row)| row.iter().all(|s| *s == NO_SYMBOL)).map(|(k, _)| k).last()
    }
}

/// A Latin letter keysym's lower and upper case.
fn letter_cases(keysym: u32) -> Option<(u32, u32)> {
    match keysym {
        0x41..=0x5a => Some((keysym + 0x20, keysym)),
        0x61..=0x7a => Some((keysym, keysym - 0x20)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skydive::Key;

    #[test]
    fn the_facades_keys_have_x_keysyms() {
        let cases = [
            (Key::BACKSPACE, 0xff08),
            (Key::TAB, 0xff09),
            (Key::ENTER, 0xff0d),
            (Key::SHIFT, 0xffe1),
            (Key::CONTROL, 0xffe3),
            (Key::ALT, 0xffe9),
            (Key::ESCAPE, 0xff1b),
            (Key::SPACE, 0x20),
            (Key::ARROW_LEFT, 0xff51),
            (Key::ARROW_UP, 0xff52),
            (Key::ARROW_RIGHT, 0xff53),
            (Key::ARROW_DOWN, 0xff54),
            (Key::DELETE, 0xffff),
        ];
        for (key, sym) in cases {
            assert_eq!(keysym(key.vk()), Some(sym), "{:#x}", key.vk());
        }
    }

    #[test]
    fn letters_digits_function_keys_and_the_numpad_map_in_order() {
        assert_eq!(Key::letter('A').and_then(|k| keysym(k.vk())), Some(u32::from(b'a')));
        assert_eq!(Key::letter('z').and_then(|k| keysym(k.vk())), Some(u32::from(b'z')));
        assert_eq!(Key::digit(0).and_then(|k| keysym(k.vk())), Some(u32::from(b'0')));
        assert_eq!(Key::digit(9).and_then(|k| keysym(k.vk())), Some(u32::from(b'9')));
        assert_eq!(keysym(0x70), Some(0xffbe)); // F1
        assert_eq!(keysym(0x7B), Some(0xffc9)); // F12
        assert_eq!(keysym(0x87), Some(0xffd5)); // F24
        assert_eq!(keysym(0x60), Some(0xffb0)); // KP_0
        assert_eq!(keysym(0x69), Some(0xffb9)); // KP_9
        assert_eq!(keysym(0xBD), Some(u32::from(b'-')));
    }

    #[test]
    fn codes_with_no_x_key_have_no_keysym() {
        for vk in [0x00, 0x01, 0x07, 0x3A, 0x40, 0x5F, 0x88, 0xFF, 0x1234] {
            assert_eq!(keysym(vk), None, "{vk:#x}");
        }
    }

    #[test]
    fn characters_become_latin1_or_unicode_keysyms() {
        assert_eq!(char_keysym('a'), 0x61);
        assert_eq!(char_keysym('~'), 0x7e);
        assert_eq!(char_keysym('é'), 0xe9);
        assert_eq!(char_keysym('\t'), 0xff09);
        assert_eq!(char_keysym('€'), 0x0100_20ac);
        assert_eq!(char_keysym('日'), 0x0100_65e5);
    }

    /// A small US-like map from keycode 8, two keysyms a keycode.
    fn us() -> Keymap {
        let rows: [[u32; 2]; 6] = [
            [0, 0],       // 8: nothing
            [0x61, 0x41], // 9: a A
            [0x31, 0x21], // 10: 1 !
            [SHIFT_L, 0], // 11: Shift_L
            [0x42, 0],    // 12: B alone: b, and B with Shift
            [0, 0],       // 13: nothing
        ];
        Keymap::new(8, 2, rows.concat())
    }

    #[test]
    fn a_keysym_is_found_unshifted_first_then_shifted() {
        let map = us();
        assert_eq!(map.find(0x61), Some(Place { keycode: 9, shift: false }));
        assert_eq!(map.find(0x41), Some(Place { keycode: 9, shift: true }));
        assert_eq!(map.find(0x21), Some(Place { keycode: 10, shift: true }));
        assert_eq!(map.find(SHIFT_L), Some(Place { keycode: 11, shift: false }));
        assert_eq!(map.find(0x62), Some(Place { keycode: 12, shift: false }));
        assert_eq!(map.find(0x42), Some(Place { keycode: 12, shift: true }));
        assert_eq!(map.find(0xe9), None);
        assert_eq!(map.find(NO_SYMBOL), None);
    }

    #[test]
    fn the_spare_keycode_is_the_last_empty_one() {
        assert_eq!(us().spare(), Some(13));
        assert_eq!(Keymap::new(8, 1, vec![0x61]).spare(), None);
        assert_eq!(us().per_keycode(), 2);
    }
}
