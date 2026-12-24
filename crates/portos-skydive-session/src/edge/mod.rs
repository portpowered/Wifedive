//! The loop's edges: the clock it ticks on and the sinks its effects go to (wire plan, "Effects to
//! IO, IO to inputs"). Each edge converts between the core's types and its own in one file under
//! `edge/`; nothing else in the driver names both.
//!
//! Every method here is called on the loop thread and must not block (I16): a sink hands its effect
//! to a bounded ring with `try_send` or a latest-value cell, and says [`Refused`] when it cannot.

pub mod audio;
pub mod capture;
mod clock;
pub mod desktop;
pub mod grant;
pub mod hint;
pub mod hooks;
pub mod input;
pub mod job;
mod lane;
#[cfg(any(test, feature = "test-util"))]
mod manual_clock;
pub mod media;
pub mod overlay;
pub mod platform;
pub mod pool;
#[cfg(any(test, feature = "test-util"))]
pub mod shutdown_trace;
pub mod spotlight;
pub mod store;
pub mod transport;
pub mod ui;
#[cfg(any(test, feature = "test-util"))]
pub mod veto;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::SyncSender;
use std::thread::JoinHandle;

use portos_skydive_core::input::InputKind;
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_transport::profile::Size;
use portos_skydive_transport::transport::Outbound;

use crate::clock::SessionClock;
use crate::rings::InRing;
use input::ReleaseHandle;

pub use capture::{CaptureLane, Frame, FrameSource};
pub use clock::{LoopClock, OsClock};
pub use job::{Assemblies, ChunkDecoder, JobDeps, JobLane, JobSink, JobStats};
pub use lane::JoinError;
#[cfg(any(test, feature = "test-util"))]
pub use manual_clock::ManualClock;
pub use media::{InspectCell, InspectSink, MediaCounts, MediaLane, MediaStats, PictureChange, Pictures, PicturesLane};
pub use pool::{FramePool, PoolBusy, PoolFull};
pub use store::{MemStore, Store, StoreDeps, StoreLane, StoreSink, StoreStart, StoreStats};

/// A sink could not take an effect now: its ring is full or gone. The loop applies the ring's
/// "when full" rule (core spec 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    Unavailable,
    Overflow(portos_skydive_core::overflow::Overflow),
}

