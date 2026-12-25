//! Saved sessions in the robot CLI (Skydive part 2, section 4.2): the binary run against the
//! simulated robot, with temporary store folders only. The call tests talk to the fake model
//! server on loopback; nothing reaches a real robot or service.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::fs;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use portos_testkit::skydive::{FakeSkydive, Script, Step};
use serde_json::{Value, json};

/// The longest a run may take: the simulated robot starts, then `--seconds`.
const RUN_LIMIT: Duration = Duration::from_secs(90);

/// Every run here passes `--no-agent` or `--owner-mic off`: a test never opens the developer's
/// microphone.
fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_skydive-roborock"));
    // Nothing from the environment: the store is always named by the test.
    c.env_remove("SKYDIVE_STORE").env_remove("SKYDIVE_ROBOROCK_PIN").env_remove("SKYDIVE_ROBOROCK_PIN_FILE").env("RUST_LOG", "warn");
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

fn run(args: &[&str]) -> Output {
    finish(bin().args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap())
}

fn run_with_input(args: &[&str], input: &str) -> Output {
    let mut child = bin().args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    finish(child)
}

fn text(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

/// A short scripted run on the simulated robot in `store`.
fn sim_run(store: &Path, extra: &[&str]) -> Output {
    let store = store.to_str().unwrap();
    let mut args = vec!["--robot", "sim", "--no-agent", "--seconds", "2", "--store", store];
    args.extend_from_slice(extra);
    run(&args)
}

fn ok(out: &Output) -> String {
    let t = text(out);
    assert!(out.status.success(), "the run failed: {t}");
    t
}

fn session_json(store: &Path, name: &str) -> Value {
    serde_json::from_str(&fs::read_to_string(store.join(name).join("session.json")).unwrap()).unwrap()
}

#[test]
fn session_continues() {
    let tmp = tempfile::tempdir().unwrap();
    let first = ok(&sim_run(tmp.path(), &["--session", "t"]));
    assert!(first.contains("new session \"t\""), "{first}");
    let meta = session_json(tmp.path(), "t");
    assert_eq!((meta["name"].as_str(), meta["runs"].as_u64(), meta["format"].as_u64()), (Some("t"), Some(1), Some(1)), "{meta}");
    assert!(meta["created"].as_str().is_some_and(|c| c.ends_with('Z')), "{meta}");
    let line: Value = serde_json::from_str(fs::read_to_string(tmp.path().join("t").join("runs.jsonl")).unwrap().trim()).unwrap();
    for key in ["start", "seconds", "end_reason", "moves", "reaction_ms", "recording"] {
        assert!(line.get(key).is_some(), "{key} missing from {line}");
    }
    // `moves` counts the answered moves, as the run's summary does. A run whose time was up before
    // the camera's first picture (a loaded machine) made none and prints no summary.
    let summary = first.lines().find_map(|l| l.strip_prefix("moves: ")).and_then(|r| r.split(' ').next()?.parse::<u64>().ok());
    let summary = summary.or_else(|| first.contains("stopped before the first camera picture").then_some(0));
    assert_eq!(line["moves"].as_u64(), summary, "{first}");

    let second = ok(&sim_run(tmp.path(), &["--session", "t"]));
    assert!(second.contains("continuing \"t\": 1 runs"), "{second}");
    assert_eq!(session_json(tmp.path(), "t")["runs"], 2);
    assert_eq!(fs::read_to_string(tmp.path().join("t").join("runs.jsonl")).unwrap().lines().count(), 2);
}

#[test]
fn new_refuses_an_existing_name() {
    let tmp = tempfile::tempdir().unwrap();
    ok(&sim_run(tmp.path(), &["--session", "t", "--new"]));
    let again = sim_run(tmp.path(), &["--session", "t", "--new"]);
    let t = text(&again);
    assert_eq!(again.status.code(), Some(i32::from(skydive_roborock::exit::USAGE)), "{t}");
    assert!(t.contains("already exists"), "{t}");
    assert!(!t.contains("starting the simulated robot"), "refused before starting: {t}");
    assert_eq!(session_json(tmp.path(), "t")["runs"], 1, "the session is untouched");
}

#[test]
fn new_without_session_makes_run_yyyymmdd_hhmm() {
    let tmp = tempfile::tempdir().unwrap();
    ok(&sim_run(tmp.path(), &["--new"]));
    let names: Vec<String> = fs::read_dir(tmp.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert_eq!(names.len(), 1, "{names:?}");
    let name = &names[0];
    let digits = |s: &str| s.len() == 8 && s.bytes().all(|b| b.is_ascii_digit());
    let parts: Vec<&str> = name.split('-').collect();
    assert!(parts.len() == 3 && parts[0] == "run" && digits(parts[1]) && parts[2].len() == 4, "{name}");
    assert_eq!(session_json(tmp.path(), name)["runs"], 1);
}

#[test]
fn no_session_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    // Neither `--store` nor `SKYDIVE_STORE` alone writes: only `--session` does.
    ok(&run(&["--robot", "sim", "--no-agent", "--owner-mic", "off", "--seconds", "2", "--store", store]));
    ok(&finish(
        bin()
            .args(["--robot", "sim", "--no-agent", "--seconds", "2"])
            .env("SKYDIVE_STORE", store)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0, "the store folder stays empty");
}

#[test]
fn sessions_lists_and_shows_and_rm_asks() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    ok(&sim_run(tmp.path(), &["--session", "kitchen"]));

    let listed = ok(&run(&["sessions", "--store", store]));
    assert!(listed.contains("NAME") && listed.contains("RUNS") && listed.contains("TASKS (open/done)"), "{listed}");
    assert!(listed.lines().any(|l| l.starts_with("kitchen") && l.contains(" 1 ")), "{listed}");

    let shown = ok(&run(&["sessions", "show", "kitchen", "--store", store]));
    assert!(shown.contains("session \"kitchen\": 1 runs"), "{shown}");
    assert!(shown.contains("tasks") && shown.contains("notes") && shown.contains("runs:"), "{shown}");
    assert!(shown.contains("script_done") || shown.contains("user_stop"), "the run log: {shown}");

    let missing = run(&["sessions", "show", "nope", "--store", store]);
    assert!(!missing.status.success() && text(&missing).contains("no session \"nope\""), "{}", text(&missing));

    let kept = run_with_input(&["sessions", "rm", "kitchen", "--store", store], "n\n");
    let t = ok(&kept);
    assert!(t.contains("remove session \"kitchen\"") && t.contains("[y/N]"), "it asks: {t}");
    assert!(tmp.path().join("kitchen").exists(), "no is no");

    let removed = ok(&run_with_input(&["sessions", "rm", "kitchen", "--store", store], "y\n"));
    assert!(removed.contains("removed session \"kitchen\""), "{removed}");
    assert!(!tmp.path().join("kitchen").exists());

    ok(&sim_run(tmp.path(), &["--session", "hall"]));
    let quiet = ok(&run(&["sessions", "rm", "hall", "--yes", "--store", store]));
    assert!(!quiet.contains("[y/N]"), "--yes skips the question: {quiet}");
    assert!(!tmp.path().join("hall").exists());
}

#[test]
fn a_locked_session_is_refused_before_starting() {
    let tmp = tempfile::tempdir().unwrap();
    // Another run holds the session: the engine's lock, through the library.
    let held = skydive::Store::on(&tmp.path().join("t")).unwrap();
    let out = sim_run(tmp.path(), &["--session", "t"]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(i32::from(skydive_roborock::exit::SESSION_IN_USE)), "{t}");
    assert!(t.contains("in use by another run"), "{t}");
    assert!(!t.contains("starting the simulated robot"), "refused before starting: {t}");
    drop(held);

    // A store that cannot be written is refused the same way.
    let file = tmp.path().join("a-file");
    fs::write(&file, b"not a folder").unwrap();
    let out = sim_run(&file, &["--session", "t"]);
    let t = text(&out);
    assert!(!t.contains("starting the simulated robot"), "{t}");
    assert_eq!(out.status.code(), Some(i32::from(skydive_roborock::exit::STORE_UNWRITABLE)), "{t}");
}

/// A saved session from earlier runs (as the engine writes it): an open task, a note and three
/// items of conversation.
fn seed(session: &Path) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
    let item = |i| json!({"id": format!("item_{i}"), "created": now - 30.0, "expires_at": now + 604_800.0, "kind": "note", "text": "kept"});
    let state = json!({"version": 1, "revision": 120, "next_task_id": 2,
        "history": {"id": "8E2C1C7A-2D4B-4F43-9A51-3C1F5C1D2E10", "number": 3},
        "last_update_id": "upd:seed", "origin_event_id": null,
        "tasks": [{"id": 1, "state": "active", "title": "find the red ball", "created": now - 60.0}],
        "files": [{"id": "f1", "revision": 1, "owner_task_id": 1, "title": "where", "body": "behind the sofa"}],
        "items": [item(1), item(2), item(3)], "deferred_files": []});
    fs::create_dir_all(session.join("store")).unwrap();
    fs::write(session.join("store").join("state.json"), serde_json::to_vec(&state).unwrap()).unwrap();
    fs::write(session.join("session.json"), json!({"name": "t", "created": "2026-12-20T09:00:00Z", "runs": 1, "format": 1}).to_string())
        .unwrap();
}

