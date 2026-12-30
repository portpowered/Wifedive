//! What an agent reaches of its owner's home: the devices, and the people it can write to. The tabs ask a
//! [`Home`] and go on; what it answers comes later, and is looked for at every tick. So a slow network never
//! holds up the panel, and a test answers when it likes.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, TryRecvError};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::canvas::Point;
use crate::midi::Unread;

/// An answer that comes later. One that never comes has its sender dropped.
pub type Reply<T> = Receiver<T>;

/// A device of the owner's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// What it is, such as `LIGHT`.
    pub kind: String,
    /// What it can be told, such as `power/turn-on`.
    pub takes: Vec<String>,
}

/// Something a device said of itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    /// What it is of, such as `power/power`.
    pub of: String,
    /// The value as Port OS has it, an object with `value` and sometimes its `scale`; `None` when it is not known.
    pub value: Option<Value>,
    /// Whether it is of now. Otherwise it is the last one known.
    pub fresh: bool,
}

/// Somebody in the owner's address book.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Person {
    /// Where a message to them goes, and the account it is sent from.
    pub address: String,
    pub account: String,
    pub name: String,
}

/// The owner's address books.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct People {
    pub people: Vec<Person>,
    /// Why one of several books is not among them.
    pub missing: Option<String>,
}

/// What goes with a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Media {
    /// A PNG file.
    Picture(Vec<u8>),
    Film(Film),
}

/// Pictures in a row, each shown as long as the others.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Film {
    pub size: Point,
    /// RGBA8.
    pub pictures: Vec<Vec<u8>>,
    /// How long each is shown.
    pub each_ms: u32,
}

/// What became of a message or a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sent {
    /// It was taken. That it arrived, or had its effect, is not said.
    Taken,
    /// It was not: why, in words for the agent.
    Refused(String),
    /// Nobody can say. It is not sent again by itself.
    Unknown,
}

pub trait Home: Send + Sync {
    /// Every device but the one the agent is on.
    fn devices(&self) -> Reply<Result<Vec<Device>, String>>;

    /// What a device says of itself, asked now.
    fn readings(&self, device: &str) -> Reply<Result<Vec<Reading>, String>>;

    /// Tells a device `message`, one of [`Device::takes`].
    fn command(&self, device: &str, message: &str, body: Value) -> Reply<Sent>;

    /// Everybody the agent can write to.
    fn people(&self) -> Reply<Result<People, String>>;

    /// Sends them `text`, which may be empty beside `media`.
    fn write(&self, to: &Person, text: &str, media: Option<Media>) -> Reply<Sent>;
}

/// What an app of the home keeps for the next sessions: the devices that are pinned, or the people written to last,
/// each by its ID, the first of the list first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marks {
    version: u32,
    pub marked: Vec<String>,
}

impl Default for Marks {
    fn default() -> Marks {
        Marks { version: Marks::VERSION, marked: Vec::new() }
    }
}

impl Marks {
    const VERSION: u32 = 1;

    /// Reads what [`Marks::write`] wrote.
    ///
    /// # Errors
    /// It is damaged, or a newer version wrote it.
    pub fn read(text: &[u8]) -> Result<Marks, Unread> {
        let marks: Marks = serde_json::from_slice(text).map_err(|_| Unread::Damaged)?;
        if marks.version > Marks::VERSION { Err(Unread::Newer) } else { Ok(marks) }
    }

    /// # Errors
    /// Never, as it is.
    pub fn write(&self) -> serde_json::Result<Vec<u8>> {
        serde_json::to_vec(self)
    }

    fn place(&self, id: &str) -> usize {
        self.marked.iter().position(|marked| marked == id).unwrap_or(usize::MAX)
    }
}

/// [`Marks`] as the program found them, or why they could not be read: then the app begins without any, and changes are not told.
pub type Found = Result<Marks, String>;

/// [`Marks`] while an app has them: whether they have changed since they were last kept.
#[derive(Default)]
pub(crate) struct Marked {
    marks: Marks,
    /// They could be read. Otherwise nothing is kept: it would replace what is there.
    keeps: bool,
    changed: bool,
}

impl Marked {
    pub(crate) fn new(found: Found) -> Marked {
        Marked { keeps: found.is_ok(), marks: found.unwrap_or_default(), changed: false }
    }

    pub(crate) fn has(&self, id: &str) -> bool {
        self.marks.place(id) != usize::MAX
    }

    /// Where `id` stands among them; after all of them when it is not one.
    pub(crate) fn place(&self, id: &str) -> usize {
        self.marks.place(id)
    }

    /// Puts `id` first, and lets go of the last one when there are more than `most`.
    pub(crate) fn first(&mut self, id: &str, most: usize) {
        self.marks.marked.retain(|marked| marked != id);
        self.marks.marked.insert(0, id.to_owned());
        self.marks.marked.truncate(most);
        self.changed = true;
    }

    /// Puts `id` last. `false` when there are `most` already.
    pub(crate) fn add(&mut self, id: &str, most: usize) -> bool {
        let room = self.marks.marked.len() < most;
        if room {
            self.marks.marked.push(id.to_owned());
            self.changed = true;
        }
        room
    }

    pub(crate) fn remove(&mut self, id: &str) {
        self.marks.marked.retain(|marked| marked != id);
        self.changed = true;
    }

