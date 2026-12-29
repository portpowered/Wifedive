//! Memory (C11): `memory.update` accepted against the applied revision and written to the store;
//! `memory.updated` only after the store commits, in update order (spec 5.7, I6, O2).
//!
//! An update is accepted when it has exactly one of `update` or `chunk`, a string `update_id` and
//! `base_revision == applied`. Accepting sets `applied += 1`, queues the acknowledgement and emits
//! `StorePut`; each `StoreCommitted` pops the oldest queued acknowledgement and sends it. The store
//! answers puts in the order it got them, and each answer names its revision: one that is not the
//! popped acknowledgement's is a broken invariant (`commits-match-acks`), checked like the others. A refused
//! update gets no acknowledgement (a stale base revision is refused, and an acknowledgement needs
//! the base revision it answers); it is counted.
//!
//! Chunks build one assembly at a time: in order from index 0, `count` 1..=255, 1..=32 768 decoded
//! bytes each, every chunk with the assembly's `update_id` and `count`. The bytes go to the job thread
//! (`ChunkPut`); the loop keeps the header. A chunk for another update while one is being built is
//! refused and the open one goes on (interleaved); a chunk out of order or out of bounds for the open
//! one breaks it (`ChunkDrop`). A chunk the driver already decoded into a job slot
//! (`InputKind::ChunkReady`, spec 7) is checked the same way: put, it goes on as `JobRef::Slot`;
//! refused, its slot goes back (`ChunkRelease`). After the last chunk the job decodes the assembled header
//! (`Assembled`): its `update_id` must be the chunks' and its base the applied revision. An assembly
//! with no chunk for 10 s is dropped (O-S2). None of these is acknowledged.

use crate::bounded::Ring;
use crate::check::Violation;
use crate::effects::{Effect, JobRef, Outbox, TextAt};
use crate::ids::{IdStr, Revision};
use crate::input::bus::{CloseLane, CloseReason};
use crate::input::views::{Phase, Views};
use crate::input::{Assembled, ChunkReady};
use crate::input::{Overflow, OverflowSource};
use crate::metrics::Histogram;
use crate::time::{MonoTime, NS_PER_MS, Now};
use crate::wire::types::{MemoryUpdate, MemoryUpdated, Out, RejectReason, TaskQuery, UpdateOutcome};

/// Accepted updates waiting for the store; a full ring closes with `CLIENT_OVERLOADED`.
pub const ACKS: usize = 16;
/// Most chunks in one chunked update.
pub const CHUNKS_MAX: u32 = skydive_protocol::webrtc::MEMORY_CHUNK_MAX_COUNT;
/// Most decoded bytes in one chunk.
pub const CHUNK_BYTES_MAX: u32 = skydive_protocol::webrtc::MEMORY_CHUNK_MAX_BYTES;
/// An assembly with no new chunk for this long is dropped (O-S2).
pub const CHUNK_STALL_NS: u64 = skydive_protocol::webrtc::MEMORY_CHUNK_STALL_TIMEOUT_MS * NS_PER_MS;

/// What Memory owns in phase A. Built on the stack for one `on_input` call and never stored, so the
/// size gap between `Update` and the store reports costs nothing; boxing would allocate per message.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryInput {
    /// The session opened at `revision` (`session.created`'s `state_revision`). The schedule sends it
    /// when Lifecycle accepts `session.created`, before any update can be routed here.
    Start {
        revision: Revision,
    },
    /// A `memory.update`; its spans point into the text at `at`.
    Update {
        msg: MemoryUpdate,
        at: TextAt,
    },
    /// A chunk decoded before the loop, its bytes in a job slot.
    Chunk(ChunkReady),
    Assembled(Assembled),
    /// The store committed the put of this revision.
    StoreCommitted(Revision),
    StoreFailed,
}

/// The senders Memory may use.
pub struct MemoryPorts<'a> {
    pub close: &'a mut CloseLane,
    pub outbox: &'a mut Outbox,
    pub tasks: Option<&'a TaskQuery>,
}

/// Memory receives nothing from other systems.
#[derive(Debug, Default)]
pub struct MemoryInbox;

/// Counted for the problem report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryCounts {
    /// Updates and chunks refused (no acknowledgement).
    pub refused: u32,
    /// Assemblies dropped: broken, stalled, or refused once joined.
    pub assemblies_dropped: u32,
    /// Store or job answers with nothing waiting for them.
    pub unmatched: u32,
}

/// One chunk's header, from the wire (`UpdateChunk`) or decoded before the loop (`ChunkReady`).
#[derive(Debug, Clone, Copy)]
struct ChunkHead {
    update_id: IdStr,
    index: u32,
    count: u32,
    len: u32,
}

/// The chunked update being built. `job` names the job thread's buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ChunkAssembly {
    uid: IdStr,
    count: u8,
    next: u8,
    bytes: u32,
    job: u32,
    deadline: MonoTime,
}

