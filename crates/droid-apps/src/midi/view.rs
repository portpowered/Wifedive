//! What the MIDI tab looks like: a small pad controller. Laid out in the panel's own pixels, for 1024x576.

use super::state::{Hit, PADS, Plays, STEPS};
use super::{LETTERS, Midi, Selected, TEMPO};
use crate::canvas::{Canvas, Color, Hits, MINT, Point, Rect};
use crate::look::{
    FIELD_FILL, GREYED_FILL, GREYED_LABEL, LABEL, MACRO_FILL, OUTLINE, PRESSED_FILL, PRESSED_LABEL, ROW_BUTTON_FILL, ROW_LABEL, SOUND_FILL,
    STOP_FILL,
};
use crate::small;

const FRAME: Rect = (3, 3, 666, 520);
const DISPLAY: Rect = (12, 10, 241, 69);
const SCREEN: Color = [10, 30, 24, 255];
/// The buttons right of the display: the first, and from one to the next. In the second row each is as wide as its name.
const TOP: Rect = (260, 10, 98, 33);
const TOP_STEP: u32 = 102;
const SECOND_ROW: u32 = 46;
const PAD: Rect = (12, 88, 87, 68);
const PAD_STEP: Point = (90, 72);
/// The room of an encoder: its name, a minus, the knob and a plus, and its value.
const KNOB: Rect = (374, 88, 70, 68);
const KNOB_STEP: Point = (73, 72);
const TURN: Point = (24, 32);
const STEP: Rect = (12, 253, 38, 34);
const STEP_STEP: u32 = 41;
const OCTAVE: Rect = (12, 298, 72, 32);
const WHITE_KEY: Rect = (12, 337, 42, 180);
const WHITE_STEP: u32 = 43;
const BLACK_KEY: Point = (28, 106);
const IVORY: Color = [235, 242, 245, 255];
const EBONY: Color = [34, 46, 60, 255];
/// A step on the second and fourth beat: the beats are told apart.
const OFF_BEAT: Color = [82, 82, 94, 255];
/// The letters that fit across a pad and the display.
const PAD_LETTERS: usize = 7;
const DISPLAY_LETTERS: usize = 19;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Play,
    Rec,
    Repeat,
    Hold,
    Sing,
    Bank,
    Pattern,
    ReleaseAll,
    Pad(usize),
    /// An encoder's plus (`true`) or minus.
    Turn(Knob, bool),
    /// 1 to 16.
    Step(usize),
    Octave(bool),
    Key(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Knob {
    Tempo,
    Rate,
    Swing,
    Master,
    Sound,
    Pitch,
    Length,
    Level,
}

const KNOBS: [Knob; 8] = [Knob::Tempo, Knob::Rate, Knob::Swing, Knob::Master, Knob::Sound, Knob::Pitch, Knob::Length, Knob::Level];

impl Knob {
    pub fn label(self) -> &'static str {
        match self {
            Knob::Tempo => "TEMPO",
            Knob::Rate => "RATE",
            Knob::Swing => "SWING",
            Knob::Master => "MASTER",
            Knob::Sound => "SOUND",
            Knob::Pitch => "PITCH",
            Knob::Length => "LENGTH",
            Knob::Level => "LEVEL",
        }
    }
}

/// A key's name, C4 for 60.
pub fn note_name(note: u8) -> String {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    format!("{}{}", NAMES[usize::from(note % 12)], i32::from(note / 12) - 1)
}

fn sign(up: bool) -> char {
    if up { '+' } else { '-' }
}

fn cut(text: &str, letters: usize) -> String {
    text.chars().take(letters).collect()
}

fn at((x, y, w, h): Rect, (dx, dy): Point, column: usize, row: usize) -> Rect {
    (x + dx * small(column), y + dy * small(row), w, h)
}

/// A name over two lines of a pad, broken at its dash where that fits.
fn halves(name: &str) -> (String, String) {
    let fits = name.chars().take(PAD_LETTERS).collect::<String>();
    let first = if fits.len() == name.len() { fits } else { fits.rfind('-').map_or(fits.clone(), |dash| fits[..=dash].to_owned()) };
    let rest = cut(&name[first.len()..], PAD_LETTERS);
    (first, rest)
}

