//! Wire Task 19: the release table (wire plan "Release"), one test per row at least, the display
//! grant at each step, and the held-input file. Everything here is offline: the executor runs on
//! `FakeSink` (its `SinkLog` says what reached the desktop), the session calls the fake Skydive
//! server on loopback, and the session watch is fed by the test (`ScriptedDesktop`). The grant at
//! each step (and a step waiting on a pause) is in `tests/release_grant.rs`. The panic row
//! is in `tests/release_panic.rs` (the panic hook is per process); the live row (a killed worker on
//! the real desktop) is in `tests/live_release.rs`, ignored and gated.
//!
//! | row | test |
//! | --- | --- |
//! | normal close, end-call, hangup, server close | `end_call_releases_a_held_key`, `a_server_close_releases_a_held_key` |
//! | connection lost | `a_lost_connection_releases_a_held_key` |
//! | real mouse/keyboard | `real_input_releases_a_held_key_and_the_call_goes_on` |
//! | screen lock, user switch, logoff | `a_screen_lock_releases_at_once_and_ends_the_call`, `the_guard_ends_the_grant_on_lock_logoff_and_switch` |
//! | computer sleeps (`PBT_APMSUSPEND`, wave 3 Task 46) | `sleep_releases_a_held_key_and_ends_the_call_suspended`, `the_guard_releases_before_it_ends_the_call_on_sleep`, `tests/release_sleep.rs` (lock first, a blocked executor), `tests/worker.rs` (`say`) |
//! | secure desktop (CX C5) | `a_secure_desktop_pauses_then_ends_the_call_after_30_s`, `the_guard_waits_out_a_short_secure_desktop`, `release_grant.rs` |
//! | granted display lost | `losing_the_granted_display_releases_and_ends_the_call`, `the_guard_ends_the_call_when_the_granted_display_goes` (two looks in a row) |
//! | panic on any skydive thread | `tests/release_panic.rs` |
//! | `SessionHandle` dropped | `dropping_the_handle_releases_a_held_key` |
//! | worker process killed | `a_stale_file_is_released_at_start`, `the_file_mirrors_what_is_down`, `tests/live_release.rs` |
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use portos_computer_use::DisplayGrant;
use portos_computer_use::DisplaySelection;
use portos_computer_use::grant::{DisplayInfo, Elevation, ScreenRect, WindowId, WindowInfo};
use portos_desktop_contract::keys::Key;
use portos_skydive::ledger_file::{FILE_NAME, Held, HeldFile, LedgerSink, release_stale};
use portos_skydive::worker::CallStatus;
use portos_skydive::{SkydiveConfig, deps};
use portos_skydive_core::bounded::BumpArena;
use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::{Epoch, IdStr};
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::time::{ClockMap, MonoTime, NtpMs};
use portos_skydive_core::wire::types as core;
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_input::command::Button;
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::InputEpoch;
use portos_skydive_input::executor::{Config, FixedMap};
use portos_skydive_input::fake::{FakeSink, SinkEvent, SinkLog};
use portos_skydive_input::sink::{InputSink, KeyPhase};
use portos_skydive_session::edge::desktop::{
    CallFlags, DesktopCtx, DesktopGuard, DesktopNotice, SECURE_WAIT, ScriptedDesktop, power_notice, wts_notice,
};
use portos_skydive_session::edge::input::{InputLane, InstantMap, SinkLane, joiner};
use portos_skydive_session::edge::{EffectSink, LoopClock, ManualClock, UiIn};
use portos_skydive_session::rings::Rings;
use portos_skydive_session::session::{Session, SessionDeps, SessionHandle};
use portos_testkit::skydive::{FakeSkydive, Script, Step};
use serde_json::json;

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
use call::LIMIT;

const SHIFT: Key = Key { vk: 0x10, extended: false };
const CTRL: Key = Key { vk: 0x11, extended: false };
/// A poll interval inside a deadline loop.
const POLL: Duration = Duration::from_millis(2);

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(POLL);
    }
}

// --- Sessions holding a key ------------------------------------------------------------------

