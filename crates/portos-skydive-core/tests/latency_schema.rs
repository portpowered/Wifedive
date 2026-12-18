//! Compatibility contract for call history and recording consumers.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use portos_skydive_core::latency::{LatencySummary, Stage};

#[test]
fn latency_summary_reads_the_frozen_schema_and_future_stage_keys() {
    let old = include_str!("fixtures/latency-summary-v1.json");
    let summary: LatencySummary = serde_json::from_str(old).unwrap();
    assert_eq!(summary.stages[&Stage::ReceiveToTick].max_us, 900);
    assert_eq!(summary.slowest[0].timings_us[&Stage::EndToEnd], 5100);
    assert_eq!(summary.dropped_observations, 0);
    let mut future: serde_json::Value = serde_json::from_str(old).unwrap();
    future["stages"]["future_stage"] = serde_json::json!({"unknown_shape":true});
    future["slowest"][0]["timings_us"]["future_stage"] = serde_json::json!([1, 2, 3]);
    assert_eq!(serde_json::from_value::<LatencySummary>(future).unwrap(), summary);
    assert_eq!(serde_json::from_str::<LatencySummary>("{}").unwrap(), LatencySummary::default());
}

#[test]
fn e2e_is_additive_and_omits_empty_distributions() {
    let old: LatencySummary = serde_json::from_str(include_str!("fixtures/latency-summary-v1.json")).unwrap();
    assert!(old.e2e.is_none());
    let current: LatencySummary = serde_json::from_str(include_str!("fixtures/latency-summary-e2e-v1.json")).unwrap();
    let v = serde_json::json!(current);
    let scroll = &v["e2e"]["groups"]["voice"]["scroll"];
    assert_eq!(scroll["request_to_visible"]["p50_us"], 133_333);
    assert!(scroll.get("decision_to_visible").is_none());
    assert_eq!(serde_json::from_value::<LatencySummary>(v).unwrap(), current);
}
