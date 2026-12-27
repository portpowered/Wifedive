//! Singing: a line that the droid wrote, a word on each note of the melody of the pattern that plays. The
//! program makes the words, which takes a moment, and hands them over; they begin with the next bar then.

use std::time::{Duration, Instant};

use droid_sound::mixer::LEAD;
use droid_sound::sing::Word;
use droid_sound::sounds::SAMPLE_RATE;

use super::state::{Hit, STEPS};
use super::{Midi, whole};
use crate::app::Host;

/// What the first word is let go by, see [`super::KEYS`]. The next has the next number.
const VOICE: usize = 3000;
/// Where the melody is sung, by its middle: C3 to C4. The droid speaks at about A2, and the keys begin higher.
const LOWEST: i32 = 48;
/// How far one word may reach into the next unheard: its own end is that soft.
const OVERLAP: Duration = Duration::from_millis(5);

#[derive(Default)]
pub(super) struct Song {
    /// Empty while they are made.
    words: Vec<Word>,
    /// How far the melody is moved for the voice, in semitones, once the line has begun.
    moved: Option<i32>,
    /// When the word that was planned last is through.
    end: Option<Instant>,
    /// The words that the next one cuts short, and when: a tempo that rises has them end too late.
    cuts: Vec<(Instant, usize)>,
}

/// A note of the melody: the step it begins at, and how many it takes.
struct Tone {
    step: usize,
    note: u8,
    steps: usize,
}

impl Midi {
    /// Begins a line, if what the droid writes is to be sung now. Then [`Midi::sing`] brings its words.
    pub fn begin_song(&mut self) -> bool {
        let sings = self.sing && self.can_sing && self.playing.is_some() && !self.melody().is_empty();
        if sings {
            self.song = Some(Song::default());
            self.words.clear();
        }
        sings
    }

    /// Sings the words of the line that was begun, unless that has ended.
    pub fn sing(&mut self, words: Vec<Word>) {
        if let Some(song) = &mut self.song {
            song.words = words;
        }
    }

    /// Whether a line is made or sung.
    #[must_use]
    pub fn singing(&self) -> bool {
        self.song.is_some()
    }

    /// How many words of the last line were sung.
    #[must_use]
    pub fn sung(&self) -> usize {
        self.words.iter().filter(|word| word.get()).count()
    }

    /// Ends the line. The music goes on. A word that has not begun is not sung.
    pub fn end_song(&mut self, host: &Host) {
        if self.song.take().is_some() {
            for word in 0..self.words.len() {
                host.sound.release(VOICE + word);
            }
        }
    }

    /// Ends a line that is through, or has lost its melody.
    pub(super) fn check_song(&mut self, host: &Host) {
        let now = host.sound.now();
        let Some(song) = &mut self.song else { return };
        song.cuts.retain(|(at, word)| {
            // What sounds until then is on its way to the speaker already.
            let waits = *at > now + LEAD;
            if !waits {
                host.sound.release(VOICE + word);
            }
            waits
        });
        let through = song.words.len() == self.words.len() && song.end.is_some_and(|end| now >= end);
        if through || self.melody().is_empty() {
            self.end_song(host);
        }
    }

    /// Plans the word for a step of the count, which is `bar` of the pattern, 1 to 16, and due `at`.
    pub(super) fn plan_word(&mut self, step: u64, bar: usize, at: Instant, host: &Host) -> Result<(), String> {
        let melody = self.melody();
        let Some(song) = self.song.as_mut().filter(|song| !song.words.is_empty()) else { return Ok(()) };
        if song.moved.is_none() && bar == 1 {
            let middle = melody.iter().map(|tone| i32::from(tone.note)).sum::<i32>() / i32::try_from(melody.len()).unwrap_or(1).max(1);
            song.moved = Some(-(middle - LOWEST).div_euclid(12) * 12);
        }
        let (Some(moved), Some(tone)) = (song.moved, melody.iter().find(|tone| tone.step == bar)) else { return Ok(()) };
        let Some(word) = self.song.as_ref().and_then(|song| song.words.get(self.words.len())) else { return Ok(()) };
        let end = self.due(step + tone.steps as u64, host);
        let long = end.saturating_duration_since(at).as_secs_f64() * f64::from(SAMPLE_RATE);
        let note = u8::try_from(i32::from(tone.note) + moved).unwrap_or(tone.note);
        let sound = word.sung(note, usize::try_from(whole(long)).unwrap_or_default());
        let number = self.words.len();
        if let Some(song) = &mut self.song
            && song.end.replace(end).is_some_and(|before| before > at + OVERLAP)
        {
            song.cuts.push((at, number - 1));
        }
        self.words.push(host.sound.sing(sound, VOICE + number, at).map_err(|_| super::BUSY.to_owned())?);
        Ok(())
    }

    /// The pattern's keys as one voice can sing them: the highest of a chord, and each until the next one at most.
    fn melody(&self) -> Vec<Tone> {
        let hits = &self.state.patterns[self.pattern].hits;
        let mut tones: Vec<Tone> = (1..=STEPS)
            .filter_map(|at| {
                let here = hits.iter().filter_map(|hit| match *hit {
                    Hit::Note { step, note, steps, .. } if step == at => Some(Tone { step, note, steps }),
                    _ => None,
                });
                here.max_by_key(|tone| tone.note)
            })
            .collect();
        for i in 0..tones.len() {
            let next = tones.get(i + 1).map_or(tones[0].step + STEPS, |next| next.step);
            tones[i].steps = tones[i].steps.min(next - tones[i].step);
        }
        tones
    }
}