/// `session.created`; on the typed text (which opens the input context commands are judged fresh
/// against) a `computer.hold "shift"` stamped fresh, its result awaited, then `then`.
fn hold_shift(then: Vec<Step>) -> Script {
    let hold = json!({"type": "computer.commands", "event_id": "event_hold", "batch_seq": 1, "updates": [
        {"op": "ready", "command_id": "cmd_hold", "command": {"type": "computer.hold", "key": "shift"}}]});
    let mut steps = vec![
        Step::SessionCreated,
        Step::AwaitClient { type_: "input.text.append".into(), timeout: LIMIT },
        Step::SendFresh(hold),
        Step::AwaitClient { type_: "computer.command.results".into(), timeout: LIMIT },
    ];
    steps.extend(then);
    Script { steps, accept_text: false }
}

/// A call to `fake` with its executor on a `FakeSink` whose input epoch the test holds.
fn deps_with_epoch(fake: &FakeSkydive) -> (SessionDeps, SinkLog, InputEpoch) {
    let (mut deps, _) = call::deps(&fake.endpoint());
    let (sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap()));
    let epoch = InputEpoch::new();
    deps.input = Box::new(SinkLane { sink, maps, epoch: epoch.clone(), config: Config::default() });
    (deps, log, epoch)
}

fn shift_ups(log: &SinkLog) -> usize {
    log.input_events().iter().filter(|e| **e == SinkEvent::Key(SHIFT, false)).count()
}

/// Starts a call that holds shift, and waits until the fake desktop has it down.
fn holding(fake: &FakeSkydive, deps: SessionDeps, log: &SinkLog) -> SessionHandle {
    let session = Session::start(deps).unwrap();
    wait_until("the call to open", || session.status().phase == Phase::Open);
    session.say("hold shift".into(), TextSource::Typed).unwrap();
    let deadline = Instant::now() + LIMIT;
    while !log.input_events().contains(&SinkEvent::Key(SHIFT, true)) {
        assert!(
            Instant::now() < deadline,
            "shift never went down: {:?} {:?} {:?}",
            log.input_events(),
            fake.received(),
            fake.script_error()
        );
        thread::sleep(POLL);
    }
    assert_eq!(shift_ups(log), 0, "held, not tapped: {:?}", log.input_events());
    let _ = fake;
    session
}

#[test]
fn end_call_releases_a_held_key() {
    let fake = FakeSkydive::start(hold_shift(Vec::new()));
    let (deps, log, _) = deps_with_epoch(&fake);
    let session = holding(&fake, deps, &log);
    let _ = session.stop();
    assert_eq!(shift_ups(&log), 1, "{:?}", log.input_events());
    let joined_by = joiner::last();
    assert!(joined_by.as_deref().is_some_and(|n| n != "skydive-loop"), "the executor is never joined on the loop (I16): {joined_by:?}");
}

#[test]
fn a_server_close_releases_a_held_key() {
    let fake = FakeSkydive::start(hold_shift(vec![Step::Close]));
    let (deps, log, _) = deps_with_epoch(&fake);
    let session = Session::start(deps).unwrap();
    wait_until("the call to open", || session.status().phase == Phase::Open);
    session.say("hold shift".into(), TextSource::Typed).unwrap();
    // The server closes as soon as the hold's result reaches it, which on a slow machine can be
    // before this thread sees shift down: check the order of what reached the desktop instead.
    wait_until("the session to end by itself", || session.is_finished());
    let _ = session.join();
    let events = log.input_events();
    let down = events.iter().position(|e| *e == SinkEvent::Key(SHIFT, true)).expect("shift went down");
    let up = events.iter().position(|e| *e == SinkEvent::Key(SHIFT, false)).expect("shift came up");
    assert!(down < up, "{events:?}");
    assert_eq!(shift_ups(&log), 1, "{events:?}");
}

#[test]
fn a_lost_connection_releases_a_held_key() {
    let fake = FakeSkydive::start(hold_shift(Vec::new()));
    let (deps, log, _) = deps_with_epoch(&fake);
    let session = holding(&fake, deps, &log);
    drop(fake); // the server goes away: ICE notices within the tests' liveness
    wait_until("the session to end by itself", || session.is_finished());
    let _ = session.join();
    assert_eq!(shift_ups(&log), 1, "{:?}", log.input_events());
}

