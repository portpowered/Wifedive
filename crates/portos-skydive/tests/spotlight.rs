//! W19 catalogue. The only real desktop test is ignored and doubly gated.
#![allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
// Use the actual CLI conversion without linking the CLI to the desktop worker.
#[path = "../../portos/src/exit/rpc.rs"]
mod rpc;

use std::sync::{Arc, Mutex};
use std::time::Instant;

use portos_computer_use::grant::{DisplayInfo, Elevation, ScreenPoint, ScreenRect, WindowId, WindowInfo};
use portos_computer_use::{DisplayGrant, DisplaySelection, FakeBackend};
use portos_jsonrpc::{RpcError, error_codes};
use portos_skydive_core::input::InputKind;
use portos_skydive_core::time::MonoTime;
use portos_skydive_core::wire::types::{ResultCode, ResultStatus};
use portos_skydive_input::command::{Button, Command, Coord, KeyRef};
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::{CoordEpoch, Execute, Failure, InputEpoch, Outcome};
use portos_skydive_input::executor::{Config, Executor, FixedMap};
use portos_skydive_input::fake::{FakeSink, SinkLog};
use portos_skydive_session::edge::desktop::CallFlags;
use portos_skydive_session::edge::grant::{GrantedMaps, SharedGrant, WindowProbe};
use portos_skydive_session::edge::input::{InstantMap, SinkLane, to_core_report};
use portos_skydive_session::edge::overlay::FakeOverlay;
use portos_skydive_session::edge::spotlight::Candidate;
use portos_skydive_session::session::{Session, SessionHandle};
use portos_testkit::skydive::{FakeSkydive, Script, Step};
use serde_json::{Value, json};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Scenario {
    #[default]
    Normal,
    NoPermission,
    DeniedFocus,
    LostFocus,
    Minimized,
    DeniedRestore,
    StuckRestore,
    SlowRestore,
    LostLaunch,
}

#[derive(Clone, Default)]
struct Desktop {
    scenario: Scenario,
    restored: Arc<Mutex<bool>>,
    focused: Arc<Mutex<Vec<WindowId>>>,
    backend: FakeBackend,
    attempts: Arc<Mutex<usize>>,
    elevated: bool,
    interrupt: Option<InputEpoch>,
    stalled: Arc<Mutex<bool>>,
}

impl WindowProbe for Desktop {
    fn window_at(&self, _: ScreenPoint) -> Option<WindowInfo> {
        self.foreground()
    }
    fn foreground(&self) -> Option<WindowInfo> {
        let focused = !self.focused.lock().unwrap().is_empty() && self.scenario != Scenario::LostFocus;
        self.refresh(if focused { WindowId(1) } else { WindowId(2) })
    }
    fn displays(&self) -> Vec<DisplayInfo> {
        vec![DisplayInfo { id: "main".into(), primary: true, bounds: ScreenRect { x: 0, y: 0, width: 1024, height: 660 } }]
    }
    fn candidates(&self) -> Option<Vec<Candidate>> {
        if let Some(epoch) = &self.interrupt {
            epoch.bump();
        }
        Some(vec![Candidate { info: self.refresh(WindowId(1))?, title: "Untitled".into() }])
    }
    fn refresh(&self, id: WindowId) -> Option<WindowInfo> {
        if self.scenario == Scenario::SlowRestore
            && *self.restored.lock().unwrap()
            && !std::mem::replace(&mut *self.stalled.lock().unwrap(), true)
        {
            // A slow re-probe after the restore uses up the whole activation deadline.
            std::thread::sleep(std::time::Duration::from_millis(600));
        }
        Some(WindowInfo {
            window_id: id,
            process_id: 10,
            app_id: "Notepad.exe".into(),
            monitor: Some("main".into()),
            elevation: if self.elevated { Elevation::Yes } else { Elevation::No },
        })
    }
    fn allow_foreground(&self, activator: u32) -> bool {
        assert_eq!(activator, std::process::id());
        self.scenario != Scenario::NoPermission
    }
    fn minimized(&self, _: &WindowInfo) -> bool {
        matches!(self.scenario, Scenario::Minimized | Scenario::DeniedRestore | Scenario::StuckRestore | Scenario::SlowRestore)
            && !*self.restored.lock().unwrap()
    }
    fn restore(&self, _: &WindowInfo) -> bool {
        *self.restored.lock().unwrap() = matches!(self.scenario, Scenario::Minimized | Scenario::SlowRestore);
        self.scenario != Scenario::DeniedRestore
    }
    fn focus(&self, window: &WindowInfo) -> bool {
        assert!(!self.minimized(window));
        if self.scenario == Scenario::DeniedFocus {
            return false;
        }
        self.focused.lock().unwrap().push(window.window_id);
        true
    }
    fn open(&self, grant: &SharedGrant, query: &str, permitted: &dyn Fn() -> bool) -> Result<bool, RpcError> {
        *self.attempts.lock().unwrap() += 1;
        let opened = tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(DisplayGrant::open_application(
            grant,
            &self.backend,
            query,
            permitted,
        ))?;
        if opened && self.scenario == Scenario::LostLaunch {
            return Err(RpcError::new(error_codes::OUTCOME_UNKNOWN, "lost launch reply").with_data("reason", "OUTCOME_UNKNOWN".into()));
        }
        Ok(opened)
    }
}

