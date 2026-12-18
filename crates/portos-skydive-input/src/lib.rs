//! Skydive input on Windows (windows plan §5.2, §5.3, §7.2, §8): the coordinate mapper (W9), the
//! keymap (W10), the executor (W11) and the physical input monitor (W12), whose events
//! [`classify`] puts in the core's three guard scopes.
//!
//! Everything but the Win32 calls is plain Rust that compiles and is tested on every system:
//! [`keymap`], [`coords`], [`command`], [`executor`] (against a [`sink::InputSink`]) and
//! [`fake`]. The real `SendInput` sink, the display list and the hooks are `#[cfg(windows)]`
//! modules; `unsafe` is allowed only there, each block with a `// SAFETY:` comment.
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

#[cfg(windows)]
#[allow(unsafe_code)]
mod displays;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod monitor;
#[cfg(windows)]
#[allow(unsafe_code)]
mod sendinput;

#[cfg(windows)]
pub use displays::displays;
#[cfg(windows)]
pub use monitor::{Monitor, MonitorStats};
#[cfg(windows)]
pub use sendinput::SendInputSink;
