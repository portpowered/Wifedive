//! The Linux desktop for Port OS and Skydive: the Linux twin of `portos-windows-desktop`. It reports
//! what it sees and does what it is told; policy (sessions, the display grant, takeover) is in the
//! computer-use engine.
//!
//! - [`session`]: which X11 display the interactive login has (`DISPLAY` and `XAUTHORITY`, from
//!   this process's environment or from the login itself), or why there is none (F13).
//! - `Screen`: the root window (every monitor) as BGRX pixels, through MIT-SHM or `GetImage`.
//! - `Observer`: top-level windows, the window under a point, the window that gets keys, focus
//!   and the monitors (`RandR`).
//! - `Injector`: the real mouse and keyboard through XTEST.
//! - `ActivityMonitor`: the person's own keyboard and mouse, through `XInput2` raw events, told
//!   apart from XTEST input (ours or any other program's).
//!
//! **X11 only:** Xorg, Xwayland (a Wayland session that sets `DISPLAY`) and Xvfb. Pure Wayland is
//! refused ([`session::SessionErrorKind::Wayland`]). Off Linux only the plain tables and the session
//! resolver's rules ([`display`], [`keys`], [`session`], [`xauth`]) are built.

pub mod display;
pub mod keys;
pub mod session;
pub mod xauth;

pub use display::x11_display;
pub use session::{SessionError, SessionErrorKind, X11Session};

#[cfg(target_os = "linux")]
mod activity;
#[cfg(target_os = "linux")]
mod conn;
#[cfg(all(target_os = "linux", feature = "test-util"))]
pub mod fixture;
#[cfg(target_os = "linux")]
mod screen;
#[cfg(target_os = "linux")]
mod shm;
#[cfg(target_os = "linux")]
mod windows;
#[cfg(target_os = "linux")]
mod xtest;

#[cfg(target_os = "linux")]
pub use activity::{ActivityMonitor, Physical};
#[cfg(target_os = "linux")]
pub use conn::connect;
#[cfg(target_os = "linux")]
pub use screen::{Image, Screen};
#[cfg(target_os = "linux")]
pub use windows::{Monitor, Observer, Rect, TopWindow};
#[cfg(target_os = "linux")]
pub use xtest::Injector;
