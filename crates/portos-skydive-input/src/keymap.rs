//! W10, the keymap: the Mac key names and hotkeys the model asks for, as Windows chords
//! (windows plan §7.2). Pure and table-driven; compiles and is tested on every system.
//!
//! The model believes it is on a Mac, so `cmd` means `Ctrl`, `option` means `Alt`, `delete` is the
//! Backspace key, and a few shortcuts (text navigation, quit, minimise, Spaces) have different
//! Windows spellings. [`translate`] turns the modifiers currently held plus one key name into the
//! chords to send; [`parse_hotkey`] does the same for a `computer.hotkey` name such as `cmd+left`.

use std::fmt;

use portos_desktop_contract::keys::{Key, virtual_key};

const CTRL: Key = Key { vk: 0x11, extended: false };
const ALT: Key = Key { vk: 0x12, extended: false };
const SHIFT: Key = Key { vk: 0x10, extended: false };
const WIN: Key = Key { vk: 0x5B, extended: true };
const BACKSPACE: Key = Key { vk: 0x08, extended: false };
const DELETE: Key = Key { vk: 0x2E, extended: true };
const HOME: Key = Key { vk: 0x24, extended: true };
const END: Key = Key { vk: 0x23, extended: true };
const PAGE_UP: Key = Key { vk: 0x21, extended: true };
const PAGE_DOWN: Key = Key { vk: 0x22, extended: true };
const LEFT: Key = Key { vk: 0x25, extended: true };
const RIGHT: Key = Key { vk: 0x27, extended: true };
const DOWN: Key = Key { vk: 0x28, extended: true };
const TAB: Key = Key { vk: 0x09, extended: false };
const F4: Key = Key { vk: 0x73, extended: false };

/// A Mac modifier, as the model names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Modifier {
    Cmd,
    Option,
    Ctrl,
    Shift,
    Fn,
}

impl Modifier {
    /// The modifier a key name stands for.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "cmd" | "command" | "meta" | "super" => Some(Self::Cmd),
            "option" | "alt" => Some(Self::Option),
            "ctrl" | "control" => Some(Self::Ctrl),
            "shift" => Some(Self::Shift),
            "fn" => Some(Self::Fn),
            _ => None,
        }
    }

    /// The Windows key this modifier is held as. `None` for `fn`: Windows has no such key.
    #[must_use]
    pub fn windows_key(self) -> Option<Key> {
        match self {
            Self::Cmd | Self::Ctrl => Some(CTRL),
            Self::Option => Some(ALT),
            Self::Shift => Some(SHIFT),
            Self::Fn => None,
        }
    }

    const fn bit(self) -> u8 {
        match self {
            Self::Cmd => 1,
            Self::Option => 2,
            Self::Ctrl => 4,
            Self::Shift => 8,
            Self::Fn => 16,
        }
    }
}

/// A set of Mac modifiers (a bitset; it is what `Commands.held` carries).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Modifiers(u8);

impl Modifiers {
    pub const NONE: Self = Self(0);

    #[must_use]
    pub const fn with(self, m: Modifier) -> Self {
        Self(self.0 | m.bit())
    }

    #[must_use]
    pub const fn without(self, m: Modifier) -> Self {
        Self(self.0 & !m.bit())
    }

    #[must_use]
    pub const fn contains(self, m: Modifier) -> bool {
        self.0 & m.bit() != 0
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The raw bits, for the core's `u8` bitset.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }
}

/// Modifier keys to hold, then one key to tap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Combo {
    /// Distinct modifier keys, in pressing order.
    pub modifiers: Vec<Key>,
    pub key: Key,
}

/// What a key or hotkey asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Translation {
    /// Tap these combos in order.
    Combos(Vec<Combo>),
    /// `spotlight` or `cmd+space`: W19's query mode, no keys are sent (plan §7.3).
    Spotlight,
}

/// Why a key name has no Windows chord.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// The name is not a key this map knows.
    Unknown(String),
    /// `fn` (alone or with a key that has no `fn` meaning): Windows has no such key.
    NoFnKey,
    /// Refused on purpose, with the reason.
    Refused(&'static str),
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(name) => write!(f, "unknown key {name:?}"),
            Self::NoFnKey => f.write_str("Windows has no fn key"),
            Self::Refused(why) => write!(f, "refused: {why}"),
        }
    }
}

impl std::error::Error for KeyError {}

