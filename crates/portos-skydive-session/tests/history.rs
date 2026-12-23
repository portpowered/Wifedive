//! History through the real store thread, frame pool and transport sink, with the test as the
//! link: it takes what the sink sends and reports the data channel's room (`Inbound::Buffered`)
//! honestly, `taken` being the frames it really took.
//!
//! Requests come faster than their frames can be sent and pile up past the pool's cap: the pool
//! never pushes an announced frame out, so every response it took arrives whole and in order, the
//! ones that did not fit are answered with an empty range (`history_failed`), and once the link has
//! taken everything History's credit is full again.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_skydive_core::schedule::Schedule;
use portos_skydive_core::systems::history::{DEFAULT_CREDIT, FRAME_COST};
use portos_skydive_core::wire::archive::archive_pages;
use portos_skydive_core::wire::history::decode_frame;
use portos_skydive_session::clock::SessionClock;
use portos_skydive_session::edge::transport::{Counts, TransportCounts, TransportSink};
use portos_skydive_session::edge::{Assemblies, FramePool, LoopClock, OsClock, Sinks, StoreDeps, StoreLane, StoreStats};
use portos_skydive_session::rings::{Rings, Senders};
use portos_skydive_session::run_loop::{Loop, LoopReport};
use portos_skydive_transport::transport::{Inbound, Outbound};
use serde_json::{Value, json};
use support::{CREATED, LIMIT, cfg_at};

/// `session.created`'s revision in [`CREATED`].
const REV: u64 = 11_144;
/// Updates the history is built from, and the noise in each.
const UPDATES: u64 = 6;
const NOISE: usize = 60_000;
/// Requests sent at once, before the link takes anything.
const REQUESTS: u64 = 12;
/// The pool's cap: a few responses, not all of them.
const CAP: usize = 600_000;
/// Frames History may send on a full credit and no report.
const FULL: u32 = DEFAULT_CREDIT / FRAME_COST;
const JOIN: Duration = Duration::from_secs(5);

/// The loop with the real store thread and transport sink; the job lane is not needed (no chunks).
struct Rig {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<LoopReport>>,
    store: Option<StoreLane>,
    tx: Senders,
    link: Receiver<Outbound>,
    stats: Arc<StoreStats>,
    counts: Arc<Counts>,
    /// Frames taken from the link so far, and the ones before the current phase's.
    taken: u32,
}

impl Rig {
    fn start() -> Self {
        let clock: Arc<dyn LoopClock> = Arc::new(OsClock::new(SessionClock::sample()));
        let (tx, rings) = Rings::new(&clock);
        let pool = FramePool::with_cap(CAP);
        let (store, store_sink) =
            StoreLane::spawn(StoreDeps { store_ring: tx.store.clone(), assemblies: Assemblies::new(), pool: pool.clone() }).unwrap();
        let (link_tx, link) = sync_channel(4_096);
        let counts = Arc::new(Counts::default());
        let sinks = Sinks {
            transport: Box::new(TransportSink::new(link_tx, Arc::clone(&counts), pool)),
            store: Box::new(store_sink),
            ..Sinks::discard()
        };
        let lp = Loop::new(Schedule::new(cfg_at(clock.now())), clock, rings, sinks);
        let stop = Arc::new(AtomicBool::new(false));
        let thread = Some(lp.spawn(Arc::clone(&stop)).unwrap());
        let stats = store.stats();
        let rig = Self { stop, thread, store: Some(store), tx, link, stats, counts, taken: 0 };
        rig.tx.transport.send(Inbound::ChannelOpen { at: Instant::now() }).unwrap();
        rig.text(CREATED);
        rig
    }

    fn text(&self, t: &str) {
        self.tx.transport.send(Inbound::Text(t.into())).unwrap();
    }

    fn request(&self, r: u64) {
        let origin = REV + UPDATES;
        self.text(
            &json!({"type":"memory.history.request","event_id":format!("evt:h{r}"),"origin_revision":origin,"page_index":0,
                "stream":"gzip-binary-v1"})
            .to_string(),
        );
    }

    /// The next frame on the link, `(page, chunk_index, chunk_count)`; texts are skipped. With
    /// `report`, the link tells the loop it took it and has its whole buffer free again.
    fn next_frame(&mut self, report: bool) -> (u64, u32, u32) {
        let end = Instant::now() + LIMIT;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if let Outbound::Binary(f) = self.link.recv_timeout(left).expect("a frame before the deadline") {
                self.taken += 1;
                if report {
                    self.tx.transport.send(Inbound::Buffered { free: DEFAULT_CREDIT, taken: self.taken }).unwrap();
                }
                let h = decode_frame(&f).unwrap();
                return (h.page, h.chunk_index, h.chunk_count);
            }
        }
    }

    /// Waits for the `n` acknowledgements of the updates.
    fn acks(&self, n: usize) {
        let mut got = 0;
        let end = Instant::now() + LIMIT;
        while got < n {
            let left = end.saturating_duration_since(Instant::now());
            match self.link.recv_timeout(left).expect("the acknowledgements") {
                Outbound::Text(t) => got += usize::from(serde_json::from_str::<Value>(&t).unwrap()["type"] == "memory.updated"),
                Outbound::Binary(_) => panic!("no history was asked for yet"),
                _ => {}
            }
        }
    }

    fn finish(mut self) -> (LoopReport, TransportCounts) {
        self.stop.store(true, Ordering::Release);
        let report = self.thread.take().unwrap().join().expect("the loop did not panic");
        self.store.take().unwrap().join(JOIN).expect("the store thread ended");
        (report, self.counts.snapshot())
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Some(s) = self.store.take() {
            let _ = s.join(JOIN);
        }
    }
}

