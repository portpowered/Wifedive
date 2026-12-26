//! A piano of 13 keys, C4 to C5: keys held together, and one tune recorded, played again or kept.

use std::time::{Duration, Instant};

use crate::canvas::{BG, CARD, Canvas, Color, Hits, MINT, Rect, WHITE};
use crate::sounds::saved_notes;
use crate::{font, small};

pub const NOTES: [&str; 13] = ["C4", "C#4", "D4", "D#4", "E4", "F4", "F#4", "G4", "G#4", "A4", "A#4", "B4", "C5"];
/// The letter that plays each key.
const LETTERS: &str = "awsedftgyhujk";
const WHITE_KEYS: [usize; 8] = [0, 2, 4, 5, 7, 9, 11, 12];
/// A black key, and the white key it is left of.
const BLACK_KEYS: [(u32, usize); 5] = [(1, 1), (2, 3), (4, 6), (5, 8), (6, 10)];
/// How long a key stays lit.
const LIT: Duration = Duration::from_millis(450);
/// The most keys of a tune, the latest one can start, and how long it can last, in milliseconds.
const MAX_KEYS: usize = 64;
const LAST_START: u32 = 9750;
const MAX_TUNE: u32 = 10_000;
/// How long a key of a tune sounds, in milliseconds.
const HELD: std::ops::RangeInclusive<u32> = 120..=4000;

/// The key that `letter` plays.
#[must_use]
pub fn key(letter: char) -> Option<usize> {
    LETTERS.find(letter.to_ascii_lowercase())
}

/// What the piano sounds through.
pub trait Instrument {
    type Error;
    /// Sounds key `n`; a `held` one until [`Instrument::release`], at most 4 seconds.
    ///
    /// # Errors
    /// The speaker does not take it.
    fn sound(&mut self, n: usize, held: bool) -> Result<(), Self::Error>;
    fn release(&mut self, n: usize);
}

/// The note line that key `n` plays.
#[must_use]
pub fn note(n: usize, held: bool) -> String {
    if held { format!("{}:16", NOTES[n]) } else { NOTES[n].to_owned() }
}

struct Held {
    since: Instant,
    /// Its place in the tune, when one is recorded.
    index: Option<usize>,
}

#[derive(Default)]
pub struct Piano {
    held: [Option<Held>; NOTES.len()],
    pointed: Option<usize>,
    lit: Option<(usize, Instant)>,
    recording: Option<Instant>,
    /// `start:key:duration`, in milliseconds.
    tune: Vec<String>,
}

impl Piano {
    /// Plays key `n`, once or held until it is let go. `true` when the recording is full and
    /// this key is not in it.
    ///
    /// # Errors
    /// The instrument's.
    pub fn play<I: Instrument>(&mut self, n: usize, held: bool, instrument: &mut I) -> Result<bool, I::Error> {
        if held && self.held[n].is_some() {
            return Ok(false);
        }
        let now = Instant::now();
        instrument.sound(n, held)?;
        self.lit = Some((n, now));
        let mut full = false;
        let mut index = None;
        if let Some(start) = self.recording {
            let at = ms(now.saturating_duration_since(start));
            full = at > LAST_START || self.tune.len() >= MAX_KEYS;
            if full {
                self.recording = None;
            } else {
                index = Some(self.tune.len());
                self.tune.push(format!("{at}:{}", NOTES[n]));
            }
        }
        if held {
            self.held[n] = Some(Held { since: now, index });
        }
        Ok(full)
    }

    /// Holds key `n` with the pointer, until [`Piano::pointer_up`].
    ///
    /// # Errors
    /// The instrument's.
    pub fn pointer_down<I: Instrument>(&mut self, n: usize, instrument: &mut I) -> Result<bool, I::Error> {
        self.pointed = Some(n);
        self.play(n, true, instrument)
    }

    pub fn pointer_up(&mut self, instrument: &mut impl Instrument) {
        if let Some(n) = self.pointed.take() {
            self.release(n, instrument);
        }
    }

