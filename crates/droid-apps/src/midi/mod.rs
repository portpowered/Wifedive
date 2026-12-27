//! A MIDI controller: pads that play drums, saved sounds and moves, a step sequencer with eight patterns, and
//! two octaves of keys.
//!
//! Time is counted in steps, a quarter of a beat each, on the clock of the speaker. [`App::tick`] plans every
//! sound that is due within [`AHEAD`] for its exact sample, so that neither a late tick nor another
//! tab being open is heard. A held move takes its beat from the same count.

mod song;
mod state;
#[cfg(test)]
mod tests;
mod view;

use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use droid_moves::Resolver as _;
use droid_moves::controls::{HELD_IDLE, IDLE};
use droid_moves::line::Item;
use droid_moves::macros::{Book, Filter, Kind, Macro};
use droid_sound::kit::{DRUMS, drum, shaped};
use droid_sound::mixer::{Begun, SOON, length};
use droid_sound::sounds::{MAX_SOUND_MS, Note, NoteLine, SAMPLE_RATE, render};
use droid_sound::tune;
use serde_json::json;

use self::song::Song;
use self::state::{Hit, MAX_BYTES, PADS, PATTERNS, Pad, Plays, RATES, STEPS};
pub use self::state::{State, Unread};
use self::view::{Button, Knob};
use crate::app::{App, Host, Input};
use crate::canvas::{Canvas, Hits, under};
use crate::look::Scale;
use crate::player::{BUSY, Player};

/// How far ahead sounds are planned: a tick may come so much later than the one before it, less [`SOON`].
const AHEAD: Duration = Duration::from_millis(250);
pub(crate) const TEMPO: RangeInclusive<u32> = 40..=200;
/// How long a key sounds at most, and how long on a speaker that cannot end it.
const LONGEST_NOTE: u32 = 4000;
const SHORT_NOTE: u32 = 250;
/// The most keys of one text.
const MAX_TYPED: usize = 16;
const BEAT: u64 = 4;
/// The letters that play the upper octave, laid out as its keys are.
const LETTERS: &str = "awsedftgyhujk";
/// What the sounds are let go by, besides the places of the pads: the keys by their note, and the pattern. The voice
/// has its own in [`song`].
const KEYS: usize = 1000;
const PATTERN: usize = 2000;

/// What was kept, or why nothing can be in this session, in words for the droid.
pub type Found = Result<State, String>;

/// What the steps and the lower encoders are for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Selected {
    /// A pad, by its place.
    Pad(usize),
    Keys,
}

/// The pattern that plays, from one step on.
struct Playing {
    start: u64,
    /// The first step that is not planned yet.
    next: u64,
    /// The speaker has all of it already, and it ends there.
    song: Option<u64>,
}

/// A pad whose sound is repeated.
struct Repeating {
    pad: usize,
    next: u64,
    /// Until it is clicked again, not until it is let go.
    latched: bool,
    /// What the speaker has taken and is not recorded: whether it has begun, and its step.
    planned: Vec<(Begun, u64)>,
}

/// The pad whose move is held.
struct Moving {
    pad: usize,
    /// Until it is clicked again.
    latched: bool,
    /// What the queue calls the hold: another tab may hold the same move later.
    id: u64,
}

/// A key that is down.
struct Down {
    note: u8,
    /// Its letter; without one, the pointer is on it.
    letter: Option<char>,
    since: Instant,
    /// The step it was recorded at while the pattern played: how long it is, is known when it comes up.
    step: Option<usize>,
}

#[allow(clippy::struct_excessive_bools)] // switches that go on and off apart
pub struct Midi {
    scale: Scale,
    book: Arc<Mutex<Book>>,
    state: State,
    /// Why nothing is kept in this session.
    lost: Option<String>,
    /// It has changed since it was last asked for.
    changed: bool,
    /// What is kept is not what is shown.
    unsaved: bool,
    failed: bool,

    pattern: usize,
    bank: usize,
    selected: Selected,
    repeat: bool,
    hold: bool,
    rec: bool,
    /// What the droid writes is sung.
    sing: bool,
    /// The droid has a voice, and, as of the last tick, a speaker that music and a voice can share.
    voice: bool,
    can_sing: bool,
    /// The step that is filled next while the pattern stands.
    cursor: usize,
    /// The lowest key, and the note that a click on a step puts there for the keys.
    low: u8,
    note: u8,
    /// How many steps such a note takes, and its strength.
    steps: usize,
    strength: u32,

    /// A moment and its place in the count of steps. The rest follows from the tempo.
    beat: Option<(Instant, f64)>,
    playing: Option<Playing>,
    repeating: Vec<Repeating>,
    moving: Option<Moving>,
    pressed: Option<usize>,
    down: Vec<Down>,
    /// The step that sounds now, for the picture.
    position: Option<usize>,
    /// What played last and why it ended, when that was not the droid's click.
    ended: Option<String>,
    song: Option<Song>,
    /// The words of the last line that the speaker has taken.
    words: Vec<Begun>,
    player: Player,
}

