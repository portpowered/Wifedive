//! What the MIDI tab keeps from one session to the next: the pads, the encoders and the patterns. It is one
//! small file of names and numbers; the sounds are made from the names.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The format this version writes, and the newest it reads.
const VERSION: u64 = 1;
/// The most bytes the file takes.
pub const MAX_BYTES: usize = 256 * 1024;
/// The pads of both banks, the patterns, and the steps of one.
pub const PADS: usize = 16;
pub const PATTERNS: usize = 8;
pub const STEPS: usize = 16;
/// How often a pad can repeat, in beats. A step is a quarter of a beat.
pub const RATES: [f64; 6] = [0.25, 0.5, 1.0, 2.0, 4.0, 8.0];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    version: u64,
    /// Beats a minute.
    pub tempo: u32,
    /// How late every second step comes, in percent of half a step.
    pub swing: u32,
    pub master: u32,
    pub pads: Vec<Pad>,
    pub patterns: Vec<Pattern>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_field_names)] // the word in the file
pub struct Pad {
    /// 1 to 8 are bank A, 9 to 16 bank B.
    pub pad: usize,
    pub plays: Plays,
    /// In semitones.
    #[serde(default)]
    pub pitch: i32,
    #[serde(default = "full")]
    pub length: u32,
    #[serde(default = "full")]
    pub level: u32,
    #[serde(default = "beat")]
    pub every_beats: f64,
}

impl Pad {
    /// The place of its rate in [`RATES`].
    pub fn rate(&self) -> usize {
        RATES.iter().position(|rate| *rate >= self.every_beats).unwrap_or(RATES.len() - 1)
    }
}

fn full() -> u32 {
    100
}

fn beat() -> f64 {
    1.0
}

/// What is on a pad, by name: a device that has no such macro shows it as missing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Plays {
    /// A sound macro, or else a drum.
    Sound(String),
    /// A move macro.
    Moves(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pattern {
    pub name: String,
    pub hits: Vec<Hit>,
}

/// What a pattern plays at a step, 1 to 16.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Hit {
    Pad {
        step: usize,
        pad: usize,
    },
    /// A key, by its MIDI number, for so many steps and at so many percent.
    Note {
        step: usize,
        note: u8,
        steps: usize,
        strength: u32,
    },
}

impl Hit {
    pub fn step(self) -> usize {
        match self {
            Hit::Pad { step, .. } | Hit::Note { step, .. } => step,
        }
    }

    /// Whether both are the same pad or key at the same step: a pattern has it once.
    fn same(self, other: Hit) -> bool {
        match (self, other) {
            (Hit::Note { note: a, .. }, Hit::Note { note: b, .. }) => a == b && self.step() == other.step(),
            _ => self == other,
        }
    }
}

impl Pattern {
    /// Adds `hit`, in place of the same one.
    pub fn put(&mut self, hit: Hit) {
        self.hits.retain(|h| !h.same(hit));
        self.hits.push(hit);
    }
}

/// Why a file is not used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unread {
    /// It is no such file.
    Damaged,
    /// A newer version wrote it, and must find it again as it is.
    Newer,
}

impl Default for State {
    /// The kit every droid starts with.
    fn default() -> State {
        let sound = |name: &str| (Plays::Sound(name.into()), 1.0);
        let moves = |name: &str| (Plays::Moves(name.into()), 2.0);
        let kit = [
            sound("kick"),
            sound("snare"),
            sound("hat"),
            sound("clap"),
            moves("nod"),
            moves("shake"),
            sound("happy"),
            sound("twinkle"),
            sound("open-hat"),
            sound("tom"),
            sound("rim"),
            sound("bell"),
            moves("excited"),
            moves("look-around"),
            sound("curious"),
            sound("sad"),
        ];
        let pads = kit.into_iter().zip(1..);
        State {
            version: VERSION,
            tempo: 100,
            swing: 0,
            master: 80,
            pads: pads.map(|((plays, every_beats), pad)| Pad { pad, plays, pitch: 0, length: 100, level: 100, every_beats }).collect(),
            patterns: ('A'..='H').map(|name| Pattern { name: name.into(), hits: Vec::new() }).collect(),
        }
    }
}

