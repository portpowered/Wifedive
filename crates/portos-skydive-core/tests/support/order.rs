//! The wire-order guarantees O1-O7 (spec 8), checked on every replay, and the tick-equivalence
//! comparison (plan 4).
#![allow(dead_code, unreachable_pub)]

use std::collections::BTreeMap;

use portos_skydive_core::effects::Effect;
use portos_skydive_core::sim::Sent;
use portos_skydive_core::sim::capture::FRAME_NS;
use portos_skydive_core::time::MonoTime;
use portos_skydive_core::wire::history::decode_frame;
use serde_json::{Value, json};

use crate::golden::Run;
use crate::trace::outs;

fn ty(v: &Value) -> &str {
    v["type"].as_str().unwrap_or_default()
}

/// O1-O7 on `run`; the first broken guarantee, if any.
pub fn check(run: &Run) -> Result<(), String> {
    let outs = outs(run);
    o1(&outs)?;
    o2(run, &outs)?;
    o3(&outs)?;
    o4(run, &outs)?;
    o5(run)?;
    o6(run, &outs)?;
    o7(run)
}

/// O1: startup telemetry is the first message after `session.created`; nothing can go before.
fn o1(outs: &[(MonoTime, Value)]) -> Result<(), String> {
    match outs.first() {
        None => Ok(()),
        Some((_, v)) if ty(v) == "telemetry.report" && v["records"][0]["type"] == "startup" => Ok(()),
        Some((_, v)) => Err(format!("O1: first message is {v}")),
    }
}

/// O2: `memory.updated` in update order, each after its commit (the committed revisions are the
/// store's, in order).
fn o2(run: &Run, outs: &[(MonoTime, Value)]) -> Result<(), String> {
    let fed: Vec<&Value> = run
        .fed
        .iter()
        .filter(|l| l["type"] == "memory.update")
        .filter_map(|l| match &l["data"]["chunk"] {
            Value::Null => Some(&l["data"]["update"]["update_id"]),
            c => (c["index"] == 0).then_some(&c["update_id"]),
        })
        .collect();
    let mut pos = 0;
    for (_, a) in outs.iter().filter(|(_, v)| ty(v) == "memory.updated") {
        let Some(i) = fed.iter().skip(pos).position(|u| **u == a["update_id"]) else {
            return Err(format!("O2: ack {a} out of update order"));
        };
        pos += i + 1;
    }
    let committed: Vec<u64> = outs
        .iter()
        .filter(|(_, v)| ty(v) == "memory.updated" && v["outcome"] == "committed")
        .filter_map(|(_, v)| v["revision"].as_u64())
        .collect();
    let store: Vec<u64> = run.replay.sim.store().map_or_else(Vec::new, |s| s.revisions().iter().map(|r| r.0).collect());
    if store.get(..committed.len()) != Some(&committed[..]) {
        return Err(format!("O2: committed acks {committed:?} are not the store's commits {store:?}"));
    }
    Ok(())
}

/// O3: every result travels alone (F1) and is immediately followed by its command telemetry
/// record, exactly on success.
fn o3(outs: &[(MonoTime, Value)]) -> Result<(), String> {
    for (i, (_, v)) in outs.iter().enumerate() {
        if ty(v) != "computer.command.results" {
            continue;
        }
        let results = v["results"].as_array().map_or(&[][..], Vec::as_slice);
        if results.len() != 1 {
            return Err(format!("O3: {} results in one message (F1): {v}", results.len()));
        }
        let next = outs.get(i + 1).map(|(_, n)| n);
        for r in results {
            let telemetry = next.is_some_and(|n| {
                ty(n) == "telemetry.report"
                    && n["records"]
                        .as_array()
                        .is_some_and(|recs| recs.iter().any(|rec| rec["type"] == "command" && rec["data"]["command_id"] == r["command_id"]))
            });
            if telemetry != (r["status"] == "succeeded") {
                return Err(format!("O3: {r} then {next:?}"));
            }
        }
    }
    Ok(())
}

