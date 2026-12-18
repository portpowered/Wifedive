//! Per-stage audio counters: tell absent
//! remote media from silence, drops and a sink failure before asserting
//! barge-in timings. One [`AudioCounters`] is shared by both lanes and their
//! device threads; [`AudioCounters::snapshot`] reads it from anywhere.
//!
//! Every count is in 20 ms frames (960 samples at 48 kHz) or packets, so the
//! stages compare directly. Counts only: no audio content.

use std::sync::atomic::{AtomicU64, Ordering};

/// The live counters. Cheap to bump from any thread.
#[derive(Debug, Default)]
pub struct AudioCounters {
    captured: AtomicU64,
    encoded: AtomicU64,
    sent: AtomicU64,
    received: AtomicU64,
    decoded: AtomicU64,
    rendered: AtomicU64,
    dropped_up: AtomicU64,
    dropped_down: AtomicU64,
    dropped_no_device: AtomicU64,
    underruns: AtomicU64,
    cleared: AtomicU64,
    glitches: AtomicU64,
}

/// What the counters held at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AudioCounts {
    /// Up: 20 ms frames taken from the microphone or the WAV source.
    pub captured: u64,
    /// Up: Opus packets made from them.
    pub encoded: u64,
    /// Up: packets the transport took.
    pub sent: u64,
    /// Down: Opus packets the transport handed over.
    pub received: u64,
    /// Down: packets that decoded.
    pub decoded: u64,
    /// Down: 20 ms frames of decoded audio the speaker took (silence it was
    /// given while nothing was queued is not counted).
    pub rendered: u64,
    /// Up: 20 ms frames or packets lost on the way: a full microphone queue
    /// (the worker polled too late), a packet the transport refused.
    pub dropped_up: u64,
    /// Down: a packet that did not decode, or 20 ms frames skipped because
    /// more than 250 ms was queued (a burst after a stall).
    pub dropped_down: u64,
    /// Down: 20 ms frames decoded while the speaker was gone (lost, absent
    /// or reopening), and what was queued when it went.
    pub dropped_no_device: u64,
    /// Down: the speaker ran dry in the middle of a stream. A heuristic:
    /// more audio that comes within 200 ms of running dry is the same reply,
    /// starved; later, it is a new reply and the end of the last one was no
    /// underrun. A reply that pauses longer than 200 ms mid-sentence is not
    /// counted, and a new reply within 200 ms of the last one is.
    pub underruns: u64,
    /// Down: 20 ms frames thrown away by [`crate::AudioDown::clear`] (barge-in).
    pub cleared: u64,
    /// Up: gaps the microphone reported (`AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY`,
    /// a glitch in the audio engine). The gap is filled with silence, so the
    /// RTP time keeps up with capture time.
    pub glitches: u64,
}

/// Which counter to bump.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    Captured,
    Encoded,
    Sent,
    Received,
    Decoded,
    Rendered,
    DroppedUp,
    DroppedDown,
    DroppedNoDevice,
    Underruns,
    Cleared,
    Glitches,
}

impl AudioCounters {
    fn cell(&self, stage: Stage) -> &AtomicU64 {
        match stage {
            Stage::Captured => &self.captured,
            Stage::Encoded => &self.encoded,
            Stage::Sent => &self.sent,
            Stage::Received => &self.received,
            Stage::Decoded => &self.decoded,
            Stage::Rendered => &self.rendered,
            Stage::DroppedUp => &self.dropped_up,
            Stage::DroppedDown => &self.dropped_down,
            Stage::DroppedNoDevice => &self.dropped_no_device,
            Stage::Underruns => &self.underruns,
            Stage::Cleared => &self.cleared,
            Stage::Glitches => &self.glitches,
        }
    }

    pub(crate) fn add(&self, stage: Stage, n: u64) {
        if n > 0 {
            self.cell(stage).fetch_add(n, Ordering::Relaxed);
        }
    }

    pub(crate) fn bump(&self, stage: Stage) {
        self.add(stage, 1);
    }

    /// The counts now. Each is read on its own: a snapshot taken while the
    /// lanes run can be a frame apart between stages.
    #[must_use]
    pub fn snapshot(&self) -> AudioCounts {
        let get = |stage| self.cell(stage).load(Ordering::Relaxed);
        AudioCounts {
            captured: get(Stage::Captured),
            encoded: get(Stage::Encoded),
            sent: get(Stage::Sent),
            received: get(Stage::Received),
            decoded: get(Stage::Decoded),
            rendered: get(Stage::Rendered),
            dropped_up: get(Stage::DroppedUp),
            dropped_down: get(Stage::DroppedDown),
            dropped_no_device: get(Stage::DroppedNoDevice),
            underruns: get(Stage::Underruns),
            cleared: get(Stage::Cleared),
            glitches: get(Stage::Glitches),
        }
    }
}

/// Counts samples and turns them into whole 20 ms frames for a counter,
/// keeping the remainder for next time.
#[derive(Debug, Default)]
pub(crate) struct FrameTally(usize);

impl FrameTally {
    /// Adds `samples`; returns the whole frames they complete.
    pub(crate) fn add(&mut self, samples: usize) -> u64 {
        self.0 += samples;
        let frames = self.0 / crate::FRAME;
        self.0 %= crate::FRAME;
        frames as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_stage_counts_on_its_own() {
        let c = AudioCounters::default();
        for (i, stage) in [
            Stage::Captured,
            Stage::Encoded,
            Stage::Sent,
            Stage::Received,
            Stage::Decoded,
            Stage::Rendered,
            Stage::DroppedUp,
            Stage::DroppedDown,
            Stage::DroppedNoDevice,
            Stage::Underruns,
            Stage::Cleared,
            Stage::Glitches,
        ]
        .into_iter()
        .enumerate()
        {
            c.add(stage, i as u64 + 1);
        }
        let s = c.snapshot();
        let got = [
            s.captured,
            s.encoded,
            s.sent,
            s.received,
            s.decoded,
            s.rendered,
            s.dropped_up,
            s.dropped_down,
            s.dropped_no_device,
            s.underruns,
            s.cleared,
            s.glitches,
        ];
        assert_eq!(got, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    }

    #[test]
    fn a_tally_keeps_the_remainder() {
        let mut t = FrameTally::default();
        assert_eq!(t.add(500), 0);
        assert_eq!(t.add(500), 1);
        assert_eq!(t.add(960 * 3 - 40), 3);
        assert_eq!(t.add(0), 0);
    }
}
