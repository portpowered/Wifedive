//! Keeps back what the voice model says and nobody at the camera is meant to hear.
//!
//! The model sometimes says aloud what it hands to the model behind it: that nobody is waiting, or its note for the
//! owner after the goodbye. The first comes in place of the greeting. The second has no words in the transcript,
//! while the words of what it says to people come a little before its voice. So a voice waits for its words, and the
//! first ones have to be the greeting.

/// Without its voice for this many samples (300 ms), what comes next is something new. All times here are counted in
/// the sound that has come, which goes on while the model is silent: a network that stalls is no pause.
const PAUSE: usize = 14_400;
/// Words that came this shortly before the end of one thing said (200 ms) can already be for the next, if that begins
/// this soon after them (a second).
const EARLY: usize = 9_600;
const SOON: usize = 48_000;
/// How much of the quiet before a voice is kept with it (200 ms): it may begin softly.
const LEAD_IN: usize = 9_600;
/// The most that is kept back: ten seconds. Its words come long before.
const MOST: usize = 480_000;

#[derive(Default)]
pub(super) struct Gate {
    /// How much sound has come, and how much had when the model's last words came and when its voice last sounded.
    now: usize,
    words_at: Option<usize>,
    voice_at: Option<usize>,
    /// What the model says now may be heard.
    open: bool,
    held: Vec<i16>,
}

impl Gate {
    /// What to play now that `pcm` has come. `loud`: it is a voice, not the quiet between two.
    pub(super) fn take(&mut self, pcm: &[i16], loud: bool) -> Option<Vec<i16>> {
        let paused = self.voice_at.is_none_or(|at| self.now - at >= PAUSE);
        if paused && !self.words_for_the_next() {
            // What was kept back and got no words is dropped with the quiet after it.
            self.open = false;
            self.keep(LEAD_IN);
        }
        self.now += pcm.len();
        if loud {
            self.voice_at = Some(self.now);
        }
        if self.open {
            return Some(pcm.to_vec());
        }
        self.held.extend_from_slice(pcm);
        self.keep(MOST);
        None
    }

    /// These words of the model's have come, and it has `greeted` or is doing so. What to play now.
    pub(super) fn said(&mut self, words: &str, greeted: bool) -> Option<Vec<i16>> {
        if !words.contains(char::is_alphanumeric) {
            return None;
        }
        self.words_at = Some(self.now);
        if self.open || !greeted {
            return None;
        }
        self.open = true;
        Some(std::mem::take(&mut self.held)).filter(|held| !held.is_empty())
    }

    /// Whether the last words are for something that is still to be said.
    fn words_for_the_next(&self) -> bool {
        self.words_at
            .is_some_and(|words| self.voice_at.is_none_or(|voice| words >= voice || words + EARLY > voice && self.now <= words + SOON))
    }

    /// Drops all but the last `most` samples of what is kept back.
    fn keep(&mut self, most: usize) {
        let extra = self.held.len().saturating_sub(most);
        self.held.drain(..extra);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 20 ms.
    const FRAME: usize = 960;

    /// So many pieces of a voice, or of quiet; how many of them are played.
    fn takes(gate: &mut Gate, pieces: usize, loud: bool) -> usize {
        (0..pieces).filter(|_| gate.take(&[if loud { 1000 } else { 0 }; FRAME], loud).is_some()).count()
    }

    #[test]
    fn what_comes_before_the_greeting_is_kept_back_until_that_begins() {
        let mut gate = Gate::default();
        assert_eq!(gate.said("Nobody", false), None);
        assert_eq!(takes(&mut gate, 20, true), 0, "it isn't the greeting");
        assert_eq!(takes(&mut gate, 650, false), 0, "13 s of quiet");
        assert_eq!(takes(&mut gate, 3, true), 0);
        let greeting = gate.said("Hello", true).unwrap_or_default();
        assert_eq!(greeting.iter().filter(|x| **x != 0).count(), 3 * FRAME, "all of the greeting, and nothing else");
        assert_eq!(greeting.len(), LEAD_IN + 3 * FRAME);
        assert_eq!(takes(&mut gate, 50, true), 50);
    }

    #[test]
    fn a_voice_waits_for_its_words_and_without_them_is_not_heard() {
        let mut gate = Gate::default();
        assert_eq!(gate.said("Goodbye", true), None);
        takes(&mut gate, 8, false);
        assert_eq!(takes(&mut gate, 20, true), 20, "its words came before it");
        assert_eq!(takes(&mut gate, 14, false), 14);
        assert_eq!(takes(&mut gate, 20, true), 20, "it goes on after a short pause");
        assert_eq!(takes(&mut gate, 50, false), 15, "the quiet that ends it");
        assert_eq!(gate.said(". ", true), None, "no words");
        assert_eq!(takes(&mut gate, 50, true), 0, "nobody is meant to hear this");
        assert_eq!(takes(&mut gate, 50, false), 0);
        assert_eq!(takes(&mut gate, 2, true), 0);
        let late = gate.said("Bye", true).unwrap_or_default();
        assert_eq!(late.iter().filter(|x| **x != 0).count(), 2 * FRAME, "its words came late, and what had none is gone");
    }

    #[test]
    fn words_near_the_end_of_a_voice_are_for_what_follows_at_once_and_not_for_later() {
        for (quiet, heard) in [(20, 10), (200, 0)] {
            let mut gate = Gate::default();
            gate.said("Thanks", true);
            takes(&mut gate, 20, true);
            gate.said("Goodbye", true);
            takes(&mut gate, 8, true);
            takes(&mut gate, quiet, false);
            assert_eq!(takes(&mut gate, 10, true), heard, "after {quiet} pieces of quiet");
        }
    }
}
