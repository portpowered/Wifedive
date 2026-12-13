//! Safe wrappers over the Win32 calls the native computer-use backend
//! needs (computer-use contract §5, Windows): top-level windows and the
//! executables behind them, capturing a window or the whole display,
//! synthesized mouse and keyboard input, and bringing a window to the front.
//! Also the memory of a process's descendants, which the agent's avatar
//! window reads to watch its webview's renderer.
//!
//! Policy is not here: which applications and windows may be used, whether
//! an observation is still current, and the coordinates' bounds are checked
//! by the computer-use plugin before it calls these. This crate does what
//! it is told and reports what it sees.
//!
//! `unsafe` is allowed only in the `windows` module, where each block makes
//! one call or pointer access and says why it is sound. On other systems
//! only [`keys`] is built.

pub mod keys;

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;

#[cfg(windows)]
pub use windows::*;
