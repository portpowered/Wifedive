//! The `computer.hotkey` name grammar (plan 8.5, M8): the profile's whole names (`spotlight`,
//! `space_left`, `space_right`) and what the keymap translates, modifiers joined to one key with `+`
//! (`cmd+left`, `cmd+shift+z`). Case is ignored, as the keymap ignores it.
//!
//! The keymap (`portos-skydive-input::keymap`) mirrors these tables; `portos-skydive`'s
//! `tests/hotkeys.rs` checks, through the wire decoder, that the two agree: a name passes here
//! exactly when the keymap translates it or refuses it only as policy (force quit, answered when it
//! runs); a name it does not know, or an `fn` chord it has no meaning for, does not. Names of any
//! length; nothing allocates.

use skydive_protocol::SymbolicHotkey;

/// Whole hotkeys: the profile's `symbolic_hotkeys` and Spotlight.
const WHOLE: [&str; SymbolicHotkey::NAMES.len()] = SymbolicHotkey::NAMES;
/// Modifier names (`keymap::Modifier::from_name`).
const MODIFIERS: [&str; 10] = ["cmd", "command", "meta", "super", "option", "alt", "ctrl", "control", "shift", "fn"];
/// Named keys (`keymap::base_key` and `portos-windows-desktop`'s `virtual_key`), besides letters,
/// digits and F1 to F24.
const NAMED: [&str; 47] = [
    "delete",
    "backspace",
    "forwarddelete",
    "forward_delete",
    "del",
    "=",
    ",",
    ".",
    "/",
    ";",
    "'",
    "[",
    "]",
    "\\",
    "`",
    "win",
    "enter",
    "return",
    "tab",
    "esc",
    "escape",
    "space",
    "insert",
    "ins",
    "home",
    "end",
    "pageup",
    "page_up",
    "pgup",
    "pagedown",
    "page_down",
    "pgdn",
    "left",
    "arrowleft",
    "up",
    "arrowup",
    "right",
    "arrowright",
    "down",
    "arrowdown",
    "capslock",
    "printscreen",
    "menu",
    "contextmenu",
    "plus",
    "minus",
    "-",
];

/// The last F key the keymap has (`virtual_key`'s `f1` to `f24`, Windows' `VK_F24`).
const F_KEYS: u8 = 24;

fn any_of(name: &str, table: &[&str]) -> bool {
    table.iter().any(|t| t.eq_ignore_ascii_case(name))
}

/// The keys `fn` gives a meaning to (`keymap::translate_fn`), besides the F keys and whole hotkeys.
const FN_KEYS: [&str; 6] = ["delete", "backspace", "left", "right", "up", "down"];

/// The digits after `f` must finish the chord and name F1 to F24. Leading zeros have no limit.
fn f_key(mut digits: impl Iterator<Item = char>) -> bool {
    const DECIMAL_RADIX: u8 = 10;
    digits
        .try_fold(0u8, |n, c| {
            let digit = u8::try_from(c.to_digit(u32::from(DECIMAL_RADIX))?).ok()?;
            n.checked_mul(DECIMAL_RADIX)?.checked_add(digit).filter(|n| *n <= F_KEYS)
        })
        .is_some_and(|n| n > 0)
}

/// Whether the keymap translates `key` under the held modifiers: a whole hotkey always; with `fn`
/// only the keys `fn` has a meaning for; otherwise a named key, letter, digit or modifier tapped
/// alone, except `fn` itself. F keys are handled as their digits arrive.
fn key(key: &str, with_fn: bool) -> bool {
    if any_of(key, &WHOLE) {
        return true;
    }
    if with_fn {
        return any_of(key, &FN_KEYS);
    }
    !key.eq_ignore_ascii_case("fn")
        && (any_of(key, &NAMED) || any_of(key, &MODIFIERS) || matches!(key.as_bytes(), [c] if c.is_ascii_alphanumeric()))
}

/// Room for the longest fixed key or modifier name (`forward_delete`).
const PART: usize = 16;

/// The first `len` bytes of a part, as text.
fn text(part: &[u8; PART], len: usize) -> &str {
    part.get(..len).and_then(|b| core::str::from_utf8(b).ok()).unwrap_or_default()
}

/// Whether `name` is a hotkey name the keymap translates (or refuses only as a matter of policy,
/// such as force quit, which is the executor's to answer): a whole hotkey, or modifiers and one key
/// joined with `+`. Any length; nothing allocates.
#[must_use]
pub fn is_hotkey_name(name: &str) -> bool {
    is_hotkey_chars(name.chars())
}

/// [`is_hotkey_name`] over a name's characters, as an escaped wire string decodes them: each part
/// is read into a buffer on the stack, so checking a name needs no arena.
#[must_use]
pub fn is_hotkey_chars(chars: impl Iterator<Item = char>) -> bool {
    let mut part = [0u8; PART];
    let mut len = 0usize;
    let mut with_fn = false;
    let mut chars = chars.peekable();
    while let Some(c) = chars.next() {
        if c == '+' {
            // The part before a `+` is a modifier.
            let m = text(&part, len);
            if !any_of(m, &MODIFIERS) {
                return false;
            }
            with_fn |= m.eq_ignore_ascii_case("fn");
            len = 0;
            continue;
        }
        if len == 0 && c.eq_ignore_ascii_case(&'f') && chars.peek().is_some_and(char::is_ascii_digit) {
            return f_key(chars);
        }
        // The remaining keys and modifiers all have bounded names.
        let Some(room) = len.checked_add(c.len_utf8()).and_then(|end| part.get_mut(len..end)) else { return false };
        len = len.saturating_add(c.encode_utf8(room).len());
    }
    let last = text(&part, len);
    key(last, with_fn)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_names_and_modifier_chords_pass_and_nothing_else() {
        for ok in ["spotlight", "Spotlight", "space_left", "space_right", "cmd+space", "cmd+left", "cmd+shift+z", "option+left", "ctrl+f24"]
        {
            assert!(is_hotkey_name(ok), "{ok}");
        }
        for ok in
            ["cmd+,", "cmd+tab", "fn+delete", "Fn+Left", "fn+f5", "cmd+fn+up", "fn+spotlight", "a", "f1", "cmd", "cmd+option+escape", "win"]
        {
            assert!(is_hotkey_name(ok), "{ok}");
        }
        for bad in [
            "",
            "+",
            "cmd+",
            "+a",
            "mission_control",
            "cmd+f25",
            "cmd+f0",
            "win+a",
            "cmd++",
            "cmd+hello",
            "ctrl+shift+ab",
            "f+a",
            "fn",
            "fn+a",
            "fn+fn",
            "cmd+fn",
            "fn+f25",
            "fn+home",
            "fn+cmd",
        ] {
            assert!(!is_hotkey_name(bad), "{bad}");
        }
        assert!(!is_hotkey_name("cmd+forward_delete_and_more") && is_hotkey_name("cmd+forward_delete"));
    }

    #[test]
    fn every_known_name_fits_a_part() {
        let all = WHOLE.iter().chain(&MODIFIERS).chain(&NAMED).chain(&FN_KEYS);
        assert!(all.into_iter().all(|n| n.len() <= PART), "a name over {PART} bytes");
    }
}
