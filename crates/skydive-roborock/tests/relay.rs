//! `join` and `answer` (Skydive part 2, G1): `join` runs `answer` through a fake `ssh` that starts
//! it on this computer, the offer and the answer cross that pipe, and the media goes through a
//! fake TURN relay on loopback. The far run drives the simulator with a fake model server. No real
//! network, ssh, robot or microphone: `join` sends a test tone.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portos_testkit::skydive::{FakeSkydive, Script};
use serde_json::json;
use skydive_roborock::exit;
use skydive_roborock::relay::{self, Joiner, RelayConfig, TurnCredentials};
use skydive_turn::fake::FakeTurnServer;

const USER: &str = "relay-user-SECRETUSER";
const PASS: &str = "relay-pass-SECRETPASS";
const DEADLINE: Duration = Duration::from_secs(90);
/// Bigger than any Opus packet of silence, smaller than 20 ms of a loud tone.
const LOUD: usize = 50;
const FIRST_PICTURE: &str = "the first picture from the robot's run arrived (1024x576)";
const FAR_STOPPED_BY_PIPE: &str = "join closed the pipe: stopping";

/// Everything a child wrote, collected on threads as it comes.
#[derive(Clone, Default)]
struct Output(Arc<Mutex<String>>);

impl Output {
    fn collect(&self, from: impl Read + Send + 'static) -> std::thread::JoinHandle<()> {
        let out = self.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(from).lines() {
                let Ok(line) = line else { break };
                let mut text = out.0.lock().unwrap();
                text.push_str(&line);
                text.push('\n');
            }
        })
    }

    fn text(&self) -> String {
        self.0.lock().unwrap().clone()
    }
}

/// A running `skydive-roborock` and what it writes (both streams), killed on drop if it is still
/// running: nothing outlives a test. (A `join` killed this way closes the fake ssh's input, and
/// the fake ssh ends the far run within its grace.)
struct Proc {
    child: Child,
    out: Output,
    readers: Vec<std::thread::JoinHandle<()>>,
}

impl Proc {
    fn spawn(mut c: Command) -> Proc {
        c.env_remove("SKYDIVE_STORE").env_remove("SKYDIVE_ROBOROCK_PIN_FILE").env("RUST_LOG", "warn");
        let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let out = Output::default();
        let readers = vec![out.collect(child.stdout.take().unwrap()), out.collect(child.stderr.take().unwrap())];
        Proc { child, out, readers }
    }

    fn until(&self, what: &str, done: impl Fn(&str) -> bool) {
        let deadline = Instant::now() + DEADLINE;
        while !done(&self.out.text()) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}:\n{}", self.out.text());
            std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
        }
    }

    /// Waits for the process to end on its own; its exit code and everything it wrote.
    fn finish(mut self) -> (i32, String) {
        let deadline = Instant::now() + DEADLINE;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "it did not end within {DEADLINE:?}:\n{}", self.out.text());
            std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
        };
        for r in self.readers.drain(..) {
            r.join().unwrap();
        }
        (status.code().unwrap_or(-1), self.out.text())
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn creds_file(dir: &Path) -> PathBuf {
    let creds = dir.join("turn.json");
    std::fs::write(&creds, json!({"username": USER, "password": PASS}).to_string()).unwrap();
    creds
}

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_skydive-roborock"))
}

/// `join test-vm` through the fake ssh, with the relay on both sides and `far_flags` for the far
/// run.
fn join(dir: &Path, turn: &FakeTurnServer, join_flags: &[&str], far_flags: &[&str]) -> Proc {
    Proc::spawn(join_command(dir, turn, &[], join_flags, far_flags))
}

