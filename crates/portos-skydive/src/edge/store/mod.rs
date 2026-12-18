//! The store thread (`skydive-store`): the memory updates of the session (core spec 4.3, 7), kept
//! by a [`Store`]: on disk under the instance's data directory ([`DiskStore`], plan W14), or in
//! memory ([`MemStore`]: the tests', and a call's without a data directory).
//!
//! One FIFO takes `StoreSession`, `StorePut` and `Snapshot` from the loop (a 32-slot queue; full is a
//! `RingFull(Store)`), in the order the schedule emitted them. Puts are applied to the store, then
//! committed (for the disk store: one atomic replace of its file), and only then answered
//! `StoreCommitted`, one replace per revision (I6). A refused put or failed commit answers
//! `StoreFailed`, which ends the call. Later queued puts are refused without applying them. A
//! dropped reply ring does not interrupt draining queued puts. A snapshot builds the history pages
//! at the requested revision, encodes their frames on this thread, appends them to the
//! [`FramePool`] (`edge/pool.rs`) and answers `HistoryFrames` or `HistoryJson`. An unavailable revision
//! or invalid page is refused. A response that does not fit the pool gets an empty range.
//!
//! The loop allocates nothing here (core spec 3.4, 4.3). A put of held text is copied into one of
//! [`STORE_SLOTS`] buffers of [`STORE_SLOT_BYTES`] (an event's cap, so any update object fits),
//! allocated once at start and passed by index as the job's chunk buffers are: free indices go store
//! to loop, a filled one goes with its `Put`. The loop `try_lock`s only a slot whose index it holds;
//! no free slot, a full queue or a contended slot ([`StoreStats::contended`]) is a refusal, which is
//! `RingFull(Store)` and closes `CLIENT_OVERLOADED`. The store copies the bytes out and hands the
//! slot back at once.
//!
//! The commit is counted before it is answered ([`StoreStats::committed`]), so the count never
//! trails an acknowledgement: that is what the I6 test reads.

pub mod disk;
pub mod fallback;
pub mod format;
pub mod history;
mod log;
mod mem;
mod retention;
pub(crate) mod view;

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use portos_skydive_core::effects::{Effect, JobRef};
use portos_skydive_core::ids::Revision;
use portos_skydive_core::input::{FrameRange, InputKind};
use portos_skydive_core::overflow::OverflowSource;
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::wire::EVENT_MAX;

use super::job::Assemblies;
use super::lane::{JoinError, Spawned, deliver, offer, spawn};
use super::pool::FramePool;
use super::{EffectSink, Refused};
use crate::rings::InRing;

pub use disk::{DiskStore, OsDisk, delete_store};
pub use mem::{MemStore, StoreFull};

/// The store's queue.
pub const STORE_QUEUE: usize = 32;
/// Held-text buffers: one per queue place, so a full queue, not a missing buffer, is what refuses.
pub const STORE_SLOTS: usize = STORE_QUEUE;
/// A buffer's size: an event's cap (65,536 bytes), so every update object sent whole fits.
pub const STORE_SLOT_BYTES: usize = EVENT_MAX;
/// The most bytes the store holds (the update objects in memory, the file on disk); a put past it is
/// `StoreFailed`. History items reach the server in pages after the call opens, so only the snapshot
/// (tasks, files and their lists) is bound by the session object's 8 MiB; the whole history may grow
/// far past it. The reference's own Mac history (14,596 items, 30 days) is about 6.3 MB of pages.
pub const STORE_BYTES: usize = 64 * 1024 * 1024;
/// A commit slower than this is logged: the acknowledgement waits on it.
const SLOW_COMMIT: Duration = Duration::from_millis(50);
/// The store thread's name.
pub const THREAD_NAME: &str = "skydive-store";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Why the store did not take or keep an update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreError {
    /// It would take the store past [`STORE_BYTES`].
    Full,
    /// The update is not a JSON object.
    Malformed,
    /// It could not be written to the disk.
    Unwritable,
}

/// Where a session's memory updates are kept: one writer, the store thread.
pub trait Store: Send + 'static {
    /// Persists the accepted session's history metadata without acknowledging a memory update.
    ///
    /// # Errors
    /// The store could not persist the session metadata.
    fn session_opened(&mut self) -> Result<(), StoreError> {
        Ok(())
    }

    /// Takes update object `body` as `revision`; it is durable once [`Store::commit`] succeeds.
    ///
    /// # Errors
    /// The update is refused, and nothing of it is kept.
    fn apply(&mut self, revision: Revision, body: Arc<[u8]>) -> Result<(), StoreError>;

    /// Makes every update applied since the last commit durable, all or none.
    ///
    /// # Errors
    /// They are not durable: the call must end without acknowledging them.
    fn commit(&mut self) -> Result<(), StoreError>;

    /// The raw pages at the requested origin, if that revision is available (Windows plan 5.3).
    fn pages(&self, origin: Revision) -> Option<Vec<Vec<u8>>>;

    /// The instance data directory the store is kept under; `None` for one that keeps nothing.
    /// A call whose saved history the server refuses falls back there ([`fallback`]).
    fn data_dir(&self) -> Option<&Path> {
        None
    }
}

