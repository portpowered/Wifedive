//! How a droid moves its device: a move [`line`], the [`macros`] it is told or saves, with the
//! [`gestures`], [`letters`] and [`sounds`] every droid has, and the queue that sends the moves one
//! after the other ([`controls`]).
//!
//! Nothing here knows of a panel, a run or a model.
#![forbid(unsafe_code)]

pub mod controls;
pub mod gestures;
pub mod letters;
pub mod line;
pub mod macros;
pub mod sounds;

pub use controls::{Clock, ControlStatus, Controls, HoldNews, MoveRecord, Resolver, SystemClock};

use droid_devices::{moves, robot};
use line::Limits;
use macros::Macro;

/// The built-in macros for a device with these limits: the sounds (happy, sad, alarm, twinkle), the
/// gestures (nod, shake...) of a pan-tilt camera or a vacuum, and the letter font (A to Z, 0 to 9, gap).
#[must_use]
pub fn builtins(limits: &Limits, pan_tilts: bool) -> Vec<Macro> {
    let mut all = sounds::builtin_sounds();
    all.extend(gestures::gestures(pan_tilts));
    all.extend(letters::font(limits));
    all
}