impl Midi {
    #[must_use]
    pub fn new(scale: Scale, book: Arc<Mutex<Book>>, found: Found) -> Midi {
        let (state, lost) = found.map_or_else(|why| (State::default(), Some(why)), |state| (state, None));
        Midi {
            scale,
            book,
            state,
            unsaved: lost.is_some(),
            lost,
            changed: false,
            failed: false,
            pattern: 0,
            bank: 0,
            selected: Selected::Pad(0),
            repeat: false,
            hold: false,
            rec: false,
            sing: false,
            voice: false,
            can_sing: false,
            cursor: 0,
            low: 48,
            note: 60,
            steps: 1,
            strength: 100,
            beat: None,
            playing: None,
            repeating: Vec::new(),
            moving: None,
            pressed: None,
            down: Vec::new(),
            position: None,
            ended: None,
            song: None,
            words: Vec::new(),
            player: Player::default(),
        }
    }

    /// The same, for a droid with a voice.
    #[must_use]
    pub fn with_voice(self, voice: bool) -> Midi {
        Midi { voice, ..self }
    }

    /// What is to be kept, if it has changed since the last time.
    pub fn changes(&mut self) -> Option<State> {
        std::mem::take(&mut self.changed).then(|| self.state.clone())
    }

    /// It was written to where it is kept, or not: then it is asked for again. `true` for the first failure in
    /// a row.
    pub fn stored(&mut self, ok: bool) -> bool {
        let first = !ok && !self.failed;
        self.failed = !ok;
        self.changed |= !ok;
        self.unsaved = self.changed;
        first
    }

    /// The names of the sounds on the pads.
    #[must_use]
    pub fn sounds(&self) -> Vec<&str> {
        let pads = self.state.pads.iter();
        pads.filter_map(|pad| if let Plays::Sound(name) = &pad.plays { Some(name.as_str()) } else { None }).collect()
    }

    /// What plays by itself: the pattern, or else pads that are held.
    #[must_use]
    pub fn playing(&self) -> Option<String> {
        if self.playing.is_some() {
            return Some(format!("Pattern {}", self.state.patterns[self.pattern].name));
        }
        let held: Vec<_> = self.repeating.iter().filter(|r| r.latched).collect();
        match held[..] {
            [] => None,
            [one] => Some(self.pad_name(one.pad)),
            _ => Some(format!("{} pads", held.len())),
        }
    }

    /// Why that ended, unless the droid ended it.
    #[must_use]
    pub fn ended(&self) -> Option<&str> {
        self.ended.as_deref()
    }

    /// Ends all that plays by itself; `why` when that is not what the droid clicked. A move that is held goes
    /// on: the queue of moves ends that.
    pub fn end(&mut self, why: Option<&str>, host: &Host) {
        let Some(name) = self.playing() else { return };
        for r in std::mem::take(&mut self.repeating) {
            self.silence(r, host);
        }
        self.end_pattern(host);
        host.report.row("music", json!({ "ended": name, "why": why.unwrap_or("released") }));
        self.ended = why.map(|why| format!("{name} ended: {why}"));
    }

    /// Ends the pattern, and the line that is sung to it.
    fn end_pattern(&mut self, host: &Host) {
        self.playing = None;
        self.cursor = 0;
        host.sound.release(PATTERN);
        self.end_song(host);
    }

