//! The devices a droid drives.
//!
//! [`Robot`], [`Camera`] and [`Speaker`] are the interface every device implements, and [`Parts`]
//! holds one of each: [`LocalSim`] (the simulated room from `skydive-sim`, run in real time on its
//! own thread), a Roborock and a pan-tilt camera through Port OS ([`portos::PortOsRig`]), and
//! [`StationaryRobot`], which refuses every move. Nothing here knows the model, the panel or how a
//! run is ended.
#![forbid(unsafe_code)]

pub mod driver;
pub mod gate;
pub mod moves;
pub mod pantilt;
pub mod portos;
pub mod robot;
pub mod rtc;
pub mod sim;

pub use driver::{CommandLog, CommandOutcome, DeviceDriver, DeviceKind, OpenDevice, OpenError, OpenPath, PortOsDriver};
pub use gate::{MicGate, MicPump, MicSink};
pub use moves::{Motion, Steps, step, step_with, steps_beyond};
pub use pantilt::Direction;
pub use robot::{
    BatchLimits, Camera, CameraFrame, Line, MoveCmd, Moved, Parts, Robot, RobotError, SOUND_FRAME, SilentSpeaker, Speaker, StationaryRobot,
};
pub use sim::LocalSim;
pub use skydive_sim::{Bounds, Pose, World};

/// The sample rate of every sound here: 48 kHz mono.
pub const SAMPLE_RATE: u32 = 48_000;
