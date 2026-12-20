//! The three droid sounds, the note line (notes, glides, lengths) and droid phrases, synthesized
//! in code at 48 kHz mono: no audio files.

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

/// The most notes (and rests) a typed NOTES line plays.
pub const MAX_NOTES: usize = 16;
/// The longest a typed NOTES line plays, in milliseconds.
pub const MAX_NOTES_MS: u32 = 4000;
/// The most notes (and rests) a saved sound macro holds.
pub const MAX_SAVED_NOTES: usize = 64;
/// The longest sound (a droid phrase, or any sound macro), in milliseconds.
pub const MAX_SOUND_MS: u32 = 10_000;

/// A droid phrase's mood.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mood {
    /// Rising chirps and bright blips.
    Happy,
    /// Slow falling whistles.
    Sad,
    /// Blips that wander, each run ending on a rising question.
    Curious,
    /// A fast two-note warble.
    Alarm,
}

impl Mood {
    pub const ALL: [Mood; 4] = [Mood::Happy, Mood::Sad, Mood::Curious, Mood::Alarm];

    /// Its name in a note line.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Mood::Happy => "happy",
            Mood::Sad => "sad",
            Mood::Curious => "curious",
            Mood::Alarm => "alarm",
        }
    }
}

/// One note of a note line: from one MIDI pitch to another (the same for a plain note, different
/// for a glide), for `ms`. A rest has `midi_from == 0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Note {
    pub midi_from: u8,
    pub midi_to: u8,
    pub ms: u32,
}

impl Note {
    #[must_use]
    pub fn is_rest(&self) -> bool {
        self.midi_from == 0
    }
}

/// A parsed note line: what the writer's piano roll draws and [`render`] plays.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NoteLine {
    pub notes: Vec<Note>,
}

impl NoteLine {
    /// How long it plays, in milliseconds.
    #[must_use]
    pub fn ms(&self) -> u32 {
        self.notes.iter().map(|n| n.ms).fold(0, u32::saturating_add)
    }
}

/// Reads a note line (spec 3.5): notes `C4` to `C7` with `#` or `b` (`C5 E5 G5`), `-` for a rest,
/// glides `C5~G6`, lengths `C5:2` (twice the tempo's note, `-:1` a rest of one) and a tempo
/// `/slow` (400 ms a note), `/normal` (250 ms, the default) or `/fast` (150 ms) for the whole line.
/// At most 16 notes and 4 s (the live NOTES line; a saved sound macro may hold more, see
/// [`parse_saved_notes`]). Or a droid phrase on its own: `droid <mood> <seconds> [#seed]`
/// (moods happy, sad, curious, alarm; up to 10 s; seed 0 when not given).
///
/// # Errors
/// The first token that is not a note, glide, rest or tempo; a line too long or empty; a bad
/// droid phrase.
pub fn parse_notes(text: &str) -> Result<NoteLine, String> {
    parse_notes_within(text, MAX_NOTES, MAX_NOTES_MS)
}

/// A saved sound macro's note line: as [`parse_notes`], but up to [`MAX_SAVED_NOTES`] notes and
/// 10 s ([`MAX_SOUND_MS`]).
///
/// # Errors
/// As [`parse_notes`].
pub fn parse_saved_notes(text: &str) -> Result<NoteLine, String> {
    parse_notes_within(text, MAX_SAVED_NOTES, MAX_SOUND_MS)
}

fn parse_notes_within(text: &str, max_notes: usize, max_ms: u32) -> Result<NoteLine, String> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.first().is_some_and(|t| t.eq_ignore_ascii_case("droid")) {
        return parse_droid(&tokens[1..]);
    }
    let mut tempo_ms = 250;
    let mut parts: Vec<(u8, u8, f64)> = Vec::new();
    for tok in &tokens {
        match tok.to_ascii_lowercase().as_str() {
            "/slow" => tempo_ms = 400,
            "/normal" => tempo_ms = 250,
            "/fast" => tempo_ms = 150,
            _ => {
                parts.push(note_token(tok).ok_or_else(|| {
                    format!("\"{tok}\" is not a note C4 to C7, a glide C5~G6, a rest -, a length :2 or /slow /normal /fast")
                })?);
            }
        }
    }
    if parts.is_empty() {
        return Err("no notes: type notes like C5 E5 G5".into());
    }
    if parts.len() > max_notes {
        return Err(format!("{} notes: at most {max_notes}", parts.len()));
    }
    let notes: Vec<Note> =
        parts.into_iter().map(|(from, to, len)| Note { midi_from: from, midi_to: to, ms: whole(f64::from(tempo_ms) * len) }).collect();
    let line = NoteLine { notes };
    if line.ms() > max_ms {
        return Err(format!("{:.1} s of notes: at most {} s", f64::from(line.ms()) / 1000.0, max_ms / 1000));
    }
    Ok(line)
}

