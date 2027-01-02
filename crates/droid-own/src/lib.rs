//! Apps that a droid made itself. Each is one script (see `GUIDE.md`, which is what its author is told). An
//! [`OwnApp`] shows one on a tab of the droid's panel, like any other [`droid_apps::App`]. The script runs walled off
//! in an engine of its own: it draws, sounds, reads the home, sends the commands that the Devices tab has buttons for,
//! and asks a model a question, all through the app, which decides what is done.
//!
//! [`Trial`] runs one on the bench, in a pretended home, and the program `apptest` does that for who writes one.
//!
//! Nothing here makes a script, keeps one, or knows of an account.
#![forbid(unsafe_code)]

mod allowed;
mod app;
mod band;
mod engine;
mod homes;
mod house;
mod page;
mod trial;

pub use allowed::allowed;
pub use app::{Answer, Asks, OwnApp, Parts, Question};
pub use engine::Wall;
pub use homes::{HOMES, PretendHome};
pub use trial::{Trial, try_out};

/// What the author of a script is told: what it is called with, what it can do, and how to try it.
pub const GUIDE: &str = include_str!("GUIDE.md");
