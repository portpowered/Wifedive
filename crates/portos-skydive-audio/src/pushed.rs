//! Samples a host pushes (Skydive part 2, 5.2): a mixer, a robot's microphone, a WebRTC peer. The
//! host pushes 16-bit mono at its own rate into a [`Pusher`]; the samples are resampled to 48 kHz
//! as they come and wait in a bounded queue for the up lane, which reads them through the
//! [`PushedSource`] like any [`PcmSource`].
//!
//! Nothing pushed means nothing sent: the source never fills a gap with silence, which the server
//! would take for a quiet user (the microphone lane does the same while its device is gone). The
//! queue holds [`CAPACITY`] at most; past that the oldest samples go (counted in
//! [`Pusher::dropped`]), so a host pushing faster than real time, or a lane not yet connected,
//! never grows memory without bound.
//!
//! **A pause keeps time.** When the host stops pushing and goes on later, the source reports the
//! time that went by with nothing ([`PcmSource::take_gap`]), so the up lane's RTP time moves on by
//! it and stays on the session clock, as it does over a microphone that was gone. The source keeps
//! that time from its first read (the lane reads only once the call is connected), so a host that
//! starts pushing late is placed in time too. Reads that come up empty for less than [`GAP`] are
//! the host's own jitter, not a pause.
//!
//! What comes after a pause may be new audio (the host was quiet) or a backlog (the host stalled
//! and now catches up, in one push or in pieces). The two look alike at first, so the source holds
//! what comes until the time with nothing settles: until it has not shrunk by more than a frame for
//! [`GAP`] (or is gone). Then it gives the pause, only the wall time no audio covered, and what it
//! held, at once. The RTP time (pauses plus samples) so keeps to the wall clock either way; the
//! cost is that the first [`GAP`] of audio after a pause goes up that much late.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::device::lock;
use crate::resample::Linear;
use crate::source::PcmSource;
use crate::{AudioError, NS_PER_S, RATE};

/// The most 48 kHz samples waiting for the lane: one second.
pub const CAPACITY: usize = RATE as usize;
/// Longer than this past the end of what was read, with nothing new, is a pause: three 20 ms
/// frames, so a host's 20 ms blocks may come up to two late (a busy machine) without one. A pause
/// shorter than this is not counted; the stream is then behind the clock by at most this much.
pub const GAP: Duration = Duration::from_millis(60);
/// After a pause, the time with nothing has settled once it has not shrunk by more than this
/// (a frame: the host's own jitter) for [`GAP`].
const SETTLED: Duration = Duration::from_millis(20);
/// Full scale of a 16-bit sample.
const FULL_SCALE: f32 = 32_768.0;

struct Shared {
    resampler: Linear,
    queue: VecDeque<f32>,
}

/// The host's end: push 16-bit mono samples at the rate given to [`pushed`].
pub struct Pusher {
    shared: Arc<Mutex<Shared>>,
    dropped: Arc<AtomicU64>,
    rate: u32,
}

/// The lane's end: what was pushed, at 48 kHz.
pub struct PushedSource {
    shared: Arc<Mutex<Shared>>,
    clock: Clock,
    /// The pause before the samples the last read gave, not yet taken.
    gap: u64,
}

/// Where the source is on the wall clock.
enum Clock {
    /// Before the first read (and after a discard).
    Off,
    /// What was given so far ends at `end`.
    Running { end: Instant },
    /// A pause: what was given ends at `from`; what came since waits in `held` until the time
    /// with nothing settles.
    Settling {
        from: Instant,
        held: Vec<f32>,
        /// The least time with nothing seen: what the pause is booked as.
        least: Duration,
        /// The time with nothing when it last shrank by more than [`SETTLED`], and when.
        mark: Duration,
        since: Instant,
    },
}

/// `n` samples at 48 kHz as a duration.
fn duration_of(n: usize) -> Duration {
    Duration::from_nanos(u64::try_from(n as u128 * u128::from(NS_PER_S) / u128::from(RATE)).unwrap_or(u64::MAX))
}

/// A duration as 48 kHz samples.
fn samples_in(d: Duration) -> u64 {
    u64::try_from(d.as_nanos() * u128::from(RATE) / u128::from(NS_PER_S)).unwrap_or(u64::MAX)
}

/// A pusher taking mono samples at `rate` (Hz; 0 is taken as 1) and the source the up lane reads
/// them from at 48 kHz.
#[must_use]
pub fn pushed(rate: u32) -> (Pusher, PushedSource) {
    let shared = Arc::new(Mutex::new(Shared { resampler: Linear::new(rate, RATE), queue: VecDeque::with_capacity(CAPACITY) }));
    (Pusher { shared: shared.clone(), dropped: Arc::default(), rate: rate.max(1) }, PushedSource { shared, clock: Clock::Off, gap: 0 })
}

