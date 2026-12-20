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

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::device::lock;
use crate::resample::Linear;
use crate::source::PcmSource;
use crate::{AudioError, RATE};

/// The most 48 kHz samples waiting for the lane: one second.
pub const CAPACITY: usize = RATE as usize;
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
}

/// A pusher taking mono samples at `rate` (Hz; 0 is taken as 1) and the source the up lane reads
/// them from at 48 kHz.
#[must_use]
pub fn pushed(rate: u32) -> (Pusher, PushedSource) {
    let shared = Arc::new(Mutex::new(Shared { resampler: Linear::new(rate, RATE), queue: VecDeque::with_capacity(CAPACITY) }));
    (Pusher { shared: shared.clone(), dropped: Arc::default(), rate: rate.max(1) }, PushedSource { shared })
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

/// The queue's length only: never the audio.
impl std::fmt::Debug for PushedSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushedSource").field("queued", &lock(&self.shared).queue.len()).finish()
    }
}

impl PcmSource for PushedSource {
    fn read(&mut self, out: &mut Vec<f32>) -> Result<(), AudioError> {
        out.extend(lock(&self.shared).queue.drain(..));
        Ok(())
    }

    fn discard(&mut self) -> usize {
        let mut shared = lock(&self.shared);
        let n = shared.queue.len();
        shared.queue.clear();
        n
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

    #[test]
    fn debug_shows_counts_not_audio() {
        let (pusher, source) = pushed(RATE);
        pusher.push(&[7; 16]);
        assert_eq!(format!("{pusher:?}"), "Pusher { rate: 48000, dropped: 0, .. }");
        assert_eq!(format!("{source:?}"), "PushedSource { queued: 16 }");
    }
}
