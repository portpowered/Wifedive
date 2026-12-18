//! `portos wifedive` (wire Task 11b): the CLI, through a daemon running the installed Wifedive
//! worker, against the fake Skydive server on loopback with the fake sign-in, found through the
//! daemon's `CODEX_HOME`. `say` starts a call and the server sees the text once; a second `start`
//! exits 7; `stop` leaves the call idle; the route's attributes follow the call; no output, event
//! or log line carries a fake secret or an ICE credential.
//!
//! The fake sign-in works only with a debug build of the worker. Off the user's desktop (locked)
//! the call test is skipped after its leak scan; `PORTOS_REQUIRE_INTERACTIVE=1` makes that a
//! failure. Needs `cargo build --workspace` first.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_testkit::skydive::{FAKE_SECRETS, FakeServer, FakeSkydive, Reply, Script};
use portos_testkit::{SignallingTap, TestHome, workspace_bin};
use serde_json::Value;

const PORTOS: &str = env!("CARGO_BIN_EXE_portos");
const PRIVATE_TEXT: &str = "example of typed text that stays out of diagnostics";
/// Long enough for a loaded machine; every wait ends as soon as its state is reached.
const LIMIT: Duration = Duration::from_secs(30);

fn portos(home: &Path) -> Command {
    let mut c = Command::new(PORTOS);
    c.arg("--home").arg(home).env_remove("PORTOS_HOME").env("PORTOS_LOG", "warn").stdin(Stdio::null());
    c
}

fn run(home: &Path, args: &[&str]) -> Output {
    portos(home).args(args).output().unwrap()
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

/// Polls `done` until it holds; panics with `what` after [`LIMIT`].
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
    }
}

/// A child whose stdout and stderr are read into `seen` by two threads. Dropped, it is killed (if
/// it still runs), waited for and its readers joined.
struct Watched {
    child: Child,
    seen: Arc<Mutex<String>>,
    readers: Vec<JoinHandle<()>>,
}

impl Watched {
    fn spawn(mut c: Command) -> Self {
        let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let seen = Arc::new(Mutex::new(String::new()));
        let out: Box<dyn Read + Send> = Box::new(child.stdout.take().unwrap());
        let err: Box<dyn Read + Send> = Box::new(child.stderr.take().unwrap());
        let readers = [out, err].into_iter().map(|r| read_into(r, Arc::clone(&seen))).collect();
        Self { child, seen, readers }
    }

    fn seen(&self) -> String {
        self.seen.lock().unwrap().clone()
    }

    /// Waits for the child to exit by itself (killed after [`LIMIT`]) and reads all it wrote.
    fn finish(&mut self) -> String {
        self.wait();
        for r in self.readers.drain(..) {
            let _ = r.join();
        }
        self.seen()
    }

    /// Waits for the child to exit by itself; kills it after [`LIMIT`].
    fn wait(&mut self) {
        let deadline = Instant::now() + LIMIT;
        while self.child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                let _ = self.child.kill();
                panic!("the child did not exit");
            }
            std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
        }
    }
}

fn read_into(mut r: Box<dyn Read + Send>, seen: Arc<Mutex<String>>) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
            seen.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    })
}

impl Drop for Watched {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for r in self.readers.drain(..) {
            let _ = r.join();
        }
    }
}

/// The daemon, logging at info (its workers too), ready once every instance is. `codex_home` is
/// its `CODEX_HOME`; without one it has none.
fn start_daemon(home: &Path, codex_home: Option<&Path>) -> Watched {
    let mut c = portos(home);
    c.env("PORTOS_LOG", "info").env("RUST_LOG", "info").arg("daemon");
    match codex_home {
        Some(dir) => c.env("CODEX_HOME", dir),
        None => c.env_remove("CODEX_HOME"),
    };
    let daemon = Watched::spawn(c);
    wait_until("the daemon to be ready", || {
        let o = run(home, &["--no-ephemeral", "--json", "status"]);
        serde_json::from_slice::<Value>(&o.stdout)
            .is_ok_and(|v| v["starting"] == false && v["instances"]["ready"] == v["instances"]["configured"])
    });
    daemon
}

fn texts(fake: &FakeSkydive) -> Vec<String> {
    let typed = fake.received().into_iter().filter(|m| m["type"] == "input.text.append");
    typed.map(|m| m["text"].as_str().unwrap_or("?").to_owned()).collect()
}

