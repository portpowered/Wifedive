//! The executor's one door to the operating system: [`InputSink`]. The real implementation is
//! `skydive-windows`' `SendInputSink`; [`crate::fake::FakeSink`] records events for tests.

use std::fmt;
use std::time::Duration;

/// The key the executor presses (a virtual-key code and whether it is extended): named here so a
/// sink outside the engine needs no Windows crate for it.
pub use portos_desktop_contract::keys::Key;

use crate::command::Button;
use crate::coords::ScreenPx;
use crate::timing::InputTimes;

/// Runs one executor step (`step`) and returns how long each of its system calls took. A sink
/// whose calls can be timed one by one supplies it ([`InputSink::step_timer`]).
pub type StepTimer = fn(step: &mut dyn FnMut()) -> InputTimes;

/// A wheel axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Vertical,
    Horizontal,
}

/// How a layout-aware character key is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyPhase {
    /// Down then up, with the modifiers its layout position needs.
    Tap,
    /// The modifiers and the key down, and left down.
    Down,
    /// The key and its modifiers up.
    Up,
}

/// The system refused the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinkError(pub String);

impl fmt::Display for SinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SinkError {}

/// Input primitives. Each call is one `SendInput` batch (or the fake's one record); the executor
/// checks the input epoch between calls, never inside one.
pub trait InputSink: Send + 'static {
    /// Where the pointer is now, in virtual-desktop pixels.
    fn cursor(&mut self) -> Option<ScreenPx>;
    /// Moves the pointer to a pixel (absolute).
    fn move_to(&mut self, p: ScreenPx) -> Result<(), SinkError>;
    fn button(&mut self, button: Button, down: bool) -> Result<(), SinkError>;
    /// Scrolls by wheel units (120 is one notch). Vertical: positive is up. Horizontal: positive
    /// is right.
    fn wheel(&mut self, axis: Axis, delta: i32) -> Result<(), SinkError>;
    /// A Windows key down or up.
    fn key(&mut self, key: Key, down: bool) -> Result<(), SinkError>;
    /// A character through the keyboard layout (`VkKeyScanExW`), as a Unicode packet when the
    /// layout has no key for it.
    fn char_key(&mut self, ch: char, phase: KeyPhase) -> Result<(), SinkError>;
    /// Types text (no line breaks): each character as its key on the foreground layout, as a Unicode
    /// packet only if the layout has none, paced to the speed the window reads it.
    fn text(&mut self, text: &str) -> Result<(), SinkError>;
    /// Waits between steps (the pace of a drag or a scroll). The fake does not wait.
    fn pause(&mut self, d: Duration);

    /// What times this sink's system calls one by one (the Windows sink records each `SendInput`
    /// call); without one the executor times each step as a single call.
    fn step_timer(&self) -> Option<StepTimer> {
        None
    }

    /// Disk persistence performed since the previous input primitive.
    fn take_ledger_time(&mut self) -> Duration {
        Duration::ZERO
    }
}
