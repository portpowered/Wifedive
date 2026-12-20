//! The Skydive worker: it installs, starts under a daemon, shows `callState = idle` and answers
//! `get-status` and `end-call` through `portos devices control`. The calls themselves are in
//! `wifedive.rs`.
//!
//! Needs `cargo build --workspace` first.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use portos_testkit::{TestHome, workspace_bin};
use serde_json::Value;

const PORTOS: &str = env!("CARGO_BIN_EXE_portos");
const TARGET: &str = "wifedive/wifedive";

fn run(home: &Path, args: &[&str]) -> Output {
    Command::new(PORTOS).arg("--home").arg(home).env("PORTOS_LOG", "warn").args(args).stdin(Stdio::null()).output().unwrap()
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn install(th: &TestHome, config: &str) {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-skydive/plugin");
    let release = th.path().join("skydive-release");
    std::fs::create_dir_all(release.join("bin")).unwrap();
    for f in ["plugin.toml", "config.schema.json"] {
        std::fs::copy(src.join(f), release.join(f)).unwrap();
    }
    let exe = format!("portos-skydive-worker{}", std::env::consts::EXE_SUFFIX);
    std::fs::copy(workspace_bin("portos-skydive-worker"), release.join("bin").join(exe)).unwrap();
    let o = run(th.path(), &["plugin", "install", "--from", release.to_str().unwrap()]);
    assert!(o.status.success(), "{}", text(&o));
    let body = format!("schema_version = 1\n[instance]\nid = \"wifedive\"\nplugin = \"wifedive\"\nversion = \"0.1.0\"\n[config]\n{config}");
    std::fs::write(th.home.instances_dir().join("wifedive.toml"), body).unwrap();
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_daemon(home: &Path) -> Daemon {
    let child = Command::new(PORTOS)
        .arg("--home")
        .arg(home)
        .env("PORTOS_LOG", "warn")
        .arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let d = Daemon(child);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let o = run(home, &["--no-ephemeral", "--json", "status"]);
        if let Ok(v) = serde_json::from_slice::<Value>(&o.stdout)
            && v["starting"] == false
            && v["instances"]["ready"] == v["instances"]["configured"]
        {
            return d;
        }
        assert!(Instant::now() < deadline, "the daemon did not become ready");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn get_tasks_uses_the_local_api_and_corrupt_state_exits_one() {
    let th = TestHome::new();
    install(&th, "display = \"off\"\nanalytics = false\n");
    let dir = th.home.instance_data_dir("wifedive").join("store");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("state.json");
    std::fs::write(&file, br#"{"version":1,"revision":1,"tasks":[{"id":42,"state":"done","title":"A saved task"}],"files":[],"items":[]}"#)
        .unwrap();
    let _d = start_daemon(th.path());
    let args = ["--no-ephemeral", "--json", "devices", "control", TARGET, "wifedive", "get-tasks"];
    let out = run(th.path(), &args);
    assert!(out.status.success(), "local task snapshot should be available");
    let ok: Value = serde_json::from_slice(&out.stdout).unwrap();
    let expected = serde_json::json!({"tasks":[{"state":"done","title":"A saved task","notes":[]}]});
    assert!(ok["response"]["body"] == expected, "unexpected local task snapshot");

    std::fs::write(&file, b"corrupt").unwrap();
    let out = Command::new(PORTOS).arg("--home").arg(th.path()).env("PORTOS_ERROR_FORMAT", "json").args(args).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = std::str::from_utf8(&out.stderr).unwrap();
    let error: Value = stderr.lines().find_map(|line| serde_json::from_str(line).ok()).unwrap();
    assert_eq!(error["error"]["type"], "UNAVAILABLE");
    assert_eq!(error["error"]["reason"], "SKYDIVE_STORE_UNREADABLE");
}

#[test]
fn the_installed_worker_is_idle_and_answers_get_status() {
    let th = TestHome::new();
    install(
        &th,
        "display = \"primary\"\ntrace = false\nrecord = true\npointer_quiet_period_ms = 50\nkeyboard_quiet_period_ms = 0\nclick_quiet_period_ms = 10000\n\
         secure_desktop_wait_ms = 5000\ncontext_bitrate_kbps = 1500\ninput_step_ms = 16\nvideo_max_fps = 60\n",
    );
    let _d = start_daemon(th.path());

    let o = run(th.path(), &["--no-ephemeral", "--json", "devices", "show", TARGET]);
    assert!(o.status.success(), "{}", text(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let a = &v["attributes"];
    assert_eq!(a["callState"], "idle", "{v}");
    assert_eq!(a["paused"], false);
    assert_eq!(a["busy"], false);
    assert_eq!(a["thinking"], false);

    let status = run(th.path(), &["--no-ephemeral", "--json", "devices", "control", TARGET, "wifedive", "get-status"]);
    assert!(status.status.success(), "{}", text(&status));
    let v: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(v["response"]["body"]["callState"], "idle", "{v}");
    // The settings round-trip: those set, and the default of the one left out.
    let settings = &v["response"]["body"]["settings"];
    let want = serde_json::json!({
        "record": true, "performance_stats": false, "hotkey": "off", "task_retention_days": 7, "done_tasks_max": 50,
        "pointer_quiet_period_ms": 50, "keyboard_quiet_period_ms": 0, "click_quiet_period_ms": 10000, "pointer_deadzone_px": 8,
        "secure_desktop_wait_ms": 5000, "context_bitrate_kbps": 1500, "inspect_bitrate_kbps": 20000, "input_step_ms": 16, "slow_action_threshold_ms": 250,
        "video_base_fps": 30, "video_max_fps": 60, "video_predict_refreshes": 1,
        "encoder_quality_vs_speed": 0, "video_gpu_priority": 7, "video_capture": "duplication",
        "video_hold_steady_ms": 100, "video_hold_early_changes": true, "video_after_action_ms": 0,
    });
    assert_eq!(settings, &want, "{v}");

    // No call runs: ending one changes nothing (a start would sign in, which this test must not).
    let o = run(th.path(), &["--no-ephemeral", "--json", "devices", "control", TARGET, "wifedive", "end-call"]);
    assert!(o.status.success(), "{}", text(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((&v["response"]["body"]["callState"], &v["response"]["body"]["stopped"]), (&"idle".into(), &false.into()), "{v}");
}

#[test]
fn forget_history_requires_yes_and_preserves_the_call_list_and_display_grant() {
    let th = TestHome::new();
    install(&th, "display = \"primary\"\nanalytics = false\n");
    let data = th.home.instance_data_dir("wifedive");
    let instance = th.home.instances_dir().join("wifedive.toml");
    let config = std::fs::read(&instance).unwrap();
    let _daemon = start_daemon(th.path());
    let kept = ["calls.jsonl", "analytics-sent.jsonl", "traces/test", "recordings/test", "reports/test", "logs/test"];
    for path in kept.into_iter().chain(["store/state.json", "store/state.json.unreadable-1"]) {
        let path = data.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"fixture").unwrap();
    }
    let log = th.home.logs_dir().join("daemon.1.log");
    let event = b"INFO portos::worker: ended instance=wifedive\n";
    std::fs::write(&log, event).unwrap();
    let refused = run(th.path(), &["wifedive", "forget-history"]);
    assert_eq!(refused.status.code(), Some(2));
    assert!(text(&refused).contains("--yes"));
    assert!(data.join("store/state.json").exists());
    let ok = run(th.path(), &["--json", "wifedive", "forget-history", "--yes"]);
    assert!(ok.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&ok.stdout).unwrap(), serde_json::json!({"removed":["tasks, notes and history"]}));
    assert!(!data.join("store").exists());
    assert_eq!(std::fs::read(log).unwrap(), event);
    assert_eq!(std::fs::read(instance).unwrap(), config);
    for path in kept {
        assert_eq!(std::fs::read(data.join(path)).unwrap(), b"fixture");
    }
    assert!(run(th.path(), &["wifedive", "forget-history", "--yes"]).status.success());
}
