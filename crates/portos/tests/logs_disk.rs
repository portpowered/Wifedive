//! Offline logging tests using isolated homes and local worker processes.
#![allow(clippy::unwrap_used)]
// Fixture I/O and JSON decoding are prerequisites for asserting the subprocess results.

use std::fs;
use std::fs::File;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use base64::Engine as _;

use portos_testkit::{TestHome, workspace_bin};
use serde_json::Value;

fn portos(th: &TestHome) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_portos"));
    command.args(["--home"]).arg(th.path()).env("PORTOS_LOG", "info").stdin(Stdio::null());
    command
}

#[test]
fn app_server_logs_to_stderr_and_disk_with_each_worker_instance() {
    let th = TestHome::new();
    th.install_mock_light(&workspace_bin("portos-mock-light-worker")).add_mock_instance("first", "").add_mock_instance("second", "");
    let output = portos(&th).arg("app-server").output().unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_empty(), "stdout is reserved for JSON-RPC");
    let disk = fs::read_to_string(th.home.logs_dir().join("app-server.log")).unwrap();
    let terminal = String::from_utf8(output.stderr).unwrap();
    for sink in [&disk, &terminal] {
        assert!(sink.contains("portos app-server ready on stdio"));
        for field in ["instance=first", "instance=second"] {
            assert_eq!(sink.lines().filter(|line| line.contains("mock light worker started") && line.contains(field)).count(), 1);
        }
    }
    assert!(!th.home.logs_dir().join("daemon.log").exists());
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for<T>(mut ready: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(Instant::now() < deadline, "daemon did not reach the expected state");
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

fn launch_daemon(th: &TestHome, stderr: File) -> Daemon {
    let daemon = Daemon(portos(th).arg("daemon").stderr(stderr).stdout(Stdio::null()).spawn().unwrap());
    wait_for(|| {
        let output = portos(th).args(["--no-ephemeral", "--json", "status"]).output().unwrap();
        let status = serde_json::from_slice::<Value>(&output.stdout).ok()?;
        (status["starting"] == false && status["instances"]["ready"] == status["instances"]["configured"]).then_some(())
    });
    daemon
}

fn shutdown(th: &TestHome, mut daemon: Daemon) -> ExitStatus {
    assert!(portos(th).arg("stop").output().unwrap().status.success());
    wait_for(|| daemon.0.try_wait().unwrap())
}

#[test]
fn a_blocked_log_path_warns_once_and_the_daemon_keeps_serving() {
    for block_directory in [true, false] {
        let th = TestHome::new();
        let logs = th.home.logs_dir();
        if block_directory {
            fs::remove_dir(&logs).unwrap();
            File::create(&logs).unwrap();
        } else {
            fs::create_dir(logs.join("daemon.log")).unwrap();
        }
        let terminal = th.path().join("stderr.txt");
        let daemon = launch_daemon(&th, File::create(&terminal).unwrap());
        assert!(shutdown(&th, daemon).success());
        let stderr = fs::read_to_string(terminal).unwrap();
        assert_eq!(stderr.matches("LOG_UNWRITABLE").count(), 1);
        let warning = stderr.lines().find_map(|line| serde_json::from_str::<Value>(line).ok()).unwrap();
        assert_eq!(warning["warning"]["data"]["type"], "UNAVAILABLE");
        assert_eq!(warning["warning"]["data"]["reason"], "LOG_UNWRITABLE");
    }
}

#[test]
fn worker_stderr_keeps_the_diagnostic_and_redacts_the_credential() {
    let th = TestHome::new();
    th.install_mock_light(&workspace_bin("portos-mock-light-worker")).add_mock_instance("echo", "[config]\necho_secret = true\n");
    let manifest = th.home.plugin_dir("mock-light", "0.1.0").join("plugin.toml");
    let mut text = fs::read_to_string(&manifest).unwrap();
    text.push_str("secrets = [\"diagnostic-key\"]\n");
    fs::write(manifest, text).unwrap();
    let secret_dir = th.home.private_dir().join("secrets/echo");
    fs::create_dir_all(&secret_dir).unwrap();
    let fake = "test-only=credential/+!";
    fs::write(secret_dir.join("diagnostic-key"), fake).unwrap();

    let terminal = th.path().join("stderr.txt");
    let daemon = launch_daemon(&th, File::create(&terminal).unwrap());
    assert!(shutdown(&th, daemon).success());
    let b64 = base64::engine::general_purpose::STANDARD.encode(fake);
    let url = fake.bytes().fold(String::new(), |mut out, byte| {
        use std::fmt::Write as _;
        let _ = write!(out, "%{byte:02X}");
        out
    });
    for path in [th.home.logs_dir().join("daemon.log"), terminal] {
        let log = fs::read_to_string(path).unwrap();
        assert!(![fake, &b64, &url, "oversized tail"].iter().any(|value| log.contains(value)), "private fixture data reached logging");
        assert_eq!(
            log.lines().filter(|line| line.contains("instance=echo") && line.contains("mock diagnostic credential=[redacted]")).count(),
            1
        );
        assert_eq!(log.matches("stderr line dropped: size limit").count(), 1);
    }
}

#[cfg(unix)]
#[test]
fn a_legacy_stderr_redirect_writes_each_daemon_line_once() {
    for block_writer in [false, true] {
        let th = TestHome::new();
        let path = th.home.logs_dir().join("daemon.log");
        if block_writer {
            fs::create_dir(path.with_extension("log.lock")).unwrap();
        }
        let output = fs::OpenOptions::new().create(true).append(true).open(&path).unwrap();
        let daemon = launch_daemon(&th, output);
        assert!(shutdown(&th, daemon).success());
        let log = fs::read_to_string(path).unwrap();
        assert_eq!(log.lines().filter(|line| line.contains("daemon ready")).count(), 1);
        assert_eq!(log.matches("LOG_UNWRITABLE").count(), usize::from(block_writer));
    }
}

#[test]
fn history_has_typed_read_and_usage_errors_and_an_empty_success() {
    let th = TestHome::new();
    let empty = portos(&th).args(["wifedive", "history", "--json"]).output().unwrap();
    assert!(empty.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&empty.stdout).unwrap(), serde_json::json!([]));

    let dir = th.home.instance_data_dir("another");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("calls.jsonl"), "invalid JSON\n").unwrap();
    for (instance, code, kind, reason) in
        [("another", 1, "UNAVAILABLE", "CALL_HISTORY_UNREADABLE"), ("..", 2, "INVALID_PARAMS", "INVALID_HISTORY_INSTANCE")]
    {
        let output = portos(&th).env("PORTOS_ERROR_FORMAT", "json").args(["wifedive", "history", "--instance", instance]).output().unwrap();
        assert_eq!(output.status.code(), Some(code));
        let stderr = String::from_utf8(output.stderr).unwrap();
        let error: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
        assert_eq!(error["error"]["type"], kind);
        assert_eq!(error["error"]["reason"], reason);
    }
}
