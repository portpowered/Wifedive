//! Skydive's Linux add-on: the X11 desktop as a surface the model sees, and (opt-in) the XTEST
//! mouse and keyboard as its input. It is the Linux twin of `skydive-windows`; a host pulls it in
//! for Linux only:
//!
//! ```toml
//! [target.'cfg(target_os = "linux")'.dependencies]
//! skydive-linux = { path = "../skydive-linux" }                         # capture only
//! # skydive-linux = { path = "../skydive-linux", features = ["input"] } # and live input
//! ```
//!
//! ```no_run
//! # #[cfg(all(target_os = "linux", feature = "input"))] fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let stop = skydive::Stop::new();
//! let desktop = skydive_linux::desktop(skydive::Size::new(1920, 1080))?;
//! let input = desktop.input(stop.clone())?; // feature `input`: the real mouse and keyboard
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
//! Off Linux only the plain tables ([`keys`], [`x11_display`]) are built.

mod display;
pub mod keys;

pub use display::x11_display;

#[cfg(target_os = "linux")]
mod desktop;
#[cfg(all(target_os = "linux", feature = "input"))]
mod input;
#[cfg(target_os = "linux")]
mod screen;
#[cfg(target_os = "linux")]
mod shm;

#[cfg(target_os = "linux")]
pub use desktop::{Capture, Desktop, desktop};
#[cfg(all(target_os = "linux", feature = "input"))]
pub use input::DesktopInput;
#[cfg(target_os = "linux")]
pub use screen::Screen;