    /// Them, if they have changed since the last time.
    pub(crate) fn changes(&mut self) -> Option<Marks> {
        (std::mem::take(&mut self.changed) && self.keeps).then(|| self.marks.clone())
    }

    /// They could not be kept: they are still to be.
    pub(crate) fn unsaved(&mut self) {
        self.changed = true;
    }
}

/// Takes the answer out of `waiting` once it is there. `Some(None)` when it will never come.
#[allow(clippy::option_option)] // not yet, never, or this
pub(crate) fn answer<T>(waiting: &mut Option<Reply<T>>) -> Option<Option<T>> {
    let answer = match waiting.as_ref()?.try_recv() {
        Ok(answer) => Some(answer),
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => None,
    };
    *waiting = None;
    Some(answer)
}

/// `name` in the letters that the panel can draw: accents are left out, and so is what is no letter to it, such
/// as a heart. `None` when that leaves nothing to know it by.
#[must_use]
pub fn drawable(name: &str) -> Option<String> {
    let mut drawn = String::new();
    let mut lost = 0;
    for c in name.chars() {
        match plain(c) {
            Some(plain) => drawn.push_str(plain),
            None if c.is_ascii_graphic() || c == ' ' => drawn.push(c),
            None if c.is_whitespace() => drawn.push(' '),
            None => lost += usize::from(c.is_alphanumeric()),
        }
    }
    let drawn = drawn.split_whitespace().collect::<Vec<_>>().join(" ");
    (lost == 0 && drawn.chars().any(char::is_alphanumeric)).then_some(drawn)
}

/// Numbers the names that look the same, so that nobody takes one for the other.
pub(crate) fn tell_apart<'a>(names: impl Iterator<Item = &'a mut String>) {
    let mut names: Vec<&mut String> = names.collect();
    let mut many: HashMap<String, (usize, usize)> = HashMap::new();
    for name in &names {
        many.entry(name.to_lowercase()).or_default().1 += 1;
    }
    for name in &mut names {
        if let Some((i, of)) = many.get_mut(&name.to_lowercase()).filter(|(_, of)| *of > 1) {
            *i += 1;
            **name = format!("{name} ({i} of {of} with this name)");
        }
    }
}

fn plain(c: char) -> Option<&'static str> {
    const PLAIN: [(&str, &str); 50] = [
        ("ÀÁÂÃÅĀĂĄ", "A"),
        ("àáâãåāăą", "a"),
        ("ÇĆĈĊČ", "C"),
        ("çćĉċč", "c"),
        ("ĎĐÐ", "D"),
        ("ďđð", "d"),
        ("ÈÉÊËĒĔĖĘĚ", "E"),
        ("èéêëēĕėęě", "e"),
        ("ĜĞĠĢ", "G"),
        ("ĝğġģ", "g"),
        ("ĤĦ", "H"),
        ("ĥħ", "h"),
        ("ÌÍÎÏĨĪĬĮİ", "I"),
        ("ìíîïĩīĭįı", "i"),
        ("Ĵ", "J"),
        ("ĵ", "j"),
        ("Ķ", "K"),
        ("ķ", "k"),
        ("ĹĻĽĿŁ", "L"),
        ("ĺļľŀł", "l"),
        ("ÑŃŅŇ", "N"),
        ("ñńņň", "n"),
        ("ÒÓÔÕŌŎŐ", "O"),
        ("òóôõōŏő", "o"),
        ("ŔŖŘ", "R"),
        ("ŕŗř", "r"),
        ("ŚŜŞŠȘ", "S"),
        ("śŝşšș", "s"),
        ("ŢŤŦȚ", "T"),
        ("ţťŧț", "t"),
        ("ÙÚÛŨŪŬŮŰŲ", "U"),
        ("ùúûũūŭůűų", "u"),
        ("Ŵ", "W"),
        ("ŵ", "w"),
        ("ÝŶŸ", "Y"),
        ("ýŷÿ", "y"),
        ("ŹŻŽ", "Z"),
        ("źżž", "z"),
        ("Ä", "Ae"),
        ("ä", "ae"),
        ("ÖØ", "Oe"),
        ("öø", "oe"),
        ("Ü", "Ue"),
        ("ü", "ue"),
        ("ßẞ", "ss"),
        ("Æ", "Ae"),
        ("æ", "ae"),
        ("Þ", "Th"),
        ("þ", "th"),
        ("\u{2018}\u{2019}", "'"),
    ];
    PLAIN.iter().find(|(many, _)| many.contains(c)).map(|(_, one)| *one)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_look_the_same_are_numbered() {
        let mut names = ["Anna", "Bob", "anna", "Anna"].map(String::from);
        tell_apart(names.iter_mut());
        assert_eq!(names, ["Anna (1 of 3 with this name)", "Bob", "anna (2 of 3 with this name)", "Anna (3 of 3 with this name)"]);
    }

    #[test]
    fn a_name_is_written_in_the_letters_of_the_panel_or_not_at_all() {
        for (name, drawn) in [
            ("Anna  Lee", Some("Anna Lee")),
            ("José Muñoz", Some("Jose Munoz")),
            ("Jörg Weiß", Some("Joerg Weiss")),
            ("Mom \u{2764}\u{fe0f}", Some("Mom")),
            ("\u{674e}\u{660e}", None),
            ("Li \u{660e}", None),
            ("\u{2764}", None),
            ("", None),
        ] {
            assert_eq!(drawable(name).as_deref(), drawn, "{name}");
        }
    }
}