fn maps(probe: impl WindowProbe, own: bool) -> Arc<GrantedMaps> {
    let mut grant = DisplayGrant::new(DisplaySelection::Primary);
    grant.bind(&probe.displays()).unwrap();
    if own {
        grant.add_own_window(WindowId(1));
    }
    let inner = FixedMap(Mapper::new(DisplayRect::new(0, 0, 1024, 660, 96)).unwrap());
    Arc::new(GrantedMaps::new(Arc::new(inner), Arc::new(Mutex::new(grant)), Box::new(probe), Arc::new(CallFlags::default())))
}

struct Rig {
    exec: Executor<FakeSink>,
    epoch: InputEpoch,
    log: SinkLog,
    messages: Arc<Mutex<Vec<Option<String>>>>,
}

impl Rig {
    fn new(maps: Arc<GrantedMaps>, epoch: InputEpoch) -> Self {
        let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
        let mut exec = Executor::new(sink, maps, epoch.clone(), Config::default());
        let messages = Arc::new(Mutex::new(Vec::new()));
        let view = messages.clone();
        exec.set_spotlight_box(Box::new(move |text, _| view.lock().unwrap().push(text.map(str::to_owned))));
        Self { exec, epoch, log, messages }
    }
    fn perform(&mut self, cmd: Command) -> Outcome {
        self.exec.execute(&Execute { id: "query".into(), cmd, epoch: CoordEpoch(0), input_epoch: self.epoch.get() }).outcome
    }
    fn run(&mut self, commands: impl IntoIterator<Item = Command>) {
        for cmd in commands {
            assert_eq!(self.perform(cmd), Outcome::Succeeded);
        }
    }
    fn last(&self) -> Option<String> {
        self.messages.lock().unwrap().last().unwrap().clone()
    }
    fn failed_enter(&mut self, kind: &str, reason: &str, exit: u8) {
        let report =
            self.exec.execute(&Execute { id: "query".into(), cmd: press("enter"), epoch: CoordEpoch(0), input_epoch: self.epoch.get() });
        assert_eq!(report.outcome.wire(), ("failed", Some("execution_failed")));
        let Outcome::Failed(Failure::Spotlight(error)) = &report.outcome else { unreachable!() };
        assert_eq!((error.kind.as_str(), error.reason.as_str()), (kind, reason));
        assert_eq!(rpc::by_type(&error.kind), Some(exit));
        let map = InstantMap::new(report.started, MonoTime(0));
        let InputKind::ExecReport(core) = to_core_report(report, &map) else { unreachable!() };
        assert_eq!((core.status, core.code), (ResultStatus::Failed, Some(ResultCode::ExecutionFailed)));
        assert_eq!(self.last().as_deref(), Some("No results"));
        assert_eq!(self.log.events().len(), 0);
    }
}