/// A key that is not a modifier, by name: the Mac names first (`delete` is Backspace,
/// `forwarddelete` is Delete), then the names `portos-windows-desktop` knows, then punctuation.
fn base_key(name: &str) -> Result<Key, KeyError> {
    let lower = name.to_ascii_lowercase();
    let key = match lower.as_str() {
        "delete" | "backspace" => Some(BACKSPACE),
        "forwarddelete" | "forward_delete" | "del" => Some(DELETE),
        "=" => Some(Key { vk: 0xBB, extended: false }),
        "," => Some(Key { vk: 0xBC, extended: false }),
        "." => Some(Key { vk: 0xBE, extended: false }),
        "/" => Some(Key { vk: 0xBF, extended: false }),
        ";" => Some(Key { vk: 0xBA, extended: false }),
        "'" => Some(Key { vk: 0xDE, extended: false }),
        "[" => Some(Key { vk: 0xDB, extended: false }),
        "]" => Some(Key { vk: 0xDD, extended: false }),
        "\\" => Some(Key { vk: 0xDC, extended: false }),
        "`" => Some(Key { vk: 0xC0, extended: false }),
        _ => virtual_key(&lower),
    };
    key.ok_or_else(|| KeyError::Unknown(name.to_owned()))
}

/// One key for `computer.hold`: a modifier name gives its Windows key and the Mac modifier it was
/// held as; any other name gives its key.
pub fn single_key(name: &str) -> Result<(Key, Option<Modifier>), KeyError> {
    match Modifier::from_name(name) {
        Some(m) => Ok((m.windows_key().ok_or(KeyError::NoFnKey)?, Some(m))),
        None => Ok((base_key(name)?, None)),
    }
}

/// Canonical order for the Windows modifiers: Ctrl, Win, Alt, Shift.
fn ordered(keys: &[Key]) -> Vec<Key> {
    [CTRL, WIN, ALT, SHIFT].into_iter().filter(|k| keys.contains(k)).collect()
}

fn combo(modifiers: &[Key], key: Key) -> Combo {
    Combo { modifiers: ordered(modifiers), key }
}

fn one(modifiers: &[Key], key: Key) -> Translation {
    Translation::Combos(vec![combo(modifiers, key)])
}

/// The chords for tapping `key` while the Mac modifiers `held` are down (or, for a hotkey, named
/// with it). See the table in the tests: there is one test per §7.2 row.
pub fn translate(held: Modifiers, key: &str) -> Result<Translation, KeyError> {
    let name = key.to_ascii_lowercase();
    if let Some(whole) = whole_hotkey(&name) {
        return Ok(whole);
    }
    if held.contains(Modifier::Fn) {
        return translate_fn(held, &name, key);
    }
    if let Some(m) = Modifier::from_name(&name) {
        return modifier_alone(held, m);
    }
    let cmd = held.contains(Modifier::Cmd);
    let option = held.contains(Modifier::Option);
    if cmd && option && matches!(name.as_str(), "escape" | "esc") {
        return Err(KeyError::Refused("force quit is not available"));
    }
    if cmd
        && !option
        && let Some(chord) = cmd_chord(held, &name)
    {
        return Ok(chord);
    }
    if option
        && !cmd
        && let Some(chord) = option_chord(held, &name)
    {
        return Ok(chord);
    }
    Ok(one(&held.windows_keys(), base_key(&name)?))
}

/// Names that are whole hotkeys.
fn whole_hotkey(name: &str) -> Option<Translation> {
    match name {
        "spotlight" => Some(Translation::Spotlight),
        "space_left" => Some(one(&[CTRL, WIN], LEFT)),
        "space_right" => Some(one(&[CTRL, WIN], RIGHT)),
        _ => None,
    }
}

/// Mac `fn` combos have their own meanings. `key` is the name as given; `name` is lower case.
fn translate_fn(held: Modifiers, name: &str, key: &str) -> Result<Translation, KeyError> {
    let rest = held.without(Modifier::Fn);
    let mapped = match name {
        "delete" | "backspace" => Some(DELETE),
        "left" => Some(HOME),
        "right" => Some(END),
        "up" => Some(PAGE_UP),
        "down" => Some(PAGE_DOWN),
        _ => None,
    };
    if let Some(key) = mapped {
        let mods: Vec<Key> = rest.windows_keys();
        return Ok(one(&mods, key));
    }
    // fn+F1.. is the plain F key; anything else has no fn meaning.
    if name.starts_with('f') && name.len() > 1 && name[1..].bytes().all(|b| b.is_ascii_digit()) {
        translate(rest, key)
    } else {
        Err(KeyError::NoFnKey)
    }
}

/// A modifier tapped on its own.
fn modifier_alone(held: Modifiers, m: Modifier) -> Result<Translation, KeyError> {
    let k = m.windows_key().ok_or(KeyError::NoFnKey)?;
    let mods: Vec<Key> = held.windows_keys().into_iter().filter(|x| *x != k).collect();
    Ok(one(&mods, k))
}

/// `base` with SHIFT added when `held` has Shift.
fn with_shift(held: Modifiers, base: Key) -> Vec<Key> {
    let shift_key: &[Key] = if held.contains(Modifier::Shift) { &[SHIFT] } else { &[] };
    [base].iter().chain(shift_key).copied().collect()
}