/// `join`'s command line, `global` flags first, for a test that adds to it.
fn join_command(dir: &Path, turn: &FakeTurnServer, global: &[&str], join_flags: &[&str], far_flags: &[&str]) -> Command {
    let (turn_addr, creds) = (turn.addr().to_string(), creds_file(dir));
    let relay = ["--turn", turn_addr.as_str(), "--turn-credentials", creds.to_str().unwrap()];
    let mut c = binary();
    c.args(relay)
        .args(global)
        .arg("join")
        .arg("test-vm")
        .args(["--ssh", portos_testkit::workspace_bin("portos-fake-ssh").to_str().unwrap(), "--container", "robot-test"])
        .args(join_flags)
        .arg("--")
        .args(relay)
        .args(far_flags)
        .env("PORTOS_FAKE_SSH_PROGRAM", env!("CARGO_BIN_EXE_skydive-roborock"))
        .env("PORTOS_FAKE_SSH_LOG", dir.join("ssh.log"))
        .stdin(Stdio::null());
    c
}

/// The reason in `join`'s JSON exit line.
fn exit_reason(text: &str) -> String {
    let exit_line = text.lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()).find(|v| v["event"] == "exit");
    let exit_line = exit_line.unwrap_or_else(|| panic!("no exit line: {text}"));
    exit_line["error"]["reason"].as_str().unwrap_or_default().to_owned()
}

/// The fake ssh's log, once the far run has ended (`exit <code>`).
fn far_ended(dir: &Path) -> String {
    let deadline = Instant::now() + DEADLINE;
    loop {
        let log = std::fs::read_to_string(dir.join("ssh.log")).unwrap_or_default();
        if log.lines().any(|l| l.starts_with("exit ")) {
            return log;
        }
        assert!(Instant::now() < deadline, "the far run did not end: {log}");
        std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
    }
}

fn no_secrets(text: &str) {
    for secret in ["SECRETUSER", "SECRETPASS"] {
        assert!(!text.contains(secret), "{secret} leaked:\n{text}");
    }
}

#[test]
fn join_sees_the_far_panel_and_the_far_model_hears_the_owner_through_the_relay() {
    let dir = tempfile::tempdir().unwrap();
    let turn = FakeTurnServer::spawn(USER, PASS);
    let model = FakeSkydive::start(Script::input_text());
    let endpoint = model.endpoint();
    let join = join(dir.path(), &turn, &["--no-view", "--test-tone"], &["--robot", "sim", "--hear", "owner", "--test-server", &endpoint]);

    join.until("the far panel's first picture", |t| t.contains(FIRST_PICTURE));
    join.until("the far run to tell the owner's voice reached its model", |t| t.contains("the owner's voice from join reaches the model"));
    let deadline = Instant::now() + DEADLINE;
    while model.audio().iter().filter(|p| p.len > LOUD).count() < 10 {
        assert!(Instant::now() < deadline, "the far model never heard the tone:\n{}", join.out.text());
        std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
    }

    // The far model hangs up once the far call is open (sooner, the call fails to open): the far
    // run ends by itself, and `join` with it.
    join.until("the far call to open", |t| t.contains("the call is open: the model is driving"));
    model.push(json!({"type": "session.closed", "reason": "server_closed"}));
    let (code, text) = join.finish();
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("this computer's microphone is going to the robot's call: the model hears it"), "{text}");
    assert!(text.contains("connected through the relay"), "{text}");
    assert!(text.contains("join ended:") && text.contains("pictures received"), "{text}");
    no_secrets(&text);
    let log = far_ended(dir.path());
    assert!(log.contains("options -o BatchMode=yes -o ConnectTimeout=15 -o ServerAliveInterval=5 -o ServerAliveCountMax=3 -T"), "{log}");
    assert!(log.contains("target test-vm"), "{log}");
    assert!(log.contains("command docker exec -i robot-test skydive-roborock --turn "), "{log}");
    assert!(log.lines().any(|l| l.starts_with("command ") && l.ends_with(" answer")), "the far flags go before answer: {log}");
    assert!(log.contains("exit 0"), "{log}");
    let stats = turn.core().stats;
    assert!(stats.allocates >= 2 && stats.sends + stats.channel_datas > 0, "both sides used the relay: {stats:?}");
}

