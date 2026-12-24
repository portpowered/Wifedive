//! The Skydive robot controller.
//!
//! [`Robot`], [`Camera`] and [`Speaker`] are the interface both robots implement: [`LocalSim`] (the
//! simulated room from `skydive-sim`, run in real time on its own thread) and the owner's Roborock
//! through Port OS Cloud ([`portos::PortOsRig`]), all from `droid-devices`. The panel and its controls are `droid-runner`'s: [`Controls`] turns button presses into moves (one at a time, a
//! click is one step, a hold sends steps back to back), [`Panel`] draws the screen the model sees
//! and hit-tests its buttons, [`key_action`] maps the model's keys onto the buttons, and [`pcm`]
//! generates the three droid sounds. [`mixer::Mixer`] mixes what the model hears (the robot's
//! microphone, the owner's, our sounds) into the call's audio input; [`view::View`] shows the
//! owner the panel the agent gets (`--view`).
#![forbid(unsafe_code)]

pub mod check;
pub mod config;
pub mod idle;
pub mod measure;
pub mod mic;
pub mod recorder;
pub mod script;
pub mod sessions;
pub mod token;
pub mod view;

// The panel, its controls and the run's plumbing live in the droid runner; their names stay here too.
pub use droid_runner::{
    Clock, ControlStatus, Controls, MoveRecord, Panel, PanelButton, PanelState, Resolver, SAMPLE_RATE, Sound, SystemClock, app, controls,
    exit, font, key_action, key_holds, keys, letters, line, log, macros, mix_into, mixer, panel, pcm, relay, sounds, status_line, timeline,
};

// The devices live in a crate of their own; their names stay here too.
pub use droid_devices::{
    BatchLimits, Bounds, Camera, CameraFrame, LocalSim, Motion, MoveCmd, Moved, Pose, Robot, RobotError, SilentSpeaker, Speaker,
    StationaryRobot, Steps, World, moves, pantilt, portos, robot, rtc, sim, step, step_with, steps_beyond,
};