#[test]
fn real_input_releases_a_held_key_and_the_call_goes_on() {
    let fake = FakeSkydive::start(hold_shift(Vec::new()));
    let (deps, log, epoch) = deps_with_epoch(&fake);
    let session = holding(&fake, deps, &log);
    epoch.bump(); // what the hooks do when the person moves the mouse or types
    wait_until("shift up after real input", || shift_ups(&log) == 1);
    assert_eq!(session.status().phase, Phase::Open, "real input never ends the call");
    let _ = session.stop();
    assert_eq!(shift_ups(&log), 1, "released once: {:?}", log.input_events());
}

#[test]
fn dropping_the_handle_releases_a_held_key() {
    let fake = FakeSkydive::start(hold_shift(Vec::new()));
    let (deps, log, _) = deps_with_epoch(&fake);
    let session = holding(&fake, deps, &log);
    drop(session);
    assert_eq!(shift_ups(&log), 1, "{:?}", log.input_events());
}

#[test]
fn a_screen_lock_releases_at_once_and_ends_the_call() {
    let fake = FakeSkydive::start(hold_shift(Vec::new()));
    let (mut deps, log, _) = deps_with_epoch(&fake);
    let (desktop, feed) = ScriptedDesktop::new();
    deps.desktop = Box::new(desktop);
    let session = holding(&fake, deps, &log);
    feed.send(DesktopNotice::Lock);
    wait_until("shift up on the lock", || shift_ups(&log) == 1);
    wait_until("the call to end", || matches!(session.status().phase, Phase::Closing | Phase::Closed));
    let _ = session.stop();
    assert_eq!(shift_ups(&log), 1, "{:?}", log.input_events());
}

/// G2 (wave 3 Task 46): the computer going to sleep ends the call as a lock does. The held shift
/// is up before `session.close` reaches the server, and the route's reason is `SKYDIVE_SUSPENDED`,
/// which has no droid card.
#[test]
fn sleep_releases_a_held_key_and_ends_the_call_suspended() {
    let fake = FakeSkydive::start(hold_shift(Vec::new()));
    let (mut deps, log, _) = deps_with_epoch(&fake);
    let (desktop, feed) = ScriptedDesktop::new();
    deps.desktop = Box::new(desktop);
    let session = holding(&fake, deps, &log);
    feed.send(power_notice(4).unwrap()); // PBT_APMSUSPEND
    wait_until("session.close at the server", || fake.received().iter().any(|m| m["type"] == "session.close"));
    assert_eq!(shift_ups(&log), 1, "released before the close: {:?}", log.input_events());
    wait_until("the call to close", || matches!(session.status().phase, Phase::Closing | Phase::Closed));
    let status = session.status();
    assert_eq!(status.end_reason, Some("SKYDIVE_SUSPENDED"));
    let attributes = CallStatus { call_state: "closing", session: Some(status) }.attributes();
    assert_eq!(attributes.reason.as_deref(), Some("SKYDIVE_SUSPENDED"), "the route's reason stands before user_stop");
    // The sleep ends the session by itself: no stop of the test's own.
    wait_until("the session the sleep ended to finish", || session.is_finished());
    let _ = session.join();
    assert_eq!(shift_ups(&log), 1, "{:?}", log.input_events());
    assert_eq!(fake.offers(), 1, "nothing reconnects after the sleep");
}

#[test]
fn a_secure_desktop_pauses_then_ends_the_call_after_30_s() {
    let fake = FakeSkydive::start(hold_shift(Vec::new()));
    let (mut deps, log, _) = deps_with_epoch(&fake);
    let (desktop, feed) = ScriptedDesktop::new();
    deps.desktop = Box::new(desktop);
    let session = holding(&fake, deps, &log);
    let t0 = Instant::now();
    feed.send(DesktopNotice::Secure { secure: true, at: t0 });
    wait_until("shift up and the call paused", || shift_ups(&log) == 1 && session.status().paused);
    assert_eq!(session.status().phase, Phase::Open, "paused, not ended");
    feed.send(DesktopNotice::Secure { secure: true, at: t0 + SECURE_WAIT.checked_sub(Duration::from_millis(1)).unwrap() });
    feed.send(DesktopNotice::Secure { secure: true, at: t0 + SECURE_WAIT });
    wait_until("the call to end with SECURE_DESKTOP", || session.status().end_reason == Some("SECURE_DESKTOP"));
    wait_until("the call to close", || matches!(session.status().phase, Phase::Closing | Phase::Closed));
    let _ = session.stop();
}

