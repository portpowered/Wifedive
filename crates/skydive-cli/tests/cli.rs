//! The `skydive` binary as people run it: the grid game without a model, the desktop refusals (on
//! macOS, and on Linux without an X11 display), `check`, and saved sessions. Temporary store folders only; the one call talks to the
//! fake model server on loopback.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use portos_testkit::skydive::{FakeSkydive, Script};

/// The longest a run may take.
const RUN_LIMIT: Duration = Duration::from_secs(90);

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_skydive"));
    // Nothing from the environment: the store is always named by the test.
    c.env_remove("SKYDIVE_STORE").env_remove("SKYDIVE_ERROR_FORMAT").env("RUST_LOG", "warn");
    c
}

/// Waits for `child`, killing it past [`RUN_LIMIT`]: no child outlives a test.
fn finish(mut child: Child) -> Output {
    let deadline = Instant::now() + RUN_LIMIT;
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            panic!("the run did not end within {RUN_LIMIT:?}: {}", String::from_utf8_lossy(&out.stderr));
        }
        std::thread::sleep(Duration::from_millis(50)); // a poll interval inside a deadline loop
    }
    child.wait_with_output().unwrap()
}

fn run_env(args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut c = bin();
    c.args(args).envs(env.iter().copied()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    finish(c.spawn().unwrap())
}

/// A run with no display in its environment, as in a pure Wayland session when `wayland` is set.
#[cfg(target_os = "linux")]
fn run_without_display(args: &[&str], wayland: bool) -> Output {
    let mut c = bin();
    c.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY").env_remove("XDG_SESSION_TYPE").env("SKYDIVE_ERROR_FORMAT", "json");
    if wayland {
        c.env("WAYLAND_DISPLAY", "wayland-0");
    }
    c.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    finish(c.spawn().unwrap())
}

/// The error line of a run with `SKYDIVE_ERROR_FORMAT=json`.
fn error_json(out: &Output) -> serde_json::Value {
    let line = String::from_utf8_lossy(&out.stderr).lines().find(|l| l.starts_with('{')).map(str::to_owned).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn run(args: &[&str]) -> Output {
    run_env(args, &[])
}

fn text(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

fn ok(out: &Output) -> String {
    let t = text(out);
    assert!(out.status.success(), "the run failed: {t}");
    t
}

fn entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[test]
fn the_grid_plays_without_a_model_and_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&["run", "--grid", "--no-agent", "--store", tmp.path().to_str().unwrap()]);
    let t = ok(&out);
    assert!(t.contains("3 doors reached"), "{t}");
    assert_eq!(entries(tmp.path()), 0, "nothing is written without --session");
}

#[test]
fn run_needs_grid_or_desktop() {
    let out = run(&["run"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
}

#[cfg(target_os = "macos")]
#[test]
fn desktop_is_refused_on_macos_with_its_own_code_and_reason() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    let out = run_env(&["run", "--desktop", "--session", "d", "--store", store], &[("SKYDIVE_ERROR_FORMAT", "json")]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(4), "{t}");
    assert!(t.contains("desktop control is not available on macOS yet"), "{t}");
    let v = error_json(&out);
    assert_eq!(
        (v["error"]["reason"].as_str(), v["error"]["type"].as_str(), v["exit"].as_u64()),
        (Some("PLATFORM_UNSUPPORTED"), Some("UNSUPPORTED"), Some(4))
    );
    assert_eq!(entries(tmp.path()), 0, "refused before the session was opened");
}

#[cfg(target_os = "linux")]
#[test]
fn desktop_under_pure_wayland_is_refused_before_anything_is_opened() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    let out = run_without_display(&["run", "--desktop", "--no-agent", "--session", "d", "--store", store], true);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(4), "{t}");
    assert!(t.contains("desktop capture on Wayland is not supported yet; run under Xorg/Xwayland or set DISPLAY"), "{t}");
    let v = error_json(&out);
    assert_eq!((v["error"]["reason"].as_str(), v["error"]["type"].as_str()), (Some("PLATFORM_UNSUPPORTED"), Some("UNSUPPORTED")));
    assert_eq!(entries(tmp.path()), 0, "refused before the session was opened");
    // No display at all: the capture is unavailable, exit 1.
    let out = run_without_display(&["run", "--desktop", "--no-agent", "--session", "d", "--store", store], false);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert_eq!(error_json(&out)["error"]["reason"].as_str(), Some("SCREEN_CAPTURE_UNAVAILABLE"));
    assert_eq!(entries(tmp.path()), 0, "refused before the session was opened");
}

