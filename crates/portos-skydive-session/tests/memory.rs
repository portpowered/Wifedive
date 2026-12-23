//! The job and store threads under the real loop (wire Task 9): the piano's 84 memory updates are
//! all acknowledged, each `memory.updated` after its `StoreCommitted` (I6) and quickly; a chunked
//! update is assembled by the job; a 200 KiB history request round-trips through the store thread,
//! which builds and encodes the page.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::too_many_lines)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::Revision;
use portos_skydive_core::schedule::{Emitted, Schedule};
use portos_skydive_core::time::{ClockMap, MonoTime, Now};
use portos_skydive_core::wire::history::{FRAME_HEADER_LEN, decode_frame};
use portos_skydive_session::clock::SessionClock;
use portos_skydive_session::edge::job::SLOTS;
use portos_skydive_session::edge::store::STORE_BYTES;
use portos_skydive_session::edge::{
    Assemblies, Discard, EffectSink, FramePool, JobDeps, JobLane, LoopClock, MemStore, OsClock, Refused, Sinks, StoreDeps, StoreLane,
    StoreStats,
};
use portos_skydive_session::rings::{Rings, Senders};
use portos_skydive_session::run_loop::{Loop, LoopReport};
use portos_skydive_transport::transport::Inbound;
use serde_json::{Value, json};
use support::{CREATED, LIMIT, cfg_at};

const REV: u64 = 11_144;
/// One loop at a time. Without it the parallel tests share the CPU with the 8 MiB burst and the
/// latency test's p99 exceeded 15 ms in 2 of 6 runs; with it, 10.3-10.8 ms in every run.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
const JOIN: Duration = Duration::from_secs(5);

/// What the transport sink saw.
enum Seen {
    /// A data-channel text, with how many puts the store had committed and how many ticks the loop
    /// had started when the loop sent it.
    Wire { committed: u64, tick: u64, text: String },
    /// A `WireHistory` frame, read from the pool.
    Frame(Vec<u8>),
}

/// The transport lane: what the loop sends, read on the loop thread.
struct Tap {
    tx: SyncSender<Seen>,
    stats: Arc<StoreStats>,
    pool: FramePool,
    ticks: Arc<AtomicU64>,
}

impl EffectSink for Tap {
    fn send(&mut self, e: Emitted<'_>) -> Result<(), Refused> {
        let seen = match e {
            Emitted::Wire { text, .. } => Seen::Wire {
                committed: self.stats.committed.load(Ordering::Acquire),
                tick: self.ticks.load(Ordering::Acquire),
                text: text.to_owned(),
            },
            Emitted::Effect { effect: Effect::WireHistory(f), .. } => {
                // The transport edge tries a busy pool again next tick; this tap has no next tick, so it
                // tries again now. A frame that is not held is a refusal.
                let frame = loop {
                    if let Ok(frame) = self.pool.get(f.index) {
                        break frame;
                    }
                    std::hint::spin_loop();
                };
                Seen::Frame(frame.ok_or(Refused::Unavailable)?)
            }
            Emitted::Body { .. } | Emitted::Effect { .. } => return Ok(()),
        };
        self.tx.try_send(seen).map_err(|_| Refused::Unavailable)
    }
}

/// The session clock, counting the loop's ticks (each tick samples it once, first), with a gate:
/// while a test holds it, the loop waits at the start of its next tick.
struct Gated {
    inner: OsClock,
    ticks: Arc<AtomicU64>,
    gate: std::sync::Mutex<()>,
}

impl Gated {
    fn new() -> Self {
        Self { inner: OsClock::new(SessionClock::sample()), ticks: Arc::default(), gate: std::sync::Mutex::new(()) }
    }

    /// The loop starts no tick until the guard is dropped.
    fn hold(&self) -> std::sync::MutexGuard<'_, ()> {
        self.gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn ticks(&self) -> u64 {
        self.ticks.load(Ordering::Acquire)
    }
}