#[test]
fn losing_the_granted_display_releases_and_ends_the_call() {
    let fake = FakeSkydive::start(hold_shift(Vec::new()));
    let (mut deps, log, _) = deps_with_epoch(&fake);
    let mut grant = DisplayGrant::new(DisplaySelection::Primary);
    grant.bind(&[display(0, true), display(1, false)]).unwrap();
    let (desktop, feed) = ScriptedDesktop::with(Arc::new(CallFlags::default()), Some(Arc::new(Mutex::new(grant))));
    deps.desktop = Box::new(desktop);
    let session = holding(&fake, deps, &log);
    feed.displays(vec![display(0, true)]);
    feed.displays(vec![display(1, true)]); // the granted monitor is unplugged: one look is a flicker
    feed.displays(vec![display(1, true)]); // the second look in a row ends the call
    wait_until("shift up on the lost display", || shift_ups(&log) == 1);
    wait_until("the call to end with DISPLAY_GRANT_REQUIRED", || session.status().end_reason == Some("DISPLAY_GRANT_REQUIRED"));
    wait_until("the call to close", || matches!(session.status().phase, Phase::Closing | Phase::Closed));
    let _ = session.stop();
    assert_eq!(shift_ups(&log), 1, "{:?}", log.input_events());
}

// --- The session watch, without a session -----------------------------------------------------

struct Watched {
    guard: DesktopGuard,
    log: SinkLog,
    flags: Arc<CallFlags>,
    grant: Arc<Mutex<DisplayGrant>>,
    ui: portos_skydive_session::rings::RingRx<UiIn>,
    lane: InputLane,
    _senders: portos_skydive_session::rings::Senders,
}

/// A guard on a real input lane (on `FakeSink`) that holds shift, and a bound grant.
fn watched() -> Watched {
    let map = ClockMap { mono0: MonoTime(1_000_000_000), ntp0: NtpMs(4_006_385_000_000) };
    let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(MonoTime(1_000_000_000), map));
    let (senders, rings) = Rings::new(&clock);
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap()));
    let origin = InstantMap::sample(clock.as_ref());
    let lane = InputLane::spawn(sink, maps, InputEpoch::new(), Config::default(), senders.executor.clone(), origin).unwrap();
    // The model holds shift, through the loop's sink as a call would.
    let mut arena = BumpArena::<64>::new();
    let key = core::Key::Named(arena.alloc_str("shift").unwrap());
    let hold = Effect::Execute { id: IdStr::new("hold").unwrap(), cmd: core::Command::Hold { key }, epoch: Epoch(1) };
    lane.sink().send(Emitted::Effect { effect: hold, arena: arena.read() }).unwrap();
    wait_until("shift down", || log.input_events() == [SinkEvent::Key(SHIFT, true)]);
    let mut grant = DisplayGrant::new(DisplaySelection::Primary);
    grant.bind(&[display(0, true)]).unwrap();
    let grant = Arc::new(Mutex::new(grant));
    let flags = Arc::new(CallFlags::default());
    let ctx = DesktopCtx { release: lane.release_handle(), ui: senders.ui.clone(), overlay: None };
    let guard = DesktopGuard::new(ctx, Arc::clone(&flags), Some(Arc::clone(&grant)));
    Watched { guard, log, flags, grant, ui: rings.ui, lane, _senders: senders }
}

impl Watched {
    fn stops(&mut self) -> usize {
        std::iter::from_fn(|| self.ui.try_next()).filter(|s| matches!(s.item, UiIn::Stop)).count()
    }
}

