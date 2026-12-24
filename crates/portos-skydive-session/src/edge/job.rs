//! The job thread (`skydive-job`): chunk assembly (core spec 4.3, 7).
//!
//! The loop hands it `ChunkPut` and `ChunkDrop` through a [`JobSink`] and nothing else does, so a
//! chunked update cannot be crowded out by other work. A server sends an update's chunks back to
//! back, so the path absorbs one largest update arriving in a single burst: the store holds 8 MiB
//! and a chunk is at most 32,768 decoded bytes, so 255 chunks, and one more: [`SLOTS`] (256) buffers
//! of [`SLOT_BYTES`], allocated once at start (about 8 MiB).
//!
//! Slots pass between the threads by index. Free ones are bits in a lock-free set ([`FreeSlots`]);
//! filled ones go loop to job over a bounded channel (the primitive the rings are built on). A slot
//! is locked only by the thread that holds its index, so the locks never contend.
//!
//! Chunks are decoded before the loop (perf review C1): on the transport pump, a [`ChunkDecoder`]
//! recognises a `memory.update` chunk, takes a free index, `try_lock`s the slot, decodes the chunk's
//! base64 into it and hands the loop a fixed-size `InputKind::ChunkReady` in the chunk's place on
//! the transport ring. The loop never holds the text. Memory answers with a `ChunkPut` of
//! `JobRef::Slot`, which this sink passes on to the job as it is, or a `ChunkRelease`, which frees
//! the slot. A chunk the decoder does not take (no free slot, bad base64, not a well-formed chunk)
//! stays a text, and the loop handles it as before: the core refuses it, or the loop takes a free
//! index here and decodes it itself. Neither side blocks: no free index is a refusal (a
//! `RingFull(Job)` that closes `CLIENT_OVERLOADED`), and a `try_lock` that fails (it cannot, by this
//! protocol) is counted ([`JobStats::contended`]) and refused too. Nothing on the loop's side
//! allocates (`tests/alloc.rs`).
//!
//! The job answers on the job ring with `InputKind::Assembled` (the header of the update the chunks
//! made). The store takes a finished buffer with [`Assemblies::take`]. No large decodes happen here:
//! the reference caps every event at 65,536 bytes.

use std::io;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use portos_skydive_core::bounded::BumpArena;
use portos_skydive_core::effects::{Effect, JobRef};
use portos_skydive_core::input::{Assembled, ChunkReady, InputKind};
use portos_skydive_core::overflow::{Overflow, OverflowSource};
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::systems::memory::CHUNK_BYTES_MAX;
use portos_skydive_core::wire::types::In;
use portos_skydive_core::wire::types::{RejectReason, Rejected, TaskQuery};
use portos_skydive_core::wire::{EVENT_MAX, decode_base64, decode_text, decode_update_header};

use super::lane::{JoinError, Spawned, deliver, spawn};
use super::{EffectSink, Refused};
use crate::rings::InRing;

/// Chunk buffers: 255 chunks of a largest update (the store's 8 MiB at 32,768 bytes a chunk) and one more.
pub const SLOTS: usize = 256;
/// A buffer's size: the most decoded bytes a chunk has (the core refuses a chunk over it).
pub const SLOT_BYTES: usize = CHUNK_BYTES_MAX as usize;
/// The job thread's name.
pub const THREAD_NAME: &str = "skydive-job";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The chunk assemblies' buffers. The job owns them while they build; a `StorePut` of `Assembly(n)`
/// moves the finished buffer to the store ([`Self::take`], core spec 4.3).
#[derive(Debug, Clone, Default)]
pub struct Assemblies(Arc<Mutex<Vec<Assembly>>>, Arc<AtomicU64>);

/// One assembly's number and the bytes joined so far.
type Assembly = (u32, Vec<u8>);

impl Assemblies {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Moves assembly `n`'s bytes out (to the store); `None` if there is no such assembly.
    #[must_use]
    pub fn take(&self, n: u32) -> Option<Vec<u8>> {
        let mut all = lock(&self.0);
        let at = all.iter().position(|(m, _)| *m == n)?;
        Some(all.swap_remove(at).1)
    }