/// `C5`, `C5~G6`, `-`, each with an optional `:length`: (from, to, length in notes).
fn note_token(tok: &str) -> Option<(u8, u8, f64)> {
    let (body, len) = match tok.split_once(':') {
        Some((body, len)) => (body, len.parse::<f64>().ok().filter(|l| l.is_finite() && *l > 0.0 && *l <= 16.0)?),
        None => (tok, 1.0),
    };
    if body == "-" {
        return Some((0, 0, len));
    }
    let (from, to) = match body.split_once('~') {
        Some((a, b)) => (note_midi(a)?, note_midi(b)?),
        None => (note_midi(body)?, note_midi(body)?),
    };
    Some((from, to, len))
}

/// `<mood> <seconds> [#seed]` after `droid`.
fn parse_droid(args: &[&str]) -> Result<NoteLine, String> {
    let usage = "expected droid <happy|sad|curious|alarm> <seconds> [#seed]";
    let [mood, secs, rest @ ..] = args else {
        return Err(usage.into());
    };
    let mood = Mood::ALL.into_iter().find(|m| m.label().eq_ignore_ascii_case(mood)).ok_or_else(|| format!("\"{mood}\": {usage}"))?;
    let seconds = secs.parse::<f64>().ok().filter(|s| s.is_finite()).ok_or_else(|| format!("\"{secs}\": {usage}"))?;
    if !(0.1..=f64::from(MAX_SOUND_MS) / 1000.0).contains(&seconds) {
        return Err(format!("a droid phrase lasts 0.1 to 10 s, not {seconds}: at most 10 s"));
    }
    let seed = match rest {
        [] => 0,
        [s] => s.strip_prefix('#').and_then(|n| n.parse::<u64>().ok()).ok_or_else(|| format!("\"{s}\": {usage}"))?,
        _ => return Err(usage.into()),
    };
    Ok(droid_line(mood, seconds, seed))
}

/// The samples of a note line: each note a phase-continuous tone (a sine with a little square on
/// top, like the droid sounds), a glide sweeping its pitch, 10 ms fades; 48 kHz mono. The same
/// line always gives the same samples, on every computer (no library maths).
#[must_use]
pub fn render(line: &NoteLine) -> Vec<i16> {
    let mut out = Vec::new();
    for n in &line.notes {
        let len = SAMPLE_RATE / 1000 * n.ms;
        let start = out.len();
        if n.is_rest() {
            out.extend(std::iter::repeat_n(0, len as usize));
            continue;
        }
        let (a, b) = (f64::from(n.midi_from), f64::from(n.midi_to));
        let mut phase = 0.0_f64;
        for i in 0..len {
            let s = det_sin(phase);
            out.push(sample(0.8 * s + 0.2 * if s < 0.0 { -1.0 } else { 1.0 }));
            let midi = a + (b - a) * f64::from(i) / f64::from(len);
            phase = (phase + TAU * midi_hz(midi) / f64::from(SAMPLE_RATE)) % TAU;
        }
        fade(&mut out[start..]);
    }
    out
}

/// The samples of a note line (see [`parse_notes`] and [`render`]).
///
/// # Errors
/// Why the line does not parse.
pub fn notes(line: &str) -> Result<Vec<i16>, String> {
    parse_notes(line).map(|l| render(&l))
}

/// The samples of a saved sound macro's note line (see [`parse_saved_notes`] and [`render`]).
///
/// # Errors
/// Why the line does not parse.
pub fn saved_notes(line: &str) -> Result<Vec<i16>, String> {
    parse_saved_notes(line).map(|l| render(&l))
}

