//! Where the up lane's samples come from when it is not the microphone: a
//! [`PcmSource`] gives 48 kHz mono samples as they are captured;
//! [`WavSource`] replays a file in real time for tests. (The microphone is a
//! device the lane keeps open itself: [`AudioUp::with_microphone`](crate::AudioUp::with_microphone).)

use std::fmt;
use std::time::Instant;

use crate::{AudioError, NS_PER_S, RATE, wav};

/// The noise generator's fixed seed: every run plays the same noise.
const NOISE_SEED: u32 = 0x1234_5678;
/// The LCG's multiplier and increment (Numerical Recipes' `ranqd1`).
const LCG_MUL: u32 = 1_664_525;
const LCG_ADD: u32 = 1_013_904_223;
/// The LCG's low bits are its weakest: a sample takes the top 24.
const LCG_DROP_BITS: u32 = 8;
/// Half the 24-bit range: maps the top 24 bits to 0..2.
const HALF_24_BITS: f32 = 8_388_608.0;
/// A uniform -1..1 sample has RMS 1/sqrt(3).
const UNIFORM_VARIANCE_INV: f32 = 3.0;

/// A source of 48 kHz mono samples for the up lane.
pub trait PcmSource: Send {
    /// Appends the samples captured since the last call (none is fine).
    /// Never blocks. An error means the source has stopped for good.
    fn read(&mut self, out: &mut Vec<f32>) -> Result<(), AudioError>;

    /// Drops what was captured and not read yet (before the session
    /// connects, nothing can be sent); returns how many samples.
    fn discard(&mut self) -> usize {
        let mut sink = Vec::new();
        let _ = self.read(&mut sink);
        sink.len()
    }

    /// The 48 kHz samples of time that went by with nothing captured just before what the last
    /// [`read`](Self::read) gave (a host that stopped pushing, then went on); each gap is given
    /// once. The up lane moves its RTP time on by it, so the stream keeps following capture time.
    /// A source that never stops (a replay) has none.
    fn take_gap(&mut self) -> u64 {
        0
    }
}

/// What a [`WavSource`] gives once the file has been played.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WavEnd {
    /// Silence, as a microphone in a quiet room: packets keep coming.
    #[default]
    Silence,
    /// The file again from the start.
    Loop,
    /// Nothing more: the lane stops sending.
    Stop,
}

/// A WAV file replayed as if a microphone captured it. Paced, it gives each
/// sample when its time comes (48 000 a second from the first read); not
/// paced, the whole file at the first read (unit tests).
#[derive(Clone)]
pub struct WavSource {
    pcm: Vec<f32>,
    end: WavEnd,
    paced: bool,
    start: Option<Instant>,
    /// Samples given so far.
    given: u64,
}

impl WavSource {
    /// Replays 48 kHz mono `pcm`.
    #[must_use]
    pub fn new(pcm: Vec<f32>, end: WavEnd, paced: bool) -> Self {
        Self { pcm, end, paced, start: None, given: 0 }
    }

    /// Replays a WAV file (any rate and channel count; converted to 48 kHz mono).
    pub fn from_wav(bytes: &[u8], end: WavEnd, paced: bool) -> Result<Self, AudioError> {
        Ok(Self::new(wav::read(bytes)?.to_mono_48k(), end, paced))
    }

    /// The file's length in samples at 48 kHz.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pcm.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pcm.is_empty()
    }

    /// Samples due by now: by the clock when paced, else the whole file once.
    fn due(&mut self) -> u64 {
        if !self.paced {
            return self.pcm.len() as u64;
        }
        let start = *self.start.get_or_insert_with(Instant::now);
        let elapsed = start.elapsed().as_nanos();
        u64::try_from(elapsed * u128::from(RATE) / u128::from(NS_PER_S)).unwrap_or(u64::MAX)
    }

    /// The sample at position `n` of the replay.
    fn sample(&self, n: u64) -> Option<f32> {
        let len = self.pcm.len() as u64;
        match (usize::try_from(n).ok().and_then(|i| self.pcm.get(i)), self.end) {
            (Some(&x), _) => Some(x),
            (None, WavEnd::Silence) => Some(0.0),
            (None, WavEnd::Loop) if len > 0 => self.pcm.get(usize::try_from(n % len).ok()?).copied(),
            (None, _) => None,
        }
    }
}

/// Lengths only: never the audio.
impl fmt::Debug for WavSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WavSource")
            .field("len", &self.pcm.len())
            .field("end", &self.end)
            .field("paced", &self.paced)
            .field("given", &self.given)
            .finish_non_exhaustive()
    }
}