    /// Holds the assemblies' lock, so the job thread stops at its next chunk until the guard is
    /// dropped: for tests of a job that cannot keep up.
    #[cfg(any(test, feature = "test-util"))]
    pub fn stall(&self) -> MutexGuard<'_, Vec<Assembly>> {
        lock(&self.0)
    }

    /// Chunks the job has finished with (counted after each one is applied).
    #[must_use]
    pub fn chunks_done(&self) -> u64 {
        self.1.load(Ordering::Acquire)
    }

    /// Assemblies holding bytes now.
    #[must_use]
    pub fn len(&self) -> usize {
        lock(&self.0).len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn free(&self, n: u32) {
        lock(&self.0).retain(|(m, _)| *m != n);
    }

    /// Appends chunk `index` of assembly `n` (index 0 starts it afresh).
    fn append(&self, n: u32, index: u8, bytes: &[u8]) {
        let mut all = lock(&self.0);
        if index == 0 {
            all.retain(|(m, _)| *m != n);
        }
        if let Some((_, buf)) = all.iter_mut().find(|(m, _)| *m == n) {
            buf.extend_from_slice(bytes);
        } else if index == 0 {
            all.push((n, bytes.to_vec()));
        }
    }

    fn header(&self, n: u32, tasks: &TaskQuery) -> Result<portos_skydive_core::wire::types::UpdateHeader, Rejected> {
        let all = lock(&self.0);
        match all.iter().find(|(m, _)| *m == n) {
            Some((_, buf)) => decode_update_header(buf, tasks),
            None => Err(Rejected::new(RejectReason::MissingField("data"))),
        }
    }
}

/// What a filled slot, or a drop, asks of the job.
struct Filled {
    /// The slot holding the chunk's bytes, none for a drop.
    slot: Option<u32>,
    kind: Kind,
    index: u8,
    count: u8,
    assembly: u32,
    len: usize,
    tasks: TaskQuery,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A chunk; its decoded bytes are in the slot.
    Chunk,
    /// A chunk whose base64 did not decode.
    Bad,
    /// Assembly `assembly` is broken, stalled or refused.
    Drop,
}

type Slots = Arc<Vec<Mutex<Box<[u8]>>>>;

/// Slots per word of the bitmap.
const WORD_BITS: usize = u64::BITS as usize;

/// The free slots: one bit each, set when free. Taken by the decoder (the pump) and by the loop's
/// sink, given back by the job and by the sink. Lock-free and allocation-free after start.
#[derive(Debug)]
pub struct FreeSlots {
    words: Box<[AtomicU64]>,
    n: usize,
    /// Free now (for tests and the report).
    free: AtomicUsize,
}

impl FreeSlots {
    /// `n` slots, all free.
    fn new(n: usize) -> Self {
        let words = (0..n.div_ceil(WORD_BITS))
            .map(|w| {
                let bits = n.saturating_sub(w * WORD_BITS).min(WORD_BITS);
                AtomicU64::new(if bits == WORD_BITS { u64::MAX } else { (1u64 << bits) - 1 })
            })
            .collect();
        Self { words, n, free: AtomicUsize::new(n) }
    }

    /// A free slot, now the caller's; `None` when every slot is in use.
    fn take(&self) -> Option<u32> {
        for (w, word) in self.words.iter().enumerate() {
            let mut bits = word.load(Ordering::Acquire);
            while bits != 0 {
                let bit = bits.trailing_zeros();
                match word.compare_exchange_weak(bits, bits & !(1u64 << bit), Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => {
                        self.free.fetch_sub(1, Ordering::Relaxed);
                        return u32::try_from(w * WORD_BITS).ok()?.checked_add(bit);
                    }
                    Err(now) => bits = now,
                }
            }
        }
        None
    }

    /// Gives slot `s` back. A slot that is out of range, or already free, is ignored.
    fn give(&self, s: u32) {
        let Ok(s) = usize::try_from(s) else { return };
        let Some(word) = self.words.get(s / WORD_BITS) else { return };
        let bit = 1u64 << (s % WORD_BITS);
        if word.fetch_or(bit, Ordering::AcqRel) & bit == 0 {
            self.free.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Slots free now.
    #[must_use]
    pub fn available(&self) -> usize {
        self.free.load(Ordering::Relaxed)
    }

    /// Slots in all.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.n
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.n == 0
    }
}

/// Decodes `memory.update` chunks into job slots before the loop (the pump's side of the lane).
/// Cheap to clone: every clone shares the slots.
#[derive(Clone)]
pub struct ChunkDecoder {
    slots: Slots,
    free: Arc<FreeSlots>,
    stats: Arc<JobStats>,
}

impl ChunkDecoder {
    /// `text`'s chunk, decoded into a free slot, if `text` is a well-formed `memory.update` chunk
    /// whose base64 decodes to 1..=32,768 bytes and a slot is free; `None` leaves `text` to the loop,
    /// which refuses or decodes it as it always did.
    #[must_use]
    pub fn decode(&self, text: &str) -> Option<ChunkReady> {
        // Cheap scans first: only a chunk is worth parsing.
        if text.len() > EVENT_MAX || !text.contains("\"chunk\"") || !text.contains("memory.update") {
            return None;
        }
        let arena = &mut BumpArena::<0>::new();
        let In::MemoryUpdate(m) = decode_text(text, arena).ok()? else { return None };
        let c = m.chunk.filter(|_| m.update.is_none())?;
        if !(1..=CHUNK_BYTES_MAX).contains(&c.len) {
            return None;
        }
        let data = c.data.slice(text, arena)?;
        let slot = self.free.take()?;
        let decoded = self.fill(slot, data);
        if decoded != usize::try_from(c.len).ok() {
            self.free.give(slot);
            return None;
        }
        Some(ChunkReady { update_id: c.update_id, index: c.index, count: c.count, len: c.len, slot })
    }