    fn book(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // ---- The count of steps ----

    /// How long a step is, in seconds.
    fn step_secs(&self) -> f64 {
        15.0 / f64::from(self.state.tempo)
    }

    /// Where in the count of steps `at` is.
    fn place(&self, at: Instant) -> f64 {
        let Some((moment, place)) = self.beat else { return 0.0 };
        let since = at.saturating_duration_since(moment).as_secs_f64() - moment.saturating_duration_since(at).as_secs_f64();
        place + since / self.step_secs()
    }

    /// When a step is due. Every second one is late by the swing.
    fn due(&self, step: u64, host: &Host) -> Instant {
        let Some((moment, place)) = self.beat else { return host.sound.now() };
        let swing = if step.is_multiple_of(2) { 0.0 } else { f64::from(self.state.swing) / 200.0 };
        moment + Duration::from_secs_f64(((real(step) + swing - place) * self.step_secs()).max(0.0))
    }

    /// The next beat that can still be met; the count begins when nothing goes on yet.
    fn next_beat(&mut self, host: &Host) -> u64 {
        let mut soon = host.sound.now() + SOON;
        if self.playing.is_none() && self.repeating.is_empty() && self.moving.is_none() {
            self.beat = Some((soon, 0.0));
        }
        // The steps before a new tempo begins are timed by the old one, and planned already.
        soon = self.beat.map_or(soon, |(moment, _)| soon.max(moment));
        whole((self.place(soon) / real(BEAT) - 1e-6).ceil()) * BEAT
    }

    // ---- What is played ----

    /// Plans the sounds that are due within [`AHEAD`].
    fn plan(&mut self, host: &Host) {
        let now = host.sound.now();
        let mut played = Ok(());
        for i in 0..self.repeating.len() {
            while let Some((pad, step, at)) = self.repeating.get(i).map(|r| (r.pad, r.next, self.due(r.next, host)))
                && at < now + AHEAD
            {
                self.repeating[i].next += every(&self.state.pads[pad]);
                // One that was missed is not made up for.
                if at >= now && played.is_ok() {
                    match self.pad_sound(pad).and_then(|sound| self.sound(sound, Some(pad), at, host)) {
                        Ok(begun) => self.repeating[i].planned.push((begun, step)),
                        Err(why) => played = Err(why),
                    }
                }
            }
        }
        while let Some(playing) = &mut self.playing {
            let (step, song) = (playing.next, playing.song);
            if song.is_some_and(|end| step >= end) {
                break;
            }
            let bar = in_bar(step - playing.start) + 1;
            let at = self.due(step, host);
            if at >= now + AHEAD {
                break;
            }
            if let Some(playing) = &mut self.playing {
                playing.next += 1;
            }
            if at < now {
                continue;
            }
            for hit in self.hits(bar) {
                if let Some(name) = self.moves_of(hit) {
                    self.move_at(&name, at, host);
                } else if song.is_none() && played.is_ok() {
                    played = self.hit_sound(hit).map_or(Ok(()), |sound| self.sound(sound, Some(PATTERN), at, host).map(drop));
                }
            }
            played = played.and_then(|()| self.plan_word(step, bar, at, host));
        }
        if let Err(why) = played {
            self.end(Some(&why), host);
            self.repeating.clear();
            host.report.note(why);
        }
    }

    /// Records what has begun of a pad that repeats.
    fn heard(&mut self, repeating: &mut Repeating, host: &Host) {
        for (_, step) in repeating.planned.extract_if(.., |(begun, _)| begun.get()) {
            if self.rec
                && let Some(playing) = &self.playing
            {
                let hit = Hit::Pad { step: in_bar(step + STEPS as u64 - playing.start % STEPS as u64) + 1, pad: repeating.pad + 1 };
                self.change(|s, pattern| s.patterns[pattern].put(hit), host);
            }
        }
    }

    /// Lets go of a pad that repeats. What was planned for it and has not begun is not heard any more.
    fn silence(&mut self, mut repeating: Repeating, host: &Host) {
        host.sound.release(repeating.pad);
        self.heard(&mut repeating, host);
    }

    fn silence_pad(&mut self, pad: usize, host: &Host) -> bool {
        let Some(i) = self.repeating.iter().position(|r| r.pad == pad) else { return false };
        let repeating = self.repeating.remove(i);
        self.silence(repeating, host);
        true
    }

    /// Takes in what has happened since the last time.
    fn catch_up(&mut self, host: &Host) {
        let mut repeating = std::mem::take(&mut self.repeating);
        for r in &mut repeating {
            self.heard(r, host);
        }
        self.repeating = repeating;
        // Released above the tabs, ended, or taken over by a hold of another tab.
        self.moving.take_if(|moving| host.moves.status().holding.is_none_or(|held| held.id != moving.id || held.releasing));
    }

    /// What the pattern plays at a step, 1 to 16, but the pads that repeat by themselves.
    fn hits(&self, step: usize) -> Vec<Hit> {
        let repeats = |pad: usize| self.repeating.iter().any(|r| r.pad + 1 == pad);
        let hits = self.state.patterns[self.pattern].hits.iter().copied();
        hits.filter(|h| h.step() == step && !matches!(h, Hit::Pad { pad, .. } if repeats(*pad))).collect()
    }

    /// The move macro of a hit, if it is one.
    fn moves_of(&self, hit: Hit) -> Option<String> {
        match hit {
            Hit::Pad { pad, .. } => match &self.state.pads[pad - 1].plays {
                Plays::Moves(name) => Some(name.clone()),
                Plays::Sound(_) => None,
            },
            Hit::Note { .. } => None,
        }
    }

    /// The sound of a hit; `None` for a pad whose sound is missing, which the pad shows.
    fn hit_sound(&self, hit: Hit) -> Option<Vec<i16>> {
        match hit {
            Hit::Pad { pad, .. } => self.pad_sound(pad - 1).ok(),
            Hit::Note { note, steps, strength, .. } => Some(self.note_sound(note, self.steps_ms(steps), strength)),
        }
    }

    fn steps_ms(&self, steps: usize) -> u32 {
        u32::try_from(whole(real(steps as u64) * self.step_secs() * 1000.0)).unwrap_or(LONGEST_NOTE)
    }

    /// The sound on a pad, as the pad's encoders have it.
    fn pad_sound(&self, pad: usize) -> Result<Vec<i16>, String> {
        let Pad { plays: Plays::Sound(name) | Plays::Moves(name), pitch, length, level, .. } = &self.state.pads[pad];
        let sound = drum(name).filter(|_| self.is_drum(name)).map_or_else(|| self.book().sound(name), Ok)?;
        Ok(shaped(&sound, *pitch, *length, self.gain(*level)))
    }

    /// A drum gives way to a saved sound of its name.
    fn is_drum(&self, name: &str) -> bool {
        DRUMS.contains(&name) && self.book().get(name).is_none()
    }

    fn note_sound(&self, note: u8, ms: u32, strength: u32) -> Vec<i16> {
        let tone = render(&NoteLine { notes: vec![Note { midi_from: note, midi_to: note, ms }] });
        shaped(&tone, 0, 100, self.gain(strength))
    }

    fn gain(&self, level: u32) -> f64 {
        f64::from(level * self.state.master) / 10_000.0
    }

    /// Whether what is on a pad is not there on this device.
    fn missing(&self, pad: usize) -> bool {
        match &self.state.pads[pad].plays {
            Plays::Sound(name) => !self.is_drum(name) && self.book().get(name).is_none_or(|m| m.kind != Kind::Sound),
            Plays::Moves(name) => self.book().get(name).is_none_or(|m| m.kind != Kind::Moves),
        }
    }

    /// Whether a pad moves, on a panel that has no moves for pads at all.
    fn is_still(&self, pad: usize) -> bool {
        matches!(self.state.pads[pad].plays, Plays::Moves(_)) && self.book().filtered(Filter::Moves).is_empty()
    }

    /// Sounds at `at`. A speaker that takes whole sounds only is given it now.
    fn sound(&mut self, sound: Vec<i16>, key: Option<usize>, at: Instant, host: &Host) -> Result<Begun, String> {
        if host.sound.mixes() || key.is_some() && host.sound.holds() {
            return host.sound.press(sound, key, at).map_err(|_| BUSY.to_owned());
        }
        self.player.play(sound, host).unwrap_or(Ok(())).map(|()| Begun::now())
    }

    /// Plays a move macro of the pattern, unless the device is busy: they would pile up.
    fn move_at(&mut self, name: &str, at: Instant, host: &Host) {
        let wait = ms(at.saturating_duration_since(host.sound.now()));
        let Some((mut items, cap)) = self.items(name) else { return };
        items.insert(0, Item::Wait(wait));
        // The queue shows why it refuses it.
        _ = host.moves.play_if_free(items, cap + wait);
    }

    /// What a move macro is made of, and the most it may queue.
    fn items(&self, name: &str) -> Option<(Vec<Item>, u32)> {
        let cap = self.book().get(name).map(Macro::cap_ms)?;
        Some((vec![Item::Macro { name: name.to_owned(), scale: 1.0 }], cap))
    }

    /// Holds the move of a pad on the beat, or gives it the beat as it is now.
    fn hold_moves(&mut self, pad: usize, latched: bool, host: &Host) {
        let Plays::Moves(name) = self.state.pads[pad].plays.clone() else { return };
        let beat = self.next_beat(host);
        let every = Duration::from_secs_f64(real(every(&self.state.pads[pad])) * self.step_secs());
        let wait = self.due(beat, host).saturating_duration_since(host.sound.now());
        let items = vec![Item::Macro { name: name.clone(), scale: 1.0 }];
        // The queue shows why it refuses one.
        self.moving = host.moves.hold(&name, items, every, Some(wait)).ok().map(|id| Moving { pad, latched, id });
    }

    /// Lets go of the move of a pad, if that is held.
    fn release_moves(&mut self, pad: usize, host: &Host) -> bool {
        let held = self.moving.take_if(|moving| moving.pad == pad).is_some();
        if held {
            host.moves.release();
        }
        held
    }

    // ---- Pads, keys and steps ----

    fn press_pad(&mut self, pad: usize, host: &Host) {
        self.selected = Selected::Pad(pad);
        if self.release_moves(pad, host) || self.silence_pad(pad, host) {
            return;
        }
        if self.missing(pad) {
            let why =
                if self.is_still(pad) { "moves nothing: the pads of this panel only play sounds" } else { "is missing on this device" };
            return host.report.note(format!("{} {why}", self.pad_name(pad)));
        }
        let moves = matches!(self.state.pads[pad].plays, Plays::Moves(_));
        // A speaker that takes one whole sound at a time cannot keep a beat.
        let repeats = (self.repeat || self.hold) && (moves || host.sound.mixes());
        // One that repeats while the pattern plays is recorded each time.
        if !repeats || self.playing.is_none() {
            self.record(host.sound.now(), 1, |step| Hit::Pad { step, pad: pad + 1 }, host);
        }
        if repeats && !self.hold {
            self.pressed = Some(pad);
        }
        match &self.state.pads[pad].plays {
            Plays::Moves(_) if repeats => self.hold_moves(pad, self.hold, host),
            Plays::Moves(name) => {
                if let Some((items, cap)) = self.items(name) {
                    _ = host.moves.play(items, cap);
                }
            }
            Plays::Sound(_) if repeats => {
                let next = self.next_beat(host);
                self.repeating.push(Repeating { pad, next, latched: self.hold, planned: Vec::new() });
                self.ended = None;
                self.plan(host);
            }
            Plays::Sound(_) => {
                let played = self.pad_sound(pad).and_then(|sound| self.sound(sound, None, host.sound.now(), host));
                tell(played, host);
            }
        }
    }

    /// The pointer came up.
    fn let_go(&mut self, host: &Host) {
        if let Some(pad) = self.pressed.take() {
            self.silence_pad(pad, host);
            self.release_moves(pad, host);
        }
        self.key_up(None, host);
    }

    fn key_down(&mut self, note: u8, letter: Option<char>, host: &Host) {
        if self.down.iter().any(|d| d.note == note) {
            return;
        }
        let since = host.sound.now();
        // Most speakers that take whole sounds only cannot end one.
        let ms = if host.sound.holds() { LONGEST_NOTE } else { SHORT_NOTE };
        let played = self.sound(self.note_sound(note, ms, self.strength), Some(KEYS + usize::from(note)), since, host);
        if played.is_ok() {
            let live = self.playing.is_some();
            let step = self.record_note(note, since, host).filter(|_| live);
            self.down.push(Down { note, letter, since, step });
        }
        tell(played, host);
    }

    fn key_up(&mut self, letter: Option<char>, host: &Host) {
        let Some(i) = self.down.iter().position(|d| d.letter == letter) else { return };
        let Down { note, since, step, .. } = self.down.remove(i);
        host.sound.release(KEYS + usize::from(note));
        if let Some(step) = step {
            let held = host.sound.now().saturating_duration_since(since).as_secs_f64() / self.step_secs();
            let steps = usize::try_from(whole(held)).unwrap_or(STEPS).clamp(1, STEPS);
            let hit = Hit::Note { step, note, steps, strength: self.strength };
            self.change(|s, pattern| s.patterns[pattern].put(hit), host);
        }
    }

    fn all_keys_up(&mut self, host: &Host) {
        while let Some(letter) = self.down.first().map(|d| d.letter) {
            self.key_up(letter, host);
        }
    }

    /// Plays typed keys one after the other: the letters of a text have no time of their own.
    fn typed(&mut self, text: &str, host: &Host) {
        let notes: Vec<u8> = text.chars().filter_map(|c| self.letter(c)).take(MAX_TYPED).collect();
        let each = Duration::from_secs_f64(real(self.steps as u64) * self.step_secs());
        let mut melody = Vec::new();
        for (i, note) in (0..).zip(notes) {
            self.record_note(note, host.sound.now() + each * i, host);
            melody.push((each * i, self.note_sound(note, ms(each), self.strength)));
        }
        if melody.is_empty() {
            return;
        }
        let played = if host.sound.mixes() {
            let begin = host.sound.now() + SOON;
            melody.into_iter().try_for_each(|(after, sound)| self.sound(sound, None, begin + after, host).map(drop))
        } else {
            self.sound(song(melody), None, host.sound.now(), host).map(drop)
        };
        tell(played, host);
    }

    /// The note of a letter.
    fn letter(&self, letter: char) -> Option<u8> {
        let key = LETTERS.find(letter.to_ascii_lowercase())?;
        Some(self.low + 12 + u8::try_from(key).unwrap_or_default())
    }

    fn record_note(&mut self, note: u8, at: Instant, host: &Host) -> Option<usize> {
        self.selected = Selected::Keys;
        self.note = note;
        let (steps, strength) = (self.steps, self.strength);
        self.record(at, steps, |step| Hit::Note { step, note, steps, strength }, host)
    }

    /// While REC is on, puts a hit into the pattern: at the step nearest to `at` while it plays, or else at the
    /// next step, in the place of the keys there. Answers with the step.
    fn record(&mut self, at: Instant, steps: usize, hit: impl Fn(usize) -> Hit, host: &Host) -> Option<usize> {
        if !self.rec {
            return None;
        }
        if let Some(start) = self.playing.as_ref().map(|p| p.start) {
            let step = in_bar(whole((self.place(at) - real(start)).max(0.0))) + 1;
            self.change(|s, pattern| s.patterns[pattern].put(hit(step)), host);
            return Some(step);
        }
        let step = self.cursor + 1;
        self.cursor = (self.cursor + steps) % STEPS;
        self.change(
            |s, pattern| {
                let hit = hit(step);
                if matches!(hit, Hit::Note { .. }) {
                    s.patterns[pattern].hits.retain(|h| h.step() != step || matches!(h, Hit::Pad { .. }));
                }
                s.patterns[pattern].put(hit);
            },
            host,
        );
        Some(step)
    }

    /// Whether the selected pad, or a key, is played at a step.
    fn is_on(&self, step: usize) -> bool {
        self.state.patterns[self.pattern].hits.iter().any(|h| self.is_selected(*h) && h.step() == step)
    }

    fn is_selected(&self, hit: Hit) -> bool {
        match (hit, self.selected) {
            (Hit::Pad { pad, .. }, Selected::Pad(place)) => pad == place + 1,
            (Hit::Note { .. }, Selected::Keys) => true,
            _ => false,
        }
    }

    fn toggle(&mut self, step: usize, host: &Host) {
        let hit = match self.selected {
            Selected::Pad(place) => Hit::Pad { step, pad: place + 1 },
            Selected::Keys => Hit::Note { step, note: self.note, steps: self.steps, strength: self.strength },
        };
        if self.is_on(step) {
            let there: Vec<Hit> = self.hits_of(step).filter(|h| self.is_selected(*h)).collect();
            self.change(|s, pattern| s.patterns[pattern].hits.retain(|h| !there.contains(h)), host);
        } else {
            self.change(|s, pattern| s.patterns[pattern].put(hit), host);
        }
    }

    fn hits_of(&self, step: usize) -> impl Iterator<Item = Hit> + '_ {
        self.state.patterns[self.pattern].hits.iter().copied().filter(move |h| h.step() == step)
    }

