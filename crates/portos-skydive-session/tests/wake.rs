//! Answers go out the moment what they answer arrives (core spec 3.3): a ring sender wakes the
//! loop, which runs an extra tick at once instead of waiting up to 5 ms for its next boundary.
//!
//! Each test runs the loop on a [`ManualClock`] that wakes and never moves the time once the call
//! is open, so every tick after that runs at the instant the input arrived: a command result or a
//! `memory.updated` that needs a boundary never comes, and the test fails at its deadline.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portos_skydive_core::schedule::{Emitted, Schedule};
use portos_skydive_core::time::{ClockMap, NtpMs};
use portos_skydive_core::wire::types::{Out, ResultStatus};
use portos_skydive_input::command::Button;
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::InputEpoch;
use portos_skydive_input::executor::{Config, FixedMap};
use portos_skydive_input::fake::{FakeSink, SinkEvent, SinkLog};
use portos_skydive_session::edge::input::{InputLane, InstantMap};
use portos_skydive_session::edge::job::SLOTS;
use portos_skydive_session::edge::{
    Assemblies, Discard, EffectSink, FramePool, JobDeps, JobLane, LoopClock, ManualClock, MemStore, Refused, Sinks, StoreDeps, StoreLane,
};
use portos_skydive_session::rings::Rings;
use portos_skydive_session::run_loop::Loop;
use portos_skydive_transport::transport::Inbound;
use serde_json::{Value, json};
use support::{CREATED, LIMIT, NTP0, Rig, Running, START, cfg, mark, rig_exec, update, wires};

/// How long one wait for the loop's next tick lasts before the deadline loop looks again.
const POLL: Duration = Duration::from_millis(20);
const JOIN: Duration = Duration::from_secs(5);

/// Waits, without moving the clock, until `done`: each round waits for the loop to tick and sleep
/// again (a wake ran it), within the deadline.
fn without_time(clock: &ManualClock, what: &str, mut done: impl FnMut() -> bool) {
    let at = clock.now();
    let end = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < end, "never without a boundary: {what}");
        let n = clock.sleeps();
        let _ = clock.sleeps_past(n, POLL);
    }
    assert_eq!(clock.now(), at, "the time never moved");
}

// --- Commands ---------------------------------------------------------------------------------

type Slot = Arc<Mutex<Option<InputLane>>>;

/// The loop with its executor lane on a `FakeSink`, open, and waking from then on.
fn commands() -> (Rig, Slot, SinkLog) {
    let slot: Slot = Arc::default();
    let (fake, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let put = Arc::clone(&slot);
    let r = rig_exec(Box::new(move |senders, clock: &Arc<dyn LoopClock>| {
        let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap()));
        let origin = InstantMap::sample(clock.as_ref());
        let lane = InputLane::spawn(fake, maps, InputEpoch::new(), Config::default(), senders.executor.clone(), origin).unwrap();
        let sink = lane.sink();
        *put.lock().unwrap() = Some(lane);
        Box::new(sink)
    }));
    r.open();
    r.clock.set_waking(true);
    (r, slot, log)
}

/// One batch of ready commands, `c1`, `c2`, ..., on a fresh capture mark.
fn send_batch(r: &Rig, commands: &[Value]) {
    let ntp = NTP0 + r.clock.now().saturating_since(START) / 1_000_000;
    r.tx().capture.send(mark(1, r.clock.now())).unwrap();
    let updates: Vec<Value> = commands
        .iter()
        .enumerate()
        .map(|(i, c)| json!({"op":"ready","command_id":format!("c{}", i + 1),"command":c,"input_video_capture_ntp_ms":ntp}))
        .collect();
    r.text(&json!({"type":"computer.commands","event_id":"b1","batch_seq":1,"updates":updates}).to_string());
}

fn statuses(r: &Rig, seen: &mut Vec<Out>) -> Vec<ResultStatus> {
    seen.extend(wires(&r.sent()));
    seen.iter().filter_map(|o| if let Out::CommandResult(c) = o { Some(c.status) } else { None }).collect()
}

#[test]
fn a_move_then_a_click_run_and_answer_without_waiting_for_a_boundary() {
    let (r, slot, log) = commands();
    let wakes = r.clock.wakes();
    send_batch(
        &r,
        &[json!({"type":"computer.move","x":{"absolute":1000},"y":{"absolute":600}}), json!({"type":"computer.click","button":"left"})],
    );
    let mut seen = Vec::new();
    // The batch starts the move at once; its report starts the click at once (no tick waited for
    // between them); the click's report sends its result at once.
    without_time(&r.clock, "both results", || statuses(&r, &mut seen).len() == 2);
    assert_eq!(statuses(&r, &mut seen), [ResultStatus::Succeeded, ResultStatus::Succeeded]);
    let events = log.input_events();
    assert!(matches!(events.first(), Some(SinkEvent::Move(_))), "the move first: {events:?}");
    assert_eq!(events[events.len() - 2..], [SinkEvent::Button(Button::Left, true), SinkEvent::Button(Button::Left, false)]);
    assert!(r.clock.wakes() > wakes, "the wakes ran the ticks");
    drop(r);
    slot.lock().unwrap().take().unwrap().end();
}

#[test]
fn a_press_answers_at_the_instant_its_input_is_done() {
    let (r, slot, log) = commands();
    send_batch(&r, &[json!({"type":"computer.press","key":"a"})]);
    let mut seen = Vec::new();
    without_time(&r.clock, "the press result", || !statuses(&r, &mut seen).is_empty());
    assert_eq!(statuses(&r, &mut seen), [ResultStatus::Succeeded]);
    assert_eq!(log.input_events().len(), 2, "down and up: {:?}", log.input_events());
    drop(r);
    slot.lock().unwrap().take().unwrap().end();
}

