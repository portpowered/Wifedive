//! The typed input commands of `Execute` (core spec §4.3) and the held-input ledger. Pure.
//!
//! The shapes are the ones the service sends and the recorded sessions contain: `computer.move` with `x`/`y` each `{absolute}` or `{relative}` in
//! context pixels, `computer.click` with a `button`, `computer.drag` which presses a button and
//! keeps it down until `computer.release`, `computer.scroll` with `dy` (positive is up) and `dx`,
//! `computer.press`/`computer.hold` with a `key` name or a one-character `character`,
//! `computer.text`, `computer.hotkey` with a `name`, and `computer.release`. `count` on a click is
//! not in any recording; it defaults to 1 and is clamped to 1..=3.

use std::fmt;

use portos_desktop_contract::keys::Key;
use serde_json::Value;

/// The most clicks one `computer.click` makes: a triple click.
const CLICKS_MAX: u64 = 3;

use crate::keymap::{Modifier, Modifiers};

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Button {
    Left,
    Right,
    Middle,
}

impl Button {
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "middle" | "center" => Some(Self::Middle),
            _ => None,
        }
    }
}

/// One axis of a move, in context pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Coord {
    Absolute(f64),
    Relative(f64),
}

/// A key to press or hold: a named key, or one character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyRef {
    Name(String),
    Char(char),
}

/// An input command, decoded and validated.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Move {
        x: Coord,
        y: Coord,
    },
    Click {
        button: Button,
        count: u8,
    },
    Press(KeyRef),
    Text(String),
    Hotkey(String),
    Spotlight(String),
    /// Pixels; positive `dy` scrolls up, positive `dx` scrolls right.
    Scroll {
        dx: f64,
        dy: f64,
    },
    /// Presses `button` at the pointer and keeps it down until [`Command::Release`].
    Drag {
        button: Button,
    },
    Hold(KeyRef),
    /// Releases every held key and button.
    Release,
}

/// A command that is not a valid input command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandError {
    /// Not an input command (the type is something else, or missing).
    NotInput(String),
    /// A field is missing or has the wrong shape.
    Invalid(&'static str),
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInput(t) => write!(f, "{t:?} is not an input command"),
            Self::Invalid(field) => write!(f, "invalid or missing field {field:?}"),
        }
    }
}

impl std::error::Error for CommandError {}

fn axis(v: Option<&Value>) -> Result<Coord, CommandError> {
    // The reference reads `absolute` when present and otherwise `relative`, defaulting to 0.
    let Some(obj) = v else { return Ok(Coord::Relative(0.0)) };
    let num = |key: &str| obj.get(key).map(|n| n.as_f64().ok_or(CommandError::Invalid("coordinate")));
    if let Some(n) = num("absolute") {
        return Ok(Coord::Absolute(n?));
    }
    Ok(Coord::Relative(num("relative").transpose()?.unwrap_or(0.0)))
}

fn key_ref(v: &Value) -> Result<KeyRef, CommandError> {
    if let Some(name) = v.get("key").and_then(Value::as_str) {
        return Ok(KeyRef::Name(name.to_owned()));
    }
    let ch = v.get("character").and_then(Value::as_str).ok_or(CommandError::Invalid("key"))?;
    let mut it = ch.chars();
    match (it.next(), it.next()) {
        (Some(c), None) => Ok(KeyRef::Char(c)),
        _ => Err(CommandError::Invalid("character")),
    }
}

