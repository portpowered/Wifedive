//! The droid's wifedive call link as a process (Windows): the real worker
//! (`portos-agent-worker`) with `voice = "wifedive"` and a fake `portos`
//! (`portos-fake-portos`) runs `portos events --type attributes` as its
//! child. Killed outright, as the plugin host may kill it, the worker leaves
//! no such child behind: the child is in the worker's job.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_testkit::workspace_bin;
use serde_json::{Value, json};

/// Whether process `pid` is running.
fn alive(pid: u32) -> bool {
    let out = Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
}

/// Waits until `check` passes, or fails after `within`.
fn until<T>(what: &str, within: Duration, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + within;
    loop {
        if let Some(v) = check() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The worker, started as the plugin host starts it: `initialize`, then
/// `instance/start` with `config`, answered; with its stdin, which keeps it
/// running (it ends when its stdin closes), and the thread reading its
/// output, which ends with it.
fn worker(home: &Path, config: Value) -> (Child, ChildStdin, JoinHandle<()>) {
    let data = home.join("instances").join("agent").join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_portos-agent-worker"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"supportedProtocolVersions": [1], "hostVersion": "0.0.0", "generationId": "gen-1"}});
    let start = json!({"jsonrpc": "2.0", "id": 2, "method": "instance/start", "params": {"instanceId": "agent",
        "configRevision": "sha256:test", "dataDirectory": data.display().to_string(), "config": config}});
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    for (id, request) in [(1, init), (2, start)] {
        writeln!(stdin, "{request}").unwrap();
        let answer = lines.find_map(|l| serde_json::from_str::<Value>(&l.ok()?).ok().filter(|v| v["id"] == id)).expect("no answer");
        assert!(answer.get("error").is_none(), "{answer}");
    }
    // Read on, so the worker never blocks writing.
    let reader = std::thread::spawn(move || lines.for_each(drop));
    (child, stdin, reader)
}

#[test]
fn a_killed_worker_leaves_no_portos_command_behind() {
    let home = tempfile::tempdir().unwrap();
    let config = json!({"avatar": "none", "wake_engine": "off", "voice": "wifedive",
        "portos_path": workspace_bin("portos-fake-portos"), "codex_path": workspace_bin("portos-fake-codex")});
    let (mut worker, stdin, reader) = worker(home.path(), config);
    let pids = home.path().join("fake-portos-events.pid");
    let watch: u32 = until("the attribute watch", Duration::from_secs(20), || std::fs::read_to_string(&pids).ok()?.trim().parse().ok());
    assert!(alive(watch), "watching");

    worker.kill().unwrap();
    worker.wait().unwrap();
    drop(stdin);
    reader.join().unwrap();
    until("the attribute watch to end with the worker", Duration::from_secs(20), || (!alive(watch)).then_some(()));
}