impl Store for Box<dyn Store> {
    fn session_opened(&mut self) -> Result<(), StoreError> {
        (**self).session_opened()
    }

    fn apply(&mut self, revision: Revision, body: Arc<[u8]>) -> Result<(), StoreError> {
        (**self).apply(revision, body)
    }

    fn commit(&mut self) -> Result<(), StoreError> {
        (**self).commit()
    }

    fn pages(&self, origin: Revision) -> Option<Vec<Vec<u8>>> {
        (**self).pages(origin)
    }

    fn data_dir(&self) -> Option<&Path> {
        (**self).data_dir()
    }
}

/// The store a call starts with, and what opening it found.
pub struct StoreStart {
    pub store: Box<dyn Store>,
    pub notice: Option<StoreNotice>,
}

/// A nonfatal notice reported in successful call status (CX C11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreNotice {
    /// The saved tasks could not be read and were moved aside. The call starts fresh.
    Unreadable,
    /// The server refused the saved history; the call started again without it ([`fallback`]).
    HistoryRefused,
}

impl StoreNotice {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Unreadable => disk::STORE_UNREADABLE,
            Self::HistoryRefused => fallback::HISTORY_REFUSED,
        }
    }
}

impl StoreStart {
    /// A store in memory, with nothing to report: the call's memory does not outlive it.
    #[must_use]
    pub fn memory() -> Self {
        Self { store: Box::new(MemStore::new()), notice: None }
    }
}

/// What the store counted.
#[derive(Debug, Default)]
pub struct StoreStats {
    /// Puts written; counted before `StoreCommitted` is sent.
    pub committed: AtomicU64,
    /// Puts refused: over the byte cap, or their bytes were gone (`StoreFailed`).
    pub failed: AtomicU64,
    /// Snapshots served, answered or refused; counted after `history_failed`.
    pub snapshots: AtomicU64,
    /// Snapshots refused, or answered with no frames because the response did not fit the pool.
    pub history_failed: AtomicU64,
    /// Times the loop found a held-text slot it owned locked, which the slot protocol rules out; each
    /// one was refused (`CLIENT_OVERLOADED`). Zero in every test.
    pub contended: AtomicU64,
}

enum Body {
    /// Update bytes the loop copied from the schedule's held text into slot `slot`.
    Slot { slot: u32, len: usize },
    /// The assembled body of chunk assembly `n`, in the job's buffer.
    Assembly(u32),
}

enum StoreCmd {
    SessionOpened,
    Put { revision: Revision, body: Body },
    Snapshot { origin: Revision, page: u64, legacy: bool },
}

type Slots = Arc<Vec<Mutex<Box<[u8]>>>>;

/// The loop's way to the store thread (`Sinks::store`). The store thread ends when it is dropped.
pub struct StoreSink {
    tx: SyncSender<StoreCmd>,
    slots: Slots,
    free: Receiver<u32>,
    stats: Arc<StoreStats>,
}

impl StoreSink {
    fn offer(&self, cmd: StoreCmd) -> Result<(), Refused> {
        offer(&self.tx, cmd, OverflowSource::StoreQueue, STORE_QUEUE)
    }

    /// A put of held text: a free slot, the update object copied into it, the index sent on.
    fn put_held(&self, revision: Revision, body: &str) -> Result<(), Refused> {
        let slot = super::lane::take_slot(&self.free, OverflowSource::StoreSlots, STORE_SLOTS)?;
        // From here on a refusal loses `slot`. That is fine: the refusal is a `RingFull(Store)`,
        // which closes the session (`CLIENT_OVERLOADED`), so no slot is needed again.
        let Some(cell) = self.slots.get(usize::try_from(slot).unwrap_or(usize::MAX)) else { return Err(Refused::Unavailable) };
        // The loop owns this slot, so this never contends; if it does, the protocol is broken.
        let Ok(mut buf) = cell.try_lock() else {
            self.stats.contended.fetch_add(1, Ordering::Relaxed);
            return Err(Refused::Unavailable);
        };
        let bytes = body.as_bytes();
        // An update object is part of one event, so never over the event cap the slot is sized to.
        let Some(dst) = buf.get_mut(..bytes.len()) else { return Err(Refused::Unavailable) };
        dst.copy_from_slice(bytes);
        drop(buf);
        self.offer(StoreCmd::Put { revision, body: Body::Slot { slot, len: bytes.len() } })
    }
}

