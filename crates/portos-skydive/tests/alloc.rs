//! The loop's job and store sinks allocate nothing (core spec 3.4, 4.3): after a warm-up, a chunk
//! (`JobSink::send` of a `ChunkPut`), a put of held text and of an assembly, and a history request
//! (`StoreSink::send` of a `StorePut` and a `Snapshot`) make no allocation on the calling thread;
//! nor does the transport sink sending the history frames the store built (`WireHistory`), whether
//! the pool lets it at once or is busy and the frames go at the next tick's `flush`.
//!
//! The counting allocator needs `unsafe impl GlobalAlloc`, which is why this crate mirrors the
//! workspace lints instead of inheriting `unsafe_code = "forbid"` (see `Cargo.toml`). It counts only
//! the allocations of the thread that armed it, and only inside the `send` calls: the job and store
//! threads allocate as they like.
#![allow(unsafe_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::{Duration, Instant};

use portos_skydive::clock::SessionClock;
use portos_skydive::edge::job::SLOTS;
use portos_skydive::edge::transport::{Counts, TransportSink};
use portos_skydive::edge::{Assemblies, EffectSink, FramePool, JobDeps, JobLane, LoopClock, OsClock, StoreDeps, StoreLane};
use portos_skydive::rings::{RingRx, Rings};
use portos_skydive_core::bounded::{BumpArena, TextRef};
use portos_skydive_core::effects::{Effect, FrameRef, JobRef, TextAt};
use portos_skydive_core::ids::Revision;
use portos_skydive_core::input::{FrameRange, InputKind};
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::wire::types::{TaskQuery, TextSpan};
use portos_skydive_transport::transport::Outbound;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCS: Cell<u64> = const { Cell::new(0) };
}

struct Counting;

fn note() {
    // `try_with`: the allocator also runs while a thread starts and ends.
    let _ = COUNTING.try_with(|c| {
        if c.get() {
            let _ = ALLOCS.try_with(|n| n.set(n.get() + 1));
        }
    });
}

// SAFETY: every call is forwarded unchanged to `System`, which upholds the `GlobalAlloc` contract;
// the counting only reads and writes const-initialized thread-locals and never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        note();
        // SAFETY: `l` is the caller's layout, passed through.
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        note();
        // SAFETY: as in `alloc`.
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        note();
        // SAFETY: `p` and `l` are the caller's, from this allocator, passed through.
        unsafe { System.realloc(p, l, new) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // SAFETY: `p` and `l` are the caller's, from this allocator, passed through.
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Allocations `f` makes on this thread.
fn allocs_in<T>(f: impl FnOnce() -> T) -> (T, u64) {
    ALLOCS.set(0);
    COUNTING.set(true);
    let out = f();
    COUNTING.set(false);
    (out, ALLOCS.get())
}

/// Standard base64 with padding.
fn b64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = c.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= c.len() { char::from(ABC[(n >> (18 - 6 * i) & 63) as usize]) } else { '=' });
        }
    }
    out
}

/// An update object of about `len` bytes.
fn update(n: u64, len: usize) -> String {
    format!(
        r#"{{"update_id":"upd:{n}","base_revision":{n},"next_task_id":1,"upsert_tasks":[],"delete_task_ids":[],"upsert_items":[{{"id":"i{n}","created":{n},"text":"{}"}}],"upsert_files":[],"delete_file_ids":[]}}"#,
        "x".repeat(len)
    )
}

/// Waits for `want` answers on `ring`, returning them.
fn answers(ring: &mut RingRx<InputKind>, want: usize) -> Vec<InputKind> {
    let end = Instant::now() + Duration::from_secs(10);
    let mut got = Vec::new();
    while got.len() < want {
        assert!(Instant::now() < end, "answers before the deadline: {got:?}");
        match ring.try_next() {
            Some(s) => got.push(s.item),
            None => std::thread::yield_now(),
        }
    }
    got
}