    /// Decodes `data` into slot `slot`, which the caller holds: the decoded length, `None` if the
    /// base64 is bad or the slot is busy (which the protocol rules out; counted).
    fn fill(&self, slot: u32, data: &str) -> Option<usize> {
        let cell = self.slots.get(usize::try_from(slot).ok()?)?;
        let Ok(mut buf) = cell.try_lock() else {
            self.stats.contended.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        decode_base64(data, &mut buf)
    }

    /// Gives back the slot of a decoded chunk the loop will never see (its ring refused it).
    pub fn release(&self, slot: u32) {
        self.free.give(slot);
    }

    /// The free slots, for tests.
    #[must_use]
    pub fn free(&self) -> &FreeSlots {
        &self.free
    }
}

/// What the job lane counted, for the session's report.
#[derive(Debug, Default)]
pub struct JobStats {
    /// Times the loop found a slot it owned locked, which the slot protocol rules out; each one was
    /// refused (`CLIENT_OVERLOADED`). Zero in every test.
    pub contended: AtomicU64,
}

/// The loop's way to the job thread (`Sinks::job`). The job thread ends when it is dropped.
pub struct JobSink {
    slots: Slots,
    free: Arc<FreeSlots>,
    filled: SyncSender<Filled>,
    stats: Arc<JobStats>,
}

impl JobSink {
    /// Hands `f` to the job. A refusal (the filled queue is full or the job is gone) loses the slot
    /// index `f` carries: that is fine, because the refusal closes the session (`CLIENT_OVERLOADED`)
    /// and no slot is needed again.
    fn send_filled(&self, f: Filled) -> Result<(), Refused> {
        super::lane::offer(&self.filled, f, OverflowSource::JobQueue, self.slots.len().saturating_mul(2))
    }

    /// A chunk: a free slot, its base64 decoded into it.
    fn chunk(&self, assembly: u32, index: u8, count: u8, body: &str, tasks: TaskQuery) -> Result<(), Refused> {
        let slot = self.free.take().ok_or(Refused::Overflow(Overflow::full(OverflowSource::JobSlots, self.slots.len())))?;
        // From here on a refusal loses `slot`, which is fine: the session closes (`send_filled`).
        let Some(cell) = self.slots.get(usize::try_from(slot).unwrap_or(usize::MAX)) else { return Err(Refused::Unavailable) };
        // The loop owns this slot, so this never contends; if it does, the protocol is broken.
        let Ok(mut buf) = cell.try_lock() else {
            self.stats.contended.fetch_add(1, Ordering::Relaxed);
            return Err(Refused::Unavailable);
        };
        // `None` when the base64 is bad or decodes to more than the slot holds.
        let len = decode_base64(body, &mut buf);
        drop(buf);
        let (kind, len) = len.map_or((Kind::Bad, 0), |n| (Kind::Chunk, n));
        self.send_filled(Filled { slot: Some(slot), kind, index, count, assembly, len, tasks })
    }
}

impl EffectSink for JobSink {
    fn send(&mut self, e: Emitted<'_>) -> Result<(), Refused> {
        match e {
            Emitted::Body { effect: Effect::ChunkPut { assembly, index, count, tasks, .. }, body } => {
                self.chunk(assembly, index, count, body, tasks)
            }
            // Decoded before the loop: the slot already holds the bytes.
            Emitted::Effect { effect: Effect::ChunkPut { assembly, index, count, data: JobRef::Slot { slot, len }, tasks }, .. } => {
                let len = usize::try_from(len).unwrap_or(usize::MAX);
                self.send_filled(Filled { slot: Some(slot), kind: Kind::Chunk, index, count, assembly, len, tasks })
            }
            Emitted::Effect { effect: Effect::ChunkRelease { slot }, .. } => {
                self.free.give(slot);
                Ok(())
            }
            Emitted::Effect { effect: Effect::ChunkDrop { assembly }, .. } => {
                self.send_filled(Filled { slot: None, kind: Kind::Drop, index: 0, count: 0, assembly, len: 0, tasks: TaskQuery::default() })
            }
            // A chunk whose bytes did not come with it cannot be assembled: the update would never
            // be acknowledged, so the loop closes the session.
            Emitted::Effect { effect: Effect::ChunkPut { .. }, .. } => Err(Refused::Unavailable),
            Emitted::Wire { .. } | Emitted::Body { .. } | Emitted::Effect { .. } => Ok(()),
        }
    }
}

/// What the job needs from the rest of the driver.
pub struct JobDeps {
    /// Where `Assembled` goes (the loop's job ring).
    pub job_ring: InRing<InputKind>,
    pub assemblies: Assemblies,
    /// How many chunk buffers (`SLOTS` for a session; fewer in a test of an overrun).
    pub slots: usize,
}

/// The job thread, running.
pub struct JobLane {
    thread: Spawned<()>,
    stats: Arc<JobStats>,
    decoder: ChunkDecoder,
}

impl JobLane {
    /// Starts the job thread and allocates its chunk buffers, and returns it with the loop's sink.
    ///
    /// # Errors
    /// The OS could not start the thread.
    pub fn spawn(deps: JobDeps) -> io::Result<(Self, JobSink)> {
        let n = deps.slots.max(1);
        let slots: Slots = Arc::new((0..n).map(|_| crate::edge::prepared_mutex(vec![0u8; SLOT_BYTES].into_boxed_slice())).collect());
        let free = Arc::new(FreeSlots::new(n));
        // Room for every buffer filled, and for the drops between them.
        let (filled, work) = sync_channel::<Filled>(n.saturating_mul(2));
        let stats = Arc::new(JobStats::default());
        let (job_slots, job_free) = (Arc::clone(&slots), Arc::clone(&free));
        let thread = spawn(THREAD_NAME, move |_exit| {
            // Ends when the loop's sink (the only sender) is dropped.
            for f in work {
                if !serve(&deps, &job_slots, &job_free, &f) {
                    return;
                }
            }
        })?;
        let decoder = ChunkDecoder { slots: Arc::clone(&slots), free: Arc::clone(&free), stats: Arc::clone(&stats) };
        let sink = JobSink { slots, free, filled, stats: Arc::clone(&stats) };
        Ok((Self { thread, stats, decoder }, sink))
    }