#[test]
fn stopping_join_stops_the_far_run_and_both_end_well() {
    let dir = tempfile::tempdir().unwrap();
    let turn = FakeTurnServer::spawn(USER, PASS);
    let model = FakeSkydive::start(Script::input_text());
    let endpoint = model.endpoint();
    // `--seconds` stops `join` the way Ctrl-C does.
    let join = join(dir.path(), &turn, &["--no-view", "--test-tone", "--seconds", "2"], &["--robot", "sim", "--test-server", &endpoint]);
    let (code, text) = join.finish();
    assert_eq!(code, 0, "a stop here ends well:\n{text}");
    assert!(text.contains(FIRST_PICTURE), "{text}");
    assert!(text.contains("stopping: --seconds is up"), "{text}");
    assert!(text.contains(FAR_STOPPED_BY_PIPE), "the far run stopped because the pipe closed:\n{text}");
    assert!(text.contains("call ended"), "the far run ended its call:\n{text}");
    assert!(far_ended(dir.path()).contains("exit 0"));
    no_secrets(&text);
}

#[test]
fn a_killed_join_still_stops_the_far_run_and_says_when_the_model_does_not_hear_the_owner() {
    let dir = tempfile::tempdir().unwrap();
    let turn = FakeTurnServer::spawn(USER, PASS);
    let model = FakeSkydive::start(Script::input_text());
    let endpoint = model.endpoint();
    let mut join =
        join(dir.path(), &turn, &["--no-view", "--test-tone"], &["--robot", "sim", "--hear", "robot", "--test-server", &endpoint]);
    join.until("the far panel's first picture", |t| t.contains(FIRST_PICTURE));
    let text = join.out.text();
    assert!(text.contains("the robot's run does not hand your voice to its model"), "{text}");
    assert!(!text.contains("the model hears it"), "never says the model hears the owner when it does not:\n{text}");

    // `join` goes away without a word: its pipe closes, so the far run stops and exits well. Its
    // lines still come here (the fake ssh shares join's error stream).
    join.child.kill().unwrap();
    let log = far_ended(dir.path());
    assert!(log.contains("exit 0"), "{log}");
    join.until("the far run to say why it stopped", |t| t.contains(FAR_STOPPED_BY_PIPE));
}

#[test]
fn join_fails_when_media_never_connects_even_when_the_far_run_ends_first() {
    let dir = tempfile::tempdir().unwrap();
    let turn = FakeTurnServer::spawn(USER, PASS);
    let model = FakeSkydive::start(Script::input_text());
    let endpoint = model.endpoint();
    // The answer's ICE password is changed on the way: the lines cross, media never connects. The
    // far run's watch gives up after 2 s, long before `join`'s own 30 s: `join` sees it end first
    // and must still tell why.
    let far = ["--robot", "sim", "--test-server", &endpoint, "--test-relay-connect", "2"];
    let mut c = join_command(dir.path(), &turn, &["--log", "json"], &["--no-view", "--mic", "off"], &far);
    c.env("PORTOS_FAKE_SSH_SPOIL_ICE", "1");
    let started = Instant::now();
    let (code, text) = Proc::spawn(c).finish();
    assert!(started.elapsed() < relay::SWAP_TIMEOUT, "join did not wait for its own deadline:\n{text}");
    assert_eq!(code, i32::from(exit::FAILURE), "{text}");
    assert_eq!(exit_reason(&text), "RELAY_NOT_CONNECTED", "{text}");
    assert!(text.contains("no media from the owner through the relay within 2 s"), "the far run said why:\n{text}");
    assert!(!text.contains("connected through the relay (") && !text.contains(FIRST_PICTURE), "{text}");
    assert!(far_ended(dir.path()).contains("exit 0"), "the far run stopped by itself");
    no_secrets(&text);
}