/// The transport sink on a link the test drains: it sends the frames the store built, as the loop
/// does.
struct Frames {
    sink: TransportSink,
    link: Receiver<Outbound>,
    counts: Arc<Counts>,
    pool: FramePool,
    sent: u64,
}

impl Frames {
    fn new(pool: &FramePool) -> Self {
        let (link, rx) = sync_channel(64);
        let counts = Arc::new(Counts::default());
        Self { sink: TransportSink::new(link, Arc::clone(&counts), pool.clone()), link: rx, counts, pool: pool.clone(), sent: 0 }
    }

    /// Sends `range` and checks that, after warm-up, it allocated nothing. In odd rounds the store
    /// holds the pool while they are announced: they wait, and the next tick's flush sends them.
    fn send(&mut self, range: FrameRange, round: u32) {
        let arena = BumpArena::<16>::new();
        let busy = round % 2 == 1;
        let hold = busy.then(|| self.pool.hold());
        let (ok, allocs) = allocs_in(|| {
            (range.first..range.first + range.count)
                .map(|index| self.sink.send(Emitted::Effect { effect: Effect::WireHistory(FrameRef { index }), arena: arena.read() }))
                .all(|r| r.is_ok())
        });
        assert!(ok, "round {round}");
        if round > 0 {
            assert_eq!(allocs, 0, "round {round}: sending history frames allocated");
        }
        if busy {
            assert_eq!(self.link.try_iter().count(), 0, "round {round}: a busy pool holds the frames back");
            drop(hold);
            let (result, allocs) = allocs_in(|| self.sink.flush());
            assert_eq!(result, Ok(()));
            assert_eq!(allocs, 0, "round {round}: the next tick's flush allocated");
        }
        let on_link: Vec<Outbound> = self.link.try_iter().collect();
        assert_eq!(on_link.len(), range.count as usize, "round {round}");
        assert!(on_link.iter().all(|o| matches!(o, Outbound::Binary(f) if !f.is_empty())));
        self.sent += u64::from(range.count);
    }

    /// Every frame was sent once and freed.
    fn check(&self) {
        assert_eq!((self.counts.snapshot().frames_sent, self.counts.snapshot().frames_missing), (self.sent, 0));
        assert_eq!((self.pool.released(), self.pool.len()), (self.sent, 0), "every frame sent was freed");
        assert!(self.pool.busy() >= 3, "the busy rounds found the pool held");
    }
}

/// Puts `first` and `first + 1` answered in order, and the snapshot between them: its answer comes
/// from the encoder thread, so it may come after the later put's. Returns the snapshot's frames.
fn frames_between_puts(got: &[InputKind], first: u64) -> FrameRange {
    match got {
        [InputKind::StoreCommitted(a), InputKind::HistoryFrames(f), InputKind::StoreCommitted(b)]
        | [InputKind::StoreCommitted(a), InputKind::StoreCommitted(b), InputKind::HistoryFrames(f)]
            if f.count > 0 && (a.0, b.0) == (first, first + 1) =>
        {
            *f
        }
        _ => panic!("{got:?}"),
    }
}