impl PcmSource for WavSource {
    fn read(&mut self, out: &mut Vec<f32>) -> Result<(), AudioError> {
        let mut due = self.due();
        if self.paced {
            // A late reader gets at most one second at once.
            due = due.min(self.given + u64::from(RATE));
        }
        while self.given < due {
            let Some(x) = self.sample(self.given) else { break };
            out.push(x);
            self.given += 1;
        }
        Ok(())
    }
}

/// `seconds` of a test signal at 48 kHz: bursts of noise (`on` seconds,
/// then `off` seconds of silence) at RMS `rms`, from a fixed seed, so every
/// run plays the same thing. Broadband, which echo cancellers adapt to well.
#[must_use]
pub fn noise_bursts(seconds: f32, on: f32, off: f32, rms: f32) -> Vec<f32> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)] // short, positive durations
    let n = |s: f32| (s * RATE as f32) as usize;
    let (total, on, period) = (n(seconds), n(on), n(on + off).max(1));
    let mut state = NOISE_SEED;
    let gain = rms * UNIFORM_VARIANCE_INV.sqrt();
    (0..total)
        .map(|i| {
            state = state.wrapping_mul(LCG_MUL).wrapping_add(LCG_ADD);
            #[allow(clippy::cast_precision_loss)] // the top 24 bits fit an f32
            let u = (state >> LCG_DROP_BITS) as f32 / HALF_24_BITS - 1.0;
            if i % period < on { u * gain } else { 0.0 }
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::cast_precision_loss)] // sample counts
mod tests {
    use super::*;
    use crate::FRAME;

    #[test]
    fn unpaced_gives_the_whole_file_once_then_silence() {
        let mut s = WavSource::new(vec![0.5; 2000], WavEnd::Silence, false);
        let mut out = Vec::new();
        s.read(&mut out).unwrap();
        assert_eq!(out.len(), 2000);
        s.read(&mut out).unwrap();
        assert_eq!(out.len(), 2000, "unpaced: nothing after the file");
    }

    #[test]
    fn the_end_is_silence_a_loop_or_nothing() {
        let mut silence = WavSource::new(vec![1.0, 2.0], WavEnd::Silence, false);
        let mut looped = WavSource::new(vec![1.0, 2.0], WavEnd::Loop, false);
        let mut stop = WavSource::new(vec![1.0, 2.0], WavEnd::Stop, false);
        assert_eq!((0..5).map(|n| silence.sample(n)).collect::<Vec<_>>(), [Some(1.0), Some(2.0), Some(0.0), Some(0.0), Some(0.0)]);
        assert_eq!((0..5).map(|n| looped.sample(n)).collect::<Vec<_>>(), [Some(1.0), Some(2.0), Some(1.0), Some(2.0), Some(1.0)]);
        assert_eq!((0..3).map(|n| stop.sample(n)).collect::<Vec<_>>(), [Some(1.0), Some(2.0), None]);
        let mut out = Vec::new();
        for s in [&mut silence, &mut looped, &mut stop] {
            s.read(&mut out).unwrap();
        }
        assert_eq!(out, [1.0, 2.0, 1.0, 2.0, 1.0, 2.0]);
    }

    #[test]
    fn paced_gives_samples_as_time_passes() {
        let mut s = WavSource::new(vec![0.25; 96_000], WavEnd::Stop, true);
        let mut out = Vec::new();
        // The source's clock starts inside the first read, after this.
        let before = Instant::now();
        s.read(&mut out).unwrap();
        let first = out.len();
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while out.len() < first + FRAME && Instant::now() < deadline {
            s.read(&mut out).unwrap();
            std::thread::yield_now();
        }
        // However slow the machine, never more than the time gone by.
        let allowed = before.elapsed().as_secs_f64() * f64::from(RATE);
        assert!(out.len() >= first + FRAME, "a frame's worth after 20 ms");
        assert!(out.len() as f64 <= allowed + 1.0, "{} samples in {allowed:.0} samples' time", out.len());
    }

    #[test]
    fn the_source_prints_lengths_not_audio() {
        let mut s = WavSource::new(vec![0.123; 7], WavEnd::Stop, false);
        assert_eq!(format!("{s:?}"), "WavSource { len: 7, end: Stop, paced: false, given: 0, .. }");
        assert_eq!(s.discard(), 7);
    }

    #[test]
    fn noise_bursts_have_the_asked_rms_and_gaps() {
        let x = noise_bursts(1.0, 0.5, 0.5, 0.1);
        assert_eq!(x.len(), 48_000);
        let rms = |s: &[f32]| (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
        assert!((rms(&x[..24_000]) - 0.1).abs() < 0.005, "{}", rms(&x[..24_000]));
        assert!(x[24_000..].iter().all(|&v| v == 0.0));
        assert_eq!(x, noise_bursts(1.0, 0.5, 0.5, 0.1), "the same every run");
    }
}
