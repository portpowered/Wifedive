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
    /// Where on the wall clock what was read so far ends; `None` before the first read (and
    /// after a discard).
    end: Option<Instant>,
    /// The pause before the samples the last read gave, not yet taken.
    gap: u64,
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
    (Pusher { shared: shared.clone(), dropped: Arc::default(), rate: rate.max(1) }, PushedSource { shared, end: None, gap: 0 })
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

/// The queue's length and the pause not yet taken only: never the audio.
impl std::fmt::Debug for PushedSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushedSource").field("queued", &lock(&self.shared).queue.len()).field("gap", &self.gap).finish_non_exhaustive()
    }
}

impl PushedSource {
    /// [`PcmSource::read`] at `now`: takes what was pushed and notes a pause before it.
    fn read_at(&mut self, now: Instant, out: &mut Vec<f32>) {
        let start = out.len();
        out.extend(lock(&self.shared).queue.drain(..));
        let n = out.len() - start;
        let Some(end) = self.end else {
            // The first read starts the clock: what it gives was pushed just now.
            self.end = Some(now);
            return;
        };
        if n == 0 {
            return;
        }
        let span = duration_of(n);
        let late = now.saturating_duration_since(end);
        if late > GAP {
            // A pause: what was just read was captured right before now, after it.
            self.gap += samples_in(late.saturating_sub(span));
            self.end = Some(now);
        } else {
            self.end = Some(end + span);
        }
    }
}

impl PcmSource for PushedSource {
    fn read(&mut self, out: &mut Vec<f32>) -> Result<(), AudioError> {
        self.read_at(Instant::now(), out);
        Ok(())
    }

    /// Empties the queue (before the call connects) and forgets the clock: the next read starts it.
    fn discard(&mut self) -> usize {
        let mut shared = lock(&self.shared);
        let n = shared.queue.len();
        shared.queue.clear();
        self.end = None;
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
        // Nothing from 100 ms to 300 ms; then a block covering 300..320 ms.
        assert_eq!(read_at(&mut source, ms(t0, 200)), 0);
        pusher.push(&BLOCK);
        read_at(&mut source, ms(t0, 320));
        let gap = source.take_gap();
        assert!(gap.abs_diff(9_600) <= 3, "200 ms: {gap}");
        assert_eq!(source.take_gap(), 0, "given once");
        pusher.push(&BLOCK);
        read_at(&mut source, ms(t0, 340));
        assert_eq!(source.take_gap(), 0, "back to steady");
    }

    #[test]
    fn the_first_read_starts_the_clock() {
        let (pusher, mut source) = pushed(16_000);
        let t0 = Instant::now();
        read_at(&mut source, t0);
        pusher.push(&BLOCK);
        read_at(&mut source, ms(t0, 300));
        let gap = source.take_gap();
        assert!(gap.abs_diff(13_440) <= 3, "the host started 280 ms after the lane: {gap}");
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
    fn debug_shows_counts_not_audio() {
        let (pusher, source) = pushed(RATE);
        pusher.push(&[7; 16]);
        assert_eq!(format!("{pusher:?}"), "Pusher { rate: 48000, dropped: 0, .. }");
        assert_eq!(format!("{source:?}"), "PushedSource { queued: 16, gap: 0, .. }");
    }
}
