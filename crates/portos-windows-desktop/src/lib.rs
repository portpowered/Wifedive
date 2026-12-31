//! Safe wrappers over the Win32 calls the native computer-use backend
//! needs (computer-use contract §5, Windows): top-level windows and the
//! executables behind them, capturing a window or the whole display,
//! synthesized mouse and keyboard input, and bringing a window to the front.
//! Also the memory of a process's descendants, which the agent's avatar
//! window reads to watch its webview's renderer, and who has the keyboard
//! (the foreground window as it changes, handing the keyboard back), which
//! that window reads to never keep it. And a job object ([`ChildJob`])
//! whose processes end with the process that holds it, and ending a process
//! with everything it started ([`end_tree`]).
//!
//! Policy is not here: which applications and windows may be used, whether
//! an observation is still current, and the coordinates' bounds are checked
//! by the computer-use plugin before it calls these. This crate does what
//! it is told and reports what it sees.
//!
//! It also reads the Start menu's application list and opens its entries
//! ([`start_apps`]), through the shell's COM interfaces.
//!
//! `unsafe` is allowed only in the `windows`, `layered` and `start_apps` modules, where each block makes
//! one call or pointer access and says why it is sound. On other systems
//! nothing is built but the re-exported [`keys`], which live in `portos-desktop-contract`.

pub use portos_desktop_contract::keys;

#[cfg(any(windows, test))]
mod input_batch;
#[cfg(windows)]
pub use input_batch::TypingState;

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;

#[cfg(windows)]
#[allow(unsafe_code)]
mod start_apps;

#[cfg(windows)]
pub mod input_timing;

#[cfg(windows)]
#[allow(unsafe_code)]
mod layered;

#[cfg(windows)]
pub use layered::{LayeredButton, LayeredWindow, cursor_position};

#[cfg(windows)]
#[allow(unsafe_code)]
mod os_build;

#[cfg(windows)]
pub use os_build::os_build;
#[cfg(windows)]
pub use start_apps::{StartApp, launch_start_app, manifest_executable, start_apps};
#[cfg(windows)]
pub use windows::*;
