//! The tabs an agent uses beside its device, and the macros on the device's own.
//!
//! A tab is an [`App`]: it draws itself, takes the pointer and the keys while it is open, and reaches
//! the speaker, the queue of moves and the camera only through its [`Host`]. So it runs the same in the
//! droid runner and on the [`bench`], where a test looks at it alone. To add a tab, write an app here
//! and put it in the runner's list of tabs. No app knows another one, the runner, a model or the network.
//!
//! The desktop panel (`skydive-cli`) has the same [`midi`] app. It draws the pages of the [`notes`] and [`me`] without
//! the app around them, and keeps the pointer, the speaker and the files itself. A page draws into the
//! area it is given and answers with the regions that can be clicked, each with its own command. What
//! both share is the drawing ([`canvas`], [`font`], [`look`]) and the tab bar ([`tabs`]).
#![forbid(unsafe_code)]

mod app;
pub mod bench;
pub mod canvas;
pub mod devices;
pub mod files;
pub mod font;
pub mod home;
pub mod look;
pub mod macros;
pub mod me;
pub mod messages;
pub mod midi;
pub mod notebook;
pub mod notes;
pub mod pick;
mod player;
pub mod tabs;

pub use app::{App, Host, Input, Moves, Report};

/// A place in a list as a coordinate factor. The lists of a page are short.
fn small(i: usize) -> u32 {
    u32::try_from(i).unwrap_or_default()
}

/// What is typed, in pieces: words, and whether a letter is taken back after them (`\u{8}`).
fn typed(text: &str) -> impl Iterator<Item = (&str, bool)> {
    text.split_inclusive('\u{8}').map(|part| part.strip_suffix('\u{8}').map_or((part, false), |words| (words, true)))
}
