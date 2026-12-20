//! The bounded rings from the I/O threads to the loop (core spec 7, wire plan "Rings and channels").
//!
//! An [`InRing`] is a `sync_channel` that stamps each item with the session's monotonic clock and a
//! per-source sequence number as it is sent, and applies the ring's rule when it is full
//! ([`Policy`]). Nothing here blocks: senders use `try_send`, and the loop takes items with
//! `try_recv` (I16). [`Rings`] holds the loop's ends, one per source, in rank order. When the
//! loop's end is dropped (the loop ended), every send fails [`SendError::Disconnected`].

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

use portos_skydive_core::input::{ChunkReady, InputKind, PhysicalInput, PhysicalKind, Scope};
use portos_skydive_core::overflow::Overflow;
use portos_skydive_core::time::MonoTime;
use portos_skydive_transport::transport::Inbound;

use crate::edge::job::ChunkDecoder;
use crate::edge::{LoopClock, UiIn};

/// An item as its thread sent it: when (the session's monotonic clock) and its place among its
/// source's items. `seq` becomes the core input's `seq`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamped<T> {
    pub stamp: MonoTime,
    pub seq: u32,
    pub item: T,
}

/// What a full ring does with one more item.
pub enum Policy<T> {
    /// Refuse it: the sender gets it back and decides (core spec 7 says what for each ring).
    Fail,
    /// Drop the oldest queued item to make room (capture marks: freshness needs only the newest).
    /// An item `spare` holds is never the one dropped: it goes back behind the others with its
    /// stamp and seq (the loop sorts by stamp), and the next oldest goes instead (the capture
    /// ring spares `InspectSent`, whose loss would fail the inspect).
    DropOldest { spare: fn(&T) -> bool },
    /// Keep two items per key beside the ring: the first and the newest, which
    /// replaces (drops) the newest kept before it. An item with no key is refused. Hooks: moves
    /// coalesce per scope, keeping the earliest `at` (the guard's `since`) and updating the latest;
    /// key and button edges are never dropped (core spec 7).
    Coalesce { key: fn(&T) -> Option<usize>, keys: usize },
}

impl<T> Clone for Policy<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Policy<T> {}

/// Why a ring did not take an item; the item comes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendError<T> {
    /// The ring is full and its policy refuses the item (core spec 7 says what the sender does).
    Full(T),
    /// The loop is gone (its end of the ring was dropped): nothing will read the item.
    Disconnected(T),
}

impl<T> SendError<T> {
    /// The item that was not sent.
    pub fn into_inner(self) -> T {
        match self {
            Self::Full(t) | Self::Disconnected(t) => t,
        }
    }
}

/// What a ring counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RingStats {
    /// Items queued (or kept beside the ring).
    pub sent: u64,
    /// Items the policy discarded: an oldest one, or one a newer item replaced.
    pub dropped: u64,
    /// Items handed back to their sender.
    pub refused: u64,
    /// The most items queued at once.
    pub high_water: usize,
}

struct Shared<T> {
    rx: Mutex<Receiver<Stamped<T>>>,
    aside: Vec<MotionTx<T>>,
    /// The loop's end was dropped.
    closed: AtomicBool,
    queued: AtomicUsize,
    cap: usize,
    seq: AtomicU32,
    sent: AtomicU64,
    dropped: AtomicU64,
    refused: AtomicU64,
    high_water: AtomicUsize,
}

