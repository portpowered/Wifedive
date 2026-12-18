//! Our side of a replay as a trace in the recorder's shape, for the manifest checks.
//!
//! * `client_in`: the lines fed, at their recorded times (ids mapped to ours, R6).
//! * `client_out`: every `Wire` message the core sent, normalised like the recorder
//!   (`norm::normalize_out`), at its tick.
//! * `client_log` / `client_meta`: the reference client's own log has no wire form, so the lines
//!   the checks read are derived from what our core did. Each derivation (D1-D7) is a ruling in the
//!   Task 7 report:
//!   - D1 `input_accepted_matched`: Text input matched a receipt to a pending submission
//!     (`Note::TextAccepted`).
//!   - D2 `command_skipped`: a result we sent with status `skipped`.
//!   - D3 `memory_history_replayed_binary`: the last binary history frame answering a request;
//!     also `_dynamic` when the pages carry updates acknowledged in this session (our history is
//!     always built from the store).
//!   - D4 `inspect_pending` (our `InspectCapture`), `inspect_frame` (the capture sent the IDR),
//!     `inspect_started_highres_ok` / `_no_highres` (an `inspect.started` fed after / before our
//!     IDR left), `inspect_succeeded` / `inspect_timeout` (our inspect results).
//!   - D5 `send_suppressed_after_close`: something not sent because the session had closed
//!     (`Note::Suppressed`).
//!   - D6 `bad_batch_seq`: the session closing `protocol_error` in the tick a batch was applied.
//!   - D7 `client_meta done`: the session's end state after the replay.
#![allow(dead_code, unreachable_pub)]

use portos_skydive_core::effects::Effect;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::sim::capture::INSPECT_NS;
use portos_skydive_core::sim::{Note, Sent};
use portos_skydive_core::time::MonoTime;
use serde_json::{Map, Value, json};

use crate::golden::{Run, dt, dt_of};
use crate::norm::normalize_out;

/// Where a line sorts among lines at the same time: inputs first.
fn rank(signal: &str) -> u8 {
    u8::from(signal != "client_in")
}

fn line(t: MonoTime, signal: &str, key: &str, name: &str, data: Value) -> (f64, Value) {
    (dt_of(t), json!({"dt_ms": dt_of(t), "signal": signal, key: name, "data": data}))
}

/// Our wire messages, parsed and normalised, with their tick.
pub fn outs(run: &Run) -> Vec<(MonoTime, Value)> {
    run.replay
        .sim
        .sent()
        .iter()
        .filter_map(|(t, s)| match s {
            Sent::Wire { text, .. } => {
                let mut v: Value = serde_json::from_str(text).unwrap();
                normalize_out(&mut v);
                Some((*t, v))
            }
            Sent::Body { .. } | Sent::Effect(_) => None,
        })
        .collect()
}

/// The full trace, sorted by time with inputs first at equal times.
pub fn trace(run: &Run) -> Vec<Value> {
    let mut all: Vec<(f64, Value)> = run.fed.iter().map(|l| (dt(l), l.clone())).collect();
    let outs = outs(run);
    for (t, v) in &outs {
        let mut data: Map<String, Value> = v.as_object().unwrap().clone();
        let ty = data.remove("type").unwrap();
        all.push((dt_of(*t), json!({"dt_ms": dt_of(*t), "signal": "client_out", "type": ty, "data": data})));
    }
    all.extend(derived(run, &outs));
    all.sort_by(|a, b| a.0.total_cmp(&b.0).then(rank(a.1["signal"].as_str().unwrap()).cmp(&rank(b.1["signal"].as_str().unwrap()))));
    all.into_iter().map(|(_, v)| v).collect()
}

fn derived(run: &Run, outs: &[(MonoTime, Value)]) -> Vec<(f64, Value)> {
    let mut v = Vec::new();
    notes(run, &mut v);
    results(run, outs, &mut v);
    history(run, outs, &mut v);
    inspect(run, &mut v);
    let s = run.replay.sim.schedule();
    let end = run.replay.sim.clock.last().unwrap_or(run.replay.origin());
    let reason = s.close_reason().map(close_reason);
    v.push(line(end, "client_meta", "kind", "done", json!({"closed": s.phase() == Phase::Closed, "close_reason": reason})));
    v
}

pub fn close_reason(r: CloseReason) -> String {
    match r {
        CloseReason::UserStop => "client_closed".to_owned(),
        CloseReason::Hangup => "hangup".to_owned(),
        CloseReason::ProtocolError => "protocol_error".to_owned(),
        CloseReason::ClientOverloaded(_) => "CLIENT_OVERLOADED".to_owned(),
        CloseReason::StoreUnreadable => "SKYDIVE_STORE_UNREADABLE".to_owned(),
        CloseReason::ConnectionLost | CloseReason::TransportOverflow(_) | CloseReason::HandshakeTimeout(_) => {
            "SKYDIVE_CONNECTION_LOST".to_owned()
        }
        CloseReason::Server(r) => r.map_or_else(|| "server".to_owned(), |r| r.as_str().to_owned()),
    }
}

