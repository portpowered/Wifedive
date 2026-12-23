//! Skydive's Linux add-on: the X11 desktop as a surface the model sees, and (opt-in) the XTEST
//! mouse and keyboard as its input. It is the Linux twin of `skydive-windows`; the X11 work itself
//! is in `portos-linux-desktop`, and this crate adapts it to Skydive's surface and input sink. A host
//! pulls it in for Linux only:
//!
//! ```toml
//! [target.'cfg(target_os = "linux")'.dependencies]
//! skydive-linux = { path = "../skydive-linux" }                         # capture only
//! # skydive-linux = { path = "../skydive-linux", features = ["input"] } # and live input
//! ```
//!
//! ```no_run
//! # #[cfg(all(target_os = "linux", feature = "input"))] fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use skydive_linux::DisplaySelection;
//! let stop = skydive::Stop::new();
//! let session = skydive_linux::session::resolve()?; // the interactive login's X display
//! let desktop = skydive_linux::desktop_on(&session, skydive::Size::new(1920, 1080))?;
//! // Feature `input`: the real mouse and keyboard, inside the granted monitor, yielding to the person.
//! let input = desktop.guarded_input(DisplaySelection::Primary, stop.clone())?;
//! let config = skydive::Config::builder().surface(desktop.surface).input(input).build()?;
//! let report = skydive::run(&stop, config)?;
//! drop(desktop.capture);
//! # Ok(()) }
//! # #[cfg(not(all(target_os = "linux", feature = "input")))] fn main() {}
//! ```
//!
//! **X11 only for now:** Xorg, Xwayland (a Wayland session that sets `DISPLAY`) and Xvfb. A pure
//! Wayland session is refused with [`std::io::ErrorKind::Unsupported`]; capture through the desktop
//! portal and `PipeWire` comes next.
//!
//! `selftest` holds the live checks `skydive test` runs on this desktop.
//!
//! Off Linux nothing is built.

#[cfg(target_os = "linux")]
mod desktop;
#[cfg(all(target_os = "linux", feature = "input"))]
mod guarded;
#[cfg(all(target_os = "linux", feature = "input"))]
mod input;
#[cfg(target_os = "linux")]
pub mod selftest;

#[cfg(target_os = "linux")]
pub use desktop::{Capture, Desktop, desktop, desktop_on, monitors};
#[cfg(all(target_os = "linux", feature = "input"))]
pub use guarded::{GuardedInput, Revoke};
#[cfg(all(target_os = "linux", feature = "input"))]
pub use input::DesktopInput;
#[cfg(all(target_os = "linux", feature = "input"))]
pub use portos_computer_use::DisplaySelection;
#[cfg(target_os = "linux")]
pub use portos_linux_desktop::{X11Session, session, x11_display};
