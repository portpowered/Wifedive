//! Wire Task 19: the display grant at each step, through `GrantedMaps` on a real executor (on
//! `FakeSink`), and a step waiting while a secure desktop pauses the call (plan §9.2): it goes on
//! when the user's desktop is back, and fails when the call ends meanwhile. Offline: the windows
//! and monitors are a `Probe` the test answers for.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use portos_computer_use::DisplayGrant;
use portos_computer_use::DisplaySelection;
use portos_computer_use::grant::{DisplayInfo, Elevation, ScreenPoint, ScreenRect, WindowId, WindowInfo};
use portos_desktop_contract::keys::Key;
use portos_skydive::worker::{Desktop, Session};
use portos_skydive_core::bounded::BumpArena;
use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::{Epoch, IdStr};
use portos_skydive_core::input::InputKind;
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::time::{ClockMap, MonoTime, NtpMs};
use portos_skydive_core::wire::types::{self as core, ResultStatus};
use portos_skydive_input::command::{Button, Command, Coord, KeyRef};
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::{CoordEpoch, Execute, Failure, InputEpoch, Outcome};
use portos_skydive_input::executor::{Config, Executor, FixedMap, MapSource};
use portos_skydive_input::fake::{FakeSink, SinkEvent, SinkLog};
use portos_skydive_session::edge::desktop::{CallFlags, DesktopCtx, DesktopGuard, DesktopNotice, SECURE_WAIT, ScriptedDesktop};
use portos_skydive_session::edge::grant::{GrantedMaps, WindowProbe};
use portos_skydive_session::edge::input::{InputLane, InstantMap, ReleaseHandle, SinkLane};
use portos_skydive_session::edge::{EffectSink, LoopClock, ManualClock};
use portos_skydive_session::rings::Rings;
use portos_skydive_transport::SkydiveError;
use portos_testkit::skydive::{FAKE_SECRETS, FakeSkydive, Script, Step};
use serde_json::json;

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;

const CTRL: Key = Key { vk: 0x11, extended: false };
/// A poll interval inside a deadline loop.
const POLL: Duration = Duration::from_millis(2);
const LIMIT: Duration = Duration::from_secs(10);

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(POLL);
    }
}

fn display(n: i32, primary: bool) -> DisplayInfo {
    DisplayInfo { id: format!("\\\\.\\DISPLAY{}", n + 1), primary, bounds: ScreenRect { x: n * 1024, y: 0, width: 1024, height: 1320 } }
}

fn window(id: u64, monitor: Option<&str>) -> WindowInfo {
    WindowInfo {
        window_id: WindowId(id),
        process_id: 100,
        app_id: "notepad.exe".into(),
        elevation: Elevation::No,
        monitor: monitor.map(str::to_owned),
    }
}

/// A desktop of two monitors side by side: a notepad everywhere but a droid window (id 7) at
/// x 900-1000 and an elevated window at y 1200 and below; the foreground is what the test says.
#[derive(Clone, Default)]
struct Probe {
    foreground: Arc<Mutex<Option<WindowInfo>>>,
    displays: Arc<Mutex<Vec<DisplayInfo>>>,
}

impl WindowProbe for Probe {
    fn window_at(&self, at: ScreenPoint) -> Option<WindowInfo> {
        let monitor = if at.x < 1024 { display(0, true).id } else { display(1, false).id };
        let mut w = window(1, Some(&monitor));
        if (900..1000).contains(&at.x) {
            w.window_id = WindowId(7);
        } else if at.y >= 1200 {
            w.elevation = Elevation::Yes;
            "taskmgr.exe".clone_into(&mut w.app_id);
        }
        Some(w)
    }

    fn foreground(&self) -> Option<WindowInfo> {
        self.foreground.lock().unwrap().clone()
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        self.displays.lock().unwrap().clone()
    }
}

struct Granted {
    ex: Executor<FakeSink>,
    log: SinkLog,
    epoch: InputEpoch,
    probe: Probe,
    flags: Arc<CallFlags>,
    maps: Arc<GrantedMaps>,
}

