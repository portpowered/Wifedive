//! Run-mode scenarios (test plan M01–M06): the real `portos` binary against
//! the real mock light worker process, in a temporary home.
//!
//! Needs `cargo build --workspace` first (for `portos-mock-light-worker`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::zombie_processes)]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use portos_testkit::{FAKE_AUTH_LINK, FakeGateway, FakeTokenService, TestHome, device_token, workspace_bin};
use serde_json::{Value, json};

const PORTOS: &str = env!("CARGO_BIN_EXE_portos");

fn home_with_lights() -> TestHome {
    let th = TestHome::new();
    th.install_mock_light(&workspace_bin("portos-mock-light-worker"));
    th.add_mock_instance("lights", "");
    th
}

fn portos(home: &Path) -> Command {
    let mut c = Command::new(PORTOS);
    c.arg("--home").arg(home).env_remove("PORTOS_HOME").env("PORTOS_LOG", "warn");
    c
}

fn run(home: &Path, args: &[&str]) -> Output {
    portos(home).args(args).output().unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn wait_exit(child: &mut Child, within: Duration) -> Option<i32> {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("process did not exit within {within:?}");
}

/// Kills the child on drop so a failing test leaves nothing running.
struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_daemon(home: &Path) -> Guard {
    start_daemon_logging(home, "warn")
}

/// [`start_daemon`] writing log lines at `level` and above.
fn start_daemon_logging(home: &Path, level: &str) -> Guard {
    let child = Guard(
        portos(home)
            .env("PORTOS_LOG", level)
            .arg("daemon")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let o = portos(home).args(["--no-ephemeral", "--json", "status"]).output().unwrap();
        if o.status.success() {
            let v: Value = serde_json::from_slice(&o.stdout).unwrap();
            if v["starting"] == false && v["instances"]["ready"] == v["instances"]["configured"] {
                return child;
            }
        }
        assert!(Instant::now() < deadline, "daemon did not become ready: {}", stderr(&o));
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A JSON-RPC client over a child's stdio.
struct Stdio2 {
    child: Guard,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    reader: Option<std::thread::JoinHandle<()>>,
    next: i64,
}

impl Stdio2 {
    fn spawn(home: &Path, args: &[&str]) -> Self {
        let mut child = portos(home).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let stdin = child.stdin.take();
        let out = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self { child: Guard(child), stdin, lines, reader: Some(reader), next: 0 }
    }

    fn send(&mut self, v: &Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let line = self.lines.recv_timeout(Duration::from_secs(20)).expect("response");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == id {
                return v;
            }
        }
    }
}

impl Drop for Stdio2 {
    fn drop(&mut self) {
        let _ = self.child.0.kill();
        let _ = self.child.0.wait();
        if let Some(reader) = self.reader.take() {
            reader.join().unwrap();
        }
    }
}

/// Polls `check` until it returns `Some`, or fails the test after `within`.
fn wait_for<T>(within: Duration, what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + within;
    loop {
        if let Some(v) = check() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[path = "run_modes/cloud.rs"]
mod cloud;
#[path = "run_modes/configuration.rs"]
mod configuration;
#[path = "run_modes/gateway.rs"]
mod gateway;
#[path = "run_modes/processes.rs"]
mod processes;
