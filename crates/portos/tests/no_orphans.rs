//! Test plan F23: stopping the runtime leaves no worker processes behind,
//! whether it stops cleanly, is killed outright, or was a one-shot command.
//!
//! The mock light worker writes `worker.pid` into its data directory. The
//! droid's window is `portos-fake-window` standing in for `portos-avatar`:
//! it stays open and writes `window.pid` into the webview's data folder.
//! Needs `cargo build --workspace` first.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::zombie_processes)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use portos_testkit::{TestHome, workspace_bin};

const PORTOS: &str = env!("CARGO_BIN_EXE_portos");

fn portos(home: &Path) -> Command {
    let mut c = Command::new(PORTOS);
    c.arg("--home").arg(home).env_remove("PORTOS_HOME").env("PORTOS_LOG", "warn");
    c
}

fn home_with_light() -> (TestHome, PathBuf) {
    let th = TestHome::new();
    th.install_mock_light(&workspace_bin("portos-mock-light-worker"));
    th.add_mock_instance("lights", "");
    let pid_file = th.home.instance_data_dir("lights").join("worker.pid");
    (th, pid_file)
}

/// A home with the droid (`avatar = "window"`) on the fake Codex, its
/// window the fake one, set to stay open. Returns where the window writes
/// its process id.
fn home_with_droid_window() -> (TestHome, PathBuf) {
    let th = TestHome::new();
    let rel = th.path().join("agent-release");
    std::fs::create_dir_all(rel.join("bin")).unwrap();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-agent/plugin");
    for f in ["plugin.toml", "config.schema.json"] {
        std::fs::copy(src.join(f), rel.join(f)).unwrap();
    }
    let exe = |name: &str| format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::fs::copy(workspace_bin("portos-agent-worker"), rel.join("bin").join(exe("portos-agent-worker"))).unwrap();
    std::fs::copy(workspace_bin("portos-fake-window"), rel.join("bin").join(exe("portos-avatar"))).unwrap();
    let o = portos(th.path()).args(["plugin", "install", "--from"]).arg(&rel).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let q = |p: &Path| toml::Value::String(p.display().to_string()).to_string();
    let body = format!(
        "schema_version = 1
[instance]
id = \"agent\"
plugin = \"agent\"
version = \"0.1.0\"
[config]
avatar = \"window\"
         voice = \"off\"
wake_engine = \"off\"
codex_path = {}
portos_path = {}
",
        q(&workspace_bin("portos-fake-codex")),
        q(Path::new(PORTOS)),
    );
    std::fs::write(th.home.instances_dir().join("agent.toml"), body).unwrap();
    let webview = th.home.instance_data_dir("agent").join("webview");
    std::fs::create_dir_all(&webview).unwrap();
    std::fs::write(webview.join("fake-stay"), "").unwrap();
    (th, webview.join("window.pid"))
}

/// The process that started `pid`.
fn parent_of(pid: u32) -> u32 {
    let out = if cfg!(windows) {
        let query = format!("(Get-CimInstance Win32_Process -Filter 'ProcessId={pid}').ParentProcessId");
        Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &query]).output().unwrap()
    } else {
        Command::new("ps").args(["-o", "ppid=", "-p", &pid.to_string()]).output().unwrap()
    };
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap_or_else(|_| panic!("no parent for {pid}: {out:?}"))
}

/// Kills `pid` outright, and only it (not what it started).
fn kill_hard(pid: u32) {
    let status = if cfg!(windows) {
        Command::new("taskkill").args(["/PID", &pid.to_string(), "/F"]).stdout(Stdio::null()).status().unwrap()
    } else {
        Command::new("kill").args(["-KILL", &pid.to_string()]).status().unwrap()
    };
    assert!(status.success(), "could not kill {pid}");
}

fn alive(pid: u32) -> bool {
    if cfg!(windows) {
        let out = Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    } else {
        Command::new("kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().unwrap().success()
    }
}

/// Kills the daemon if a test fails before stopping it.
struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn until(within: Duration, what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + within;
    until_deadline(deadline, what, |_| f());
}

fn until_deadline(deadline: Instant, what: &str, mut check: impl FnMut(Instant) -> bool) {
    loop {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        if check(deadline) {
            return;
        }
        park_until_poll(deadline);
    }
}

fn park_until_poll(deadline: Instant) {
    std::thread::park_timeout(deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(50)));
}