impl Midi {
    /// What a button is called: the words on it, and for a pad all of them.
    pub(super) fn name(&self, button: Button) -> String {
        match button {
            Button::Play => "PLAY".into(),
            Button::Rec => "REC".into(),
            Button::Repeat => "REPEAT".into(),
            Button::Hold => "HOLD".into(),
            Button::Sing => "SING".into(),
            Button::Bank => format!("BANK {}", if self.bank == 0 { 'A' } else { 'B' }),
            Button::Pattern => "PATTERN".into(),
            Button::ReleaseAll => "RELEASE ALL".into(),
            Button::Pad(pad) => format!("{} {}", pad % (PADS / 2) + 1, self.pad_name(pad)),
            Button::Turn(knob, up) => format!("{} {}", knob.label(), sign(up)),
            Button::Step(step) => format!("step {step}"),
            Button::Octave(up) => format!("OCT {}", sign(up)),
            Button::Key(note) => note_name(note),
        }
    }

    /// What is on a pad: `Kick`, `~nod`, `♪happy`.
    pub(super) fn pad_name(&self, pad: usize) -> String {
        let (sign, name) = self.on_pad(pad);
        format!("{sign}{name}")
    }

    fn on_pad(&self, pad: usize) -> (&'static str, String) {
        match &self.state.pads[pad].plays {
            Plays::Sound(name) if self.is_drum(name) => {
                let mut letters = name.chars();
                ("", letters.next().map(|c| c.to_ascii_uppercase()).into_iter().chain(letters).collect())
            }
            Plays::Sound(name) => ("\u{266a}", name.clone()),
            Plays::Moves(name) => ("~", name.clone()),
        }
    }

    pub(super) fn paint(&self, c: &mut Canvas<'_>) -> Hits<Button> {
        let mut hits = Hits::new();
        self.scale.outlined(c, FRAME, GREYED_FILL, FIELD_FILL);
        self.draw_display(c);
        let on = |lit: bool, fill, ink| if lit { (PRESSED_FILL, PRESSED_LABEL) } else { (fill, ink) };
        let plain = (ROW_BUTTON_FILL, LABEL);
        let first = |column| at(TOP, (TOP_STEP, 0), column, 0);
        let second = |x, w| (x, SECOND_ROW, w, TOP.3);
        for (r, button, look) in [
            (first(0), Button::Play, on(self.playing.is_some(), SOUND_FILL, LABEL)),
            (first(1), Button::Rec, (if self.rec { STOP_FILL } else { ROW_BUTTON_FILL }, LABEL)),
            (first(2), Button::Repeat, on(self.repeat, ROW_BUTTON_FILL, LABEL)),
            (first(3), Button::Hold, on(self.hold, ROW_BUTTON_FILL, LABEL)),
            (second(260, 68), Button::Sing, on(self.sing, ROW_BUTTON_FILL, LABEL)),
            (second(332, 82), Button::Bank, plain),
            (second(418, 96), Button::Pattern, plain),
            (second(518, 146), Button::ReleaseAll, plain),
        ] {
            // Its place stays empty on a droid that cannot sing: the others are where they always are.
            if button == Button::Sing && !self.can_sing {
                continue;
            }
            self.scale.button(c, r, &self.name(button), look);
            hits.push((r, button));
        }
        for i in 0..PADS / 2 {
            let (r, pad) = (at(PAD, PAD_STEP, i % 4, i / 4), self.bank * PADS / 2 + i);
            self.draw_pad(c, r, pad);
            hits.push((r, Button::Pad(pad)));
        }
        for (i, knob) in KNOBS.into_iter().enumerate() {
            self.draw_knob(c, at(KNOB, KNOB_STEP, i % 4, i / 4), knob, &mut hits);
        }
        self.draw_steps(c, &mut hits);
        for (i, up) in [false, true].into_iter().enumerate() {
            let r = at(OCTAVE, (OCTAVE.2 + 6, 0), i, 0);
            self.scale.button(c, r, &self.name(Button::Octave(up)), plain);
            hits.push((r, Button::Octave(up)));
        }
        let typed = format!("Keys {} to {}. Type A to K", note_name(self.low), note_name(self.low + 24));
        c.text((OCTAVE.0 + 2 * (OCTAVE.2 + 6) + 8, OCTAVE.1 + 9), 2, ROW_LABEL, &typed);
        self.draw_keys(c, &mut hits);
        hits
    }

