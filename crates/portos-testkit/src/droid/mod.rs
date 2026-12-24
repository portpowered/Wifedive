//! Mocks for everything a droid's runner touches, so it runs with no robot, no ChatGPT account and
//! no Port OS: [`ScriptedDevice`] for the device and its camera, [`ScriptedModel`] for the model,
//! [`ToneVoice`] for the voice,
//! [`ScriptedPortOs`] for the calls a run makes, and [`FakePortOs`], which answers those calls and a
//! device's messages over HTTP on the loopback address. [`Scenario`] is all of it around a real runner:
//! its own process or container.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod device;
mod fake_port_os;
mod model;
mod port_os;
mod scenario;
mod voice;

use std::sync::{Mutex, MutexGuard, PoisonError};

pub use device::{Fault, ScriptedDevice};
pub use fake_port_os::{FakePortOs, Keys};
pub use model::{ScriptedModel, Stuck};
pub use port_os::ScriptedPortOs;
pub use scenario::Scenario;
pub use voice::{ToneVoice, fake_voice_folder};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
