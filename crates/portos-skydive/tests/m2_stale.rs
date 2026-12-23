//! G2's stale path, offline: the M2 driver (`worker::Session`, synthetic video, `FakeSink`) against
//! the fake server sending the `press "a"` batch with no capture time (`Script::press_a_unstamped`).
//! No timestamp is never fresh: the command is refused `stale_context`, one result for it, and the
//! sink presses nothing. One test in this binary: the thread count is the process's.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use portos_skydive::worker::{self, Desktop, Session};
use portos_testkit::skydive::{FakeSkydive, Script};
use serde_json::{Value, json};

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
use call::LIMIT;

struct Interactive;

impl Desktop for Interactive {
    fn interactive(&self) -> bool {
        true
    }
}

#[test]
fn an_unstamped_command_is_refused_stale_and_presses_nothing() {
    let fake = FakeSkydive::start(Script::press_a_unstamped());
    let (deps, log) = call::deps(&fake.endpoint());
    let deps = Mutex::new(Some(deps));
    let session = Session::new(Box::new(move || Ok(deps.lock().unwrap().take().expect("one call"))), Box::new(Interactive));

    session.say("press the letter a".into()).unwrap();
    let deadline = Instant::now() + LIMIT;
    while !fake.script_finished() {
        assert_eq!(fake.script_error(), None);
        assert!(Instant::now() < deadline, "timed out waiting for the script to finish");
        thread::sleep(Duration::from_millis(2)); // a poll interval inside a deadline loop
    }
    let report = session.end().expect("a call was running");
    drop(session);
    assert_eq!(worker::unjoined_threads(), 0, "every thread of the call was joined");

    let received = fake.received();
    let results: Vec<&Value> = received.iter().filter(|m| m["type"] == "computer.command.results").collect();
    assert_eq!(results.len(), 1, "one result for the one command");
    let r = &results[0]["results"];
    assert_eq!(r.as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!((&r[0]["command_id"], &r[0]["code"]), (&json!("cmd_press_a"), &json!("stale_context")), "{r}");
    assert_ne!(r[0]["status"], "succeeded", "{r}");
    assert_eq!(report.transport.results_succeeded, 0);
    assert!(log.input_events().is_empty(), "the sink pressed nothing: {:?}", log.input_events());
}
