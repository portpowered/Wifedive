//! Sings spoken words: moves one that was said by itself onto a note, for as long as the note.
//!
//! [`Word::new`] listens to it once. It finds the word in the sound, and marks each wave of the voice in it.
//! [`Word::sung`] lays those waves down again as far from each other as the note asks (pitch-synchronous
//! overlap-add). What makes a word longer is its vowels, whose waves are repeated. The rest keeps its length: a
//! consonant that is stretched is not understood.

use std::f32::consts::PI;

use crate::kit::fade_out;
use crate::sounds::{SAMPLE_RATE, midi_hz, to_i16};

const RATE: usize = SAMPLE_RATE as usize;
/// From one look at the sound to the next, in samples (10 ms).
const LOOK: usize = RATE / 100;
/// How much of the sound is compared with what comes a wave later (40 ms).
const WINDOW: usize = RATE / 25;
/// The pitch is looked for in every fourth sample: more would only take longer.
const EVERY: usize = 4;
/// The waves that are looked for, in such samples: 200 Hz to 60 Hz. The droid speaks at about 110 Hz, and creaks.
const SHORTEST: usize = RATE / EVERY / 200;
const LONGEST: usize = RATE / EVERY / 60;
const WAVES: usize = LONGEST - SHORTEST + 1;
/// What has no pitch goes in pieces of this length, in samples (5 ms).
const PIECE: usize = RATE / 200;
/// The silence within a word, in looks: before a voice, as in birthday, and before a hiss, as in its t. After more
/// silence a voice that is given one word at times adds a sound of its own.
const PAUSE: usize = 18;
const PAUSE_BEFORE_HISS: usize = 8;
/// How loud words are sung (the root of the mean square of the loudest 40 ms): over twice as loud as the droid speaks, or
/// they are lost under a melody and drums, even at half their loudness. And how much louder one is made for that at
/// most: a breath is not to roar.
const LOUD: f32 = 6000.0;
const LOUDER: f32 = 16.0;

/// One wave of a word, or a [`PIECE`] of what has no pitch.
#[derive(Clone, Copy, Debug)]
struct Wave {
    /// Its middle and its length, in samples.
    at: usize,
    length: usize,
    voiced: bool,
    /// It is part of a vowel, which may take longer.
    vowel: bool,
}

/// A word that was said, ready to be sung.
#[derive(Clone, Debug)]
pub struct Word {
    sound: Vec<f32>,
    waves: Vec<Wave>,
}

impl Word {
    /// Listens to `said`, one word at 48 kHz.
    #[must_use]
    pub fn new(said: &[i16]) -> Word {
        let sound = trimmed(said);
        let loud: Vec<f32> = sound.chunks(LOOK).map(loudness).collect();
        let peak = loud.iter().copied().fold(0.0, f32::max);
        let voiced: Vec<bool> = sound.chunks(LOOK).zip(&loud).map(|(part, loud)| *loud > peak / 10.0 && !hisses(part)).collect();
        // A hiss can be louder than any vowel.
        let vowel = loud.iter().zip(&voiced).filter(|(_, voiced)| **voiced).map(|(loud, _)| *loud).fold(0.0, f32::max) / 2.0;
        let pitch = pitch(&sound);
        let mut waves: Vec<Wave> = Vec::new();
        let mut at = 0;
        while at < sound.len() {
            let look = at / LOOK;
            let length = if voiced[look] { pitch[look] } else { PIECE };
            if voiced[look] {
                at = match waves.last() {
                    Some(before) if before.voiced => like(&sound, before.at, at, length),
                    // The first one has a beat of the voice in its middle.
                    _ => (at..(at + length).min(sound.len())).max_by(|a, b| sound[*a].abs().total_cmp(&sound[*b].abs())).unwrap_or(at),
                };
            }
            // The first wave has some of the consonant in it.
            let vowel = voiced[look] && loud[look] >= vowel && waves.last().is_some_and(|before| before.voiced);
            waves.push(Wave { at, length, voiced: voiced[look], vowel });
            at += length;
        }
        Word { sound, waves }
    }

