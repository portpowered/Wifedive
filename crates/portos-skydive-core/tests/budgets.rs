//! Metrics and budgets (spec 3.4, 3.5): the piano replay's counts, no allocation in any tick, and
//! tick and decode timing.
//!
//! Every replay here is the golden replay (core Task 7: `tests/support/golden.rs` on `sim::Replay`),
//! so the allocation rule runs over every golden recording: the public synthetic set always, the
//! private recordings when present (`support/private_goldens.rs`; the tests that need them skip
//! with one line otherwise).
//!
//! The counting allocator needs `unsafe impl GlobalAlloc`, which is why this crate mirrors the
//! workspace lints instead of inheriting `unsafe_code = "forbid"` (see `Cargo.toml`). It counts the
//! allocations of the thread that armed it, and only while the schedule's own code runs: the sim's
//! copy of each emitted effect is the driver's work and is bracketed out by the probe.
#![allow(
    unsafe_code,
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::assert_is_empty,
    clippy::print_stderr
)]

#[path = "support/checks.rs"]
mod checks;
#[path = "support/golden.rs"]
mod golden;
#[path = "support/norm.rs"]
mod norm;
#[path = "support/private_goldens.rs"]
mod private_goldens;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};
use std::time::Instant;

use golden::{Opts, Recording, at_dt, dt};
use portos_skydive_core::bounded::BumpArena;
use portos_skydive_core::effects::Effect;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::input::{InputKind, Source};
use portos_skydive_core::metrics::{BUCKETS, Metrics};
use portos_skydive_core::schedule::WIRE_ARENA;
use portos_skydive_core::sim::{FakeStore, Replay, Sent, TickProbe};
use portos_skydive_core::time::MonoTime;
use portos_skydive_core::wire::decode_text;
use portos_skydive_core::wire::types::{Out, ResultStatus};
use serde_json::Value;

// ---------------------------------------------------------------------------------------------
// The counting allocator
// ---------------------------------------------------------------------------------------------

thread_local! {
    /// Counting is on: between `before` and `after` of a tick, outside the sim's send callback.
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCS: Cell<u64> = const { Cell::new(0) };
    static STARTED: Cell<Option<Instant>> = const { Cell::new(None) };
    static TICK: RefCell<(usize, Vec<String>)> = const { RefCell::new((0, Vec::new())) };
    static TICKS: RefCell<Vec<Tick>> = const { RefCell::new(Vec::new()) };
}

