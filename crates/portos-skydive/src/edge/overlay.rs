//! Annotation effects are completed by the overlay, or refused if the call has no window.

use portos_skydive_input::edge::CoordEpoch;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};

use portos_skydive_core::input::InputKind;
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::wire::types::ResultCode;

use portos_skydive_transport::profile::Size;

use super::{EffectSink, LoopClock, Refused};
use crate::rings::InRing;

mod fake;
pub use fake::{FakeOverlay, Recorded};
mod lane;
mod paint;
mod queue;

pub use lane::{OverlayThread, Revocation};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{WindowsOverlay, open_window};

const FAIL: ResultCode = ResultCode::ExecutionFailed;

/// A call's overlay, started as the call starts (`SessionDeps::overlay`). Implemented by
/// [`FakeOverlay`] (an offscreen surface for calls with synthetic media) and by
/// [`OverlayThread`] itself: the desktop's deps open the native window, bound to the display
/// grant, before the call.
pub trait OverlayStart: Send {
    /// The overlay's thread, its surface the size of `screen`.
    ///
    /// # Errors
    /// The surface or its thread could not be made.
    fn start(self: Box<Self>, screen: Size) -> std::io::Result<OverlayThread>;
}

impl OverlayStart for OverlayThread {
    fn start(self: Box<Self>, _: Size) -> std::io::Result<OverlayThread> {
        Ok(*self)
    }
}

pub(crate) fn sink(lane: Option<&mut OverlayThread>, reports: InRing<InputKind>, time: Arc<dyn LoopClock>) -> Box<dyn EffectSink> {
    if let Some(lane) = lane {
        return lane.take_sink(reports, time);
    }

    Box::new(Unavailable)
}

pub(crate) fn revocation(lane: Option<&OverlayThread>) -> Option<Revocation> {
    lane.map(OverlayThread::revocation)
}

const BOX_CAPACITY: usize = 4;
type BoxMessage = (Option<String>, CoordEpoch);

/// The input thread is the only writer. On overflow discard older edits, never the
/// newest edit or hide. No lock is held across rasterization or desktop IO.
struct BoxQueue {
    tx: SyncSender<BoxMessage>,
    rx: Mutex<Receiver<BoxMessage>>,
}

impl BoxQueue {
    fn new() -> Self {
        let (tx, rx) = sync_channel(BOX_CAPACITY);
        Self { tx, rx: Mutex::new(rx) }
    }

    fn publish(&self, text: Option<&str>, epoch: CoordEpoch) {
        if let Err(TrySendError::Full(latest)) = self.tx.try_send((text.map(str::to_owned), epoch)) {
            let _ = self.latest();
            let _ = self.tx.try_send(latest);
        }
    }

    fn latest(&self) -> Option<BoxMessage> {
        self.rx.lock().unwrap_or_else(PoisonError::into_inner).try_iter().last()
    }
}

struct Unavailable;

impl EffectSink for Unavailable {
    fn send(&mut self, _: Emitted<'_>) -> Result<(), Refused> {
        Err(Refused::Unavailable)
    }
}

/// Keep the receiver paused until the router has filled the ordinary slots.
#[cfg(test)]
pub(crate) fn paused(reports: InRing<InputKind>, clock: Arc<dyn LoopClock>) -> std::io::Result<(Box<dyn EffectSink>, impl FnOnce())> {
    let (producer, consumer) = queue::channel()?;
    Ok((producer.sink(reports, clock), move || tests::verify_barriers(&consumer)))
}

// Offline tests use the same desktop watch and overlay thread as the worker.
#[cfg(test)]
mod tests;