    /// The word on `note` (60 is C4), `length` samples long.
    #[must_use]
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)] // places in a sound of seconds
    pub fn sung(&self, note: u8, length: usize) -> Vec<i16> {
        let period = SAMPLE_RATE as f32 / midi_hz(f64::from(note)) as f32;
        let all = length as f32;
        let long = |vowel| self.waves.iter().filter(|w| w.vowel == vowel).map(|w| w.length).sum::<usize>() as f32;
        let (vowels, rest) = (long(true), long(false));
        // The vowels take what the rest leaves. In a short note that is too little, and all of it goes faster.
        let (vowel, other) = ((all - rest) / vowels.max(1.0), 1.0);
        let even = all / (vowels + rest).max(1.0);
        let (vowel, other) = if vowels < 1.0 || vowel < even.min(1.0) / 2.0 { (even, even) } else { (vowel, other) };

        let mut sung = vec![0.0; length];
        let (mut begin, mut at) = (0.0, 0.0);
        for (i, wave) in self.waves.iter().enumerate() {
            let takes = wave.length as f32 * if wave.vowel { vowel } else { other };
            let next = self.waves.get(i + 1).filter(|next| next.voiced && wave.voiced);
            while at < (begin + takes).min(all) {
                // From each wave to the next one by degrees, or a long vowel would change in steps.
                let gone = next.map_or(0.0, |_| (at - begin) / takes);
                self.lay(&mut sung, at as usize, wave, 1.0 - gone, period);
                if let Some(next) = next {
                    self.lay(&mut sung, at as usize, next, gone, period);
                }
                at += if wave.voiced { period } else { wave.length as f32 };
            }
            begin += takes;
        }
        let gain = (LOUD / sung.chunks(4 * LOOK).map(loudness).fold(1.0, f32::max)).min(LOUDER);
        let mut sung: Vec<i16> = sung.into_iter().map(|x| to_i16(f64::from(x * gain))).collect();
        fade_out(&mut sung);
        sung
    }

    /// Adds a wave, with half of each of its neighbours, to `sung`, its middle at `at`.
    #[allow(clippy::cast_precision_loss)] // places in a wave
    fn lay(&self, sung: &mut [f32], at: usize, wave: &Wave, gain: f32, period: f32) {
        // Waves that lie closer together than they were said add up to more: that is taken off again.
        let gain = if wave.voiced { gain * (period / wave.length as f32).sqrt() } else { gain };
        for i in 0..2 * wave.length {
            let (Some(from), Some(to)) = ((wave.at + i).checked_sub(wave.length), (at + i).checked_sub(wave.length)) else { continue };
            let (Some(from), Some(to)) = (self.sound.get(from), sung.get_mut(to)) else { break };
            *to += from * gain * (0.5 - 0.5 * (PI * i as f32 / wave.length as f32).cos());
        }
    }
}

/// The root of the mean square.
#[allow(clippy::cast_precision_loss)]
fn loudness(sound: &[f32]) -> f32 {
    (sound.iter().map(|x| x * x).sum::<f32>() / sound.len().max(1) as f32).sqrt()
}

/// Whether most of a sound is high, as in an s: then it has no pitch, however loud it is.
fn hisses(sound: &[f32]) -> bool {
    let steps: f32 = sound.windows(2).map(|two| (two[1] - two[0]).powi(2)).sum();
    steps > 0.06 * sound.iter().map(|x| x * x).sum::<f32>()
}

/// The first word in `said`, without what is around it.
fn trimmed(said: &[i16]) -> Vec<f32> {
    let sound: Vec<f32> = said.iter().map(|x| f32::from(*x)).collect();
    let looks: Vec<(f32, bool)> = sound.chunks(LOOK).map(|part| (loudness(part), hisses(part))).collect();
    let peak = looks.iter().map(|(loud, _)| *loud).fold(0.0, f32::max);
    let mut word: Option<(usize, usize)> = None;
    for (look, (_, hiss)) in looks.iter().enumerate().filter(|(_, (loud, _))| *loud > peak / 20.0) {
        let pause = if *hiss { PAUSE_BEFORE_HISS } else { PAUSE };
        word = match word {
            Some((first, last)) if look - last <= pause => Some((first, look)),
            // One that was heard already is the word; anything as quiet as this was a breath.
            Some((first, last)) if looks[first..=last].iter().any(|(loud, _)| *loud > peak / 4.0) => break,
            _ => Some((look, look)),
        };
    }
    let (first, last) = word.unwrap_or_default();
    sound[(first * LOOK).min(sound.len())..((last + 1) * LOOK).min(sound.len())].to_vec()
}

