//! The down lane's play queue: decoded 48 kHz mono samples between the
//! lane (the transport's thread) and the speaker (its device thread). It
//! decides what plays, and counts what was rendered, dropped, cleared and
//! where the speaker ran dry.
//!
//! Playback starts once [`PRIME`] is queued and starts again the same way
//! after running dry, rather than stutter. A tail shorter than that (the end
//! of a reply, or a whole reply under 40 ms) starts once the speaker has
//! waited [`TAIL_WAIT`] for more. More than [`MAX_QUEUED`] queued (a burst
//! after a stall) skips ahead to [`RESYNC`], so the speaker does not lag for
//! good.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::counters::{AudioCounters, FrameTally, Stage};
use crate::device::lock;

/// Playback starts (and starts again after running dry) at 40 ms queued.
pub const PRIME: usize = 1920;
/// More queued than 250 ms, and playback skips ahead...
pub const MAX_QUEUED: usize = 12_000;
/// ...to the newest 60 ms.
pub const RESYNC: usize = 2880;
/// Audio that comes within 200 ms of the speaker running dry means the
/// stream was starved (an underrun); later, it is a new reply. A heuristic:
/// see `AudioCounts::underruns`.
pub const GAP: usize = 9600;
/// Less than [`PRIME`] queued and nothing more for 60 ms (of the speaker's
/// time): play it anyway, it is the end.
pub const TAIL_WAIT: usize = 2880;

#[derive(Default)]
struct Inner {
    samples: VecDeque<f32>,
    /// The speaker is playing (not waiting for `PRIME`).
    primed: bool,
    /// Samples of silence the speaker gave while less than `PRIME` waited,
    /// since the last push.
    waited: usize,
    /// Samples of silence the speaker got since it ran dry mid-stream.
    dry_for: Option<usize>,
    /// A clear came since the speaker last took samples.
    flushed: bool,
    rendered: FrameTally,
    dropped: FrameTally,
    cleared: FrameTally,
}

/// Shared by the down lane and the speaker thread (or a [`PlayTap`]).
pub(crate) struct PlayQueue {
    inner: Mutex<Inner>,
    counters: Arc<AudioCounters>,
}

/// Lengths only: never the audio.
impl fmt::Debug for PlayQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlayQueue").field("queued", &self.queued()).finish_non_exhaustive()
    }
}

/// What one [`PlayQueue::pop`] gave the speaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Popped {
    /// Samples that were real audio (the rest is silence).
    pub(crate) got: usize,
    /// A clear came since the last pop: the speaker throws away what it
    /// took before and has not written yet.
    pub(crate) flushed: bool,
}

impl PlayQueue {
    pub(crate) fn new(counters: Arc<AudioCounters>) -> Arc<Self> {
        Arc::new(Self { inner: Mutex::default(), counters })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }

    /// Queues decoded samples.
    pub(crate) fn push(&self, pcm: &[f32]) {
        let mut q = self.lock();
        if let Some(dry) = q.dry_for.take()
            && dry < GAP
        {
            self.counters.bump(Stage::Underruns);
        }
        q.waited = 0;
        q.samples.extend(pcm);
        if q.samples.len() > MAX_QUEUED {
            let extra = q.samples.len() - RESYNC;
            q.samples.drain(..extra);
            let frames = q.dropped.add(extra);
            self.counters.add(Stage::DroppedDown, frames);
        }
    }

    /// Throws away everything queued and what the speaker took but has not
    /// written (barge-in); returns how many samples were queued.
    pub(crate) fn clear(&self) -> usize {
        let n = self.drop_all();
        let frames = self.lock().cleared.add(n);
        self.counters.add(Stage::Cleared, frames);
        n
    }

    /// Empties the queue without counting it; returns how many samples.
    pub(crate) fn drop_all(&self) -> usize {
        let mut q = self.lock();
        let n = q.samples.len();
        q.samples.clear();
        q.primed = false;
        q.waited = 0;
        q.dry_for = None;
        q.flushed = true;
        n
    }

    /// The speaker wants `n` samples: `emit` gets up to `n` queued ones;
    /// the speaker plays silence for the rest.
    pub(crate) fn pop(&self, n: usize, mut emit: impl FnMut(f32)) -> Popped {
        let mut q = self.lock();
        let flushed = std::mem::take(&mut q.flushed);
        if !q.primed && !q.samples.is_empty() && (q.samples.len() >= PRIME || q.waited >= TAIL_WAIT) {
            q.primed = true;
        }
        let mut got = 0;
        while q.primed && got < n {
            if let Some(x) = q.samples.pop_front() {
                emit(x);
                got += 1;
            } else {
                // Ran dry: wait for `PRIME` again.
                q.primed = false;
                q.dry_for = Some(0);
            }
        }
        if let Some(dry) = q.dry_for.as_mut() {
            *dry = dry.saturating_add(n - got);
        }
        if !q.primed && !q.samples.is_empty() {
            q.waited = q.waited.saturating_add(n - got);
        }
        let frames = q.rendered.add(got);
        self.counters.add(Stage::Rendered, frames);
        Popped { got, flushed }
    }

    /// Samples waiting to play.
    pub(crate) fn queued(&self) -> usize {
        self.lock().samples.len()
    }
}

/// A fake speaker for tests: takes what the down lane queued, as a device
/// would, when the test asks.
#[derive(Debug, Clone)]
pub struct PlayTap {
    pub(crate) queue: Arc<PlayQueue>,
}