impl State {
    /// Reads what [`State::write`] wrote.
    ///
    /// # Errors
    /// Why it cannot be used.
    pub fn read(bytes: &[u8]) -> Result<State, Unread> {
        let value: Value = serde_json::from_slice(bytes).map_err(|_| Unread::Damaged)?;
        match value["version"].as_u64() {
            Some(version) if version > VERSION => return Err(Unread::Newer),
            Some(VERSION) if bytes.len() <= MAX_BYTES => {}
            _ => return Err(Unread::Damaged),
        }
        let found: State = serde_json::from_value(value).map_err(|_| Unread::Damaged)?;
        if !found.is_sound() {
            return Err(Unread::Damaged);
        }
        // One that names only some of the pads and patterns has the others as they begin.
        let mut state = State { pads: State::default().pads, patterns: State::default().patterns, ..found };
        for pad in found.pads {
            let place = pad.pad - 1;
            state.pads[place] = pad;
        }
        for pattern in found.patterns {
            if let Some(place) = state.patterns.iter_mut().find(|p| p.name == pattern.name) {
                *place = pattern;
            }
        }
        Ok(state)
    }

    /// Whether every number is one the tab can work with.
    fn is_sound(&self) -> bool {
        let pads = |p: &Pad| {
            (1..=PADS).contains(&p.pad)
                && (-12..=12).contains(&p.pitch)
                && (1..=100).contains(&p.length)
                && p.level <= 100
                && RATES.contains(&p.every_beats)
        };
        let hits = |h: &Hit| match *h {
            Hit::Pad { step, pad } => (1..=STEPS).contains(&step) && (1..=PADS).contains(&pad),
            Hit::Note { step, note, steps, strength } => {
                (1..=STEPS).contains(&step) && (1..=127).contains(&note) && (1..=STEPS).contains(&steps) && strength <= 100
            }
        };
        (super::TEMPO.contains(&self.tempo) && self.swing <= 100 && self.master <= 100)
            && self.pads.iter().all(pads)
            && self.patterns.iter().all(|p| p.hits.iter().all(hits) && State::default().patterns.iter().any(|one| one.name == p.name))
    }

    #[must_use]
    pub fn write(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_read_as_it_was_written_and_one_that_leaves_things_out_is_filled_up() {
        let mut state = State { tempo: 90, ..State::default() };
        state.patterns[7].put(Hit::Note { step: 16, note: 60, steps: 4, strength: 70 });
        assert_eq!(State::read(&state.write()), Ok(state));
        let short = br#"{ "version": 1, "tempo": 100, "swing": 0, "master": 80,
            "pads": [{ "pad": 5, "plays": { "moves": "nod" }, "everyBeats": 4 }],
            "patterns": [{ "name": "B", "hits": [{ "step": 1, "pad": 1 }, { "step": 1, "note": 60, "steps": 4, "strength": 100 }] }] }"#;
        let read = State::read(short).unwrap();
        assert_eq!((read.pads.len(), read.patterns.len(), read.pads[4].every_beats), (16, 8, 4.0));
        assert_eq!(read.patterns[1].hits, [Hit::Pad { step: 1, pad: 1 }, Hit::Note { step: 1, note: 60, steps: 4, strength: 100 }]);
        assert_eq!(read.pads[0], State::default().pads[0]);
    }

    #[test]
    fn what_cannot_be_used_is_told_from_what_is_newer() {
        let good = String::from_utf8(State::default().write()).unwrap();
        let newer = good.replace("\"version\":1", "\"version\":2");
        assert_eq!(State::read(newer.as_bytes()), Err(Unread::Newer));
        let padded = format!("{good}{}", " ".repeat(MAX_BYTES));
        let bad = [&good[..good.len() / 2], "", "[]", "{}", &padded, &good.replace("\"pad\":16", "\"pad\":17"), &good.replace("100", "0")];
        for text in bad {
            assert_eq!(State::read(text.as_bytes()), Err(Unread::Damaged), "{text:.40}");
        }
    }
}