/// The primary (left) monitor granted, the droid's window 7 off limits; the picture maps onto both
/// monitors (2048 x 1320, twice the 1024 x 660 picture).
fn granted() -> Granted {
    let (maps, flags, probe) = granted_maps();
    let (sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let epoch = InputEpoch::new();
    let ex = Executor::new(sink, Arc::clone(&maps) as Arc<dyn MapSource>, epoch.clone(), Config::default());
    Granted { ex, log, epoch, probe, flags, maps }
}

/// The maps of [`granted`], its flags and its probe.
fn granted_maps() -> (Arc<GrantedMaps>, Arc<CallFlags>, Probe) {
    let mut grant = DisplayGrant::new(DisplaySelection::Primary).with_own_windows(vec![WindowId(7)]);
    grant.bind(&[display(0, true), display(1, false)]).unwrap();
    let probe = Probe::default();
    *probe.displays.lock().unwrap() = vec![display(0, true), display(1, false)];
    let flags = Arc::new(CallFlags::default());
    let inner = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap()));
    let maps = Arc::new(GrantedMaps::new(inner, Arc::new(Mutex::new(grant)), Box::new(probe.clone()), Arc::clone(&flags)));
    (maps, flags, probe)
}

impl Granted {
    fn run(&mut self, cmd: Command) -> Outcome {
        self.ex.execute(&Execute { id: "c".into(), cmd, epoch: CoordEpoch(1), input_epoch: self.epoch.get() }).outcome
    }
}

fn mv(x: f64, y: f64) -> Command {
    Command::Move { x: Coord::Absolute(x), y: Coord::Absolute(y) }
}

fn refused(r: &'static str) -> Outcome {
    Outcome::Failed(Failure::Refused(r))
}

#[test]
fn a_point_outside_the_granted_monitor_is_refused_and_nothing_is_sent() {
    let mut g = granted();
    assert_eq!(g.run(mv(200.0, 300.0)), Outcome::Succeeded, "(400, 600) is on the granted monitor");
    assert_eq!(g.log.input_events(), [SinkEvent::Move(ScreenPx { x: 400, y: 600 })]);
    assert_eq!(g.run(mv(800.0, 300.0)), refused("OUTSIDE_GRANT"), "(1600, 600) is on the other monitor");
    assert_eq!(g.log.input_events().len(), 1, "nothing sent: {:?}", g.log.input_events());
}

#[test]
fn the_droids_window_and_an_elevated_one_are_refused() {
    let mut g = granted();
    assert_eq!(g.run(mv(475.0, 300.0)), refused("OWN_WINDOW"), "(950, 600) is the droid");
    assert_eq!(g.run(mv(200.0, 620.0)), refused("ELEVATED_TARGET"), "(400, 1240) runs elevated");
    assert!(g.log.input_events().is_empty(), "{:?}", g.log.input_events());
    // A click is asked about where the pointer is.
    g.log.set_cursor(ScreenPx { x: 950, y: 600 });
    g.epoch.bump();
    assert_eq!(g.run(Command::Click { button: Button::Left, count: 1 }), refused("OWN_WINDOW"));
    assert!(g.log.input_events().is_empty(), "{:?}", g.log.input_events());
}

struct Interactive;

impl Desktop for Interactive {
    fn interactive(&self) -> bool {
        true
    }
}