/// What one tick took.
struct Tick {
    inputs: usize,
    /// The data-channel texts it decoded.
    texts: Vec<String>,
    allocs: u64,
    ns: u64,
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

/// Starts the tick's window. What `receive_text` allocated before it (the sim brackets those calls
/// with `resume`/`pause`) is already in `ALLOCS` and stays: it is the tick's.
fn before(inputs: usize, texts: &[String]) {
    COUNTING.set(false);
    TICK.set((inputs, texts.to_vec()));
    COUNTING.set(true);
    STARTED.set(Some(Instant::now()));
}

fn after() {
    COUNTING.set(false);
    let ns = STARTED.take().map_or(0, |t| t.elapsed().as_nanos() as u64);
    let (inputs, texts) = TICK.take();
    TICKS.with_borrow_mut(|v| v.push(Tick { inputs, texts, allocs: ALLOCS.get(), ns }));
    ALLOCS.set(0);
}

fn pause() {
    COUNTING.set(false);
}

fn resume() {
    COUNTING.set(true);
}

const PROBE: TickProbe = TickProbe { before, after, pause, resume };

/// The ticks the probed sims ran since the last call, in order.
fn take_ticks() -> Vec<Tick> {
    TICKS.with_borrow_mut(core::mem::take)
}

// ---------------------------------------------------------------------------------------------
// The recordings
// ---------------------------------------------------------------------------------------------

/// Every recording of every scenario under `root`, in scenario and manifest order.
fn recordings_in(root: &std::path::Path) -> Vec<Recording> {
    golden::scenario_names(root).iter().flat_map(|n| golden::scenario_in(root, n)).collect()
}

/// Every private recording, or `None` (the test skips) when they are absent.
fn recordings() -> Option<Vec<Recording>> {
    Some(recordings_in(&private_goldens::require()?))
}

/// The private piano recording, or `None` (the test skips) when it is absent.
fn piano() -> Option<Recording> {
    private_goldens::require()?;
    Some(golden::scenario("piano").into_iter().find(|r| r.id == "real-server-piano-151").unwrap())
}

/// A session that opens and then hears nothing, from the public synthetic set.
fn opened() -> Recording {
    let rec = golden::scenario_in(&golden::synthetic_dir(), "synthetic-click").into_iter().next().unwrap();
    opened_only(&rec)
}

fn is_in(l: &Value, ty: &str) -> bool {
    l["signal"] == "client_in" && l["type"] == ty
}

/// `rec` cut after its `session.created`: a session that opens and then hears nothing.
fn opened_only(rec: &Recording) -> Recording {
    let created = rec.lines.iter().position(|l| is_in(l, "session.created")).unwrap();
    Recording {
        scenario: rec.scenario.clone(),
        id: rec.id.clone(),
        lines: rec.lines[..=created].to_vec(),
        checks: Vec::new(),
        metrics: rec.metrics.clone(),
        server: Vec::new(),
    }
}

/// The replay of `rec` as `opts` says, with the tick probe on.
fn probed(rec: &Recording, opts: Opts) -> Replay {
    golden::run_with(rec, opts, |r| r.sim.probe = Some(PROBE)).replay
}

fn ms(n: u64) -> u64 {
    n * 1_000_000
}

fn percentile(sorted: &[u64], p: usize) -> u64 {
    sorted.get((sorted.len().saturating_sub(1)) * p / 100).copied().unwrap_or(0)
}

/// The scored replay and the R10 variant (commands past a hangup reach the core): between them,
/// every recorded message is decoded and applied.
const VARIANTS: [Opts; 2] = [Opts::SCORED, Opts { ignore_hangup: true, ..Opts::CORE }];

// ---------------------------------------------------------------------------------------------
// Metrics
// ---------------------------------------------------------------------------------------------

#[test]
fn piano_replay_metrics_show_83_acks_queued_and_15_results() {
    let Some(piano) = piano() else { return };
    let run = golden::run(&piano, Opts::CORE);
    let s = &run.replay.sim;
    // The recording ends with the user's stop.
    assert_eq!(s.schedule().phase(), Phase::Closed);
    let m = s.schedule().metrics();

    // The recording's 83 acknowledgements are all queued and sent: the golden replay hands the
    // user's stop over 5 ms before the recorded `session.close` (R5), and the close waits for the
    // commit of the last update, so its acknowledgement goes out first. Only one other effect is
    // dropped after the close.
    assert_eq!(m.ack_latency.count(), 83);
    assert_eq!(m.memory_acks, 83);
    assert_eq!(m.dropped_after_close, 1, "{m:?}");
    assert_eq!(m.results.total(), 15);
    assert_eq!(m.command_latency.count(), 15);
    assert!(m.results.by_status(ResultStatus::Succeeded) > 0);
    // Every wire result the sim saw is one counted.
    let sent_results = s.sent().iter().filter(|(_, e)| matches!(e, Sent::Wire { out: Out::CommandResult(_), .. })).count();
    assert_eq!(sent_results, 15);
    // History frames are the binary frames that left.
    let frames = s.sent().iter().filter(|(_, e)| matches!(e, Sent::Effect(Effect::WireHistory(_)))).count();
    assert_eq!(u64::from(m.history_frames), frames as u64);
    // Inputs by source: the transport sent the messages, the store its commits.
    assert!(m.inputs[Source::Transport.rank() as usize] > 0 && m.inputs[Source::Store.rank() as usize] >= 83);
    assert_eq!((m.nacks, m.interrupts, m.overruns), (0, 0, 0));
    assert_eq!(m.closes[0], 1, "the user stopped the session");
    // No bucket counts more than the histogram holds.
    assert_eq!(m.ack_latency.buckets.len(), BUCKETS);
    assert_eq!(m, s.schedule().metrics(), "a snapshot is a plain copy");
}

#[test]
fn metrics_count_rejections_nacks_interrupts_overruns_and_the_close() {
    use portos_skydive_core::input::{PhysicalInput, PhysicalKind, Scope};
    let mut run = golden::run(&opened(), Opts::CORE);
    let s = &mut run.replay.sim;
    assert_eq!(s.schedule().phase(), Phase::Open);
    let t0 = s.clock.next_tick(s.clock.last().unwrap().saturating_add_ns(1));
    let at = |n: u64| t0.saturating_add_ns(ms(n));
    s.push(at(100), InputKind::Physical(PhysicalInput { scope: Scope::Pointer, kind: PhysicalKind::Motion, at: at(100) }));
    s.run_until(at(300));
    s.schedule_mut().note_overrun();
    let m = s.schedule().metrics();
    assert_eq!((m.interrupts, m.overruns), (1, 1));
    assert_eq!(m.nacks, 1, "one frame passes while the real input is pending, and one NACK is sent for it: {m:?}");
    // A message the codec refuses is a rejection, counted by reason; an unknown type closes the
    // session with `protocol_error`.
    s.push_text(at(400), "{not json");
    s.push_text(at(450), r#"{"type":"no.such.type","event_id":"x"}"#);
    s.run_until(at(500));
    let m = s.schedule().metrics();
    assert_eq!((m.rejections[1], m.rejections[2]), (1, 1), "invalid_json, unknown_type");
    assert_eq!(m.closes[2], 1, "protocol_error");
}

// ---------------------------------------------------------------------------------------------
// Budgets
// ---------------------------------------------------------------------------------------------

/// The allocations of decoding `text` alone, in a fresh arena.
fn decode_allocs(text: &str) -> u64 {
    let mut arena = Box::new(BumpArena::<WIRE_ARENA>::new());
    ALLOCS.set(0);
    COUNTING.set(true);
    let _ = decode_text(text, &mut arena);
    COUNTING.set(false);
    ALLOCS.replace(0)
}

/// Spec 3.4: no allocation in the loop after session start, over every golden recording. Every
/// tick counts, from the first: the core allocates once, in `Schedule::new`, and the codec decodes
/// into the schedule's own buffers, so a tick that decodes data-channel text allocates nothing
/// either.
#[test]
fn no_tick_allocates_over_every_golden_recording() {
    let Some(recs) = recordings() else { return };
    let (ticks, with_text) = no_tick_allocates(&recs);
    assert!(recs.len() >= 30 && with_text > 1_000, "{} recordings, {with_text} ticks with text ({ticks} ticks)", recs.len());
}

/// The same rule over the public synthetic recordings, which always run.
#[test]
fn no_tick_allocates_over_the_synthetic_recordings() {
    let recs = recordings_in(&golden::synthetic_dir());
    let (_, with_text) = no_tick_allocates(&recs);
    assert!(recs.len() == 3 && with_text > 10, "{} recordings, {with_text} ticks with text", recs.len());
}

/// Replays `recs` with the tick probe on; fails on any tick that allocated. Ticks, and ticks with text.
fn no_tick_allocates(recs: &[Recording]) -> (usize, usize) {
    let (mut ticks, mut with_text, mut texts, mut total, mut worst) = (0usize, 0usize, 0usize, 0u64, Vec::new());
    for rec in recs {
        for opts in VARIANTS {
            let _ = probed(rec, opts);
            for t in take_ticks() {
                ticks += 1;
                with_text += usize::from(!t.texts.is_empty());
                texts += t.texts.len();
                total += t.allocs;
                if t.allocs > 0 {
                    worst.push(format!(
                        "{}/{}: {} allocations, {} inputs: {:.200}",
                        rec.scenario,
                        rec.id,
                        t.allocs,
                        t.inputs,
                        t.texts.join(" | ")
                    ));
                }
            }
        }
    }
    eprintln!(
        "allocation: {ticks} ticks over {} recordings, {with_text} with text ({texts} texts): {} ticks allocated, {total} allocations",
        recs.len(),
        worst.len()
    );
    assert!(worst.is_empty(), "{} ticks allocated:\n{}", worst.len(), worst.iter().take(10).cloned().collect::<Vec<_>>().join("\n"));
    (ticks, with_text)
}

/// The decode of every recorded text alone allocates nothing either, and how long it takes is
/// printed (run with `--release` for the budget's numbers).
#[test]
fn decoding_a_text_allocates_nothing_and_its_time_is_printed() {
    const ROUNDS: usize = 20;
    let Some(recs) = recordings() else { return };
    let mut texts = Vec::new();
    for rec in &recs {
        let _ = probed(rec, Opts::SCORED);
        texts.extend(take_ticks().into_iter().flat_map(|t| t.texts));
    }
    let allocs: u64 = texts.iter().map(|t| decode_allocs(t)).sum();
    let mut arena = Box::new(BumpArena::<WIRE_ARENA>::new());
    let mut per_text = Vec::with_capacity(texts.len());
    for t in &texts {
        let start = Instant::now();
        for _ in 0..ROUNDS {
            arena.reset();
            std::hint::black_box(decode_text(std::hint::black_box(t), &mut arena).ok());
        }
        per_text.push(start.elapsed().as_nanos() as u64 / ROUNDS as u64);
    }
    let mean = per_text.iter().sum::<u64>() / per_text.len() as u64;
    per_text.sort_unstable();
    let bytes = texts.iter().map(String::len).sum::<usize>() / texts.len();
    eprintln!(
        "decode over {} texts (mean {bytes} B): {allocs} allocations ({:.2} per text); mean {mean} ns, p50 {} ns, p99 {} ns, max {} ns per text ({})",
        texts.len(),
        allocs as f64 / texts.len() as f64,
        percentile(&per_text, 50),
        percentile(&per_text, 99),
        per_text.last().copied().unwrap_or(0),
        if cfg!(debug_assertions) { "debug build" } else { "release build" }
    );
    assert!(texts.len() > 1_000, "{} texts", texts.len());
    assert_eq!(allocs, 0, "decoding allocated");
}

#[test]
fn a_tick_with_no_input_is_under_a_millisecond() {
    let mut run = golden::run(&opened(), Opts::CORE);
    let s = &mut run.replay.sim;
    assert_eq!(s.schedule().phase(), Phase::Open);
    // Nothing more is coming: no capture marks, no messages. Every tick is one with no input.
    s.capture = None;
    s.probe = Some(PROBE);
    take_ticks();
    let mut t = s.clock.last().unwrap();
    for _ in 0..400 {
        t = s.clock.next_tick(t.saturating_add_ns(1));
        s.tick_at(t);
    }
    let ticks = take_ticks();
    assert_eq!(ticks.iter().map(|t| t.allocs).max(), Some(0), "an idle tick allocated");
    let mut idle: Vec<u64> = ticks.into_iter().skip(50).map(|t| t.ns).collect();
    assert_eq!(idle.len(), 350);
    idle.sort_unstable();
    let (p50, p99, max) = (percentile(&idle, 50), percentile(&idle, 99), idle.last().copied().unwrap_or(0));
    eprintln!("tick with no input: p50 {p50} ns, p99 {p99} ns, max {max} ns over {} ticks", idle.len());
    // Generous: the budget is p99 < 20 us in release (spec 3.4); a debug build with the invariant
    // checks on gets a millisecond for the typical tick.
    assert!(p50 < 1_000_000, "p50 {p50} ns");
    // The worst of 350 is a scheduling hiccup at most: far above any real tick, far below a missed one.
    assert!(max < 50_000_000, "max {max} ns");
}

/// Informative: time per input over every golden recording, from each tick's time divided by its
/// inputs (a tick applies every input through its owner's `on_input`, then runs the updates).
#[test]
fn per_input_time_over_all_goldens_is_printed() {
    let mut per_input = Vec::new();
    let Some(recs) = recordings() else { return };
    for rec in &recs {
        let _ = probed(rec, Opts::SCORED);
        for t in take_ticks() {
            if t.inputs > 0 {
                per_input.push(t.ns / t.inputs as u64);
            }
        }
    }
    assert!(recs.len() >= 20, "{} recordings", recs.len());
    per_input.sort_unstable();
    eprintln!(
        "per input over {} recordings and {} ticks with inputs: p50 {} ns, p99 {} ns, max {} ns (spec 3.4: p99 < 50 us in release)",
        recs.len(),
        per_input.len(),
        percentile(&per_input, 50),
        percentile(&per_input, 99),
        per_input.last().copied().unwrap_or(0)
    );
}

/// The metrics are plain counts: nothing in the snapshot is a string, an id or content.
#[test]
fn the_snapshot_is_fixed_size_and_copy() {
    fn is_copy<T: Copy>() {}
    is_copy::<Metrics>();
    assert!(core::mem::size_of::<Metrics>() <= 640);
}

/// A tick that starts more than a tick after the deadline the schedule asked for is late, by how much
/// is a histogram: the core sees it itself (the driver's `note_overrun` stays for what it alone sees).
#[test]
fn a_tick_that_starts_late_is_counted_by_the_core_with_how_late() {
    let mut run = golden::run(&opened(), Opts::CORE);
    let s = &mut run.replay.sim;
    s.capture = None;
    let t0 = s.clock.next_tick(s.clock.last().unwrap().saturating_add_ns(1));
    // A tick owes work at the stop's deadline; the loop wakes 15 ms after it.
    s.push(t0.saturating_add_ns(ms(100)), InputKind::UserStop);
    s.run_until(t0.saturating_add_ns(ms(100)));
    let due = s.schedule().deadline().unwrap();
    let before = s.schedule().metrics();
    assert_eq!(before.late_ticks, 0, "every tick so far was on time");
    s.tick_at(due.saturating_add_ns(15_000_000));
    let m = s.schedule().metrics();
    assert_eq!(m.late_ticks, 1);
    assert_eq!(m.lateness.count(), 1);
    assert_eq!(m.lateness.buckets[4], 1, "15 ms is in the 20 ms bucket");
    assert_eq!(m.overruns, 0, "the driver reported nothing");
}

/// Every counter means "sent": an acknowledgement the close rule drops is not in `memory_acks`. A
/// close waits for the commit of an update in flight, so none is dropped (`AckRevTracksState`).
#[test]
fn an_ack_in_flight_at_the_stop_is_sent_before_the_close() {
    let Some(rec) = piano() else { return };
    // A slow store: a commit arrives after the close that the user asked for while it was in flight.
    let updates: Vec<MonoTime> = rec.lines.iter().filter(|l| is_in(l, "memory.update")).map(|l| at_dt(dt(l))).collect();
    let stop = updates[5].saturating_add_ns(ms(20));
    let run = golden::run_with(&rec, Opts::CORE, |r| {
        r.sim.attach_store(FakeStore::new(40));
        r.sim.push(stop, InputKind::UserStop);
    });
    let s = &run.replay.sim;
    let m = s.schedule().metrics();
    let acks_sent = s.sent().iter().filter(|(_, e)| matches!(e, Sent::Wire { out: Out::MemoryUpdated(_), .. })).count();
    assert_eq!(u64::from(m.memory_acks), acks_sent as u64, "acks counted are acks sent");
    assert_eq!(m.ack_latency.count(), u64::from(m.memory_acks), "every ack queued is sent, {m:?}");
    assert!(acks_sent > 0);
    assert_eq!(m.encode_dropped, 0);
    let frames = s.sent().iter().filter(|(_, e)| matches!(e, Sent::Effect(Effect::WireHistory(_)))).count();
    assert_eq!(u64::from(m.history_frames), frames as u64, "frames counted are frames sent");
}
