//! Wire Task 17: the user's real input, through the hooks edge, into the executor and the core's
//! Guard. A fake `PhysicalInput` sender stands in for the low-level hooks (they need a desktop):
//! it bumps the executor's epoch and queues the report, as the monitor does.
//!
//! Checked: real input stops a batch in flight (the rest `interrupted`, every held key released);
//! a held button keeps `all` pending through a drag; a click or a wheel step is `all`, pointer and
//! keyboard together one NACK each; the quiet period holds the next command back, and 0 does not;
//! the reflex stops the executor within one step with no tick in between; a session starts the
//! source on its executor's epoch and joins it when it ends; the pointer dead zone keeps jitter out
//! (`guard/deadzone.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
#[path = "guard/deadzone.rs"]
mod deadzone;
#[path = "guard/shortcut.rs"]
mod shortcut;
#[path = "../../portos-skydive-session/tests/support/mod.rs"]
mod support;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::Epoch;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::input::{DisplayEpoch, InputKind};
use portos_skydive_core::schedule::{Emitted, SessionConfig};
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::time::MonoTime;
use portos_skydive_core::wire::types::{CommandResult, InputNack, NackScope, Out, ResultCode, ResultStatus};
use portos_skydive_input::classify::HookEvent;
use portos_skydive_input::command::Button;
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::deadzone::Point;
use portos_skydive_input::edge::{InputEpoch, Kind, PhysicalInput, Scope};
use portos_skydive_input::executor::{Config, FixedMap};
use portos_skydive_input::fake::{FakeSink, SinkEvent, SinkLog};
use portos_skydive_session::edge::hooks::{FakeHooks, FakePhysical, HookLane};
use portos_skydive_session::edge::input::{InputLane, InstantMap};
use portos_skydive_session::edge::{EffectSink, LoopClock, Refused};
use portos_skydive_session::rings::cap;
use portos_skydive_session::session::{Session, unjoined_threads};
use portos_skydive_transport::transport::Inbound;
use portos_testkit::skydive::{FakeSkydive, Script};
use serde_json::{Value, json};
use support::{LIMIT, NTP0, Rig, START, cfg, mark, rig_exec_cfg, wires};

const MS: u64 = 1_000_000;
/// No NACK.
const NONE: [NackScope; 0] = [];

/// The lanes the loop's executor sink and hooks ring belong to. They stay with the test, which
/// ends them after the loop (they join, so never on the loop thread).
type Slot = Arc<Mutex<Option<(HookLane, InputLane)>>>;

/// The executor sink, noting the loop's time when it hands over an `Execute` (0 until then).
struct Timed {
    inner: Box<dyn EffectSink>,
    clock: Arc<dyn LoopClock>,
    last: Arc<AtomicU64>,
}

impl EffectSink for Timed {
    fn send(&mut self, e: Emitted<'_>) -> Result<(), Refused> {
        if let Emitted::Effect { effect: Effect::Execute { .. }, .. } = e {
            self.last.store(self.clock.now().0, Ordering::Release);
        }
        self.inner.send(e)
    }
}

struct Guarded {
    r: Rig,
    slot: Slot,
    phys: FakePhysical,
    log: SinkLog,
    /// The `Instant` the session's clock reads `START` at.
    origin: Instant,
    frames: u64,
    seen: Vec<Out>,
    /// When the loop last dispatched a command to the executor (session clock ns; 0: not yet).
    dispatched: Arc<AtomicU64>,
}

/// A loop with `quiet` whose executor runs on `sink` and whose hooks are a fake, on the executor's epoch.
fn rig(quiet: QuietPeriods, sink: FakeSink, log: SinkLog) -> Guarded {
    rig_with(quiet, sink, log, FakeHooks::new())
}