fn status(home: &Path) -> Value {
    let o = run(home, &["--json", "wifedive", "status"]);
    assert!(o.status.success(), "{}", text(&o));
    serde_json::from_slice(&o.stdout).unwrap()
}

/// The attribute events of the wifedive route seen so far, as `callState` values in order.
fn call_states(events: &Watched) -> Vec<String> {
    let seen = events.seen();
    let lines = seen.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok());
    lines.filter_map(|e| e["attributes"]["callState"].as_str().map(str::to_owned)).collect()
}

/// A daemon whose wifedive instance calls the fake server through a [`SignallingTap`], signed in
/// by the daemon's `CODEX_HOME` (no `auth_file`: the runtime gives the worker the file), with
/// `portos events --type attributes` running. It keeps every CLI output for the leak scan.
/// Fields drop in order: the children first, the home last.
struct Call {
    events: Watched,
    daemon: Watched,
    tap: SignallingTap,
    fake: FakeSkydive,
    th: TestHome,
    outputs: Vec<String>,
}

impl Call {
    fn start() -> Self {
        let fake = FakeSkydive::start(Script::input_text());
        let tap = SignallingTap::start(&fake.endpoint());
        let th = TestHome::new();
        let codex_home = th.install_wifedive_with_codex_home(&workspace_bin("portos-skydive-worker"), &tap.endpoint());
        let daemon = start_daemon(th.path(), Some(&codex_home));
        let mut c = portos(th.path());
        c.args(["--json", "events", "--type", "attributes"]);
        let events = Watched::spawn(c);
        wait_until("the events subscription", || events.seen().contains("Waiting for"));
        Call { events, daemon, tap, fake, th, outputs: vec![] }
    }

    fn run(&mut self, args: &[&str]) -> Output {
        let o = run(self.th.path(), args);
        self.outputs.push(text(&o));
        o
    }

    /// Stops the daemon, then makes sure no CLI output, attribute event or daemon log line
    /// carries the fake sign-in, the session id, a header name or an ICE credential. Returns the
    /// daemon's log.
    fn finish(mut self, require_ice: bool) -> String {
        let stopped = run(self.th.path(), &["stop"]);
        assert!(stopped.status.success(), "{}", text(&stopped));
        let terminal = self.daemon.finish();
        let log = std::fs::read_to_string(self.th.home.logs_dir().join("daemon.log")).unwrap();
        let calls = std::fs::read_to_string(history_file(&self.th)).unwrap_or_default();
        let ice = self.tap.ice_credentials(require_ice);
        let secrets = FAKE_SECRETS.iter().chain(&["ice-ufrag", "ice-pwd", PRIVATE_TEXT]).map(|s| (*s).to_owned()).chain(ice);
        let headers = ["authorization", "chatgpt-account-id", "bearer"];
        self.outputs.push(self.events.seen());
        let logs = [("daemon log", &log), ("terminal", &terminal), ("call history", &calls)];
        for (what, seen) in self.outputs.iter().map(|o| ("CLI output or event", o)).chain(logs) {
            assert!(!secrets.clone().any(|secret| seen.contains(&secret)), "the {what} contains private data");
            let lower = seen.to_lowercase();
            assert!(!headers.iter().any(|header| lower.contains(header)), "the {what} contains a private header");
        }
        log
    }
}

fn history_file(th: &TestHome) -> std::path::PathBuf {
    th.home.instance_data_dir("wifedive").join("calls.jsonl")
}

fn history(home: &Path, count: &str) -> Vec<Value> {
    let o = run(home, &["wifedive", "history", "--json", "-n", count]);
    assert!(o.status.success(), "history exit code {:?}", o.status.code());
    serde_json::from_slice(&o.stdout).unwrap()
}

fn check_stopped_call_history(call: &Call, idle: &Value) {
    let entries = history(call.th.path(), "1");
    assert_eq!(entries.len(), 1);
    let row = &entries[0];
    assert!(row["startedAt"].as_str().is_some_and(|at| at.ends_with('Z')));
    assert!(row["durationMs"].is_u64());
    assert_eq!(row["reason"], idle["reason"]);
    assert_eq!(row["opened"], true);
    assert_eq!(row["timings"], idle["timings"]);
    assert_eq!(row["loop"], idle["loop"]);
    assert_eq!(row["transport"]["textsSent"], idle["transport"]["textsSent"]);
    assert_eq!(row["commands"], serde_json::json!({"succeeded": 0, "failed": 0, "skipped": 0, "interrupted": 0}));
    assert!(row["error"].is_null());
    assert_eq!(std::fs::read_to_string(history_file(&call.th)).unwrap().lines().count(), 1);
}