pub struct Memory {
    /// After the last update accepted.
    applied: Revision,
    /// After the last update the store committed.
    committed: Revision,
    /// Accepted, waiting for the store, in order.
    acks: Ring<(IdStr, Revision, MonoTime), ACKS>,
    chunk: Option<ChunkAssembly>,
    next_job: u32,
    /// The store failed: nothing more is acknowledged.
    failed: bool,
    /// A `StoreCommitted` named another revision than the acknowledgement it popped.
    mismatched: bool,
    counts: MemoryCounts,
    /// Accept to acknowledgement (spec 3.5).
    ack_latency: Histogram,
}

// Spec 5.7: about 1.3 KiB.
const _: () = assert!(core::mem::size_of::<Memory>() <= 2048);

impl Memory {
    #[must_use]
    pub fn new() -> Self {
        Self {
            applied: Revision(0),
            committed: Revision(0),
            acks: Ring::new(),
            chunk: None,
            next_job: 0,
            failed: false,
            mismatched: false,
            counts: MemoryCounts::default(),
            ack_latency: Histogram::EMPTY,
        }
    }

    pub fn on_input(&mut self, now: Now, input: MemoryInput, ports: &mut MemoryPorts<'_>) {
        match input {
            MemoryInput::Start { revision } => {
                self.applied = revision;
                self.committed = revision;
            }
            MemoryInput::Update { msg, at } => self.on_update(now, msg, at, ports),
            MemoryInput::Chunk(c) => {
                let head = ChunkHead { update_id: c.update_id, index: c.index, count: c.count, len: c.len };
                if !self.on_chunk(now, head, JobRef::Slot { slot: c.slot, len: c.len }, ports) {
                    // Not put: the slot goes back now (a full outbox closes the session itself).
                    let _ = ports.outbox.push(Effect::ChunkRelease { slot: c.slot });
                }
            }
            MemoryInput::Assembled(a) => self.on_assembled(now, a, ports),
            MemoryInput::StoreCommitted(revision) => self.on_committed(now, revision, ports),
            MemoryInput::StoreFailed => {
                // Nothing not committed is acknowledged (spec 5.7).
                self.failed = true;
                while self.acks.pop().is_some() {}
                self.committed = self.applied;
                ports.close.push(CloseReason::StoreUnreadable);
            }
        }
    }

    /// Drops an assembly that stalled, and on `Closing` the open one and its deadline (spec 6.1).
    pub fn update(&mut self, now: Now, views: &Views<'_>, _inbox: MemoryInbox, ports: &mut MemoryPorts<'_>) {
        let Some(c) = self.chunk else { return };
        let closing = matches!(views.phase.phase, Phase::Closing | Phase::Closed);
        // Stalled: 10 s after the last chunk, before the next one, or before the job's `Assembled`.
        if closing || now.mono >= c.deadline {
            self.drop_assembly(ports);
        }
    }

    fn on_update(&mut self, now: Now, msg: MemoryUpdate, at: TextAt, ports: &mut MemoryPorts<'_>) {
        match (msg.update, msg.chunk) {
            (Some(u), None) => match u.update_id {
                Some(uid) if !self.failed && u.base_revision == Some(self.applied) => {
                    self.accept(now, uid, JobRef::Text { at, span: u.body }, ports);
                }
                // Stale or missing base, missing `update_id`, or the store has failed.
                _ => self.refuse(),
            },
            (None, Some(c)) => {
                let head = ChunkHead { update_id: c.update_id, index: c.index, count: c.count, len: c.len };
                let _ = self.on_chunk(now, head, JobRef::Text { at, span: c.data }, ports);
            }
            // Both bodies, or neither (gap rows `gap_memory_both_bodies_applied` and friends).
            (Some(_), Some(_)) | (None, None) => self.refuse(),
        }
    }

    /// Whether the chunk was put (`ChunkPut` of `data` queued); refused otherwise.
    fn on_chunk(&mut self, now: Now, c: ChunkHead, data: JobRef, ports: &mut MemoryPorts<'_>) -> bool {
        let (Ok(count @ 1..=u8::MAX), Ok(index)) = (u8::try_from(c.count), u8::try_from(c.index)) else {
            self.refuse();
            return false;
        };
        let fits = (1..=CHUNK_BYTES_MAX).contains(&c.len) && index < count;
        let deadline = now.mono.saturating_add_ns(CHUNK_STALL_NS);
        let open = match self.chunk {
            // Another update while one is being built: refused, the open one goes on.
            Some(a) if a.uid != c.update_id || a.count != count => {
                self.refuse();
                return false;
            }
            Some(a) if !fits || index != a.next => {
                self.refuse();
                self.drop_assembly(ports);
                return false;
            }
            Some(a) => a,
            None if self.failed || !fits || index != 0 => {
                self.refuse();
                return false;
            }
            None => {
                let job = self.next_job;
                self.next_job = self.next_job.wrapping_add(1);
                ChunkAssembly { uid: c.update_id, count, next: 0, bytes: 0, job, deadline }
            }
        };
        let next = index.saturating_add(1);
        let tasks = ports.tasks.filter(|_| next == count).copied().unwrap_or_default();
        if ports.outbox.push(Effect::ChunkPut { assembly: open.job, index, count, data, tasks }).is_err() {
            return false;
        }
        self.chunk = Some(ChunkAssembly { next, bytes: open.bytes.saturating_add(c.len), deadline, ..open });
        true
    }