/// Trigger a refusal, waiting only on the fake server after the last pre-click status sample.
fn elevated_click() -> (FakeSkydive, Session, SinkLog) {
    let fake = FakeSkydive::start(Script {
        steps: vec![
            Step::SessionCreated,
            Step::AwaitClient { type_: "input.text.append".into(), timeout: LIMIT },
            Step::SendFresh(json!({"type": "computer.commands", "event_id": "grant-test", "batch_seq": 1, "updates": [
                {"op": "ready", "command_id": "click-elevated", "command": {"type": "computer.click", "button": "left"}}
            ]})),
        ],
        accept_text: true,
    });
    let endpoint = fake.endpoint();
    let (sink, log) = FakeSink::new(ScreenPx { x: 400, y: 1240 });
    let sink = Mutex::new(Some(sink));
    let make = Box::new(move || {
        let Some(sink) = sink.lock().unwrap().take() else {
            return Err(SkydiveError::Setup("second call setup failed".into()).to_rpc_error());
        };
        let (mut deps, _) = call::deps(&endpoint);
        let (maps, flags, _) = granted_maps();
        deps.input = Box::new(SinkLane { sink, maps, epoch: InputEpoch::new(), config: Config::default() });
        deps.desktop = Box::new(ScriptedDesktop::with(flags, None).0);
        Ok(deps)
    });
    let session = Session::new(make, Box::new(Interactive));
    session.start().unwrap();
    wait_until("the call to open", || session.status().call_state == "open");
    assert_eq!(session.status().attributes().refused, 0);
    session.say("try the button".into()).unwrap();
    wait_until("the fake server to receive the refused command result", || {
        fake.received().iter().any(|m| m["type"] == "computer.command.results" && m["results"][0]["status"] == "failed")
    });
    (fake, session, log)
}

#[test]
fn a_refusal_between_status_samples_survives_the_end_of_the_call() {
    let (_fake, session, log) = elevated_click();
    session.end().unwrap();
    let attributes = session.status().attributes().attributes();
    assert_eq!(attributes["callState"], "idle");
    assert_eq!(attributes["refused"], json!({"count": 1, "reason": "ELEVATED_TARGET"}));
    assert!(log.input_events().is_empty(), "the refused click sent no input");
}

#[test]
fn a_failed_start_keeps_last_call_diagnostics_without_replaying_refusals() {
    let (_fake, session, _log) = elevated_click();
    session.end().unwrap();
    let mut expected = session.status().to_json();
    assert_eq!(expected["callState"], "idle");
    assert_eq!(expected["refused"]["count"], 1);

    assert!(session.start().is_err());
    expected["refused"]["count"] = json!(0);
    assert_eq!(session.status().to_json(), expected);
}

#[test]
fn an_elevated_click_bumps_the_worker_attribute_once_without_naming_the_app() {
    let (fake, session, log) = elevated_click();
    let attributes = session.status().attributes().attributes();
    assert_eq!(attributes["callState"], "open");
    assert_eq!(attributes["refused"], json!({"count": 1, "reason": "ELEVATED_TARGET"}));
    let all = serde_json::to_string(&attributes).unwrap();
    for private in FAKE_SECRETS.into_iter().chain(["taskmgr.exe", "notepad.exe"]) {
        assert!(!all.contains(private), "private value in route attributes");
    }
    assert!(log.input_events().is_empty(), "the refused click sent no input");
    session.say("continue with text".into()).unwrap();
    wait_until("the call to take another typed request", || fake.received().iter().any(|m| m["text"] == "continue with text"));
    assert_eq!(session.status().attributes().refused, 1);
    session.end().unwrap();
}

#[test]
fn keys_go_only_to_a_foreground_window_on_the_granted_monitor_that_is_not_ours() {
    let mut g = granted();
    let press = || Command::Press(KeyRef::Char('a'));
    assert_eq!(g.run(press()), refused("OUTSIDE_GRANT"), "no foreground window");
    *g.probe.foreground.lock().unwrap() = Some(window(1, Some(&display(1, false).id)));
    assert_eq!(g.run(press()), refused("OUTSIDE_GRANT"), "the foreground is on the other monitor");
    *g.probe.foreground.lock().unwrap() = Some(window(7, Some(&display(0, true).id)));
    assert_eq!(g.run(Command::Hold(KeyRef::Name("ctrl".into()))), refused("OWN_WINDOW"));
    assert!(g.log.input_events().is_empty(), "{:?}", g.log.input_events());
    *g.probe.foreground.lock().unwrap() = Some(window(1, Some(&display(0, true).id)));
    assert_eq!(g.run(Command::Hold(KeyRef::Name("ctrl".into()))), Outcome::Succeeded);
    assert_eq!(g.log.input_events(), [SinkEvent::Key(CTRL, true)]);
    // Releases are never refused, even once the foreground is ours.
    *g.probe.foreground.lock().unwrap() = Some(window(7, Some(&display(0, true).id)));
    assert_eq!(g.run(Command::Release), Outcome::Succeeded);
    assert_eq!(g.log.input_events().last(), Some(&SinkEvent::Key(CTRL, false)));
}

