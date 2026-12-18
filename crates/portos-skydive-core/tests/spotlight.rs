//! G0. Replay the recorded hotkey without exposing any other trace data (a private recording:
//! skips with one line when the private goldens are absent).
#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]
mod support;

use serde_json::{Value, json};
use support::*;

#[test]
fn model_tools_spotlight_batch_and_following_edits_succeed_in_order() {
    let Some(trace) = private_goldens::read("model-tools/recordings/model-ink-desktop-156/client-trace.jsonl") else { return };
    let batch = trace
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|v| v["signal"] == "client_in" && v["data"]["updates"][0]["command"]["name"] == "spotlight")
        .unwrap();
    let updates = batch["data"]["updates"].as_array().unwrap();
    assert_eq!(updates.len(), 1);
    let mut s = open();
    send(&mut s, 1, 2_000, &[("query", updates[0]["command"].clone())]);
    send(&mut s, 2, 2_050, &[("edit", json!({"type":"computer.text","text":"notepad"})), ("go", press("enter"))]);
    s.run_until(ms(3_000));
    assert_eq!(ids(s.sent()), [ok("query"), ok("edit"), ok("go")]);
    assert_o3(s.sent());
    check(&s);
}
