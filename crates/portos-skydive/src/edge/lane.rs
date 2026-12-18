//! What the job and store lanes share: sending an answer to the loop's ring, and joining a lane's
//! thread within a deadline.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError, TrySendError};
use std::thread::JoinHandle;
use std::time::Duration;

use portos_skydive_core::input::InputKind;
use portos_skydive_core::overflow::{Overflow, OverflowSource};

use super::Refused;
use crate::rings::{InRing, SendError};

/// How long a lane thread waits before looking again at a full ring.
const RETRY: Duration = Duration::from_millis(1);

/// Sends `kind` to the loop's ring, waiting for room while the ring is full: a lane's answer is
/// never dropped (the core waits for it). Runs on a lane thread, never on the loop. Only a send
/// that finds room and still loses a race counts as a refusal, so a wait is not counted over and
/// over. `false` when the loop is gone, which is when nothing needs the answer any more.
pub(super) fn deliver(ring: &InRing<InputKind>, mut kind: InputKind) -> bool {
    loop {
        if ring.is_disconnected() {
            return false;
        }
        if !ring.has_room() {
            std::thread::sleep(RETRY);
            continue;
        }
        match ring.send(kind) {
            Ok(()) => return true,
            Err(SendError::Disconnected(_)) => return false,
            Err(SendError::Full(k)) => kind = k,
        }
    }
}

/// `try_send` for a sink on the loop thread: a full or closed queue is [`Refused`].
pub(super) fn offer<T>(tx: &SyncSender<T>, cmd: T, source: OverflowSource, capacity: usize) -> Result<(), Refused> {
    match tx.try_send(cmd) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(_)) => Err(Refused::Overflow(Overflow::full(source, capacity))),
        Err(TrySendError::Disconnected(_)) => Err(Refused::Unavailable),
    }
}

/// A returned slot frees one in-flight position. Empty means every slot is in use.
pub(super) fn take_slot(rx: &Receiver<u32>, source: OverflowSource, capacity: usize) -> Result<u32, Refused> {
    match rx.try_recv() {
        Ok(slot) => Ok(slot),
        Err(TryRecvError::Empty) => Err(Refused::Overflow(Overflow::full(source, capacity))),
        Err(TryRecvError::Disconnected) => Err(Refused::Unavailable),
    }
}

/// A lane thread did not end in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinError {
    /// It was still running at the deadline (a sink is still alive, or it is stuck); it is left
    /// running.
    Timeout,
    /// It panicked.
    Panicked,
}

/// A lane thread and the signal that it has ended.
pub(super) struct Spawned<T> {
    pub thread: JoinHandle<T>,
    exit: Receiver<()>,
}

/// Starts thread `name`; `f` gets the sender whose drop is the exit signal (keep it until `f`
/// returns).
pub(super) fn spawn<T: Send + 'static>(name: &str, f: impl FnOnce(Sender<()>) -> T + Send + 'static) -> std::io::Result<Spawned<T>> {
    let (tx, exit) = std::sync::mpsc::channel();
    let thread = std::thread::Builder::new().name(name.into()).spawn(move || f(tx))?;
    Ok(Spawned { thread, exit })
}

impl<T> Spawned<T> {
    /// Waits for the thread to end, at most `within` (blocking, no polling), then joins it.
    pub(super) fn join_within(self, within: Duration) -> Result<T, JoinError> {
        match self.exit.recv_timeout(within) {
            Err(RecvTimeoutError::Timeout) => Err(JoinError::Timeout),
            Ok(()) | Err(RecvTimeoutError::Disconnected) => self.thread.join().map_err(|_| JoinError::Panicked),
        }
    }
}