    fn draw_display(&self, c: &mut Canvas<'_>) {
        self.scale.outlined(c, DISPLAY, EBONY, SCREEN);
        let selected = match self.selected {
            Selected::Pad(pad) => format!("PAD {}", self.name(Button::Pad(pad))),
            Selected::Keys => format!("KEYS {}", note_name(self.note)),
        };
        let place = |step: usize| format!("{}.{}", step / 4 + 1, step % 4 + 1);
        let doing = match (&self.playing, self.rec) {
            (Some(_), rec) => format!("{} {}", if rec { "REC" } else { "PLAY" }, place(self.position.unwrap_or_default())),
            (None, true) => format!("REC step {}", self.cursor + 1),
            (None, false) => "STOPPED".into(),
        };
        let lines = [
            format!("PATTERN {}  {} BPM", self.state.patterns[self.pattern].name, self.state.tempo),
            selected,
            format!("{doing} {}", if self.unsaved { "unsaved" } else { "saved" }),
        ];
        for (i, line) in lines.iter().enumerate() {
            c.text((DISPLAY.0 + 8, DISPLAY.1 + 8 + 20 * small(i)), 2, MINT, &cut(line, DISPLAY_LETTERS));
        }
    }

    fn draw_pad(&self, c: &mut Canvas<'_>, r: Rect, pad: usize) {
        let missing = self.missing(pad);
        let on = self.moving.as_ref().is_some_and(|m| m.pad == pad) || self.repeating.iter().any(|r| r.pad == pad);
        let (fill, ink) = match &self.state.pads[pad].plays {
            _ if on => (PRESSED_FILL, PRESSED_LABEL),
            _ if missing => (GREYED_FILL, GREYED_LABEL),
            Plays::Sound(_) => (SOUND_FILL, LABEL),
            Plays::Moves(_) => (MACRO_FILL, LABEL),
        };
        let (x, y, w, h) = r;
        self.scale.outlined(c, r, OUTLINE, fill);
        if self.selected == Selected::Pad(pad) {
            c.fill(r, LABEL);
            c.fill((x + 4, y + 4, w - 8, h - 8), fill);
        }
        let (sign, name) = self.on_pad(pad);
        let (first, rest) = halves(&name);
        let rest = match missing {
            true if self.is_still(pad) => "no move".into(),
            true => "missing".into(),
            false => rest,
        };
        c.label((x, y + 6, w, 14), 2, ink, &format!("{} {sign}", pad % (PADS / 2) + 1));
        c.label((x, y + 26, w, 14), 2, ink, &first);
        c.label((x, y + 44, w, 14), 2, ink, &rest);
    }

    /// The value of an encoder in words, and how far it is turned, of 1.
    fn value(&self, knob: Knob) -> (String, f64) {
        let percent = |v: u32| (format!("{v}%"), f64::from(v) / 100.0);
        let pad = if let Selected::Pad(pad) = self.selected { Some(&self.state.pads[pad]) } else { None };
        match (knob, pad) {
            (Knob::Tempo, _) => {
                (self.state.tempo.to_string(), f64::from(self.state.tempo - TEMPO.start()) / f64::from(TEMPO.end() - TEMPO.start()))
            }
            (Knob::Swing, _) => percent(self.state.swing),
            (Knob::Master, _) => percent(self.state.master),
            (Knob::Rate, Some(pad)) => {
                let name = ["1/4", "1/2", "1 beat", "2 beats", "4 beats", "8 beats"][pad.rate()];
                (name.into(), f64::from(small(pad.rate())) / 5.0)
            }
            (Knob::Sound, Some(pad)) => {
                let choices = self.choices();
                let place = choices.iter().position(|c| *c == pad.plays).unwrap_or_default();
                (cut(&self.pad_name(pad.pad - 1), 6), f64::from(small(place)) / f64::from(small(choices.len()).max(2) - 1))
            }
            (Knob::Pitch, Some(pad)) => (format!("{:+}", pad.pitch).replace("+0", "0"), f64::from(pad.pitch + 12) / 24.0),
            (Knob::Length, Some(pad)) if pad.length == 100 => ("full".into(), 1.0),
            (Knob::Length, Some(pad)) => percent(pad.length),
            (Knob::Level, Some(pad)) => percent(pad.level),
            (Knob::Length, None) => (format!("{} st", self.steps), f64::from(small(self.steps)) / f64::from(small(STEPS))),
            (Knob::Level, None) => percent(self.strength),
            (Knob::Rate | Knob::Pitch, None) => ("-".into(), 0.0),
            (Knob::Sound, None) => ("keys".into(), 0.0),
        }
    }