fn hotkey() -> Command {
    Command::Hotkey("spotlight".into())
}
fn text(t: &str) -> Command {
    Command::Text(t.into())
}
fn press(k: &str) -> Command {
    Command::Press(KeyRef::Name(k.into()))
}

#[test]
fn spotlight_edits_focus_launch_and_miss_without_sending_input() {
    let desktop = Desktop::default();
    let mut rig = Rig::new(maps(desktop.clone(), false), InputEpoch::new());
    rig.run([hotkey(), text("No"), press("t"), Command::Press(KeyRef::Char('雪')), press("backspace"), press("e")]);
    let edits = ["", "No", "Not", "Not雪", "Not", "Note"].map(|s| Some(s.to_string()));
    assert_eq!(*rig.messages.lock().unwrap(), edits);
    rig.run([press("enter")]);
    assert_eq!(rig.last(), None);
    assert_eq!(*desktop.focused.lock().unwrap(), [WindowId(1)]);
    assert!(desktop.backend.with_state(|s| s.effects.is_empty()));
    rig.run([Command::Hotkey("cmd+space".into()), text("Google"), press("space"), text("Chrome"), press("Return")]);
    assert_eq!(rig.last(), None);
    assert_eq!(desktop.backend.with_state(|s| s.effects.clone()), ["Open(chrome.exe, None)"]);
    rig.run([hotkey(), text("missing")]);
    rig.failed_enter("NOT_FOUND", "UNKNOWN_APPLICATION", 7);
    rig.run([hotkey(), text(" ")]);
    rig.failed_enter("NOT_FOUND", "UNKNOWN_APPLICATION", 7);
    assert_eq!(*desktop.attempts.lock().unwrap(), 2);
}

#[test]
fn real_input_cancels_both_during_query_and_during_lookup() {
    for lookup in [false, true] {
        let epoch = InputEpoch::new();
        let desktop = Desktop { interrupt: lookup.then(|| epoch.clone()), ..Desktop::default() };
        let mut rig = Rig::new(maps(desktop.clone(), false), epoch);
        rig.run([hotkey(), text("notepad")]);
        if lookup {
            assert_eq!(rig.perform(press("enter")), Outcome::Interrupted);
        } else {
            rig.epoch.bump();
            assert_eq!(rig.perform(press("enter")), Outcome::Interrupted);
            rig.run([hotkey(), text("notepad")]);
            rig.epoch.bump();
            rig.exec.idle_check();
        }
        assert!(rig.last().is_none() && rig.log.events().is_empty());
        assert!(desktop.focused.lock().unwrap().is_empty());
    }
}

#[test]
fn a_refused_match_never_falls_through_to_open() {
    for own in [true, false] {
        let desktop = Desktop { elevated: !own, ..Desktop::default() };
        let mut rig = Rig::new(maps(desktop.clone(), own), InputEpoch::new());
        rig.run([hotkey(), text("notepad")]);
        rig.failed_enter("DENIED", if own { "OWN_WINDOW" } else { "ELEVATED_TARGET" }, 8);
        assert!(desktop.focused.lock().unwrap().is_empty() && rig.log.events().is_empty());
        assert_eq!(*desktop.attempts.lock().unwrap(), 0);
        assert!(desktop.backend.with_state(|s| s.effects.is_empty()));
    }
}

#[test]
fn foreground_requires_permission_restore_and_verified_ownership() {
    for scenario in [
        Scenario::NoPermission,
        Scenario::DeniedFocus,
        Scenario::DeniedRestore,
        Scenario::StuckRestore,
        Scenario::SlowRestore,
        Scenario::LostFocus,
    ] {
        let desktop = Desktop { scenario, ..Desktop::default() };
        let mut rig = Rig::new(maps(desktop.clone(), false), InputEpoch::new());
        rig.run([hotkey(), text("notepad")]);
        // After an accepted restore, a lapsed deadline is indeterminate: Windows may still activate it.
        if matches!(scenario, Scenario::StuckRestore | Scenario::SlowRestore | Scenario::LostFocus) {
            rig.failed_enter("OUTCOME_UNKNOWN", "OUTCOME_UNKNOWN", 6);
        } else {
            rig.failed_enter("DENIED", "PERMISSION_DENIED", 8);
        }
        assert_eq!(*desktop.attempts.lock().unwrap(), 0);
        assert_eq!(desktop.focused.lock().unwrap().len(), usize::from(scenario == Scenario::LostFocus));
    }
    let desktop = Desktop { scenario: Scenario::Minimized, ..Desktop::default() };
    let mut rig = Rig::new(maps(desktop.clone(), false), InputEpoch::new());
    rig.run([hotkey(), text("notepad"), press("enter")]);
    assert!(*desktop.restored.lock().unwrap());
    assert_eq!(*desktop.focused.lock().unwrap(), [WindowId(1)]);
    assert_eq!(rig.log.events().len(), 0);
}