/// A session watch on `flags`, with nothing to release; keep the rest while it is used.
fn side_guard(flags: &Arc<CallFlags>) -> (DesktopGuard, impl Sized + use<>) {
    let map = ClockMap { mono0: MonoTime(1_000_000_000), ntp0: NtpMs(4_006_385_000_000) };
    let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(MonoTime(1_000_000_000), map));
    let (senders, rings) = Rings::new(&clock);
    let ctx = DesktopCtx { release: ReleaseHandle::default(), ui: senders.ui.clone(), overlay: None };
    (DesktopGuard::new(ctx, Arc::clone(flags), None), (senders, rings))
}

/// Runs `cmd` on its own thread, as the executor's thread would, and waits until it is waiting on
/// the pause.
fn waiting_step(g: Granted, cmd: Command) -> thread::JoinHandle<(Outcome, Granted)> {
    let flags = Arc::clone(&g.flags);
    let mut g = g;
    let step = thread::spawn(move || (g.run(cmd), g));
    wait_until("the step to wait on the pause", || flags.waiting() == 1);
    step
}

/// Only the wait: this watch releases through no lane, so nothing interrupts the step after it
/// (with a lane it ends `Interrupted`: `a_click_that_waited_out_a_secure_desktop_is_interrupted_and_sends_nothing`).
#[test]
fn a_paused_step_waits_and_goes_on_when_the_users_desktop_is_back() {
    let g = granted();
    let (mut guard, _keep) = side_guard(&g.flags);
    let log = g.log.clone();
    let t0 = Instant::now();
    guard.on(DesktopNotice::Secure { secure: true, at: t0 });
    let step = waiting_step(g, mv(200.0, 300.0));
    assert!(log.input_events().is_empty(), "nothing goes while paused: {:?}", log.input_events());
    guard.on(DesktopNotice::Secure { secure: false, at: t0 });
    let (outcome, g) = step.join().unwrap();
    assert_eq!(outcome, Outcome::Succeeded, "the user's desktop is back: the call goes on");
    assert_eq!(log.input_events(), [SinkEvent::Move(ScreenPx { x: 400, y: 600 })]);
    assert_eq!(g.flags.waiting(), 0);
}

#[test]
fn a_paused_step_fails_when_the_call_ends_meanwhile() {
    type End = fn(&mut DesktopGuard, &CallFlags, Instant);
    let cases: [(&str, End, &str); 3] = [
        ("30 s of secure desktop", |g, _, t0| g.on(DesktopNotice::Secure { secure: true, at: t0 + SECURE_WAIT }), "SECURE_DESKTOP"),
        ("a lock", |g, _, _| g.on(DesktopNotice::Lock), "SKYDIVE_CALL_ENDED"),
        ("the call stopped (its watch dropped)", |_, f, _| f.close(), "SKYDIVE_CALL_ENDED"),
    ];
    for (what, end, why) in cases {
        let g = granted();
        *g.probe.foreground.lock().unwrap() = Some(window(1, Some(&display(0, true).id)));
        let (mut guard, _keep) = side_guard(&g.flags);
        let (flags, log, t0) = (Arc::clone(&g.flags), g.log.clone(), Instant::now());
        guard.on(DesktopNotice::Secure { secure: true, at: t0 });
        let step = waiting_step(g, Command::Press(KeyRef::Char('a')));
        end(&mut guard, &flags, t0);
        let (outcome, mut g) = step.join().unwrap();
        assert_eq!(outcome, refused(why), "{what}");
        assert!(log.input_events().is_empty(), "{what}: {:?}", log.input_events());
        assert_eq!(g.run(mv(200.0, 300.0)), refused(why), "{what}: no step goes once the call is over");
    }
}