/// D1, D5, D6.
fn notes(run: &Run, v: &mut Vec<(f64, Value)>) {
    let tick = run.tick_ns;
    for (t, n) in run.replay.notes() {
        match n {
            Note::TextAccepted => v.push(line(*t, "client_log", "kind", "input_accepted_matched", json!({}))),
            Note::Suppressed => v.push(line(*t, "client_log", "kind", "send_suppressed_after_close", json!({}))),
            Note::Closing(Some(CloseReason::ProtocolError)) => {
                let batch = run.batches.iter().any(|b| *b <= *t && t.saturating_since(*b) < tick);
                if batch {
                    v.push(line(*t, "client_log", "kind", "bad_batch_seq", json!({})));
                }
            }
            Note::Closing(_) => {}
        }
    }
}

/// D2 and the inspect results of D4.
fn results(run: &Run, outs: &[(MonoTime, Value)], v: &mut Vec<(f64, Value)>) {
    let inspects: Vec<String> = run
        .fed
        .iter()
        .flat_map(|l| l["data"]["updates"].as_array().cloned().unwrap_or_default())
        .filter(|u| u["op"] == "ready" && u["command"]["type"] == "computer.inspect")
        .filter_map(|u| u["command_id"].as_str().map(str::to_owned))
        .collect();
    for (t, o) in outs.iter().filter(|(_, o)| o["type"] == "computer.command.results") {
        for r in o["results"].as_array().into_iter().flatten() {
            let id = r["command_id"].as_str().unwrap_or_default();
            if r["status"] == "skipped" {
                v.push(line(*t, "client_log", "kind", "command_skipped", json!({"id": id, "code": r["code"]})));
            }
            if inspects.iter().any(|i| i == id) {
                match (r["status"].as_str(), r["code"].as_str()) {
                    (Some("succeeded"), _) => v.push(line(*t, "client_log", "kind", "inspect_succeeded", json!({"id": id}))),
                    (_, Some("inspection_timeout")) => v.push(line(*t, "client_log", "kind", "inspect_timeout", json!({"id": id}))),
                    _ => {}
                }
            }
        }
    }
}

/// D3.
fn history(run: &Run, outs: &[(MonoTime, Value)], v: &mut Vec<(f64, Value)>) {
    let sent = run.replay.sim.sent();
    for (i, (at, req)) in run.history_requests.iter().enumerate() {
        let until = run.history_requests.get(i + 1).map(|(t, _)| *t);
        let frames: Vec<MonoTime> = sent
            .iter()
            .filter(|(t, s)| matches!(s, Sent::Effect(Effect::WireHistory(_))) && *t >= *at && until.is_none_or(|u| *t < u))
            .map(|(t, _)| *t)
            .collect();
        let Some(last) = frames.last() else { continue };
        let updates = outs.iter().filter(|(t, o)| *t < *at && o["type"] == "memory.updated" && o["outcome"] == "committed").count();
        let data = json!({"frames": frames.len(), "origin_revision": req["origin_revision"], "memory_updates": updates});
        v.push(line(*last, "client_log", "kind", "memory_history_replayed_binary", data.clone()));
        if updates > 0 {
            v.push(line(*last, "client_log", "kind", "memory_history_replayed_binary_dynamic", data));
        }
    }
}

/// D4 (but the results).
fn inspect(run: &Run, v: &mut Vec<(f64, Value)>) {
    let sends = run.replay.sim.capture.is_some_and(|c| c.sends_inspect);
    let asked: Vec<MonoTime> =
        run.replay.sim.sent().iter().filter(|(_, s)| matches!(s, Sent::Effect(Effect::InspectCapture { .. }))).map(|(t, _)| *t).collect();
    for t in &asked {
        v.push(line(*t, "client_log", "kind", "inspect_pending", json!({})));
        if sends {
            v.push(line(t.saturating_add_ns(INSPECT_NS), "client_log", "kind", "inspect_frame", json!({})));
        }
    }
    for s in &run.inspect_started {
        let idr = sends && asked.iter().any(|a| a.saturating_add_ns(INSPECT_NS) <= *s);
        let kind = if idr { "inspect_started_highres_ok" } else { "inspect_started_no_highres" };
        v.push(line(*s, "client_log", "kind", kind, json!({})));
    }
}

/// The server's side of our replay, as the local echo server's trace has it: our client output is
/// `server_in`, the client input fed is `server_out`. Its `server_meta` lines (transport, media,
/// received history bytes) have no counterpart in a core replay; checks on them are G3.
pub fn server_trace(trace: &[Value]) -> Vec<Value> {
    trace
        .iter()
        .filter_map(|l| {
            let signal = match l["signal"].as_str() {
                Some("client_out") => "server_in",
                Some("client_in") => "server_out",
                _ => return None,
            };
            let mut s = l.clone();
            s["signal"] = json!(signal);
            Some(s)
        })
        .collect()
}

/// The metrics a manifest can read from a replay: `derived.*` recomputed from our trace as
/// `_timing_metrics` does (`timing.rs`), and `history_number` from the session our core opened.
pub fn metrics(run: &Run, trace: &[Value]) -> Value {
    json!({
        "derived": crate::timing::derived(trace),
        "history_number": run.replay.sim.schedule().session().and_then(|s| s.history_number),
    })
}
