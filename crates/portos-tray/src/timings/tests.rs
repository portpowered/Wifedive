#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::cell::RefCell;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use super::{ANSWER, Cache, Command, IN_PROGRESS, PAGE, find, list};
use crate::portos::{Output, Portos};

/// Answers `wifedive timeline` with `answer` and exit `code`, writes the page `--out` names, and
/// records every run.
struct Timeline(RefCell<Vec<Vec<String>>>, i32, Value);

impl Portos for Timeline {
    fn run(&self, args: &[&str]) -> std::io::Result<Output> {
        self.0.borrow_mut().push(args.iter().map(|a| (*a).to_owned()).collect());
        if self.1 != 0 {
            // What portos prints people, then the JSON line: the page gets neither's words.
            let stderr = "error: cannot read C:/Users/someone/recordings/x/index.jsonl: denied\n\
                          {\"error\":{\"type\":\"INTERNAL\",\"reason\":\"WIFEDIVE_RECORDING_UNREADABLE\",\"message\":\"cannot read C:/Users/someone\"},\"exit\":1}\n";
            return Ok(Output { code: self.1, stdout: String::new(), stderr: stderr.into() });
        }
        let out = args.iter().position(|a| *a == "--out").and_then(|i| args.get(i + 1)).expect("--out");
        std::fs::write(out, "<!doctype html>")?;
        Ok(Output { code: 0, stdout: self.2.to_string(), stderr: String::new() })
    }
    fn start_daemon(&self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Never exits in time.
struct Hung;

impl Portos for Hung {
    fn run(&self, _: &[&str]) -> std::io::Result<Output> {
        Err(std::io::ErrorKind::TimedOut.into())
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
}

#[test]
fn timings_come_from_the_cli_once_per_version_of_a_recording_without_its_path() {
    let temp = tempfile::tempdir().unwrap();
    let (dir, root) = (temp.path().join("recordings"), temp.path().join("cache"));
    let name = "001797568942.346940300Z";
    recording(&dir, name, Some(true));
    let portos = Timeline(RefCell::new(vec![]), 0, answer());
    let cache = Cache::new(root.clone());
    let r = &list(&dir, SystemTime::now())[0];
    let call = cache.call(&portos, &dir, r);
    let path = dir.join(name).to_string_lossy().into_owned();
    let out = root.join(name).join(PAGE).to_string_lossy().into_owned();
    let run: Vec<String> = ["--json", "wifedive", "timeline", &path, "--out", &out].map(str::to_owned).to_vec();
    assert_eq!(portos.0.borrow().as_slice(), [run], "the page goes to the tray's cache, not beside the recording");
    assert_eq!(std::fs::read_dir(dir.join(name)).unwrap().count(), 2, "nothing written in the recording");
    assert_eq!(call["status"], "ready");
    assert_eq!(call["name"], name);
    assert_eq!(call["timeline"]["duration_ms"], 1234.5);
    assert!(call["timeline"].get("path").is_none(), "{call}");
    assert_eq!(cache.call(&portos, &dir, r), call);
    assert_eq!(portos.0.borrow().len(), 1, "cached");
    assert_eq!(cache.page(&dir, name, SystemTime::now()), Some(root.join(name).join(PAGE)));
    assert_eq!(cache.page(&dir, "../recordings", SystemTime::now()), None);
    // A restart: worked out from the cache folder, not run again.
    let restarted = Cache::new(root.clone());
    assert_eq!(restarted.call(&portos, &dir, r), call);
    assert_eq!(portos.0.borrow().len(), 1, "kept on disk");
    // The rows changed (a recording finished, or was cut short and is read again): worked out again.
    std::fs::write(dir.join(name).join("index.jsonl"), "{}\n{}\n").unwrap();
    let r = &list(&dir, SystemTime::now())[0];
    assert_eq!((cache.cached(r), restarted.cached(r)), (None, None));
    assert_eq!(restarted.page(&dir, name, SystemTime::now()), None, "the page is for the old rows");
    restarted.call(&portos, &dir, r);
    assert_eq!(portos.0.borrow().len(), 2);
}

#[test]
fn a_deleted_recordings_cache_goes_and_delete_my_data_takes_it_all() {
    let temp = tempfile::tempdir().unwrap();
    let (dir, root) = (temp.path().join("recordings"), temp.path().join("cache"));
    recording(&dir, "001797568942.346940300Z", Some(true));
    recording(&dir, "001797600000.000000000Z", Some(true));
    let portos = Timeline(RefCell::new(vec![]), 0, answer());
    let cache = Cache::new(root.clone());
    let later = SystemTime::now() + IN_PROGRESS + Duration::from_secs(1);
    for r in &list(&dir, later) {
        cache.call(&portos, &dir, r);
    }
    assert!(root.join("001797600000.000000000Z").join(ANSWER).is_file());
    std::fs::remove_dir_all(dir.join("001797600000.000000000Z")).unwrap();
    let left = list(&dir, later);
    cache.prune(&left);
    let kept: Vec<String> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert_eq!(kept, ["001797568942.346940300Z"]);
    // The recording being worked out is left alone, even if this list missed it.
    *cache.working.lock().unwrap() = Some("001797568942.346940300Z".into());
    cache.prune(&[]);
    assert!(root.join("001797568942.346940300Z").is_dir());
    *cache.working.lock().unwrap() = None;
    cache.forget();
    assert!(!root.exists());
    assert_eq!(cache.cached(&left[0]), None);
    // A pass still going after Delete my data makes no folder for a recording that is gone.
    std::fs::remove_dir_all(dir.join("001797568942.346940300Z")).unwrap();
    let runs = portos.0.borrow().len();
    assert_eq!(cache.call(&portos, &dir, &left[0])["error"]["reason"], "RECORDING_GONE");
    assert_eq!((root.exists(), portos.0.borrow().len()), (false, runs), "no folder, no run");
}

#[test]
fn a_recording_still_being_written_is_not_read_and_a_failure_is_said_and_not_kept() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    recording(dir, "001797693826.000000000Z", Some(false));
    let portos = Timeline(RefCell::new(vec![]), 0, answer());
    let cache = Cache::new(temp.path().join("cache"));
    let r = &list(dir, SystemTime::now())[0];
    assert_eq!(cache.call(&portos, dir, r), json!({"name": "001797693826.000000000Z", "status": "in_progress"}));
    assert_eq!(portos.0.borrow().len(), 0);
    let failing = Timeline(RefCell::new(vec![]), 1, Value::Null);
    let r = &list(dir, SystemTime::now() + IN_PROGRESS + Duration::from_secs(1))[0];
    let call = cache.call(&failing, dir, r);
    assert_eq!(call["status"], "failed");
    assert_eq!(
        call["error"],
        json!({"reason": "WIFEDIVE_RECORDING_UNREADABLE", "message": "This recording can’t be read: its rows are missing or damaged."}),
        "its reason and a fixed message: never portos's words, which name paths"
    );
    cache.call(&failing, dir, r);
    assert_eq!(failing.0.borrow().len(), 2, "a failure is tried again");
    assert_eq!(cache.call(&Hung, dir, r)["error"]["reason"], "TIMELINE_TIMED_OUT");
}

#[test]
fn the_page_asks_to_load_select_or_open_by_name() {
    assert_eq!(Command::parse("load"), Some(Command::Load));
    assert_eq!(Command::parse(r#"{"cmd":"select","name":"0017.5Z"}"#), Some(Command::Select("0017.5Z".into())));
    assert_eq!(Command::parse(r#"{"cmd":"open","name":"0017.5Z"}"#), Some(Command::Open("0017.5Z".into())));
    assert_eq!(Command::parse(r#"{"cmd":"open","path":"C:/x"}"#), None);
    assert_eq!(Command::parse(r#"{"cmd":"delete","name":"0017.5Z"}"#), None);
}
