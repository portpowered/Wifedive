//! A crash, as the runner leaves it for people. On its own: a panic hook is the whole process's.

#![allow(clippy::unwrap_used, clippy::panic)]

use droid_runner::log::{Log, LogFormat};

#[test]
fn a_crash_is_in_the_log_with_its_place_in_the_code_and_no_secret() {
    let log = Log::new(LogFormat::Json, Box::new(std::io::sink()));
    log.redact("SECRET-TOKEN");
    log.keep();
    let hook = log.clone();
    std::panic::set_hook(Box::new(move |info| hook.panicked(info)));
    let crash = std::thread::Builder::new().name("crasher".into()).spawn(|| panic!("no {} here", "SECRET-TOKEN")).unwrap();
    assert!(crash.join().is_err());
    let _ = std::panic::take_hook();
    let line: serde_json::Value = serde_json::from_slice(&log.take_kept()).unwrap();
    assert_eq!((line["level"].as_str(), line["event"].as_str()), (Some("error"), Some("panic")));
    assert_eq!((line["msg"].as_str(), line["thread"].as_str()), (Some("no [redacted] here"), Some("crasher")));
    assert!(line["place"].as_str().unwrap().contains("panic.rs:"), "{line}");
}
