//! The core's `computer.hotkey` grammar and the keymap agree (review 32): through the wire decoder,
//! a name is a `Hotkey` exactly when the keymap translates it or refuses it only as a matter of
//! policy (force quit, the executor's to answer); a name the keymap does not know, or a `fn` chord it
//! has no meaning for, is an invalid command. Long chords too: the name has no length cap.

#![allow(clippy::disallowed_methods, clippy::unwrap_used, clippy::panic)]

use std::fmt::Write as _;

use portos_skydive_core::bounded::BumpArena;
use portos_skydive_core::wire::decode_text;
use portos_skydive_core::wire::types::{Command, In};
use portos_skydive_input::keymap::{KeyError, parse_hotkey};
use serde_json::json;

/// Whether the wire decoder reads `name` as a hotkey (else the command is `Invalid`).
fn decodes(name: &str, arena: &mut BumpArena<65_536>) -> bool {
    decodes_json(&json!(name).to_string(), arena)
}

fn decodes_json(name: &str, arena: &mut BumpArena<65_536>) -> bool {
    arena.reset();
    let t = format!(
        r#"{{"type":"computer.commands","batch_seq":1,"updates":[{{"op":"ready","command_id":"h","command":{{"type":"computer.hotkey","name":{name}}}}}]}}"#
    );
    let In::Commands(b) = decode_text(&t, arena).unwrap() else { panic!("{name}") };
    match b.updates.get(arena, 0).unwrap().command {
        Some(Command::Hotkey { .. }) => true,
        Some(Command::Invalid { .. }) => false,
        other => panic!("{name}: {other:?}"),
    }
}

/// Named keys, whole hotkeys and modifiers the keymap knows, in any case, and names it does not.
const NAMED: &str = "delete backspace forwarddelete forward_delete del ctrl control shift alt option win meta super cmd command \
    enter return tab esc escape space insert ins home end pageup page_up pgup pagedown page_down pgdn left arrowleft up arrowup \
    right arrowright down arrowdown capslock printscreen menu contextmenu plus minus fn spotlight space_left space_right \
    Spotlight LEFT PageUp mission_control launchpad hello ab f fx f01 f1a numpad1 \
    f00000000000000001 F000000000000000024 f00000000000000000 f000000000000000025 f00000000000000001x";

/// Key names to try: every printable ASCII character, letters and digits in both cases, F0 to F30,
/// the keymap's named keys and whole hotkeys, modifiers, and names nobody knows.
fn keys() -> Vec<String> {
    let mut out: Vec<String> = (0x21u8..0x7f).map(|b| char::from(b).to_string()).collect();
    out.extend((0..=30).flat_map(|n| [format!("f{n}"), format!("F{n}")]));
    out.extend(NAMED.split(' ').map(str::to_owned));
    out.extend(["", " ", "a "].map(str::to_owned));
    out
}

const PREFIXES: [&str; 12] =
    ["", "cmd+", "Cmd+", "shift+", "fn+", "ctrl+alt+", "command+option+", "meta+super+", "cmd+shift+", "win+", "hyper+", "cmd++"];

#[test]
fn the_decoder_accepts_exactly_the_hotkeys_the_keymap_translates() {
    let mut arena: Box<BumpArena<65_536>> = Box::default();
    let mut names: Vec<String> = PREFIXES.iter().flat_map(|p| keys().into_iter().map(move |k| format!("{p}{k}"))).collect();
    // Chords longer than an id (64 bytes), which the keymap translates.
    names.extend([format!("{}a", "cmd+".repeat(16)), format!("{}left", "fn+".repeat(30)), format!("{}a", "fn+".repeat(30))]);
    for name in &names {
        let keymap = match parse_hotkey(name) {
            Ok(_) | Err(KeyError::Refused(_)) => true,
            Err(KeyError::Unknown(_) | KeyError::NoFnKey) => false,
        };
        assert_eq!(decodes(name, &mut arena), keymap, "{name:?}: the keymap says {:?}", parse_hotkey(name).map(|_| ()));
        let mut escaped = String::from("\"");
        for u in name.encode_utf16() {
            write!(escaped, r"\u{u:04x}").unwrap();
        }
        escaped.push('"');
        assert_eq!(decodes_json(&escaped, &mut arena), keymap, "escaped {name:?}");
    }
    assert!(names.len() > 1_000);
    for (name, want) in [("cmd+space", true), ("cmd+left", true), ("fn+left", true), ("cmd+option+esc", true), ("fn+a", false)] {
        assert_eq!(decodes(name, &mut arena), want, "{name}");
    }
    assert!(decodes(&format!("{}a", "cmd+".repeat(16)), &mut arena), "65 bytes");
}