fn bump(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

/// A non-blocking lock: `None` while another thread holds it.
fn try_lock<G>(m: &Mutex<G>) -> Option<MutexGuard<'_, G>> {
    match m.try_lock() {
        Ok(g) => Some(g),
        Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// The first pending motion has a dedicated, nonblocking handoff. The consumer and a producer
/// coalescing later samples may contend on the latest slot, but neither can hide an empty first slot.
struct MotionTx<T> {
    first: SyncSender<Stamped<T>>,
    latest: Arc<Mutex<Option<Stamped<T>>>>,
}

struct MotionRx<T> {
    first: Receiver<Stamped<T>>,
    latest: Arc<Mutex<Option<Stamped<T>>>>,
}

fn motion_slot<T>() -> (MotionTx<T>, MotionRx<T>) {
    let (tx, rx) = sync_channel(1);
    let latest = Arc::new(Mutex::new(None));
    (MotionTx { first: tx, latest: Arc::clone(&latest) }, MotionRx { first: rx, latest })
}

impl<T> MotionRx<T> {
    fn next(&self) -> Option<Stamped<T>> {
        self.first.try_recv().ok().or_else(|| try_lock(&self.latest)?.take())
    }
}

impl<T> MotionTx<T> {
    /// Returns whether an accepted sample replaced an older one. On contention the first slot
    /// remains protected and this later sample can be coalesced away.
    fn offer(&self, sample: Stamped<T>) -> Option<bool> {
        let Err(TrySendError::Full(sample)) = self.first.try_send(sample) else { return Some(false) };
        let mut latest = try_lock(&self.latest);
        // Retry: the consumer may have just emptied the first slot.
        let Err(TrySendError::Full(sample)) = self.first.try_send(sample) else { return Some(false) };
        latest.as_mut().map(|latest| latest.replace(sample).is_some())
    }
}

/// The sending end, for an I/O thread. Clone it for more senders.
pub struct InRing<T> {
    tx: SyncSender<Stamped<T>>,
    shared: Arc<Shared<T>>,
    clock: Arc<dyn LoopClock>,
    policy: Policy<T>,
    /// Which queued items wake the loop at once ([`LoopClock::wake`]) rather than wait for its next
    /// boundary; `None`: none do.
    wakes: Option<fn(&T) -> bool>,
}

impl<T> Clone for InRing<T> {
    fn clone(&self) -> Self {
        Self {
            tx: self.tx.clone(),
            shared: Arc::clone(&self.shared),
            clock: Arc::clone(&self.clock),
            policy: self.policy,
            wakes: self.wakes,
        }
    }
}

impl<T: Send> InRing<T> {
    /// A ring of `cap` items with `reserve` more that only [`Self::send_last`] may use.
    #[must_use]
    pub fn new(cap: usize, reserve: usize, policy: Policy<T>, clock: Arc<dyn LoopClock>) -> (Self, RingRx<T>) {
        let (tx, rx) = sync_channel(cap.saturating_add(reserve));
        let keys = if let Policy::Coalesce { keys, .. } = policy { keys } else { 0 };
        let (aside, motion) = (0..keys).map(|_| motion_slot()).unzip();
        let shared = Arc::new(Shared {
            rx: Mutex::new(rx),
            aside,
            closed: AtomicBool::new(false),
            queued: AtomicUsize::new(0),
            cap,
            seq: AtomicU32::new(0),
            sent: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            refused: AtomicU64::new(0),
            high_water: AtomicUsize::new(0),
        });
        (Self { tx, shared: Arc::clone(&shared), clock, policy, wakes: None }, RingRx { shared, motion, disconnected: false })
    }

    /// Items for which `wakes` holds wake the loop as they are queued: it runs a tick at once
    /// instead of at its next boundary (core spec 3.3).
    #[must_use]
    pub fn waking(mut self, wakes: fn(&T) -> bool) -> Self {
        self.wakes = Some(wakes);
        self
    }

    /// Wakes the loop for `item`, if this ring wakes it for such items.
    fn wake_for(&self, item: &T) -> bool {
        self.wakes.is_some_and(|w| w(item))
    }

    /// Sends `item` stamped now.
    ///
    /// # Errors
    /// [`SendError::Full`] when the ring refuses it (full under `Fail`, a keyless item under
    /// `Coalesce`); [`SendError::Disconnected`] when the loop is gone.
    pub fn send(&self, item: T) -> Result<(), SendError<T>> {
        self.send_at(self.clock.now(), item)
    }

    /// Sends `item` with a stamp its thread took earlier (when the event happened).
    ///
    /// # Errors
    /// As for [`Self::send`].
    pub fn send_at(&self, stamp: MonoTime, item: T) -> Result<(), SendError<T>> {
        if self.is_disconnected() {
            return Err(SendError::Disconnected(item));
        }
        let s = Stamped { stamp, seq: self.shared.seq.fetch_add(1, Ordering::Relaxed), item };
        if let Policy::Coalesce { key, .. } = self.policy
            && let Some(k) = key(&s.item)
        {
            return self.coalesce(k, s);
        }
        let wake = self.wake_for(&s.item);
        let sent = match self.queue(s, false) {
            Ok(()) => Ok(()),
            Err(s) => self.full(s),
        };
        if wake && sent.is_ok() {
            self.clock.wake();
        }
        sent
    }

    /// Sends `item` stamped now, using the reserved room when the ring is full: the last thing a
    /// sender says (the pump's `TransportLost`).
    ///
    /// # Errors
    /// [`SendError::Full`] when even the reserve is used up, [`SendError::Disconnected`] when the
    /// loop is gone.
    pub fn send_last(&self, item: T) -> Result<(), SendError<T>> {
        if self.is_disconnected() {
            return Err(SendError::Disconnected(item));
        }
        let s = Stamped { stamp: self.clock.now(), seq: self.shared.seq.fetch_add(1, Ordering::Relaxed), item };
        let wake = self.wake_for(&s.item);
        self.queue(s, true).map_err(|s| {
            bump(&self.shared.refused);
            SendError::Full(s.item)
        })?;
        if wake {
            self.clock.wake();
        }
        Ok(())
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.shared.cap
    }

    /// Whether the ring has room for one more item now (a hint: another sender may take it first).
    /// For a sender that waits for room instead of being refused again and again.
    #[must_use]
    pub fn has_room(&self) -> bool {
        self.shared.queued.load(Ordering::Acquire) < self.shared.cap
    }

    /// The number of items successfully handed to the ring.
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn sent(&self) -> u64 {
        self.shared.sent.load(Ordering::Relaxed)
    }

    /// The loop is gone: every send fails [`SendError::Disconnected`].
    #[must_use]
    pub fn is_disconnected(&self) -> bool {
        self.shared.closed.load(Ordering::Acquire)
    }

    /// Queues `s` if there is room (`reserve`: the reserved room counts).
    fn queue(&self, s: Stamped<T>, reserve: bool) -> Result<(), Stamped<T>> {
        let sh = &self.shared;
        let n = sh.queued.fetch_add(1, Ordering::AcqRel).saturating_add(1);
        if n > sh.cap && !reserve {
            sh.queued.fetch_sub(1, Ordering::AcqRel);
            return Err(s);
        }
        match self.tx.try_send(s) {
            Ok(()) => {
                sh.high_water.fetch_max(n, Ordering::Relaxed);
                bump(&sh.sent);
                Ok(())
            }
            Err(TrySendError::Full(s) | TrySendError::Disconnected(s)) => {
                sh.queued.fetch_sub(1, Ordering::AcqRel);
                Err(s)
            }
        }
    }

    /// Drops the oldest item `spare` does not hold; spared ones go back at the tail. At most one
    /// pass over the ring: if every item is spared, nothing is dropped (the new one then is).
    fn drop_oldest(&self, rx: &Receiver<Stamped<T>>, spare: fn(&T) -> bool) {
        let sh = &self.shared;
        for _ in 0..sh.cap {
            let Ok(oldest) = rx.try_recv() else { return };
            if !spare(&oldest.item) {
                sh.queued.fetch_sub(1, Ordering::AcqRel);
                bump(&sh.dropped);
                return;
            }
            // Room was just made, but another sender may take it first: then the spared one goes.
            if self.tx.try_send(oldest).is_err() {
                sh.queued.fetch_sub(1, Ordering::AcqRel);
                bump(&sh.dropped);
                return;
            }
        }
    }

    /// The ring is full: apply the policy.
    fn full(&self, s: Stamped<T>) -> Result<(), SendError<T>> {
        let sh = &self.shared;
        match self.policy {
            Policy::Fail | Policy::Coalesce { .. } => {
                bump(&sh.refused);
                Err(SendError::Full(s.item))
            }
            Policy::DropOldest { spare } => {
                // The loop may be draining this instant (then there is room again).
                if let Some(rx) = try_lock(&sh.rx) {
                    self.drop_oldest(&rx, spare);
                }
                if let Err(s) = self.queue(s, false) {
                    if spare(&s.item) {
                        bump(&sh.refused);
                        return Err(SendError::Full(s.item));
                    }
                    bump(&sh.dropped); // lost a race with another sender: the new one goes
                }
                Ok(())
            }
        }
    }

    fn coalesce(&self, key: usize, s: Stamped<T>) -> Result<(), SendError<T>> {
        let sh = &self.shared;
        let Some(slot) = sh.aside.get(key) else {
            bump(&sh.refused);
            return Err(SendError::Full(s.item));
        };
        let replaced = slot.offer(s);
        if replaced.is_some() {
            bump(&sh.sent);
        }
        if replaced != Some(false) {
            bump(&sh.dropped);
        }
        Ok(())
    }
}

/// The loop's end of an [`InRing`]. Dropping it tells every sender the loop is gone.
pub struct RingRx<T> {
    shared: Arc<Shared<T>>,
    motion: Vec<MotionRx<T>>,
    disconnected: bool,
}

impl<T> Drop for RingRx<T> {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
    }
}

impl<T> RingRx<T> {
    /// The next item, queued ones first, then the ones kept aside; `None` when there is none now
    /// (or a sender is dropping the oldest this instant: the rest wait for the next tick).
    pub fn try_next(&mut self) -> Option<Stamped<T>> {
        self.try_queued().or_else(|| self.motion.iter().find_map(MotionRx::next))
    }

    pub(crate) fn try_queued(&mut self) -> Option<Stamped<T>> {
        let sh = &self.shared;
        let rx = try_lock(&sh.rx)?;
        match rx.try_recv() {
            Ok(s) => {
                sh.queued.fetch_sub(1, Ordering::AcqRel);
                Some(s)
            }
            Err(TryRecvError::Disconnected) => {
                self.disconnected = true;
                None
            }
            Err(TryRecvError::Empty) => None,
        }
    }

    /// Visits the motion slots once per tick even if a producer refills one while it drains.
    pub(crate) fn drain_coalesced(&self, limit: usize, mut take: impl FnMut(Stamped<T>)) {
        let mut remaining = limit;
        for slot in &self.motion {
            if remaining == 0 {
                break;
            }
            if let Ok(first) = slot.first.try_recv() {
                take(first);
                remaining -= 1;
            }
            if remaining > 0
                && let Some(latest) = try_lock(&slot.latest).and_then(|mut latest| latest.take())
            {
                take(latest);
                remaining -= 1;
            }
        }
    }

    /// A sequence number for an input the loop makes on this source's behalf (a `TransportLost`
    /// for a full outbound link, a `Failed` report for a refused command).
    #[must_use]
    pub fn next_seq(&self) -> u32 {
        self.shared.seq.fetch_add(1, Ordering::Relaxed)
    }

    /// Every sender is gone and the queue is empty.
    #[must_use]
    pub const fn is_disconnected(&self) -> bool {
        self.disconnected
    }

    #[must_use]
    pub fn stats(&self) -> RingStats {
        let sh = &self.shared;
        RingStats {
            sent: sh.sent.load(Ordering::Relaxed),
            dropped: sh.dropped.load(Ordering::Relaxed),
            refused: sh.refused.load(Ordering::Relaxed),
            high_water: sh.high_water.load(Ordering::Relaxed),
        }
    }

    /// Items queued now (not counting the ones kept aside).
    #[must_use]
    pub fn queued(&self) -> usize {
        self.shared.queued.load(Ordering::Acquire)
    }
}

/// Hooks coalesce motion per scope (keeping the first and the newest): pointer movement, modifier
/// changes, and drag, wheel and gesture steps (`all`). Key and button edges have no key and are
/// never dropped.
#[must_use]
pub const fn motion_scope(k: &InputKind) -> Option<usize> {
    match k {
        InputKind::Physical(PhysicalInput { kind: PhysicalKind::Motion, scope, .. }) => Some(scope.index()),
        _ => None,
    }
}

/// The capture ring drops its oldest mark, never a display epoch. Losing an epoch would leave
/// the core on the old display, dropping every later mark as another epoch's. A lost mark only
/// costs freshness.
#[must_use]
pub const fn capture_spared(k: &InputKind) -> bool {
    matches!(k, InputKind::DisplayEpoch(_))
}

/// What the transport ring carries: the link's reports, and the `memory.update` chunks the sender
/// decoded into job slots on its own thread, in the place of their text (core spec 7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportIn {
    Link(Inbound),
    /// A chunk, its bytes in job slot `chunk.slot`; `at` is when its text was received.
    Chunk {
        chunk: ChunkReady,
        at: Option<std::time::Instant>,
    },
}

