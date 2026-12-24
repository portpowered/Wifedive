//! When the device's microphone may be heard: not while its own speaker plays.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Whether the robot's microphone may reach the agent now.
pub struct MicGate {
    playing: Box<dyn Fn() -> bool + Send + Sync>,
    tail: Duration,
    /// The last time the robot was seen playing.
    last_playing: Mutex<Option<Instant>>,
}

impl MicGate {
    /// A gate shut while `playing()` holds and for `tail` after.
    pub fn new(playing: impl Fn() -> bool + Send + Sync + 'static, tail: Duration) -> MicGate {
        MicGate { playing: Box::new(playing), tail, last_playing: Mutex::new(None) }
    }

    /// Whether audio arriving at `now` passes.
    pub fn admit(&self, now: Instant) -> bool {
        let mut last = self.last_playing.lock().unwrap_or_else(PoisonError::into_inner);
        if (self.playing)() {
            *last = Some(now);
            return false;
        }
        last.is_none_or(|at| now.saturating_duration_since(at) >= self.tail)
    }
}