#[test]
fn join_fails_when_the_relay_is_lost_even_when_the_far_run_notices_first() {
    let dir = tempfile::tempdir().unwrap();
    let turn = FakeTurnServer::spawn(USER, PASS);
    let model = FakeSkydive::start(Script::input_text());
    let endpoint = model.endpoint();
    // The far run calls it lost after 2 s of quiet, long before `join`'s own 10 s. `join` sends a
    // tone every 20 ms, so the far side never goes 2 s without a packet while the relay is there.
    // Connecting keeps its full 30 s: a slow runner can take over 2 s to connect.
    let far = ["--robot", "sim", "--test-server", &endpoint, "--test-relay-watch", "2"];
    let join = Proc::spawn(join_command(dir.path(), &turn, &["--log", "json"], &["--no-view", "--test-tone"], &far));
    join.until("the far panel's first picture", |t| t.contains(FIRST_PICTURE));
    join.until("the tone to reach the far run", |t| t.contains("the owner's voice from join reaches the model"));
    let before = join.out.text();
    assert!(!before.contains("nothing from the owner") && !before.contains("RELAY_LOST"), "lost before the drop:\n{before}");
    drop(turn);
    let lost = Instant::now();
    let (code, text) = join.finish();
    assert!(lost.elapsed() >= Duration::from_secs(1), "lost sooner than the quiet window after the drop:\n{text}");
    assert!(lost.elapsed() < relay::LOST_AFTER, "join did not wait for its own watch:\n{text}");
    assert_eq!(code, i32::from(exit::FAILURE), "{text}");
    assert_eq!(exit_reason(&text), "RELAY_LOST", "{text}");
    let after = text.get(before.len()..).unwrap_or_default();
    assert!(after.contains("nothing from the owner through the relay for 2 s"), "the far run said why, after the drop:\n{text}");
    assert!(far_ended(dir.path()).contains("exit 0"), "the far run stopped too");
    no_secrets(&text);
}

/// `answer` run directly, with the test as its `join` (the test holds the pipe open, so only the
/// relay watch can stop the run), saving to session `t` under `dir/sessions`. Returns the run, its
/// input, and its answer line once written.
fn answer_directly(
    dir: &Path,
    turn: &FakeTurnServer,
    model: &FakeSkydive,
) -> (Proc, std::process::ChildStdin, std::sync::mpsc::Receiver<Result<relay::Answer, String>>) {
    let creds = creds_file(dir);
    let store = dir.join("sessions");
    let mut c = binary();
    c.args(["--turn", &turn.addr().to_string(), "--turn-credentials", creds.to_str().unwrap()])
        .args(["--robot", "sim", "--test-server", &model.endpoint(), "--session", "t", "--store", store.to_str().unwrap(), "answer"])
        .env_remove("SKYDIVE_STORE")
        .stdin(Stdio::piped());
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).env("RUST_LOG", "warn").spawn().unwrap();
    let to_far = child.stdin.take().unwrap();
    let (stdout, stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let mut answer = Proc { child, out: Output::default(), readers: Vec::new() };
    answer.readers.push(answer.out.collect(stderr));
    let (answers, got) = std::sync::mpsc::channel();
    let out = answer.out.clone();
    answer.readers.push(std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(a) = relay::parse_answer(&line) {
                let _ = answers.send(a);
            } else {
                let mut text = out.0.lock().unwrap();
                text.push_str(&line);
                text.push('\n');
            }
        }
    }));
    (answer, to_far, got)
}

/// The saved session's end reason for the run `answer_directly` started.
fn end_reason(dir: &Path) -> String {
    let runs = std::fs::read_to_string(dir.join("sessions").join("t").join("runs.jsonl")).unwrap();
    let line: serde_json::Value = serde_json::from_str(runs.lines().last().unwrap()).unwrap();
    line["end_reason"].as_str().unwrap().to_owned()
}