/// As [`rig`], on the given fake hooks.
fn rig_with(quiet: QuietPeriods, sink: FakeSink, log: SinkLog, (hooks, phys): (FakeHooks, FakePhysical)) -> Guarded {
    let slot: Slot = Arc::default();
    let origin = Instant::now();
    let put = Arc::clone(&slot);
    let dispatched = Arc::new(AtomicU64::new(0));
    let last = Arc::clone(&dispatched);
    let r = rig_exec_cfg(
        SessionConfig { quiet, ..cfg() },
        Box::new(move |senders, clock: &Arc<dyn LoopClock>| {
            let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap()));
            let map = InstantMap::new(origin, clock.now());
            let lane = InputLane::spawn(sink, maps, InputEpoch::new(), Config::default(), senders.executor.clone(), map).unwrap();
            let hooks = HookLane::spawn(Box::new(hooks), lane.epoch(), senders.hooks.clone(), map).unwrap();
            let exec = Box::new(lane.sink());
            *put.lock().unwrap() = Some((hooks, lane));
            Box::new(Timed { inner: exec, clock: Arc::clone(clock), last })
        }),
    );
    r.open();
    Guarded { r, slot, phys, log, origin, frames: 0, seen: Vec::new(), dispatched }
}

fn plain(quiet: QuietPeriods) -> Guarded {
    let (sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    rig(quiet, sink, log)
}

/// A sink that stops on its `n`th input event until the test says go: says so on the receiver.
fn paused_at(n: usize) -> (FakeSink, SinkLog, Receiver<()>, std::sync::mpsc::SyncSender<()>) {
    let (sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let (at_tx, at_rx) = sync_channel(1);
    let (go_tx, go_rx) = sync_channel::<()>(1);
    let sink = sink.on_event(move |i, _| {
        if i == n {
            let _ = at_tx.try_send(());
            let _ = go_rx.recv_timeout(LIMIT);
        }
    });
    (sink, log, at_rx, go_tx)
}

impl Guarded {
    /// Reports simulated physical input to the real hooks edge.
    fn input(&mut self, scope: Scope, kind: Kind) {
        let elapsed = self.r.clock.now().saturating_since(START);
        self.input_at(scope, kind, elapsed);
    }

    fn input_at(&mut self, scope: Scope, kind: Kind, elapsed: u64) {
        let at = self.origin + Duration::from_nanos(elapsed);
        assert!(self.phys.send(PhysicalInput { scope, kind, at }), "the fake hooks took the input");
    }

    /// One captured frame, and the NACKs the tick that took it sent.
    fn frame(&mut self) -> Vec<InputNack> {
        self.frames += 1;
        self.r.tx().capture.send(mark(self.frames, self.r.clock.now())).unwrap();
        self.r.step();
        let sent = wires(&self.r.sent());
        self.seen.extend(sent.iter().copied());
        sent.iter().filter_map(|o| if let Out::InputNack(n) = o { Some(*n) } else { None }).collect()
    }

    /// Sends `commands` as one ready batch on a fresh frame.
    fn batch(&mut self, n: u32, commands: &[Value]) {
        self.frames += 1;
        let now = self.r.clock.now();
        let ntp = NTP0 + now.saturating_since(START) / MS;
        self.r.tx().capture.send(mark(self.frames, now)).unwrap();
        let updates: Vec<Value> = commands
            .iter()
            .enumerate()
            .map(|(i, c)| json!({"op":"ready","command_id":format!("c{n}.{i}"),"command":c,"input_video_capture_ntp_ms":ntp}))
            .collect();
        self.r.text(&json!({"type":"computer.commands","event_id":format!("b{n}"),"batch_seq":n,"updates":updates}).to_string());
    }

    fn results(&mut self) -> Vec<ResultStatus> {
        self.command_results().iter().map(|c| c.status).collect()
    }

    fn command_results(&mut self) -> Vec<CommandResult> {
        self.seen.extend(wires(&self.r.sent()));
        self.seen.iter().filter_map(|o| if let Out::CommandResult(c) = o { Some(*c) } else { None }).collect()
    }

    fn fill_transport(&self) {
        for _ in 0..cap::TRANSPORT {
            if self.r.tx().transport.send(Inbound::Buffered { free: 0, taken: 0 }).is_err() {
                break;
            }
        }
    }

    /// With the loop parked, wait until the real executor's completion is queued for its next tick.
    fn wait_for_executor_report(&self) {
        let end = Instant::now() + LIMIT;
        while self.r.tx().executor.sent() == 0 {
            assert!(Instant::now() < end, "the executor did not report its completion");
            std::thread::yield_now();
        }
    }

    /// Steps the loop until `done`, within the deadline.
    fn step_until(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let end = Instant::now() + LIMIT;
        while !done(self) {
            assert!(Instant::now() < end, "never: {what}");
            self.r.step();
        }
    }

    /// Stops the loop, then ends the lanes: the fake source stops reporting.
    fn finish(mut self) {
        let _ = self.r.stop();
        let (hooks, lane) = self.slot.lock().unwrap().take().unwrap();
        hooks.end();
        lane.end();
        assert!(!self.phys.is_running(), "the hooks lane stopped its source");
    }
}

fn scopes(nacks: &[InputNack]) -> Vec<NackScope> {
    nacks.iter().map(|n| n.scope).collect()
}

/// Every key the sink put down came up after it.
fn every_key_released(events: &[SinkEvent]) -> bool {
    events.iter().enumerate().all(|(i, e)| match e {
        SinkEvent::Key(k, true) => events[i + 1..].contains(&SinkEvent::Key(*k, false)),
        SinkEvent::Button(b, true) => events[i + 1..].contains(&SinkEvent::Button(*b, false)),
        _ => true,
    })
}

#[test]
fn mouse_at_one_khz_and_nine_ready_batches_in_one_tick_keep_the_worker_open() {
    let (sink, log, at, go) = paused_at(1);
    let mut g = rig(QuietPeriods::default(), sink, log);
    let press = json!({"type":"computer.press","key":"a"});
    g.batch(1, std::slice::from_ref(&press));
    g.step_until("the first press is in flight", |_| at.try_recv().is_ok());

    // Leave a full ready lane and enough queued traffic to fill every remaining ingress slot.
    for batch in 2..=10 {
        g.batch(batch, std::slice::from_ref(&press));
    }
    g.fill_transport();
    g.r.step();
    g.fill_transport();
    g.input(Scope::Pointer, Kind::Motion);
    // The executor has returned before Guard sees the motion. Its completion and the movement
    // must both be processed on the saturated tick before Commands can dispatch anything else.
    go.send(()).unwrap();
    g.wait_for_executor_report();
    let first_dispatch = g.dispatched.load(Ordering::Acquire);
    assert_eq!(scopes(&g.frame()), [NackScope::Pointer], "Guard sees motion on the first saturated tick");
    assert_eq!(g.dispatched.load(Ordering::Acquire), first_dispatch, "the next command reached the executor during motion");
    assert_eq!(g.log.input_events().iter().filter(|e| matches!(e, SinkEvent::Key(_, true))).count(), 1);
    for tick in 0..1_000 {
        let elapsed = g.r.clock.now().saturating_since(START);
        for sample in 1..=5 {
            g.input_at(Scope::Pointer, Kind::Motion, elapsed + sample * MS);
        }
        // Four seconds without capture marks while the loop and hook reports continue.
        if tick % 7 == 0 && !(100..900).contains(&tick) {
            let _ = g.frame();
        } else {
            g.r.step();
        }
        let _ = g.results();
        assert!(!g.seen.contains(&Out::SessionClose), "the worker closed during the burst");
    }
    let _ = g.frame();
    let _ = g.frame();
    g.step_until("all ten results", |g| g.results().len() == 10);
    let results = g.command_results();
    assert_eq!(results[0].status, ResultStatus::Interrupted);
    assert_eq!(results[1].code, Some(ResultCode::UserInput), "Guard interrupted the next command before it reached the executor");
    let ids: Vec<_> = results.iter().map(|r| r.command_id.as_str()).collect();
    assert_eq!(ids, (1..=10).map(|n| format!("c{n}.0")).collect::<Vec<_>>());
    assert!(every_key_released(&g.log.input_events()));
    g.finish();
}

#[test]
fn saturated_ingress_preserves_display_epoch_and_frame_freshness() {
    let mut g = plain(QuietPeriods::default());
    let _ = g.frame();
    let old = NTP0 + g.r.clock.now().saturating_since(START) / MS;
    // Move beyond the unchanged freshness rule's 50 ms grace for the previous display.
    for _ in 0..11 {
        g.r.step();
    }
    // Stale batches fill BatchReady without sending new marks or touching the old display.
    for n in 1..=9 {
        let batch = json!({"type":"computer.commands","event_id":format!("b{n}"),"batch_seq":n,"updates":[
            {"op":"ready","command_id":format!("stale{n}"),"command":{"type":"computer.press","key":"a"},"input_video_capture_ntp_ms":1}
        ]});
        g.r.text(&batch.to_string());
    }
    g.fill_transport();
    g.r.step();

    let at = g.r.clock.now();
    let fresh = NTP0 + at.saturating_since(START) / MS;
    assert!(fresh > old);
    g.r.tx().capture.send(InputKind::DisplayEpoch(DisplayEpoch(Epoch(2)))).unwrap();
    let InputKind::CaptureMark(mut mark) = mark(100, at) else { unreachable!() };
    mark.epoch = Epoch(2);
    g.r.tx().capture.send(InputKind::CaptureMark(mark)).unwrap();
    let batch = json!({"type":"computer.commands","event_id":"display","batch_seq":10,"updates":[
        {"op":"ready","command_id":"old","command":{"type":"computer.press","key":"a"},"input_video_capture_ntp_ms":old},
        {"op":"ready","command_id":"fresh","command":{"type":"computer.press","key":"b"},"input_video_capture_ntp_ms":fresh}
    ]});
    g.r.text(&batch.to_string());
    g.fill_transport();
    g.step_until("both display results", |g| g.command_results().len() == 11);
    let results = g.command_results();
    assert_eq!((results[9].command_id.as_str(), results[9].code), ("old", Some(ResultCode::StaleContext)));
    assert_eq!((results[10].command_id.as_str(), results[10].status), ("fresh", ResultStatus::Succeeded));
    g.finish();
}

#[test]
fn real_input_interrupts_the_batch_in_flight_and_releases_every_key() {
    // The second press stops with its key down (sink event 3) until the user has typed.
    let (sink, log, at, go) = paused_at(3);
    let mut g = rig(QuietPeriods::default(), sink, log);
    let presses: Vec<Value> = ["a", "b", "c", "d", "e"].iter().map(|k| json!({"type":"computer.press","key":k})).collect();
    g.batch(1, &presses);
    g.step_until("the second press holding its key", |_| at.try_recv().is_ok());
    g.input(Scope::Keyboard, Kind::Down);
    go.send(()).unwrap();
    g.step_until("all five results", |g| g.results().len() == 5);
    // The hook can cause the results to be sent before the executor processes
    // the epoch change. Observe the release before shutdown can release it.
    g.step_until("the held key to be released", |g| g.log.input_events().len() >= 4);
    assert_eq!(
        g.results(),
        [
            ResultStatus::Succeeded,
            ResultStatus::Interrupted,
            ResultStatus::Interrupted,
            ResultStatus::Interrupted,
            ResultStatus::Interrupted
        ]
    );
    // The loop can report the interruptions before the executor records its release.
    g.step_until("the interrupted key to be released", |g| every_key_released(&g.log.input_events()));
    let events = g.log.input_events();
    assert!(every_key_released(&events), "a key is still down: {events:?}");
    assert_eq!(events.len(), 4, "a down and up, then b down and released, nothing more: {events:?}");
    g.finish();
}

#[test]
fn the_registered_call_chord_never_nacks_but_other_chords_do() {
    use portos_skydive_input::chord::Chord;
    use portos_skydive_input::classify::{
        Classifier,
        HookEvent::{KeyDown, KeyUp},
    };
    let mut g = plain(QuietPeriods::default());
    let epoch = g.slot.lock().unwrap().as_ref().unwrap().1.epoch();
    for (keys, registered, control) in [
        (&[0xa2, 0xa4, 0x20][..], true, true),
        (&[0xa5, 0xa3, 0x20], true, true),
        (&[0xa2, 0xa4, 0x20], false, false),
        (&[0xa2, 0xa4, 0x41], true, false),
        (&[0xa2, 0xa4, 0xa0, 0x20], true, false),
        (&[0x5b, 0xa2, 0xa4, 0x20], true, false),
        (&[0xa2, 0x20], true, false),
        (&[0xa4], true, false),
    ] {
        let mut classifier = Classifier::new();
        let mut chord = Chord::default();
        let mut nacked = false;
        let downs = keys.iter().copied().map(KeyDown);
        let ups = keys.iter().copied().map(KeyUp);
        for event in downs.chain(ups) {
            chord.feed(event, (registered && !classifier.holding()).then_some([3, 0x20]), &epoch, |e| {
                if let Some((scope, kind)) = classifier.class(e) {
                    g.input(scope, kind);
                }
            });
            if matches!(event, KeyDown(_)) && chord.holds(keys[0]) {
                assert!(!epoch.permits(epoch.get()), "even a newly dispatched command must stop");
            }
            nacked |= !g.frame().is_empty();
        }
        assert_eq!(nacked, !control);
        assert!(!classifier.holding());
        assert!(epoch.permits(epoch.get()));
        assert_eq!(scopes(&g.frame()), NONE);
    }
    g.finish();
}

#[test]
fn a_held_button_keeps_all_pending_through_a_drag() {
    let mut g = plain(QuietPeriods::default());
    assert_eq!(scopes(&g.frame()), NONE, "no NACK before real input");
    g.input(Scope::All, Kind::Down);
    let first = g.frame();
    assert_eq!(scopes(&first), [NackScope::All]);
    let mut latest = first[0].latest;
    for step in 0..3 {
        g.input(Scope::All, Kind::Motion); // a drag step
        let n = g.frame();
        assert_eq!(scopes(&n), [NackScope::All], "drag step {step}");
        assert_eq!(n[0].since, first[0].since, "the same since");
        assert!(n[0].latest > latest, "an advancing latest");
        latest = n[0].latest;
    }
    // Held, with nothing new: still pending.
    assert_eq!(scopes(&g.frame()), [NackScope::All], "held without moving");
    g.input(Scope::All, Kind::Up);
    let up = g.frame();
    assert_eq!(scopes(&up), [NackScope::All], "the frame that saw the up");
    assert!(up[0].latest > latest);
    assert_eq!(scopes(&g.frame()), NONE, "the first frame after the up's has no NACK");
    assert_eq!(scopes(&g.frame()), NONE);
    g.finish();
}

#[test]
fn clicks_and_wheels_are_all_and_pointer_with_keyboard_is_one_nack_each() {
    let mut g = plain(QuietPeriods::default());
    g.input(Scope::All, Kind::Down);
    g.input(Scope::All, Kind::Up);
    assert_eq!(scopes(&g.frame()), [NackScope::All], "a click");
    assert_eq!(scopes(&g.frame()), NONE);
    g.input(Scope::All, Kind::Motion);
    assert_eq!(scopes(&g.frame()), [NackScope::All], "a wheel step");
    assert_eq!(scopes(&g.frame()), NONE);
    for frame in 0..3 {
        g.input(Scope::Pointer, Kind::Motion);
        g.input(Scope::Keyboard, Kind::Down);
        g.input(Scope::Keyboard, Kind::Up);
        assert_eq!(scopes(&g.frame()), [NackScope::Pointer, NackScope::Keyboard], "frame {frame}: one each, never all");
    }
    assert_eq!(scopes(&g.frame()), NONE, "nothing pending");
    g.finish();
}

/// The time a press sent after a pointer stretch waits, from the last pointer event to the tick
/// that dispatched it to the executor.
fn wait_after_pointer(quiet: QuietPeriods) -> Duration {
    let mut g = plain(quiet);
    g.input(Scope::Pointer, Kind::Motion);
    let last = g.r.clock.now();
    assert_eq!(scopes(&g.frame()), [NackScope::Pointer]);
    assert_eq!(scopes(&g.frame()), NONE, "the pointer stretch ended");
    g.batch(1, &[json!({"type":"computer.press","key":"a"})]);
    g.step_until("the press dispatched", |g| g.dispatched.load(Ordering::Acquire) != 0);
    let ran = MonoTime(g.dispatched.load(Ordering::Acquire));
    g.step_until("the press reaches the sink", |g| !g.log.input_events().is_empty());
    g.finish();
    Duration::from_nanos(ran.saturating_since(last))
}

#[test]
fn a_pointer_quiet_period_holds_the_next_command_back() {
    let waited = wait_after_pointer(QuietPeriods { pointer_ms: 200, ..QuietPeriods::default() });
    assert!(waited >= Duration::from_millis(200), "it waited {waited:?}");
    assert!(waited <= Duration::from_millis(220), "and no longer than the quiet period from its frame: {waited:?}");
    let waited = wait_after_pointer(QuietPeriods::default());
    assert!(waited <= Duration::from_millis(20), "with 0 it does not wait: {waited:?}");
}

#[test]
fn the_reflex_stops_the_sink_within_one_step_without_a_tick() {
    // A drag: the button goes down (event 1), then a long move in steps; it pauses at step 3.
    let (sink, log, at, go) = paused_at(4);
    let mut g = rig(QuietPeriods::default(), sink, log);
    g.batch(
        1,
        &[json!({"type":"computer.drag","button":"left"}), json!({"type":"computer.move","x":{"absolute":1000},"y":{"absolute":600}})],
    );
    g.step_until("the drag under way", |_| at.try_recv().is_ok());
    let ticks = g.r.stats.snapshot().ticks;
    let bumped = g.log.input_events().len();
    g.input(Scope::Pointer, Kind::Motion);
    go.send(()).unwrap();
    // No step: the loop sleeps, and the executor stops and lets go by itself.
    let end = Instant::now() + LIMIT;
    while !g.log.input_events().contains(&SinkEvent::Button(Button::Left, false)) {
        assert!(Instant::now() < end, "the executor did not stop: {:?}", g.log.input_events());
        std::thread::yield_now();
    }
    assert_eq!(g.r.stats.snapshot().ticks, ticks, "no tick ran meanwhile");
    let after = g.log.input_events()[bumped..].iter().filter(|e| matches!(e, SinkEvent::Move(_))).count();
    eprintln!("moves after the epoch bump: {after}");
    assert!(after <= 1, "the sink stopped within one step: {after} moves after the bump");
    g.step_until("both results", |g| g.results().len() == 2);
    assert_eq!(g.results(), [ResultStatus::Succeeded, ResultStatus::Interrupted]);
    g.finish();
}

#[test]
fn a_session_runs_its_hooks_on_the_executors_epoch_and_joins_them() {
    let fake = FakeSkydive::start(Script::input_text());
    let (mut deps, log) = call::deps(&fake.endpoint());
    let (hooks, phys) = FakeHooks::new();
    deps.hooks = Box::new(hooks);
    let session = Session::start(deps).unwrap();
    assert!(phys.is_running(), "started with the session");
    let end = Instant::now() + LIMIT;
    while session.status().phase != Phase::Open {
        assert!(Instant::now() < end && !session.status().ended, "the session did not open: {:?}", session.status());
        std::thread::sleep(Duration::from_millis(2)); // a poll interval inside a deadline loop
    }
    // Real keyboard input: the Guard NACKs it on the next frame of the synthetic video.
    assert!(phys.send(PhysicalInput { scope: Scope::Keyboard, kind: Kind::Down, at: Instant::now() }));
    let nacked = || fake.received().iter().any(|m| m["nack"].as_str().is_some_and(|n| n.contains("scope=keyboard")));
    while !nacked() {
        assert!(Instant::now() < end, "no keyboard NACK reached the server: {:?}", fake.received());
        std::thread::sleep(Duration::from_millis(2)); // a poll interval inside a deadline loop
    }
    assert!(phys.send(PhysicalInput { scope: Scope::Keyboard, kind: Kind::Up, at: Instant::now() }));
    // The first positioned move only places the dead zone's anchor; the status counts it.
    assert!(phys.event_at(HookEvent::MouseMove, Some(Point::new(10, 10))));
    assert_eq!(session.status().hooks.deadzone, 1, "the status reports motion the dead zone ignored");
    let report = session.stop();
    let hooks = report.loop_report.unwrap().stats.rings[3];
    assert!(hooks.sent >= 2, "the hooks ring carried the input: {hooks:?}");
    assert!(!phys.is_running(), "the session stopped its source");
    assert!(log.input_events().is_empty(), "nothing typed");
    assert_eq!(unjoined_threads(), 0, "every thread joined");
}

/// The real low-level hooks through the hooks lane. By hand, on an interactive desktop, within 15 s
/// of the start: move the mouse, click, drag a little, and press and release a key.
///
/// `PORTOS_SKYDIVE_LIVE=1 PORTOS_SKYDIVE_DESKTOP=1 cargo test -p portos-skydive --test guard -- --ignored --nocapture`
#[cfg(windows)]
#[test]
#[ignore = "installs global hooks: needs an interactive desktop and a person at it"]
fn live_the_hooks_class_real_input() {
    use portos_skydive::desktop_edges::WindowsHooks;
    use portos_skydive_core::input::{InputKind, PhysicalKind, Scope as CoreScope};
    use portos_skydive_session::clock::SessionClock;
    use portos_skydive_session::edge::OsClock;
    use portos_skydive_session::rings::Rings;

    if std::env::var("PORTOS_SKYDIVE_LIVE").as_deref() != Ok("1") || std::env::var("PORTOS_SKYDIVE_DESKTOP").as_deref() != Ok("1") {
        eprintln!("skipped: set PORTOS_SKYDIVE_LIVE=1 and PORTOS_SKYDIVE_DESKTOP=1 to install the hooks");
        return;
    }
    let clock: Arc<dyn LoopClock> = Arc::new(OsClock::new(SessionClock::sample()));
    let (senders, mut rings) = Rings::new(&clock);
    let epoch = InputEpoch::new();
    let lane = HookLane::spawn(Box::new(WindowsHooks::default()), epoch.clone(), senders.hooks.clone(), InstantMap::sample(clock.as_ref()))
        .unwrap();
    eprintln!("move the mouse, click, drag, and press a key");
    let mut seen = std::collections::BTreeMap::<(CoreScope, PhysicalKind), u32>::new();
    let want = [(CoreScope::Pointer, PhysicalKind::Motion), (CoreScope::Keyboard, PhysicalKind::Up), (CoreScope::All, PhysicalKind::Up)];
    let end = Instant::now() + Duration::from_secs(15);
    while !want.iter().all(|k| seen.contains_key(k)) && Instant::now() < end {
        while let Some(s) = rings.hooks.try_next() {
            if let InputKind::Physical(p) = s.item {
                *seen.entry((p.scope, p.kind)).or_default() += 1;
            }
        }
        std::thread::sleep(Duration::from_millis(5)); // a poll interval inside a deadline loop
    }
    let stats = lane.stats();
    lane.end();
    eprintln!("classes seen: {seen:?}; epoch {}; source {stats:?}", epoch.get());
    assert!(want.iter().all(|k| seen.contains_key(k)), "not every class was seen: {seen:?}");
    assert!(epoch.get() > 0, "real input bumped the epoch");
}