/// The transport ring's sending end (the pump's). With a [`ChunkDecoder`] it decodes each
/// `memory.update` chunk into a job slot as it sends it, on the sender's thread, so the loop never
/// holds a chunk's text; every other report, and a chunk the decoder does not take, goes as it is,
/// in order.
#[derive(Clone)]
pub struct TransportTx {
    ring: InRing<TransportIn>,
    chunks: Option<ChunkDecoder>,
}

impl TransportTx {
    #[must_use]
    pub const fn new(ring: InRing<TransportIn>) -> Self {
        Self { ring, chunks: None }
    }

    /// Decodes chunks with `decoder` from now on.
    #[must_use]
    pub fn with_chunks(mut self, decoder: ChunkDecoder) -> Self {
        self.chunks = Some(decoder);
        self
    }

    /// `i` as the ring carries it: a chunk decoded into a slot, or the report itself.
    fn prepare(&self, i: Inbound) -> TransportIn {
        let (text, at) = match &i {
            Inbound::Text(text) => (text, None),
            Inbound::ReceivedText { text, at } => (text, Some(*at)),
            _ => return TransportIn::Link(i),
        };
        match self.chunks.as_ref().and_then(|d| d.decode(text)) {
            Some(chunk) => TransportIn::Chunk { chunk, at },
            None => TransportIn::Link(i),
        }
    }

