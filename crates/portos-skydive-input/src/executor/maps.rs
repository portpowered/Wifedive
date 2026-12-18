//! How the executor is configured and where its coordinate mappers come from.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use crate::coords::{Mapper, ScreenPx};
use crate::edge::{CoordEpoch, SpotlightError};

/// What a relative `move` is measured in. The reference scales context pixels by screen over
/// context; the plan lists desktop points as "to determine" (windows plan §7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelativeMode {
    /// Picture pixels of the epoch's frame (as the reference reads them).
    Picture,
    /// Desktop points times the display's scale factor.
    DesktopPoints,
}

/// Pacing and calibration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Config {
    pub relative: RelativeMode,
    /// Wheel units per scroll pixel ([`WHEEL_PER_PX`] by default).
    pub wheel_per_px: f64,
    /// The pause between steps of a drag or a long scroll.
    pub step: Duration,
    /// A move with a button down goes in steps of at most this many screen pixels.
    pub drag_step_px: f64,
    /// At most this many characters per `SendInput` batch of text.
    pub text_chunk: usize,
    /// At most this many wheel units per step.
    pub wheel_chunk: i32,
    /// How often an idle executor looks at the epoch to release what is held.
    pub idle_poll: Duration,
}

/// Wheel units per pixel of a `computer.scroll` (`dy` and `dx` are pixels, positive up and right;
/// 120 units is one notch). The goldens' scrolls are all `dy` -120, so 1.0 turns each into one
/// notch down.
///
/// **Status: provisional until the owner's G3 run (Task 38).** `live_g3_scroll_probe`
/// (`crates/portos-skydive/tests/g3_calibrate.rs`) prints the browser's pixels per wheel unit on
/// this display, and `live_g3_scroll_model` compares the model's `dy` with the pixels the page
/// moved and prints the value to set here. Its date and result go in this comment.
pub const WHEEL_PER_PX: f64 = 1.0;
/// The pause between steps of a drag or a long scroll by default.
pub const DEFAULT_STEP: Duration = Duration::from_millis(8);
/// A drag's longest step by default, in screen pixels.
const DRAG_STEP_PX: f64 = 24.0;
/// Characters per `SendInput` batch of text.
const TEXT_CHUNK: usize = 16;
/// Wheel units per step: three notches of 120.
const WHEEL_CHUNK: i32 = 360;
/// How often an idle executor looks at the epoch.
const IDLE_POLL: Duration = Duration::from_millis(20);
/// Coordinate epochs kept behind the newest: older commands no longer map.
const EPOCHS_KEPT: u64 = 8;

impl Default for Config {
    fn default() -> Self {
        Self {
            relative: RelativeMode::Picture,
            wheel_per_px: WHEEL_PER_PX,
            step: DEFAULT_STEP,
            drag_step_px: DRAG_STEP_PX,
            text_chunk: TEXT_CHUNK,
            wheel_chunk: WHEEL_CHUNK,
            idle_poll: IDLE_POLL,
        }
    }
}

/// Where the executor finds the transform of a coordinate epoch, and whom it asks whether a step
/// may go ahead.
///
/// This crate has no policy: both questions answer yes unless the source says otherwise. The
/// driver wraps its maps in one that asks its display grant (the computer-use engine's), so the
/// executor never decides what is off limits; it only asks before each step and fails the command
/// with the reason it gets back (a `&'static str` such as `"OUTSIDE_GRANT"`).
pub trait MapSource: Send + Sync + 'static {
    fn mapper(&self, epoch: CoordEpoch) -> Option<Mapper>;

    /// Resolve an app on this desktop, checking permission again after any slow lookup.
    /// A synthetic desktop has no windows or installed apps by default.
    fn spotlight(&self, _query: &str, _permitted: &dyn Fn() -> bool) -> Result<(), SpotlightError> {
        Err(SpotlightError::missing())
    }

    /// Whether a pointer step may act at `at`: a move's target (each step of a drag), or the
    /// pointer where a button goes down or the wheel turns. Releases are never asked about. It may
    /// block the executor's thread (a paused call waits here); the executor checks its input epoch
    /// before and after, so real input or a release interrupts the step.
    ///
    /// # Errors
    /// The reason the step is refused; the command fails with it and sends nothing more.
    fn allow_pointer(&self, _at: ScreenPx) -> Result<(), &'static str> {
        Ok(())
    }

    /// Whether a key step (a key or character down, a chunk of text) may go to the window that
    /// would receive it. Releases are never asked about.
    ///
    /// # Errors
    /// The reason the step is refused, as for [`Self::allow_pointer`].
    fn allow_keys(&self) -> Result<(), &'static str> {
        Ok(())
    }
}

/// One transform for every epoch.
#[derive(Debug, Clone, Copy)]
pub struct FixedMap(pub Mapper);

impl MapSource for FixedMap {
    fn mapper(&self, _epoch: CoordEpoch) -> Option<Mapper> {
        Some(self.0)
    }
}

/// Transforms by epoch, written by the capture side when it starts a new epoch.
#[derive(Debug, Default)]
pub struct EpochMaps(Mutex<Transforms>);

#[derive(Debug, Default)]
struct Transforms {
    maps: HashMap<u64, Mapper>,
    current: Option<u64>,
    retired_before: u64,
}

impl EpochMaps {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The current epoch and its transform, which may be missing after a display change.
    #[must_use]
    pub fn current(&self) -> Option<(CoordEpoch, Option<Mapper>)> {
        let state = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let epoch = state.current?;
        Some((CoordEpoch(epoch), state.maps.get(&epoch).copied()))
    }

    /// Commits an already-presented result while its epoch is current. The callback must not
    /// block or do desktop work: capture needs this lock to retire the epoch.
    pub fn with_current<R>(&self, epoch: CoordEpoch, commit: impl FnOnce() -> R) -> Option<R> {
        let state = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (state.current == Some(epoch.0) && state.maps.contains_key(&epoch.0)).then(commit)
    }

    /// Registers the transform under its own media epoch (`mapper.epoch()`), so the key cannot
    /// disagree with the letterboxes. A [`CoordEpoch`] is that media `Epoch` widened to `u64`: the
    /// capture side stamps frames with the `Epoch`, the model's command carries it back as the
    /// `CoordEpoch`. Forgets epochs more than 8 older.
    pub fn set(&self, mapper: Mapper) {
        let epoch = u64::from(mapper.epoch().0);
        let mut state = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if epoch < state.retired_before {
            return;
        }
        state.current = state.current.max(Some(epoch));
        state.maps.retain(|e, _| e.saturating_add(EPOCHS_KEPT) > epoch);
        state.maps.insert(epoch, mapper);
    }

    /// Forgets every epoch older than `epoch`: the display they described has gone, so a command
    /// still naming one fails with `UnknownEpoch` instead of landing on the new display through
    /// the old transform (I4). The capture side calls it as it announces a new display.
    pub fn retire_before(&self, epoch: CoordEpoch) {
        let mut state = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.current = state.current.max(Some(epoch.0));
        state.retired_before = state.retired_before.max(epoch.0);
        let boundary = state.retired_before;
        state.maps.retain(|e, _| *e >= boundary);
    }
}

impl MapSource for EpochMaps {
    fn mapper(&self, epoch: CoordEpoch) -> Option<Mapper> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).maps.get(&epoch.0).copied()
    }
}
