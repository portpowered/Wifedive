//! Sample-rate and channel conversion between devices (or WAV files) and the
//! lanes' 48 kHz mono. The resampler is `portos-rtc-receiver`'s (`resample.rs`),
//! which that crate keeps private; it is small enough to carry here rather
//! than depend on the receiver plugin.

/// A streaming linear-interpolation resampler for one channel. Good enough
/// for speech between common device rates; equal rates pass samples through
/// (one sample late).
#[derive(Debug, Clone)]
pub struct Linear {
    /// Input samples a step for each output sample.
    step: f64,
    /// Where the next output sample falls, in input samples after `prev`.
    position: f64,
    prev: f32,
}

impl Linear {
    #[must_use]
    pub fn new(from_rate: u32, to_rate: u32) -> Self {
        Self { step: f64::from(from_rate.max(1)) / f64::from(to_rate.max(1)), position: 0.0, prev: 0.0 }
    }

    /// Feeds one input sample; `emit` gets every output sample that falls
    /// between the previous input sample and this one.
    pub fn push(&mut self, x: f32, mut emit: impl FnMut(f32)) {
        while self.position < 1.0 {
            #[allow(clippy::cast_possible_truncation)] // a fraction in 0..1
            let t = self.position as f32;
            emit(self.prev + (x - self.prev) * t);
            self.position += self.step;
        }
        self.position -= 1.0;
        self.prev = x;
    }
}

/// Interleaved samples at a device's rate and channel count in, 48 kHz mono
/// out (the channels averaged).
#[derive(Debug, Clone)]
pub struct ToMono48k {
    channels: usize,
    scale: f32,
    resampler: Linear,
}

impl ToMono48k {
    #[must_use]
    pub fn new(rate: u32, channels: u16) -> Self {
        let channels = usize::from(channels.max(1));
        #[allow(clippy::cast_precision_loss)] // a channel count
        let scale = 1.0 / channels as f32;
        Self { channels, scale, resampler: Linear::new(rate, crate::RATE) }
    }

    /// Converts whole frames of `interleaved` (a trailing partial frame is
    /// ignored) and appends the result to `out`.
    pub fn push(&mut self, interleaved: &[f32], out: &mut Vec<f32>) {
        for frame in interleaved.chunks_exact(self.channels) {
            let mono = frame.iter().sum::<f32>() * self.scale;
            self.resampler.push(mono, |y| out.push(y));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(from: u32, to: u32, input: &[f32]) -> Vec<f32> {
        let mut r = Linear::new(from, to);
        let mut out = Vec::new();
        for &x in input {
            r.push(x, |y| out.push(y));
        }
        out
    }

    #[test]
    fn equal_rates_pass_through_one_sample_late() {
        assert_eq!(run(48_000, 48_000, &[1.0, 2.0, 3.0]), vec![0.0, 1.0, 2.0]);
    }

    #[test]
    fn converts_the_count_by_the_rate_ratio() {
        assert!(run(44_100, 48_000, &vec![0.5; 44_100]).len().abs_diff(48_000) <= 1);
        assert!(run(16_000, 48_000, &vec![0.5; 16_000]).len().abs_diff(48_000) <= 1);
        assert!(run(48_000, 16_000, &vec![0.5; 48_000]).len().abs_diff(16_000) <= 1);
    }

    #[test]
    fn interpolates_between_samples() {
        assert_eq!(run(24_000, 48_000, &[2.0, 4.0]), vec![0.0, 1.0, 2.0, 3.0]);
    }

    #[test]
    fn stereo_is_averaged_to_mono() {
        let mut m = ToMono48k::new(48_000, 2);
        let mut out = Vec::new();
        m.push(&[1.0, 0.0, 0.5, 0.5, -1.0, -1.0, 9.0], &mut out);
        assert_eq!(out, vec![0.0, 0.5, 0.5], "one sample late; the odd trailing sample is ignored");
    }
}
