//! G2: the real overlay lane and presenter, fed by the loopback server and using a fake surface.
#![allow(clippy::unwrap_used)]

use std::sync::atomic::Ordering;
use std::time::Instant;

use portos_skydive_session::edge::overlay::OverlayThread;
use portos_skydive_session::session::{Session, unjoined_threads};
use portos_testkit::skydive::{FakeSkydive, Script, Step};
use serde_json::{Value, json};

mod call;
mod overlay_fake;

fn ink(seq: u32, id: &str) -> Step {
    Step::SendFresh(json!({"type":"computer.commands","batch_seq":seq,"updates":[{
        "op":"ready","command_id":id,"command":{"type":"computer.ink","tool":"pen","color":"red","points":["30,40","55,47"]}
    }]}))
}

#[test]
fn ink_is_answered_at_hand_off_even_when_its_presentation_fails() {
    let await_result = || Step::AwaitClient { type_: "computer.command.results".into(), timeout: call::LIMIT };
    let fake = FakeSkydive::start(Script {
        steps: vec![Step::SessionCreated, ink(1, "first"), await_result(), ink(2, "second"), await_result()],
        accept_text: false,
    });
    let (mut deps, log) = call::deps(&fake.endpoint());
    let (window, dropped) = overlay_fake::Window::new(true);
    deps.overlay = Some(Box::new(OverlayThread::start_fake(overlay_fake::RECT, overlay_fake::maps(), window).unwrap()));
    let session = Session::start(deps).unwrap();

    let deadline = Instant::now() + call::LIMIT;
    while !fake.script_finished() {
        assert!(fake.script_error().is_none(), "no annotation result");
        assert!(Instant::now() < deadline, "annotation result deadline");
        std::thread::yield_now();
    }
    let received = fake.received();
    let mut results = received.iter().filter(|m| m["type"] == "computer.command.results").map(|m| &m["results"][0]);
    // As in the reference, a drawing succeeds once the overlay has it; that the first could not be
    // presented is measured, not answered.
    for id in ["first", "second"] {
        let r = results.next().unwrap();
        assert_eq!((r["command_id"].as_str(), r["status"].as_str(), &r["code"]), (Some(id), Some("succeeded"), &Value::Null));
    }
    assert!(results.next().is_none());
    let _ = session.stop();
    assert_eq!(log.input_events().len(), 0, "ink does not send desktop input");
    assert!(dropped.load(Ordering::Acquire));
    assert_eq!(unjoined_threads(), 0);
}