/// Without waking (the clock ignores `wake`), the same command needs a boundary: what the tests
/// above prove is the wake, not a loop that happened to be awake.
#[test]
fn without_a_wake_the_result_waits_for_a_boundary() {
    let (r, slot, _log) = commands();
    r.clock.set_waking(false);
    send_batch(&r, &[json!({"type":"computer.press","key":"a"})]);
    let mut seen = Vec::new();
    let n = r.clock.sleeps();
    assert!(!r.clock.sleeps_past(n, POLL), "the loop stays asleep until its boundary");
    assert_eq!(statuses(&r, &mut seen), [], "no result before the boundary");
    let end = Instant::now() + LIMIT;
    while statuses(&r, &mut seen).is_empty() {
        assert!(Instant::now() < end, "never: the press result");
        r.step();
    }
    assert!(r.clock.now() > START, "it took a boundary");
    drop(r);
    slot.lock().unwrap().take().unwrap().end();
}

// --- Memory -----------------------------------------------------------------------------------

/// The transport lane: each data-channel text the loop sends.
struct Texts(SyncSender<String>);

impl EffectSink for Texts {
    fn send(&mut self, e: Emitted<'_>) -> Result<(), Refused> {
        if let Emitted::Wire { text, .. } = e {
            self.0.try_send(text.to_owned()).map_err(|_| Refused::Unavailable)?;
        }
        Ok(())
    }
}

/// The loop on a waking manual clock with the real job and store threads behind it.
struct Memory {
    clock: Arc<ManualClock>,
    run: Option<Running>,
    tx: portos_skydive_session::rings::Senders,
    texts: Receiver<String>,
    job: Option<JobLane>,
    store: Option<StoreLane>,
}

impl Memory {
    fn start() -> Self {
        let clock = Arc::new(ManualClock::new(START, ClockMap { mono0: START, ntp0: NtpMs(NTP0) }));
        clock.set_waking(true);
        let dyn_clock: Arc<dyn LoopClock> = Arc::clone(&clock) as Arc<dyn LoopClock>;
        let (tx, rings) = Rings::new(&dyn_clock);
        let assemblies = Assemblies::new();
        let (job, job_sink) = JobLane::spawn(JobDeps { job_ring: tx.job.clone(), assemblies: assemblies.clone(), slots: SLOTS }).unwrap();
        let deps = StoreDeps { store_ring: tx.store.clone(), assemblies, pool: FramePool::new() };
        let (store, store_sink) = StoreLane::spawn_with(deps, MemStore::new()).unwrap();
        let (text_tx, texts) = sync_channel(4_096);
        let sinks = Sinks {
            transport: Box::new(Texts(text_tx)),
            executor: Box::new(Discard),
            capture: Box::new(Discard),
            overlay: Box::new(Discard),
            store: Box::new(store_sink),
            job: Box::new(job_sink),
            ui: Box::new(Discard),
        };
        let lp = Loop::new(Schedule::new(cfg()), dyn_clock, rings, sinks);
        let run = Some(Running::spawn(lp, Some(Arc::clone(&clock))));
        Self { clock, run, tx, texts, job: Some(job), store: Some(store) }
    }

    fn text(&self, t: &str) {
        self.tx.transport.send(Inbound::Text(t.into())).unwrap();
    }

    /// The `memory.updated` texts sent so far, added to `seen`.
    fn acks(&self, seen: &mut Vec<Value>) -> usize {
        seen.extend(self.texts.try_iter().map(|t| serde_json::from_str::<Value>(&t).unwrap()));
        seen.iter().filter(|v| v["type"] == "memory.updated").count()
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        drop(self.run.take()); // stops, releases the clock and joins the loop: the lanes' sinks go with it
        if let Some(s) = self.store.take() {
            let _ = s.join(JOIN);
        }
        if let Some(j) = self.job.take() {
            let _ = j.join(JOIN);
        }
    }
}

#[test]
fn a_memory_update_is_acknowledged_at_the_instant_its_commit_lands() {
    let m = Memory::start();
    let _ = m.clock.asleep(LIMIT).expect("the loop sleeps before its first boundary");
    m.tx.transport.send(Inbound::ChannelOpen { at: Instant::now() }).unwrap();
    m.text(CREATED);
    let mut seen = Vec::new();
    // The session opens without a boundary: its startup telemetry goes out at once.
    without_time(&m.clock, "the session's first message", || {
        m.acks(&mut seen);
        !seen.is_empty()
    });
    for n in 1..=3 {
        m.text(&update(n, 64));
        without_time(&m.clock, "the acknowledgement", || m.acks(&mut seen) == usize::try_from(n).unwrap());
    }
    let acks: Vec<&Value> = seen.iter().filter(|v| v["type"] == "memory.updated").collect();
    assert!(acks.iter().all(|a| a["outcome"] == "committed"), "{acks:?}");
    assert_eq!(acks.iter().map(|a| a["revision"].as_u64().unwrap()).collect::<Vec<_>>(), [11_145, 11_146, 11_147]);
}

/// `stop` with the loop awake mid-wake still ends it: an extra tick checks `stop` like any other.
#[test]
fn a_waking_loop_still_stops() {
    let m = Memory::start();
    let _ = m.clock.asleep(LIMIT).expect("the loop sleeps");
    let run = m.run.as_ref().unwrap();
    run.stop.store(true, Ordering::Release);
    m.text(CREATED); // wakes it; it sees `stop` and ends without a boundary
    let end = Instant::now() + LIMIT;
    while !run.is_finished() {
        assert!(Instant::now() < end, "the loop did not end on the wake");
        std::thread::yield_now();
    }
    assert_eq!(m.clock.now(), START, "no boundary was needed");
}