#[test]
fn the_job_store_and_frame_sinks_allocate_nothing_after_warm_up() {
    let clock: Arc<dyn LoopClock> = Arc::new(OsClock::new(SessionClock::sample()));
    let (tx, mut rings) = Rings::new(&clock);
    let assemblies = Assemblies::new();
    let (job, mut job_sink) = JobLane::spawn(JobDeps { job_ring: tx.job.clone(), assemblies: assemblies.clone(), slots: SLOTS }).unwrap();
    let pool = FramePool::new();
    let (store, mut store_sink) =
        StoreLane::spawn(StoreDeps { store_ring: tx.store.clone(), assemblies: assemblies.clone(), pool: pool.clone() }).unwrap();
    let mut frames = Frames::new(&pool);
    let stats = store.stats();
    let arena = Box::new(BumpArena::<64>::new());
    let held = JobRef::Text { at: TextAt::Held(TextRef(0)), span: TextSpan::new(0, 0) };

    // A chunk of the most a chunk holds (32,768 decoded bytes) and an update object near an event's cap.
    let chunk = b64(update(0, 32_768 - 220).as_bytes());
    let put = update(0, 60_000);
    for round in 0..6u32 {
        let r = u64::from(round);
        let (results, allocs) = allocs_in(|| {
            [
                job_sink.send(Emitted::Body {
                    effect: Effect::ChunkPut { assembly: round, index: 0, count: 1, data: held, tasks: TaskQuery::default() },
                    body: &chunk,
                }),
                store_sink.send(Emitted::Body { effect: Effect::StorePut { revision: Revision(2 * r), update: held }, body: &put }),
                store_sink.send(Emitted::Effect {
                    effect: Effect::Snapshot { origin_revision: Revision(2 * r), page: 0, legacy: false },
                    arena: arena.read(),
                }),
            ]
        });
        assert_eq!(results, [Ok(()); 3], "round {round}");
        if round > 0 {
            assert_eq!(allocs, 0, "round {round}: a chunk, a put and a history request allocated on the loop's thread");
        }
        // The chunk is assembled; then its assembly is put (the store takes the job's buffer).
        assert!(matches!(answers(&mut rings.job, 1)[..], [InputKind::Assembled(_)]));
        let (result, allocs) = allocs_in(|| {
            store_sink.send(Emitted::Effect {
                effect: Effect::StorePut { revision: Revision(2 * r + 1), update: JobRef::Assembly(round) },
                arena: arena.read(),
            })
        });
        assert_eq!(result, Ok(()));
        if round > 0 {
            assert_eq!(allocs, 0, "round {round}: a put of an assembly allocated");
        }
        let range = frames_between_puts(&answers(&mut rings.store, 3), 2 * r);
        // The history response's frames go on the link from the pool, as the loop sends them.
        frames.send(range, round);
    }
    frames.check();
    assert_eq!(stats.committed.load(std::sync::atomic::Ordering::Acquire), 12);
    assert_eq!(stats.contended.load(std::sync::atomic::Ordering::Acquire), 0);
    assert_eq!(job.contended(), 0);
    drop((job_sink, store_sink));
    job.join(Duration::from_secs(5)).unwrap();
    let mem = store.join(Duration::from_secs(5)).unwrap();
    assert_eq!(mem.revisions().len(), 12);
}

#[test]
fn sending_ink_copies_raw_arena_bytes_without_allocating() {
    use portos_skydive::edge::overlay::OverlayThread;
    use portos_skydive::rings::{InRing, Policy};
    use portos_skydive_core::ids::{Epoch, IdStr};
    use portos_skydive_core::wire::types::{Command, Ink, Points};

    let (window, _) = overlay_fake::Window::new(false);
    let mut lane = OverlayThread::start_fake(overlay_fake::RECT, overlay_fake::maps(), window).unwrap();
    let time: Arc<dyn LoopClock> = Arc::new(OsClock::new(SessionClock::sample()));
    let (reports, _rx) = InRing::<InputKind>::new(2, 1, Policy::Fail, time.clone());
    let mut sink = lane.take_sink(reports, time);
    let mut arena = BumpArena::<256>::new();
    let tool = Some(arena.alloc_str("pen").unwrap());
    let color = Some(arena.alloc_str("red").unwrap());
    let raw: Vec<_> = [[30.0_f32, 40.0], [55.0, 47.0]].iter().flat_map(|p| p.iter().copied().flat_map(f32::to_le_bytes)).collect();
    let points = Points(arena.alloc(&raw).unwrap());
    let cmd =
        Command::Ink(Ink { tool, points, gesture: None, color, style: portos_skydive_core::wire::types::InkStyle::default(), text: None });
    let effect = Effect::Execute { id: IdStr::new("ink").unwrap(), cmd, epoch: Epoch(0) };
    let (sent, allocations) = allocs_in(|| sink.send(Emitted::Effect { effect, arena: arena.read() }));
    assert!(sent.is_ok());
    assert_eq!(allocations, 0);
}

mod overlay_fake;
