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
//! Off Windows only the plain arithmetic ([`place`]) is built.

pub mod place;

#[cfg(windows)]
mod desktop;

#[cfg(windows)]
pub use desktop::{Capture, Desktop, DesktopInput, desktop};
