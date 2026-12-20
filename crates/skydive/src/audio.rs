//! What the model hears: samples the host pushes (a mixer, a robot's microphone, a WebRTC peer).
//!
//! ```no_run
//! # fn next_mic_block() -> Vec<i16> { vec![0; 320] }
//! let (mic, samples) = skydive::audio_in(16_000);
//! // ... Config::builder().audio_in(samples) ...
//! std::thread::spawn(move || loop {
//!     // 20 ms of 16 kHz mono, as the device gives it: this call waits for the next block.
//!     mic.push(&next_mic_block());
//! });
//! ```
//!
//! Push at the audio's own pace, as it is captured: a block when its 20 ms have gone by, not in a
//! loop as fast as you can. What comes faster than real time piles up (and past one second is
//! dropped, see [`AudioIn::dropped`]); a pause, when nothing is pushed for more than 60 ms, is
//! kept as time, so what comes after it is placed when it was captured. A backlog after a stall
//! (in one push or in pieces) counts as audio, not as a pause; to tell the two apart, the first
//! 60 ms after a pause go up that much late.
//!
//! The model has no voice: a call only listens, and nothing comes back down. The samples go up as
//! 48 kHz Opus, 20 ms a packet, on Windows, macOS and Linux; elsewhere the call has no audio.
//! Nothing pushed means nothing sent (silence would read as a quiet user). At most one second
//! waits to be sent; past that the oldest samples go. No audio is kept or logged.

use portos_skydive_audio::{PushedSource, Pusher};

/// The host's end: pushes mono samples at the rate given to [`audio_in`].
#[derive(Debug)]
pub struct AudioIn(Pusher);

/// The call's end: give it to [`ConfigBuilder::audio_in`](crate::ConfigBuilder::audio_in).
#[derive(Debug)]
pub struct Samples(pub(crate) PushedSource);

/// A pair for a call's audio input: the host pushes 16-bit mono samples at `rate` Hz into the
/// [`AudioIn`]; they are resampled to 48 kHz inside.
#[must_use]
pub fn audio_in(rate: u32) -> (AudioIn, Samples) {
    let (pusher, source) = portos_skydive_audio::pushed(rate);
    (AudioIn(pusher), Samples(source))
}

impl AudioIn {
    /// Queues `samples` (mono, at the rate given) for the model. Never waits for the call; push
    /// blocks of about 20 ms, as they come.
    pub fn push(&self, samples: &[i16]) {
        self.0.push(samples);
    }

    /// 48 kHz samples dropped because more than a second was waiting to be sent (pushed faster
    /// than real time, or before the call connected).
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.0.dropped()
    }

    /// The rate the host pushes at, Hz.
    #[must_use]
    pub fn rate(&self) -> u32 {
        self.0.rate()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use portos_skydive_audio::PcmSource;

    use super::*;

    #[test]
    fn resampling_16k_to_48k_keeps_length() {
        let (mic, mut samples) = audio_in(16_000);
        // One second at 16 kHz, in 20 ms blocks.
        for _ in 0..50 {
            mic.push(&[8_000; 320]);
        }
        let mut out = Vec::new();
        samples.0.read(&mut out).unwrap();
        // One second at 48 kHz: the resampler holds back at most a sample or so.
        assert!(out.len().abs_diff(48_000) <= 3, "{} samples", out.len());
        assert!(out[100..].iter().all(|&x| (x - 8_000.0 / 32_768.0).abs() < 1e-6), "the level is kept");
    }

    #[test]
    fn the_rate_is_the_hosts() {
        assert_eq!(audio_in(44_100).0.rate(), 44_100);
    }

    #[test]
    fn more_than_a_second_waiting_is_dropped_and_counted() {
        let (mic, _samples) = audio_in(48_000);
        mic.push(&vec![1; 48_000 + 480]);
        assert_eq!(mic.dropped(), 480);
    }
}
