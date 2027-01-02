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
    let tone = |t: f64, times: f64| det_sin(TAU * hz * times * t);
    match name {
        "pluck" => Some(plucked(hz)),
        "piano" => Some(struck(900, 0.3, |t| (tone(t, 1.0) + 0.4 * tone(t, 2.0) + 0.2 * tone(t, 3.0)) / 1.3)),
        "bell" => Some(struck(1200, 0.4, |t| (tone(t, 1.0) + 0.5 * tone(t, 2.76)) / 1.2)),
        "beep" => Some(struck(200, 0.4, |t| tone(t, 1.0))),
        "drum" => drum("kick"),
        "click" => drum("rim"),
        "snare" | "hat" | "clap" => drum(name),
        _ => None,
    }
}

/// `ms` milliseconds of what `at` says for each moment, falling to a third in `secs`.
fn struck(ms: u32, secs: f64, at: impl Fn(f64) -> f64) -> Vec<i16> {
    let fall = |t: f64| det_exp2(-t / secs * std::f64::consts::LOG2_E);
    let begin = |t: f64| (t / 0.003).min(1.0);
    faded((0..ms * SAMPLE_RATE / 1000).map(|i| {
        let t = f64::from(i) / f64::from(SAMPLE_RATE);
        LOUD * begin(t) * fall(t) * at(t)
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
    fn a_string_is_in_tune() {
        for (key, right) in [(40, 82.41), (57, 220.0), (69, 440.0)] {
            let heard = hz(&note("pluck", key).unwrap(), right);
            assert!((heard / right - 1.0).abs() < 0.01, "{key}: {heard} Hz");
        }
    }
}