    pub fn release(&mut self, n: usize, instrument: &mut impl Instrument) {
        let Some(held) = self.held[n].take() else { return };
        instrument.release(n);
        if let Some(entry) = held.index.and_then(|i| self.tune.get_mut(i)) {
            let start = entry.split(':').next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let duration = ms(held.since.elapsed()).clamp(*HELD.start(), *HELD.end()).min(MAX_TUNE - start);
            entry.push(':');
            entry.push_str(&duration.to_string());
        }
    }

    /// Lets go of every key.
    pub fn release_all(&mut self, instrument: &mut impl Instrument) {
        for n in 0..NOTES.len() {
            self.release(n, instrument);
        }
        self.pointed = None;
    }

    #[must_use]
    pub fn recording(&self) -> bool {
        self.recording.is_some()
    }

    /// Starts a new tune, or ends the one that is recorded.
    pub fn record(&mut self) {
        if self.recording.take().is_none() {
            self.tune.clear();
            self.recording = Some(Instant::now());
        }
    }

    /// Keys in the tune.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tune.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tune.is_empty()
    }

    /// Ends the recording and returns the tune as text for [`render`]; `None` without one.
    pub fn tune(&mut self) -> Option<String> {
        if self.tune.is_empty() {
            return None;
        }
        self.recording = None;
        Some(self.tune.join(" "))
    }

    /// Draws the keyboard over `area`.
    pub fn draw(&self, canvas: &mut Canvas<'_>, (x, y, w, h): Rect) -> Hits<usize> {
        const GAP: u32 = 4;
        let step = (w + GAP) / small(WHITE_KEYS.len());
        let mut hits = Hits::new();
        for (i, n) in WHITE_KEYS.into_iter().enumerate() {
            hits.push(self.draw_key(canvas, n, (x + small(i) * step, y, step - GAP, h), (WHITE, BG)));
        }
        let black = step * 15 / 26;
        for (i, n) in BLACK_KEYS {
            hits.push(self.draw_key(canvas, n, (x + i * step - black / 2 - GAP / 2, y, black, h * 35 / 62), (CARD, WHITE)));
        }
        hits
    }

    fn draw_key(&self, canvas: &mut Canvas<'_>, n: usize, r: Rect, (color, ink): (Color, Color)) -> (Rect, usize) {
        let lit = self.lit.is_some_and(|(key, at)| key == n && at.elapsed() < LIT);
        canvas.fill(r, if lit { MINT } else { color });
        let (x, y, w, h) = r;
        canvas.text((x + w.saturating_sub(font::text_width(NOTES[n], 2)) / 2, y + h.saturating_sub(36)), 2, ink, NOTES[n]);
        (r, n)
    }
}

fn ms(t: Duration) -> u32 {
    u32::try_from(t.as_millis()).unwrap_or(u32::MAX)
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
    let mut mix: Vec<i32> = vec![];
    for (i, event) in tune.split_whitespace().enumerate() {
        let (at, key) = event.split_once(':').ok_or("use keys milliseconds:key")?;
        let at = within(at, 0..=LAST_START)? as usize * 48;
        let (key, duration) = key.split_once(':').unwrap_or((key, "250"));
        let duration = within(duration, HELD)?;
        if i >= MAX_KEYS || !NOTES.contains(&key) {
            return Err("use up to 64 piano keys".into());
        }
        let voice = saved_notes(&format!("{key}:{}", f64::from(duration) / 250.))?;
        mix.resize(mix.len().max(at + voice.len()), 0);
        for (sum, value) in mix[at..].iter_mut().zip(voice) {
            *sum += i32::from(value);
        }
    }
    if mix.is_empty() {
        return Err("empty performance".into());
    }
    let peak = mix.iter().map(|v| v.abs()).max().unwrap_or_default().max(26_000);
    Ok(mix.into_iter().map(|v| i16::try_from(i64::from(v) * 26_000 / i64::from(peak)).unwrap_or_default()).collect())
}

