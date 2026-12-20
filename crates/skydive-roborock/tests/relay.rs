//! `join` and `answer` (Skydive part 2, G1): `join` runs `answer` through a fake `ssh` that starts
//! it on this computer, the offer and the answer cross that pipe, and the media goes through a
//! fake TURN relay on loopback. The far run drives the simulator with a fake model server. No real
//! network, ssh, robot or microphone: `join` sends a test tone.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portos_testkit::skydive::{FakeSkydive, Script};
use serde_json::json;
use skydive_roborock::exit;
use skydive_turn::fake::FakeTurnServer;

const USER: &str = "relay-user-SECRETUSER";
const PASS: &str = "relay-pass-SECRETPASS";
const DEADLINE: Duration = Duration::from_secs(90);
/// Bigger than any Opus packet of silence, smaller than 20 ms of a loud tone.
const LOUD: usize = 50;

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

/// A running `join` and what it writes. Killed on drop if it is still running: nothing outlives a
/// test (and the fake ssh kills the far run once its input has ended).
struct Join {
    child: Child,
    out: Output,
    readers: Vec<std::thread::JoinHandle<()>>,
}

impl Join {
    fn start(dir: &Path, turn: &FakeTurnServer, join_flags: &[&str], far_flags: &[&str]) -> Join {
        let creds = dir.join("turn.json");
        std::fs::write(&creds, json!({"username": USER, "password": PASS}).to_string()).unwrap();
        let (turn_addr, creds) = (turn.addr().to_string(), creds.to_str().unwrap().to_owned());
        let relay = ["--turn", turn_addr.as_str(), "--turn-credentials", creds.as_str()];
        let mut c = Command::new(env!("CARGO_BIN_EXE_skydive-roborock"));
        c.args(relay)
            .arg("join")
            .arg("test-vm")
            .args(["--ssh", portos_testkit::workspace_bin("portos-fake-ssh").to_str().unwrap(), "--container", "robot-test"])
            .args(join_flags)
            .arg("--")
            .args(relay)
            .args(far_flags)
            .env("PORTOS_FAKE_SSH_PROGRAM", env!("CARGO_BIN_EXE_skydive-roborock"))
            .env("PORTOS_FAKE_SSH_LOG", dir.join("ssh.log"))
            .env_remove("SKYDIVE_STORE")
            .env_remove("SKYDIVE_ROBOROCK_PIN_FILE")
            .env("RUST_LOG", "warn")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        let out = Output::default();
        let readers = vec![out.collect(child.stdout.take().unwrap()), out.collect(child.stderr.take().unwrap())];
        Join { child, out, readers }
    }

    fn until(&self, what: &str, done: impl Fn(&str) -> bool) {
        let deadline = Instant::now() + DEADLINE;
        while !done(&self.out.text()) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}:\n{}", self.out.text());
            std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
        }
    }

    /// Waits for `join` to end on its own; its exit code and everything it wrote.
    fn finish(mut self) -> (i32, String) {
        let deadline = Instant::now() + DEADLINE;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                let _ = self.child.kill();
                panic!("join did not end within {DEADLINE:?}:\n{}", self.out.text());
            }
            std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
        };
        for r in self.readers.drain(..) {
            r.join().unwrap();
        }
        (status.code().unwrap_or(-1), self.out.text())
    }
}