    /// The pump's way to decode chunks into this lane's slots ([`ChunkDecoder`]).
    #[must_use]
    pub fn decoder(&self) -> ChunkDecoder {
        self.decoder.clone()
    }

    /// What the lane counted, for the session's report.
    #[must_use]
    pub fn stats(&self) -> Arc<JobStats> {
        Arc::clone(&self.stats)
    }

    /// Times the loop found a slot it owned locked ([`JobStats::contended`]).
    #[must_use]
    pub fn contended(&self) -> u64 {
        self.stats.contended.load(Ordering::Relaxed)
    }

    /// Waits for the thread, which ends once the loop's sink is gone: drop it first.
    ///
    /// # Errors
    /// [`JoinError`] when it did not end within `within`, or panicked.
    pub fn join(self, within: Duration) -> Result<(), JoinError> {
        self.thread.join_within(within)
    }
}

/// Applies one filled slot (or drop), hands the slot back; `false` when the loop is gone.
fn serve(d: &JobDeps, slots: &Slots, free: &FreeSlots, f: &Filled) -> bool {
    let alive = match f.kind {
        Kind::Drop => {
            d.assemblies.free(f.assembly);
            true
        }
        Kind::Chunk | Kind::Bad => {
            let cell = f.slot.and_then(|s| slots.get(usize::try_from(s).ok()?));
            let guard = cell.map(|c| c.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
            let data = guard.as_deref().and_then(|b| b.get(..f.len)).unwrap_or(&[]);
            let alive = chunk(d, f, data);
            // Unlock before the index goes back: the loop's next `try_lock` of this slot must not
            // find it still held (it would count as contended and close the session).
            drop(guard);
            alive
        }
    };
    d.assemblies.1.fetch_add(1, Ordering::Release);
    if let Some(s) = f.slot {
        free.give(s);
    }
    alive
}

fn chunk(d: &JobDeps, f: &Filled, data: &[u8]) -> bool {
    if f.kind == Kind::Chunk {
        d.assemblies.append(f.assembly, f.index, data);
    } else {
        d.assemblies.free(f.assembly);
    }
    if f.index.saturating_add(1) != f.count {
        return true;
    }
    let header =
        if f.kind == Kind::Chunk { d.assemblies.header(f.assembly, &f.tasks) } else { Err(Rejected::new(RejectReason::BadField("data"))) };
    deliver(&d.job_ring, InputKind::Assembled(Assembled { assembly: f.assembly, header }))
}