impl Pusher {
    /// Resamples `samples` to 48 kHz and queues them for the lane. Never blocks on the lane (it
    /// holds the queue's lock only to take what is there); drops the oldest samples past
    /// [`CAPACITY`].
    pub fn push(&self, samples: &[i16]) {
        let mut shared = lock(&self.shared);
        let Shared { resampler, queue } = &mut *shared;
        for &s in samples {
            resampler.push(f32::from(s) / FULL_SCALE, |y| queue.push_back(y));
        }
        let over = queue.len().saturating_sub(CAPACITY);
        if over > 0 {
            queue.drain(..over);
            self.dropped.fetch_add(over as u64, Ordering::Relaxed);
        }
    }

    /// The rate the host pushes at.
    #[must_use]
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// 48 kHz samples dropped because the queue was full.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// The rate only: never the audio.
impl std::fmt::Debug for Pusher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pusher").field("rate", &self.rate).field("dropped", &self.dropped()).finish_non_exhaustive()
    }
}

/// How much waits (queued and held) and the pause not yet taken only: never the audio.
impl std::fmt::Debug for PushedSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let queued = lock(&self.shared).queue.len() + self.held();
        f.debug_struct("PushedSource").field("queued", &queued).field("gap", &self.gap).finish_non_exhaustive()
    }
}

impl PushedSource {
    /// Another source over the same queue, its clock off (the next read starts it): for a call
    /// made again, whose new up lane reads what the same [`Pusher`] pushes. Only one source should
    /// read at a time; what this one held after a pause stays with it.
    #[must_use]
    pub fn again(&self) -> Self {
        Self { shared: self.shared.clone(), clock: Clock::Off, gap: 0 }
    }

    /// Samples held after a pause.
    fn held(&self) -> usize {
        match &self.clock {
            Clock::Settling { held, .. } => held.len(),
            Clock::Off | Clock::Running { .. } => 0,
        }
    }

    /// [`PcmSource::read`] at `now`: takes what was pushed, holding it after a pause until the
    /// pause is known.
    fn read_at(&mut self, now: Instant, out: &mut Vec<f32>) {
        let start = out.len();
        out.extend(lock(&self.shared).queue.drain(..));
        let n = out.len() - start;
        match &mut self.clock {
            Clock::Off => {
                // The first read starts the clock: what it gives was pushed just now.
                self.clock = Clock::Running { end: now };
            }
            Clock::Running { end } => {
                if n == 0 {
                    return;
                }
                if now.saturating_duration_since(*end) <= GAP {
                    *end += duration_of(n);
                    return;
                }
                // A pause: hold what came until it is known how much of it is a backlog.
                let from = *end;
                let held = out.split_off(start);
                let nothing = now.saturating_duration_since(from + duration_of(held.len()));
                self.clock = Clock::Settling { from, held, least: nothing, mark: nothing, since: now };
                self.settle(now, out);
            }
            Clock::Settling { from, held, least, mark, since } => {
                held.extend(out.drain(start..));
                // The wall time since the audio ran out that what came since does not cover.
                let nothing = now.saturating_duration_since(*from + duration_of(held.len()));
                *least = (*least).min(nothing);
                if nothing + SETTLED < *mark {
                    (*mark, *since) = (nothing, now);
                }
                self.settle(now, out);
            }
        }
    }

    /// Gives the pause and what was held once the time with nothing has settled (or is gone).
    fn settle(&mut self, now: Instant, out: &mut Vec<f32>) {
        let Clock::Settling { from, held, least, since, .. } = &mut self.clock else {
            return;
        };
        if !least.is_zero() && now.saturating_duration_since(*since) < GAP {
            return;
        }
        let gap = samples_in(*least);
        let end = *from + duration_of(usize::try_from(gap).unwrap_or(usize::MAX)) + duration_of(held.len());
        self.gap += gap;
        out.append(held);
        self.clock = Clock::Running { end };
    }
}

impl PcmSource for PushedSource {
    fn read(&mut self, out: &mut Vec<f32>) -> Result<(), AudioError> {
        self.read_at(Instant::now(), out);
        Ok(())
    }

    /// Empties the queue and what is held (before the call connects) and forgets the clock: the
    /// next read starts it.
    fn discard(&mut self) -> usize {
        let n = {
            let mut shared = lock(&self.shared);
            let n = shared.queue.len();
            shared.queue.clear();
            n
        };
        let n = n + self.held();
        self.clock = Clock::Off;
        self.gap = 0;
        n
    }