impl Drop for Join {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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

#[test]
fn join_sees_the_far_panel_and_the_far_model_hears_the_owner_through_the_relay() {
    let dir = tempfile::tempdir().unwrap();
    let turn = FakeTurnServer::spawn(USER, PASS);
    let model = FakeSkydive::start(Script::input_text());
    let endpoint = model.endpoint();
    let join =
        Join::start(dir.path(), &turn, &["--no-view", "--test-tone"], &["--robot", "sim", "--hear", "owner", "--test-server", &endpoint]);

    join.until("the far panel's first picture", |t| t.contains("the first picture from the robot's run arrived (1024x576)"));
    join.until("the far run to tell the owner's voice reached its model", |t| t.contains("the owner's voice from join reaches the model"));
    let deadline = Instant::now() + DEADLINE;
    while model.audio().iter().filter(|p| p.len > LOUD).count() < 10 {
        assert!(Instant::now() < deadline, "the far model never heard the tone:\n{}", join.out.text());
        std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
    }

    // The far model hangs up: the far run ends by itself, and `join` with it.
    model.push(json!({"type": "session.closed", "reason": "server_closed"}));
    let (code, text) = join.finish();
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("this computer's microphone is going to the robot's call"), "{text}");
    assert!(text.contains("connected through the relay"), "{text}");
    assert!(text.contains("join ended:") && text.contains("pictures received"), "{text}");
    for secret in ["SECRETUSER", "SECRETPASS"] {
        assert!(!text.contains(secret), "{secret} leaked:\n{text}");
    }
    let log = far_ended(dir.path());
    assert!(log.contains("target test-vm"), "{log}");
    assert!(log.contains("command docker exec -i robot-test skydive-roborock --turn "), "{log}");
    assert!(log.lines().any(|l| l.starts_with("command ") && l.ends_with(" answer")), "the far flags go before answer: {log}");
    assert!(log.contains("exit 0"), "{log}");
    let stats = turn.core().stats;
    assert!(stats.allocates >= 2 && stats.sends + stats.channel_datas > 0, "both sides used the relay: {stats:?}");
}

#[test]
fn a_far_run_that_cannot_answer_ends_join_with_its_reason() {
    let dir = tempfile::tempdir().unwrap();
    let turn = FakeTurnServer::spawn(USER, PASS);
    // The far run is given no relay of its own: it refuses before it reads the offer.
    let creds = dir.path().join("turn.json");
    std::fs::write(&creds, json!({"username": USER, "password": PASS}).to_string()).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_skydive-roborock"));
    c.args(["--turn", &turn.addr().to_string(), "--turn-credentials", creds.to_str().unwrap(), "--log", "json"])
        .args(["join", "test-vm", "--no-view", "--mic", "off", "--ssh", portos_testkit::workspace_bin("portos-fake-ssh").to_str().unwrap()])
        .args(["--", "--robot", "sim"])
        .env("PORTOS_FAKE_SSH_PROGRAM", env!("CARGO_BIN_EXE_skydive-roborock"))
        .env("PORTOS_FAKE_SSH_LOG", dir.path().join("ssh.log"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    let out = Output::default();
    let readers = [out.collect(child.stdout.take().unwrap()), out.collect(child.stderr.take().unwrap())];
    let deadline = Instant::now() + DEADLINE;
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("join did not end: {}", out.text());
        }
        std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
    };
    for r in readers {
        r.join().unwrap();
    }
    let text = out.text();
    assert_eq!(status.code(), Some(i32::from(exit::FAILURE)), "{text}");
    let exit_line = text.lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()).find(|v| v["event"] == "exit");
    let exit_line = exit_line.unwrap_or_else(|| panic!("no exit line: {text}"));
    assert_eq!(exit_line["error"]["reason"], "RELAY_NO_ANSWER", "{text}");
    assert!(exit_line["error"]["message"].as_str().unwrap().contains("exit code 2"), "{text}");
    assert!(text.contains("answer needs a TURN relay"), "the far run's own reason is shown: {text}");
    assert!(far_ended(dir.path()).contains("exit 2"));
}

#[test]
fn join_and_answer_need_a_relay_and_its_credentials_file() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_skydive-roborock")).args(args).stdin(Stdio::null()).output().unwrap();
        (out.status.code(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    };
    let (code, text) = run(&["join", "vm", "--no-view", "--mic", "off"]);
    assert_eq!(code, Some(i32::from(exit::USAGE)), "{text}");
    assert!(text.contains("join needs a TURN relay"), "{text}");
    let (code, text) = run(&["--turn", "127.0.0.1:9", "answer"]);
    assert_eq!(code, Some(i32::from(exit::USAGE)), "{text}");
    let missing = dir.path().join("none.json");
    let (code, text) = run(&[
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
    ]);
    assert_eq!(code, Some(i32::from(exit::INVALID_CONFIG)), "{text}");
    assert!(text.contains("TURN_CREDENTIALS_UNREADABLE"), "{text}");
    let (code, text) = run(&["--owner-mic", "on", "--turn", "127.0.0.1:9", "answer"]);
    assert_eq!(code, Some(i32::from(exit::USAGE)), "{text}");
    assert!(text.contains("drop --owner-mic"), "{text}");
}
