//! The `derived` timing metrics of a client trace, as the golden recorder's timing metrics
//! computes them: the core's replays (`trace.rs`) and the live G3 gate of `portos-skydive`
//! (`tests/g3_piano.rs`, which includes this file) both score their manifest checks on them.
//!
//! `ack_latency_ms_*`: each `memory.updated` sent, from the first `memory.update` received with
//! its `update_id`. `command_result_latency_ms_*`: each result in a `computer.command.results`
//! sent, from the last `ready` received for its `command_id` (a later `ready` overwrites, as the
//! reference's dict does). Medians and maxima are rounded to 0.1 ms, and `null` when there is none.
#![allow(dead_code, unreachable_pub)]

use serde_json::{Value, json};

/// `_median`, rounded to 0.1.
pub fn median(mut v: Vec<f64>) -> Value {
    if v.is_empty() {
        return Value::Null;
    }
    v.sort_by(f64::total_cmp);
    let m = v.len() / 2;
    let x = if v.len() % 2 == 1 { v[m] } else { f64::midpoint(v[m - 1], v[m]) };
    json!((x * 10.0).round() / 10.0)
}

/// `round(max(v), 1)`.
pub fn max(v: &[f64]) -> Value {
    v.iter().copied().reduce(f64::max).map_or(Value::Null, |x| json!((x * 10.0).round() / 10.0))
}

/// The `derived` object of a trace's metrics.
pub fn derived(trace: &[Value]) -> Value {
    let (mut updates, mut acks, mut ready, mut results) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for l in trace {
        let (sig, ty, d) = (l["signal"].as_str().unwrap_or(""), l["type"].as_str().unwrap_or(""), &l["data"]);
        let t = l["dt_ms"].as_f64().unwrap_or(0.0);
        match (sig, ty) {
            ("client_in", "memory.update") => updates.push((d["update"]["update_id"].clone(), t)),
            ("client_out", "memory.updated") => acks.push((d["update_id"].clone(), t)),
            ("client_in", "computer.commands") => {
                for u in d["updates"].as_array().into_iter().flatten().filter(|u| u["op"] == "ready") {
                    ready.push((u["command_id"].clone(), t));
                }
            }
            ("client_out", "computer.command.results") => {
                for r in d["results"].as_array().into_iter().flatten() {
                    results.push((r["command_id"].clone(), t));
                }
            }
            _ => {}
        }
    }
    let ack_lat: Vec<f64> =
        acks.iter().filter_map(|(u, t)| updates.iter().find(|(u2, _)| u2 == u).map(|(_, t2)| (t - t2).max(0.0))).collect();
    let cmd_lat: Vec<f64> =
        results.iter().filter_map(|(c, t)| ready.iter().rev().find(|(c2, _)| c2 == c).map(|(_, t2)| (t - t2).max(0.0))).collect();
    json!({
        "ack_count": acks.len(),
        "ack_latency_ms_median": median(ack_lat.clone()),
        "ack_latency_ms_max": max(&ack_lat),
        "command_result_count": results.len(),
        "command_result_latency_ms_median": median(cmd_lat.clone()),
        "command_result_latency_ms_max": max(&cmd_lat),
    })
}