    fn take_gap(&mut self) -> u64 {
        std::mem::take(&mut self.gap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(source: &mut PushedSource) -> Vec<f32> {
        let mut out = Vec::new();
        source.read(&mut out).unwrap();
        out
    }

    #[test]
    fn a_second_at_16k_is_a_second_at_48k() {
        let (pusher, mut source) = pushed(16_000);
        for _ in 0..50 {
            pusher.push(&[1000; 320]);
        }
        let out = read(&mut source);
        assert!(out.len().abs_diff(48_000) <= 3, "{}", out.len());
        assert_eq!(read(&mut source), Vec::<f32>::new(), "read once");
    }

    #[test]
    fn samples_are_scaled_to_full_scale() {
        let (pusher, mut source) = pushed(RATE);
        pusher.push(&[16_384, -32_768, 0]);
        assert_eq!(read(&mut source), [0.0, 0.5, -1.0], "48 kHz passes through, one sample late");
    }

    #[test]
    fn nothing_pushed_reads_nothing() {
        let (_pusher, mut source) = pushed(16_000);
        assert_eq!(read(&mut source), Vec::<f32>::new());
    }

    #[test]
    fn a_full_queue_drops_the_oldest_and_counts() {
        let (pusher, mut source) = pushed(RATE);
        pusher.push(&vec![1; CAPACITY]);
        pusher.push(&[2; 10]);
        assert_eq!(pusher.dropped(), 10);
        let out = read(&mut source);
        assert_eq!(out.len(), CAPACITY);
        assert_eq!(out[CAPACITY - 1], 2.0 / FULL_SCALE, "the newest kept");
    }

    #[test]
    fn discard_empties_and_counts() {
        let (pusher, mut source) = pushed(RATE);
        pusher.push(&[5; 100]);
        assert_eq!(source.discard(), 100);
        assert_eq!(read(&mut source), Vec::<f32>::new());
    }

    /// 20 ms at 16 kHz.
    const BLOCK: [i16; 320] = [1000; 320];

    fn ms(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    fn read_at(source: &mut PushedSource, at: Instant) -> usize {
        let mut out = Vec::new();
        source.read_at(at, &mut out);
        out.len()
    }

    #[test]
    fn steady_blocks_with_jitter_are_no_pause() {
        let (pusher, mut source) = pushed(16_000);
        let t0 = Instant::now();
        read_at(&mut source, t0);
        // A block every 20 ms, each read up to 15 ms late, some reads empty between.
        for (i, late) in (1..=50u64).zip([0, 5, 15, 2, 10].into_iter().cycle()) {
            pusher.push(&BLOCK);
            read_at(&mut source, ms(t0, i * 20 + late));
            read_at(&mut source, ms(t0, i * 20 + late + 3));
        }
        assert_eq!(source.take_gap(), 0);
    }

    /// 20 ms at 48 kHz.
    const FRAME: usize = 960;

    #[test]
    fn a_pause_is_given_once_as_the_time_with_nothing() {
        let (pusher, mut source) = pushed(16_000);
        let t0 = Instant::now();
        read_at(&mut source, t0);
        for i in 1..=5 {
            pusher.push(&BLOCK);
            read_at(&mut source, ms(t0, i * 20));
        }
        assert_eq!(source.take_gap(), 0);
        // Nothing from 100 ms to 300 ms; then a block every 20 ms again from 320 ms.
        assert_eq!(read_at(&mut source, ms(t0, 200)), 0);
        let mut held = 0;
        for at in [320, 340, 360] {
            pusher.push(&BLOCK);
            held += read_at(&mut source, ms(t0, at));
        }
        assert_eq!((held, source.take_gap()), (0, 0), "held until the pause is known");
        pusher.push(&BLOCK);
        let given = read_at(&mut source, ms(t0, 380));
        assert!(given.abs_diff(4 * FRAME) <= 3, "all four blocks at once: {given}");
        let gap = source.take_gap();
        assert!(gap.abs_diff(9_600) <= 3, "200 ms: {gap}");
        assert_eq!(source.take_gap(), 0, "given once");
        pusher.push(&BLOCK);
        assert!(read_at(&mut source, ms(t0, 400)).abs_diff(FRAME) <= 3, "back to steady: given as it comes");
        assert_eq!(source.take_gap(), 0);
    }

    #[test]
    fn the_first_read_starts_the_clock() {
        let (pusher, mut source) = pushed(16_000);
        let t0 = Instant::now();
        read_at(&mut source, t0);
        pusher.push(&BLOCK);
        read_at(&mut source, ms(t0, 300));
        read_at(&mut source, ms(t0, 360));
        let gap = source.take_gap();
        assert!(gap.abs_diff(13_440) <= 3, "the host started 280 ms after the lane: {gap}");
    }

    /// A host that blocks 20 ms of audio each (block `i` covers `20(i-1)..20i` ms) for 500 ms and
    /// stalls from 100 ms to 300 ms, pushing block `i` at `pushed_at(i)`; the lane reads every 5 ms.
    /// Returns the RTP time the stream moved on by (samples given plus pauses) and how much of it
    /// was pauses.
    fn stall(pushed_at: impl Fn(u64) -> u64) -> (u64, u64) {
        let (pusher, mut source) = pushed(16_000);
        let t0 = Instant::now();
        let (mut moved, mut paused, mut next) = (0, 0, 1);
        for at in (0..=600).step_by(5) {
            while next <= 25 && pushed_at(next) <= at {
                pusher.push(&BLOCK);
                next += 1;
            }
            moved += read_at(&mut source, ms(t0, at)) as u64;
            let gap = source.take_gap();
            (moved, paused) = (moved + gap, paused + gap);
        }
        (moved, paused)
    }

    #[test]
    fn a_backlog_in_pieces_keeps_time_as_one_push_does() {
        let live = |i: u64| i * 20;
        // The stall's backlog (blocks 6 to 15) in one push at 300 ms; then live.
        let one = stall(|i| if (6..=15).contains(&i) { 300 } else { live(i) });
        // The same backlog in pieces, one block every 5 ms from 300 ms; the host catches up on
        // the two blocks it captured meanwhile, then goes on live from block 18.
        let pieces = stall(|i| match i {
            6..=17 => 300 + (i - 6) * 5,
            _ => live(i),
        });
        // 25 blocks over 500 ms: the stream moved on by about the wall time, the stall booked
        // as (almost) no pause, and the same whichever way the backlog came.
        for (how, (moved, paused)) in [("one push", one), ("pieces", pieces)] {
            assert!(moved.abs_diff(24_000) <= 480, "{how}: moved {moved} for 24000 of wall time");
            assert!(paused <= 480, "{how}: a backlog is no pause: {paused}");
        }
        assert!(one.0.abs_diff(pieces.0) <= 480, "one push {one:?}, pieces {pieces:?}");
    }

    #[test]
    fn a_pause_with_no_backlog_still_books_the_time_with_nothing() {
        // The host was quiet from 100 ms to 300 ms (its blocks 6 to 15 never existed): the
        // stream still moves on by the wall time, the pause as a pause.
        let (pusher, mut source) = pushed(16_000);
        let t0 = Instant::now();
        let (mut moved, mut paused) = (0, 0);
        for at in (0..=600).step_by(5) {
            if at % 20 == 0 && at > 0 && at <= 500 && !(120..=300).contains(&at) {
                pusher.push(&BLOCK);
            }
            moved += read_at(&mut source, ms(t0, at)) as u64;
            let gap = source.take_gap();
            (moved, paused) = (moved + gap, paused + gap);
        }
        assert!(paused.abs_diff(9_600) <= 480, "200 ms: {paused}");
        assert!(moved.abs_diff(24_000) <= 480, "moved {moved} for 24000 of wall time");
    }

    #[test]
    fn a_discard_forgets_the_clock() {
        let (pusher, mut source) = pushed(16_000);
        let t0 = Instant::now();
        read_at(&mut source, t0);
        source.discard();
        read_at(&mut source, ms(t0, 500));
        pusher.push(&BLOCK);
        read_at(&mut source, ms(t0, 520));
        assert_eq!(source.take_gap(), 0, "the clock started again at the read after the discard");
    }

    #[test]
    fn again_reads_the_same_queue_with_its_own_clock() {
        let (pusher, template) = pushed(16_000);
        let t0 = Instant::now();
        // A first attempt reads, then is stopped (its source dropped) 500 ms in.
        let mut first = template.again();
        read_at(&mut first, t0);
        pusher.push(&BLOCK);
        assert!(read_at(&mut first, ms(t0, 20)).abs_diff(FRAME) <= 3);
        drop(first);
        // The second attempt's source hears what the same pusher pushes next, on a clock of its
        // own: no pause booked for the time between the attempts.
        let mut second = template.again();
        read_at(&mut second, ms(t0, 500));
        pusher.push(&BLOCK);
        assert!(read_at(&mut second, ms(t0, 520)).abs_diff(FRAME) <= 3);
        assert_eq!(second.take_gap(), 0);
        assert_eq!(read(&mut template.again()), Vec::<f32>::new(), "read once, by whichever source");
    }

    #[test]
    fn debug_shows_counts_not_audio() {
        let (pusher, source) = pushed(RATE);
        pusher.push(&[7; 16]);
        assert_eq!(format!("{pusher:?}"), "Pusher { rate: 48000, dropped: 0, .. }");
        assert_eq!(format!("{source:?}"), "PushedSource { queued: 16, gap: 0, .. }");
    }
}
