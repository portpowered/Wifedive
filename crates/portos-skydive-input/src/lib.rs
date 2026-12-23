//! Skydive input (windows plan §5.2, §5.3, §7.2, §8): the coordinate mapper (W9), the keymap
//! (W10), the executor (W11) and what the physical input monitor (W12) decides with, whose events
//! [`classify`] puts in the core's three guard scopes.
//!
//! All of it is plain Rust that compiles and is tested on every system: [`keymap`], [`coords`],
//! [`command`], [`executor`] (against a [`sink::InputSink`]) and [`fake`]. The Win32 side (the
//! real `SendInput` sink, the display list and the hooks) is the Windows desktop package's,
//! `skydive-windows` (platform plan P1 step 5).
//!
//! The edge types ([`edge`]) are named after the core spec and are wired to `portos-skydive-core`
//! in a later step; this crate does not depend on it.

pub mod chord;
pub mod classify;
pub mod command;
pub mod coords;
pub mod deadzone;
pub mod edge;
pub mod executor;
pub mod fake;
pub mod keymap;
pub mod sink;
pub mod spotlight;
pub mod timing;
