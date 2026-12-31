//! What the model hears: one frame every 20 ms, whatever comes from the camera.

use std::time::{Duration, Instant};

use crate::Samples;

/// One frame at 48 kHz.
const FRAME: usize = 960;
const FRAME_TIME: Duration = Duration::from_millis(20);
/// Sound waits until there is this much of it, so that blocks which come late leave no holes.
const CUSHION: usize = 3 * FRAME;
/// Past this much waiting sound the oldest goes: the model would hear the visitor too late.
const MOST: usize = 15 * FRAME;
/// After a stall this long the frames that were missed are left out.
const STALL: Duration = Duration::from_millis(200);

pub(super) struct Microphone {
    samples: Option<Samples>,
    waiting: Vec<i16>,
    flowing: bool,
    /// Most recent real frame, including silence from the RTC track. Synthetic
    /// padding and muted audio must never keep a movement permit alive.
    pub(super) heard: Option<Instant>,
    next: Instant,
}

impl Microphone {
    pub(super) fn new(samples: Option<Samples>, now: Instant) -> Microphone {
        Microphone { samples, waiting: Vec::new(), flowing: false, heard: None, next: now }
    }

    /// Hands `send` the frames that are due by `now`: silence while `muted` or when nothing came. What
    /// is heard while muted is gone.
    pub(super) fn frames(&mut self, now: Instant, muted: bool, mut send: impl FnMut(&[i16])) {
        if let Some(samples) = &mut self.samples {
            samples.read(&mut self.waiting);
        }
        if muted {
            self.waiting.clear();
            self.heard = None;
        } else if self.waiting.len() > MOST {
            self.waiting.drain(..self.waiting.len() - CUSHION);
        }
        if now.saturating_duration_since(self.next) > STALL {
            self.next = now;
        }
        while self.next <= now {
            self.next += FRAME_TIME;
            self.flowing = self.waiting.len() >= if self.flowing { FRAME } else { CUSHION };
            if self.flowing {
                self.heard = Some(now);
                send(&self.waiting[..FRAME]);
                self.waiting.drain(..FRAME);
            } else {
                send(&[0; FRAME]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_in;

    #[test]
    fn frames_go_on_through_silence_muting_and_stalls() {
        let (host, samples) = audio_in(48_000);
        let start = Instant::now();
        let mut microphone = Microphone::new(Some(samples), start);
        let mut at = |ms: u64, muted: bool| {
            let mut loud = Vec::new();
            microphone.frames(start + Duration::from_millis(ms), muted, |frame| loud.push(frame[FRAME / 2] != 0));
            loud
        };
        assert_eq!(at(0, false), [false]);
        assert!(at(10, false).is_empty(), "nothing is due");
        host.push(&[500; CUSHION + 1]);
        assert_eq!(at(40, false), [true, true]);
        host.push(&[500; 2 * FRAME]);
        assert_eq!(at(60, true), [false]);
        assert_eq!(at(80, false), [false], "what was heard while muted is gone");
        assert_eq!(at(5000, false), [false], "a stall is not made up for");
        assert_eq!(at(5020, false), [false]);
    }
}
