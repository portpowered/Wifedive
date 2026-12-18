//! Key names, as `computer-use/press-key` takes them (`"ctrl+a"`,
//! `"Backspace"`), mapped to Windows virtual-key codes. Plain data: it
//! compiles and is tested on every system.

/// A Windows virtual-key code and whether it is an extended key (sent with
/// `KEYEVENTF_EXTENDEDKEY`, such as the arrows next to the main keys).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub vk: u16,
    pub extended: bool,
}

const fn key(vk: u16) -> Key {
    Key { vk, extended: false }
}

const fn ext(vk: u16) -> Key {
    Key { vk, extended: true }
}

/// The key one name stands for, case-insensitively. `None` for a name this
/// map does not know.
#[must_use]
pub fn virtual_key(name: &str) -> Option<Key> {
    let lower = name.to_ascii_lowercase();
    let k = match lower.as_str() {
        "ctrl" | "control" => key(0x11),
        "shift" => key(0x10),
        "alt" | "option" => key(0x12),
        "win" | "meta" | "super" | "cmd" | "command" => ext(0x5B),
        "enter" | "return" => key(0x0D),
        "tab" => key(0x09),
        "esc" | "escape" => key(0x1B),
        "backspace" => key(0x08),
        "space" => key(0x20),
        "delete" | "del" => ext(0x2E),
        "insert" | "ins" => ext(0x2D),
        "home" => ext(0x24),
        "end" => ext(0x23),
        "pageup" | "page_up" | "pgup" => ext(0x21),
        "pagedown" | "page_down" | "pgdn" => ext(0x22),
        "left" | "arrowleft" => ext(0x25),
        "up" | "arrowup" => ext(0x26),
        "right" | "arrowright" => ext(0x27),
        "down" | "arrowdown" => ext(0x28),
        "capslock" => key(0x14),
        "printscreen" => ext(0x2C),
        "menu" | "contextmenu" => ext(0x5D),
        "plus" => key(0xBB),
        "minus" | "-" => key(0xBD),
        _ => return single(&lower),
    };
    Some(k)
}

/// Letters, digits and F1–F24.
fn single(name: &str) -> Option<Key> {
    let bytes = name.as_bytes();
    match bytes {
        [c @ b'a'..=b'z'] => Some(key(u16::from(c.to_ascii_uppercase()))),
        [c @ b'0'..=b'9'] => Some(key(u16::from(*c))),
        [b'f', rest @ ..] if !rest.is_empty() => {
            let n: u16 = std::str::from_utf8(rest).ok()?.parse().ok()?;
            (1..=24).contains(&n).then(|| key(0x70 + n - 1))
        }
        _ => None,
    }
}

/// The keys of one chord such as `"ctrl+shift+t"`, in pressing order, or
/// the first name this map does not know.
pub fn chord(text: &str) -> Result<Vec<Key>, String> {
    // A trailing or doubled `+` would leave an empty name; `"ctrl++"` is not
    // a way to say plus (use `"ctrl+plus"`).
    text.split('+').map(|name| virtual_key(name).ok_or_else(|| name.to_owned())).collect()
}

/// Windows hotkey modifier bits, with the corresponding low-level hook keys.
pub const SHORTCUT_MODIFIERS: [(u8, [u8; 2]); 4] = [(1, [0xa4, 0xa5]), (2, [0xa2, 0xa3]), (4, [0xa0, 0xa1]), (8, [0x5b, 0x5c])];

/// The default when the shortcut is explicitly enabled.
pub const DEFAULT_SHORTCUT: &str = "ctrl+alt+w";

/// Four pairs of modifiers and one main key, zero for an unused slot.
pub const PRESS_KEYS: usize = 9;

/// Physical keys that can belong to a shortcut, in press snapshot order.
#[must_use]
pub fn shortcut_keys([mask, main]: [u8; 2]) -> [u8; PRESS_KEYS] {
    let mut keys = [0; PRESS_KEYS];
    for (i, (bit, sides)) in SHORTCUT_MODIFIERS.into_iter().enumerate() {
        if mask & bit != 0 {
            keys[i * 2..i * 2 + 2].copy_from_slice(&sides);
        }
    }
    keys[PRESS_KEYS - 1] = main;
    keys
}

