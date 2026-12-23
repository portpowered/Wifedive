//! The Skydive robot controller.
//!
//! [`Robot`], [`Camera`] and [`Speaker`] are the interface both robots implement: [`LocalSim`] (the
//! simulated room from `skydive-sim`, run in real time on its own thread) and the owner's Roborock
//! through Port OS Cloud ([`portos::PortOsRig`]). [`Controls`] turns button presses into moves (one at a time, a
//! click is one step, a hold sends steps back to back), [`Panel`] draws the screen the model sees
//! and hit-tests its buttons, [`key_action`] maps the model's keys onto the buttons, and [`pcm`]
//! generates the three droid sounds. [`mixer::Mixer`] mixes what the model hears (the robot's
//! microphone, the owner's, our sounds) into the call's audio input; [`view::View`] shows the
//! owner the panel the agent gets (`--view`).
#![forbid(unsafe_code)]

pub mod app;
pub mod check;
pub mod config;
pub mod controls;
pub mod exit;
pub mod font;
pub mod idle;
pub mod keys;
pub mod letters;
pub mod line;
pub mod log;
pub mod macros;
pub mod measure;
pub mod mic;
pub mod mixer;
pub mod moves;
pub mod panel;
pub mod pantilt;
pub mod portos;
pub mod recorder;
pub mod relay;
pub mod robot;
pub mod rtc;
pub mod script;
pub mod sessions;
pub mod sim;
pub mod sounds;
pub mod timeline;
pub mod token;
pub mod view;

pub use controls::{Clock, ControlStatus, Controls, MoveRecord, Resolver, SystemClock};
pub use keys::{key_action, key_holds};
pub use moves::{Motion, Steps, step, step_with, steps_beyond};
pub use panel::{Panel, PanelButton, PanelState, status_line};
pub use robot::{BatchLimits, Camera, CameraFrame, MoveCmd, Moved, Robot, RobotError, SilentSpeaker, Speaker, StationaryRobot};
pub use sim::LocalSim;
pub use skydive_sim::{Bounds, Pose, World};
pub use sounds::{SAMPLE_RATE, Sound, mix_into, pcm};
