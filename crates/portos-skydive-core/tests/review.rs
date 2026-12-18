//! G0. Replay the recorded reviews with the user's Tab scripted on the second card (a private
//! recording: skips with one line when the private goldens are absent).
#![allow(clippy::unwrap_used)] // Decoding the checked-in fixture and test helpers must succeed.
mod support;

use portos_skydive_core::time::TICK_NS;
use portos_skydive_core::wire::types::ReviewOutcome;
use serde_json::Value;
use support::*;

#[test]
fn model_tools_reviews_elapse_then_continue_without_execution() {
    let Some(trace) = private_goldens::read("model-tools/recordings/model-confirm-hangup-158/client-trace.jsonl") else { return };
    let mut commands = Vec::new();
    let mut expected = Vec::new();
    for line in trace.lines() {
        let event: Value = serde_json::from_str(line).unwrap();
        let data = &event["data"];
        if event["signal"] == "client_in" && event["type"] == "computer.commands" {
            for update in data["updates"].as_array().unwrap() {
                if update["op"] == "ready"
                    && matches!(update["command"]["type"].as_str(), Some("computer.confirm" | "computer.confirm.cancel"))
                {
                    commands.push(update["command"].clone());
                }
            }
        } else if event["signal"] == "client_out"
            && let Some(review) = data["results"][0]["output"].get("review")
        {
            expected.push(review.clone());
        }
    }
    let [short, long, cancel]: [Value; 3] = commands.try_into().map_err(|commands: Vec<_>| commands.len()).unwrap();
    let mut s = open();
    send(&mut s, 1, 2_000, &[("short", short)]);
    s.run_until(ms(2_500));
    s.overlay.continue_after_ns = Some(200_000_000);
    send(&mut s, 2, 3_000, &[("long", long)]);
    send(&mut s, 3, 4_000, &[("cancel", cancel)]);
    s.run_until(ms(4_100));
    let r = results(s.sent());
    assert_eq!(ids(s.sent()), [ok("short"), ok("long"), ok("cancel")]);
    assert_eq!(r[0].1.3, Some(ReviewOutcome::Elapsed));
    assert!((ms(2_400)..=ms(2_400).saturating_add_ns(TICK_NS)).contains(&r[0].0));
    assert_eq!(r[1].1.3, Some(ReviewOutcome::Continued));
    let actual: Vec<_> = wire_texts(s.sent()).into_iter().filter_map(|v| v["results"][0]["output"].get("review").cloned()).collect();
    assert_eq!(actual, expected);
    assert_eq!(s.executor.as_ref().unwrap().executed.len(), 0);
    assert_o3(s.sent());
    check(&s);
}