/// How long the waves of a voice are at each look, in samples, whether or not there is a voice.
///
/// Every length has a score at each look: how much the sound is like itself that much later. Much else than the voice's
/// own wave can score well for a moment, above all in a voice that creaks. So the way through all looks with the best
/// sum is taken, and a jump costs as much as it is wide.
#[allow(clippy::cast_precision_loss)]
fn pitch(sound: &[f32]) -> Vec<usize> {
    let low: Vec<f32> = sound.chunks(EVERY).map(|four| four.iter().sum()).collect();
    let octaves: [f32; WAVES] = std::array::from_fn(|wave| ((wave + SHORTEST) as f32).log2());
    let mut sums = [0.0; WAVES];
    // For each look and each length, the length at the look before it.
    let ways: Vec<[usize; WAVES]> = (0..sound.len().div_ceil(LOOK))
        .map(|look| {
            let mut way = [0; WAVES];
            sums = std::array::from_fn(|wave| {
                let sum = |before: usize| sums[before] - (octaves[wave] - octaves[before]).abs();
                way[wave] = (0..WAVES).max_by(|a, b| sum(*a).total_cmp(&sum(*b))).unwrap_or_default();
                // Two waves are as much like the next two as one is like the next: the shorter one is right.
                sum(way[wave]) + repeats(&low, look * LOOK / EVERY, wave + SHORTEST) - 0.05 * octaves[wave]
            });
            way
        })
        .collect();
    let mut wave = (0..WAVES).max_by(|a, b| sums[*a].total_cmp(&sums[*b])).unwrap_or_default();
    let mut found = vec![0; ways.len()];
    for (found, way) in found.iter_mut().zip(&ways).rev() {
        *found = (wave + SHORTEST) * EVERY;
        wave = way[wave];
    }
    found
}

/// How much the sound around `at` is like itself `wave` later, of 1.
fn repeats(low: &[f32], at: usize, wave: usize) -> f32 {
    let long = WINDOW / EVERY + wave;
    let from = at.saturating_sub(long / 2);
    let part = &low[from..(from + long).min(low.len())];
    if part.len() < 2 * wave {
        return 0.0;
    }
    // Only the peaks count: each beat of the voice makes one, and what rings after it is a vowel's own tone.
    let clip = 0.4 * part.iter().map(|x| x.abs()).fold(0.0, f32::max);
    let peaks: Vec<f32> = part.iter().map(|x| x.signum() * (x.abs() - clip).max(0.0)).collect();
    alike(&peaks[..peaks.len() - wave], &peaks[wave..])
}

/// The correlation of two pieces of sound.
fn alike(a: &[f32], b: &[f32]) -> f32 {
    let (mut both, mut one, mut other) = (0.0, 1.0, 1.0);
    for (x, y) in a.iter().zip(b) {
        both += x * y;
        one += x * x;
        other += y * y;
    }
    both / (one * other).sqrt()
}

/// The place near `at`, a third of a wave away at most, where the sound is most like it is around `before`: waves that
/// are laid over each other must begin at the same point.
fn like(sound: &[f32], before: usize, at: usize, wave: usize) -> usize {
    let around = |at: usize| sound.get(at.checked_sub(wave / 2)?..at + wave / 2);
    let Some(one) = around(before) else { return at };
    let score = |at: usize| around(at).map_or(-1.0, |other| alike(one, other));
    (at.saturating_sub(wave / 3)..=at + wave / 3).step_by(2).max_by(|a, b| score(*a).total_cmp(&score(*b))).unwrap_or(at)
}

#[cfg(test)]
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
mod tests {
    use std::f64::consts::TAU;

    use super::*;

    /// "I am a little droid, sing with me!", each word by itself, by the droid's voice (`testdata/README.md`).
    fn recorded() -> Vec<Vec<i16>> {
        let file = include_bytes!("../testdata/words.wav");
        let said: Vec<i16> = file[44..].as_chunks().0.iter().map(|two| i16::from_le_bytes(*two)).collect();
        // Twice the rate, as the droid's voice hands it over; every other sample may as well be repeated.
        said.chunks(10_800).map(|word| word.iter().flat_map(|x| [*x; 2]).collect()).collect()
    }

    /// How many cents `sound` is off `hz`, at most an octave: where the overtones are, looked for in the spectrum. The
    /// singer looks for waves in time, so one does not repeat a mistake of the other.
    fn cents_off(sound: &[i16], hz: f64) -> f64 {
        const EACH: usize = 8;
        let low: Vec<f64> = sound.as_chunks::<EACH>().0.iter().map(|part| part.iter().map(|x| f64::from(*x)).sum()).collect();
        let at = |hz: f64| {
            let turn = TAU * hz * EACH as f64 / RATE as f64;
            let (re, im) = low.iter().enumerate().fold((0.0, 0.0), |(re, im), (i, x)| {
                let (sin, cos) = (turn * i as f64).sin_cos();
                // Without edges, which would sound at every pitch.
                let x = x * (std::f64::consts::PI * i as f64 / low.len() as f64).sin().powi(2);
                (re + x * cos, im + x * sin)
            });
            f64::hypot(re, im)
        };
        // What lies between two overtones speaks against it, or an octave lower would do as well.
        let score = |cents: i32| {
            let hz = hz * (f64::from(cents) / 1200.0).exp2();
            (1..=8).map(|k| at(hz * f64::from(k)) - at(hz * (f64::from(k) - 0.5))).sum::<f64>()
        };
        let best = (-80..=80).map(|step| step * 15).max_by(|a, b| score(*a).total_cmp(&score(*b)));
        f64::from(best.unwrap())
    }

