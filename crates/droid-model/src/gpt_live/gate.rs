//! Keeps back what the voice model says and nobody at the camera is meant to hear.
//!
//! The model sometimes says aloud what it hands to the model behind it: that nobody is waiting, or its note for the
//! owner after the goodbye. The first comes in place of the greeting. The second has no words in the transcript,
//! while the words of what it says to people come a little before its voice. So a voice waits for its words, and the
//! first ones have to be the greeting.

use std::time::{Duration, Instant};

/// Without its voice for this long, what comes next is something new.
const PAUSE: Duration = Duration::from_millis(300);
/// Words that came this shortly before the end of one thing said are already for the next.
const AHEAD: Duration = Duration::from_millis(200);
/// How much of the quiet before a voice is kept with it, in samples (200 ms): it may begin softly.
const LEAD_IN: usize = 9_600;
/// The most that is kept back, in samples: ten seconds. Its words come long before.
const MOST: usize = 480_000;

#[derive(Default)]
pub(super) struct Gate {
    /// When the model's last words came, and when its voice last sounded.
    words_at: Option<Instant>,
    voice_at: Option<Instant>,
    /// What the model says now may be heard.
    open: bool,
    held: Vec<i16>,
}

impl Gate {
    /// What to play now that `pcm` has come. `loud`: it is a voice, not the quiet between two.
    pub(super) fn take(&mut self, pcm: &[i16], loud: bool, now: Instant) -> Option<Vec<i16>> {
        let paused = self.voice_at.is_none_or(|at| now.saturating_duration_since(at) >= PAUSE);
        if paused && self.words_at.map(|at| at + AHEAD) <= self.voice_at {
            // What was kept back and got no words is dropped with the quiet after it.
            self.open = false;
            let extra = self.held.len().saturating_sub(LEAD_IN);
            self.held.drain(..extra);
        }
        if loud {
            self.voice_at = Some(now);
        }
        if self.open {
            return Some(pcm.to_vec());
        }
        if self.held.len() < MOST {
            self.held.extend_from_slice(pcm);
        }
        None
    }

    /// Words of the model's have come, and it has `greeted` or is doing so. What to play now.
    pub(super) fn said(&mut self, greeted: bool, now: Instant) -> Option<Vec<i16>> {
        self.words_at = Some(now);
        if self.open || !greeted {
            return None;
        }
        self.open = true;
        Some(std::mem::take(&mut self.held)).filter(|held| !held.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn what_comes_before_the_greeting_is_kept_back_until_that_begins() {
        let (mut gate, now) = (Gate::default(), Instant::now());
        assert_eq!(gate.said(false, now), None);
        assert_eq!(gate.take(&[1], true, now), None);
        assert_eq!(gate.take(&[2], false, now + MS), None);
        assert_eq!(gate.said(true, now + MS * 2), Some(vec![1, 2]), "nothing of the greeting is lost");
        assert_eq!(gate.take(&[3], true, now + MS * 3), Some(vec![3]));
    }

    #[test]
    fn a_voice_waits_for_its_words_and_without_them_is_not_heard() {
        let (mut gate, now) = (Gate::default(), Instant::now());
        let at = |ms: u32| now + MS * ms;
        assert_eq!(gate.said(true, at(0)), None);
        assert_eq!(gate.take(&[1], true, at(100)), Some(vec![1]), "its words came before it");
        assert_eq!(gate.said(true, at(140)), None);
        assert_eq!(gate.take(&[2], true, at(350)), Some(vec![2]), "it goes on");
        assert_eq!(gate.take(&[3], false, at(640)), Some(vec![3]), "with a short pause");
        assert_eq!(gate.take(&[4], false, at(700)), None, "the words from before are not for what comes now");
        assert_eq!(gate.take(&[5], true, at(720)), None);
        assert_eq!(gate.take(&vec![0; LEAD_IN], false, at(1100)), None);
        assert_eq!(gate.take(&[6], true, at(1200)), None);
        let late = gate.said(true, at(1300)).unwrap_or_default();
        assert_eq!((late.len(), late.last()), (LEAD_IN + 1, Some(&6)), "its words came late, and what had none is gone");
    }
}