/// Where the loop sends one kind of effect. Called on the loop thread; never blocks.
pub trait EffectSink: Send {
    /// Takes `e`, copying whatever it borrows (`text`, `body`, the arena) before it returns.
    ///
    /// # Errors
    /// [`Refused`] when the ring behind the sink is full or closed.
    fn send(&mut self, e: Emitted<'_>) -> Result<(), Refused>;

    /// Dispatch cleanup before the transport receives session.close.
    fn end_overlay(&mut self) {}
    fn outside_points(&self) -> u32 {
        0
    }

    /// Work left from an earlier tick. The loop calls it once a tick, after the tick's effects, on
    /// the transport sink only: the one sink with such work (history frames behind a busy frame
    /// pool). The others keep this default. Never blocks.
    ///
    /// # Errors
    /// [`Refused`] as for [`Self::send`]; the loop applies the transport ring's rule.
    fn flush(&mut self) -> Result<(), Refused> {
        Ok(())
    }
}

/// Takes everything and keeps nothing for isolated loop tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct Discard;

impl EffectSink for Discard {
    fn send(&mut self, _e: Emitted<'_>) -> Result<(), Refused> {
        Ok(())
    }
}

/// One sink per destination (core spec 4.3, 7).
pub struct Sinks {
    /// Data-channel messages and history frames (`Wire`, `WireHistory`).
    pub transport: Box<dyn EffectSink>,
    /// `Execute`, `ReleaseAll`.
    pub executor: Box<dyn EffectSink>,
    /// `InspectCapture`.
    pub capture: Box<dyn EffectSink>,
    /// `Draw`, `ClearAnnotations`, `ShowReview`, `HideReview`.
    pub overlay: Box<dyn EffectSink>,
    /// `StorePut`, `Snapshot`.
    pub store: Box<dyn EffectSink>,
    /// `ChunkPut`, `ChunkDrop`, `ChunkRelease`.
    pub job: Box<dyn EffectSink>,
    /// `UiState`.
    pub ui: Box<dyn EffectSink>,
}

impl Sinks {
    /// Every sink [`Discard`].
    #[must_use]
    pub fn discard() -> Self {
        Self {
            transport: Box::new(Discard),
            executor: Box::new(Discard),
            capture: Box::new(Discard),
            overlay: Box::new(Discard),
            store: Box::new(Discard),
            job: Box::new(Discard),
            ui: Box::new(Discard),
        }
    }
}

/// What the pump tells the media lane: the transport is up (frames before that only fill the link),
/// and the server asked for a keyframe (PLI or FIR).
#[derive(Debug, Clone, Default)]
pub struct MediaSignals {
    pub connected: Arc<AtomicBool>,
    pub keyframe: Arc<AtomicBool>,
}

/// What a media lane gets when the session starts it (wire plan "Threads", start step 5).
pub struct MediaCtx {
    /// The per-call local recording tap.
    /// A clone of the link's outbound queue: `try_send` only, a full link drops the frame.
    pub link: SyncSender<Outbound>,
    /// Capture marks and `InspectSent` for the loop (the capture ring: 64, drop the oldest).
    pub marks: InRing<InputKind>,
    /// The session's one clock pair: a frame's STIME is the NTP time the core sees for its mark (I8).
    pub clock: SessionClock,
    /// The loop's clock (on `clock`): the lane paces and stamps on it, as the loop ticks on it.
    pub time: Arc<dyn LoopClock>,
    pub signals: MediaSignals,
    /// The loop's inspect request (`Effect::InspectCapture` through [`InspectSink`]).
    pub inspect: Arc<InspectCell>,
    /// What the lane counts, for the session's report.
    pub counts: Arc<MediaCounts>,
    /// Set when the session stops the lane (stop step 3).
    pub stop: Arc<AtomicBool>,
    /// Releases what the executor holds: the real lane does on a display change, before the loop
    /// hears of it (wire Task 18).
    pub release: ReleaseHandle,
}

/// A video lane the session can start: the synthetic lane ([`MediaLane::synthetic`], for calls to a
/// test server) or the real capture lane ([`CaptureLane`], wire Task 18).
pub trait MediaStart: Send {
    /// The picture sizes the lane sends, `(screen, inspect)`: the request body names them.
    fn sizes(&self) -> (Size, Size);

    /// Starts the lane on its own thread; it runs until `ctx.stop` is set.
    ///
    /// # Errors
    /// The OS could not start the thread.
    fn start(self: Box<Self>, ctx: MediaCtx) -> std::io::Result<JoinHandle<()>>;
}

/// What the UI bridge (plugin main: `say`, `end-call`) sends the loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiIn {
    /// Text the user typed or spoke, for `input.text.append`.
    Say { text: String, source: TextSource },
    /// End the call (`end-call`, the droid's End call, a screen lock).
    Stop,
    /// The user hung up.
    Hangup,
}

/// What one UI message is to the loop.
// A value that lives for one call on the loop's stack; boxing would allocate per input.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq)]
pub(crate) enum FromUi {
    Input(InputKind),
    /// For `Schedule::receive_user_text`.
    Text(String, TextSource),
}

pub(crate) fn from_ui(u: UiIn) -> FromUi {
    match u {
        UiIn::Say { text, source } => FromUi::Text(text, source),
        UiIn::Stop => FromUi::Input(InputKind::UserStop),
        UiIn::Hangup => FromUi::Input(InputKind::Hangup),
    }
}

/// Some platforms allocate the native mutex on first use. Force that cost into
/// lane startup before the session loop starts admitting messages.
fn prepared_mutex<T>(value: T) -> std::sync::Mutex<T> {
    let mutex = std::sync::Mutex::new(value);
    drop(mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    mutex
}
