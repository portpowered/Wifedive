//! The small edge types between this crate and the core (core spec §2.3, §4.3, §7). They are
//! defined here, named after the spec, and wired to `portos-skydive-core` in a later step.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, Thread};
use std::time::Instant;

use crate::command::Command;
use crate::coords::OutOfBounds;
use crate::keymap::{KeyError, Modifiers};

/// The input epoch of the reflex path: an atomic counter the physical input monitor bumps on
/// every real input event, and the executor reads before every `SendInput` step. A command is
/// stamped with the epoch when it is dispatched; if the counter has moved since, real input has
/// happened and the command stops.
#[derive(Debug, Clone, Default)]
pub struct InputEpoch(Arc<InputState>);

#[derive(Debug, Default)]
struct InputState {
    value: AtomicU64,
    executor: OnceLock<Thread>,
}

impl InputEpoch {
    /// High bit of the epoch, reserved while resolving a session control.
    const BLOCK: u64 = 1 << (u64::BITS - 1);

    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn get(&self) -> u64 {
        self.0.value.load(Ordering::Acquire) & !Self::BLOCK
    }

    /// Pause injection on a possible control without invalidating a dispatched step (the hooks
    /// call it as a shortcut key goes down and up).
    pub fn chord(&self, held: bool) {
        if held {
            self.0.value.fetch_or(Self::BLOCK, Ordering::AcqRel);
        } else if self.0.value.fetch_and(!Self::BLOCK, Ordering::AcqRel) & Self::BLOCK != 0 {
            self.wake_executor();
        }
    }

    #[must_use]
    pub fn permits(&self, base: u64) -> bool {
        self.0.value.load(Ordering::Acquire) == base
    }

    /// The single input executor waits here. Unpark retains a wake that races park,
    /// and the hook never waits for the executor.
    pub(crate) fn await_permission(&self, base: u64) -> bool {
        let paused = base | Self::BLOCK;
        let current = self.0.value.load(Ordering::Acquire);
        if current != paused {
            return current == base;
        }
        self.0.executor.get_or_init(thread::current);
        loop {
            let current = self.0.value.load(Ordering::Acquire);
            if current != paused {
                return current == base;
            }
            thread::park();
        }
    }

    fn wake_executor(&self) {
        if let Some(thread) = self.0.executor.get() {
            thread.unpark();
        }
    }

    /// Records that input happened (or that the executor must stop).
    pub fn bump(&self) {
        if self.0.value.fetch_add(1, Ordering::AcqRel) & Self::BLOCK != 0 {
            self.wake_executor();
        }
    }
}

/// The coordinate epoch of the frame a command was decided from: which display rectangle and so
/// which letterbox transform maps its points. Not the same thing as [`InputEpoch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CoordEpoch(pub u64);

/// `Execute { id, cmd, epoch }` (core spec §4.3), plus the input epoch the loop read when it
/// dispatched.
#[derive(Debug, Clone, PartialEq)]
pub struct Execute {
    pub id: String,
    pub cmd: Command,
    /// The display epoch of the frame the model looked at.
    pub epoch: CoordEpoch,
    /// The [`InputEpoch`] at dispatch; the command is `Interrupted` if it has moved by the time
    /// the executor starts or at any later step.
    pub input_epoch: u64,
}

/// The class of a real input event (core spec §5.2; [`crate::classify`] says which is which).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Mouse movement with no button held.
    Pointer,
    /// Key down and key up, modifier keys included.
    Keyboard,
    /// Mouse buttons, drags, the wheel and gestures.
    All,
}

/// What a real input event did: a key or button edge, or anything else (`Motion`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Motion,
    Down,
    Up,
}

/// Real (not injected) input, as the hook thread reports it (core spec §2.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysicalInput {
    pub scope: Scope,
    pub kind: Kind,
    pub at: Instant,
}

/// The safe fields of a Spotlight RPC failure. A backend message may contain the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpotlightError {
    pub kind: String,
    pub reason: String,
}

impl SpotlightError {
    #[must_use]
    pub fn missing() -> Self {
        Self { kind: "NOT_FOUND".into(), reason: "UNKNOWN_APPLICATION".into() }
    }
}

/// Why a command failed.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// A point is outside the picture, so not on the display. Nothing was sent.
    OutOfBounds(OutOfBounds),
    /// No coordinate transform for the command's epoch.
    UnknownEpoch(CoordEpoch),
    /// The key or hotkey has no Windows chord (`fn`, force quit, an unknown name).
    Key(KeyError),
    /// A hotkey while keys or buttons are held (the reference's rule: `release` first).
    HeldInput,
    /// Windows refused the input (a secure desktop, or another program holding input).
    Sink(String),
    /// The step was refused before anything was sent ([`crate::executor::MapSource::allow_pointer`],
    /// `allow_keys`): the target is off limits, for this reason (`"OUTSIDE_GRANT"`, `"OWN_WINDOW"`, ...).
    Refused(&'static str),
    /// Enter could not focus or open the requested application.
    Spotlight(SpotlightError),
}

/// How a command ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Succeeded,
    /// Real input happened (or the executor was stopped); everything held was released.
    Interrupted,
    Failed(Failure),
}

impl Outcome {
    /// The wire `(status, reason)` of the result.
    #[must_use]
    pub fn wire(&self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Succeeded => ("succeeded", None),
            Self::Interrupted => ("interrupted", Some("user_input")),
            // A point outside the picture is the command's fault, not the executor's.
            Self::Failed(Failure::OutOfBounds(_)) => ("failed", Some("invalid_command")),
            Self::Failed(_) => ("failed", Some("execution_failed")),
        }
    }
}

/// What the executor tells the loop when a command ends (the spec's `ExecReport`).
#[derive(Debug, Clone, PartialEq)]
pub struct ExecReport {
    pub id: String,
    pub command: Command,
    pub outcome: Outcome,
    /// When the executor began the command (a QPC-backed `Instant` on Windows).
    pub started: Instant,
    pub finished: Instant,
    pub timing: crate::timing::StepTimes,
    /// The Mac modifiers held after the command (`Commands.held`).
    pub held: Modifiers,
}