impl LoopClock for Gated {
    fn now(&self) -> MonoTime {
        self.inner.now()
    }
    fn map(&self) -> ClockMap {
        self.inner.map()
    }
    fn sleep_until(&self, deadline: MonoTime) {
        self.inner.sleep_until(deadline);
    }
    fn wake(&self) {
        self.inner.wake();
    }
    fn sleep_until_woken(&self, deadline: MonoTime) -> bool {
        self.inner.sleep_until_woken(deadline)
    }
    fn timer_fallbacks(&self) -> u64 {
        self.inner.timer_fallbacks()
    }
    fn sample(&self) -> Now {
        drop(self.hold());
        self.ticks.fetch_add(1, Ordering::AcqRel);
        self.inner.sample()
    }
}

/// The loop on the real clock with the real job and store threads behind it.
struct Wired {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<LoopReport>>,
    job: Option<JobLane>,
    store: Option<StoreLane>,
    tx: Senders,
    seen: Receiver<Seen>,
    stats: Arc<StoreStats>,
    pool: FramePool,
    assemblies: Assemblies,
    _turn: std::sync::MutexGuard<'static, ()>,
}

impl Wired {
    fn start() -> Self {
        Self::start_with(FramePool::new(), SLOTS)
    }

    fn start_with(pool: FramePool, slots: usize) -> Self {
        Self::start_on(pool, slots, MemStore::new())
    }

    fn start_on(pool: FramePool, slots: usize, memory: MemStore) -> Self {
        Self::start_clocked(pool, slots, memory, &Arc::new(Gated::new()))
    }

    /// On a clock the test can hold at the start of a tick.
    fn start_gated() -> (Self, Arc<Gated>) {
        let gated = Arc::new(Gated::new());
        (Self::start_clocked(FramePool::new(), SLOTS, MemStore::new(), &gated), gated)
    }

    fn start_clocked(pool: FramePool, slots: usize, memory: MemStore, gated: &Arc<Gated>) -> Self {
        let turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let ticks = Arc::clone(&gated.ticks);
        let clock: Arc<dyn LoopClock> = gated.clone();
        let (mut tx, rings) = Rings::new(&clock);
        let assemblies = Assemblies::new();
        let (job, job_sink) = JobLane::spawn(JobDeps { job_ring: tx.job.clone(), assemblies: assemblies.clone(), slots }).unwrap();
        // As the session's pump does: chunks are decoded into the job's slots as they are sent.
        tx.transport = tx.transport.clone().with_chunks(job.decoder());
        let (store, store_sink) =
            StoreLane::spawn_with(StoreDeps { store_ring: tx.store.clone(), assemblies: assemblies.clone(), pool: pool.clone() }, memory)
                .unwrap();
        let stats = store.stats();
        let (seen_tx, seen) = sync_channel(4_096);
        let sinks = Sinks {
            transport: Box::new(Tap { tx: seen_tx, stats: Arc::clone(&stats), pool: pool.clone(), ticks }),
            executor: Box::new(Discard),
            capture: Box::new(Discard),
            overlay: Box::new(Discard),
            store: Box::new(store_sink),
            job: Box::new(job_sink),
            ui: Box::new(Discard),
        };
        let lp = Loop::new(Schedule::new(cfg_at(clock.now())), clock, rings, sinks);
        let stop = Arc::new(AtomicBool::new(false));
        let thread = Some(lp.spawn(Arc::clone(&stop)).unwrap());
        let w = Self { stop, thread, job: Some(job), store: Some(store), tx, seen, stats, pool, assemblies, _turn: turn };
        w.tx.transport.send(Inbound::ChannelOpen { at: Instant::now() }).unwrap();
        w.text(CREATED);
        w
    }

    fn text(&self, t: &str) {
        self.tx.transport.send(Inbound::Text(t.into())).unwrap();
    }

    /// The next `memory.updated`: its update id, revision, and the puts committed when it was sent.
    fn next_ack(&self) -> (String, u64, u64) {
        self.ack_within(LIMIT).expect("an acknowledgement before the deadline")
    }