/// An original droid-style phrase (sweeps, warbles and blips) of `seconds`, made from `seed`: the
/// same seed always gives the same sound.
#[must_use]
pub fn droid(mood: Mood, seconds: f64, seed: u64) -> Vec<i16> {
    render(&droid_line(mood, seconds.clamp(0.1, f64::from(MAX_SOUND_MS) / 1000.0), seed))
}

/// A droid phrase as notes, exactly `seconds` long.
fn droid_line(mood: Mood, seconds: f64, seed: u64) -> NoteLine {
    let total = whole(seconds * 1000.0);
    let mut rng = Rng::new(seed ^ (mood as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mut notes: Vec<Note> = Vec::new();
    // The alarm's two notes and its speed, picked once.
    let pair = (82 + rng.below(4), 87 + rng.below(4), 36 + rng.below(12));
    let mut count = 0_u32;
    while notes.iter().map(|n| n.ms).sum::<u32>() < total {
        let mut add = |from: u32, to: u32, ms: u32| notes.push(Note { midi_from: midi(from), midi_to: midi(to), ms });
        match mood {
            Mood::Happy => {
                if rng.below(10) < 7 {
                    let from = 76 + rng.below(8);
                    add(from, from + 5 + rng.below(8), 70 + rng.below(70));
                } else {
                    add(86 + rng.below(8), 0, 45 + rng.below(20));
                    add(0, 0, 20);
                    add(88 + rng.below(8), 0, 45 + rng.below(20));
                }
                add(0, 0, 20 + rng.below(30));
            }
            Mood::Sad => {
                let from = 82 + rng.below(6);
                add(from, from - 9 - rng.below(8), 300 + rng.below(400));
                add(0, 0, 40 + rng.below(60));
            }
            Mood::Curious => {
                if count % 3 == 2 {
                    let from = 74 + rng.below(6);
                    add(from, from + 7 + rng.below(6), 150 + rng.below(100));
                    add(0, 0, 60 + rng.below(60));
                } else {
                    add(72 + rng.below(20), 0, 50 + rng.below(40));
                    add(0, 0, 25 + rng.below(40));
                }
            }
            Mood::Alarm => {
                let n = if count.is_multiple_of(2) { pair.0 } else { pair.1 };
                add(n, 0, pair.2);
            }
        }
        count += 1;
    }
    // A plain note is written as from = to; `add` took 0 as "the same".
    for n in &mut notes {
        if n.midi_to == 0 && n.midi_from != 0 {
            n.midi_to = n.midi_from;
        }
    }
    // Cut the end to the length asked for.
    let mut left = total;
    let mut cut = Vec::new();
    for n in notes {
        if left == 0 {
            break;
        }
        let ms = n.ms.min(left);
        left -= ms;
        cut.push(Note { ms, ..n });
    }
    NoteLine { notes: cut }
}

/// A MIDI pitch (already within 0..=127) as a `u8`.
fn midi(m: u32) -> u8 {
    u8::try_from(m.min(127)).unwrap_or(127)
}

/// A small deterministic random number generator (`SplitMix64`).
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..n`.
    fn below(&mut self, n: u32) -> u32 {
        u32::try_from(self.next() % u64::from(n.max(1))).unwrap_or(0)
    }
}

/// The MIDI pitch of a note `C4`..`C7` (`#` sharp, `b` flat).
fn note_midi(tok: &str) -> Option<u8> {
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
    if (60..=96).contains(&midi) { u8::try_from(midi).ok() } else { None }
}

/// The frequency of a (fractional) MIDI pitch, equal temperament from A4 = 440 Hz.
fn midi_hz(midi: f64) -> f64 {
    440.0 * det_exp2((midi - 69.0) / 12.0)
}

/// `2^x` with plain arithmetic only, so every computer gives the same bits.
fn det_exp2(x: f64) -> f64 {
    let whole = x.floor();
    let f = (x - whole) * std::f64::consts::LN_2;
    // e^f for f in [0, ln 2): the series to f^14 is exact to well below a sample's step.
    let mut term = 1.0;
    let mut sum = 1.0;
    let mut k = 1.0;
    while k <= 14.0 {
        term = term * f / k;
        sum += term;
        k += 1.0;
    }
    let mut n = whole;
    while n > 0.0 {
        sum *= 2.0;
        n -= 1.0;
    }
    while n < 0.0 {
        sum /= 2.0;
        n += 1.0;
    }
    sum
}

/// `sin(x)` with plain arithmetic only, so every computer gives the same bits.
fn det_sin(x: f64) -> f64 {
    use std::f64::consts::{FRAC_PI_2, PI};
    let mut x = x - TAU * (x / TAU).round();
    if x > FRAC_PI_2 {
        x = PI - x;
    } else if x < -FRAC_PI_2 {
        x = -PI - x;
    }
    // The series to x^17 on [-pi/2, pi/2].
    let x2 = x * x;
    let mut term = x;
    let mut sum = x;
    let mut k = 1.0;
    while k < 9.0 {
        term = -term * x2 / ((2.0 * k) * (2.0 * k + 1.0));
        sum += term;
        k += 1.0;
    }
    sum
}

/// Milliseconds (already checked to be small) as a whole number.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn whole(ms: f64) -> u32 {
    ms.round().clamp(0.0, f64::from(u32::MAX)) as u32
}

/// The built-in sound macros: happy, sad and alarm (droid phrases; they start pinned) and
/// twinkle (a public-domain tune).
#[must_use]
pub fn builtin_sounds() -> Vec<crate::macros::Macro> {
    use crate::macros::Macro;
    [
        ("happy", "droid happy 1 #1"),
        ("sad", "droid sad 1.2 #1"),
        ("alarm", "droid alarm 1 #1"),
        ("twinkle", "C5 C5 G5 G5 A5 A5 G5:2 /normal"),
    ]
    .into_iter()
    .map(|(name, text)| Macro::sound(name, text).built_in())
    .collect()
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

    fn line(text: &str) -> NoteLine {
        parse_notes(text).unwrap_or_else(|e| unreachable!("{text}: {e}"))
    }

    fn note(midi_from: u8, midi_to: u8, ms: u32) -> Note {
        Note { midi_from, midi_to, ms }
    }

    /// FNV-1a over the samples' bytes: a checksum that does not need a dependency.
    fn checksum(samples: &[i16]) -> u64 {
        samples.iter().flat_map(|s| s.to_le_bytes()).fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
    }

    #[test]
    fn notes_c4_to_c7_sharps_flats_rests_tempo() {
        assert_eq!(line("C4 C7").notes, [note(60, 60, 250), note(96, 96, 250)], "C4 is MIDI 60, C7 is 96");
        assert_eq!(line("C#5 Db5 A4").notes, [note(73, 73, 250), note(73, 73, 250), note(69, 69, 250)]);
        assert_eq!(line("C5 - E5 /slow").notes, [note(72, 72, 400), note(0, 0, 400), note(76, 76, 400)]);
        assert!(line("-:1").notes[0].is_rest());
        assert_eq!(line("C5:2 -:1 C5 /fast").notes, [note(72, 72, 300), note(0, 0, 150), note(72, 72, 150)]);
        assert_eq!(line("C5 /normal").ms(), 250);
        assert_eq!(line("C5:0.5").ms(), 125);
        for bad in ["B3", "C#7", "H4", "C5:0", "C5:x", "C5~", "~G6", "C5~D8"] {
            assert!(parse_notes(bad).is_err_and(|e| e.contains(&format!("\"{bad}\""))), "{bad}");
        }
    }

    #[test]
    fn glide_sweeps_between_two_notes() {
        let glide = line("C5~G6 /slow");
        assert_eq!(glide.notes, [note(72, 91, 400)]);
        let p = render(&glide);
        assert_eq!(p.len(), SAMPLE_RATE as usize * 400 / 1000);
        let (first, last) = quarters(&p);
        assert!(first > 523.0 && first < 700.0, "starts near C5: {first} Hz");
        assert!(last > 1300.0 && last < 1568.0 * 1.03, "ends near G6: {last} Hz");
        // A glide down, too.
        assert_eq!(line("G6~C5").notes, [note(91, 72, 250)]);
    }

    #[test]
    fn at_most_16_notes_and_4_s() {
        assert_eq!(line(&["C5"; 16].join(" ")).notes.len(), 16);
        assert!(parse_notes(&["C5"; 17].join(" ")).is_err_and(|e| e.contains("at most 16")));
        assert_eq!(line("C5:16").ms(), 4000, "4 s is allowed");
        assert!(parse_notes("C5:16 C5").is_err_and(|e| e.contains("at most 4 s")));
        assert!(parse_notes("C5:11 /slow").is_err_and(|e| e.contains("at most 4 s")));
        // A droid phrase may last up to 10 s, the cap on every sound.
        assert_eq!(line("droid alarm 10").ms(), MAX_SOUND_MS);
        assert!(parse_notes("droid alarm 10.5").is_err_and(|e| e.contains("at most 10 s")));
        // A saved sound macro may hold up to 64 notes and 10 s.
        assert_eq!(parse_saved_notes(&["C5"; 40].join(" ")).map(|l| l.ms()), Ok(10_000));
        assert!(parse_saved_notes(&["C5"; 41].join(" ")).is_err_and(|e| e.contains("at most 10 s")));
        assert_eq!(parse_saved_notes(&(["C5"; 64].join(" ") + " /fast")).map(|l| l.notes.len()), Ok(64));
        assert!(parse_saved_notes(&(["C5"; 65].join(" ") + " /fast")).is_err_and(|e| e.contains("at most 64")));
        for bad in ["droid", "droid happy", "droid grumpy 1", "droid happy x", "droid happy 1 7", "droid happy 1 #7 #8"] {
            assert!(parse_notes(bad).is_err_and(|e| e.contains("droid <happy|sad|curious|alarm>")), "{bad}");
        }
    }

    #[test]
    fn renders_are_stable() {
        // The same text gives the same samples on every computer and in every version: change
        // these only when the sound is meant to change.
        let got: Vec<(&str, usize, u64)> =
            ["C5 C5 G5 G5 A5 A5 G5:2 /normal", "C5~G6 -:1 E5:2 Bb4 /fast", "droid happy 1.5 #7", "droid sad 2 #3"]
                .into_iter()
                .map(|t| {
                    let p = render(&line(t));
                    (t, p.len(), checksum(&p))
                })
                .collect();
        assert_eq!(
            got,
            [
                ("C5 C5 G5 G5 A5 A5 G5:2 /normal", 96_000, 9_475_221_349_482_802_978),
                ("C5~G6 -:1 E5:2 Bb4 /fast", 36_000, 2_057_918_296_644_312_274),
                ("droid happy 1.5 #7", 72_000, 2_256_605_291_244_622_982),
                ("droid sad 2 #3", 96_000, 6_115_395_238_321_453_086),
            ]
        );
    }

    #[test]
    fn same_seed_same_sound_other_seed_differs() {
        for mood in Mood::ALL {
            let a = droid(mood, 1.5, 7);
            assert_eq!(a.len(), 72_000, "{mood:?} lasts exactly 1.5 s");
            assert_eq!(a, droid(mood, 1.5, 7), "{mood:?}");
            assert_ne!(a, droid(mood, 1.5, 8), "{mood:?}");
            assert_eq!(render(&line(&format!("droid {} 1.5 #7", mood.label()))), a, "{mood:?} typed");
            let peak = a.iter().map(|x| i32::from(*x).abs()).max().unwrap_or(0);
            assert!(f64::from(peak) < 0.8 * f64::from(i16::MAX) && peak > 16_000, "{mood:?} peak {peak}");
        }
        assert_eq!(line("droid happy 1"), line("droid happy 1 #0"), "the seed is 0 when not given");
        assert_ne!(droid(Mood::Happy, 1.0, 1), droid(Mood::Sad, 1.0, 1), "moods differ");
    }

    #[test]
    fn builtin_sounds_are_happy_sad_alarm_and_twinkle() {
        let b = builtin_sounds();
        let names: Vec<&str> = b.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["happy", "sad", "alarm", "twinkle"]);
        for m in &b {
            assert!(m.builtin && m.kind == crate::macros::Kind::Sound, "{}", m.name);
            let l = line(&m.text);
            assert!(l.ms() <= MAX_SOUND_MS, "{}", m.name);
        }
        let twinkle = line(&b[3].text);
        assert_eq!((twinkle.notes.len(), twinkle.ms()), (7, 2000), "twinkle is 7 notes, 2.0 s");
    }
}