#[test]
fn a_refused_history_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    seed(&tmp.path().join("t"));
    let refuses = Script { steps: vec![Step::SessionCreatedBeforeVideo, Step::RefuseHistory], accept_text: false };
    let accepts = Script { steps: vec![Step::SessionCreatedBeforeVideo], accept_text: true };
    let fake = FakeSkydive::start_sessions([refuses, accepts]);
    let store = tmp.path().to_str().unwrap();
    let endpoint = fake.endpoint();
    let out =
        run(&["--robot", "sim", "--owner-mic", "off", "--seconds", "12", "--store", store, "--session", "t", "--test-server", &endpoint]);
    let t = text(&out);
    assert!(out.status.success(), "{t}");
    assert!(t.contains("continuing \"t\": 1 runs"), "{t}");
    assert!(t.contains("the saved conversation was dropped; tasks and notes kept"), "{t}");
    assert_eq!(fake.offers(), 2, "the call started again once: {t}");
    let shown = ok(&run(&["sessions", "show", "t", "--store", store]));
    assert!(shown.contains("[active] find the red ball") && shown.contains("conversation: 0 saved items"), "{shown}");
    let mut log = String::new();
    fs::File::open(tmp.path().join("t").join("runs.jsonl")).unwrap().read_to_string(&mut log).unwrap();
    assert_eq!(log.lines().count(), 1, "{log}");
}

