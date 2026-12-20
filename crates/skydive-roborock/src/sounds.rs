//! The three droid sounds, synthesized in code at 48 kHz mono: no audio files.

use std::f64::consts::TAU;

/// Samples per second of every sound.
pub const SAMPLE_RATE: u32 = 48_000;
/// Peak amplitude as a fraction of full scale.
const AMPLITUDE: f64 = 0.7;
/// Fade in and out, in samples (10 ms).
const FADE: u32 = SAMPLE_RATE / 100;

/// A droid sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sound {
    /// Rising chirps: four quick upward sweeps, each starting higher, from 800 Hz to 2400 Hz.
    Happy,
    /// One slow falling whistle from 1800 Hz to 400 Hz with a slight vibrato.
    Sad,
    /// A fast warble alternating 1000 Hz and 1600 Hz twelve times a second, for 1 s.
    Alarm,
}

impl Sound {
    /// Every sound, in panel order.
    pub const ALL: [Sound; 3] = [Sound::Happy, Sound::Sad, Sound::Alarm];

    /// The button's label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Sound::Happy => "Happy",
            Sound::Sad => "Sad",
            Sound::Alarm => "Alarm",
        }
    }
}

/// The samples of `s`: 48 kHz mono, 0.4 to 1.2 s, peak below 0.8 full scale, 10 ms fades.
#[must_use]
pub fn pcm(s: Sound) -> Vec<i16> {
    let mut out = Vec::new();
    match s {
        Sound::Happy => {
            // Four 120 ms chirps with 30 ms gaps, each sweep starting 400 Hz higher.
            let chirp = SAMPLE_RATE * 12 / 100;
            let gap = SAMPLE_RATE * 3 / 100;
            for k in 0..4_u32 {
                let f0 = 800.0 + 400.0 * f64::from(k);
                let f1 = (f0 + 1000.0).min(2400.0);
                let start = out.len();
                tone(&mut out, chirp, |t| f0 + (f1 - f0) * t);
                fade(&mut out[start..]);
                out.extend(std::iter::repeat_n(0, gap as usize));
            }
        }
        Sound::Sad => {
            tone(&mut out, SAMPLE_RATE, |t| (1800.0 - 1400.0 * t) * (1.0 + 0.03 * (TAU * 6.0 * t).sin()));
            fade(&mut out);
        }
        Sound::Alarm => {
            // 24 segments of 1/24 s: a full 1000/1600 Hz cycle twelve times a second.
            tone(&mut out, SAMPLE_RATE, |t| if (t * 24.0).floor() % 2.0 == 0.0 { 1000.0 } else { 1600.0 });
            fade(&mut out);
        }
    }
    out
}

/// Adds `src` into `dst` sample by sample, saturating at full scale; extra samples of either are
/// left alone.
pub fn mix_into(dst: &mut [i16], src: &[i16]) {
    for (d, s) in dst.iter_mut().zip(src) {
        *d = d.saturating_add(*s);
    }
}

/// Appends `len` samples of a phase-continuous sine whose frequency at `t` (0..1 through the
/// tone) is `freq(t)`.
fn tone(out: &mut Vec<i16>, len: u32, freq: impl Fn(f64) -> f64) {
    let mut phase = 0.0_f64;
    for i in 0..len {
        out.push(sample(phase.sin()));
        phase = (phase + TAU * freq(f64::from(i) / f64::from(len)) / f64::from(SAMPLE_RATE)) % TAU;
    }
}

/// Fades the first and last 10 ms of `samples` in and out linearly.
fn fade(samples: &mut [i16]) {
    let n = samples.len();
    let fade = (FADE as usize).min(n / 2);
    for i in 0..fade {
        let gain = ramp(i, fade);
        samples[i] = scale(samples[i], gain);
        samples[n - 1 - i] = scale(samples[n - 1 - i], gain);
    }
}

/// `i / len` as a gain in `0..1`.
#[allow(clippy::cast_precision_loss)]
fn ramp(i: usize, len: usize) -> f64 {
    i as f64 / len as f64
}

fn scale(s: i16, gain: f64) -> i16 {
    to_i16(f64::from(s) * gain)
}

/// A value in `-1..=1` at [`AMPLITUDE`].
fn sample(x: f64) -> i16 {
    to_i16(x * AMPLITUDE * f64::from(i16::MAX))
}

#[allow(clippy::cast_possible_truncation)]
fn to_i16(x: f64) -> i16 {
    x.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
}

#[cfg(test)]
#[allow(clippy::cast_precision_loss)]
mod tests {
    use super::*;

    /// The frequency estimated from sign changes over the samples that are not silent.
    fn freq(samples: &[i16]) -> f64 {
        let active: Vec<i16> = samples.iter().copied().filter(|&s| s != 0).collect();
        let crossings = active.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
        crossings as f64 / 2.0 / (active.len() as f64 / f64::from(SAMPLE_RATE))
    }

    fn quarters(samples: &[i16]) -> (f64, f64) {
        let q = samples.len() / 4;
        (freq(&samples[..q]), freq(&samples[samples.len() - q..]))
    }

    #[test]
    fn lengths_peaks_and_fades() {
        for s in Sound::ALL {
            let p = pcm(s);
            let secs = p.len() as f64 / f64::from(SAMPLE_RATE);
            assert!((0.4..=1.2).contains(&secs), "{s:?} lasts {secs} s");
            let peak = p.iter().map(|x| i32::from(*x).abs()).max().unwrap_or(0);
            assert!(f64::from(peak) < 0.8 * f64::from(i16::MAX), "{s:?} peaks at {peak}");
            assert!(peak > 16_000, "{s:?} is audible: peak {peak}");
            assert_eq!(p[0], 0, "{s:?} fades in");
            assert!(i32::from(p[p.len() - 1]).abs() < 200, "{s:?} fades out");
            assert!(p[..48].iter().all(|x| i32::from(*x).abs() < 2500), "{s:?}: the first millisecond is quiet");
        }
    }

    #[test]
    fn happy_rises() {
        let (first, last) = quarters(&pcm(Sound::Happy));
        assert!(first > 900.0 && first < 1700.0, "first quarter at {first} Hz");
        assert!(last > first + 600.0, "rises from {first} Hz to {last} Hz");
    }

    #[test]
    fn sad_falls() {
        let (first, last) = quarters(&pcm(Sound::Sad));
        assert!(first > 1300.0, "first quarter at {first} Hz");
        assert!(last < 800.0, "falls from {first} Hz to {last} Hz");
    }

    #[test]
    fn alarm_alternates() {
        let p = pcm(Sound::Alarm);
        let seg = (SAMPLE_RATE / 24) as usize;
        let freqs: Vec<f64> = p.chunks(seg).map(freq).collect();
        assert_eq!(freqs.len(), 24);
        for (i, f) in freqs.iter().enumerate().skip(1).take(22) {
            let want = if i % 2 == 0 { 1000.0 } else { 1600.0 };
            assert!((f - want).abs() < 150.0, "segment {i} at {f} Hz, want {want}");
        }
    }

    #[test]
    fn sounds_are_deterministic() {
        assert_eq!(pcm(Sound::Happy), pcm(Sound::Happy));
    }

    #[test]
    fn mix_saturates_and_stops_at_the_shorter() {
        let mut dst = [30_000, -30_000, 5, 7];
        mix_into(&mut dst, &[10_000, -10_000, 5]);
        assert_eq!(dst, [i16::MAX, i16::MIN, 10, 7]);
    }
}
