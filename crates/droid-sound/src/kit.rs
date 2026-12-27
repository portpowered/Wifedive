//! A drum kit, and what a pad does to the sound on it. The drums are made in code, like the droid sounds:
//! no recordings.

use std::f64::consts::TAU;

use crate::sounds::{FADE, Rng, SAMPLE_RATE, det_exp2, det_sin, sample};

/// The drums, by name.
pub const DRUMS: [&str; 8] = ["kick", "snare", "hat", "clap", "open-hat", "tom", "rim", "bell"];

/// The samples of a drum, 48 kHz mono; `None` for a name that is none.
#[must_use]
pub fn drum(name: &str) -> Option<Vec<i16>> {
    // How long it lasts, and how loud it is `t` seconds after it was struck, noise and all.
    let made = match name {
        "kick" => strike(320, |t, _| fall(t, 0.09) * swept(t, 48.0, 110.0, 0.035)),
        "snare" => strike(220, |t, noise| 0.45 * fall(t, 0.05) * swept(t, 185.0, 60.0, 0.02) + 0.55 * fall(t, 0.055) * noise),
        "hat" => strike(70, |t, noise| 0.6 * fall(t, 0.015) * noise),
        // Three hands, one after the other.
        "clap" => strike(240, |t, noise| {
            let since = if t < 0.022 { t % 0.011 } else { t - 0.022 };
            0.85 * fall(since, if t < 0.022 { 0.006 } else { 0.05 }) * noise
        }),
        "open-hat" => strike(360, |t, noise| 0.5 * fall(t, 0.1) * noise),
        "tom" => strike(340, |t, _| 0.9 * fall(t, 0.1) * swept(t, 105.0, 60.0, 0.05)),
        "rim" => strike(60, |t, noise| fall(t, 0.012) * (0.75 * det_sin(TAU * 1700.0 * t) + 0.25 * noise)),
        "bell" => strike(300, |t, _| fall(t, 0.08) * 0.5 * (det_sin(TAU * 562.0 * t) + det_sin(TAU * 845.0 * t))),
        _ => return None,
    };
    Some(made)
}

/// `ms` milliseconds of what `at` says for each moment, given white noise that keeps only what is high.
fn strike(ms: u32, at: impl Fn(f64, f64) -> f64) -> Vec<i16> {
    let (mut rng, mut last) = (Rng::new(1), 0.0);
    let mut made: Vec<i16> = (0..ms * SAMPLE_RATE / 1000)
        .map(|i| {
            let t = f64::from(i) / f64::from(SAMPLE_RATE);
            let white = f64::from(rng.below(65_536)) / 32_768.0 - 1.0;
            let high = (white - std::mem::replace(&mut last, white)) / 2.0;
            sample(at(t, high).clamp(-1.0, 1.0))
        })
        .collect();
    fade_out(&mut made);
    made
}

/// Falls to a third in `secs`, from 1.
fn fall(t: f64, secs: f64) -> f64 {
    det_exp2(-t / secs * std::f64::consts::LOG2_E)
}

/// A tone that falls by `drop` Hz to `hz`, most of it within `secs`.
fn swept(t: f64, hz: f64, drop: f64, secs: f64) -> f64 {
    det_sin(TAU * (hz * t + drop * secs * (1.0 - fall(t, secs))))
}

/// `sound` higher or lower by `pitch` semitones, `length` percent of it, at `gain` times its loudness.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)] // a place in a sound of seconds
pub fn shaped(sound: &[i16], pitch: i32, length: u32, gain: f64) -> Vec<i16> {
    let step = det_exp2(f64::from(pitch) / 12.0);
    let len = (sound.len() as f64 / step * f64::from(length) / 100.0) as usize;
    let mut made: Vec<i16> = (0..len)
        .map(|i| {
            let at = i as f64 * step;
            let (a, part) = (at as usize, at.fract());
            let value = |i: usize| f64::from(sound.get(i).copied().unwrap_or_default());
            ((value(a) * (1.0 - part) + value(a + 1) * part) * gain) as i16
        })
        .collect();
    if length < 100 {
        fade_out(&mut made);
    }
    made
}

/// Fades the last 10 ms.
pub fn fade_out(sound: &mut [i16]) {
    let fade = i32::try_from(FADE).unwrap_or(1);
    for (i, s) in (0..fade).zip(sound.iter_mut().rev()) {
        *s = i16::try_from(i32::from(*s) * i / fade).unwrap_or_default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_drum_begins_at_once_is_loud_enough_and_ends_in_silence() {
        for name in DRUMS {
            let sound = drum(name).unwrap();
            let peak = |s: &[i16]| s.iter().map(|x| x.unsigned_abs()).max().unwrap();
            assert!((6000..=23_000).contains(&peak(&sound)), "{name}: {}", peak(&sound));
            assert!(peak(&sound[..240]) > peak(&sound) / 4, "{name} begins late");
            assert!(peak(&sound[sound.len() - 48..]) < 300, "{name} is cut off");
            assert!(sound.len() < 48 * 400);
        }
        assert_eq!(drum("harp"), None);
    }

    #[test]
    fn a_pad_changes_pitch_length_and_level() {
        let tone: Vec<i16> = (0..4800).map(|i| if i % 100 < 50 { 1000 } else { -1000 }).collect();
        let crossings = |s: &[i16]| s.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
        assert_eq!(shaped(&tone, 0, 100, 1.0), tone);
        let up = shaped(&tone, 12, 100, 0.5);
        assert_eq!((up.len(), crossings(&up), up[10]), (2400, crossings(&tone), 500), "twice as high is half as long");
        let short = shaped(&tone, 0, 50, 1.0);
        assert_eq!((short.len(), short[2399]), (2400, 0));
    }
}