    fn on_assembled(&mut self, now: Now, a: Assembled, ports: &mut MemoryPorts<'_>) {
        let Some(open) = self.chunk.filter(|o| o.job == a.assembly && o.next == o.count) else {
            self.counts.unmatched = self.counts.unmatched.saturating_add(1);
            return;
        };
        // A body the reference could not decode (not UTF-8, not JSON, not one object, or without
        // the required fields: `BadEvent`) closes the session, before any store write (plan 8.5, M8).
        if a.header.is_err_and(|r| matches!(r.reason, RejectReason::BadEvent(_))) {
            self.drop_assembly(ports);
            ports.close.push(CloseReason::ProtocolError);
            return;
        }
        let good = a.header.is_ok_and(|h| h.update_id == Some(open.uid) && h.base_revision == Some(self.applied));
        if good && !self.failed {
            self.chunk = None;
            self.accept(now, open.uid, JobRef::Assembly(open.job), ports);
        } else {
            self.refuse();
            self.drop_assembly(ports);
        }
    }

    /// `applied += 1`, the acknowledgement queued, the body written to the store.
    fn accept(&mut self, now: Now, uid: IdStr, update: JobRef, ports: &mut MemoryPorts<'_>) {
        let revision = Revision(self.applied.0.saturating_add(1));
        if self.acks.push((uid, revision, now.mono)).is_err() {
            ports.close.push(CloseReason::ClientOverloaded(Overflow::full(OverflowSource::MemoryAcks, ACKS)));
            return;
        }
        // A full outbox closes the session itself (`outbox-never-full`).
        let _ = ports.outbox.push(Effect::StorePut { revision, update });
        self.applied = revision;
    }

    fn on_committed(&mut self, now: Now, committed: Revision, ports: &mut MemoryPorts<'_>) {
        let Some((update_id, revision, accepted)) = self.acks.pop() else {
            self.counts.unmatched = self.counts.unmatched.saturating_add(1);
            return;
        };
        // The store is FIFO, so its answer is for the oldest put; another revision is a broken store.
        self.mismatched |= committed != revision;
        self.committed = revision;
        let ack = MemoryUpdated { update_id, outcome: UpdateOutcome::Committed, revision: Some(revision), reason: None };
        let _ = ports.outbox.push(Effect::Wire(Out::MemoryUpdated(ack)));
        self.ack_latency.record_ns(now.mono.saturating_since(accepted));
    }

    fn refuse(&mut self) {
        self.counts.refused = self.counts.refused.saturating_add(1);
    }

    fn drop_assembly(&mut self, ports: &mut MemoryPorts<'_>) {
        if let Some(c) = self.chunk.take() {
            self.counts.assemblies_dropped = self.counts.assemblies_dropped.saturating_add(1);
            let _ = ports.outbox.push(Effect::ChunkDrop { assembly: c.job });
        }
    }

    /// When the open assembly stalls: 10 s after its last chunk, until the job's `Assembled`.
    #[must_use]
    pub fn deadline(&self) -> Option<MonoTime> {
        self.chunk.map(|c| c.deadline)
    }

    /// Every update applied and not committed has its acknowledgement queued, in revision order;
    /// every commit answered the acknowledgement it popped; the open assembly is within the chunk
    /// rules.
    ///
    /// # Errors
    /// The first rule broken.
    pub fn check(&self) -> Result<(), Violation> {
        let waiting = self.applied.0.checked_sub(self.committed.0);
        if waiting != u64::try_from(self.acks.len()).ok() {
            return Err(Violation::new("memory", "acks-match-applied-minus-committed"));
        }
        if self.mismatched {
            return Err(Violation::new("memory", "commits-match-acks"));
        }
        let mut want = self.committed.0;
        for (_, r, _) in self.acks.iter() {
            want = want.saturating_add(1);
            if r.0 != want {
                return Err(Violation::new("memory", "acks-in-revision-order"));
            }
        }
        if let Some(c) = self.chunk
            && (c.count == 0 || c.next > c.count || c.bytes > u32::from(c.next).saturating_mul(CHUNK_BYTES_MAX))
        {
            return Err(Violation::new("memory", "assembly-within-chunk-rules"));
        }
        Ok(())
    }

    /// An update is applied and not yet committed, so not yet acknowledged.
    #[must_use]
    pub fn acks_pending(&self) -> bool {
        !self.acks.is_empty()
    }

    #[must_use]
    pub const fn counts(&self) -> MemoryCounts {
        self.counts
    }

    #[must_use]
    pub const fn ack_latency(&self) -> Histogram {
        self.ack_latency
    }

    #[must_use]
    pub const fn applied(&self) -> Revision {
        self.applied
    }

    #[must_use]
    pub const fn committed(&self) -> Revision {
        self.committed
    }
}

impl Default for Memory {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects, clippy::assert_is_empty)]
mod tests;
