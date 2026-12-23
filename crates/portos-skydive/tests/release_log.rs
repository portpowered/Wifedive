//! I13 for wire Task 19's log lines, with the worker's own filter at `RUST_LOG=trace`: a call that
//! holds shift, waits out a secure desktop and ends on a screen lock; a step the display grant
//! refuses (an elevated one named by its program's file name only); the granted display lost; a
//! held-input file released at start. They log what happened and counts, never a
//! token, account id or session id. Offline (`FakeSink`, the fake server); its own binary: the
//! subscriber is the process's.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::significant_drop_tightening)]

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use portos_computer_use::grant::{DisplayInfo, Elevation, ScreenPoint, ScreenRect, WindowId, WindowInfo};
use portos_computer_use::{DisplayGrant, DisplaySelection};
use portos_desktop_contract::keys::Key;
use portos_skydive::ledger_file::{Held, HeldFile, release_stale};
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::time::{ClockMap, MonoTime, NtpMs};
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::InputEpoch;
use portos_skydive_input::executor::{Config, FixedMap, MapSource};
use portos_skydive_input::fake::{FakeSink, SinkEvent};
use portos_skydive_session::edge::desktop::{CallFlags, DesktopCtx, DesktopGuard, DesktopNotice, ScriptedDesktop};
use portos_skydive_session::edge::grant::{GrantedMaps, WindowProbe};
use portos_skydive_session::edge::input::{ReleaseHandle, SinkLane};
use portos_skydive_session::edge::{LoopClock, ManualClock};
use portos_skydive_session::rings::Rings;
use portos_skydive_session::session::Session;
use portos_testkit::skydive::{FAKE_SECRETS, FakeSkydive, Script, Step};
use serde_json::json;
use tracing_subscriber::util::SubscriberInitExt;

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
use call::LIMIT;

const SHIFT: Key = Key { vk: 0x10, extended: false };

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(2));
    }
}

/// No window anywhere: every pointer step is outside the grant.
struct Nowhere;

impl WindowProbe for Nowhere {
    fn window_at(&self, _: ScreenPoint) -> Option<WindowInfo> {
        None
    }

    fn foreground(&self) -> Option<WindowInfo> {
        None
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        Vec::new()
    }
}

/// An elevated Task Manager in the foreground of the only monitor.
struct Elevated;

impl WindowProbe for Elevated {
    fn candidates(&self) -> Option<Vec<portos_skydive_session::edge::spotlight::Candidate>> {
        Some(vec![portos_skydive_session::edge::spotlight::Candidate { info: self.foreground()?, title: FAKE_SECRETS.join(" ") }])
    }

    fn refresh(&self, _: WindowId) -> Option<WindowInfo> {
        self.foreground()
    }

    fn window_at(&self, _: ScreenPoint) -> Option<WindowInfo> {
        self.foreground()
    }

    fn foreground(&self) -> Option<WindowInfo> {
        let monitor = Some(screen().id);
        Some(WindowInfo { window_id: WindowId(9), process_id: 77, app_id: "taskmgr.exe".into(), elevation: Elevation::Yes, monitor })
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        vec![screen()]
    }
}

fn screen() -> DisplayInfo {
    DisplayInfo { id: "d1".into(), primary: true, bounds: ScreenRect { x: 0, y: 0, width: 100, height: 100 } }
}

fn granted_maps(probe: Box<dyn WindowProbe>) -> (GrantedMaps, Arc<Mutex<DisplayGrant>>) {
    let mut grant = DisplayGrant::new(DisplaySelection::Primary);
    grant.bind(&[screen()]).unwrap();
    let grant = Arc::new(Mutex::new(grant));
    let inner = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 100, 100, 96)).unwrap()));
    (GrantedMaps::new(inner, Arc::clone(&grant), probe, Arc::new(CallFlags::default())), grant)
}

/// A session watch on `grant` sees the displays without it.
fn the_granted_display_goes(grant: Arc<Mutex<DisplayGrant>>) {
    let map = ClockMap { mono0: MonoTime(1_000_000_000), ntp0: NtpMs(4_006_385_000_000) };
    let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(MonoTime(1_000_000_000), map));
    let (senders, _rings) = Rings::new(&clock);
    let ctx = DesktopCtx { release: ReleaseHandle::default(), ui: senders.ui.clone(), overlay: None };
    let mut guard = DesktopGuard::new(ctx, Arc::new(CallFlags::default()), Some(grant));
    guard.on_displays(Vec::new());
    guard.on_displays(Vec::new());
}

