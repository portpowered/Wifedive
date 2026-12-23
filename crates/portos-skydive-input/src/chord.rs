//! Low-level hooks see shortcut keys before Windows consumes them. Hold the
//! executor while a shortcut is possible. Only confirmed physical input
//! changes its input epoch.

use crate::classify::{Button, Classifier, HookEvent, KeyState};
use crate::edge::{InputEpoch, Kind, Scope};

pub use portos_desktop_contract::keys::{DEFAULT_SHORTCUT, PRESS_KEYS, SHORTCUT_MODIFIERS, shortcut, shortcut_keys};

#[derive(Default)]
pub struct Chord {
    candidate: [u8; PRESS_KEYS],
    releases: [u8; PRESS_KEYS],
}

impl Chord {
    fn down(&mut self, vk: u8, binding: [u8; 2]) -> bool {
        let Some(i) = shortcut_keys(binding).iter().position(|&key| key != 0 && key == vk) else { return false };
        if i == PRESS_KEYS - 1 {
            let modifiers = self.candidate.as_chunks::<2>().0.iter().zip(self.releases.as_chunks::<2>().0).zip(SHORTCUT_MODIFIERS).fold(
                0,
                |mask, ((candidate, releases), (bit, _))| {
                    if *candidate == [0, 0] && *releases == [0, 0] { mask } else { mask | bit }
                },
            );
            if modifiers != binding[0] {
                return false;
            }
            for (release, key) in self.releases.iter_mut().zip(std::mem::take(&mut self.candidate)) {
                if key != 0 {
                    *release = key;
                }
            }
            self.releases[i] = vk;
        } else {
            self.candidate[i] = vk;
        }
        true
    }

    /// Feed a non-injected event. A binding is eligible only while the avatar owns
    /// it and no other key or button is held. Physical callbacks bump the epoch.
    pub fn feed(&mut self, event: HookEvent, binding: Option<[u8; 2]>, epoch: &InputEpoch, mut physical: impl FnMut(HookEvent)) {
        if let HookEvent::KeyDown(vk) = event {
            if self.holds(vk) {
                return; // repeat of a control key still held
            }
            if binding.is_some_and(|binding| self.down(vk, binding)) {
                epoch.chord(true);
                return;
            }
        }
        if let HookEvent::KeyUp(vk) = event
            && self.holds(vk)
        {
            self.releases.iter_mut().filter(|k| **k == vk).for_each(|k| *k = 0);
            epoch.chord(!self.empty());
            return;
        }
        if event != HookEvent::MouseMove {
            for key in std::mem::take(&mut self.candidate).into_iter().filter(|&key| key != 0) {
                physical(HookEvent::KeyDown(key));
            }
        }
        physical(event);
        if self.empty() {
            epoch.chord(false);
        }
    }

    /// Seed only keys present in the confirmed start press and still held now.
    pub fn seed(&mut self, os: &dyn KeyState, press: [u8; PRESS_KEYS], epoch: &InputEpoch) {
        self.releases = press.map(|k| if k != 0 && os.key_down(k) { k } else { 0 });
        epoch.chord(!self.empty());
    }

    /// Seed all other currently depressed keys and buttons as physical input.
    pub fn seed_classifier(&self, os: &dyn KeyState, classifier: &mut Classifier, send: impl FnMut(Scope, Kind) -> bool) {
        classifier.seed(&Unmasked { os, chord: self }, send);
    }

    /// Whether the chord is following no key: none is a candidate and none waits for its release.
    #[must_use]
    pub fn empty(&self) -> bool {
        self.candidate.iter().chain(&self.releases).all(|&k| k == 0)
    }

    #[must_use]
    pub fn holds(&self, vk: u8) -> bool {
        vk != 0 && self.releases.contains(&vk)
    }

    /// A missed release must never leave the executor paused.
    pub fn reconcile(&mut self, os: &dyn KeyState, epoch: &InputEpoch, mut physical: impl FnMut(HookEvent)) {
        for key in self.releases.into_iter().chain(self.candidate) {
            if key != 0 && !os.key_down(key) {
                self.feed(HookEvent::KeyUp(key), None, epoch, &mut physical);
            }
        }
    }
}

struct Unmasked<'a> {
    os: &'a dyn KeyState,
    chord: &'a Chord,
}

impl KeyState for Unmasked<'_> {
    fn key_down(&self, vk: u8) -> bool {
        !self.chord.holds(vk) && self.os.key_down(vk)
    }

    fn button_down(&self, button: Button) -> bool {
        self.os.button_down(button)
    }
}

#[cfg(test)]
mod tests;
