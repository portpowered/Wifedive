//! The microphone level for the input line's meter: the RMS of the captured
//! samples, 0..1, published at most every [`FRAMES_PER_UPDATE`] frames
//! (80 ms, 12.5 updates a second; the meter wants at most ~15). The up lane
//! writes it; any thread reads it through a [`LevelReader`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// 20 ms frames in one level value.
pub const FRAMES_PER_UPDATE: u32 = 4;

/// Reads the latest level. Clone it for each reader.
#[derive(Debug, Clone, Default)]
pub struct LevelReader {
    shared: Arc<Shared>,
}

#[derive(Debug, Default)]
struct Shared {
    /// The RMS as `f32` bits.
    rms: AtomicU32,
    /// Values published so far, so a reader can tell a new one from a repeat.
    updates: AtomicU32,
}

impl LevelReader {
    /// The RMS of the last [`FRAMES_PER_UPDATE`] frames, 0..1 (a full-scale
    /// sine is about 0.71). 0 before the first update.
    #[must_use]
    pub fn get(&self) -> f32 {
        f32::from_bits(self.shared.rms.load(Ordering::Relaxed))
    }

    /// How many values were published.
    #[must_use]
    pub fn updates(&self) -> u32 {
        self.shared.updates.load(Ordering::Relaxed)
    }
}

/// Collects frames and publishes their RMS every [`FRAMES_PER_UPDATE`].
#[derive(Debug, Default)]
pub(crate) struct LevelMeter {
    reader: LevelReader,
    sum: f64,
    samples: u32,
    frames: u32,
}

impl LevelMeter {
    pub(crate) fn reader(&self) -> LevelReader {
        self.reader.clone()
    }

    /// Adds one frame of 48 kHz samples.
    pub(crate) fn push(&mut self, frame: &[f32]) {
        self.sum += frame.iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>();
        self.samples += u32::try_from(frame.len()).unwrap_or(u32::MAX);
        self.frames += 1;
        if self.frames < FRAMES_PER_UPDATE {
            return;
        }
        #[allow(clippy::cast_possible_truncation)] // 0..1 after the clamp
        let rms = (self.sum / f64::from(self.samples.max(1))).sqrt().clamp(0.0, 1.0) as f32;
        self.reader.shared.rms.store(rms.to_bits(), Ordering::Relaxed);
        self.reader.shared.updates.fetch_add(1, Ordering::Relaxed);
        (self.sum, self.samples, self.frames) = (0.0, 0, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishes_the_rms_once_every_four_frames() {
        let mut m = LevelMeter::default();
        let r = m.reader();
        let half = vec![0.5f32; crate::FRAME];
        for _ in 0..3 {
            m.push(&half);
        }
        assert_eq!((r.get(), r.updates()), (0.0, 0), "not yet");
        m.push(&half);
        assert_eq!(r.updates(), 1);
        assert!((r.get() - 0.5).abs() < 1e-6);
        for _ in 0..4 {
            m.push(&[0.0; crate::FRAME]);
        }
        assert_eq!((r.get(), r.updates()), (0.0, 2));
    }

    #[test]
    fn stays_within_zero_to_one() {
        let mut m = LevelMeter::default();
        for _ in 0..4 {
            m.push(&[3.0; crate::FRAME]);
        }
        assert!((m.reader().get() - 1.0).abs() < f32::EPSILON);
    }
}
