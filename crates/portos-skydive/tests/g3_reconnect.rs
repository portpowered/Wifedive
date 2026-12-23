//! M5. Only the ignored test may discover real credentials. Both paths use a
//! synthetic still, no audio or hooks, a fake input sink and an isolated store.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
mod g3;
#[path = "../../portos-skydive-core/tests/support/golden.rs"]
mod golden;
#[path = "g3/reconnect_probe.rs"]
mod reconnect_probe;
#[path = "g3/reconnect_trace.rs"]
mod reconnect_trace;
#[path = "../../portos-skydive-session/tests/support/mod.rs"]
mod support;

use std::path::Path;

use g3::{checks, norm, private_goldens};
use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::Revision;
use portos_skydive_core::sim::Sent;
use portos_skydive_core::wire::history::inflate_page;
use portos_testkit::skydive::{FAKE_SECRETS, FakeSkydive, Script, Step};
use reconnect_probe::{Mode, PROMPT, REUSE_BUDGET, Target, run};
use serde_json::{Value, json};

fn first_turn() -> Script {
    let mut script = Script::press_a();
    script.accept_text = true;
    // Force a durable but unrelated save before the press. Only the update
    // after the peer receives the result contains the completed submission.
    script.steps.retain(|step| !matches!(step, Step::Send(v) if v["update"]["base_revision"] == 1));
    let press = script.steps.iter().position(|step| matches!(step, Step::SendFresh(_))).unwrap();
    script.steps.insert(press, Step::AwaitClient { type_: "memory.updated".into(), timeout: call::LIMIT });
    script.steps.push(Step::SendForSubmission(json!({"type":"memory.update","event_id":"evt:turn","update":{
        "update_id":"upd:turn","base_revision":1,"next_task_id":2,"tasks":[{"id":1,"title":"private-title","state":"done"}],
        "delete_task_ids":[],"files":[],"delete_file_ids":[],
        "items":[{"id":"item:1","created":1,"ciphertext":"private-opaque-payload"}]
    }})));
    script
}

fn resumed() -> Script {
    let request = json!({"type":"memory.history.request","event_id":"evt:archive","origin_revision":2,
        "page_index":0,"stream":"gzip-binary-v1","extra":{"text":"private-server-text","sdp":"private-ice-password"}});
    Script { steps: vec![Step::SessionCreated, Step::Send(request), Step::AwaitHistory { inflate: inflate_page }], accept_text: false }
}