    // ---- Buttons ----

    fn press(&mut self, button: Button, host: &Host) {
        match button {
            Button::Play if self.playing.is_some() => self.end_pattern(host),
            Button::Play => self.start(host),
            Button::Rec => (self.rec, self.cursor) = (!self.rec, 0),
            Button::Repeat => self.repeat = !self.repeat,
            Button::Hold => self.hold = !self.hold,
            Button::Sing => {
                self.sing = !self.sing;
                if !self.sing {
                    self.end_song(host);
                }
            }
            Button::Bank => {
                self.bank = 1 - self.bank;
                if let Selected::Pad(pad) = &mut self.selected {
                    *pad = (*pad + PADS / 2) % PADS;
                }
            }
            Button::Pattern => self.pattern = (self.pattern + 1) % PATTERNS,
            Button::ReleaseAll => self.release_all(host),
            Button::Pad(pad) => self.press_pad(pad, host),
            Button::Turn(knob, up) => self.turn(knob, up, host),
            Button::Step(step) => self.toggle(step, host),
            Button::Octave(up) => {
                self.all_keys_up(host);
                self.low = if up { (self.low + 12).min(84) } else { (self.low - 12).max(24) };
            }
            Button::Key(note) => self.key_down(note, None, host),
        }
    }

    fn release_all(&mut self, host: &Host) {
        self.end(None, host);
        self.ended = None;
        self.moving = None;
        self.let_go(host);
        self.all_keys_up(host);
        host.sound.hush();
        host.moves.release();
    }

