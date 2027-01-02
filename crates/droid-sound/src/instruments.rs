//! Single notes of a few instruments, made in code like the [`kit`](crate::kit): no recordings.

use std::f64::consts::TAU;

use crate::kit::{drum, fade_out};
use crate::sounds::{Rng, SAMPLE_RATE, det_exp2, det_sin, midi_hz, sample};

/// What can be played, by name. The last five are drums, and sound the same on every key.
pub const INSTRUMENTS: [&str; 9] = ["pluck", "piano", "beep", "bell", "drum", "click", "snare", "hat", "clap"];
/// The keys there are, as in MIDI: three octaves below middle C to three above.
pub const KEYS: std::ops::RangeInclusive<i32> = 24..=96;

/// How loud a note begins. Six at once are seldom louder than the mixer lets through.
const LOUD: f64 = 0.25;

/// The samples of a note, 48 kHz mono; `None` for another name or key.
#[must_use]
pub fn note(name: &str, key: i32) -> Option<Vec<i16>> {
    if !KEYS.contains(&key) {
        return None;
    }
    let hz = midi_hz(f64::from(key));
    match name {
        "pluck" => Some(plucked(hz)),
        "piano" => Some(struck(900, 0.3, hz, &[(1.0, 0.77), (2.0, 0.31), (3.0, 0.15)])),
        "bell" => Some(struck(1200, 0.4, hz, &[(1.0, 0.83), (2.76, 0.42)])),
        "beep" => Some(struck(200, 0.4, hz, &[(1.0, 1.0)])),
        "drum" => drum("kick"),
        "click" => drum("rim"),
        "snare" | "hat" | "clap" => drum(name),
        _ => None,
    }
}

/// `ms` milliseconds of tones, each so many times `hz` and so loud, falling to a third in `secs`. A tone and its fall
/// are carried from one sample to the next, which is many times faster than a sine for each: a droid's panel waits.
fn struck(ms: u32, secs: f64, hz: f64, tones: &[(f64, f64)]) -> Vec<i16> {
    let rate = f64::from(SAMPLE_RATE);
    // sin(n + 1) = 2 cos(1) sin(n) - sin(n - 1), in steps of the tone.
    let mut waves: Vec<[f64; 3]> = tones
        .iter()
        .map(|(times, loud)| {
            let step = TAU * hz * times / rate;
            [2.0 * det_sin(step + TAU / 4.0), 0.0, -loud * det_sin(step)]
        })
        .collect();
    let falls = det_exp2(-std::f64::consts::LOG2_E / (secs * rate));
    let mut loud = LOUD;
    faded((0..ms * SAMPLE_RATE / 1000).map(|i| {
        let mut all = 0.0;
        for [turn, now, before] in &mut waves {
            all += *now;
            let next = *turn * *now - *before;
            *before = std::mem::replace(now, next);
        }
        loud *= falls;
        (f64::from(i) / (0.003 * rate)).min(1.0) * loud * all
    }))
}

/// A string (Karplus and Strong): noise as long as one swing, which loses its edges each time around.
fn plucked(hz: f64) -> Vec<i16> {
    let mut rng = Rng::new(1);
    let swing = f64::from(SAMPLE_RATE) / hz;
    // The mean of two samples takes half a sample off a swing, and `part` what is over, so that it is in tune.
    let whole = (swing + 0.5).ceil();
    let part = whole - 0.5 - swing;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 24 to 1469 samples
    let mut string: Vec<f64> = (0..whole as usize).map(|_| f64::from(rng.below(65_536)) / 32_768.0 - 1.0).collect();
    let len = string.len();
    faded((0..SAMPLE_RATE as usize).map(|i| {
        let [now, next, after] = [0, 1, 2].map(|ahead| string[(i + ahead) % len]);
        string[i % len] = 0.4985 * ((1.0 - part) * (now + next) + part * (next + after));
        LOUD * now
    }))
}

fn faded(made: impl Iterator<Item = f64>) -> Vec<i16> {
    let mut made: Vec<i16> = made.map(sample).collect();
    fade_out(&mut made);
    made
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How often a second `sound` swings, by the swing after which it is most like itself.
    fn hz(sound: &[i16], about: f64) -> f64 {
        let part: Vec<f64> = sound[4800..14_400].iter().map(|&s| f64::from(s)).collect();
        let near = |swing: usize| (0..4800).map(|i| part[i] * part[i + swing]).sum::<f64>();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let swing = (48_000.0 / about) as usize;
        let best = (swing * 9 / 10..=swing * 11 / 10).max_by(|a, b| near(*a).total_cmp(&near(*b))).unwrap();
        48_000.0 / f64::from(u32::try_from(best).unwrap())
    }

    #[test]
    fn every_instrument_has_a_note_on_every_key_and_nothing_else_has() {
        for name in INSTRUMENTS {
            for key in [24, 60, 96] {
                let note = note(name, key).unwrap();
                let loudest = note.iter().map(|s| s.unsigned_abs()).max().unwrap();
                assert!((1500..26_000).contains(&loudest), "{name} {key}: {loudest}");
                assert!(note.len() <= 60_000 && note.last().unwrap().unsigned_abs() < 200, "{name} {key}");
            }
        }
        assert!(note("organ", 60).is_none() && note("piano", 23).is_none() && note("piano", 97).is_none());
    }

    #[test]
    fn strings_are_in_tune() {
        for name in ["pluck", "piano"] {
            for (key, right) in [(40, 82.41), (57, 220.0), (69, 440.0)] {
                let heard = hz(&note(name, key).unwrap(), right);
                assert!((heard / right - 1.0).abs() < 0.01, "{name} {key}: {heard} Hz");
            }
        }
    }
}