#[test]
fn a_new_session_whose_run_did_not_start_is_not_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    // `--robot portos` without `--endpoint` stops before anything is sent anywhere.
    for _ in 0..2 {
        let out = run(&["--robot", "portos", "--owner-mic", "off", "--store", store, "--session", "t", "--new"]);
        let t = text(&out);
        assert!(out.status.code() == Some(i32::from(skydive_roborock::exit::USAGE)) && t.contains("--endpoint"), "{t}");
        assert!(!t.contains("already exists"), "the failed run kept nothing: {t}");
        assert!(!tmp.path().join("t").exists(), "{t}");
    }
}

#[test]
fn an_unreadable_session_is_told_without_a_model_too() {
    let tmp = tempfile::tempdir().unwrap();
    let session = tmp.path().join("t");
    fs::create_dir_all(session.join("store")).unwrap();
    fs::write(session.join("store").join("state.json"), b"not json").unwrap();
    let t = ok(&sim_run(tmp.path(), &["--session", "t"]));
    assert!(t.contains("the saved session could not be read; it is kept aside and this run starts fresh"), "{t}");
}

#[test]
fn a_run_that_fails_after_the_session_opens_is_noted_as_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    // `--record` under a file cannot be made: the run fails once its session is open.
    let file = tmp.path().join("a-file");
    fs::write(&file, b"not a folder").unwrap();
    let record = file.join("rec");
    let store = tmp.path().join("store");
    let out = sim_run(&store, &["--session", "t", "--record", record.to_str().unwrap()]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(i32::from(skydive_roborock::exit::FAILURE)), "the run's own failure decides: {t}");
    assert!(t.contains("cannot create"), "{t}");
    let log = fs::read_to_string(store.join("t").join("runs.jsonl")).unwrap();
    let line: Value = serde_json::from_str(log.trim()).unwrap();
    assert_eq!((line["end_reason"].as_str(), line["moves"].as_u64()), (Some("error"), Some(0)), "{line}");
    assert_eq!(session_json(&store, "t")["runs"], 1);
}

/// A stop while the call is still connecting is the owner's stop, not a failed call: a model server
/// that takes the connection and never answers, and `--seconds` running out first.
#[test]
fn a_stop_before_the_call_opens_ends_well() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1/realtime", listener.local_addr().unwrap());
    // Held open, never read or answered, until the run has ended.
    let held = std::thread::spawn(move || listener.accept().map(|(conn, _)| conn).ok());
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().to_str().unwrap();
    let out = run(&["--robot", "sim", "--owner-mic", "off", "--seconds", "3", "--store", store, "--test-server", &endpoint]);
    let t = text(&out);
    assert!(out.status.success(), "a stop before the call opened ends well: {t}");
    assert!(t.contains("call ended (stopped before it opened"), "{t}");
    drop(held);
}
