//! The performance numbers (`perf` in `get-status`) on the real worker, fake input, synthetic frames
//! and loopback str0m: a scripted batch of a click, a key press and a scroll counts three actions and
//! one click, with no reaction (nothing changed on screen before them). The reaction itself comes
//! from the end-to-end engine's rows: a click after a change the engine saw has one, split into
//! the agent's part and ours.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;

use std::time::{Duration, Instant};

use portos_skydive_core::latency::CommandKind;
use portos_skydive_core::latency::e2e::Outcome;
use portos_skydive_session::latency::e2e::{Data, Engine};

use portos_skydive::worker::{Desktop, Session};
use portos_testkit::skydive::{FakeSkydive, Script, Step};
use serde_json::{Value, json};

struct Interactive;

impl Desktop for Interactive {
    fn interactive(&self) -> bool {
        true
    }
}

fn script() -> Script {
    Script {
        steps: vec![
            Step::SessionCreated,
            Step::AwaitClient { type_: "input.text.append".into(), timeout: call::LIMIT },
            Step::SendFresh(json!({"type":"computer.commands","event_id":"perf-batch-1","batch_seq":1,"updates":[
                {"op":"ready","command_id":"perf-click","command":{"type":"computer.click","button":"left"}},
                {"op":"ready","command_id":"perf-key","command":{"type":"computer.press","character":"x"}},
                {"op":"ready","command_id":"perf-scroll","command":{"type":"computer.scroll","dx":0,"dy":1440}}
            ]})),
        ],
        accept_text: false,
    }
}

fn wait_status(worker: &Session, what: &str, ready: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + call::LIMIT;
    loop {
        let status = worker.status().to_json();
        if ready(&status) {
            return status;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}; perf: {}; latency: {}", status["perf"], status["latency"]);
        std::thread::park_timeout(Duration::from_millis(2));
    }
}

#[test]
fn the_status_counts_scripted_commands() {
    let peer = FakeSkydive::start(script());
    let endpoint = peer.endpoint();
    let worker = Session::new(Box::new(move || Ok(call::deps(&endpoint).0)), Box::new(Interactive));
    worker.say("go".into()).unwrap();

    let status = wait_status(&worker, "three actions", |s| s["perf"]["actions"] == 3);
    let perf = &status["perf"];
    assert_eq!((&perf["clicks"], &perf["clicksPerMin"], &perf["actionsPerMin"]), (&json!(1), &json!(1), &json!(3)), "{perf}");
    assert_eq!(perf["reactionMs"], Value::Null, "nothing on screen preceded the first batch: {perf}");
    assert_eq!(perf["windows"], json!({"rateSeconds": 60, "reactionActions": 20}));
    assert!(perf["call"]["clicksPerSec"].as_f64().is_some_and(|v| v > 0.0), "{perf}");
    assert!(perf["call"]["clicksPerMin"].as_u64().is_some_and(|v| v > 0), "{perf}");
    assert!(perf["elapsedMs"].as_u64().is_some(), "{perf}");

    worker.end().unwrap();
    let after = worker.status().to_json();
    assert_eq!(after["perf"]["actions"], 3, "the last call's numbers stay readable");
    peer.shutdown();
    assert_eq!(portos_skydive::worker::unjoined_threads(), 0);
}

const MS: u64 = 1_000_000;

fn ready(e: &mut Engine, at: u64, id: u64, kind: CommandKind) {
    e.observe(at, Data::BatchReceived { turn: Some(1), batch: id, ready: true });
    e.observe(at, Data::CommandReady { turn: Some(1), batch: id, action: id, kind });
}

fn input(e: &mut Engine, at: u64, id: u64) {
    e.observe(at, Data::InputFirst { action: id, epoch: 0, region: 1 });
    e.observe(at, Data::InputLast { action: id, accepted: 1 });
    e.observe(at, Data::Result { action: id, outcome: Outcome::Succeeded });
}

fn frame(e: &mut Engine, at: u64, tiles: u64, marker: bool) {
    e.observe(at, Data::FrameSample { frame: at, epoch: 0, fresh: true, baseline: true, tiles, marker, masked: 0 });
}

#[test]
fn the_engine_times_the_reaction_from_the_change_it_saw_to_the_next_input() {
    let mut e = Engine::default();
    let perf = e.perf();
    e.observe(700 * MS, Data::TextSent { turn: 1 });
    frame(&mut e, 790 * MS, 0, false);
    ready(&mut e, 800 * MS, 1, CommandKind::Click);
    input(&mut e, 805 * MS, 1);
    frame(&mut e, 810 * MS, 0, false);
    frame(&mut e, 833 * MS, 1, true);
    e.evaluate(900 * MS, false);
    // The agent saw the change at 833 ms and sent its next click at 1200 ms; ours landed at 1215 ms.
    ready(&mut e, 1200 * MS, 2, CommandKind::Click);
    input(&mut e, 1215 * MS, 2);
    e.evaluate(1300 * MS, false);
    let snapshot = perf.snapshot().to_json();
    assert_eq!((&snapshot["clicks"], &snapshot["actions"]), (&json!(2), &json!(2)), "{snapshot}");
    assert_eq!(snapshot["reactionMs"], json!({"median": 382, "agent": 367, "us": 15, "samples": 1}), "{snapshot}");
    assert_eq!(snapshot["call"]["reactionMs"], json!({"mean": 382, "agent": 367, "us": 15, "samples": 1}), "{snapshot}");
}