impl EffectSink for StoreSink {
    fn send(&mut self, e: Emitted<'_>) -> Result<(), Refused> {
        match e {
            Emitted::Body { effect: Effect::StorePut { revision, .. }, body } => self.put_held(revision, body),
            Emitted::Effect { effect: Effect::StorePut { revision, update: JobRef::Assembly(n) }, .. } => {
                self.offer(StoreCmd::Put { revision, body: Body::Assembly(n) })
            }
            // A put of held text always comes with its bytes (`Emitted::Body`); without them it
            // can never be committed, so the loop closes the session.
            Emitted::Effect { effect: Effect::StorePut { .. }, .. } => Err(Refused::Unavailable),
            Emitted::Effect { effect: Effect::StoreSession, .. } => self.offer(StoreCmd::SessionOpened),
            Emitted::Effect { effect: Effect::Snapshot { origin_revision, page, legacy }, .. } => {
                self.offer(StoreCmd::Snapshot { origin: origin_revision, page, legacy })
            }
            Emitted::Wire { .. } | Emitted::Body { .. } | Emitted::Effect { .. } => Ok(()),
        }
    }
}

/// What the store needs from the rest of the driver.
pub struct StoreDeps {
    /// Where `StoreCommitted` and `StoreFailed` go (the loop's store ring).
    pub store_ring: InRing<InputKind>,
    pub assemblies: Assemblies,
    pub pool: FramePool,
}

/// The store thread's side of the held-text slots.
struct SlotsBack {
    slots: Slots,
    free: SyncSender<u32>,
}

/// The store thread, running, with the store it writes (a [`MemStore`] unless it is given one).
pub struct StoreLane<S: Store = MemStore> {
    thread: Spawned<S>,
    stats: Arc<StoreStats>,
}

impl StoreLane {
    /// Starts the store thread on a [`MemStore`]: see [`StoreLane::spawn_with`].
    ///
    /// # Errors
    /// The OS could not start the thread.
    pub fn spawn(deps: StoreDeps) -> io::Result<(Self, StoreSink)> {
        Self::spawn_with(deps, MemStore::new())
    }
}

impl<S: Store> StoreLane<S> {
    /// Starts the store thread on `store` with a queue of [`STORE_QUEUE`] and allocates its
    /// held-text slots, and returns it with the loop's sink (`Sinks::store`).
    ///
    /// # Errors
    /// The OS could not start the thread.
    pub fn spawn_with(deps: StoreDeps, store: S) -> io::Result<(Self, StoreSink)> {
        Self::spawn_with_guard(deps, store, ())
    }

    /// Keeps the session's thread-count guard alive while the writer drains, even after a join timeout.
    pub(crate) fn spawn_with_guard(deps: StoreDeps, store: S, guard: impl Send + 'static) -> io::Result<(Self, StoreSink)> {
        let (tx, rx) = sync_channel::<StoreCmd>(STORE_QUEUE);
        let slots: Slots = Arc::new((0..STORE_SLOTS).map(|_| Mutex::new(vec![0u8; STORE_SLOT_BYTES].into_boxed_slice())).collect());
        let (free_tx, free) = sync_channel::<u32>(STORE_SLOTS);
        for i in 0..STORE_SLOTS {
            let _ = free_tx.try_send(u32::try_from(i).unwrap_or(u32::MAX));
        }
        let stats = Arc::new(StoreStats::default());
        let back = SlotsBack { slots: Arc::clone(&slots), free: free_tx };
        let mut served = Served { deps, back, stats: Arc::clone(&stats), store, failed: false };
        let thread = spawn(THREAD_NAME, move |_exit| {
            let _guard = guard;
            // Once the sink is gone, recv still returns any queued puts before disconnecting.
            while let Ok(cmd) = rx.recv() {
                served.serve(cmd);
            }
            served.store
        })?;
        let sink = StoreSink { tx, slots, free, stats: Arc::clone(&stats) };
        Ok((Self { thread, stats }, sink))
    }

    #[must_use]
    pub fn stats(&self) -> Arc<StoreStats> {
        Arc::clone(&self.stats)
    }

    /// Waits for the thread, which ends once the loop's sink is gone (the loop ended) and every
    /// queued put is committed: drop the sink first. Returns the store.
    ///
    /// # Errors
    /// [`JoinError`] when it did not end within `within`, or panicked.
    pub fn join(self, within: Duration) -> Result<S, JoinError> {
        self.thread.join_within(within)
    }
}