/// O4: results in command order, except inspect and confirm.
fn o4(run: &Run, outs: &[(MonoTime, Value)]) -> Result<(), String> {
    let mut order: BTreeMap<String, usize> = BTreeMap::new();
    for l in run.fed.iter().filter(|l| l["type"] == "computer.commands") {
        for u in l["data"]["updates"].as_array().into_iter().flatten().filter(|u| u["op"] == "ready") {
            if matches!(u["command"]["type"].as_str(), Some("computer.inspect" | "computer.confirm")) {
                continue;
            }
            let n = order.len();
            order.entry(u["command_id"].as_str().unwrap_or_default().to_owned()).or_insert(n);
        }
    }
    let mut last = None;
    for (_, v) in outs.iter().filter(|(_, v)| ty(v) == "computer.command.results") {
        for r in v["results"].as_array().into_iter().flatten() {
            let id = r["command_id"].as_str().unwrap_or_default();
            if let Some(&n) = order.get(id) {
                if last.is_some_and(|l| n < l) {
                    return Err(format!("O4: {id} after a later command"));
                }
                last = Some(n);
            }
        }
    }
    Ok(())
}

/// O5: history frames in (page, chunk) order, contiguous: once a page starts, its chunks follow
/// in order with nothing between; a page starts at chunk 0.
fn o5(run: &Run) -> Result<(), String> {
    let Some(store) = run.replay.sim.store() else { return Ok(()) };
    let mut open: Option<(u64, u32)> = None;
    for (_, s) in run.replay.sim.sent() {
        let Sent::Effect(Effect::WireHistory(f)) = s else { continue };
        let packet = store.frames().get(f.index as usize).ok_or("O5: a frame the store never built")?;
        let portos_skydive_core::wire::history::HistoryPacket::Binary(bytes) = packet else { continue };
        let h = decode_frame(bytes).map_err(|e| format!("O5: {e:?}"))?;
        let due = open.unwrap_or((h.page, 0));
        if (h.page, h.chunk_index) != due {
            return Err(format!("O5: frame {h:?} where {due:?} was due"));
        }
        open = (h.chunk_index + 1 < h.chunk_count).then_some((h.page, h.chunk_index + 1));
    }
    // A page cut short by the close (mid-history-close-147) is O7's business, not O5's.
    Ok(())
}

/// O6: at most one NACK per captured frame, and none without real input pending: each NACK
/// follows a real input by at most two frames and a tick.
fn o6(run: &Run, outs: &[(MonoTime, Value)]) -> Result<(), String> {
    let nacks: Vec<MonoTime> = outs.iter().filter(|(_, v)| ty(v) == "computer.input.nack").map(|(t, _)| *t).collect();
    for w in nacks.windows(2) {
        if w[1].saturating_since(w[0]) < FRAME_NS - run.tick_ns.min(FRAME_NS) {
            return Err(format!("O6: two NACKs within one frame at {:?}", w[1]));
        }
    }
    for n in &nacks {
        let pending = run.physical.iter().any(|p| p <= n && n.saturating_since(*p) <= 2 * FRAME_NS + 2 * run.tick_ns);
        if !pending {
            return Err(format!("O6: a NACK at {n:?} with no real input pending"));
        }
    }
    Ok(())
}

/// O7: nothing after `session.close`.
fn o7(run: &Run) -> Result<(), String> {
    let mut closed = false;
    for (t, s) in run.replay.sim.sent() {
        let wire = match s {
            Sent::Wire { text, .. } => Some(text.as_str()),
            Sent::Effect(Effect::WireHistory(_)) => Some("binary"),
            Sent::Effect(_) | Sent::Body { .. } => None,
        };
        let Some(text) = wire else { continue };
        if closed {
            return Err(format!("O7: {text} at {t:?} after session.close"));
        }
        closed = text.contains("\"type\":\"session.close\"");
    }
    Ok(())
}

/// A message with its times taken out (plan 4: "the same messages apart from times"). Event ids
/// go too, and `submission_id` (which is the append's event id): ids are drawn in send order, and
/// the order across systems is not guaranteed (spec 8), so it can differ between ticks.
/// `has_timestamp` is kept: whether a result carries a timestamp is not a time.
fn timeless(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .filter(|(k, _)| !(k.ends_with("_ms") || k.ends_with("_class") || *k == "event_id" || *k == "submission_id"))
                .map(|(k, v)| {
                    (k.clone(), if k == "nack" { json!(v.as_str().unwrap_or_default().split(" since=").next()) } else { timeless(v) })
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(timeless).collect()),
        v => v.clone(),
    }
}

/// Our messages, by type, in order, without times.
pub fn by_type(run: &Run) -> BTreeMap<String, Vec<Value>> {
    let mut m: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for (_, v) in outs(run) {
        m.entry(ty(&v).to_owned()).or_default().push(timeless(&v));
    }
    m
}