/// Cmd without Option: everything with a different Windows spelling; shift stays.
fn cmd_chord(held: Modifiers, name: &str) -> Option<Translation> {
    let shift = held.contains(Modifier::Shift);
    let shift_key: &[Key] = if shift { &[SHIFT] } else { &[] };
    Some(match name {
        "space" if !shift && !held.contains(Modifier::Ctrl) => Translation::Spotlight,
        "tab" => one(&with_shift(held, ALT), TAB),
        "q" => one(&[ALT], F4),
        "m" | "h" => one(&[WIN], DOWN),
        "left" => one(shift_key, HOME),
        "right" => one(shift_key, END),
        "up" => one(&with_shift(held, CTRL), HOME),
        "down" => one(&with_shift(held, CTRL), END),
        "delete" | "backspace" => Translation::Combos(vec![combo(&[SHIFT], HOME), combo(&[], BACKSPACE)]),
        "forwarddelete" | "forward_delete" => Translation::Combos(vec![combo(&[SHIFT], END), combo(&[], DELETE)]),
        _ => return None,
    })
}

/// Option without Cmd: word-wise movement and deletion.
fn option_chord(held: Modifiers, name: &str) -> Option<Translation> {
    let word = |k: Key| one(&with_shift(held, CTRL), k);
    Some(match name {
        "left" => word(LEFT),
        "right" => word(RIGHT),
        "up" => word(Key { vk: 0x26, extended: true }),
        "down" => word(DOWN),
        "delete" | "backspace" => word(BACKSPACE),
        "forwarddelete" | "forward_delete" => word(DELETE),
        _ => return None,
    })
}

impl Modifiers {
    /// The Windows modifier keys these stand for (`fn` has none), canonical order, no duplicates.
    #[must_use]
    pub fn windows_keys(self) -> Vec<Key> {
        let keys: Vec<Key> = [Modifier::Cmd, Modifier::Option, Modifier::Ctrl, Modifier::Shift]
            .into_iter()
            .filter(|m| self.contains(*m))
            .filter_map(Modifier::windows_key)
            .collect();
        ordered(&keys)
    }
}

/// A `computer.hotkey` name: `spotlight`, `space_left`, `space_right`, or modifiers joined to a
/// key with `+` (`cmd+left`, `cmd+shift+z`).
pub fn parse_hotkey(text: &str) -> Result<Translation, KeyError> {
    let mut parts: Vec<&str> = text.split('+').collect();
    let Some(key) = parts.pop().filter(|k| !k.is_empty()) else {
        return Err(KeyError::Unknown(text.to_owned()));
    };
    let mut held = Modifiers::NONE;
    for part in parts {
        let m = Modifier::from_name(part).ok_or_else(|| KeyError::Unknown(part.to_owned()))?;
        held = held.with(m);
    }
    translate(held, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    include!("../tests/catalog/render.rs");

    include!("../tests/catalog/rows.rs");

    #[test]
    fn every_table_row_translates() {
        for (row, text, want) in ROWS {
            assert_eq!(render(&parse_hotkey(text)), *want, "row {row:?} ({text})");
        }
    }

    #[test]
    fn every_function_key_translates() {
        for n in 1..=12 {
            let t = parse_hotkey(&format!("f{n}"));
            assert_eq!(render(&t), format!("F{n}"), "f{n}");
        }
    }

    #[test]
    fn held_modifiers_and_a_pressed_key_translate_like_the_hotkey() {
        // `hold cmd` then `press left` is the same chord as `cmd+left`.
        let held = Modifiers::NONE.with(Modifier::Cmd);
        assert_eq!(render(&translate(held, "left")), "Home");
        let held = held.with(Modifier::Shift);
        assert_eq!(render(&translate(held, "c")), "Ctrl+Shift+C");
        assert_eq!(render(&translate(Modifiers::NONE, "a")), "A");
    }

    #[test]
    fn modifier_names_and_windows_keys() {
        assert_eq!(Modifier::from_name("CMD"), Some(Modifier::Cmd));
        assert_eq!(Modifier::from_name("option"), Some(Modifier::Option));
        assert_eq!(Modifier::from_name("a"), None);
        assert_eq!(Modifier::Cmd.windows_key(), Some(CTRL));
        assert_eq!(Modifier::Option.windows_key(), Some(ALT));
        assert_eq!(Modifier::Fn.windows_key(), None);
        let both = Modifiers::NONE.with(Modifier::Cmd).with(Modifier::Ctrl);
        assert_eq!(both.windows_keys(), vec![CTRL], "cmd and ctrl are one Ctrl");
        assert!(Modifiers::NONE.is_empty());
        assert!(!both.without(Modifier::Cmd).is_empty());
    }

    #[test]
    fn spotlight_is_not_a_key_press() {
        assert_eq!(translate(Modifiers::NONE, "spotlight"), Ok(Translation::Spotlight));
    }
}