    fn draw_knob(&self, c: &mut Canvas<'_>, (x, y, w, _): Rect, knob: Knob, hits: &mut Hits<Button>) {
        let (value, turned) = self.value(knob);
        c.label((x, y, w, 14), 2, ROW_LABEL, knob.label());
        c.label((x, y + 53, w, 14), 2, LABEL, &value);
        for (left, up) in [(x, false), (x + w - TURN.0, true)] {
            let r = (left, y + 17, TURN.0, TURN.1);
            self.scale.button(c, r, &sign(up).to_string(), (ROW_BUTTON_FILL, LABEL));
            hits.push((r, Button::Turn(knob, up)));
        }
        let middle = (x + w / 2, y + 33);
        disc(c, middle, 11, OUTLINE);
        disc(c, middle, 9, FIELD_FILL);
        // From half past seven, clockwise, to half past four.
        let angle = (turned.clamp(0.0, 1.0) * 270.0 - 225.0).to_radians();
        for far in 0..9 {
            c.fill(
                (moved(middle.0, angle.cos() * f64::from(far)) - 1, moved(middle.1, angle.sin() * f64::from(far)) - 1, 2, 2),
                PRESSED_FILL,
            );
        }
    }

    fn draw_steps(&self, c: &mut Canvas<'_>, hits: &mut Hits<Button>) {
        let whose = match self.selected {
            Selected::Pad(pad) => format!("STEPS of pad {}", self.name(Button::Pad(pad))),
            Selected::Keys => "STEPS of the keys: a click puts the last key there".into(),
        };
        c.text((STEP.0, STEP.1 - 18), 2, ROW_LABEL, &whose);
        let marked = if self.playing.is_none() && self.rec { Some(self.cursor) } else { self.position };
        for step in 1..=STEPS {
            let r = at(STEP, (STEP_STEP, 0), step - 1, 0);
            let look = if self.is_on(step) {
                (PRESSED_FILL, PRESSED_LABEL)
            } else {
                (if (step - 1) / 4 % 2 == 0 { ROW_BUTTON_FILL } else { OFF_BEAT }, LABEL)
            };
            self.scale.button(c, r, &step.to_string(), look);
            hits.push((r, Button::Step(step)));
            if marked == Some(step - 1) {
                c.fill((r.0, r.1 + r.3 + 2, r.2, 5), MINT);
            }
        }
    }

    /// The keys that sound: those that are down, and the pattern's.
    fn is_lit(&self, note: u8) -> bool {
        let now = self.position.map_or(0, |step| step + 1);
        let plays = |h: &Hit| matches!(*h, Hit::Note { step, note: n, steps, .. } if n == note && (step..step + steps).contains(&now));
        self.down.iter().any(|d| d.note == note) || self.state.patterns[self.pattern].hits.iter().any(plays)
    }

    fn draw_keys(&self, c: &mut Canvas<'_>, hits: &mut Hits<Button>) {
        let is_black = |note: u8| matches!(note % 12, 1 | 3 | 6 | 8 | 10);
        let letter = |note: u8| LETTERS.chars().nth(usize::from(note.checked_sub(self.low + 12)?));
        let (x, y, w, h) = WHITE_KEY;
        let notes = self.low..=self.low + 24;
        for (i, note) in notes.clone().filter(|n| !is_black(*n)).enumerate() {
            let r = (x + WHITE_STEP * small(i), y, w, h);
            c.fill(r, if self.is_lit(note) { PRESSED_FILL } else { IVORY });
            c.label((r.0, y + h - 24, w, 14), 2, PRESSED_LABEL, &note_name(note));
            if let Some(letter) = letter(note) {
                c.label((r.0, y + h - 52, w, 14), 2, ROW_BUTTON_FILL, &letter.to_ascii_uppercase().to_string());
            }
            hits.push((r, Button::Key(note)));
        }
        for note in notes.clone().filter(|n| is_black(*n)) {
            let left = small(notes.clone().filter(|n| *n < note && !is_black(*n)).count());
            let r = (x + WHITE_STEP * left - BLACK_KEY.0 / 2 - 1, y, BLACK_KEY.0, BLACK_KEY.1);
            c.fill(r, if self.is_lit(note) { PRESSED_FILL } else { EBONY });
            if let Some(letter) = letter(note) {
                let ink = if self.is_lit(note) { PRESSED_LABEL } else { LABEL };
                c.label((r.0, y + BLACK_KEY.1 - 24, r.2, 14), 2, ink, &letter.to_ascii_uppercase().to_string());
            }
            hits.push((r, Button::Key(note)));
        }
    }
}

fn disc(c: &mut Canvas<'_>, (x, y): Point, radius: u32, color: Color) {
    for down in 0..=2 * radius {
        let off = down.abs_diff(radius);
        let half = (radius * radius - off * off).isqrt();
        c.fill((x - half, y + down - radius, 2 * half, 1), color);
    }
}

/// `from`, a little further on or back.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a place on the panel
fn moved(from: u32, by: f64) -> u32 {
    (f64::from(from) + by).round() as u32
}
