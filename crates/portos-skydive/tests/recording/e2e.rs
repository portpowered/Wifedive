use super::Recording;

#[test]
fn replay_e2e_latency() {
    let Some(dir) = std::env::var_os("PORTOS_SKYDIVE_REPLAY_DIR") else { return };
    let mut found = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if !path.join("index.jsonl").is_file() {
            continue;
        }
        let result = Recording::open(&path).unwrap().e2e_latency().unwrap();
        for (_, m) in result.actions {
            println!("{}", serde_json::json!(m));
        }
        println!(
            "legacy_estimate={} incomplete={} mismatches={} changed_frames={} {}",
            result.legacy_estimate,
            result.incomplete,
            result.mismatches,
            result.changed_frames,
            serde_json::json!(result.summary)
        );
        found += 1;
    }
    assert!(found > 0, "no recordings found");
}

use portos_skydive_core::latency::{
    CommandKind,
    e2e::{Reason, Source},
};
use portos_skydive_session::latency::e2e::{Data, Event};
use portos_testkit::TestHome;
use serde_json::{Value, json};

fn analyze(rows: &[Value]) -> portos_skydive_session::recording::e2e::Analysis {
    let home = TestHome::new();
    for name in ["mic.wav", "audio.opus", "screen.h264"] {
        std::fs::write(home.path().join(name), []).unwrap();
    }
    let index = rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
    std::fs::write(home.path().join("index.jsonl"), index).unwrap();
    Recording::open(home.path()).unwrap().e2e_latency().unwrap()
}

#[test]
fn legacy_typed_receipts_do_not_invent_input_from_results() {
    let a = analyze(&[
        json!({"seq":0,"dt_ns":700_000_000,"signal":"client_out","type":"input.text.append","data":{"source":"typed"}}),
        json!({"seq":1,"dt_ns":800_000_000,"signal":"client_in","type":"computer.commands",
            "data":{"updates":[{"op":"ready","command":{"type":"computer.scroll"}}]}}),
        json!({"seq":2,"dt_ns":805_000_000,"signal":"client_out","type":"computer.command.results","data":{}}),
    ]);
    let m = a.summary.last.unwrap();
    assert!(a.legacy_estimate && a.incomplete);
    assert_eq!((m.source, m.kind), (Source::Typed, CommandKind::Scroll));
    assert_eq!(m.reason, Some(Reason::InsufficientEvidence));
    assert_eq!(m.request_to_decision_us, Some(100_000));
    assert!(m.decision_to_input_us.is_none() && m.request_to_visible_us.is_none());
}

#[test]
fn partial_recording_recovers_only_observed_stages() {
    let row =
        |sequence, at_ns, data| json!({"seq":sequence,"dt_ns":sequence,"signal":"diagnostic","data":Event {version:1,sequence,at_ns,data}});
    let a = analyze(&[
        row(1, 0, Data::ClockOrigin { mono_ns: 0, rec_ns: 0, instant_mono_ns: 0, ns_per_second: 1_000_000_000 }),
        row(2, 700_000_000, Data::TextSent { turn: 1 }),
        row(4, 800_000_000, Data::CommandReady { turn: Some(1), batch: 1, action: 1, kind: CommandKind::Click }),
        row(5, 805_000_000, Data::InputFirst { action: 1, epoch: 0, region: 1 }),
    ]);
    assert!(a.incomplete && !a.legacy_estimate);
    let m = a.summary.last.unwrap();
    assert_eq!(m.request_to_decision_us, Some(100_000));
    assert_eq!(m.decision_to_input_us, Some(5000));
    assert!(m.request_to_visible_us.is_none());
    assert_eq!(a.mismatches, 1);
}