impl Command {
    /// Decodes a `computer.*` command as the server sends it.
    pub fn from_wire(v: &Value) -> Result<Self, CommandError> {
        let ty = v.get("type").and_then(Value::as_str).ok_or(CommandError::Invalid("type"))?;
        let button = |v: &Value| match v.get("button") {
            None => Ok(Button::Left),
            Some(b) => b.as_str().and_then(Button::from_name).ok_or(CommandError::Invalid("button")),
        };
        let number = |key: &str| match v.get(key) {
            None | Some(Value::Null) => Ok(0.0),
            Some(n) => n.as_f64().ok_or(CommandError::Invalid("scroll")),
        };
        Ok(match ty {
            "computer.move" => Self::Move { x: axis(v.get("x"))?, y: axis(v.get("y"))? },
            "computer.click" => {
                let count = match v.get("count") {
                    None | Some(Value::Null) => 1,
                    Some(c) => c.as_u64().ok_or(CommandError::Invalid("count"))?.clamp(1, CLICKS_MAX),
                };
                Self::Click { button: button(v)?, count: u8::try_from(count).unwrap_or(1) }
            }
            "computer.drag" => Self::Drag { button: button(v)? },
            "computer.release" => Self::Release,
            "computer.scroll" => Self::Scroll { dx: number("dx")?, dy: number("dy")? },
            "computer.press" => Self::Press(key_ref(v)?),
            "computer.hold" => Self::Hold(key_ref(v)?),
            "computer.text" => Self::Text(v.get("text").and_then(Value::as_str).ok_or(CommandError::Invalid("text"))?.to_owned()),
            "computer.hotkey" => {
                let name = v.get("name").and_then(Value::as_str).ok_or(CommandError::Invalid("name"))?;
                match v.get("argument").and_then(Value::as_str) {
                    Some(s) if name.eq_ignore_ascii_case("spotlight") => Self::Spotlight(s.to_owned()),
                    _ => Self::Hotkey(name.to_owned()),
                }
            }
            other => return Err(CommandError::NotInput(other.to_owned())),
        })
    }

    /// The wire type, for reports and logs.
    #[must_use]
    pub fn wire_type(&self) -> &'static str {
        match self {
            Self::Move { .. } => "computer.move",
            Self::Click { .. } => "computer.click",
            Self::Press(_) => "computer.press",
            Self::Text(_) => "computer.text",
            Self::Hotkey(_) | Self::Spotlight(_) => "computer.hotkey",
            Self::Scroll { .. } => "computer.scroll",
            Self::Drag { .. } => "computer.drag",
            Self::Hold(_) => "computer.hold",
            Self::Release => "computer.release",
        }
    }
}

/// One input that is currently down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldInput {
    /// A Windows key; `modifier` is the Mac modifier it was held as, if it was one.
    Key {
        key: Key,
        modifier: Option<Modifier>,
    },
    /// A character key held through the keyboard layout.
    Char(char),
    Button(Button),
}

/// What to send to let go of one held input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseEvent {
    Key(Key),
    Char(char),
    Button(Button),
}

/// The keys and buttons that are down now, in the order they went down.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ledger {
    held: Vec<HeldInput>,
}

impl<'a> IntoIterator for &'a Ledger {
    type Item = &'a HeldInput;
    type IntoIter = std::slice::Iter<'a, HeldInput>;

    fn into_iter(self) -> Self::IntoIter {
        self.held.iter()
    }
}

impl Ledger {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records an input going down (a second `down` of the same input changes nothing).
    pub fn down(&mut self, input: HeldInput) {
        if !self.held.contains(&input) {
            self.held.push(input);
        }
    }

    /// Records an input going up.
    pub fn up(&mut self, input: HeldInput) {
        self.held.retain(|h| *h != input);
    }

