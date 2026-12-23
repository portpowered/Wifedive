//! Skydive's Windows add-on: the desktop as a surface the model sees, and the real mouse and
//! keyboard as its input. The facade (`skydive`) has no direct dependency on the Win32 crate (it
//! still reaches its portable key table through the engine until the engine carve) and builds on
//! every OS; a host that wants the desktop pulls this in for Windows only:
//!
//! ```toml
//! [target.'cfg(windows)'.dependencies]
//! skydive-windows = { path = "../skydive-windows" }
//! ```
//!
//! ```no_run
//! # #[cfg(windows)] fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let desktop = skydive_windows::desktop(skydive::Size::new(1920, 1080))?;
//! let config = skydive::Config::builder().surface(desktop.surface).input(desktop.input).build()?;
//! let report = skydive::run(&skydive::Stop::new(), config)?;
//! drop(desktop.capture);
//! # Ok(()) }
//! # #[cfg(not(windows))] fn main() {}
//! ```
//!
//! It is also the Windows desktop package of the session engine (`portos-skydive-session`): the
//! engine defines its edges as traits and this crate implements them on this computer, for the
//! Wifedive worker (`portos-skydive`) to wire into a call:
//!
//! - [`capture`]: the capture lane on the screen (the media crate's `MediaPipeline` as the lane's
//!   `FrameSource`) and where the droid's avatar windows are, for the engine's `AvatarWatch`.
//! - [`overlay`]: the layered window the engine's overlay thread paints on.
//! - [`edges`]: the low-level input hooks (`HookStart`), the session watch (`DesktopStart`) and the
//!   display grant's window probe (`WindowProbe`).
//! - [`os`]: the Win32 reads those make (windows, displays, session notifications).
//!
//! Policy is not here: the display grant (`portos-computer-use`) and the engine decide; these only
//! report what they see and do what they are told.
//!
//! Off Windows only the plain arithmetic ([`place`]) is built.

// Denied everywhere but `os`, the module that calls Win32 itself.
#![deny(unsafe_code)]

pub mod place;

#[cfg(windows)]
pub mod capture;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
pub mod edges;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod os;
#[cfg(windows)]
pub mod overlay;

#[cfg(windows)]
pub use desktop::{Capture, Desktop, DesktopInput, desktop};