    /// Like `next_ack`; `None` when none came within `within`.
    fn ack_within(&self, within: Duration) -> Option<(String, u64, u64)> {
        let end = Instant::now() + within;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let Seen::Wire { committed, text, .. } = self.seen.recv_timeout(left).ok()? else {
                continue;
            };
            let v: Value = serde_json::from_str(&text).unwrap();
            if v["type"] == "memory.updated" {
                assert_eq!(v["outcome"], "committed", "{text}");
                return Some((v["update_id"].as_str().unwrap().to_owned(), v["revision"].as_u64().unwrap(), committed));
            }
        }
    }

    /// Stops the loop, then the lanes (they end with the loop's sinks), joining every thread.
    fn finish(mut self) -> (LoopReport, MemStore) {
        self.stop.store(true, Ordering::Release);
        let report = self.thread.take().unwrap().join().expect("the loop did not panic");
        let store = self.store.take().unwrap().join(JOIN).expect("the store thread ended");
        self.job.take().unwrap().join(JOIN).expect("the job thread ended");
        (report, store)
    }
}

impl Drop for Wired {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Some(s) = self.store.take() {
            let _ = s.join(JOIN);
        }
        if let Some(j) = self.job.take() {
            let _ = j.join(JOIN);
        }
    }
}

fn update_obj(n: u64, text: &str) -> Value {
    json!({"update_id":format!("upd:{n}"),"base_revision":REV + n - 1,"next_task_id":1,"upsert_tasks":[],"delete_task_ids":[],
        "upsert_items":[{"id":format!("i{n}"),"created":n,"text":text}],"upsert_files":[],"delete_file_ids":[]})
}

fn update_text(n: u64, text: &str) -> String {
    json!({"type":"memory.update","event_id":format!("evt:u{n}"),"update":update_obj(n, text)}).to_string()
}

