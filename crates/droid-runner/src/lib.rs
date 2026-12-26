//! The droid runner: what sits between a model and a device.
//!
//! [`Panel`] draws the picture the model sees and hit-tests its buttons, [`Controls`] turns presses
//! into moves (one at a time, a click is one step, a hold sends steps back to back),
//! [`key_action`] maps the model's keys onto the buttons, [`app::App`] ties them to a device's
//! [`Parts`], and [`mixer::Mixer`] mixes what the model hears.
#![forbid(unsafe_code)]

pub mod app;
pub mod apps;
pub mod controls;
pub mod exit;
pub mod gestures;
pub mod keys;
pub mod letters;
pub mod line;
pub mod log;
pub mod macros;
pub mod mixer;
pub mod mp4;
pub mod panel;
pub mod relay;
pub mod serve;
pub mod sounds;
pub mod timeline;
pub mod viewers;

pub use controls::{Clock, ControlStatus, Controls, MoveRecord, Resolver, SystemClock};
pub use droid_apps::font;
pub use droid_devices::{Bounds, LocalSim, MoveCmd, Parts, Robot, Steps, World, moves, robot};
pub use keys::{key_action, key_holds};
pub use panel::{Panel, PanelButton, PanelState, status_line};
pub use sounds::{SAMPLE_RATE, Sound, mix_into, pcm};