fn relay_config(turn: &FakeTurnServer) -> RelayConfig {
    RelayConfig {
        server: turn.addr(),
        transport: relay::RelayTransport::Udp,
        credentials: TurnCredentials { username: USER.into(), password: PASS.into() },
    }
}

#[test]
fn the_far_run_stops_when_the_relay_is_lost_even_with_the_pipe_open() {
    let dir = tempfile::tempdir().unwrap();
    let turn = FakeTurnServer::spawn(USER, PASS);
    let model = FakeSkydive::start(Script::input_text());
    let (answer, mut to_far, got) = answer_directly(dir.path(), &turn, &model);
    let (joiner, offer) = Joiner::offer(&relay_config(&turn)).unwrap();
    writeln!(to_far, "{offer}").unwrap();
    let a = got.recv_timeout(DEADLINE).unwrap().unwrap();
    assert!(a.hears_owner, "the default --hear has the owner");
    let session = joiner.accept(&a.sdp).unwrap();
    let frames = session.frames();
    frames.recv_timeout(DEADLINE).expect("a picture from the far run");
    answer.until("the far run to see the owner connected", |t| t.contains("the owner is connected through the relay"));

    drop(turn);
    let lost = Instant::now();
    let (code, text) = answer.finish();
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("nothing from the owner through the relay for 10 s: stopping the run"), "{text}");
    assert!(!text.contains(FAR_STOPPED_BY_PIPE), "the pipe was still open:\n{text}");
    assert!(text.contains("call ended"), "{text}");
    assert!(lost.elapsed() >= relay::LOST_AFTER.saturating_sub(Duration::from_secs(1)), "not before LOST_AFTER");
    assert_eq!(session.link(), relay::Link::Lost);
    assert_eq!(end_reason(dir.path()), "relay_lost");
    assert!(text.lines().any(|l| relay::parse_stopped(l).as_deref() == Some("relay_lost")), "it tells join why:\n{text}");
    drop(to_far);
}

#[test]
fn the_far_run_stops_when_media_never_connects_even_with_the_pipe_open() {
    let dir = tempfile::tempdir().unwrap();
    let turn = FakeTurnServer::spawn(USER, PASS);
    let model = FakeSkydive::start(Script::input_text());
    let (answer, mut to_far, got) = answer_directly(dir.path(), &turn, &model);
    let (joiner, offer) = Joiner::offer(&relay_config(&turn)).unwrap();
    writeln!(to_far, "{offer}").unwrap();
    got.recv_timeout(DEADLINE).unwrap().unwrap();
    // The owner's side goes away before media connects (the answer is never applied).
    drop(joiner);
    let started = Instant::now();
    let (code, text) = answer.finish();
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("no media from the owner through the relay within 30 s: stopping the run"), "{text}");
    assert!(!text.contains(FAR_STOPPED_BY_PIPE) && !text.contains("the owner is connected"), "{text}");
    assert!(started.elapsed() >= relay::SWAP_TIMEOUT.saturating_sub(Duration::from_secs(2)), "not before SWAP_TIMEOUT");
    assert_eq!(end_reason(dir.path()), "relay_not_connected");
    assert!(text.lines().any(|l| relay::parse_stopped(l).as_deref() == Some("relay_not_connected")), "it tells join why:\n{text}");
    drop(to_far);
}

