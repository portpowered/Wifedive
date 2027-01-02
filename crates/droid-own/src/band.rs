//! The notes of a script: kept until they are due, and handed to the speaker a little ahead.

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

#[derive(Default)]
pub(crate) struct Band {
    /// When each is due, the instrument and the key.
    notes: Vec<(u64, &'static str, i32)>,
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
            if let Some(note) = instruments::note(kind, key) {
                // The speaker is busy or away: then this one is not heard.
                let _ = host.sound.press(note, Some(KEY), host.sound.now() + Duration::from_millis(at.saturating_sub(now)));
            }
        }
    }
}