#[test]
fn the_guard_ends_the_grant_on_lock_logoff_and_switch() {
    for (code, notice) in
        [(7, DesktopNotice::Lock), (6, DesktopNotice::Logoff), (2, DesktopNotice::Disconnect), (4, DesktopNotice::Disconnect)]
    {
        assert_eq!(wts_notice(code), Some(notice), "WTS code {code}");
        let mut w = watched();
        w.guard.on(notice);
        assert_eq!(w.stops(), 1, "{notice:?} ends the call");
        let refused = w.grant.lock().unwrap().check_keys(window(1, Some(&display(0, true).id)));
        assert!(refused.is_err(), "{notice:?}: the grant ended, nothing more may be sent");
        // The lane was told to release: shift comes up on its thread.
        let log = w.log.clone();
        wait_until("shift up", || log.input_events().contains(&SinkEvent::Key(SHIFT, false)));
        w.guard.on(DesktopNotice::Lock);
        assert_eq!(w.stops(), 0, "ended once");
        w.lane.end();
    }
    for code in [0, 1, 3, 5, 8, 9] {
        assert_eq!(wts_notice(code), None, "WTS code {code} changes nothing");
    }
}

/// G1 (wave 3 Task 46): a sleep notice ends the grant and the call (`UserStop`), and the ups have
/// reached the desktop (`SinkLog`) by the time the notice returns: before the machine may sleep and
/// before the `UserStop`. A resume changes nothing: nothing reconnects.
#[test]
fn the_guard_releases_before_it_ends_the_call_on_sleep() {
    // PBT_APMSUSPEND; then PBT_APMRESUMESUSPEND, PBT_APMRESUMEAUTOMATIC, PBT_APMPOWERSTATUSCHANGE
    // and PBT_POWERSETTINGCHANGE.
    assert_eq!(power_notice(4), Some(DesktopNotice::Suspend));
    for code in [7, 18, 10, 0x8013] {
        assert_eq!(power_notice(code), None, "power code {code} changes nothing");
    }
    let mut w = watched();
    w.guard.on(DesktopNotice::Suspend);
    assert_eq!(w.log.input_events(), [SinkEvent::Key(SHIFT, true), SinkEvent::Key(SHIFT, false)], "up before the notice returned");
    assert_eq!(w.stops(), 1, "the call ends");
    assert_eq!((w.flags.end_reason(), w.flags.paused()), (Some("SKYDIVE_SUSPENDED"), false));
    assert_eq!(w.flags.wait_go(), Err("SKYDIVE_SUSPENDED"), "a waiting step fails with the reason");
    let refused = w.grant.lock().unwrap().check_keys(window(1, Some(&display(0, true).id)));
    assert!(refused.is_err(), "the grant ended, as at a lock");
    // On resume Windows may lock or tick again: the call is over, nothing more ends or starts.
    w.guard.on(DesktopNotice::Lock);
    w.guard.on(DesktopNotice::Secure { secure: false, at: Instant::now() });
    assert_eq!(w.stops(), 0, "ended once");
    w.lane.end();
    assert_eq!(shift_ups(&w.log), 1, "{:?}", w.log.input_events());
}

