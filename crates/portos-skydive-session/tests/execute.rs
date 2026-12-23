//! The input edge (wire Task 10): core `Execute` effects run on the input crate's executor against
//! `FakeSink`, and the reports come back as core inputs. Deadline loops, no fixed sleeps; every test
//! ends its lane, which joins the threads.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use portos_desktop_contract::keys::Key;
use portos_skydive_core::bounded::{ArenaRef, BumpArena};
use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::{Epoch, IdStr};
use portos_skydive_core::input::{ExecReport as CoreReport, InputKind};
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::time::{ClockMap, MonoTime, NtpMs};
use portos_skydive_core::wire::types::{self as core, HeldKey, ResultCode, ResultStatus};
use portos_skydive_input::command::{self as input, Button, KeyRef};
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::{ExecReport, Failure, InputEpoch, Outcome};
use portos_skydive_input::executor::{Config, FixedMap};
use portos_skydive_input::fake::{FakeSink, SinkEvent, SinkLog};
use portos_skydive_input::keymap::{KeyError, Modifier, Modifiers};
use portos_skydive_session::edge::input::{ExecSink, InputLane, InstantMap, Unsupported, held_keys, to_core_report, to_input_command};
use portos_skydive_session::edge::{EffectSink, LoopClock, ManualClock};
use portos_skydive_session::rings::{InRing, Policy, RingRx, Rings, Senders};

const LIMIT: Duration = Duration::from_secs(10);
const SHIFT: Key = Key { vk: 0x10, extended: false };
const CTRL: Key = Key { vk: 0x11, extended: false };
const BACKSPACE: Key = Key { vk: 0x08, extended: false };
const A: Key = Key { vk: 0x41, extended: false };
const START: MonoTime = MonoTime(1_000_000_000);

struct Rig {
    lane: Option<InputLane>,
    sink: ExecSink,
    log: SinkLog,
    rx: RingRx<InputKind>,
    epoch: InputEpoch,
    arena: BumpArena<512>,
    n: u32,
    _senders: Senders,
}

fn rig(shape: impl FnOnce(FakeSink) -> FakeSink) -> Rig {
    let map = ClockMap { mono0: START, ntp0: NtpMs(4_006_385_000_000) };
    let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(START, map));
    let (senders, rings) = Rings::new(&clock);
    let (fake_sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let epoch = InputEpoch::new();
    let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap()));
    let origin = InstantMap::sample(clock.as_ref());
    let lane = InputLane::spawn(shape(fake_sink), maps, epoch.clone(), Config::default(), senders.executor.clone(), origin).unwrap();
    Rig { sink: lane.sink(), lane: Some(lane), log, rx: rings.executor, epoch, arena: BumpArena::new(), n: 0, _senders: senders }
}

impl Rig {
    fn named(&mut self, s: &str) -> core::Key {
        core::Key::Named(self.arena.alloc_str(s).unwrap())
    }

    fn text_ref(&mut self, s: &str) -> ArenaRef {
        self.arena.alloc_str(s).unwrap()
    }

    /// Sends `Execute` for `cmd`; the id is returned.
    fn exec(&mut self, cmd: core::Command) -> IdStr {
        self.n += 1;
        let id = IdStr::new(&format!("c{}", self.n)).unwrap();
        let e = Emitted::Effect { effect: Effect::Execute { id, cmd, epoch: Epoch(1) }, arena: self.arena.read() };
        self.sink.send(e).unwrap();
        id
    }

    fn release_all(&mut self) {
        self.sink.send(Emitted::Effect { effect: Effect::ReleaseAll, arena: self.arena.read() }).unwrap();
    }

    fn report(&mut self) -> CoreReport {
        let end = Instant::now() + LIMIT;
        loop {
            if let Some(s) = self.rx.try_next() {
                let InputKind::ExecReport(r) = s.item else { panic!("not a report: {:?}", s.item) };
                return r;
            }
            assert!(Instant::now() < end, "no report");
            std::thread::yield_now();
        }
    }

    /// Runs `cmd` and waits for its report.
    fn run(&mut self, cmd: core::Command) -> CoreReport {
        let id = self.exec(cmd);
        let r = self.report();
        assert_eq!(r.id, id);
        r
    }

    fn wait_event(&self, want: &SinkEvent) {
        let end = Instant::now() + LIMIT;
        while !self.log.input_events().contains(want) {
            assert!(Instant::now() < end, "no {want:?} in {:?}", self.log.input_events());
            std::thread::yield_now();
        }
    }

