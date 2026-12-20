//! The `skydive` binary as people run it: the grid game without a model, the desktop refusal off
//! Windows, `check`, and saved sessions. Temporary store folders only; the one call talks to the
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

#[cfg(not(windows))]
#[test]
fn desktop_is_refused_off_windows_with_its_own_code_and_reason() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    let out = run_env(&["run", "--desktop", "--session", "d", "--store", store], &[("SKYDIVE_ERROR_FORMAT", "json")]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(4), "{t}");
    let os = if cfg!(target_os = "macos") { "macOS" } else { "Linux" };
    assert!(t.contains(&format!("desktop control is not available on {os} yet")), "{t}");
    let line = String::from_utf8_lossy(&out.stderr).lines().find(|l| l.starts_with('{')).map(str::to_owned).unwrap();
    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        (v["error"]["reason"].as_str(), v["error"]["type"].as_str(), v["exit"].as_u64()),
        (Some("PLATFORM_UNSUPPORTED"), Some("UNSUPPORTED"), Some(4))
    );
    assert_eq!(entries(tmp.path()), 0, "refused before the session was opened");
}

#[cfg(windows)]
#[test]
fn desktop_with_the_model_is_refused_until_it_has_a_policy_layer() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    let out = run_env(&["run", "--desktop", "--session", "d", "--store", store], &[("SKYDIVE_ERROR_FORMAT", "json")]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(2), "{t}");
    assert!(t.contains("portos wifedive") && t.contains("--no-agent"), "{t}");
    let line = String::from_utf8_lossy(&out.stderr).lines().find(|l| l.starts_with('{')).map(str::to_owned).unwrap();
    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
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
    } else {
        assert!(t.contains("✗ desktop control"), "{t}");
    }
    assert!(!tmp.path().join("none").exists(), "check writes nothing");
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
