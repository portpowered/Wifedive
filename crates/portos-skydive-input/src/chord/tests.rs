#![allow(clippy::unwrap_used)] // Fixed key chords must parse in these fixtures.

use super::*;
use crate::classify::{
    Button,
    HookEvent::{KeyDown, KeyUp},
};

const CTRL: u8 = 0xa2;
const ALT: u8 = 0xa4;
const SPACE: u8 = 0x20;

struct Held(&'static [u8]);

impl KeyState for Held {
    fn key_down(&self, vk: u8) -> bool {
        self.0.contains(&vk)
    }
    fn button_down(&self, _: Button) -> bool {
        false
    }
}

#[test]
fn a_start_press_masks_only_its_remaining_releases() {
    let binding = shortcut("ctrl+alt+space").unwrap();
    let mut chord = Chord::default();
    let epoch = InputEpoch::new();
    let mut physical = Vec::new();
    let mut press = shortcut_keys(binding);
    press.iter_mut().filter(|k| ![CTRL, ALT, SPACE].contains(k)).for_each(|k| *k = 0);
    // Space came up since the confirmed press. A newly held Shift was not part of it.
    chord.seed(&Held(&[CTRL, ALT, 0xa0]), press, &epoch);
    assert!(chord.holds(CTRL) && chord.holds(ALT));
    assert!(!chord.holds(SPACE) && !chord.holds(0xa0));
    let base = epoch.get();
    assert!(!epoch.permits(base));
    chord.feed(KeyUp(ALT), None, &epoch, |e| physical.push(e));
    // Missed Ctrl up: reconciliation must also clear the pause without forwarding it.
    chord.reconcile(&Held(&[0xa0]), &epoch, |e| physical.push(e));
    assert_eq!(physical, [] as [HookEvent; 0]);
    assert!(epoch.permits(base));
    chord.feed(KeyDown(CTRL), Some(binding), &epoch, |e| physical.push(e));
    chord.feed(KeyUp(CTRL), None, &epoch, |e| physical.push(e));
    assert_eq!(physical, [KeyDown(CTRL), KeyUp(CTRL)]);
}

#[test]
fn shortcut_grammar_reuses_key_names_and_accepts_only_one_main_key() {
    assert_eq!(shortcut(DEFAULT_SHORTCUT).unwrap(), [3, b'W']);
    assert_eq!(shortcut("Option+Control+F9").unwrap(), [3, 0x78]);
    assert_eq!(shortcut("Win+Shift+plus").unwrap(), [12, 0xbb]);
    for bad in ["ctrl+", "ctrl+control+w", "ctrl+w+f9", "ctrl+alt", "ctrl+hyper"] {
        assert!(shortcut(bad).is_err(), "{bad}");
    }
}

#[test]
fn a_modifiers_fresh_press_during_hook_startup_is_physical() {
    use portos_desktop_contract::keys::HeldPress;

    let binding = shortcut(DEFAULT_SHORTCUT).unwrap();
    let mut confirmed = HeldPress::snapshot(binding, |vk| [CTRL, ALT, b'W'].contains(&vk));
    confirmed.release(binding, b'W');
    confirmed.release(binding, CTRL);

    // Ctrl came up and went down again before the worker installed its hook.
    let os = Held(&[ALT, CTRL]);
    let epoch = InputEpoch::new();
    let mut chord = Chord::default();
    let mut classifier = Classifier::new();
    let mut edges = Vec::new();
    chord.seed(&os, confirmed.keys(binding), &epoch);
    chord.seed_classifier(&os, &mut classifier, |scope, kind| {
        edges.push((scope, kind));
        true
    });
    assert_eq!(edges, [(Scope::Keyboard, Kind::Down)]);
    assert!(chord.holds(ALT) && !chord.holds(CTRL));
    assert_eq!(classifier.class(KeyUp(CTRL)), Some((Scope::Keyboard, Kind::Up)));
}
