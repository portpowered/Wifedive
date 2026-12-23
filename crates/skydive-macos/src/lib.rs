//! Skydive's macOS add-on: one display, captured with ScreenCaptureKit, as a surface the model
//! sees. The facade (`skydive`) has no macOS code; a host that wants the screen pulls this in for
//! macOS only:
//!
//! ```toml
//! [target.'cfg(target_os = "macos")'.dependencies]
//! skydive-macos = { path = "../skydive-macos" }
//! ```
//!
//! ```no_run
//! # #[cfg(target_os = "macos")] fn main() -> Result<(), Box<dyn std::error::Error>> {
//! if !skydive_macos::screen_recording_granted() {
//!     // Only when the person asked to share the screen: macOS shows its prompt once.
//!     let _ = skydive_macos::request_screen_recording();
//! }
//! let desktop = skydive_macos::desktop(skydive::Size::new(1920, 1080))?; // the main display
//! let config = skydive::Config::builder().surface(desktop.surface).input(ViewOnly).build()?;
//! let report = skydive::run(&skydive::Stop::new(), config)?;
//! drop(desktop.capture); // stops capturing
//! # Ok(()) }
//! # #[cfg(target_os = "macos")] struct ViewOnly;
//! # #[cfg(target_os = "macos")] impl skydive::InputSink for ViewOnly {
//! #     fn pointer(&mut self, _: u32, _: u32) -> Result<(), skydive::InputError> { no() }
//! #     fn button(&mut self, _: skydive::Button, _: bool) -> Result<(), skydive::InputError> { no() }
//! #     fn wheel(&mut self, _: i32, _: i32) -> Result<(), skydive::InputError> { no() }
//! #     fn key(&mut self, _: skydive::Key, _: bool) -> Result<(), skydive::InputError> { no() }
//! #     fn text(&mut self, _: &str) -> Result<(), skydive::InputError> { no() }
//! # }
//! # #[cfg(target_os = "macos")] fn no() -> Result<(), skydive::InputError> { Err(skydive::InputError("view only".into())) }
//! # #[cfg(not(target_os = "macos"))] fn main() {}
//! ```
//!
//! - **Permission.** Capture needs Screen Recording. Every call checks it first
//!   (`CGPreflightScreenCaptureAccess`) and fails with [`CaptureError::NotGranted`], which names the
//!   app and the System Settings pane, rather than letting ScreenCaptureKit prompt by itself.
//!   [`request_screen_recording`] prompts, and only the host calls it. A revoked grant stops the
//!   stream; [`Capture::stopped`] says why.
//! - **Capture.** One display ([`desktop`] for the main one, [`desktop_on`] for one of
//!   [`displays`]), BGRA, scaled by ScreenCaptureKit to the size the model is sent, at most 10
//!   pictures a second and none while nothing changes. This process's own windows are left out.
//!   Without the `skydive` feature, [`Capture::start`] hands each picture to a callback instead.
//! - **No input.** There is no input sink here yet: give the config your own (for a view-only
//!   call, one that refuses every step, as `ViewOnly` above). Input is the next change, and it
//!   must gate on the grant and interruption checks before any event is sent: Accessibility granted and still held, the owner's activity watched so a physical
//!   takeover interrupts the sequence, held keys and buttons released on denial, lock, sleep,
//!   display loss and exit, and resuming only on fresh approval
//!   (`docs/skydive-platform-plan.md`, "Bring full Wifedive to macOS"). Policy stays in the plugin
//!   engine; this crate only reports what it sees and does what it is told.
//!
//! Off macOS the crate builds, and every call fails with [`CaptureError::Unsupported`].

mod capture;
mod error;
mod frame;

#[cfg(feature = "skydive")]
mod desktop;
#[cfg(feature = "skydive")]
pub mod selftest;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod sck;
#[cfg(target_os = "macos")]
use sck as imp;

#[cfg(not(target_os = "macos"))]
mod stub;
#[cfg(not(target_os = "macos"))]
use stub as imp;

pub use capture::{CAPTURE_EVERY, Capture, Display, displays, request_screen_recording, screen_recording_granted};
#[cfg(feature = "skydive")]
pub use desktop::{Desktop, desktop, desktop_on};
pub use error::CaptureError;
pub use frame::{BgraFrame, bgra_len, surface_size};