/// `SKYDIVE_NOT_INTERACTIVE`: this computer is locked or not at the user's desktop. A skip, unless
/// `PORTOS_REQUIRE_INTERACTIVE=1` makes it a failure (a machine that must run the calls).
fn not_interactive(said: &Output) -> bool {
    if said.status.success() || !text(said).contains("calls need the user's desktop") {
        return false;
    }
    assert_eq!(said.status.code(), Some(1), "{}", text(said));
    let required = std::env::var("PORTOS_REQUIRE_INTERACTIVE").is_ok_and(|v| v == "1");
    assert!(!required, "PORTOS_REQUIRE_INTERACTIVE=1, but the desktop is not interactive: {}", text(said));
    eprintln!("skipped: the desktop is not interactive here");
    true
}

#[test]
#[cfg_attr(not(debug_assertions), ignore = "fake sign-in is debug-only")]
fn say_start_stop_and_status_through_the_daemon() {
    let mut call = Call::start();
    let said = call.run(&["wifedive", "say", "--record", PRIVATE_TEXT]);
    if not_interactive(&said) {
        call.finish(false);
        return;
    }
    assert!(said.status.success() && text(&said).contains("Said. The call is open."), "{}", text(&said));
    wait_until("the server to see the text", || !texts(&call.fake).is_empty());
    let again = call.run(&["wifedive", "start"]);
    assert_eq!(again.status.code(), Some(7), "SKYDIVE_ALREADY_RUNNING is CONFLICT: {}", text(&again));
    assert!(text(&again).contains("a call is already running"), "{}", text(&again));
    let open = status(call.th.path());
    assert_eq!((&open["callState"], &open["phase"]), (&"open".into(), &"open".into()), "{open}");
    assert_eq!(open["settings"]["record"], false);
    assert_eq!(open["recording"]["active"], true);
    let path = Path::new(open["recording"]["path"].as_str().unwrap());
    assert!(path.starts_with(call.th.path()));
    call.outputs.push(open.to_string());

    let stop = call.run(&["wifedive", "stop"]);
    assert!(stop.status.success() && text(&stop).contains("Call ended."), "{}", text(&stop));
    assert!(text(&stop).contains(&format!("Recording: {}", path.display())));
    assert!(path.join("index.jsonl").is_file());
    let idle = status(call.th.path());
    assert_eq!((&idle["callState"], &idle["reason"], &idle["phase"]), (&"idle".into(), &"user_stop".into(), &"closed".into()), "{idle}");
    assert!(idle["timings"]["sessionCreated"].is_u64(), "{idle}");
    check_stopped_call_history(&call, &idle);
    call.outputs.push(idle.to_string());
    let human = call.run(&["wifedive", "status"]);
    assert!(text(&human).starts_with("Call: idle"), "{}", text(&human));
    let again = call.run(&["wifedive", "stop"]);
    assert!(text(&again).contains("No call was running."), "{}", text(&again));
    assert!(texts(&call.fake) == [PRIVATE_TEXT], "said once");

    wait_until("the attributes to follow the call", || call_states(&call.events).ends_with(&["idle".to_owned()]));
    let states = call_states(&call.events);
    assert!(states.contains(&"open".to_owned()), "{states:?}");
    let log = call.finish(true);
    assert!(log.lines().any(|line| line.contains("skydive session ended") && line.contains("instance=wifedive")));
}

#[test]
fn without_a_daemon_or_the_plugin_it_says_what_is_missing() {
    let th = TestHome::new();
    let o = run(th.path(), &["wifedive", "status"]);
    assert_eq!(o.status.code(), Some(4), "{}", text(&o));
    assert!(text(&o).contains("a wifedive call runs in the daemon"), "{}", text(&o));

    let mut daemon = start_daemon(th.path(), None);
    let o = run(th.path(), &["wifedive", "say", "hi"]);
    assert_eq!(o.status.code(), Some(7), "NOT_FOUND: {}", text(&o));
    assert!(text(&o).contains("install the wifedive plugin"), "{}", text(&o));
    assert!(run(th.path(), &["stop"]).status.success());
    daemon.wait();
}

