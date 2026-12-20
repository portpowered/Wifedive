//! The three droid sounds and the note line, synthesized in code at 48 kHz mono: no audio files.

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

/// The most notes (and rests) a note line plays.
pub const MAX_NOTES: usize = 16;
/// The longest a note line plays, in milliseconds.
pub const MAX_NOTES_MS: u32 = 4000;

/// The samples of a note line (spec 3.4): notes `C4` to `C7` with `#` or `b` (`C5 E5 G5`), `-` for
/// a rest, and a tempo `/slow` (400 ms a note), `/normal` (250 ms, the default) or `/fast` (150
/// ms). At most 16 notes and 4 s. The tone is a sine with a little square on top, like the droid
/// sounds.
///
/// # Errors
/// The first token that is not a note, rest or tempo, or a line too long or empty.
pub fn notes(line: &str) -> Result<Vec<i16>, String> {
    let mut tempo_ms = 250;
    let mut pitches = Vec::new();
    for tok in line.split_whitespace() {
        match tok.to_ascii_lowercase().as_str() {
            "/slow" => tempo_ms = 400,
            "/normal" => tempo_ms = 250,
            "/fast" => tempo_ms = 150,
            "-" => pitches.push(None),
            _ => pitches
                .push(Some(note_hz(tok).ok_or_else(|| format!("\"{tok}\" is not a note C4 to C7, a rest - or /slow /normal /fast"))?)),
        }
    }
    if pitches.is_empty() {
        return Err("no notes: type notes like C5 E5 G5".into());
    }
    if pitches.len() > MAX_NOTES {
        return Err(format!("{} notes: at most {MAX_NOTES}", pitches.len()));
    }
    let total = u32::try_from(pitches.len()).unwrap_or(u32::MAX).saturating_mul(tempo_ms);
    if total > MAX_NOTES_MS {
        return Err(format!("{:.1} s of notes: at most 4 s", f64::from(total) / 1000.0));
    }
    let len = SAMPLE_RATE * tempo_ms / 1000;
    let mut out = Vec::new();
    for pitch in pitches {
        let start = out.len();
        match pitch {
            Some(hz) => {
                let mut phase = 0.0_f64;
                for _ in 0..len {
                    let x = 0.8 * phase.sin() + 0.2 * phase.sin().signum();
                    out.push(sample(x));
                    phase = (phase + TAU * hz / f64::from(SAMPLE_RATE)) % TAU;
                }
                fade(&mut out[start..]);
            }
            None => out.extend(std::iter::repeat_n(0, len as usize)),
        }
    }
    Ok(out)
}

/// The frequency of a note `C4`..`C7` (`#` sharp, `b` flat), equal temperament from A4 = 440 Hz.
fn note_hz(tok: &str) -> Option<f64> {
    let mut chars = tok.chars();
    let semitone: i32 = match chars.next()?.to_ascii_uppercase() {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };
    let rest: String = chars.collect();
    let (shift, octave) = match rest.as_bytes() {
        [b'#', o] => (1, *o),
        [b'b', o] => (-1, *o),
        [o] => (0, *o),
        _ => return None,
    };
    let octave = i32::from(octave.checked_sub(b'0').filter(|o| *o <= 9)?);
    let midi = 12 * (octave + 1) + semitone + shift;
    // C4 is 60, C7 is 96.
    (60..=96).contains(&midi).then(|| 440.0 * 2f64.powf(f64::from(midi - 69) / 12.0))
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

    fn middle(samples: &[i16]) -> &[i16] {
        &samples[samples.len() / 4..samples.len() * 3 / 4]
    }

    #[test]
    fn notes_play_their_pitches_at_the_tempo() {
        let p = notes("C5 E5 G5 C6 /fast").unwrap_or_else(|e| unreachable!("{e}"));
        let note = SAMPLE_RATE as usize * 150 / 1000;
        assert_eq!(p.len(), 4 * note, "four notes of 150 ms");
        for (chunk, want) in p.chunks(note).zip([523.25, 659.26, 783.99, 1046.5]) {
            let f = freq(middle(chunk));
            assert!((f - want).abs() < want * 0.03, "{f} Hz, want {want}");
        }
        let peak = p.iter().map(|x| i32::from(*x).abs()).max().unwrap_or(0);
        assert!(f64::from(peak) < 0.8 * f64::from(i16::MAX) && peak > 16_000, "peak {peak}");
        assert_eq!(p[0], 0, "fades in");
    }

    #[test]
    fn sharps_flats_rests_and_the_default_tempo() {
        let sharp = notes("C#5").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(sharp.len(), SAMPLE_RATE as usize / 4, "normal is 250 ms");
        assert!((freq(middle(&sharp)) - 554.37).abs() < 15.0);
        assert_eq!(notes("Db5"), Ok(sharp));
        assert_eq!(notes("c#5"), notes("C#5"), "lowercase works");
        let rest = notes("A4 - A4 /slow").unwrap_or_else(|e| unreachable!("{e}"));
        let n = SAMPLE_RATE as usize * 400 / 1000;
        assert_eq!(rest.len(), 3 * n);
        assert!(rest[n..2 * n].iter().all(|x| *x == 0), "a rest is silent");
        assert_eq!(notes("C4 C7").map(|p| p.len()), Ok(SAMPLE_RATE as usize / 2), "C4 and C7 are the ends of the range");
    }

    #[test]
    fn bad_notes_are_named() {
        for (line, says) in [
            ("", "no notes"),
            ("C5 H4", "\"H4\""),
            ("B3", "\"B3\""),
            ("C#7", "\"C#7\""),
            ("C5 /medium", "\"/medium\""),
            ("C5 C5 C5 C5 C5 C5 C5 C5 C5 C5 C5 C5 C5 C5 C5 C5 C5", "at most 16"),
            ("C5 C5 C5 C5 C5 C5 C5 C5 C5 C5 C5 /slow", "at most 4 s"),
        ] {
            let got = notes(line);
            assert!(got.as_ref().is_err_and(|e| e.contains(says)), "{line:?}: {got:?}");
        }
    }
}
