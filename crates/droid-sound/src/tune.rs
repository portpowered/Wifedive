//! Tunes that were recorded on the desktop's piano, which the MIDI tab took the place of. They are kept as text and
//! still play: `keys 0:C4:250 300:E4:500` is one, each key as `start:key:duration` in milliseconds. A saved text
//! without `keys` is a note line ([`sounds`](crate::sounds)).

use crate::sounds::{fade, saved_notes, wave};

/// C4 as a MIDI note.
const C4: u8 = 60;
/// The keys that piano had, C4 to C5.
const NOTES: [&str; 13] = ["C4", "C#4", "D4", "D#4", "E4", "F4", "F#4", "G4", "G#4", "A4", "A#4", "B4", "C5"];
/// The most keys of a tune, and the latest one can start, in milliseconds.
const MAX_KEYS: usize = 64;
const LAST_START: u32 = 9750;
/// How long a key of a tune sounds, in milliseconds.
const HELD: std::ops::RangeInclusive<u32> = 120..=4000;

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
    let mut keys = vec![];
    for (i, event) in tune.split_whitespace().enumerate() {
        let (at, key) = event.split_once(':').ok_or("use keys milliseconds:key")?;
        let at = within(at, 0..=LAST_START)? as usize * 48;
        let (key, duration) = key.split_once(':').unwrap_or((key, "250"));
        let duration = within(duration, HELD)?;
        let note = NOTES.iter().position(|note| *note == key).filter(|_| i < MAX_KEYS).ok_or("use up to 64 piano keys")?;
        keys.push((at, note, duration as usize * 48));
    }
    if keys.is_empty() {
        return Err("empty performance".into());
    }
    // Each note is made once, as long as its longest key: 64 keys of 4 s take a second otherwise.
    let notes: Vec<Vec<i16>> = (C4..)
        .zip(0..NOTES.len())
        .map(|(midi, note)| {
            let longest = keys.iter().filter(|key| key.1 == note).map(|key| key.2).max().unwrap_or_default();
            wave(midi, midi, u32::try_from(longest).unwrap_or_default()).collect()
        })
        .collect();
    Ok(mixed(keys.into_iter().map(|(at, note, len)| {
        let mut key = notes[note][..len].to_vec();
        fade(&mut key);
        (at, key)
    })))
}

/// Sounds over each other as one, each with the sample it begins at. No louder than the mixer makes it.
pub fn mixed(parts: impl IntoIterator<Item = (usize, impl AsRef<[i16]>)>) -> Vec<i16> {
    let mut mix: Vec<i32> = vec![];
    for (at, voice) in parts {
        let voice = voice.as_ref();
        mix.resize(mix.len().max(at + voice.len()), 0);
        for (sum, value) in mix[at..].iter_mut().zip(voice) {
            *sum += i32::from(*value);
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
    fn a_key_of_a_tune_sounds_as_its_note_alone() {
        let alone = |notes: &str| saved_notes(notes).unwrap();
        let parts = [(0, alone("C4:16")), (4800, alone("C#4:1")), (9600, alone("C4:0.48")), (9600, alone("C5:2"))];
        assert_eq!(render("0:C4:4000 100:C#4 200:C4:120 200:C5:500").unwrap(), mixed(parts));
    }

    #[test]
    fn a_bad_tune_is_refused() {
        for bad in ["", "C4", "0:H4", "9999:C4", "0:C4:9", "0:C4:4001", &"0:C4 ".repeat(65)] {
            assert!(render(bad).is_err(), "{bad}");
        }
        let chord = render("0:C4 0:E4 0:G4 0:C5").unwrap();
        assert!(chord.iter().all(|v| v.unsigned_abs() <= 26_000));
    }
}
