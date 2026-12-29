//! Skydive as a library: a model watches a picture you draw and drives an input sink you supply.
//!
//! ```no_run
//! use skydive::{Config, Frame, Size, Stop};
//! # struct Game;
//! # impl skydive::InputSink for Game {
//! #     fn pointer(&mut self, _: u32, _: u32) -> Result<(), skydive::InputError> { Ok(()) }
//! #     fn button(&mut self, _: skydive::Button, _: bool) -> Result<(), skydive::InputError> { Ok(()) }
//! #     fn wheel(&mut self, _: i32, _: i32) -> Result<(), skydive::InputError> { Ok(()) }
//! #     fn key(&mut self, _: skydive::Key, _: bool) -> Result<(), skydive::InputError> { Ok(()) }
//! #     fn text(&mut self, _: &str) -> Result<(), skydive::InputError> { Ok(()) }
//! # }
//! let (surface, frames) = skydive::surface(Size::new(1280, 720));
//! std::thread::spawn(move || loop {
//!     let pixels = vec![0u8; 1280 * 720 * 4]; // draw here
//!     frames.push(Frame::Rgba { width: 1280, height: 720, stride: 1280 * 4, pixels: &pixels });
//!     std::thread::sleep(std::time::Duration::from_millis(33));
//! });
//! let config = Config::builder().surface(surface).input(Game).instructions("Walk to the red door.").build()?;
//! let report = skydive::run(&Stop::new(), config)?;
//! # Ok::<(), skydive::Error>(())
//! ```
//!
//! Nothing is written to disk unless the config is given a [`Store`], and nothing is sent anywhere
//! but the model's server.
//!
//! The model can also hear: give the call samples you push ([`audio_in`], see [`audio`]).
//!
//! Named, saved sessions over a [`Store`] for command lines are in [`sessions`]; the live checks a
//! desktop add-on reports to `skydive test` are in [`selftest`].

pub mod audio;
mod call;
mod config;
mod credentials;
mod encode;
mod error;
mod input;
pub mod selftest;
pub mod sessions;
pub mod store;
mod surface;

pub use audio::{AudioIn, MicState, Samples, audio_in};
#[cfg(windows)]
pub use audio::{Microphone, microphone};
pub use call::{Call, Event, Report, StageTime, Status, Stop, Timing, run, start};
pub use config::{Config, ConfigBuilder, Effort};
pub use credentials::{Credentials, Tokens};
pub use error::{Error, ErrorKind};
pub use input::{Button, InputError, InputSink, Key};
pub use store::{Store, StoreNotice, Summary};
pub use surface::{Frame, Frames, Pictures, Size, Surface, fitted, surface};