/// Text gzip cannot shrink much: hex of a linear congruential sequence.
fn noise(seed: u64, len: usize) -> String {
    use std::fmt::Write;
    let mut x = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    let mut s = String::with_capacity(len);
    while s.len() < len {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        write!(s, "{:016x}", x >> 1).unwrap();
    }
    s.truncate(len);
    s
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

fn p99(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[(v.len() * 99).div_ceil(100) - 1]
}

/// Sends twice the piano's 84 updates one at a time, checks each acknowledgement (order, I6) and what
/// the store wrote, and returns the acknowledgement latency's 99th percentile.
fn ack_latency_p99_over_168_updates() -> Duration {
    let w = Wired::start();
    let mut latencies = Vec::new();
    // Twice the piano's 84, so the 99th percentile is not just the slowest sample.
    for n in 1..=168u64 {
        let sent = Instant::now();
        w.text(&update_text(n, "note"));
        let (id, revision, committed) = w.next_ack();
        latencies.push(sent.elapsed());
        assert_eq!((id, revision), (format!("upd:{n}"), REV + n), "acknowledged in update order");
        assert!(committed >= n, "I6: update {n} was acknowledged when the store had committed only {committed}");
    }
    assert_eq!(w.stats.contended.load(Ordering::Acquire), 0);
    let (report, store) = w.finish();
    assert_eq!(report.counters.server_errors, 0);
    assert_eq!(store.revisions().iter().map(|r| r.0).collect::<Vec<_>>(), (REV + 1..=REV + 168).collect::<Vec<_>>());
    let objs: Vec<Value> = store.bodies().iter().map(|b| serde_json::from_slice(b).unwrap()).collect();
    assert_eq!(objs[83], update_obj(84, "note"), "the store holds the update object as sent");
    p99(latencies)
}

#[test]
fn the_pianos_84_updates_are_each_acknowledged_after_their_commit_and_quickly() {
    let p = ack_latency_p99_over_168_updates();
    println!("ack latency p99 over 168 updates: {p:?}");
    // The regular suite verifies ordering and commit-before-ack under load.
    // The dedicated release test below enforces the 15 ms acceptance.
}

/// The acceptance (wire Task 9): ack latency p99 at most 15 ms offline. Run it alone, in release:
/// `cargo test --release -p portos-skydive-session --test memory ack_latency_p99_is_within_15_ms_in_release -- --ignored --nocapture`.
#[test]
#[ignore = "the 15 ms acceptance: run alone in release with --ignored --nocapture"]
fn ack_latency_p99_is_within_15_ms_in_release() {
    let p = ack_latency_p99_over_168_updates();
    println!("ack latency p99 over 168 updates: {p:?}");
    assert!(p <= Duration::from_millis(15), "ack latency p99 {p:?}");
}

#[test]
fn updates_sent_in_bursts_are_acknowledged_in_order_each_after_its_commit() {
    let w = Wired::start();
    // The core queues at most 16 acknowledgements (`memory::ACKS`): bursts of 12.
    for burst in 0..7u64 {
        let first = burst * 12 + 1;
        for n in first..first + 12 {
            w.text(&update_text(n, "note"));
        }
        for n in first..first + 12 {
            let (id, revision, committed) = w.next_ack();
            assert_eq!((id, revision), (format!("upd:{n}"), REV + n));
            assert!(committed >= n, "I6: update {n} acknowledged with only {committed} committed");
        }
    }
    let (report, store) = w.finish();
    assert_eq!(store.revisions().len(), 84);
    assert!(report.close_reason.is_none(), "{:?}", report.close_reason);
}

#[test]
fn a_chunked_update_is_assembled_by_the_job_and_written_by_the_store() {
    let w = Wired::start();
    let obj = update_obj(1, &noise(7, 90_000));
    let body = serde_json::to_vec(&obj).unwrap();
    let parts: Vec<&[u8]> = body.chunks(32_768).collect();
    assert_eq!(parts.len(), 3);
    for (i, part) in parts.iter().enumerate() {
        let chunk = json!({"type":"memory.update","event_id":format!("evt:c{i}"),
            "chunk":{"update_id":"upd:1","index":i,"count":parts.len(),"data":b64(part)}});
        w.text(&chunk.to_string());
    }
    let (id, revision, committed) = w.next_ack();
    assert_eq!((id.as_str(), revision, committed), ("upd:1", REV + 1, 1));
    assert!(w.assemblies.is_empty(), "the store took the job's buffer");
    let (_, store) = w.finish();
    assert_eq!(store.bodies().len(), 1);
    assert_eq!(&*store.bodies()[0], &body[..], "the store wrote the joined body");
}

#[test]
fn a_200_kib_history_request_round_trips_through_the_store_thread() {
    let w = Wired::start();
    // Five updates of 40 KB noise: 200 KB of items the page is built from.
    for n in 1..=5u64 {
        w.text(&update_text(n, &noise(n, 40_000)));
        let (id, _, _) = w.next_ack();
        assert_eq!(id, format!("upd:{n}"));
    }
    w.tx.transport.send(Inbound::Buffered { free: u32::MAX, taken: 0 }).unwrap();
    let origin = REV + 5;
    w.text(
        &json!({"type":"memory.history.request","event_id":"evt:h","origin_revision":origin,"page_index":0,"stream":"gzip-binary-v1"})
            .to_string(),
    );

    // Pages 0 (tasks), 1 (files) and 2 (items): wait for the last chunk of each.
    let end = Instant::now() + LIMIT;
    let (mut frames, mut last) = (Vec::new(), 0);
    while last < 3 {
        let left = end.saturating_duration_since(Instant::now());
        if let Seen::Frame(f) = w.seen.recv_timeout(left).expect("the history frames before the deadline") {
            let h = decode_frame(&f).unwrap();
            last += usize::from(h.chunk_index + 1 == h.chunk_count);
            frames.push((h, f));
        }
    }
    for (i, (h, f)) in frames.iter().enumerate() {
        assert_eq!(h.origin.0, origin);
        if h.chunk_index == 0 {
            assert_eq!(&f[FRAME_HEADER_LEN..FRAME_HEADER_LEN + 2], &[0x1f, 0x8b], "frame {i}: a gzip stream starts each page");
        }
    }
    let pages: Vec<u64> = frames.iter().map(|(h, _)| h.page).collect();
    assert!(pages.windows(2).all(|p| p[0] <= p[1]), "frames in page order: {pages:?}");
    let items: Vec<_> = frames.iter().filter(|(h, _)| h.page == 2).collect();
    assert!(items.len() >= 2, "200 KB of noise is more than one 32 KiB frame");
    assert!(items.iter().enumerate().all(|(i, (h, _))| h.chunk_index as usize == i), "chunks in order");
    assert_eq!(w.stats.snapshots.load(Ordering::Acquire), 1);
    assert_eq!(w.pool.len(), frames.len());
    let (report, _) = w.finish();
    assert!(report.close_reason.is_none(), "{:?}", report.close_reason);
}

/// `body` as chunks of `size` raw bytes: the `memory.update` chunk events of update `n`.
fn chunk_texts(n: u64, body: &[u8], size: usize) -> Vec<String> {
    let parts: Vec<&[u8]> = body.chunks(size).collect();
    parts
        .iter()
        .enumerate()
        .map(|(i, part)| {
            json!({"type":"memory.update","event_id":format!("evt:c{n}.{i}"),
                "chunk":{"update_id":format!("upd:{n}"),"index":i,"count":parts.len(),"data":b64(part)}})
            .to_string()
        })
        .collect()
}

/// Sends `body` as chunks of `size` raw bytes, as `memory.update` chunk events for update `n`, all at
/// once. Returns how many chunks that is.
fn send_chunked(w: &Wired, n: u64, body: &[u8], size: usize) -> usize {
    let texts = chunk_texts(n, body, size);
    for t in &texts {
        w.text(t);
    }
    texts.len()
}

/// Update `n`'s object as JSON of exactly `total` bytes.
fn body_of(n: u64, total: usize) -> Vec<u8> {
    let bare = serde_json::to_vec(&update_obj(n, "")).unwrap().len();
    let body = serde_json::to_vec(&update_obj(n, &noise(n, total - bare))).unwrap();
    assert_eq!(body.len(), total);
    body
}

#[test]
fn a_full_8_mib_update_sent_in_one_burst_is_assembled_committed_and_acknowledged() {
    let w = Wired::start();
    // 255 chunks of the most a chunk holds: the largest update the count allows.
    let body = body_of(1, 255 * 32_768);
    assert_eq!(send_chunked(&w, 1, &body, 32_768), 255);
    let (id, revision, committed) = w.next_ack();
    assert_eq!((id.as_str(), revision, committed), ("upd:1", REV + 1, 1));
    assert_eq!(w.job.as_ref().unwrap().contended(), 0, "the loop never found a slot it owned locked");
    assert_eq!(w.stats.contended.load(Ordering::Acquire), 0);
    let (report, store) = w.finish();
    assert!(report.close_reason.is_none(), "{:?}", report.close_reason);
    assert_eq!(&*store.bodies()[0], &body[..]);
}

/// Head-of-line blocking (perf review C1): a largest update's 255 chunks and a command batch behind
/// them all reach the loop's ring before it next ticks. The loop never holds a chunk's text, so the
/// batch is answered within two ticks; when every chunk went through the 128 KiB hold, about two a
/// tick, it waited about 140.
#[test]
fn a_command_batch_right_after_a_255_chunk_burst_is_answered_within_two_ticks() {
    let (w, clock) = Wired::start_gated();
    let body = body_of(1, 255 * 32_768);
    let texts = chunk_texts(1, &body, 32_768);
    // A ready batch on no capture: answered in the tick it is applied, without the executor.
    let batch = json!({"type":"computer.commands","event_id":"evt:b1","batch_seq":1,"updates":[
        {"op":"ready","command_id":"c1","command":{"type":"computer.press","key":"a"},"input_video_capture_ntp_ms":1}]})
    .to_string();
    let held = clock.hold();
    for t in &texts {
        w.text(t);
    }
    w.text(&batch);
    let before = clock.ticks();
    drop(held);
    let end = Instant::now() + LIMIT;
    let answered = loop {
        let left = end.saturating_duration_since(Instant::now());
        if let Seen::Wire { tick, text, .. } = w.seen.recv_timeout(left).expect("the batch's result before the deadline")
            && text.contains("\"results\"")
            && text.contains("\"c1\"")
        {
            break tick;
        }
    };
    let waited = answered - before;
    println!("batch after a 255-chunk burst answered in tick {waited} after the loop could see it");
    assert!(waited <= 2, "the batch waited {waited} ticks behind the chunks");
    // The update is still assembled, written and acknowledged.
    let (id, revision, _) = w.next_ack();
    assert_eq!((id.as_str(), revision), ("upd:1", REV + 1));
    let (report, store) = w.finish();
    assert!(report.close_reason.is_none(), "{:?}", report.close_reason);
    assert_eq!(&*store.bodies()[0], &body[..]);
}

#[test]
fn one_chunk_past_the_chunk_buffers_with_a_job_that_cannot_keep_up_closes_overloaded() {
    // Ten chunk buffers.
    let w = Wired::start_with(FramePool::new(), 10);
    let body = body_of(1, 11 * 1_000);
    // The job stops at its first chunk, whose buffer it keeps until it is applied.
    let stall = w.assemblies.stall();
    assert_eq!(send_chunked(&w, 1, &body, 1_000), 11);
    let end = Instant::now() + LIMIT;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if let Seen::Wire { text, .. } = w.seen.recv_timeout(left).expect("session.close before the deadline")
            && text.contains("session.close")
        {
            break;
        }
    }
    drop(stall);
    let (report, store) = w.finish();
    assert_eq!(
        report.close_reason,
        Some(portos_skydive_core::input::bus::CloseReason::ClientOverloaded(portos_skydive_core::overflow::Overflow::full(
            portos_skydive_core::overflow::OverflowSource::JobSlots,
            10
        )))
    );
    assert!(store.bodies().is_empty(), "the update was not written");
}