/// Physical keys still down from one confirmed shortcut. A release is final
/// for this press even if the key is pressed again before the next reader.
#[derive(Clone, Copy, Default)]
pub struct HeldPress(u16);

impl HeldPress {
    #[must_use]
    pub fn snapshot(binding: [u8; 2], down: impl Fn(u8) -> bool) -> Self {
        let mut held = 0;
        for (i, key) in shortcut_keys(binding).into_iter().enumerate() {
            if key != 0 && down(key) {
                held |= 1 << i;
            }
        }
        Self(held)
    }

    pub fn release(&mut self, binding: [u8; 2], vk: u8) {
        for (i, key) in shortcut_keys(binding).into_iter().enumerate() {
            if key == vk {
                self.0 &= !(1 << i);
            }
        }
    }

    #[must_use]
    pub fn keys(self, binding: [u8; 2]) -> [u8; PRESS_KEYS] {
        let keys = shortcut_keys(binding);
        std::array::from_fn(|i| if self.0 & (1 << i) != 0 { keys[i] } else { 0 })
    }

    #[must_use]
    pub const fn from_mask(mask: u16) -> Self {
        Self(mask)
    }

    #[must_use]
    pub const fn mask(self) -> u16 {
        self.0
    }
}

/// One Windows hotkey: `[modifier bits, virtual key]`. `RegisterHotKey` accepts one main key.
pub fn shortcut(text: &str) -> Result<[u8; 2], String> {
    let keys = chord(text.trim()).map_err(|_| "Use key names such as ctrl+alt+w.".to_owned())?;
    let Some((main, modifiers)) = keys.split_last() else { return Err("Choose a shortcut key.".to_owned()) };
    let bit = |vk| match vk {
        0x12 => 1,
        0x11 => 2,
        0x10 => 4,
        0x5b => 8,
        _ => 0,
    };
    let mut mask = 0;
    for modifier in modifiers {
        let modifier = bit(modifier.vk);
        if modifier == 0 || mask & modifier != 0 {
            return Err("Use distinct modifiers followed by one shortcut key.".to_owned());
        }
        mask |= modifier;
    }
    let vk = u8::try_from(main.vk).map_err(|_| "Choose a shortcut key.".to_owned())?;
    if bit(main.vk) != 0 {
        return Err("End the shortcut with a key other than a modifier.".to_owned());
    }
    if mask == 0 && vk == 0x09 {
        return Err("Tab alone is reserved for Wifedive reviews. Choose another shortcut.".to_owned());
    }
    Ok([mask, vk])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_call_shortcut_reserves_plain_tab() {
        assert!(shortcut("  TaB ").is_err());
        assert_eq!(shortcut("shift+tab"), Ok([4, 0x09]));
        assert_eq!(chord("tab"), Ok(vec![key(0x09)]));
    }

    #[test]
    fn names_map_to_virtual_keys() {
        assert_eq!(virtual_key("Backspace"), Some(key(0x08)));
        assert_eq!(virtual_key("ENTER"), Some(key(0x0D)));
        assert_eq!(virtual_key("a"), Some(key(u16::from(b'A'))));
        assert_eq!(virtual_key("7"), Some(key(u16::from(b'7'))));
        assert_eq!(virtual_key("F1"), Some(key(0x70)));
        assert_eq!(virtual_key("f24"), Some(key(0x87)));
        assert_eq!(virtual_key("f25"), None);
        assert_eq!(virtual_key("left"), Some(ext(0x25)));
        assert_eq!(virtual_key("hyper"), None);
        assert_eq!(virtual_key(""), None);
    }

    #[test]
    fn chords_keep_their_order_and_name_the_unknown_key() {
        assert_eq!(chord("ctrl+shift+t"), Ok(vec![key(0x11), key(0x10), key(u16::from(b'T'))]));
        assert_eq!(chord("ctrl+hyper"), Err("hyper".to_owned()));
        assert_eq!(chord("ctrl+"), Err(String::new()));
    }
}
