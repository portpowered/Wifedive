//! The Skydive session engine: one call to the Skydive server, its realtime loop and the lanes the
//! loop's effects go to (capture, input, overlay, store, audio, transport).
//!
//! A host builds a call's [`session::SessionDeps`] (where the pictures come from, where input goes,
//! which overlay and store it keeps) and starts it with [`session::Session::start`]. The `skydive`
//! library and the Wifedive worker (`portos-skydive`) are the two hosts; neither is a dependency
//! of this crate, and it names no desktop module (`crates/skydive/tests/dependency_rule.rs`).
//!
//! The engine's own operating-system needs (the loop's timer, thread priority, the atomic file
//! replace) are in [`edge::platform`].

// Denied everywhere but `edge::platform`'s Win32 calls.
#![deny(unsafe_code)]
// The real desktop's lanes are Windows only. Elsewhere the crate builds for its portable parts and
// tests, and the Windows-only wiring leaves some helpers unused.
#![cfg_attr(not(windows), allow(dead_code, unused_imports, clippy::unused_self))]

pub mod clock;
pub mod edge;
pub mod latency;
pub mod perf;
pub mod recording;
pub mod rings;
pub mod run_loop;
pub mod session;
pub mod trace;
