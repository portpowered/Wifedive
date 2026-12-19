#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::cell::RefCell;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use super::{Cache, Command, IN_PROGRESS, PAGE, find, list, page};
use crate::portos::{Output, Portos};

/// Answers `wifedive timeline` with `answer` and exit `code`, and records every run.
struct Timeline(RefCell<Vec<Vec<String>>>, i32, Value);

impl Portos for Timeline {
    fn run(&self, args: &[&str]) -> std::io::Result<Output> {
        self.0.borrow_mut().push(args.iter().map(|a| (*a).to_owned()).collect());
        let stderr = if self.1 == 0 { String::new() } else { "error: cannot read index.jsonl".into() };
        Ok(Output { code: self.1, stdout: self.2.to_string(), stderr })
    }
    fn start_daemon(&self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A recording folder with rows, and a microphone file whose header is finished or not.
fn recording(dir: &Path, name: &str, finished: Option<bool>) {
    let r = dir.join(name);
    std::fs::create_dir_all(&r).unwrap();
    std::fs::write(r.join("index.jsonl"), "{}\n").unwrap();
    if let Some(finished) = finished {
        let mut header = vec![0u8; 44];
        header[..4].copy_from_slice(b"RIFF");
        if finished {
            header[40] = 2;
        }
        std::fs::write(r.join("mic.wav"), header).unwrap();
    }
}

fn answer() -> Value {
    json!({"path": "C:/somewhere/timeline.html", "actions": 3, "duration_ms": 1234.5, "build": null, "breakdowns": {"owner": [], "client": []}})
}

#[test]
fn recordings_are_listed_newest_first_and_one_still_being_written_is_marked() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    recording(dir, "001797568942.346940300Z", Some(true));
    recording(dir, "001797693826.000000000Z", Some(false));
    recording(dir, "001797600000.000000000Z", None);
    std::fs::create_dir_all(dir.join("001797700000.000000000Z")).unwrap(); // no rows: not a recording
    let now = SystemTime::now();
    let names: Vec<(String, bool)> = list(dir, now).into_iter().map(|r| (r.name, r.in_progress)).collect();
    assert_eq!(
        names,
        [
            ("001797693826.000000000Z".to_owned(), true),
            ("001797600000.000000000Z".to_owned(), true),
            ("001797568942.346940300Z".to_owned(), false)
        ],
        "unfinished audio (or none) and fresh rows: still being written"
    );
    let later = now + IN_PROGRESS + Duration::from_secs(1);
    assert!(list(dir, later).iter().all(|r| !r.in_progress), "rows untouched for 30 s: the call was cut short, not running");
    let first = &list(dir, later)[0];
    assert_eq!(first.state(), json!({"name": "001797693826.000000000Z", "start_unix": 1_797_693_826.0, "in_progress": false}));
    assert_eq!(list(&dir.join("missing"), now), Vec::new());
}

#[test]
fn the_page_names_a_recording_never_a_path() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("recordings");
    recording(&dir, "001797568942.346940300Z", Some(true));
    recording(temp.path(), "elsewhere", Some(true));
    let now = SystemTime::now();
    assert!(find(&dir, "001797568942.346940300Z", now).is_some());
    for name in ["../elsewhere", "..", "", "C:/Windows", "001797568942.346940300Z/../../elsewhere"] {
        assert!(find(&dir, name, now).is_none(), "{name}");
    }
    assert_eq!(page(&dir, "001797568942.346940300Z", now), None, "no timeline page written yet");
    std::fs::write(dir.join("001797568942.346940300Z").join(PAGE), "<!doctype html>").unwrap();
    assert_eq!(page(&dir, "001797568942.346940300Z", now), Some(dir.join("001797568942.346940300Z").join(PAGE)));
    assert_eq!(page(&dir, "../elsewhere", now), None);
}

#[test]
fn timings_come_from_the_cli_once_per_version_of_a_recording_without_its_path() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    recording(dir, "001797568942.346940300Z", Some(true));
    let portos = Timeline(RefCell::new(vec![]), 0, answer());
    let cache = Cache::default();
    let r = &list(dir, SystemTime::now())[0];
    let call = cache.call(&portos, dir, r);
    let path = dir.join("001797568942.346940300Z").to_string_lossy().into_owned();
    assert_eq!(portos.0.borrow().as_slice(), [vec!["--json".to_owned(), "wifedive".into(), "timeline".into(), path]]);
    assert_eq!(call["status"], "ready");
    assert_eq!(call["name"], "001797568942.346940300Z");
    assert_eq!(call["timeline"]["duration_ms"], 1234.5);
    assert!(call["timeline"].get("path").is_none(), "{call}");
    assert_eq!(cache.call(&portos, dir, r), call);
    assert_eq!(portos.0.borrow().len(), 1, "cached");
    // The rows changed (a recording finished, or was cut short and is read again): worked out again.
    std::fs::write(dir.join("001797568942.346940300Z").join("index.jsonl"), "{}\n{}\n").unwrap();
    let r = &list(dir, SystemTime::now())[0];
    assert_eq!(cache.cached(r), None);
    cache.call(&portos, dir, r);
    assert_eq!(portos.0.borrow().len(), 2);
}

#[test]
fn a_recording_still_being_written_is_not_read_and_a_failure_is_said_and_not_kept() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    recording(dir, "001797693826.000000000Z", Some(false));
    let portos = Timeline(RefCell::new(vec![]), 0, answer());
    let cache = Cache::default();
    let r = &list(dir, SystemTime::now())[0];
    assert_eq!(cache.call(&portos, dir, r), json!({"name": "001797693826.000000000Z", "status": "in_progress"}));
    assert_eq!(portos.0.borrow().len(), 0);
    let failing = Timeline(RefCell::new(vec![]), 3, Value::Null);
    let r = &list(dir, SystemTime::now() + IN_PROGRESS + Duration::from_secs(1))[0];
    let call = cache.call(&failing, dir, r);
    assert_eq!(call["status"], "failed");
    assert_eq!(call["error"], json!({"reason": "TIMELINE_FAILED", "message": "cannot read index.jsonl"}));
    cache.call(&failing, dir, r);
    assert_eq!(failing.0.borrow().len(), 2, "a failure is tried again");
}

#[test]
fn the_page_asks_to_load_select_or_open_by_name() {
    assert_eq!(Command::parse("load"), Some(Command::Load));
    assert_eq!(Command::parse(r#"{"cmd":"select","name":"0017.5Z"}"#), Some(Command::Select("0017.5Z".into())));
    assert_eq!(Command::parse(r#"{"cmd":"open","name":"0017.5Z"}"#), Some(Command::Open("0017.5Z".into())));
    assert_eq!(Command::parse(r#"{"cmd":"open","path":"C:/x"}"#), None);
    assert_eq!(Command::parse(r#"{"cmd":"delete","name":"0017.5Z"}"#), None);
}
