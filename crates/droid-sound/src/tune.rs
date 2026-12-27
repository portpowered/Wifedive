//! The piano's keys and its tunes as text: `keys 0:C4:250 300:E4:500` is a saved tune, each key as
//! `start:key:duration` in milliseconds. A saved text without `keys` is a note line ([`sounds`](crate::sounds)).

use crate::sounds::saved_notes;

/// The keys of the piano, C4 to C5.
pub const NOTES: [&str; 13] = ["C4", "C#4", "D4", "D#4", "E4", "F4", "F#4", "G4", "G#4", "A4", "A#4", "B4", "C5"];
/// The most keys of a tune, the latest one can start, and how long it can last, in milliseconds.
pub const MAX_KEYS: usize = 64;
pub const LAST_START: u32 = 9750;
pub const MAX_TUNE: u32 = 10_000;
/// How long a key of a tune sounds, in milliseconds.
pub const HELD: std::ops::RangeInclusive<u32> = 120..=4000;

/// The note line that key `n` plays.
#[must_use]
pub fn note(n: usize, held: bool) -> String {
    if held { format!("{}:16", NOTES[n]) } else { NOTES[n].to_owned() }
}

/// What the text of a saved tune begins with; the rest is for [`render`].
pub const TUNE: &str = "keys ";

/// The sound of a saved text: a tune, or else notes as in [`saved_notes`].
///
/// # Errors
/// What is wrong with the text.
pub fn saved_sound(text: &str) -> Result<Vec<i16>, String> {
    match text.trim_start().strip_prefix(TUNE) {
        Some(tune) => render(tune),
        None => saved_notes(text),
    }
}

/// The sound of a tune: `start:key` or `start:key:duration` in milliseconds, with spaces between.
///
/// # Errors
/// What is wrong with the text.
pub fn render(tune: &str) -> Result<Vec<i16>, String> {
    let mut parts = vec![];
    for (i, event) in tune.split_whitespace().enumerate() {
        let (at, key) = event.split_once(':').ok_or("use keys milliseconds:key")?;
        let at = within(at, 0..=LAST_START)? as usize * 48;
        let (key, duration) = key.split_once(':').unwrap_or((key, "250"));
        let duration = within(duration, HELD)?;
        if i >= MAX_KEYS || !NOTES.contains(&key) {
            return Err("use up to 64 piano keys".into());
        }
        parts.push((at, saved_notes(&format!("{key}:{}", f64::from(duration) / 250.))?));
    }
    if parts.is_empty() {
        return Err("empty performance".into());
    }
    Ok(mixed(parts))
}

/// Sounds over each other as one, each with the sample it begins at. No louder than the mixer makes it.
pub fn mixed(parts: impl IntoIterator<Item = (usize, Vec<i16>)>) -> Vec<i16> {
    let mut mix: Vec<i32> = vec![];
    for (at, voice) in parts {
        mix.resize(mix.len().max(at + voice.len()), 0);
        for (sum, value) in mix[at..].iter_mut().zip(voice) {
            *sum += i32::from(value);
        }
    }
    let peak = mix.iter().map(|v| v.abs()).max().unwrap_or_default().max(26_000);
    mix.into_iter().map(|v| i16::try_from(i64::from(v) * 26_000 / i64::from(peak)).unwrap_or_default()).collect()
}

fn within(text: &str, range: std::ops::RangeInclusive<u32>) -> Result<u32, String> {
    text.parse().ok().filter(|n| range.contains(n)).ok_or_else(|| format!("expected {} to {}", range.start(), range.end()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bad_tune_is_refused() {
        for bad in ["", "C4", "0:H4", "9999:C4", "0:C4:9", "0:C4:4001", &"0:C4 ".repeat(65)] {
            assert!(render(bad).is_err(), "{bad}");
        }
        let chord = render("0:C4 0:E4 0:G4 0:C5").unwrap();
        assert!(chord.iter().all(|v| v.unsigned_abs() <= 26_000));
    }
}
