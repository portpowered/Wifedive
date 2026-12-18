//! The golden trace normaliser and its inverse, shared by `wire_goldens.rs` and `goldens.rs`.
//!
//! `denormalize` rebuilds wire JSON from a recorded line's `data` (undoing
//! the golden recorder's normaliser); `normalize_out` applies the parts of that normaliser that touch what
//! the core sends, so our messages compare with the recorded ones.
#![allow(dead_code, unreachable_pub)]

use serde_json::{Value, json};

/// Stands in for every normalized NTP value.
pub const NTP: u64 = 4_006_385_860_294;

pub fn denormalize(v: &mut Value) {
    match v {
        Value::String(s) if s == "<ntp>" => *v = json!(NTP),
        Value::Array(a) => a.iter_mut().for_each(denormalize),
        Value::Object(o) => {
            if o.remove("has_capture_ts") == Some(Value::Bool(true)) {
                o.insert("input_video_capture_ntp_ms".into(), json!(NTP));
            }
            if o.remove("has_preview") == Some(Value::Bool(true)) {
                o.insert("preview".into(), json!({}));
            }
            if let Some(n) = o.remove("points_count").and_then(|n| n.as_u64())
                && !o.get("points").is_some_and(Value::is_array)
            {
                o.insert("points".into(), Value::Array((0..n).map(|_| json!("0,0")).collect()));
            }
            if let Some(n) = o.remove("tools_count").and_then(|n| n.as_u64()) {
                o.insert("tools".into(), Value::Array((0..n).map(|_| json!({})).collect()));
            }
            if let Some(n) = o.remove("data_len").and_then(|n| n.as_u64()) {
                let n = usize::try_from(n).unwrap();
                o.insert("data".into(), json!("A".repeat(n - n % 4)));
            }
            if let Some(n) = o.remove("ciphertext_len").and_then(|n| n.as_u64()) {
                o.insert("ciphertext".into(), json!("x".repeat(usize::try_from(n).unwrap())));
            }
            for (from, to) in [("tasks", "upsert_tasks"), ("items", "upsert_items"), ("files", "upsert_files")] {
                if let Some(x) = o.remove(from) {
                    o.insert(to.into(), x);
                }
            }
            if o.get("name") == Some(&Value::Null) {
                o.remove("name");
            }
            o.values_mut().for_each(denormalize);
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// Adds the `<key>_class` annotation the recorder writes next to a volatile value, derived from
/// the value itself: `positive_int` for an integer >= 1, `positive_float` for a number > 0.
/// A value of any other class gets no annotation, so the comparison fails if the core ever
/// encodes a zero or missing clock where the real client sent a positive one.
pub fn classify(o: &mut serde_json::Map<String, Value>, key: &str, float: bool) {
    let class = match o.get(key) {
        Some(Value::Number(n)) if !float && n.as_u64().is_some_and(|u| u >= 1) => "positive_int",
        Some(Value::Number(n)) if float && n.as_f64().is_some_and(|f| f > 0.0) => "positive_float",
        _ => return,
    };
    o.insert(format!("{key}_class"), json!(class));
}

/// The parts of the golden recorder's normaliser that apply to what the core sends.
pub fn normalize_out(v: &mut Value) {
    let Some(o) = v.as_object_mut() else { return };
    if o.contains_key("observed_at_ntp_ms") {
        classify(o, "observed_at_ntp_ms", false);
        o.insert("observed_at_ntp_ms".into(), json!("<ntp>"));
    }
    if let Some(recs) = o.get_mut("records").and_then(Value::as_array_mut) {
        for r in recs.iter_mut().filter_map(Value::as_object_mut) {
            classify(r, "observed_at_ntp_ms", false);
            r.insert("observed_at_ntp_ms".into(), json!("<ntp>"));
            if let Some(d) = r.get_mut("data").and_then(Value::as_object_mut) {
                let keys: Vec<String> = d.keys().filter(|k| k.ends_with("ntp_ms")).cloned().collect();
                for k in keys {
                    classify(d, &k, false);
                    d.insert(k, json!("<ntp>"));
                }
            }
        }
    }
    if let Some(results) = o.get_mut("results").and_then(Value::as_array_mut) {
        for r in results.iter_mut().filter_map(Value::as_object_mut) {
            classify(r, "timestamp", true);
            if r.remove("timestamp").is_some() {
                r.insert("has_timestamp".into(), json!(true));
            }
        }
    }
}