    /// A refused chunk's slot goes back: nothing will read it.
    fn refused(&self, e: SendError<TransportIn>) -> SendError<TransportIn> {
        if let (SendError::Full(TransportIn::Chunk { chunk, .. }) | SendError::Disconnected(TransportIn::Chunk { chunk, .. }), Some(d)) =
            (&e, &self.chunks)
        {
            d.release(chunk.slot);
        }
        e
    }

    /// Sends `i` stamped now ([`InRing::send`]).
    ///
    /// # Errors
    /// As for [`InRing::send`]; a refused chunk's slot has already gone back.
    pub fn send(&self, i: Inbound) -> Result<(), SendError<TransportIn>> {
        self.ring.send(self.prepare(i)).map_err(|e| self.refused(e))
    }

    /// Sends `i` with an earlier stamp ([`InRing::send_at`]).
    ///
    /// # Errors
    /// As for [`Self::send`].
    pub fn send_at(&self, stamp: MonoTime, i: Inbound) -> Result<(), SendError<TransportIn>> {
        self.ring.send_at(stamp, self.prepare(i)).map_err(|e| self.refused(e))
    }

    /// Sends `i` as it is, using the reserved room ([`InRing::send_last`]).
    ///
    /// # Errors
    /// As for [`InRing::send_last`].
    pub fn send_last(&self, i: Inbound) -> Result<(), SendError<TransportIn>> {
        self.ring.send_last(TransportIn::Link(i))
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.ring.capacity()
    }