#[test]
fn a_lost_launch_reply_is_not_retry_safe() {
    let desktop = Desktop { scenario: Scenario::LostLaunch, ..Desktop::default() };
    let mut rig = Rig::new(maps(desktop.clone(), false), InputEpoch::new());
    rig.run([hotkey(), text("chrome")]);
    rig.failed_enter("OUTCOME_UNKNOWN", "OUTCOME_UNKNOWN", 6);
    assert_eq!(desktop.backend.with_state(|s| s.effects.clone()), ["Open(chrome.exe, None)"]);
}

#[test]
fn escape_is_consumed_and_pointer_or_hotkey_cancels_before_normal_dispatch() {
    let desktop = Desktop::default();
    let mut rig = Rig::new(maps(desktop.clone(), false), InputEpoch::new());
    rig.run([hotkey(), text("notepad"), press("escape")]);
    assert!(rig.last().is_none() && rig.log.events().is_empty());
    for other in [
        Command::Move { x: Coord::Absolute(1.0), y: Coord::Absolute(2.0) },
        Command::Click { button: Button::Left, count: 1 },
        Command::Scroll { dx: 0.0, dy: 1.0 },
        Command::Hotkey("space_left".into()),
        Command::Drag { button: Button::Left },
    ] {
        rig.log.clear();
        rig.run([hotkey(), text("notepad"), other]);
        assert!(rig.last().is_none() && !rig.log.input_events().is_empty());
    }
    assert!(desktop.focused.lock().unwrap().is_empty());
}

fn wait(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + call::LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "Spotlight deadline");
        std::thread::yield_now();
    }
}

fn send(fake: &FakeSkydive, seq: usize, cmd: Value) {
    let stamp = fake.seen().newest_stime.unwrap();
    fake.push(json!({"type":"computer.commands","batch_seq":seq,"updates":[{
        "op":"ready","command_id":format!("query-{seq}"),"input_video_capture_ntp_ms":stamp,"command":cmd
    }]}));
    wait(|| fake.received().iter().filter(|v| v["type"] == "computer.command.results").count() >= seq);
}

fn start(desktop: Desktop) -> (FakeSkydive, SessionHandle, FakeOverlay, SinkLog) {
    let fake = FakeSkydive::start(Script { steps: vec![Step::SessionCreated], accept_text: false });
    let (mut deps, _) = call::deps(&fake.endpoint());
    let overlay = FakeOverlay::default();
    deps.overlay = Some(Box::new(overlay.clone()));
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    deps.input = Box::new(SinkLane { sink, maps: maps(desktop, false), epoch: InputEpoch::new(), config: Config::default() });
    let session = Session::start(deps).unwrap();
    wait(|| fake.seen().script_finished && fake.seen().newest_stime > fake.seen().created_stime);
    (fake, session, overlay, log)
}

#[test]
fn denied_focus_and_indeterminate_launch_fail_on_the_wire() {
    for (scenario, query) in [(Scenario::DeniedFocus, "notepad"), (Scenario::LostLaunch, "chrome")] {
        let (fake, session, _, log) = start(Desktop { scenario, ..Desktop::default() });
        send(&fake, 1, json!({"type":"computer.hotkey","name":"spotlight","argument":query}));
        send(&fake, 2, json!({"type":"computer.press","key":"enter"}));
        let _ = session.stop();
        let results: Vec<_> = fake.received().into_iter().filter(|v| v["type"] == "computer.command.results").collect();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["results"][0]["status"], "succeeded");
        let answer = &results[1]["results"][0];
        assert!(answer["command_id"] == "query-2" && answer["status"] == "failed" && answer["code"] == "execution_failed");
        assert_eq!(log.events().len(), 0);
    }
}