#[test]
fn a_display_change_without_the_granted_monitor_refuses_steps_until_it_is_back() {
    let mut g = granted();
    assert!(g.maps.mapper(CoordEpoch(1)).is_some());
    // The second monitor goes away: the granted one is still there, steps go on.
    *g.probe.displays.lock().unwrap() = vec![display(0, true)];
    assert!(g.maps.mapper(CoordEpoch(2)).is_some());
    assert_eq!(g.run(mv(200.0, 300.0)), Outcome::Succeeded);
    // The granted monitor goes away: steps are refused (the session watch decides whether it is
    // gone, at two looks in a row).
    *g.probe.displays.lock().unwrap() = vec![display(1, true)];
    assert!(g.maps.mapper(CoordEpoch(3)).is_some());
    assert_eq!(g.run(mv(100.0, 300.0)), refused("DISPLAY_GRANT_REQUIRED"));
    assert!(g.flags.display_missing() && g.flags.end_reason().is_none());
    // It was a flicker: back at the next display epoch, steps go again.
    *g.probe.displays.lock().unwrap() = vec![display(0, true), display(1, false)];
    assert!(g.maps.mapper(CoordEpoch(4)).is_some());
    assert_eq!(g.run(mv(100.0, 300.0)), Outcome::Succeeded);
}

#[test]
fn a_tick_after_the_call_is_over_never_pauses_it_again() {
    let g = granted();
    let (mut guard, _keep) = side_guard(&g.flags);
    g.flags.close(); // the watch is being dropped
    guard.on(DesktopNotice::Secure { secure: true, at: Instant::now() });
    assert!(!g.flags.paused());
}

#[test]
fn a_click_that_waited_out_a_secure_desktop_is_interrupted_and_sends_nothing() {
    // A real input lane whose maps are the grant's, and a session watch releasing through it.
    let (maps, flags, _probe) = granted_maps();
    let map = ClockMap { mono0: MonoTime(1_000_000_000), ntp0: NtpMs(4_006_385_000_000) };
    let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(MonoTime(1_000_000_000), map));
    let (senders, mut rings) = Rings::new(&clock);
    let (sink, lane_log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let origin = InstantMap::sample(clock.as_ref());
    let lane = InputLane::spawn(sink, maps, InputEpoch::new(), Config::default(), senders.executor.clone(), origin).unwrap();
    let ctx = DesktopCtx { release: lane.release_handle(), ui: senders.ui.clone(), overlay: None };
    let mut guard = DesktopGuard::new(ctx, Arc::clone(&flags), None);
    let t0 = Instant::now();
    guard.on(DesktopNotice::Secure { secure: true, at: t0 });
    // The model clicks at (100, 100), on the granted monitor: the step waits on the pause.
    let arena = BumpArena::<64>::new();
    let click = Effect::Execute { id: IdStr::new("click").unwrap(), cmd: core::Command::Click { button: None }, epoch: Epoch(1) };
    lane.sink().send(Emitted::Effect { effect: click, arena: arena.read() }).unwrap();
    wait_until("the click to wait on the pause", || flags.waiting() == 1);
    // On the secure desktop the pointer moves onto the droid's window, unseen by the hooks.
    lane_log.set_cursor(ScreenPx { x: 950, y: 600 });
    guard.on(DesktopNotice::Secure { secure: false, at: t0 + Duration::from_secs(2) });
    let deadline = Instant::now() + LIMIT;
    let report = loop {
        if let Some(s) = rings.executor.try_next() {
            let InputKind::ExecReport(r) = s.item else { panic!("not a report: {:?}", s.item) };
            break r;
        }
        assert!(Instant::now() < deadline, "no report");
        thread::yield_now();
    };
    assert_eq!(report.status, ResultStatus::Interrupted, "{report:?}");
    assert!(lane_log.input_events().is_empty(), "nothing reached the desktop: {:?}", lane_log.input_events());
    lane.end();
}