fn update_obj(n: u64) -> Value {
    json!({"update_id":format!("upd:{n}"),"base_revision":REV + n - 1,"next_task_id":1,"upsert_tasks":[],"delete_task_ids":[],
        "upsert_items":[{"id":format!("i{n}"),"created":n,"text":noise(n, NOISE)}],"upsert_files":[],"delete_file_ids":[]})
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

/// The frames of one whole response from `frames`, starting at `at`: pages `0..pages`, each with
/// every chunk in order. Returns where the next response starts.
fn whole_response(frames: &[(u64, u32, u32)], at: usize, pages: u64) -> usize {
    let mut i = at;
    for page in 0..pages {
        let count = frames.get(i).unwrap_or_else(|| panic!("page {page} missing at frame {i}")).2;
        for chunk in 0..count {
            assert_eq!(frames.get(i), Some(&(page, chunk, count)), "frame {i}: a page arrives whole and in order");
            i += 1;
        }
    }
    i
}

#[test]
fn requests_past_the_pool_cap_get_empty_ranges_and_every_answered_page_arrives_whole() {
    let mut rig = Rig::start();
    let objs: Vec<Value> = (1..=UPDATES).map(update_obj).collect();
    for o in &objs {
        rig.text(&json!({"type":"memory.update","event_id":format!("evt:{}", o["update_id"]),"update":o}).to_string());
    }
    rig.acks(objs.len());
    let bodies: Vec<String> = objs.iter().map(Value::to_string).collect();
    let pages = u64::try_from(archive_pages(bodies.iter().map(String::as_bytes)).len()).unwrap();

    // Every request at once, and no report from the link: History sends what its first credit
    // allows, and the rest piles up in the pool until it is full.
    for r in 0..REQUESTS {
        rig.request(r);
    }
    let end = Instant::now() + LIMIT;
    while rig.stats.snapshots.load(Ordering::Acquire) < REQUESTS {
        assert!(Instant::now() < end, "the store served every request");
        std::thread::sleep(Duration::from_millis(2)); // a poll interval inside a deadline loop
    }
    let failed = rig.stats.history_failed.load(Ordering::Acquire);
    let answered = REQUESTS - failed;
    assert!(failed >= 1 && answered >= 2, "some fit and some did not: {answered} answered, {failed} refused");

    // Now the link takes everything, reporting as it goes.
    let mut frames = Vec::new();
    let mut at = 0;
    for _ in 0..answered {
        while frames.len() <= at || !frames_cover(&frames, at, pages) {
            frames.push(rig.next_frame(true));
        }
        at = whole_response(&frames, at, pages);
    }
    assert_eq!(at, frames.len(), "only the answered responses' frames");
    let per_response = u32::try_from(frames.len() / usize::try_from(answered).unwrap()).unwrap();
    assert!(per_response > FULL, "a response is more than one credit's frames: {per_response}");
    println!("{answered} responses of {per_response} frames sent whole, {failed} answered with no frames");

    // Credit is full again: a new request gets a full credit's frames with no report at all.
    rig.request(REQUESTS);
    for _ in 0..FULL {
        rig.next_frame(false);
    }
    // The rest of it, on reports.
    rig.tx.transport.send(Inbound::Buffered { free: DEFAULT_CREDIT, taken: rig.taken }).unwrap();
    for _ in FULL..per_response {
        rig.next_frame(true);
    }
    let (report, counts) = rig.finish();
    assert!(report.close_reason.is_none(), "{:?}", report.close_reason);
    let sent = u64::try_from(frames.len()).unwrap() + u64::from(per_response);
    assert_eq!((counts.frames_sent, counts.frames_missing), (sent, 0));
    assert_eq!(u64::from(report.schedule.metrics().history_frames), sent);
}

/// Whether `frames` from `at` hold a whole response yet (every page's last chunk).
fn frames_cover(frames: &[(u64, u32, u32)], at: usize, pages: u64) -> bool {
    frames[at..].iter().filter(|(_, i, n)| i + 1 == *n).count() >= usize::try_from(pages).unwrap()
}
