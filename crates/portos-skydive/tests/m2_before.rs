//! G2 with an older stamp, offline: the M2 driver (`worker::Session`, synthetic video, `FakeSink`)
//! against the fake server sending the `press "a"` batch stamped with a frame from before the
//! client's text (`Script::press_a_stamped_before_text`). The frame's mark came after the session
//! opened, so the command is fresh: one `succeeded` result and the sink types `a`. One test in this
//! binary: the thread count is the process's.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use portos_skydive::worker::{self, Desktop, Session};
use portos_skydive_input::fake::SinkEvent;
use portos_skydive_input::sink::KeyPhase;
use portos_testkit::skydive::{FakeSkydive, Script};
use serde_json::{Value, json};

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
use call::LIMIT;

/// A poll interval inside a deadline loop.
const POLL: Duration = Duration::from_millis(2);

struct Interactive;

impl Desktop for Interactive {
    fn interactive(&self) -> bool {
        true
    }
}

fn wait_until(what: &str, fake: &FakeSkydive, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert_eq!(fake.script_error(), None);
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(POLL);
    }
}

#[test]
fn a_command_stamped_before_the_clients_text_is_still_fresh() {
    let fake = FakeSkydive::start(Script::press_a_stamped_before_text());
    let (deps, log) = call::deps(&fake.endpoint());
    let deps = Mutex::new(Some(deps));
    let session = Session::new(Box::new(move || Ok(deps.lock().unwrap().take().expect("one call"))), Box::new(Interactive));

    session.start().unwrap();
    // A frame newer than the one the session opened on, before the text: the batch is stamped
    // with the newest frame as the text arrives, so with one of these.
    wait_until("a frame after session.created", &fake, || {
        let seen = fake.seen();
        seen.created_sent && seen.newest_stime > seen.created_stime
    });
    let before_text = fake.seen().newest_stime.unwrap();
    session.say("press the letter a".into()).unwrap();
    wait_until("the script to finish", &fake, || fake.script_finished());
    let report = session.end().expect("a call was running");
    drop(session);
    assert_eq!(worker::unjoined_threads(), 0, "every thread of the call was joined");

    let seen = fake.seen();
    assert_eq!(seen.stamped.len(), 1, "{:?}", seen.stamped);
    let stamp = seen.stamped[0];
    assert!(stamp >= before_text && seen.created_stime.is_some_and(|c| stamp > c), "stamp {stamp}, {:?}", seen.created_stime);
    let received = fake.received();
    let results: Vec<&Value> = received.iter().filter(|m| m["type"] == "computer.command.results").collect();
    assert_eq!(results.len(), 1, "one result for the one command");
    let r = &results[0]["results"];
    assert_eq!((&r[0]["command_id"], &r[0]["status"]), (&json!("cmd_press_a"), &json!("succeeded")), "{r}");
    assert_eq!(report.transport.results_succeeded, 1);
    assert_eq!(log.input_events(), [SinkEvent::Char('a', KeyPhase::Tap)]);
}