    fn start(&mut self, host: &Host) {
        let start = self.next_beat(host);
        self.ended = None;
        let song = if host.sound.mixes() {
            None
        } else {
            // As many bars as such a speaker takes at once.
            let bar = f64::from(self.steps_ms(STEPS));
            let bars = whole((f64::from(MAX_SOUND_MS) / bar).floor()).max(1);
            let hits = (0..STEPS as u64).flat_map(|step| self.hits(in_bar(step) + 1).into_iter().map(move |hit| (step, hit)));
            let begin = self.due(start, host);
            // Each pad is made once: a sound of 10 s on every step is over 1 GB otherwise.
            let mut pads = HashMap::new();
            let bar: Vec<(u64, Rc<[i16]>)> = hits
                .filter(|(_, hit)| self.moves_of(*hit).is_none())
                .filter_map(|(step, hit)| {
                    let make = || self.hit_sound(hit).map(Rc::from);
                    let sound = if let Hit::Pad { pad, .. } = hit { pads.entry(pad).or_insert_with(make).clone() } else { make() };
                    Some((step, sound?))
                })
                .collect();
            let steps = (0..bars).flat_map(|n| bar.iter().map(move |(step, sound)| (n * STEPS as u64 + step, Rc::clone(sound))));
            let parts: Vec<_> = steps.map(|(step, sound)| (self.due(start + step, host).saturating_duration_since(begin), sound)).collect();
            if !parts.is_empty()
                && let Err(why) = self.sound(song(parts), Some(PATTERN), begin, host)
            {
                return host.report.note(why);
            }
            Some(start + bars * STEPS as u64)
        };
        self.playing = Some(Playing { start, next: start, song });
        self.plan(host);
    }