/// Starts a daemon and returns it with the PID in `pid_file` once it is
/// running (a worker's, or the droid window's).
fn daemon_with_worker(home: &Path, pid_file: &Path) -> (Guard, u32) {
    let child = portos(home).arg("daemon").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let mut child = Guard(child);
    let mut pid = None;
    until_deadline(Instant::now() + Duration::from_secs(20), "the daemon and its worker to be ready", |deadline| {
        assert!(child.0.try_wait().unwrap().is_none(), "the daemon exited during startup");
        pid = fixture_pid(pid_file);
        pid.is_some() && daemon_ready(home, deadline)
    });
    let pid = pid.unwrap();
    assert!(alive(pid), "process {pid} should be running");
    (child, pid)
}

fn fixture_pid(path: &Path) -> Option<u32> {
    // A newly created file can be visible before the fixture writes its PID.
    std::fs::read_to_string(path).ok()?.strip_suffix('\n')?.parse().ok()
}

fn daemon_ready(home: &Path, deadline: Instant) -> bool {
    // A file lets the CLI finish even when the status exceeds a pipe's capacity.
    let path = home.join("status-probe.json");
    let stdout = std::fs::File::create(&path).unwrap();
    let mut probe = Guard(
        portos(home)
            .args(["--no-ephemeral", "--json", "status"])
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for_exit(&mut probe.0, deadline).is_some_and(|status| status.success())
        && serde_json::from_slice::<serde_json::Value>(&std::fs::read(path).unwrap()).is_ok_and(|v| v["starting"] == false)
}

fn exits_within(child: &mut Child, within: Duration) -> bool {
    wait_for_exit(child, Instant::now() + within).is_some()
}

fn wait_for_exit(child: &mut Child, deadline: Instant) -> Option<ExitStatus> {
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        park_until_poll(deadline);
    }
    let _ = child.kill();
    child.wait().unwrap();
    None
}

#[test]
fn a_readiness_probe_that_runs_past_its_deadline_is_killed_and_reaped() {
    let th = TestHome::new();
    let mut probe =
        Guard(portos(th.path()).arg("daemon").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    assert_eq!(wait_for_exit(&mut probe.0, Instant::now()), None);
    assert!(probe.0.try_wait().unwrap().is_some());
}

#[test]
fn f23_stopping_the_daemon_stops_its_workers() {
    let (th, pid_file) = home_with_light();
    let (mut daemon, pid) = daemon_with_worker(th.path(), &pid_file);
    assert!(portos(th.path()).arg("stop").status().unwrap().success());
    assert!(exits_within(&mut daemon.0, Duration::from_secs(15)), "daemon did not stop");
    until(Duration::from_secs(5), "the worker to exit", || !alive(pid));
}

#[test]
fn f23_killing_the_daemon_outright_still_ends_its_workers() {
    let (th, pid_file) = home_with_light();
    let (mut daemon, pid) = daemon_with_worker(th.path(), &pid_file);
    // No graceful shutdown: workers see stdin close and must exit on their own.
    daemon.0.kill().unwrap();
    daemon.0.wait().unwrap();
    until(Duration::from_secs(10), "the orphaned worker to exit", || !alive(pid));
}

#[test]
fn f23_one_shot_commands_leave_no_workers() {
    let (th, pid_file) = home_with_light();
    let out = portos(th.path()).args(["devices", "list"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let pid = fixture_pid(&pid_file).unwrap();
    until(Duration::from_secs(5), "the temporary runtime's worker to exit", || !alive(pid));
}

#[test]
fn stopping_the_daemon_closes_the_droid_window() {
    let (th, pid_file) = home_with_droid_window();
    let (mut daemon, window) = daemon_with_worker(th.path(), &pid_file);
    assert!(portos(th.path()).arg("stop").status().unwrap().success());
    assert!(exits_within(&mut daemon.0, Duration::from_secs(15)), "daemon did not stop");
    until(Duration::from_secs(10), "the droid window to close", || !alive(window));
}

#[test]
fn killing_the_daemon_outright_closes_the_droid_window() {
    let (th, pid_file) = home_with_droid_window();
    let (mut daemon, window) = daemon_with_worker(th.path(), &pid_file);
    daemon.0.kill().unwrap();
    daemon.0.wait().unwrap();
    until(Duration::from_secs(10), "the droid window to close", || !alive(window));
}

#[test]
fn killing_the_droid_worker_outright_closes_its_window() {
    let (th, pid_file) = home_with_droid_window();
    let (_daemon, window) = daemon_with_worker(th.path(), &pid_file);
    kill_hard(parent_of(window));
    until(Duration::from_secs(10), "the droid window to close", || !alive(window));
}
