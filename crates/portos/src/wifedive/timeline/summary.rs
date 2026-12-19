//! The breakdowns as `--json` prints them: the same numbers as the page's charts, under stable keys,
//! for the tray's Call timings page. Every number is in milliseconds; a part with fewer than
//! [`MIN_SAMPLES`](super::breakdown::MIN_SAMPLES) samples has `n` but null statistics.

use serde_json::{Value, json};

use super::breakdown::{Breakdown, Breakdowns, Part};
use super::model::Model;

/// [`OWNERS`](super::breakdown::OWNERS)' keys, in the same order.
pub const OWNER_KEYS: [&str; 4] = ["us", "app_os", "network", "server"];
/// [`STAGES`](super::breakdown::STAGES)' keys, in the same order.
pub const STAGE_KEYS: [&str; 11] = [
    "decode",
    "queued",
    "dispatch",
    "button_down_wait",
    "down_up",
    "up_change",
    "change_arrival",
    "encoder_wait",
    "encode",
    "send",
    "capture_sent_combined",
];
/// The server-requested sleep's key, in both breakdowns.
pub const SLEEP_KEY: &str = "server_sleep";

/// Three decimals: a microsecond.
fn round(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn part(key: &str, p: &Part) -> Value {
    let s = p.spread;
    let pick = |f: fn(&super::stats::Spread) -> f64| s.as_ref().map(|s| round(f(s)));
    json!({
        "key": key, "name": p.name, "n": p.n,
        "avg": pick(|s| s.avg), "p50": pick(|s| s.median), "p90": pick(|s| s.p90), "p99": pick(|s| s.p99), "max": pick(|s| s.max),
    })
}

fn breakdown(b: &Breakdown, keys: &[&str]) -> Value {
    json!({
        "kind": b.kind,
        "actions": b.actions,
        "parts": b.parts.iter().zip(keys).map(|(p, key)| part(key, p)).collect::<Vec<_>>(),
        SLEEP_KEY: b.sleep.as_ref().map(|p| part(SLEEP_KEY, p)),
        "whole": part("whole", &b.whole),
        "basis": {
            "app_specific": b.app_specific, "any_composite": b.any_composite,
            "no_record": b.no_record, "none_found": b.none_found, "after_next": b.after_next,
        },
        "excluded": b.excluded.iter().map(|(reason, n)| json!({"reason": reason, "n": n})).collect::<Vec<_>>(),
        "invalid": b.invalid,
    })
}

/// `owner`: the response cycle by owner, `client`: our time by stage; one entry per kind present.
pub fn breakdowns(b: &Breakdowns) -> Value {
    json!({
        "owner": b.owner.iter().map(|b| breakdown(b, &OWNER_KEYS)).collect::<Vec<_>>(),
        "client": b.client.iter().map(|b| breakdown(b, &STAGE_KEYS)).collect::<Vec<_>>(),
    })
}

/// The build that made the recording: its first `signalling` row's `data.client`, or null before
/// recordings carried it.
pub fn build(rows: &[Value]) -> Value {
    rows.iter().find(|r| r["type"] == "signalling").map_or(Value::Null, |r| r["data"]["client"].clone())
}

/// What `--json` prints besides the page's path: the counts, the recording's length, the build that
/// made it and the breakdowns.
pub fn json(model: &Model, build: Value, b: &Breakdowns) -> Value {
    json!({
        "actions": model.actions.len(),
        "acks": model.acks.len(),
        "legacy": model.legacy,
        "duration_ms": round(model.end),
        "build": build,
        "breakdowns": breakdowns(b),
    })
}