#[test]
fn a_far_run_that_cannot_answer_ends_join_with_its_reason() {
    let dir = tempfile::tempdir().unwrap();
    let turn = FakeTurnServer::spawn(USER, PASS);
    // The far run is given no relay of its own: it refuses before it reads the offer.
    let creds = creds_file(dir.path());
    let mut c = binary();
    c.args(["--turn", &turn.addr().to_string(), "--turn-credentials", creds.to_str().unwrap(), "--log", "json"])
        .args(["join", "test-vm", "--no-view", "--mic", "off", "--ssh", portos_testkit::workspace_bin("portos-fake-ssh").to_str().unwrap()])
        .args(["--", "--robot", "sim"])
        .env("PORTOS_FAKE_SSH_PROGRAM", env!("CARGO_BIN_EXE_skydive-roborock"))
        .env("PORTOS_FAKE_SSH_LOG", dir.path().join("ssh.log"))
        .stdin(Stdio::null());
    let (code, text) = Proc::spawn(c).finish();
    assert_eq!(code, i32::from(exit::FAILURE), "{text}");
    let exit_line = text.lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()).find(|v| v["event"] == "exit");
    let exit_line = exit_line.unwrap_or_else(|| panic!("no exit line: {text}"));
    assert_eq!(exit_reason(&text), "RELAY_NO_ANSWER", "{text}");
    assert!(exit_line["error"]["message"].as_str().unwrap().contains("exit code 2"), "{text}");
    assert!(text.contains("answer needs a TURN relay"), "the far run's own reason is shown: {text}");
    assert!(far_ended(dir.path()).contains("exit 2"));
}

#[test]
fn join_and_answer_refuse_what_cannot_work() {
    let dir = tempfile::tempdir().unwrap();
    let creds = creds_file(dir.path());
    let creds = creds.to_str().unwrap();
    let run = |args: &[&str], input: &[u8]| {
        let mut c = binary();
        c.args(args).stdin(Stdio::piped());
        let mut p = Proc::spawn(c);
        let mut to = p.child.stdin.take().unwrap();
        // It may refuse before it reads anything.
        let _ = to.write_all(input);
        drop(to);
        let (code, text) = p.finish();
        (Some(code), text)
    };
    let (code, text) = run(&["join", "vm", "--no-view", "--mic", "off"], b"");
    assert_eq!(code, Some(i32::from(exit::USAGE)), "{text}");
    assert!(text.contains("join needs a TURN relay"), "{text}");
    let (code, _) = run(&["--turn", "127.0.0.1:9", "answer"], b"");
    assert_eq!(code, Some(i32::from(exit::USAGE)));
    let missing = dir.path().join("none.json");
    let (code, text) = run(
        &[
            "--turn",
            "127.0.0.1:9",
            "--turn-credentials",
            missing.to_str().unwrap(),
            "--log",
            "json",
            "join",
            "vm",
            "--no-view",
            "--mic",
            "off",
        ],
        b"",
    );
    assert_eq!(code, Some(i32::from(exit::INVALID_CONFIG)), "{text}");
    assert!(text.contains("TURN_CREDENTIALS_UNREADABLE"), "{text}");
    let (code, text) = run(&["--owner-mic", "on", "--turn", "127.0.0.1:9", "answer"], b"");
    assert_eq!(code, Some(i32::from(exit::USAGE)), "{text}");
    assert!(text.contains("drop --owner-mic"), "{text}");
    let (code, text) = run(&["--view", "--turn", "127.0.0.1:9", "answer"], b"");
    assert_eq!(code, Some(i32::from(exit::USAGE)), "{text}");
    assert!(text.contains("drop --view"), "{text}");
    let (code, text) = run(
        &["--turn", "127.0.0.1:9", "--turn-credentials", creds, "join", "vm", "--no-view", "--mic", "off", "--container", "x;reboot"],
        b"",
    );
    assert_eq!(code, Some(i32::from(exit::USAGE)), "{text}");
    assert!(text.contains("not a container name"), "{text}");
    let (code, text) =
        run(&["--turn", "127.0.0.1:9", "--turn-credentials", creds, "--log", "json", "--robot", "sim", "answer"], b"\xff\xfe offer\n");
    assert_eq!(code, Some(i32::from(exit::FAILURE)), "{text}");
    assert!(text.contains("RELAY_BAD_SDP") && text.contains("the offer line is not text"), "{text}");
}