#[test]
fn bad_text_and_recording_params_are_usage_errors() {
    let fake = FakeSkydive::start(Script::input_text());
    let th = TestHome::new();
    th.install_wifedive(&workspace_bin("portos-skydive-worker"), &fake.endpoint());
    let mut daemon = start_daemon(th.path(), None);
    let o = run(th.path(), &["wifedive", "say", ""]);
    assert_eq!(o.status.code(), Some(2), "TEXT_EMPTY: {}", text(&o));
    let long = "x".repeat(8_193);
    let o = run(th.path(), &["wifedive", "say", &long]);
    assert_eq!(o.status.code(), Some(2), "TEXT_TOO_LONG: {}", text(&o));
    let body = th.path().join("bad-record.json");
    std::fs::write(&body, r#"{"text":"test text","record":"yes"}"#).unwrap();
    for message in ["start-call", "say"] {
        let output = portos(th.path())
            .env("PORTOS_ERROR_FORMAT", "json")
            .args(["devices", "control", "wifedive", "wifedive", message, "--body-file"])
            .arg(&body)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        let stderr = String::from_utf8(output.stderr).unwrap();
        let line: serde_json::Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
        assert_eq!(line["error"]["code"], portos_jsonrpc::error_codes::INVALID_PARAMS);
        assert_eq!(line["error"]["type"], "INVALID_PARAMS");
        assert_eq!(line["error"]["reason"], "SETTING_TYPE");
    }
    assert_eq!(status(th.path())["callState"], "idle", "nothing started");
    assert_eq!(texts(&fake), Vec::<String>::new(), "nothing said");
    assert!(run(th.path(), &["stop"]).status.success());
    daemon.wait();
}

/// No display granted (setup skipped, or the screen step refused): a call is refused with
/// `DISPLAY_GRANT_REQUIRED`, exit 8, and nothing reaches the server. With
/// `PORTOS_ERROR_FORMAT=json` the typed reason follows the unchanged `error:` line, and the droid's
/// own parser reads it and picks the Choose a screen card (Wifedive CX B6).
#[test]
fn no_grant_is_refused_with_a_typed_reason_the_droid_reads() {
    let fake = FakeSkydive::start(Script::input_text());
    let th = TestHome::new();
    th.install_wifedive(&workspace_bin("portos-skydive-worker"), &fake.endpoint());
    let file = th.home.instances_dir().join("wifedive.toml");
    let granted = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, granted.replace("display = \"primary\"\n", "")).unwrap();
    let mut daemon = start_daemon(th.path(), None);

    let plain = run(th.path(), &["wifedive", "start"]);
    assert_eq!(plain.status.code(), Some(8), "DENIED: {}", text(&plain));
    let stderr = String::from_utf8_lossy(&plain.stderr).into_owned();
    assert!(stderr.trim_end().lines().all(|l| !l.starts_with('{')), "no JSON line unless asked: {stderr}");
    assert!(stderr.contains("error: no screen is granted"), "{stderr}");

    let typed = portos(th.path()).env("PORTOS_ERROR_FORMAT", "json").args(["wifedive", "start"]).output().unwrap();
    assert_eq!(typed.status.code(), Some(8), "{}", text(&typed));
    assert!(String::from_utf8_lossy(&typed.stderr).starts_with(stderr.trim_end()), "the line people read is unchanged: {}", text(&typed));
    let said = portos_agent::wifedive::said(&typed.stderr);
    assert_eq!(said.reason.as_deref(), Some("DISPLAY_GRANT_REQUIRED"), "{}", text(&typed));
    assert!(said.words.starts_with("no screen is granted"), "{said:?}");
    let card = portos_agent::wifedive::cards::card_for(said.reason.as_deref().unwrap_or(""), said.status, false);
    assert_eq!(card.map(|(_, c)| c), Some(portos_agent::wifedive::cards::DISPLAY_GRANT_REQUIRED));

    assert_eq!(status(th.path())["callState"], "idle", "nothing started");
    assert_eq!(texts(&fake), Vec::<String>::new(), "nothing reached the server");
    assert!(run(th.path(), &["stop"]).status.success());
    daemon.wait();
}

