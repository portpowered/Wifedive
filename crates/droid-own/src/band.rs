//! The notes of a script: kept until they are due, and handed to the speaker a little ahead.

use std::collections::BTreeMap;
use std::time::Duration;

use droid_apps::Host;
use droid_sound::instruments;

use crate::app::millis;

/// The key that all sounds of these apps are held by. Those of the MIDI tab are below it.
const KEY: usize = 4000;
/// How long before its time a note goes to the speaker.
const AHEAD_MS: u64 = 250;
/// A note later than this is left out: many of them at once would only be noise.
const LATE_MS: u64 = 200;
/// The most notes that go to the speaker in a tick.
const A_TICK: usize = 8;

/// Those that sound the same on every key.
const DRUMS: [&str; 5] = ["drum", "click", "snare", "hat", "clap"];

#[derive(Default)]
pub(crate) struct Band {
    /// When each is due, the instrument and the key.
    notes: Vec<(u64, &'static str, i32)>,
    /// The drums that were played, each the same on every key: to make one takes a while.
    drums: BTreeMap<&'static str, Vec<i16>>,
    /// STOP: it plays nothing until the next click.
    quiet: bool,
}

impl Band {
    pub(crate) fn add(&mut self, kind: &'static str, key: i32, at_ms: u64) {
        if !self.quiet {
            self.notes.push((at_ms, kind, key));
        }
    }

    /// How many notes wait.
    pub(crate) fn waiting(&self) -> usize {
        self.notes.len()
    }

    pub(crate) fn hush(&mut self, host: &Host) {
        self.notes.clear();
        host.sound.release(KEY);
    }

    pub(crate) fn stop(&mut self, host: &Host) {
        self.hush(host);
        self.quiet = true;
    }

    pub(crate) fn clicked(&mut self) {
        self.quiet = false;
    }

    /// Hands the notes that are due soon to the speaker.
    pub(crate) fn play(&mut self, host: &Host) {
        let now = millis(host.clock.now());
        self.notes.retain(|(at, ..)| at + LATE_MS >= now);
        self.notes.sort_by_key(|(at, ..)| *at);
        let due = self.notes.iter().take(A_TICK).take_while(|(at, ..)| *at <= now + AHEAD_MS).count();
        for (at, kind, key) in self.notes.drain(..due) {
            let drum = self.drums.get(kind).cloned();
            if let Some(note) = drum.or_else(|| instruments::note(kind, key)) {
                if DRUMS.contains(&kind) && !self.drums.contains_key(kind) {
                    self.drums.insert(kind, note.clone());
                }
                // The speaker is busy or away: then this one is not heard.
                let _ = host.sound.press(note, Some(KEY), host.sound.now() + Duration::from_millis(at.saturating_sub(now)));
            }
        }
    }
}
