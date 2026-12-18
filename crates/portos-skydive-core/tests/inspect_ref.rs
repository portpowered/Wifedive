//! The `inspect.started` window (a stale start is refused; one far in the future is refused too,
//! a gap a simpler client leaves open): an integer in `[pending ts - 50 ms, pending ts + 60 000 ms]` arms the inspect, anything else is
//! ignored and the inspect stays pending until its 3 s timeout.

#![allow(clippy::disallowed_methods, clippy::unwrap_used, clippy::indexing_slicing)]

mod support;

use portos_skydive_core::sim::Sim;
use portos_skydive_core::wire::types::{ResultCode, ResultStatus};
use serde_json::{Value, json};
use support::*;

/// The command's capture time, as NTP ms: the batch is captured 20 ms before it arrives at 2 000 ms.
const T: u64 = NTP0 + 980;

/// Runs one inspect whose `inspect.started` carries `started` at 2 100 ms; the result and when it left.
fn run(started: Value) -> (ResultStatus, Option<ResultCode>, u64) {
    let mut s: Sim = open();
    send(&mut s, 1, 2_000, &[("i1", json!({"type": "computer.inspect"}))]);
    s.push_text(
        ms(2_100),
        &json!({"type": "computer.inspect.started", "event_id": "e", "input_video_capture_ntp_ms": started}).to_string(),
    );
    s.run_until(ms(6_000));
    let r = results(s.sent());
    assert_eq!(r.len(), 1, "{started}");
    let (t, (_, status, code, _)) = &r[0];
    (*status, *code, t.as_ns() / 1_000_000)
}

#[test]
fn inspect_started_window_matches_the_reference() {
    assert_eq!(T, ntp(2_000 - 20));
    // Within 50 ms before the command: armed, done 350 ms after the write that follows the command.
    let (status, _, at) = run(json!(T - 40));
    assert_eq!(status, ResultStatus::Succeeded);
    assert!(at < 2_700, "settles about 350 ms after it arms, not at the 3 s timeout: {at}");
    // A second server clock ahead of ours by a second still works (+1032 ms in the reference).
    assert_eq!(run(json!(T + 1_032)).0, ResultStatus::Succeeded);
    assert_eq!(run(json!(T + 60_000)).0, ResultStatus::Succeeded);
    // Outside the window, non-integers: ignored, then the 3 s timeout.
    for ignored in [json!(T - 51), json!(T + 60_001), json!(1.5), json!("x"), json!(true)] {
        let (status, code, at) = run(ignored.clone());
        assert_eq!((status, code), (ResultStatus::Failed, Some(ResultCode::InspectionTimeout)), "{ignored}");
        assert!((4_990..=5_010).contains(&at), "{ignored}: {at}");
    }
}
