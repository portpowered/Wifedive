//! A droid's sound, for the droid runner and the desktop panel (`skydive-cli`).
//!
//! [`sounds`] and [`tune`] make samples from text: droid sounds, notes, and a tune recorded on the
//! desktop's old piano. The [`kit`] has drums, [`instruments`] have a sound for every key, and [`sing`] puts a spoken word on a note. The [`mixer`] plays samples over each other on a speaker that takes sound frame by frame,
//! on a schedule a little ahead of real time. The [`desk`] is the one holder of a device's speaker in
//! the droid runner: speech, sounds and piano keys all go through it, so that they can sound together.
//!
//! A [`Tape`] stands in for the desk in tests.
//!
//! Nothing here knows of a panel, a run or a model.
#![forbid(unsafe_code)]

pub mod desk;
pub mod instruments;
pub mod kit;
pub mod mixer;
pub mod sing;
pub mod sounds;
pub mod tape;
pub mod tune;

pub use desk::{Desk, Voices};
pub use mixer::{Delivery, Mixer};
pub use tape::Tape;
