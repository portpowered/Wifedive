//! What a tab is to the program that shows it: an [`App`]. The program draws it, hands it the pointer
//! and the keys while it is open, and lets its time go on while it is not. What an app plays, moves and
//! sees goes through its [`Host`], so that a test can stand in for all of it (see [`crate::bench`]).

use std::sync::Arc;
use std::time::Duration;

use droid_devices::Camera;
use droid_moves::line::Item;
use droid_moves::{Clock, ControlStatus, Controls};
use droid_sound::Voices;
use serde_json::Value;

use crate::canvas::{Canvas, Hits, Point};

pub trait App {
    /// What the droid is told about this tab.
    fn guide(&self) -> &'static str;

    /// Draws the tab. Answers with what can be clicked, each by a name: its words on the picture, or, where
    /// they are not enough, what it is. The last one is on top.
    fn draw(&self, canvas: &mut Canvas<'_>) -> Hits<String>;

    fn input(&mut self, input: Input<'_>, host: &Host);

    /// Called about every 20 to 40 ms, whichever tab is open. What is to sound at a certain time is
    /// planned here, ahead of [`Host::clock`].
    fn tick(&mut self, _host: &Host) {}
}

/// What happens to a tab. Letters and text come only while it is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input<'a> {
    /// It is opened, or clicked again while it is open.
    Open,
    /// Another one is opened: what is held is let go, and what plays goes on.
    Close,
    /// STOP: what is held is let go, and what plays ends.
    Stop,
    /// The pointer goes down.
    Down(Point),
    /// It moves while it is down.
    Drag(Point),
    Up,
    /// The key of a letter or digit, space, Enter (`\n`) or Backspace (`\u{8}`) goes down (`true`) or up.
    Key(char, bool),
    /// Text is typed, with `\n` and `\u{8}` as for keys.
    Text(&'a str),
}

/// What the apps of a droid share.
pub struct Host {
    pub clock: Arc<dyn Clock>,
    pub sound: Arc<dyn Voices>,
    pub moves: Arc<dyn Moves>,
    pub camera: Arc<dyn Camera>,
    pub report: Arc<dyn Report>,
}

/// Where an app sends moves. They are queued, and nothing here waits for the device.
pub trait Moves: Send + Sync {
    /// Queues a move line, all of it or nothing.
    ///
    /// # Errors
    /// Why it is refused, in words for the droid.
    fn line(&self, text: &str) -> Result<(), String>;

    /// Queues what a macro is made of, unless that takes the queue past `cap_ms` of moves and waits.
    ///
    /// # Errors
    /// As [`Moves::line`].
    fn play(&self, items: Vec<Item>, cap_ms: u32) -> Result<(), String>;

    /// [`Moves::play`] for what goes on by itself: only if the device is free, and no click of the droid's.
    /// `false` when it was not free.
    ///
    /// # Errors
    /// As [`Moves::line`].
    fn play_if_free(&self, items: Vec<Item>, cap_ms: u32) -> Result<bool, String>;

    /// Repeats a macro, a pass every `every`, until [`Moves::release`] or another move. The first is after
    /// `wait`; without one, once the device is free. For the macro that is held this only changes the beat.
    /// Answers with the id that the hold now has in the status ([`droid_moves::controls::Holding::id`]).
    ///
    /// # Errors
    /// As [`Moves::line`].
    fn hold(&self, name: &str, items: Vec<Item>, every: Duration, wait: Option<Duration>) -> Result<u64, String>;

    /// Lets go of the macro held: the pass it is in finishes.
    fn release(&self);

    /// What the device does.
    fn status(&self) -> ControlStatus;

    /// How long ago the droid last clicked or pressed a key, anywhere on the panel.
    fn idle(&self) -> Duration;
}

impl Moves for Controls {
    fn line(&self, text: &str) -> Result<(), String> {
        self.run_line(text).map_err(|e| e.to_string())
    }

    fn play(&self, items: Vec<Item>, cap_ms: u32) -> Result<(), String> {
        self.run_macro_within(items, cap_ms)
    }

    fn play_if_free(&self, items: Vec<Item>, cap_ms: u32) -> Result<bool, String> {
        self.run_if_free(items, cap_ms)
    }

    fn hold(&self, name: &str, items: Vec<Item>, every: Duration, wait: Option<Duration>) -> Result<u64, String> {
        self.hold_after(wait, name, items, every)
    }

    fn release(&self) {
        self.release_hold("released");
    }

    fn status(&self) -> ControlStatus {
        Controls::status(self)
    }

    fn idle(&self) -> Duration {
        Controls::idle(self)
    }
}

/// Where an app says what it did.
pub trait Report: Send + Sync {
    /// Shows `line` to the droid under the status line, on every tab.
    fn note(&self, line: String);
    /// Writes down what the droid asked for, where that is not the button it clicked.
    fn input(&self, what: String);
    /// Writes another row of the run's trace.
    fn row(&self, kind: &str, what: Value);
}