    fn end(&mut self) {
        self.lane.take().unwrap().end();
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.lane.take();
    }
}

fn hold(rig: &mut Rig, name: &str) -> CoreReport {
    let key = rig.named(name);
    let r = rig.run(core::Command::Hold { key });
    assert_eq!(r.status, ResultStatus::Succeeded);
    r
}

#[test]
fn each_command_variant_converts() {
    let mut arena = BumpArena::<512>::new();
    let mut s = |t: &str| arena.alloc_str(t).unwrap();
    let (right, delete, a, hello, chord, cmd) = (s("right"), s("delete"), s("a"), s("hello"), s("cmd+a"), s("cmd"));
    let arena = &arena;
    let abs = |v| core::Coord::Absolute(v);
    let table: Vec<(core::Command, Result<input::Command, Unsupported>)> = vec![
        (
            core::Command::Move { x: abs(10.0), y: core::Coord::Relative(-4.0) },
            Ok(input::Command::Move { x: input::Coord::Absolute(10.0), y: input::Coord::Relative(-4.0) }),
        ),
        (core::Command::Click { button: None }, Ok(input::Command::Click { button: Button::Left, count: 1 })),
        (core::Command::Click { button: Some(right) }, Ok(input::Command::Click { button: Button::Right, count: 1 })),
        (core::Command::Drag { button: None }, Ok(input::Command::Drag { button: Button::Left })),
        (core::Command::Press { key: core::Key::Named(delete) }, Ok(input::Command::Press(KeyRef::Name("delete".into())))),
        (core::Command::Press { key: core::Key::Character(a) }, Ok(input::Command::Press(KeyRef::Char('a')))),
        (core::Command::Hold { key: core::Key::Named(cmd) }, Ok(input::Command::Hold(KeyRef::Name("cmd".into())))),
        (core::Command::Release, Ok(input::Command::Release)),
        (core::Command::Text { text: hello }, Ok(input::Command::Text("hello".into()))),
        (core::Command::Hotkey { name: chord, argument: None }, Ok(input::Command::Hotkey("cmd+a".into()))),
        (core::Command::Scroll { dx: 0.0, dy: -120.0 }, Ok(input::Command::Scroll { dx: 0.0, dy: -120.0 })),
        (core::Command::Click { button: Some(hello) }, Err(Unsupported("button"))),
        (core::Command::Press { key: core::Key::Character(hello) }, Err(Unsupported("character"))),
        (core::Command::Sleep { ms: 5.0 }, Err(Unsupported("not an input command"))),
        (core::Command::Stop, Err(Unsupported("not an input command"))),
    ];
    for (cmd, want) in table {
        assert_eq!(to_input_command(&cmd, arena.read()), want, "{cmd:?}");
    }
}

#[test]
fn press_a_logs_the_key_down_and_up() {
    let mut r = rig(|f| f);
    let key = r.named("a");
    assert_eq!(r.run(core::Command::Press { key }).status, ResultStatus::Succeeded);
    assert_eq!(r.log.input_events(), [SinkEvent::Key(A, true), SinkEvent::Key(A, false)]);
    r.end();
}

#[test]
fn the_mac_delete_is_backspace() {
    let mut r = rig(|f| f);
    let key = r.named("delete");
    assert_eq!(r.run(core::Command::Press { key }).status, ResultStatus::Succeeded);
    assert_eq!(r.log.input_events(), [SinkEvent::Key(BACKSPACE, true), SinkEvent::Key(BACKSPACE, false)]);
    r.end();
}

#[test]
fn a_point_outside_the_picture_is_invalid() {
    let mut r = rig(|f| f);
    let rep = r.run(core::Command::Move { x: core::Coord::Absolute(5000.0), y: core::Coord::Absolute(5.0) });
    assert_eq!((rep.status, rep.code), (ResultStatus::Failed, Some(ResultCode::InvalidCommand)));
    assert!(r.log.input_events().is_empty(), "nothing was sent");
    r.end();
}

#[test]
fn an_unsupported_command_is_failed_not_a_panic() {
    let mut r = rig(|f| f);
    hold(&mut r, "shift");
    let rep = r.run(core::Command::Sleep { ms: 1.0 });
    assert_eq!((rep.status, rep.code), (ResultStatus::Failed, Some(ResultCode::InvalidCommand)));
    assert_eq!(rep.held, held_keys(Modifiers::NONE.with(Modifier::Shift)), "the held keys are not reset");
    assert_eq!(r.log.input_events(), [SinkEvent::Key(SHIFT, true)]);
    r.end();
}