    /// Turns an encoder one notch.
    fn turn(&mut self, knob: Knob, up: bool, host: &Host) {
        let by = |value: u32, step: u32, range: RangeInclusive<u32>| {
            if up { value.saturating_add(step) } else { value.saturating_sub(step) }.clamp(*range.start(), *range.end())
        };
        let next = |place: usize, of: usize| if up { (place + 1).min(of - 1) } else { place.saturating_sub(1) };
        let beat = matches!(knob, Knob::Tempo | Knob::Rate);
        if beat {
            // What is due before the change is planned with the old beat, and the count goes on from there.
            self.plan(host);
        }
        match (knob, self.selected) {
            (Knob::Tempo, _) => {
                let from = host.sound.now() + AHEAD;
                let place = self.place(from);
                self.change(|s, _| s.tempo = by(s.tempo, 5, TEMPO), host);
                self.beat = self.beat.map(|_| (from, place));
            }
            (Knob::Swing, _) => self.change(|s, _| s.swing = by(s.swing, 10, 0..=100), host),
            (Knob::Master, _) => self.change(|s, _| s.master = by(s.master, 10, 0..=100), host),
            (Knob::Length, Selected::Keys) => self.steps = if up { (self.steps * 2).min(STEPS) } else { (self.steps / 2).max(1) },
            (Knob::Level, Selected::Keys) => self.strength = by(self.strength, 10, 10..=100),
            (_, Selected::Keys) => host.report.note(format!("{} is for a pad: click one first", knob.label())),
            (Knob::Rate, Selected::Pad(pad)) => {
                let rate = RATES[next(self.state.pads[pad].rate(), RATES.len())];
                self.change(|s, _| s.pads[pad].every_beats = rate.max(least(&s.pads[pad].plays)), host);
                // One that repeated between the beats comes back to them.
                let grid = every(&self.state.pads[pad]).min(BEAT);
                for r in self.repeating.iter_mut().filter(|r| r.pad == pad) {
                    r.next = r.next.next_multiple_of(grid);
                }
            }
            (Knob::Sound, Selected::Pad(pad)) => {
                let choices = self.choices();
                let place = choices.iter().position(|c| *c == self.state.pads[pad].plays);
                let plays = choices[place.map_or(0, |place| next(place, choices.len()))].clone();
                self.release_moves(pad, host);
                if matches!(plays, Plays::Moves(_)) {
                    self.silence_pad(pad, host);
                }
                self.change(
                    |s, _| {
                        s.pads[pad].every_beats = s.pads[pad].every_beats.max(least(&plays));
                        s.pads[pad].plays = plays;
                    },
                    host,
                );
            }
            (Knob::Pitch, Selected::Pad(pad)) => {
                self.change(|s, _| s.pads[pad].pitch = (s.pads[pad].pitch + if up { 1 } else { -1 }).clamp(-12, 12), host);
            }
            (Knob::Length, Selected::Pad(pad)) => self.change(|s, _| s.pads[pad].length = by(s.pads[pad].length, 10, 10..=100), host),
            (Knob::Level, Selected::Pad(pad)) => self.change(|s, _| s.pads[pad].level = by(s.pads[pad].level, 10, 0..=100), host),
        }
        if beat && let Some(Moving { pad, latched, .. }) = self.moving {
            self.hold_moves(pad, latched, host);
        }
    }