    /// The number of items successfully handed to the ring.
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn sent(&self) -> u64 {
        self.ring.sent()
    }

    #[must_use]
    pub fn is_disconnected(&self) -> bool {
        self.ring.is_disconnected()
    }
}

/// Whether a transport report wakes the loop: the data channel's messages and its open and close
/// do (an acknowledgement or a command then starts at once, core spec 3.3); audio, keyframe
/// requests, inspect receipts and buffer levels wait for the next boundary, as before.
#[must_use]
pub const fn transport_wakes(i: &TransportIn) -> bool {
    matches!(
        i,
        TransportIn::Chunk { .. }
            | TransportIn::Link(
                Inbound::Text(_)
                    | Inbound::ReceivedText { .. }
                    | Inbound::Binary(_)
                    | Inbound::ChannelOpen { .. }
                    | Inbound::Connected { .. }
                    | Inbound::Closed(_)
            )
    )
}

/// Every item wakes the loop: executor reports (a result goes out the moment its input is done,
/// and the next command starts), store commits (`memory.updated`), job results and the UI's.
#[must_use]
pub const fn always<T>(_: &T) -> bool {
    true
}

/// Ring sizes (core spec 7).
pub mod cap {
    pub const TRANSPORT: usize = 512;
    pub const JOB: usize = 4;
    pub const CAPTURE: usize = 64;
    pub const HOOKS: usize = 1_024;
    pub const EXECUTOR: usize = 128;
    pub const STORE: usize = 32;
    pub const UI: usize = 16;
}

