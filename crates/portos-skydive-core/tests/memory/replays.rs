//! Memory acknowledgement replays against the recorded traces (private recordings: each test
//! skips with one line when the private goldens are absent).

use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::Revision;
use portos_skydive_core::input::InputKind;
use portos_skydive_core::sim::{Sent, Sim};
use portos_skydive_core::time::MonoTime;
use serde_json::{Value, json};

use super::{REV, ack_ids, acks, ms, sim_for};

/// The client trace of a private recording, its lines parsed; `None` when the private goldens are absent.
fn trace(path: &str) -> Option<Vec<Value>> {
    let text = super::private_goldens::read(&format!("{path}/client-trace.jsonl"))?;
    Some(text.lines().map(|l| serde_json::from_str(l).unwrap()).collect())
}

/// Undoes the trace normalizer for the lines a memory replay feeds: the message type, `tools` for
/// `tools_count`, and the `upsert_*` names the normalizer shortened.
fn denormalize(line: &Value) -> String {
    let ty = line["type"].as_str().unwrap();
    let mut msg = line["data"].clone();
    msg["type"] = json!(ty);
    if let Some(session) = msg.get_mut("session").and_then(Value::as_object_mut)
        && let Some(n) = session.remove("tools_count")
    {
        session.insert("tools".into(), Value::Array((0..n.as_u64().unwrap()).map(|_| json!({})).collect()));
    }
    if let Some(u) = msg.get_mut("update").and_then(Value::as_object_mut) {
        for k in ["tasks", "files", "items"] {
            if let Some(v) = u.remove(k) {
                u.insert(format!("upsert_{k}"), v);
            }
        }
    }
    msg.to_string()
}

/// Feeds a recording's `session.created`, `memory.update` and `memory.history.request` lines at
/// their times (t0 = the offer) and returns the sim when every one has been handled.
fn replay(path: &str, history: u64) -> Option<(Sim, Vec<Value>)> {
    let lines = trace(path)?;
    let mut s = sim_for(history, 1);
    let at = |l: &Value| dt(l["dt_ms"].as_f64().unwrap());
    let created = &lines[0];
    s.push(at(created).saturating_sub_ns(1_000_000), InputKind::DcOpen);
    let mut last = ms(1_000);
    for l in &lines {
        let ty = l["type"].as_str().unwrap_or_default();
        if l["signal"] == "client_in" && matches!(ty, "session.created" | "memory.update" | "memory.history.request") {
            last = at(l);
            s.push_text(last, &denormalize(l));
        }
    }
    s.run_until(last.saturating_add_ns(1_000_000_000));
    Some((s, lines))
}

/// The recording's `dt_ms` on the sim's clock (t0 = 1 000 ms).
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn dt(ms_f: f64) -> MonoTime {
    ms(1_000).saturating_add_ns((ms_f * 1e6).round() as u64)
}

fn golden_acks(lines: &[Value]) -> Vec<(Value, Value, Value)> {
    lines
        .iter()
        .filter(|l| l["signal"] == "client_out" && l["type"] == "memory.updated")
        .map(|l| (l["data"]["update_id"].clone(), l["data"]["outcome"].clone(), l["data"].get("revision").cloned().unwrap_or(Value::Null)))
        .collect()
}

#[test]
fn minimal_memory_updated_139_replay_acknowledges_upd_1_at_11145() {
    let Some((s, lines)) = replay("failure-modes/recordings/minimal-memory-updated-139", 139) else { return };
    // The recording's one `memory.updated` is a deliberately minimal probe (`update_id` and
    // `outcome` null), which the server refused as `invalid_event`. The update it answers is
    // `upd:1` at base 11144, so the correct acknowledgement is `upd:1`, committed, 11145.
    assert_eq!(golden_acks(&lines), [(Value::Null, Value::Null, Value::Null)]);
    let update = lines.iter().find(|l| l["type"] == "memory.update").unwrap();
    assert_eq!((&update["data"]["update"]["update_id"], &update["data"]["update"]["base_revision"]), (&json!("upd:1"), &json!(REV)));
    assert_eq!(ack_ids(s.sent()), [("upd:1".to_owned(), REV + 1)]);
    let (t, ..) = acks(s.sent())[0];
    assert!(t < dt(1_878.9), "acknowledged before the server's error came back in the recording");
    // At 11144 only the opening task and file lists exist. The first item belongs to 11145.
    let frames = s.sent().iter().filter(|(_, e)| matches!(e, Sent::Effect(Effect::WireHistory(_)))).count();
    assert_eq!(frames, 2, "the later item must not add a third page to the opening archive");
}

#[test]
fn real_server_2turn_140_replay_produces_the_golden_memory_updated_sequence() {
    let Some((s, lines)) = replay("multi-turn/recordings/real-server-2turn-140", 140) else { return };
    let want = golden_acks(&lines);
    assert_eq!(want.len(), 123);
    let got: Vec<(Value, Value, Value)> = ack_ids(s.sent()).into_iter().map(|(u, r)| (json!(u), json!("committed"), json!(r))).collect();
    assert_eq!(got, want);
    assert_eq!(s.store().unwrap().revisions().last(), Some(&Revision(REV + 123)));
}