/// Under X11 (Xvfb in CI: `xvfb-run -a`), one capture is reported and no input is sent.
#[cfg(target_os = "linux")]
#[test]
fn desktop_without_the_model_captures_the_x11_screen_once() {
    if std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) {
        eprintln!("skipped: DISPLAY is not set (run under xvfb-run -a)");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let t = ok(&run(&["run", "--desktop", "--no-agent", "--store", tmp.path().to_str().unwrap()]));
    assert!(t.contains("desktop: captured the screen into a ") && t.contains("no input was sent"), "{t}");
    assert_eq!(entries(tmp.path()), 0, "nothing is written without --session");
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn desktop_with_the_model_is_refused_until_it_has_a_policy_layer() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    let out = run_env(&["run", "--desktop", "--session", "d", "--store", store], &[("SKYDIVE_ERROR_FORMAT", "json")]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(2), "{t}");
    assert!(t.contains("portos wifedive") && t.contains("--no-agent"), "{t}");
    let v = error_json(&out);
    assert_eq!((v["error"]["reason"].as_str(), v["error"]["type"].as_str()), (Some("DESKTOP_POLICY_MISSING"), Some("UNSUPPORTED")));
    assert_eq!(entries(tmp.path()), 0, "refused before the session was opened");
}

#[test]
fn check_says_what_it_covers_and_what_not() {
    let tmp = tempfile::tempdir().unwrap();
    let t = ok(&run(&["check", "--store", tmp.path().join("none").to_str().unwrap()]));
    assert!(t.contains("grid game") && t.contains("desktop control") && t.contains("session store"), "{t}");
    assert!(t.contains("not checked yet"), "{t}");
    if cfg!(windows) {
        assert!(t.contains("✓ desktop control"), "{t}");
    } else if cfg!(target_os = "macos") {
        assert!(t.contains("✗ desktop control"), "{t}");
    }
    assert!(!tmp.path().join("none").exists(), "check writes nothing");
}

#[cfg(target_os = "linux")]
#[test]
fn check_on_linux_names_the_display_or_why_there_is_none() {
    let store = tempfile::tempdir().unwrap();
    let none = store.path().join("none");
    let t = ok(&run_without_display(&["check", "--store", none.to_str().unwrap()], true));
    assert!(t.contains("✗ desktop control") && t.contains("Wayland is not supported yet"), "{t}");
    let mut c = bin();
    c.env("DISPLAY", ":99")
        .args(["check", "--store", none.to_str().unwrap()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let t = ok(&finish(c.spawn().unwrap()));
    assert!(t.contains("✓ desktop control") && t.contains("DISPLAY=:99") && t.contains("screen capture only"), "{t}");
}

#[test]
fn sessions_are_listed_shown_and_refused_while_in_use() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    let first = ok(&run(&["run", "--grid", "--no-agent", "--session", "practice", "--store", store]));
    assert!(first.contains("new session \"practice\""), "{first}");
    let listed = ok(&run(&["sessions", "--store", store]));
    assert!(listed.contains("NAME") && listed.contains("TASKS (open/done)"), "{listed}");
    assert!(listed.lines().any(|l| l.starts_with("practice") && l.contains(" 1 ")), "{listed}");
    let shown = ok(&run(&["sessions", "show", "practice", "--store", store]));
    assert!(shown.contains("session \"practice\": 1 runs") && shown.contains("script_done"), "{shown}");
    let missing = run(&["sessions", "show", "nope", "--store", store]);
    assert_eq!(missing.status.code(), Some(2), "{}", text(&missing));

    // Another run holds it: refused with its own code, before the game starts.
    let held = skydive::Store::on(&tmp.path().join("practice")).unwrap();
    let busy = run(&["run", "--grid", "--no-agent", "--session", "practice", "--store", store]);
    let t = text(&busy);
    assert_eq!(busy.status.code(), Some(5), "{t}");
    assert!(t.contains("in use by another run") && !t.contains("doors reached"), "{t}");
    drop(held);

    let removed = ok(&run(&["sessions", "rm", "practice", "--yes", "--store", store]));
    assert!(removed.contains("removed session \"practice\""), "{removed}");
}

#[test]
fn the_grid_call_opens_and_ends_against_the_test_server() {
    let fake = FakeSkydive::start(Script::input_text());
    let endpoint = fake.endpoint();
    let out = run(&["run", "--grid", "--seconds", "3", "--test-server", &endpoint]);
    let t = ok(&out);
    assert!(t.contains("the call is open") && t.contains("call ended"), "{t}");
    assert!(fake.offers() >= 1, "{t}");
}