/// Lengths only: never the audio.
impl fmt::Debug for Inner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inner").field("queued", &self.samples.len()).field("primed", &self.primed).finish_non_exhaustive()
    }
}

impl PlayTap {
    /// What the speaker would play next: `n` samples at 48 kHz, silence
    /// where nothing was queued (or playback is not primed yet).
    #[must_use]
    pub fn pull(&self, n: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(n);
        self.queue.pop(n, |x| out.push(x));
        out.resize(n, 0.0);
        out
    }

    /// Samples waiting to play.
    #[must_use]
    pub fn queued(&self) -> usize {
        self.queue.queued()
    }
}

#[cfg(test)]
#[allow(clippy::cast_precision_loss)] // sample values that count up
mod tests {
    use super::*;
    use crate::FRAME;

    fn tap() -> (Arc<PlayQueue>, PlayTap, Arc<AudioCounters>) {
        let counters = Arc::new(AudioCounters::default());
        let queue = PlayQueue::new(counters.clone());
        (queue.clone(), PlayTap { queue }, counters)
    }

    #[test]
    fn waits_for_forty_ms_then_plays_in_order() {
        let (q, tap, c) = tap();
        let a: Vec<f32> = (0..FRAME).map(|i| i as f32).collect();
        q.push(&a);
        assert_eq!(tap.pull(FRAME), vec![0.0; FRAME], "20 ms is not enough to start");
        q.push(&a);
        assert_eq!(tap.pull(FRAME), a);
        assert_eq!(tap.pull(FRAME), a);
        assert_eq!(c.snapshot().rendered, 2);
        assert_eq!(c.snapshot().underruns, 0);
    }

    #[test]
    fn running_dry_then_more_soon_is_an_underrun_and_much_later_is_not() {
        let (q, tap, c) = tap();
        q.push(&[0.5; PRIME]);
        let _ = tap.pull(PRIME + FRAME);
        q.push(&[0.5; PRIME]);
        assert_eq!(c.snapshot().underruns, 1, "starved 20 ms mid-stream");
        let _ = tap.pull(PRIME);
        let _ = tap.pull(GAP);
        q.push(&[0.5; PRIME]);
        assert_eq!(c.snapshot().underruns, 1, "200 ms of silence: a new reply");
    }

    #[test]
    fn a_burst_past_250_ms_keeps_the_newest_60_ms() {
        let (q, tap, c) = tap();
        let burst: Vec<f32> = (0..MAX_QUEUED + 960).map(|i| i as f32).collect();
        q.push(&burst);
        assert_eq!(tap.queued(), RESYNC);
        assert_eq!(tap.pull(1)[0], (MAX_QUEUED + 960 - RESYNC) as f32, "the newest stays");
        assert_eq!(c.snapshot().dropped_down, ((MAX_QUEUED + 960 - RESYNC) / FRAME) as u64);
    }

    #[test]
    fn clear_drops_everything_and_counts_it_apart() {
        let (q, tap, c) = tap();
        q.push(&vec![0.5; FRAME * 5]);
        let _ = tap.pull(FRAME);
        assert_eq!(q.clear(), FRAME * 4);
        assert_eq!(tap.pull(FRAME), vec![0.0; FRAME]);
        q.push(&[0.5; FRAME]);
        let s = c.snapshot();
        assert_eq!((s.cleared, s.rendered, s.dropped_down, s.underruns), (4, 1, 0, 0), "a clear is not a drop or an underrun");
    }

    #[test]
    fn a_clear_tells_the_speaker_once_to_drop_what_it_holds() {
        let (q, _tap, _) = tap();
        q.push(&[0.5; PRIME]);
        assert!(!q.pop(FRAME, |_| {}).flushed);
        q.clear();
        assert_eq!(q.pop(FRAME, |_| {}), Popped { got: 0, flushed: true });
        assert!(!q.pop(FRAME, |_| {}).flushed, "once");
    }

    #[test]
    fn a_reply_shorter_than_40_ms_plays_after_60_ms() {
        let (q, tap, c) = tap();
        q.push(&[0.5; 1440]);
        let mut silent = 0;
        while tap.pull(480)[0] == 0.0 {
            silent += 480;
            assert!(silent <= TAIL_WAIT, "still waiting after {silent} samples");
        }
        assert_eq!(silent, TAIL_WAIT, "it waited 60 ms for more first");
        let _ = tap.pull(FRAME);
        assert_eq!(tap.queued(), 0, "all of it played");
        assert_eq!(c.snapshot().rendered, 1);
    }

    #[test]
    fn the_last_piece_of_a_reply_plays_after_a_short_wait() {
        let (q, tap, c) = tap();
        q.push(&[0.5; PRIME * 2]);
        let _ = tap.pull(PRIME * 2 + FRAME);
        // The last 20 ms comes late: the speaker ran dry first.
        q.push(&[0.25; FRAME]);
        let mut waited = 0;
        loop {
            let got = tap.pull(FRAME);
            if got[0] != 0.0 {
                assert!(got.iter().all(|&v| (v - 0.25).abs() < 1e-6));
                break;
            }
            waited += FRAME;
            assert!(waited <= TAIL_WAIT, "the tail never played");
        }
        assert_eq!(waited, TAIL_WAIT);
        assert_eq!(c.snapshot().rendered, 5);
    }

    #[test]
    fn the_queue_prints_lengths_not_audio() {
        let (q, tap, _) = tap();
        q.push(&[0.123; 5]);
        let shown = format!("{q:?} {tap:?}");
        assert!(shown.contains("queued: 5") && !shown.contains("0.123"), "{shown}");
    }
}
