//! G2 with synthetic video and the loopback fake server. This call has no desktop overlay.

#![allow(clippy::unwrap_used)]

use std::thread;
use std::time::Instant;

use portos_skydive_session::session::{Session, unjoined_threads};
use portos_testkit::skydive::{FakeSkydive, Script, Step};
use serde_json::json;

mod call;

#[test]
fn ink_without_an_overlay_returns_execution_failed() {
    let batch = json!({"type":"computer.commands","batch_seq":1,"updates":[{
        "op":"ready","command_id":"ink","command":{"type":"computer.ink","tool":"pen","points":["30,40","55,47"]}
    }]});
    let fake = FakeSkydive::start(Script {
        steps: vec![
            Step::SessionCreated,
            Step::SendFresh(batch),
            Step::AwaitClient { type_: "computer.command.results".into(), timeout: call::LIMIT },
        ],
        accept_text: false,
    });
    let (mut deps, log) = call::deps(&fake.endpoint());
    deps.overlay = None;
    let session = Session::start(deps).unwrap();
    let deadline = Instant::now() + call::LIMIT;
    while !fake.script_finished() {
        assert!(fake.script_error().is_none(), "fake server did not receive the result");
        assert!(Instant::now() < deadline, "no ink result received");
        thread::park_timeout(std::time::Duration::from_millis(2));
    }
    let results: Vec<_> = fake.received().into_iter().filter(|m| m["type"] == "computer.command.results").collect();
    assert_eq!(results.len(), 1);
    let result = &results[0]["results"][0];
    assert_eq!(result["status"], "failed");
    assert_eq!(result["code"], "execution_failed");
    let _ = session.stop();
    assert_eq!(log.input_events().len(), 0, "an annotation must send no desktop input");
    assert_eq!(unjoined_threads(), 0);
}