    /// Everything a pad can play: the drums, then the saved sounds, then the moves.
    fn choices(&self) -> Vec<Plays> {
        let drums: Vec<_> = DRUMS.iter().filter(|name| self.is_drum(name)).map(|name| (*name).to_owned()).collect();
        let book = self.book();
        let sounds = drums.into_iter().chain(book.filtered(Filter::Sounds)).map(Plays::Sound);
        let mut moves = book.filtered(Filter::Moves);
        moves.retain(|name| !book.get(name).is_some_and(Macro::is_letter));
        sounds.chain(moves.into_iter().map(Plays::Moves)).collect()
    }

    /// Changes what is kept, unless that takes more room than there is.
    fn change(&mut self, edit: impl FnOnce(&mut State, usize), host: &Host) {
        let before = self.state.clone();
        edit(&mut self.state, self.pattern);
        if self.state == before {
            return;
        }
        if self.state.write().len() > MAX_BYTES {
            self.state = before;
            return host.report.note("The patterns are full: take something out first".to_owned());
        }
        self.unsaved = true;
        self.changed = self.lost.is_none();
    }
}

/// The least beats after which something can repeat: a move takes its time.
fn least(plays: &Plays) -> f64 {
    if matches!(plays, Plays::Moves(_)) { 1.0 } else { RATES[0] }
}

