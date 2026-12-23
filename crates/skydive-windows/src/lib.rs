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
//! - [`audio`]: the system's microphone and speaker (`skydive-sound`'s devices) as the engine's
//!   audio edge (`AudioStart`).
//! - [`edges`]: the low-level input hooks (`HookStart`), the session watch (`DesktopStart`) and the
//!   display grant's window probe (`WindowProbe`).
//! - [`hooks`]: the physical input monitor (W12) those hooks run: `WH_MOUSE_LL` and
//!   `WH_KEYBOARD_LL` on a thread of their own, classified by the input crate.
//! - [`SendInputSink`]: the executor's real input sink, and [`displays`], the monitors it maps onto.
//! - [`os`]: the Win32 reads the edges make (windows, displays, session notifications).
//! - [`selftest`]: the live checks `skydive test` runs on this desktop.
//!
//! Policy is not here: the display grant (`portos-computer-use`) and the engine decide; these only
//! report what they see and do what they are told.
//!
//! Off Windows only the plain arithmetic ([`place`]) is built.

// Denied everywhere but the modules that call Win32 themselves.
#![deny(unsafe_code)]

pub mod place;

#[cfg(windows)]
pub mod audio;
#[cfg(windows)]
pub mod capture;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
#[allow(unsafe_code)]
mod displays;
#[cfg(windows)]
pub mod edges;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod hooks;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod os;
#[cfg(windows)]
pub mod overlay;
#[cfg(windows)]
pub mod selftest;
#[cfg(windows)]
#[allow(unsafe_code)]
mod send_input;

#[cfg(windows)]
pub use desktop::{Capture, Desktop, DesktopInput, desktop};
#[cfg(windows)]
pub use displays::displays;
#[cfg(windows)]
pub use send_input::SendInputSink;