fn read(dir: &Path, mode: Mode, timing: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(dir.join(mode.name()).join("client-trace.jsonl")).unwrap();
    for secret in FAKE_SECRETS.into_iter().chain([PROMPT, "private-", "Bearer", "rtc_", "ciphertext"]) {
        assert!(!text.contains(secret) && !timing.contains(secret), "unscrubbed probe output");
    }
    text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

fn verify_offers(server: &FakeSkydive, mode: Mode) {
    assert_eq!(server.offers(), 2, "initial offer and one reconnect offer only");
    let first = server.offered_memory(0).unwrap();
    let next = server.offered_memory(1).unwrap();
    assert!(first.get("instant_connect").is_none() && first["history"]["resume"] == false);
    assert_eq!(next.get("instant_connect").and_then(Value::as_bool), (mode == Mode::Reuse).then_some(true));
    assert!(first["history"]["id"].is_string() && first["history"]["id"] == next["history"]["id"]);
    assert!(first["history"]["number"] == 1 && next["history"]["number"] == 1 && next["history"]["resume"] == true);
    assert_eq!(next["history"]["remaining_items"].as_u64(), Some(1));
    let snapshot = &next["state_snapshot"];
    assert!(first["state_snapshot"]["revision"] == 0 && snapshot["revision"] == 2);
    assert!(snapshot["next_task_id"] == 2 && snapshot["last_update_id"] == "upd:turn" && snapshot["tasks"][0]["title"] == "private-title");
    assert!(server.script_finished() && server.script_error().is_none(), "archive failed peer validation");
    assert!(server.seen().ice_up);
}

fn verify_trace(lines: &[Value], mode: Mode) {
    let event = |kind: &str| lines.iter().find(|l| l["type"] == kind).expect("missing probe event");
    let dropped = golden::dt(event("probe.dropped"));
    let commits: Vec<_> = lines.iter().filter(|l| l["type"] == "initial.committed").collect();
    assert_eq!(commits.len(), 2);
    assert!(commits[0]["data"]["revision"] == 1 && golden::dt(commits[0]) <= golden::dt(event("initial.press")));
    assert!(golden::dt(event("initial.results")) <= golden::dt(event("initial.done")));
    assert!(commits[1]["data"]["revision"] == 2 && commits[1]["data"]["update_id"] == event("initial.done")["data"]["update_id"]);
    assert!(golden::dt(commits[1]) <= dropped);
    let offers: Vec<_> = lines.iter().filter(|l| l["type"] == "probe.offer").collect();
    assert_eq!(offers.len(), 2);
    assert!(offers.iter().all(|o| o["data"]["history"]["id"] == "hist:1"));
    let created = &event("session.created")["data"]["session"];
    assert!(created["id"] == "<session>" && created["history"]["id"] == "hist:1");
    let result = &event("probe.result")["data"];
    assert_eq!(event("probe.echo")["data"]["same_history_id"].as_bool(), Some(true));
    assert!(result["accepted"] == true && result["history_frames"] == 3 && result["within_budget"] == true);
    match mode {
        Mode::Resume => {
            assert!(golden::dt(offers[1]) - dropped >= 3999.9);
            assert!(!lines.iter().any(|l| l["type"] == "probe.reserved" || l["type"] == "probe.reuse"));
        }
        Mode::Reuse => {
            let cached = golden::dt(event("probe.reserved"));
            let reuse = golden::dt(event("probe.reuse"));
            assert!(cached >= golden::dt(offers[1]) && reuse >= cached && reuse - dropped >= 3999.9);
            let age = event("probe.reuse")["data"]["cached_ms"].as_f64().unwrap();
            assert!(age < 5000.0 && (reuse - cached - age).abs() < 1.11, "rounded trace times must agree with cache age");
            assert_eq!(result["dc_budget_ms"].as_u64(), Some(5000));
            assert!(result["answer_to_dc_ms"].as_f64().unwrap() <= REUSE_BUDGET.as_secs_f64() * 1000.0);
        }
    }
}

fn replay(lines: Vec<Value>, mode: Mode) {
    let recording = golden::Recording {
        scenario: "reconnect".into(),
        id: mode.name().into(),
        lines,
        checks: vec![],
        metrics: json!({}),
        server: vec![],
    };
    let run = golden::run(&recording, golden::Opts::CORE);
    let sent = run.replay.sim.sent();
    assert!(sent.iter().any(|(_, s)| matches!(s, Sent::Effect(Effect::StoreSession))));
    assert!(sent.iter().any(|(_, s)| matches!(s, Sent::Effect(Effect::Snapshot { origin_revision: Revision(2), page: 0, legacy: false }))));
}

#[test]
fn resume_and_reservation_reuse_after_a_real_socket_drop() {
    let dir = tempfile::tempdir().unwrap();
    for mode in [Mode::Resume, Mode::Reuse] {
        let server = FakeSkydive::start_sessions([first_turn(), resumed()]);
        let timing = run(&Target::Loopback(&server), mode, dir.path());
        verify_offers(&server, mode);
        let lines = read(dir.path(), mode, &timing);
        verify_trace(&lines, mode);
        replay(lines, mode);
    }
}

#[test]
fn a_refused_resume_is_recorded_without_a_retry() {
    let dir = tempfile::tempdir().unwrap();
    let server = FakeSkydive::start(first_turn());
    let timing = run(&Target::Loopback(&server), Mode::Resume, dir.path());
    assert_eq!(server.offers(), 2);
    let lines = read(dir.path(), Mode::Resume, &timing);
    let result = &lines.last().unwrap()["data"];
    assert!(result["accepted"] == false && result["reason"] == "OFFER_REJECTED" && result["http_status"] == 409);
}

#[cfg(windows)]
#[test]
#[ignore = "owner only: real Skydive sessions with the Codex sign-in"]
fn live_g3_reconnect() {
    if std::env::var("PORTOS_SKYDIVE_LIVE").as_deref() != Ok("1") {
        return;
    }
    let target = Target::Live(std::sync::Arc::new(portos_skydive_transport::AuthFile::discover().unwrap()));
    let dir = std::path::PathBuf::from(std::env::var_os("PORTOS_SKYDIVE_PROBE_DIR").expect("choose a new output directory"));
    std::fs::create_dir(&dir).unwrap();
    for mode in [Mode::Resume, Mode::Reuse] {
        println!("{}", run(&target, mode, &dir));
    }
}