fn within(text: &str, range: std::ops::RangeInclusive<u32>) -> Result<u32, String> {
    text.parse().ok().filter(|n| range.contains(n)).ok_or_else(|| format!("expected {} to {}", range.start(), range.end()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::contains;

    #[derive(Default)]
    struct Heard(Vec<String>, bool);
    impl Instrument for Heard {
        type Error = &'static str;
        fn sound(&mut self, n: usize, held: bool) -> Result<(), &'static str> {
            if self.1 {
                return Err("no speaker");
            }
            self.0.push(note(n, held));
            Ok(())
        }
        fn release(&mut self, n: usize) {
            self.0.push(format!("-{}", NOTES[n]));
        }
    }

    #[test]
    fn held_keys_sound_once_and_each_ends_when_it_is_let_go() {
        let (mut piano, mut out) = (Piano::default(), Heard::default());
        for letter in ['a', 'A', 'w'] {
            piano.play(key(letter).unwrap(), true, &mut out).unwrap();
        }
        piano.pointer_down(12, &mut out).unwrap();
        piano.pointer_up(&mut out);
        piano.pointer_up(&mut out);
        piano.release(0, &mut out);
        piano.release_all(&mut out);
        piano.play(4, false, &mut out).unwrap();
        assert_eq!(out.0, ["C4:16", "C#4:16", "C5:16", "-C5", "-C4", "-C#4", "E4"]);
        out.1 = true;
        assert!(piano.play(0, true, &mut out).is_err());
        out.1 = false;
        piano.play(0, true, &mut out).unwrap();
        assert_eq!(out.0.last().unwrap(), "C4:16", "a key that made no sound is not held");
        assert_eq!(key('z'), None);
    }

    #[test]
    fn a_tune_keeps_its_keys_and_plays_again() {
        let (mut piano, mut out) = (Piano::default(), Heard::default());
        assert_eq!(piano.tune(), None);
        piano.record();
        assert!(piano.recording());
        piano.play(0, true, &mut out).unwrap();
        piano.play(4, false, &mut out).unwrap();
        piano.release(0, &mut out);
        let tune = piano.tune().unwrap();
        assert!(!piano.recording() && piano.len() == 2);
        let parts: Vec<_> = tune.split(' ').map(|e| e.split(':').skip(1).collect::<Vec<_>>()).collect();
        assert_eq!(parts, [vec!["C4", "120"], vec!["E4"]]);
        assert!(render(&tune).unwrap().len() >= 250 * 48);

        piano.record();
        assert!(piano.is_empty());
        for _ in 0..MAX_KEYS {
            assert!(!piano.play(2, false, &mut out).unwrap());
        }
        assert!(piano.play(2, false, &mut out).unwrap(), "full");
        assert!(!piano.recording());
        assert_eq!(piano.len(), MAX_KEYS);
    }

    #[test]
    fn a_bad_tune_is_refused() {
        for bad in ["", "C4", "0:H4", "9999:C4", "0:C4:9", "0:C4:4001", &"0:C4 ".repeat(65)] {
            assert!(render(bad).is_err(), "{bad}");
        }
        let chord = render("0:C4 0:E4 0:G4 0:C5").unwrap();
        assert!(chord.iter().all(|v| v.unsigned_abs() <= 26_000));
    }

    #[test]
    fn every_key_can_be_clicked_at_any_size() {
        for area in [(64, 170, 828, 310), (10, 20, 640, 240)] {
            let mut px = vec![0; 960 * 640 * 4];
            let hits = Piano::default().draw(&mut Canvas::new(&mut px, 960), area);
            let mut seen: Vec<_> = hits
                .iter()
                .map(|&((x, y, w, h), n)| {
                    let low = (x + w / 2, y + h - 2);
                    assert!(contains(area, low) && contains(area, (x, y)), "{n}");
                    let &(_, top) = hits.iter().rev().find(|(r, _)| contains(*r, low)).unwrap();
                    assert_eq!(top, n);
                    n
                })
                .collect();
            seen.sort_unstable();
            assert_eq!(seen, (0..NOTES.len()).collect::<Vec<_>>());
        }
    }
}