#[test]
fn a_chunked_update_of_many_chunks_during_a_history_request_completes_without_closing() {
    let w = Wired::start();
    for n in 1..=5u64 {
        w.text(&update_text(n, &noise(n, 40_000)));
        w.next_ack();
    }
    w.tx.transport.send(Inbound::Buffered { free: u32::MAX, taken: 0 }).unwrap();
    w.text(
        &json!({"type":"memory.history.request","event_id":"evt:h","origin_revision":REV + 5,"page_index":0,"stream":"gzip-binary-v1"})
            .to_string(),
    );
    let body = body_of(6, 60_000);
    let chunks = send_chunked(&w, 6, &body, 8_192);
    assert!(chunks > 4, "a burst of chunks: {chunks}");
    let Some((id, revision, _)) = w.ack_within(Duration::from_secs(3)) else {
        let (report, _) = w.finish();
        panic!("no ack: {:?} {:?}", report.close_reason, report.close_detail);
    };
    assert_eq!((id.as_str(), revision), ("upd:6", REV + 6));
    let (report, store) = w.finish();
    assert!(report.close_reason.is_none(), "{:?}", report.close_reason);
    assert_eq!(store.bodies().len(), 6);
    assert_eq!(&*store.bodies()[5], &body[..]);
}

#[test]
fn a_response_past_the_pool_cap_is_answered_with_no_frames_and_the_session_goes_on() {
    let w = Wired::start_with(FramePool::with_cap(64), SLOTS);
    w.text(&update_text(1, &noise(1, 30_000)));
    w.next_ack();
    w.text(
        &json!({"type":"memory.history.request","event_id":"evt:h","origin_revision":REV + 1,"page_index":0,"stream":"gzip-binary-v1"})
            .to_string(),
    );
    let end = Instant::now() + LIMIT;
    while w.stats.history_failed.load(Ordering::Acquire) == 0 {
        assert!(Instant::now() < end, "the request failed");
        std::thread::yield_now();
    }
    assert!(w.pool.is_empty());
    // The session still works: the next update is acknowledged.
    w.text(&update_text(2, "after"));
    assert_eq!(w.next_ack().0, "upd:2");
    let (report, _) = w.finish();
    assert!(report.close_reason.is_none(), "{:?}", report.close_reason);
}