/// A server that answers the offer 503 may hold a session all the same: `say` exits 6
/// (`OFFER_OUTCOME_UNKNOWN`, `data.status` 503), the offer is sent once and never again, and the
/// droid, reading the typed line, shows the busy card that adds it is not sure the call started
/// (Wifedive CX B4).
#[test]
#[cfg_attr(not(debug_assertions), ignore = "fake sign-in is debug-only")]
fn a_503_from_the_server_is_the_busy_and_unsure_card() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let server = rt.block_on(FakeServer::start(vec![Reply::Status(503, String::new())]));
    let th = TestHome::new();
    th.install_wifedive(&workspace_bin("portos-skydive-worker"), &server.url);
    let mut daemon = start_daemon(th.path(), None);

    let said = portos(th.path()).env("PORTOS_ERROR_FORMAT", "json").args(["wifedive", "say", "hi"]).output().unwrap();
    if !not_interactive(&said) {
        assert_eq!(said.status.code(), Some(6), "OUTCOME_UNKNOWN: {}", text(&said));
        let typed = portos_agent::wifedive::said(&said.stderr);
        assert_eq!((typed.reason.as_deref(), typed.status), (Some("OFFER_OUTCOME_UNKNOWN"), Some(503)), "{}", text(&said));
        let card = portos_agent::wifedive::cards::card_for(typed.reason.as_deref().unwrap_or(""), typed.status, true);
        assert_eq!(card.map(|(_, c)| c), Some(portos_agent::wifedive::cards::BUSY_UNSURE), "{}", text(&said));
        assert_eq!(server.requests().len(), 1, "the offer is sent once, never again");
    }
    assert!(run(th.path(), &["stop"]).status.success());
    daemon.wait();
}

/// The server ends a call (Wifedive CX C3): a reason this version knows is shown as its fixed
/// label (`reason`, and the droid's card under Details); any other is `server`, and the server's
/// own words reach no output, attribute or log line.
#[test]
#[cfg_attr(not(debug_assertions), ignore = "fake sign-in is debug-only")]
fn a_call_the_server_ends_shows_only_a_fixed_label() {
    for (server_said, label) in [("idle_timeout", "server_idle_timeout"), ("words_the_server_chose", "server")] {
        let mut call = Call::start();
        let said = call.run(&["wifedive", "say", "hi"]);
        if not_interactive(&said) {
            call.finish(false);
            return;
        }
        assert!(said.status.success(), "{}", text(&said));
        call.fake.push(serde_json::json!({"type": "session.closed", "event_id": format!("closed_{label}"), "reason": server_said}));
        wait_until("the call to end", || status(call.th.path())["callState"] == "idle");
        let ended = status(call.th.path());
        assert_eq!(ended["reason"], label, "{ended}");
        wait_until("call history to be written without another call", || !history(call.th.path(), "1").is_empty());
        let entries = history(call.th.path(), "10");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["reason"], label);
        assert_eq!(entries[0]["error"]["reason"], "SKYDIVE_CALL_ENDED");
        assert!(!entries[0].to_string().contains("words_the_server_chose"));
        call.outputs.push(ended.to_string());
        let card = portos_agent::wifedive::cards::end_card(label, false).unwrap();
        assert_eq!(card.data.as_ref().unwrap()["reason"], portos_agent::wifedive::cards::CALL_ENDED);
        assert_eq!(card.message.contains(&format!("({label})")), label != "server", "the label under Details: {}", card.message);
        let log = call.finish(true);
        assert!(!format!("{log}{ended}{}", card.message).contains("words_the_server_chose"), "the server's own words left the worker");
    }
}

