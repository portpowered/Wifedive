//! The keys the client advertises and the keys it holds down.

use skydive_protocol::KeyName;

use crate::bounded::Full;

/// The basic named keys (`KeyName` in `api/skydive/asyncapi.json`).
pub const KEY_NAMES: [&str; KeyName::NAMES.len()] = KeyName::NAMES;

/// The printable ASCII characters in order, from the space: a character key's text.
const PRINTABLE: &str = " !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~";

const NAMED: u8 = 0x80;

/// A held key as `held_modifiers` reports it: a named key from [`KEY_NAMES`] or a printable ASCII
/// character (a `hold character` command; the goldens show `["cmd","a"]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeldKey(u8);

impl HeldKey {
    /// `None` for names outside [`KEY_NAMES`] that are not one printable ASCII character.
    #[must_use]
    pub fn from_name(s: &str) -> Option<Self> {
        if let Some(i) = KEY_NAMES.iter().position(|k| *k == s) {
            return u8::try_from(i).ok().and_then(|i| i.checked_add(NAMED)).map(Self);
        }
        match s.as_bytes() {
            [c] if c.is_ascii_graphic() || *c == b' ' => Some(Self(*c)),
            _ => None,
        }
    }

    /// The named key, if this is one.
    #[must_use]
    pub fn name(self) -> Option<&'static str> {
        KEY_NAMES.get(usize::from(self.0.checked_sub(NAMED)?)).copied()
    }

    /// The key as `held_modifiers` writes it: its name, or its one character.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        let character = || {
            let at = usize::from(self.0.checked_sub(b' ')?);
            PRINTABLE.get(at..at.checked_add(1)?)
        };
        self.name().or_else(character).unwrap_or_default()
    }

    /// The character, if this is one.
    #[must_use]
    pub fn char(self) -> Option<char> {
        (self.0 < NAMED).then(|| char::from(self.0))
    }
}

/// Up to [`HeldKeys::CAP`] held keys, in the order they were pressed. Equality compares the held
/// keys only, not the unused tail of the buffer.
#[derive(Debug, Clone, Copy)]
pub struct HeldKeys {
    len: u8,
    keys: [HeldKey; HeldKeys::CAP],
}

impl PartialEq for HeldKeys {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for HeldKeys {}

impl Default for HeldKeys {
    fn default() -> Self {
        Self::new()
    }
}

impl HeldKeys {
    pub const CAP: usize = 8;

    #[must_use]
    pub const fn new() -> Self {
        Self { len: 0, keys: [HeldKey(0); Self::CAP] }
    }

    /// # Errors
    /// [`Full`] when [`Self::CAP`] keys are held.
    pub fn push(&mut self, k: HeldKey) -> Result<(), Full> {
        let slot = self.keys.get_mut(usize::from(self.len)).ok_or(Full)?;
        *slot = k;
        self.len = self.len.checked_add(1).ok_or(Full)?;
        Ok(())
    }

    #[must_use]
    pub fn as_slice(&self) -> &[HeldKey] {
        self.keys.get(..usize::from(self.len)).unwrap_or_default()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_keys_compare_only_the_held_keys() {
        let k = |s: &str| HeldKey::from_name(s).unwrap();
        let mut a = HeldKeys { len: 1, keys: [k("x"); HeldKeys::CAP] };
        a.keys[0] = k("cmd");
        let mut b = HeldKeys { len: 1, keys: [k("y"); HeldKeys::CAP] };
        b.keys[0] = k("cmd");
        assert_eq!(a, b, "the unused tail does not count");
        b.len = 2;
        assert_ne!(a, b);
        let mut c = HeldKeys::new();
        c.push(k("a")).unwrap();
        c.push(k("cmd")).unwrap();
        let mut d = HeldKeys::new();
        d.push(k("cmd")).unwrap();
        d.push(k("a")).unwrap();
        assert_ne!(c, d, "press order matters");
    }

    #[test]
    fn held_keys_keep_order_and_names() {
        let k = |s: &str| HeldKey::from_name(s).unwrap();
        let mut h = HeldKeys::new();
        for k in ["cmd", "a", "shift", "f12"] {
            h.push(HeldKey::from_name(k).unwrap()).unwrap();
        }
        let shown: Vec<String> =
            h.as_slice().iter().map(|k| k.name().map_or_else(|| k.char().unwrap().to_string(), str::to_string)).collect();
        assert_eq!(shown, ["cmd", "a", "shift", "f12"]);
        for c in (' '..='~').map(|c| c.to_string()) {
            assert_eq!(k(&c).as_str(), c);
        }
        assert!(KEY_NAMES.iter().all(|name| k(name).as_str() == *name));
        assert_eq!(HeldKey::from_name("hyper"), None);
        assert_eq!(HeldKey::from_name("ab"), None);
        assert_eq!(HeldKey::from_name("\n"), None);
        for _ in 4..HeldKeys::CAP {
            h.push(HeldKey::from_name("x").unwrap()).unwrap();
        }
        assert_eq!(h.push(HeldKey::from_name("y").unwrap()), Err(Full));
    }
}