#[test]
fn an_update_past_the_store_cap_fails_closes_store_unreadable_and_gets_no_ack() {
    // Start 100 KB under the cap, as a long-lived store would be, rather than sending 64 MiB.
    let mut memory = MemStore::new();
    memory.put(Revision(1), Arc::from(vec![b' '; STORE_BYTES - 100_000])).unwrap();
    let w = Wired::start_on(FramePool::new(), SLOTS, memory);
    let text = noise(9, 60_000);
    let mut acked = 0u64;
    let mut n = 1;
    loop {
        w.text(&update_text(n, &text));
        match w.ack_within(Duration::from_secs(2)) {
            Some((id, _, _)) => {
                assert_eq!(id, format!("upd:{n}"));
                acked += 1;
                n += 1;
                assert!(n < 10, "the store never filled");
            }
            None => break,
        }
    }
    assert_eq!(acked, 1, "one 60 KB update fits under the cap and the next does not");
    assert_eq!(w.stats.failed.load(Ordering::Acquire), 1);
    assert_eq!(w.stats.committed.load(Ordering::Acquire), acked, "the failed update was not committed");
    let (report, store) = w.finish();
    assert_eq!(report.close_reason, Some(portos_skydive_core::input::bus::CloseReason::StoreUnreadable));
    assert_eq!(store.revisions().len() as u64, acked + 1);
    assert!(store.bytes() <= STORE_BYTES);
    assert!(store.bytes() + 60_000 > STORE_BYTES, "it failed because it was full");
}