#[test]
fn the_guard_waits_out_a_short_secure_desktop() {
    let mut w = watched();
    let t0 = Instant::now();
    w.guard.on(DesktopNotice::Secure { secure: false, at: t0 });
    assert!(!w.flags.paused());
    w.guard.on(DesktopNotice::Secure { secure: true, at: t0 });
    assert!(w.flags.paused(), "a secure desktop pauses the call");
    let log = w.log.clone();
    wait_until("shift up on the secure desktop", || log.input_events().contains(&SinkEvent::Key(SHIFT, false)));
    w.guard.on(DesktopNotice::Secure { secure: true, at: t0 + Duration::from_secs(29) });
    w.guard.on(DesktopNotice::Secure { secure: false, at: t0 + Duration::from_secs(29) });
    assert!(!w.flags.paused(), "the user's desktop is back");
    assert_eq!((w.stops(), w.flags.end_reason()), (0, None), "29 s is not 30");
    // A new secure desktop counts from its own start.
    let t1 = t0 + Duration::from_secs(40);
    w.guard.on(DesktopNotice::Secure { secure: true, at: t1 });
    w.guard.on(DesktopNotice::Secure { secure: true, at: t1 + Duration::from_secs(29) });
    assert_eq!(w.stops(), 0);
    w.guard.on(DesktopNotice::Secure { secure: true, at: t1 + SECURE_WAIT });
    assert_eq!((w.stops(), w.flags.end_reason(), w.flags.paused()), (1, Some("SECURE_DESKTOP"), false));
    w.lane.end();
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

#[test]
fn the_guard_ends_the_call_when_the_granted_display_goes() {
    let mut w = watched();
    w.guard.on_displays(vec![display(0, true), display(1, false)]);
    assert_eq!((w.stops(), w.flags.end_reason(), w.flags.display_missing()), (0, None, false), "the granted monitor is there");
    // A flicker: one look without it refuses steps, and the next look with it clears that.
    w.guard.on_displays(vec![display(1, true)]);
    assert_eq!((w.stops(), w.flags.end_reason(), w.flags.display_missing()), (0, None, true));
    w.guard.on_displays(vec![display(0, true)]);
    assert_eq!((w.stops(), w.flags.display_missing()), (0, false), "back: the misses start again");
    w.guard.on_displays(vec![display(1, true)]);
    assert_eq!(w.stops(), 0, "one miss again, not two in a row");
    w.guard.on_displays(vec![display(1, true)]);
    assert_eq!((w.stops(), w.flags.end_reason()), (1, Some("DISPLAY_GRANT_REQUIRED")));
    let log = w.log.clone();
    wait_until("shift up", || log.input_events().contains(&SinkEvent::Key(SHIFT, false)));
    w.guard.on_displays(vec![display(0, true)]);
    assert_eq!(w.stops(), 0, "ended once");
    w.lane.end();
}

// --- The held-input file ---------------------------------------------------------------------

#[test]
fn the_file_mirrors_what_is_down() {
    let dir = tempfile::tempdir().unwrap();
    let file = HeldFile::in_dir(dir.path());
    assert_eq!(file.path(), dir.path().join(FILE_NAME));
    let (fake, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let mut sink = LedgerSink::new(fake, file.clone());
    assert!(file.read().is_none(), "nothing held, no file");
    sink.key(SHIFT, true).unwrap();
    sink.button(Button::Left, true).unwrap();
    sink.char_key('a', KeyPhase::Down).unwrap();
    sink.char_key('b', KeyPhase::Tap).unwrap();
    let want = Held { keys: vec![SHIFT], chars: vec!['a'], buttons: vec![Button::Left] };
    assert_eq!(file.read(), Some(want.clone()), "keys, characters and buttons down");
    assert_eq!(sink.held(), &want);
    let text = std::fs::read_to_string(file.path()).unwrap();
    assert!(!text.contains("\"b\""), "a tap is never held: {text}");
    sink.key(SHIFT, false).unwrap();
    sink.char_key('a', KeyPhase::Up).unwrap();
    assert_eq!(file.read(), Some(Held { buttons: vec![Button::Left], ..Held::default() }));
    sink.button(Button::Left, false).unwrap();
    assert_eq!(file.read(), Some(Held::default()), "lists nothing when nothing is held");
    assert_eq!(log.input_events().len(), 7, "every event reached the desktop: {:?}", log.input_events());
    // Held again, then let go: each write is one whole list, padded where it is shorter.
    sink.key(CTRL, true).unwrap();
    assert_eq!(file.read(), Some(Held { keys: vec![CTRL], ..Held::default() }));
    sink.key(CTRL, false).unwrap();
    assert_eq!(file.read(), Some(Held::default()));
    drop(sink);
    assert!(file.read().is_none(), "removed when the sink ends with nothing held");
}

/// A down writes the file in place through the handle the sink keeps: no new file and no rename
/// on a click's path, and the file is one whole list after every write.
#[test]
fn the_file_is_written_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let file = HeldFile::in_dir(dir.path());
    let (fake, _log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let mut sink = LedgerSink::new(fake, file.clone());
    sink.key(SHIFT, true).unwrap();
    sink.char_key('a', KeyPhase::Down).unwrap();
    let longest = std::fs::metadata(file.path()).unwrap().len();
    sink.char_key('a', KeyPhase::Up).unwrap();
    sink.key(SHIFT, false).unwrap();
    for _ in 0..50 {
        sink.button(Button::Left, true).unwrap();
        assert_eq!(file.read(), Some(Held { buttons: vec![Button::Left], ..Held::default() }));
        sink.button(Button::Left, false).unwrap();
        assert_eq!(file.read(), Some(Held::default()));
    }
    assert_eq!(std::fs::metadata(file.path()).unwrap().len(), longest, "never shortened: shorter lists are padded");
    let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, [FILE_NAME], "no temporary file");
}

#[test]
fn a_down_the_file_cannot_record_is_not_sent() {
    let dir = tempfile::tempdir().unwrap();
    let not_a_dir = dir.path().join("plain-file");
    std::fs::write(&not_a_dir, "x").unwrap();
    let (fake, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let mut sink = LedgerSink::new(fake, HeldFile::in_dir(&not_a_dir));
    assert!(sink.key(SHIFT, true).is_err(), "fail closed: a crash could leave it held for good");
    assert!(sink.button(Button::Left, true).is_err());
    assert!(log.input_events().is_empty(), "{:?}", log.input_events());
    assert!(sink.held().is_empty());
    // Ups and taps still go: they hold nothing.
    sink.key(SHIFT, false).unwrap();
    sink.char_key('b', KeyPhase::Tap).unwrap();
    assert_eq!(log.input_events(), [SinkEvent::Key(SHIFT, false), SinkEvent::Char('b', KeyPhase::Tap)]);
}

#[test]
fn a_stale_file_is_released_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let file = HeldFile::in_dir(dir.path());
    // What a worker killed while holding ctrl+shift, the left button and an `é` left behind.
    let held = Held { keys: vec![CTRL, SHIFT], chars: vec!['é'], buttons: vec![Button::Left] };
    file.write(&held).unwrap();
    let (mut fake, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    assert_eq!(release_stale(&file, &mut fake), 4);
    assert_eq!(
        log.input_events(),
        [
            SinkEvent::Button(Button::Left, false),
            SinkEvent::Char('é', KeyPhase::Up),
            SinkEvent::Key(SHIFT, false),
            SinkEvent::Key(CTRL, false)
        ],
        "buttons, characters, then keys, latest first"
    );
    assert!(file.read().is_none(), "the file is gone");
    assert_eq!(release_stale(&file, &mut fake), 0, "nothing the second time");

    // A new sink in the same directory releases what the file lists before it does anything.
    file.write(&Held { keys: vec![SHIFT], ..Held::default() }).unwrap();
    let (fake, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let sink = LedgerSink::new(fake, file.clone());
    assert_eq!(log.input_events(), [SinkEvent::Key(SHIFT, false)]);
    assert!(sink.held().is_empty() && file.read().is_none());

    // A file that is not JSON lists nothing and goes.
    std::fs::write(file.path(), "not json").unwrap();
    let (mut fake, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    assert_eq!(release_stale(&file, &mut fake), 0);
    assert!(log.input_events().is_empty() && file.read().is_none());
}

#[test]
fn an_instance_on_a_test_server_never_releases_on_the_real_desktop() {
    let dir = tempfile::tempdir().unwrap();
    let file = HeldFile::in_dir(dir.path());
    file.write(&Held { keys: vec![SHIFT], ..Held::default() }).unwrap();
    let config = SkydiveConfig {
        endpoint: Some("http://127.0.0.1:9/realtime".into()),
        data_dir: Some(dir.path().to_owned()),
        ..SkydiveConfig::default()
    };
    assert_eq!(deps::release_left_held(&config), 0, "its calls act on a fake desktop: nothing of theirs is on the real one");
    assert!(file.read().is_some(), "left for an instance that acts on the real desktop");
}

#[test]
fn display_off_refuses_the_call() {
    let config = SkydiveConfig::from_value(&json!({"display": "off", "endpoint": "http://127.0.0.1:9/realtime"})).unwrap();
    let e = deps::session_deps(&config).err().unwrap();
    assert_eq!(e.code, portos_jsonrpc::error_codes::DENIED);
    assert_eq!(e.data.unwrap()["reason"], "DISPLAY_GRANT_REQUIRED");
}