/// The senders, one per source, for the threads that feed the loop.
#[derive(Clone)]
pub struct Senders {
    /// The pump's reports; on overflow it reports the cause on the separate terminal channel.
    pub transport: TransportTx,
    pub(crate) transport_failure: InRing<Overflow>,
    pub job: InRing<InputKind>,
    pub capture: InRing<InputKind>,
    pub hooks: InRing<InputKind>,
    pub executor: InRing<InputKind>,
    pub store: InRing<InputKind>,
    pub ui: InRing<UiIn>,
}

#[cfg(test)]
type BeforeTransport = Box<dyn FnOnce(&mut RingRx<TransportIn>) + Send>;

/// The loop's ends, one per source.
pub struct Rings {
    pub transport: RingRx<TransportIn>,
    pub(crate) transport_failure: RingRx<Overflow>,
    pub job: RingRx<InputKind>,
    pub capture: RingRx<InputKind>,
    pub hooks: RingRx<InputKind>,
    pub executor: RingRx<InputKind>,
    pub store: RingRx<InputKind>,
    pub ui: RingRx<UiIn>,
    #[cfg(test)]
    pub(crate) before_transport: Option<BeforeTransport>,
}

impl Rings {
    /// Every ring at its spec size and rule, stamped on `clock`.
    #[must_use]
    pub fn new(clock: &Arc<dyn LoopClock>) -> (Senders, Self) {
        let c = || Arc::clone(clock);
        // Hooks and capture marks do not wake the loop: motion comes at up to 1 kHz, marks at the
        // capture rate, and neither has an answer that waits on it.
        let (transport, transport_rx) = InRing::new(cap::TRANSPORT, 0, Policy::Fail, c());
        let transport = TransportTx::new(transport.waking(transport_wakes));
        let (transport_failure, failure_rx) = InRing::new(1, 0, Policy::Fail, c());
        let transport_failure = transport_failure.waking(always);
        let (job, job_rx) = InRing::new(cap::JOB, 0, Policy::Fail, c());
        let job = job.waking(always);
        let (capture, capture_rx) = InRing::new(cap::CAPTURE, 1, Policy::DropOldest { spare: capture_spared }, c());
        let (hooks, hooks_rx) = InRing::new(cap::HOOKS, 1, Policy::Coalesce { key: motion_scope, keys: Scope::ALL.len() }, c());
        // The overlay reports each drawing it was handed, at most its queue's 64 (+1) at once, well
        // under this ring with the one command executing; the last can also use the reserved slot.
        let (executor, executor_rx) = InRing::new(cap::EXECUTOR, 1, Policy::Fail, c());
        let executor = executor.waking(always);
        let (store, store_rx) = InRing::new(cap::STORE, 0, Policy::Fail, c());
        let store = store.waking(always);
        let (ui, ui_rx) = InRing::new(cap::UI, 0, Policy::Fail, c());
        let ui = ui.waking(always);
        (
            Senders { transport, transport_failure, job, capture, hooks, executor, store, ui },
            Self {
                transport: transport_rx,
                transport_failure: failure_rx,
                job: job_rx,
                capture: capture_rx,
                hooks: hooks_rx,
                executor: executor_rx,
                store: store_rx,
                ui: ui_rx,
                #[cfg(test)]
                before_transport: None,
            },
        )
    }

    /// Each ring's counts, indexed by source rank (`Source::rank`).
    #[must_use]
    pub fn stats(&self) -> [RingStats; portos_skydive_core::metrics::SOURCES] {
        [
            self.transport.stats(),
            self.job.stats(),
            self.capture.stats(),
            self.hooks.stats(),
            self.executor.stats(),
            self.store.stats(),
            self.ui.stats(),
        ]
    }
}

#[cfg(test)]
mod tests;