fn a_call_that_waits_out_a_secure_desktop_and_ends_on_a_lock() {
    let hold = json!({"type": "computer.commands", "event_id": "event_hold", "batch_seq": 1, "updates": [
        {"op": "ready", "command_id": "cmd_hold", "command": {"type": "computer.hold", "key": "shift"}}]});
    let steps = vec![
        Step::SessionCreated,
        Step::AwaitClient { type_: "input.text.append".into(), timeout: LIMIT },
        Step::SendFresh(hold),
        Step::AwaitClient { type_: "computer.command.results".into(), timeout: LIMIT },
    ];
    let fake = FakeSkydive::start(Script { steps, accept_text: false });
    let (mut deps, _) = call::deps(&fake.endpoint());
    let (sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap()));
    deps.input = Box::new(SinkLane { sink, maps, epoch: InputEpoch::new(), config: Config::default() });
    let (desktop, feed) = ScriptedDesktop::new();
    deps.desktop = Box::new(desktop);
    let session = Session::start(deps).unwrap();
    wait_until("the call to open", || session.status().phase == Phase::Open);
    session.say("hold shift".into(), TextSource::Typed).unwrap();
    wait_until("shift down", || log.input_events().contains(&SinkEvent::Key(SHIFT, true)));
    let t0 = Instant::now();
    feed.send(DesktopNotice::Secure { secure: true, at: t0 });
    wait_until("the pause", || session.status().paused);
    feed.send(DesktopNotice::Secure { secure: false, at: t0 + Duration::from_secs(1) });
    wait_until("the pause to end", || !session.status().paused);
    feed.send(DesktopNotice::Lock);
    wait_until("the call to end", || matches!(session.status().phase, Phase::Closing | Phase::Closed));
    let _ = session.stop();
}

#[test]
fn the_release_paths_log_what_happened_and_no_secret() {
    let capture = Capture::default();
    let writer = capture.clone();
    let spec = portos_skydive_transport::log::spec_from(None, Some("trace".into()));
    portos_skydive_transport::log::subscriber(&spec, move || writer.clone()).try_init().unwrap();

    a_call_that_waits_out_a_secure_desktop_and_ends_on_a_lock();

    let (maps, _) = granted_maps(Box::new(Nowhere));
    assert_eq!(maps.allow_pointer(ScreenPx { x: 5, y: 5 }), Err("OUTSIDE_GRANT"));
    assert_eq!(maps.allow_keys(), Err("OUTSIDE_GRANT"));
    let (maps, grant) = granted_maps(Box::new(Elevated));
    assert_eq!(maps.allow_keys(), Err("ELEVATED_TARGET"));
    let failure = maps.spotlight(FAKE_SECRETS[0], &|| true).unwrap_err();
    assert_eq!(failure.kind, "DENIED");
    assert_eq!(failure.reason, "ELEVATED_TARGET");
    the_granted_display_goes(grant);

    let dir = tempfile::tempdir().unwrap();
    let file = HeldFile::in_dir(dir.path());
    file.write(&Held { keys: vec![SHIFT], ..Held::default() }).unwrap();
    let (mut sink, _) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    assert_eq!(release_stale(&file, &mut sink), 1);

    let text = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    for line in [
        "a secure desktop is up",
        "the user's desktop is back",
        "the session was locked; held input released",
        "a pointer step was refused: OUTSIDE_GRANT",
        "a key step was refused: OUTSIDE_GRANT",
        "a key step was refused: ELEVATED_TARGET (taskmgr.exe)",
        "Spotlight resolution failed",
        "the granted display went away; held input released, the call ends",
        "released 1 held inputs",
    ] {
        assert_eq!(text.matches(line).count(), 1, "{line:?} once");
    }
    for secret in FAKE_SECRETS {
        assert!(!text.contains(secret), "a secret was logged");
    }
    assert!(!text.to_ascii_lowercase().contains("bearer"), "an authorization header was logged");
}
