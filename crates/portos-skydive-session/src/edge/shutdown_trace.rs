//! Test-only dispatch trace for one fake call at a time. The trace holds only event kinds and
//! observes the loop's input sink, so the post-loop release fallback cannot satisfy an assertion.

use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Mutex, PoisonError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    ReleaseAll,
    Clear,
    SessionClose,
}

/// Room for every dispatch one fake call records; a full trace drops later events (test only).
const TRACE_CAPACITY: usize = 8;

static ACTIVE: Mutex<Option<SyncSender<Dispatch>>> = Mutex::new(None);

/// A trace installed by a test that serializes its calls.
pub struct Trace(Receiver<Dispatch>);

impl Trace {
    #[must_use]
    pub fn start() -> Self {
        let (tx, rx) = sync_channel(TRACE_CAPACITY);
        *ACTIVE.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
        Self(rx)
    }

    #[must_use]
    pub fn finish(self) -> Vec<Dispatch> {
        self.0.try_iter().collect()
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        ACTIVE.lock().unwrap_or_else(PoisonError::into_inner).take();
    }
}

pub(crate) fn record(event: Dispatch) {
    if let Ok(active) = ACTIVE.try_lock()
        && let Some(tx) = active.as_ref()
    {
        let _ = tx.try_send(event);
    }
}