#[test]
fn the_daemon_records_a_worker_crash_and_keeps_the_last_thousand_calls() {
    let th = TestHome::new();
    th.install_mock_light(&workspace_bin("portos-mock-light-worker")).add_mock_instance("wifedive", "[config]\nexit_on_dispatch = true\n");
    let plugin = th.home.plugin_dir("wifedive", "0.1.0");
    std::fs::create_dir_all(plugin.parent().unwrap()).unwrap();
    std::fs::rename(th.home.plugin_dir("mock-light", "0.1.0"), &plugin).unwrap();
    let manifest = plugin.join("plugin.toml");
    let instance = th.home.instances_dir().join("wifedive.toml");
    for file in [&manifest, &instance] {
        let config = std::fs::read_to_string(file).unwrap();
        std::fs::write(file, config.replace("\"mock-light\"", "\"wifedive\"")).unwrap();
    }
    let mut daemon = start_daemon(th.path(), None);
    let path = history_file(&th);
    let mut full = Vec::new();
    for i in 0..1_000 {
        writeln!(full, "{{\"durationMs\":{i}}}").unwrap();
    }
    std::fs::write(&path, full).unwrap();
    // Stand in for the marker a real Wifedive worker writes before starting a call.
    std::fs::write(path.with_extension("pending"), "1710000000000").unwrap();
    let control = run(th.path(), &["devices", "control", "wifedive/kitchen", "power", "turn-off"]);
    assert_eq!(control.status.code(), Some(6));
    wait_until("a crash record on disk", || history(th.path(), "1").first().is_some_and(|entry| entry["reason"] == "worker_crashed"));
    assert!(run(th.path(), &["stop"]).status.success());
    daemon.wait();

    let recent = history(th.path(), "2");
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0]["reason"], "worker_crashed");
    assert_eq!(recent[0]["exitCode"], 3);
    assert_eq!(recent[0]["error"]["type"], "OUTCOME_UNKNOWN");
    assert_eq!(recent[0]["startedAt"], "2024-03-09T16:00:00.000Z");
    assert!(recent[0]["opened"].is_null());
    assert_eq!(recent[1]["durationMs"], 999);
    let disk = std::fs::read_to_string(path).unwrap();
    assert_eq!(disk.lines().count(), 1_000);
    assert_eq!(disk.lines().next(), Some("{\"durationMs\":1}"));
}

#[test]
#[cfg_attr(not(debug_assertions), ignore = "fake sign-in is debug-only")]
fn a_real_worker_killed_during_a_fake_call_recovers_the_checkpoint() {
    let mut call = Call::start();
    let said = call.run(&["wifedive", "say", PRIVATE_TEXT]);
    if not_interactive(&said) {
        call.finish(false);
        return;
    }
    assert!(said.status.success(), "the synthetic call did not open");
    let path = history_file(&call.th).with_extension("pending");
    let mut pid = None;
    wait_until("the worker to checkpoint the open call and measurements", || {
        let Ok(raw) = std::fs::read_to_string(&path) else { return false };
        let Ok(entry) = serde_json::from_str::<Value>(&raw) else { return false };
        assert!(
            !FAKE_SECRETS.iter().chain(&[PRIVATE_TEXT]).any(|secret| raw.contains(secret))
                && !call.tap.ice_credentials(true).iter().any(|secret| raw.contains(secret)),
            "call checkpoint contains private data"
        );
        pid = entry["pid"].as_u64();
        let diagnostics = &entry["diagnostics"];
        pid.is_some()
            && diagnostics["opened"] == true
            && diagnostics["timings"].as_object().is_some_and(|timings| timings.values().any(Value::is_u64))
            && diagnostics["loop"]["ticks"].as_u64().is_some_and(|ticks| ticks > 0)
    });
    let pid = pid.unwrap().to_string();
    #[cfg(windows)]
    let mut kill = {
        let mut command = Command::new("taskkill");
        command.args(["/PID", &pid, "/F"]);
        command
    };
    #[cfg(unix)]
    let mut kill = {
        let mut command = Command::new("kill");
        command.args(["-KILL", &pid]);
        command
    };
    assert!(kill.stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success());
    wait_until("the crash record", || history(call.th.path(), "1").first().is_some_and(|row| row["reason"] == "worker_crashed"));
    let rows = history(call.th.path(), "10");
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row["opened"], true);
    assert!(row["timings"].as_object().is_some_and(|timings| timings.values().any(Value::is_u64)));
    assert!(row["loop"]["ticks"].as_u64().is_some_and(|ticks| ticks > 0));
    assert!(row["transport"]["messagesSent"].is_u64());
    assert!(row["commands"]["succeeded"].is_u64());
    #[cfg(windows)]
    assert_eq!(row["exitCode"], 1);
    #[cfg(unix)]
    assert_eq!(row["signal"], 9);
    assert!(row.get("pid").is_none());
    call.finish(true);
}