#[test]
fn spotlight_batch_edits_captured_pixels_and_focuses_without_input() {
    let desktop = Desktop::default();
    let (fake, session, overlay, log) = start(desktop.clone());
    send(&fake, 1, json!({"type":"computer.hotkey","name":"spotlight"}));
    wait(|| overlay.pixels().is_some());
    let empty = overlay.pixels().unwrap();
    send(&fake, 2, json!({"type":"computer.text","text":"notepad"}));
    wait(|| overlay.pixels().is_some_and(|p| p.data() != empty.data()));
    send(&fake, 3, json!({"type":"computer.press","key":"enter"}));
    wait(|| overlay.pixels().is_none());
    assert_eq!(*desktop.focused.lock().unwrap(), [WindowId(1)]);
    send(&fake, 4, json!({"type":"computer.hotkey","name":"spotlight","argument":"notepad"}));
    wait(|| overlay.pixels().is_some_and(|p| p.data() != empty.data()));
    send(&fake, 5, json!({"type":"computer.sleep","ms":0}));
    wait(|| overlay.pixels().is_none());
    send(&fake, 6, json!({"type":"computer.hotkey","name":"cmd+space"}));
    send(&fake, 7, json!({"type":"computer.text","text":"Google Chrome"}));
    send(&fake, 8, json!({"type":"computer.press","key":"enter"}));
    assert_eq!(desktop.backend.with_state(|s| s.effects.clone()), ["Open(chrome.exe, None)"]);
    wait(|| overlay.pixels().is_none());
    send(&fake, 9, json!({"type":"computer.hotkey","name":"spotlight","argument":"missing"}));
    wait(|| overlay.pixels().is_some());
    let missing = overlay.pixels().unwrap();
    send(&fake, 10, json!({"type":"computer.press","key":"enter"}));
    wait(|| overlay.pixels().is_some_and(|p| p.data() != missing.data()));
    wait(|| overlay.pixels().is_none());
    let _ = session.stop();
    assert_eq!(log.events().len(), 0);
    let results: Vec<_> = fake.received().into_iter().filter(|v| v["type"] == "computer.command.results").collect();
    assert_eq!(results.len(), 10);
    for (index, result) in results.iter().enumerate() {
        let answer = &result["results"][0];
        assert_eq!(answer["command_id"], format!("query-{}", index + 1));
        if index == 9 {
            assert!(answer["status"] == "failed" && answer["code"] == "execution_failed");
        } else {
            assert_eq!(answer["status"], "succeeded");
        }
    }
}

#[cfg(windows)]
#[test]
#[ignore = "owner only, focuses an existing Notepad on the primary monitor"]
fn spotlight_focuses_notepad_on_the_granted_display() {
    use portos_skydive::desktop_edges::OsProbe;
    if std::env::var("PORTOS_SKYDIVE_LIVE").as_deref() != Ok("1") || std::env::var("PORTOS_SKYDIVE_DESKTOP").as_deref() != Ok("1") {
        return;
    }
    let display = OsProbe.displays().into_iter().find(|d| d.primary).unwrap();
    let notepad = |w: &WindowInfo| w.app_id.eq_ignore_ascii_case("notepad.exe") && w.monitor.as_ref() == Some(&display.id);
    assert!(OsProbe.candidates().unwrap().iter().any(|w| notepad(&w.info)), "open Notepad on the primary display");
    assert!(!OsProbe.foreground().is_some_and(|w| notepad(&w)), "bring another app forward first");
    let mut rig = Rig::new(maps(OsProbe, false), InputEpoch::new());
    rig.run([hotkey(), text("notepad"), press("enter")]);
    wait(|| OsProbe.foreground().is_some_and(|w| notepad(&w)));
    assert_eq!(rig.log.events().len(), 0);
}