/// Run in release: `cargo test --release -p portos-skydive-session --test memory -- --ignored --nocapture`.
/// Prints the loop's tick times (the whole session: the startup ticks are in the p99, the burst is
/// in the max) while a 255-chunk update arrives, in one burst or `per_tick` chunks at a time.
fn tick_times_with_a_255_chunk_update(per_tick: usize) {
    let w = Wired::start();
    let body = body_of(1, 255 * 32_768);
    let parts: Vec<&[u8]> = body.chunks(32_768).collect();
    let texts: Vec<String> = parts
        .iter()
        .enumerate()
        .map(|(i, part)| {
            json!({"type":"memory.update","event_id":format!("evt:c{i}"),
                "chunk":{"update_id":"upd:1","index":i,"count":parts.len(),"data":b64(part)}})
            .to_string()
        })
        .collect();
    let mut sent = 0;
    while sent < texts.len() {
        let upto = (sent + per_tick).min(texts.len());
        for t in &texts[sent..upto] {
            w.text(t);
        }
        sent = upto;
        let end = Instant::now() + LIMIT;
        while usize::try_from(w.assemblies.chunks_done()).unwrap() < sent {
            assert!(Instant::now() < end, "the job applied the chunks");
            std::thread::yield_now();
        }
    }
    w.next_ack();
    let (report, _) = w.finish();
    assert!(report.close_reason.is_none(), "{:?}", report.close_reason);
    let t = &report.stats.tick_times;
    println!(
        "{per_tick} chunks per tick: {} ticks, tick time p50 {} us, p99 {} us, max {} us",
        t.count(),
        t.p50_ns() / 1_000,
        t.p99_ns() / 1_000,
        t.max_ns() / 1_000
    );
}

#[test]
#[ignore = "a measurement: run in release with --ignored --nocapture"]
fn tick_times_for_a_255_chunk_update_in_one_burst() {
    tick_times_with_a_255_chunk_update(255);
}

#[test]
#[ignore = "a measurement: run in release with --ignored --nocapture"]
fn tick_times_for_a_255_chunk_update_8_chunks_per_tick() {
    tick_times_with_a_255_chunk_update(8);
}