    /// How long it is louder than a twentieth of its loudest part, in milliseconds.
    fn sounds_for(sound: &[i16]) -> usize {
        let looks: Vec<f32> = sound.chunks(LOOK).map(|part| loudness(&part.iter().map(|x| f32::from(*x)).collect::<Vec<_>>())).collect();
        let peak = looks.iter().copied().fold(0.0, f32::max);
        let loud = |look: &f32| *look > peak / 20.0;
        (looks.iter().rposition(loud).unwrap() + 1 - looks.iter().position(loud).unwrap()) * 10
    }

    #[test]
    fn each_word_is_on_its_note_and_as_long_as_it() {
        let words: Vec<Word> = recorded().iter().map(|said| Word::new(said)).collect();
        assert_eq!(words.len(), 8);
        for (notes, ms) in [([48, 48, 55, 55, 57, 57, 55, 53], 600), ([52, 50, 48, 50, 52, 52, 52, 59], 450)] {
            for (i, (word, note)) in words.iter().zip(notes).enumerate() {
                let sung = word.sung(note, ms * 48);
                assert_eq!(sung.len(), ms * 48);
                let cents = cents_off(&sung, midi_hz(f64::from(note)));
                assert!(cents.abs() <= 30.0, "word {i} is {cents} cents off {note}");
                assert!(sounds_for(&sung) + 50 >= ms, "word {i} ends after {} of {ms} ms", sounds_for(&sung));
                assert!(sung.iter().all(|x| x.unsigned_abs() < 24_000));
            }
        }
    }

    /// A buzz of a voice at `hz`, as the pulses of a throat ring in a mouth.
    fn buzz(hz: f64, ms: usize) -> Vec<i16> {
        let wave = RATE as f64 / hz;
        let ring = |t: f64| (-t / 150.0).exp() * (TAU * 700.0 * t / RATE as f64).sin();
        (0..ms * 48).map(|i| (6000.0 * ring(i as f64 % wave)) as i16).collect()
    }

    fn hiss(ms: usize) -> Vec<i16> {
        let mut rng = crate::sounds::Rng::new(7);
        let mut noise: Vec<i16> = (0..=ms * 48).map(|_| (f64::from(rng.below(65_536)) / 16.0) as i16 - 2048).collect();
        for i in 1..noise.len() {
            noise[i - 1] = noise[i] - noise[i - 1];
        }
        noise.truncate(ms * 48);
        noise
    }

    #[test]
    fn the_vowel_is_stretched_and_not_the_hiss_before_it() {
        let said = [vec![0; 4800], hiss(120), buzz(110.0, 200), vec![0; 4800]].concat();
        let word = Word::new(&said);
        let begins = |sung: &[i16]| {
            let looks: Vec<Vec<f32>> = sung.chunks(LOOK).map(|part| part.iter().map(|x| f32::from(*x)).collect()).collect();
            looks.iter().position(|part| loudness(part) > 500.0 && !hisses(part)).unwrap() * 10
        };
        for ms in [320, 600, 2400] {
            let sung = word.sung(50, ms * 48);
            assert!((100..=140).contains(&begins(&sung)), "{ms}: {}", begins(&sung));
            assert!(sounds_for(&sung) + 20 >= ms);
        }
        // There is no room for it: all of the word is there, faster.
        let short = word.sung(50, 100 * 48);
        assert!((20..=60).contains(&begins(&short)), "{}", begins(&short));
    }

    #[test]
    fn a_word_ends_where_the_voice_goes_on_with_something_else() {
        let quiet = |ms: usize| vec![0; ms * 48];
        let word = |parts: &[Vec<i16>]| Word::new(&parts.concat()).sound.len() / 48;
        let breath: Vec<i16> = hiss(60).iter().map(|x| x / 12).collect();
        assert_eq!(word(&[quiet(300), breath, quiet(200), buzz(110.0, 200), quiet(240), buzz(90.0, 100), quiet(50)]), 200);
        assert_eq!(word(&[quiet(300), buzz(110.0, 200), quiet(120), buzz(90.0, 100), quiet(50)]), 420, "one word, as birthday");
    }

    #[test]
    fn what_has_no_voice_in_it_is_no_louder_and_does_no_harm() {
        assert!(Word::new(&[]).sung(50, 4800).iter().all(|x| *x == 0));
        assert!(Word::new(&vec![0; 9600]).sung(50, 4800).iter().all(|x| *x == 0));
        assert_eq!(Word::new(&buzz(110.0, 200)).sung(50, 0), [0; 0]);
        let sung = Word::new(&hiss(300)).sung(50, 600 * 48);
        assert_eq!(sounds_for(&sung), 600);
    }
}