/// A test's way to make the store thread panic at its next command (the release table's panic row,
/// wire Task 19). One per process: arm it only from a test binary with one session.
#[cfg(any(test, feature = "test-util"))]
pub mod panic_knob {
    use std::sync::atomic::{AtomicBool, Ordering};

    static ARMED: AtomicBool = AtomicBool::new(false);

    /// The store thread panics at its next command.
    pub fn arm() {
        ARMED.store(true, Ordering::Release);
    }

    /// Panics once after [`arm`].
    #[allow(clippy::panic)] // what the knob is for: the release table's panic row
    pub(super) fn panic_if_armed() {
        if ARMED.swap(false, Ordering::AcqRel) {
            std::panic::panic_any("the store lane panics, as the test asked");
        }
    }
}

/// The store thread's state.
struct Served<S> {
    deps: StoreDeps,
    back: SlotsBack,
    stats: Arc<StoreStats>,
    store: S,
    failed: bool,
}

impl<S: Store> Served<S> {
    /// Drains queued puts even when the loop can no longer receive their replies.
    fn serve(&mut self, cmd: StoreCmd) {
        #[cfg(any(test, feature = "test-util"))]
        panic_knob::panic_if_armed();
        match cmd {
            StoreCmd::SessionOpened => {
                if self.store.session_opened().is_err() {
                    self.failed = true;
                    let _ = deliver(&self.deps.store_ring, InputKind::StoreFailed);
                }
            }
            StoreCmd::Put { revision, body } => self.put(revision, body),
            StoreCmd::Snapshot { origin, page, legacy } if !self.deps.store_ring.is_disconnected() => self.snapshot(origin, page, legacy),
            StoreCmd::Snapshot { .. } => {}
        }
    }

    /// Commits before acknowledging; the first failure prevents any later revision being saved.
    fn put(&mut self, revision: Revision, body: Body) {
        let bytes = self.take_body(body);
        let len = bytes.as_ref().map_or(0, |b| b.len());
        let started = std::time::Instant::now();
        let committed =
            !self.failed && bytes.is_some_and(|bytes| self.store.apply(revision, bytes).and_then(|()| self.store.commit()).is_ok());
        let took = started.elapsed();
        // The server ends calls whose acknowledgements lag: say which updates were slow here.
        if took > SLOW_COMMIT {
            tracing::warn!(revision = revision.0, bytes = len, ms = took.as_millis(), "skydive store: slow commit");
        }
        let answer = if committed {
            self.stats.committed.fetch_add(1, Ordering::Release);
            InputKind::StoreCommitted
        } else {
            self.failed = true;
            self.stats.failed.fetch_add(1, Ordering::Release);
            InputKind::StoreFailed
        };
        let _ = deliver(&self.deps.store_ring, answer);
    }

    /// Copies the put's bytes out and hands its slot back.
    fn take_body(&self, body: Body) -> Option<Arc<[u8]>> {
        match body {
            Body::Slot { slot, len } => {
                let cell = self.back.slots.get(usize::try_from(slot).unwrap_or(usize::MAX));
                let guard = cell.map(lock);
                let bytes = guard.as_deref().and_then(|b| b.get(..len)).map(Arc::<[u8]>::from);
                drop(guard);
                // Back unlocked: the loop's next `try_lock` of it must not find it held. The queue
                // has room for every slot, so this never fails.
                let _ = self.back.free.try_send(slot);
                bytes
            }
            Body::Assembly(n) => self.deps.assemblies.take(n).map(Arc::from),
        }
    }

    /// Select the origin in FIFO order, after earlier commits.
    fn snapshot(&self, origin: Revision, page: u64, legacy: bool) {
        let pool = &self.deps.pool;
        let empty = || InputKind::HistoryFrames(FrameRange { first: pool.end(), count: 0 });
        let answers = if self.failed {
            vec![empty()]
        } else if let Some(pages) = self.store.pages(origin) {
            history::reply(pool, origin, page, legacy, &pages)
        } else {
            vec![InputKind::HistoryRefused]
        };
        if !matches!(answers.first(), Some(InputKind::HistoryFrames(FrameRange { count: 1.., .. }) | InputKind::HistoryJson { .. })) {
            self.stats.history_failed.fetch_add(1, Ordering::Release);
        }
        // After the outcome: a reader that sees this count also sees its `history_failed`.
        self.stats.snapshots.fetch_add(1, Ordering::Release);
        for answer in answers {
            if !deliver(&self.deps.store_ring, answer) {
                break;
            }
        }
    }
}