#[test]
fn a_sink_that_refuses_is_a_failed_execution() {
    let mut r = rig(|f| f.fail_from(1));
    let key = r.named("a");
    let rep = r.run(core::Command::Press { key });
    assert_eq!((rep.status, rep.code), (ResultStatus::Failed, None));
    r.end();
}

/// Real input interrupts the command in flight; it is reported, it does not end anything, and the
/// next command runs.
#[test]
fn physical_input_interrupts_a_command_and_the_lane_goes_on() {
    let epoch_cell: Arc<std::sync::OnceLock<InputEpoch>> = Arc::default();
    let hook = Arc::clone(&epoch_cell);
    let mut r = rig(move |f| {
        f.on_event(move |n, _| {
            if n == 1
                && let Some(e) = hook.get()
            {
                e.bump(); // the user touches the mouse after the first chunk
            }
        })
    });
    epoch_cell.set(r.epoch.clone()).unwrap();
    let t = r.text_ref(&"x".repeat(40));
    let rep = r.run(core::Command::Text { text: t });
    assert_eq!(rep.status, ResultStatus::Interrupted);
    assert_eq!(r.log.input_events().len(), 1, "only the first chunk went out");
    let key = r.named("a");
    assert_eq!(r.run(core::Command::Press { key }).status, ResultStatus::Succeeded, "the session goes on");
    r.end();
}

#[test]
fn a_hold_reports_the_modifier_held() {
    let mut r = rig(|f| f);
    let rep = hold(&mut r, "shift");
    let names: Vec<_> = rep.held.as_slice().iter().map(|k| k.name()).collect();
    assert_eq!(names, [Some("shift")]);
    r.end();
}

#[test]
fn dropping_the_lane_releases_a_held_shift() {
    let mut r = rig(|f| f);
    hold(&mut r, "shift");
    let lane = r.lane.take().unwrap();
    drop(lane);
    assert_eq!(r.log.input_events(), [SinkEvent::Key(SHIFT, true), SinkEvent::Key(SHIFT, false)]);
}

#[test]
fn release_all_releases_a_held_shift_with_no_result() {
    let mut r = rig(|f| f);
    hold(&mut r, "shift");
    r.release_all();
    r.wait_event(&SinkEvent::Key(SHIFT, false));
    r.end(); // joins the pump: any report would be in the ring by now
    assert!(r.rx.try_next().is_none(), "ReleaseAll has no result of its own");
}

#[test]
fn ending_the_session_releases_a_held_shift() {
    let mut r = rig(|f| f);
    hold(&mut r, "shift");
    r.end();
    assert_eq!(r.log.input_events(), [SinkEvent::Key(SHIFT, true), SinkEvent::Key(SHIFT, false)]);
}

#[test]
fn ending_the_session_releases_the_button_shift_and_ctrl() {
    let mut r = rig(|f| f);
    hold(&mut r, "shift");
    hold(&mut r, "ctrl");
    assert_eq!(r.run(core::Command::Drag { button: None }).status, ResultStatus::Succeeded);
    r.end();
    let events = r.log.input_events();
    for up in [SinkEvent::Key(SHIFT, false), SinkEvent::Key(CTRL, false), SinkEvent::Button(Button::Left, false)] {
        assert!(events.contains(&up), "{up:?} missing from {events:?}");
    }
}

#[test]
fn the_release_handle_releases_and_outlives_the_lane() {
    let mut r = rig(|f| f);
    let handle = r.lane.as_ref().unwrap().release_handle();
    hold(&mut r, "shift");
    handle.release_all();
    r.wait_event(&SinkEvent::Key(SHIFT, false));
    r.end();
    handle.release_all(); // the lane is gone: nothing to do
}