/// The steps after which a pad repeats.
fn every(pad: &Pad) -> u64 {
    whole(pad.every_beats * real(BEAT)).max(1)
}

/// The place of a step in its bar.
fn in_bar(step: u64) -> usize {
    usize::try_from(step % STEPS as u64).unwrap_or_default()
}

/// Sounds, each with when it begins, as one that a speaker takes whole.
fn song(parts: Vec<(Duration, impl AsRef<[i16]>)>) -> Vec<i16> {
    let samples = |t: Duration| usize::try_from(t.as_micros() * u128::from(SAMPLE_RATE) / 1_000_000).unwrap_or(usize::MAX);
    let mut song = tune::mixed(parts.into_iter().map(|(at, sound)| (samples(at), sound)));
    if ms(length(&song)) > MAX_SOUND_MS {
        song.truncate(samples(Duration::from_millis(u64::from(MAX_SOUND_MS))));
        droid_sound::kit::fade_out(&mut song);
    }
    song
}

fn tell<T>(played: Result<T, String>, host: &Host) {
    if let Err(why) = played {
        host.report.note(why);
    }
}

fn ms(t: Duration) -> u32 {
    u32::try_from(t.as_millis()).unwrap_or(u32::MAX)
}

/// A count of steps, which stays far below what a number with a fraction can hold.
#[allow(clippy::cast_precision_loss)]
fn real(steps: u64) -> f64 {
    steps as f64
}

/// The nearest whole number that is not negative.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn whole(value: f64) -> u64 {
    value.round() as u64
}

macro_rules! guide {
    () => {
        "MIDI: drums, sounds and moves on pads, keys, and a pattern of 16 steps, which play on while you do something else. For a beat: \
         click a pad, then the steps it plays at, then the next pad; PLAY starts and stops it. For a melody: REC while it stands, then \
         type A W S E D F T G Y H U J K; each fills the next step. To nod to it: HOLD, then the pad ~nod; click the pad again to let go. \
         The encoders have - and +: SOUND puts something else on the pad clicked last, also your macros. It is all kept for next time."
    };
}

impl App for Midi {
    fn guide(&self) -> &'static str {
        if self.can_sing {
            concat!(
                guide!(),
                " To sing: click a key, then LENGTH + twice, type a melody as above, then PLAY and SING. What you write is sung to it from \
                 the next bar on, a word a note."
            )
        } else {
            guide!()
        }
    }

    fn draw(&self, canvas: &mut Canvas<'_>) -> Hits<String> {
        self.paint(canvas).into_iter().map(|(r, button)| (r, self.name(button))).collect()
    }

    fn input(&mut self, input: Input<'_>, host: &Host) {
        self.catch_up(host);
        match input {
            Input::Down(p) => {
                if let Some(button) = under(p, |canvas| self.paint(canvas)) {
                    self.press(button, host);
                }
            }
            Input::Up => self.let_go(host),
            Input::Key(c, down) => match self.letter(c) {
                Some(note) if down => self.key_down(note, Some(c), host),
                _ => self.key_up(Some(c), host),
            },
            Input::Text(text) => self.typed(text, host),
            Input::Close => {
                self.let_go(host);
                self.all_keys_up(host);
            }
            Input::Stop => {
                self.end(Some("STOP"), host);
                self.let_go(host);
                self.all_keys_up(host);
                host.sound.hush();
            }
            Input::Open => {
                if let Some(why) = &self.lost {
                    host.report.note(why.clone());
                }
            }
            Input::Drag(_) => {}
        }
    }

    fn tick(&mut self, host: &Host) {
        self.can_sing = self.voice && host.sound.mixes();
        let refused = self.player.answer().and_then(Result::err);
        if let Some(why) = refused.or_else(|| host.sound.broke_off().then(|| "the speaker stopped taking sound".to_owned())) {
            host.report.note(why.clone());
            self.end(Some(&why), host);
        }
        self.catch_up(host);
        if self.playing().is_some() && host.moves.idle() >= HELD_IDLE {
            self.end(Some(IDLE), host);
        }
        self.check_song(host);
        self.plan(host);
        let place = self.place(host.sound.now());
        if self.playing.as_ref().is_some_and(|p| p.song.is_some_and(|end| place >= real(end))) {
            self.playing = None;
        }
        let start = self.playing.as_ref().map(|p| real(p.start));
        self.position = start.filter(|start| place >= *start).map(|start| in_bar(whole((place - start).floor())));
    }
}
