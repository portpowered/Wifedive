//! The droid runner: what sits between a model and a device.
//!
//! [`Panel`] draws the frame of the picture the model sees: the camera, the buttons that move the
//! device, the status lines. What is in its tabs is `droid-apps`', and the queue that moves the device
//! is `droid-moves`' ([`Controls`]). [`key_action`] maps the model's keys onto the buttons,
//! [`app::App`] ties them to a device's [`Parts`], and [`mixer::Mixer`] mixes what the model hears.
#![forbid(unsafe_code)]

pub mod app;
pub mod apps;
pub mod exit;
pub mod keys;
pub mod log;
pub mod mixer;
pub mod mp4;
pub mod panel;
pub mod relay;
pub mod serve;
pub mod timeline;
pub mod viewers;

pub use droid_apps::font;
pub use droid_devices::{Bounds, LocalSim, MoveCmd, Parts, Robot, Steps, World, moves, robot};
pub use droid_moves::{Clock, ControlStatus, Controls, MoveRecord, Resolver, SystemClock, controls, letters, line, macros, sounds};
pub use keys::{key_action, key_holds};
pub use panel::{Panel, PanelButton, PanelState, status_line};
pub use sounds::{SAMPLE_RATE, Sound, mix_into, pcm};