    /// Records a key going up, whatever modifier it was held as.
    pub fn forget_key(&mut self, key: Key) {
        self.held.retain(|h| !matches!(h, HeldInput::Key { key: k, .. } if *k == key));
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, HeldInput> {
        self.held.iter()
    }

    #[must_use]
    pub fn buttons_down(&self) -> bool {
        self.held.iter().any(|h| matches!(h, HeldInput::Button(_)))
    }

    /// The Mac modifiers held now.
    #[must_use]
    pub fn modifiers(&self) -> Modifiers {
        self.held.iter().fold(Modifiers::NONE, |acc, h| match h {
            HeldInput::Key { modifier: Some(m), .. } => acc.with(*m),
            _ => acc,
        })
    }

    /// Whether this Windows key is down.
    #[must_use]
    pub fn key_down(&self, key: Key) -> bool {
        self.held.iter().any(|h| matches!(h, HeldInput::Key { key: k, .. } if *k == key))
    }

    /// Empties the ledger and returns what to send to release it: the most recent first, each
    /// key once, with buttons and keys in one order so a drag ends before its modifier does.
    pub fn release_all(&mut self) -> Vec<ReleaseEvent> {
        let mut events: Vec<ReleaseEvent> = Vec::with_capacity(self.held.len());
        for h in self.held.drain(..).rev() {
            let event = match h {
                HeldInput::Key { key, .. } => ReleaseEvent::Key(key),
                HeldInput::Char(c) => ReleaseEvent::Char(c),
                HeldInput::Button(b) => ReleaseEvent::Button(b),
            };
            if !events.contains(&event) {
                events.push(event);
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CTRL: Key = Key { vk: 0x11, extended: false };
    const SHIFT: Key = Key { vk: 0x10, extended: false };

    fn parse(v: &Value) -> Result<Command, CommandError> {
        Command::from_wire(v)
    }

    #[test]
    fn every_command_type_decodes_as_recorded() {
        // The shapes in the recorded goldens.
        assert_eq!(
            parse(&json!({"type": "computer.move", "x": {"absolute": 400}, "y": {"absolute": 300}})),
            Ok(Command::Move { x: Coord::Absolute(400.0), y: Coord::Absolute(300.0) })
        );
        assert_eq!(
            parse(&json!({"type": "computer.move", "x": {"relative": 5}, "y": {"relative": -3}})),
            Ok(Command::Move { x: Coord::Relative(5.0), y: Coord::Relative(-3.0) })
        );
        assert_eq!(
            parse(&json!({"type": "computer.move", "x": {"absolute": 1}})),
            Ok(Command::Move { x: Coord::Absolute(1.0), y: Coord::Relative(0.0) }),
            "a missing axis is a zero relative move, as the reference reads it"
        );
        assert_eq!(parse(&json!({"type": "computer.click", "button": "left"})), Ok(Command::Click { button: Button::Left, count: 1 }));
        assert_eq!(parse(&json!({"type": "computer.click", "button": "right"})), Ok(Command::Click { button: Button::Right, count: 1 }));
        assert_eq!(
            parse(&json!({"type": "computer.click", "button": "middle", "count": 2})),
            Ok(Command::Click { button: Button::Middle, count: 2 })
        );
        assert_eq!(parse(&json!({"type": "computer.click"})), Ok(Command::Click { button: Button::Left, count: 1 }));
        assert_eq!(parse(&json!({"type": "computer.click", "count": 99})), Ok(Command::Click { button: Button::Left, count: 3 }));
        assert_eq!(parse(&json!({"type": "computer.drag", "button": "left"})), Ok(Command::Drag { button: Button::Left }));
        assert_eq!(parse(&json!({"type": "computer.release"})), Ok(Command::Release));
        assert_eq!(parse(&json!({"type": "computer.scroll", "dy": -120, "dx": 0})), Ok(Command::Scroll { dx: 0.0, dy: -120.0 }));
        assert_eq!(parse(&json!({"type": "computer.scroll", "dx": 30})), Ok(Command::Scroll { dx: 30.0, dy: 0.0 }));
        assert_eq!(parse(&json!({"type": "computer.press", "key": "enter"})), Ok(Command::Press(KeyRef::Name("enter".into()))));
        assert_eq!(parse(&json!({"type": "computer.press", "character": "r"})), Ok(Command::Press(KeyRef::Char('r'))));
        assert_eq!(parse(&json!({"type": "computer.hold", "key": "shift"})), Ok(Command::Hold(KeyRef::Name("shift".into()))));
        assert_eq!(parse(&json!({"type": "computer.hold", "character": "a"})), Ok(Command::Hold(KeyRef::Char('a'))));
        assert_eq!(parse(&json!({"type": "computer.text", "text": "héllo 🎉"})), Ok(Command::Text("héllo 🎉".into())));
        assert_eq!(parse(&json!({"type": "computer.hotkey", "name": "space_left"})), Ok(Command::Hotkey("space_left".into())));
    }

    #[test]
    fn bad_commands_are_typed_errors() {
        assert_eq!(parse(&json!({"type": "computer.sleep", "ms": 5})), Err(CommandError::NotInput("computer.sleep".into())));
        assert_eq!(parse(&json!({"x": 1})), Err(CommandError::Invalid("type")));
        assert_eq!(parse(&json!({"type": "computer.click", "button": "thumb"})), Err(CommandError::Invalid("button")));
        assert_eq!(parse(&json!({"type": "computer.press"})), Err(CommandError::Invalid("key")));
        assert_eq!(parse(&json!({"type": "computer.press", "character": "ab"})), Err(CommandError::Invalid("character")));
        assert_eq!(parse(&json!({"type": "computer.press", "character": ""})), Err(CommandError::Invalid("character")));
        assert_eq!(parse(&json!({"type": "computer.text"})), Err(CommandError::Invalid("text")));
        assert_eq!(parse(&json!({"type": "computer.hotkey"})), Err(CommandError::Invalid("name")));
        assert_eq!(parse(&json!({"type": "computer.move", "x": {"absolute": "a"}})), Err(CommandError::Invalid("coordinate")));
        assert_eq!(parse(&json!({"type": "computer.scroll", "dy": "up"})), Err(CommandError::Invalid("scroll")));
    }

    #[test]
    fn wire_types_round_trip_the_names() {
        let cases = [
            "computer.move",
            "computer.click",
            "computer.press",
            "computer.text",
            "computer.hotkey",
            "computer.scroll",
            "computer.drag",
            "computer.hold",
            "computer.release",
        ];
        let samples = [
            json!({"type": "computer.move"}),
            json!({"type": "computer.click"}),
            json!({"type": "computer.press", "key": "a"}),
            json!({"type": "computer.text", "text": ""}),
            json!({"type": "computer.hotkey", "name": "x"}),
            json!({"type": "computer.scroll"}),
            json!({"type": "computer.drag"}),
            json!({"type": "computer.hold", "key": "a"}),
            json!({"type": "computer.release"}),
        ];
        for (name, sample) in cases.iter().zip(&samples) {
            assert_eq!(parse(sample).unwrap().wire_type(), *name);
        }
    }

    #[test]
    fn the_ledger_tracks_keys_and_buttons_and_releases_them_latest_first() {
        let mut l = Ledger::new();
        assert!(l.is_empty());
        assert!(l.release_all().is_empty(), "release with nothing held sends nothing");
        l.down(HeldInput::Key { key: SHIFT, modifier: Some(Modifier::Shift) });
        l.down(HeldInput::Char('a'));
        l.down(HeldInput::Button(Button::Left));
        l.down(HeldInput::Button(Button::Left));
        assert!(l.buttons_down() && l.key_down(SHIFT));
        assert_eq!(l.iter().count(), 3, "a repeated down is one entry");
        assert_eq!(l.modifiers(), Modifiers::NONE.with(Modifier::Shift));
        assert_eq!(
            l.release_all(),
            vec![ReleaseEvent::Button(Button::Left), ReleaseEvent::Char('a'), ReleaseEvent::Key(SHIFT)],
            "latest first"
        );
        assert!(l.is_empty() && l.release_all().is_empty(), "a second release_all has nothing to do");
    }

    #[test]
    fn cmd_and_ctrl_held_together_release_one_ctrl() {
        let mut l = Ledger::new();
        l.down(HeldInput::Key { key: CTRL, modifier: Some(Modifier::Cmd) });
        l.down(HeldInput::Key { key: CTRL, modifier: Some(Modifier::Ctrl) });
        assert_eq!(l.modifiers(), Modifiers::NONE.with(Modifier::Cmd).with(Modifier::Ctrl));
        assert_eq!(l.release_all(), vec![ReleaseEvent::Key(CTRL)]);
    }

    #[test]
    fn up_removes_one_input() {
        let mut l = Ledger::new();
        l.down(HeldInput::Button(Button::Right));
        l.down(HeldInput::Char('x'));
        l.up(HeldInput::Button(Button::Right));
        assert!(!l.buttons_down());
        assert_eq!(l.release_all(), vec![ReleaseEvent::Char('x')]);
    }
}