#[test]
fn reports_become_core_inputs() {
    let t0 = Instant::now();
    let map = InstantMap::new(t0, START);
    let at = t0 + Duration::from_millis(7);
    let report = |outcome, held| ExecReport {
        id: "c9".into(),
        command: input::Command::Release,
        outcome,
        started: t0,
        finished: at,
        held,
        timing: portos_skydive_input::timing::StepTimes::default(),
    };
    let shift = Modifiers::NONE.with(Modifier::Shift);
    let cases = [
        (Outcome::Succeeded, shift, ResultStatus::Succeeded, None),
        (Outcome::Interrupted, Modifiers::NONE, ResultStatus::Interrupted, Some(ResultCode::UserInput)),
        (Outcome::Failed(Failure::Key(KeyError::NoFnKey)), Modifiers::NONE, ResultStatus::Failed, None),
        (Outcome::Failed(Failure::HeldInput), shift, ResultStatus::Failed, None),
        (Outcome::Failed(Failure::Sink("x".into())), shift, ResultStatus::Failed, None),
    ];
    for (outcome, held, status, code) in cases {
        let InputKind::ExecReport(r) = to_core_report(report(outcome.clone(), held), &map) else { panic!("not a report") };
        assert_eq!((r.status, r.code, r.id.as_str()), (status, code, "c9"), "{outcome:?}");
        assert_eq!(r.held, held_keys(held));
        // The two status tables agree: the input crate's wire strings are the core's.
        let (wire_status, wire_reason) = outcome.wire();
        assert_eq!(r.status.as_str(), wire_status, "{outcome:?}");
        let reason = (r.status != ResultStatus::Succeeded).then(|| r.code.unwrap_or(ResultCode::ExecutionFailed).as_str());
        assert_eq!(reason, wire_reason, "{outcome:?}");
        assert_eq!(r.at, MonoTime(START.0 + 7_000_000), "the executor's Instant on the session clock");
    }
    assert_eq!(held_keys(shift).as_slice(), [HeldKey::from_name("shift").unwrap()]);
}

/// The lane's drop waits for every other strong copy of the executor handle (the loop's `send` holds
/// one for its length) before it shuts down, so the join is never the loop's. A held copy keeps the
/// drop waiting after it has released, and the drop ends when the copy goes.
#[test]
fn the_lane_drop_waits_for_other_copies_of_the_handle() {
    let mut r = rig(|f| f);
    hold(&mut r, "shift");
    let copy = r.lane.as_ref().unwrap().test_strong_handle().unwrap();
    let lane = r.lane.take().unwrap();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&done);
    let dropper = std::thread::spawn(move || {
        drop(lane);
        flag.store(true, std::sync::atomic::Ordering::Release);
    });
    r.wait_event(&SinkEvent::Key(SHIFT, false)); // `release_all` ran, before any wait
    let window = Instant::now() + Duration::from_millis(100);
    while Instant::now() < window {
        assert!(!done.load(std::sync::atomic::Ordering::Acquire), "the drop returned while another copy was held");
        std::thread::yield_now();
    }
    drop(copy);
    let end = Instant::now() + LIMIT;
    while !done.load(std::sync::atomic::Ordering::Acquire) {
        assert!(Instant::now() < end, "the drop never finished");
        std::thread::yield_now();
    }
    dropper.join().unwrap();
}

#[test]
fn held_is_empty_after_a_release_all() {
    let mut r = rig(|f| f);
    hold(&mut r, "shift");
    r.release_all();
    r.wait_event(&SinkEvent::Key(SHIFT, false));
    let rep = r.run(core::Command::Sleep { ms: 1.0 }); // answered by the sink, from its held cell
    assert_eq!(rep.status, ResultStatus::Failed);
    assert!(rep.held.is_empty(), "{:?}", rep.held);
    r.end();
}

#[test]
fn a_report_the_ring_refuses_is_counted() {
    let map = ClockMap { mono0: START, ntp0: NtpMs(4_006_385_000_000) };
    let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(START, map));
    let (ring, mut rx) = InRing::new(1, 0, Policy::Fail, Arc::clone(&clock));
    let (fake, _log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap()));
    let origin = InstantMap::sample(clock.as_ref());
    let lane = InputLane::spawn(fake, maps, InputEpoch::new(), Config::default(), ring, origin).unwrap();
    let mut sink = lane.sink();
    let mut arena = BumpArena::<64>::new();
    let key = core::Key::Named(arena.alloc_str("a").unwrap());
    for n in 0..2 {
        let id = IdStr::new(&format!("c{n}")).unwrap();
        let cmd = core::Command::Press { key };
        sink.send(Emitted::Effect { effect: Effect::Execute { id, cmd, epoch: Epoch(1) }, arena: arena.read() }).unwrap();
    }
    let end = Instant::now() + LIMIT;
    while lane.refused_reports() < 1 {
        assert!(Instant::now() < end, "the second report was never refused");
        std::thread::yield_now();
    }
    assert_eq!(lane.refused_reports(), 1);
    assert!(rx.try_next().is_some(), "the first report is in the ring");
    lane.end();
}
