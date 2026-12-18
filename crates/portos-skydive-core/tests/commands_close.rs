//! Stop, hangup and every close: held input released once (I9), skips without a client error, and
//! nothing answered or run after the close (spec 5.4, 6.5).

#![allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

mod support;

use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::IdStr;
use portos_skydive_core::input::InputKind;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::sim::{Scripted, Sent};
use portos_skydive_core::wire::types::{Out, ResultCode, ResultStatus};
use serde_json::{Value, json};
use support::*;

#[test]
fn stop_without_a_capture_releases_everything_then_is_skipped_stale_context() {
    let mut s = open();
    s.push_text(ms(2_000), &batch(1, &[("cmd:8", json!({"type": "computer.stop"}))], None));
    s.run_until(ms(2_100));
    assert_eq!(ids(s.sent()), [not_ok("cmd:8", ResultStatus::Skipped, ResultCode::StaleContext)]);
    let release = s.sent().iter().position(|(_, e)| *e == Sent::Effect(Effect::ReleaseAll)).unwrap();
    let result = s.sent().iter().position(|(_, e)| matches!(e, Sent::Wire { out: Out::CommandResult(_), .. })).unwrap();
    assert!(release < result, "ReleaseAll before the result (I9)");
    assert_eq!(s.executor.as_ref().unwrap().released, 1);
    assert_o3(s.sent());
}

#[test]
fn hangup_releases_succeeds_and_closes_the_session() {
    let mut s = open();
    send(&mut s, 1, 2_000, &[("cmd:22", json!({"type": "computer.hangup"})), ("cmd:23", press("a"))]);
    s.run_until(ms(2_100));
    let outs = wires(s.sent());
    assert!(
        matches!(outs.as_slice(), [Out::CommandResult(r), Out::Telemetry(_), Out::SessionClose]
        if r.command_id.as_str() == "cmd:22" && r.status == ResultStatus::Succeeded && r.timestamp.is_some() && r.held.is_empty()),
        "{outs:?}"
    );
    let release = s.sent().iter().position(|(_, e)| *e == Sent::Effect(Effect::ReleaseAll)).unwrap();
    assert_eq!(release, 0, "ReleaseAll first");
    assert!(s.executor.as_ref().unwrap().executed.is_empty(), "nothing after the hangup runs");
    assert_eq!(s.schedule().close_reason(), Some(portos_skydive_core::input::bus::CloseReason::Hangup));
}

#[test]
fn commands_after_close_are_not_executed() {
    let mut s = open();
    s.push(ms(2_000), InputKind::UserStop);
    send(&mut s, 1, 2_010, &[("late", press("a"))]);
    s.run_until(ms(3_000));
    assert_eq!(s.executor.as_ref().unwrap().executed.len(), 0);
    assert_eq!(results(s.sent()).len(), 0);
}

/// The close is per input (spec 2.3, 3.2): a batch stamped after a stop but routed in the same tick
/// is dropped, and a batch routed just before it is abandoned, because Commands reads this tick's
/// phase. Neither runs nor gets a result.
#[test]
fn a_batch_stamped_after_a_stop_in_the_same_tick_gets_no_result_and_runs_nothing() {
    let mut s = open();
    send(&mut s, 1, 2_000, &[("before", press("a"))]);
    s.push(ms(2_001), InputKind::UserStop);
    send(&mut s, 2, 2_002, &[("after", press("b"))]);
    let dropped = s.schedule().metrics().dropped_after_close;
    s.tick_at(ms(2_005));
    assert_eq!(s.schedule().phase(), Phase::Closing);
    assert_eq!(s.schedule().metrics().dropped_after_close, dropped + 1, "the batch after the stop is dropped");
    s.run_until(ms(3_000));
    assert!(s.executor.as_ref().unwrap().executed.is_empty(), "nothing runs in the stop's tick");
    assert_eq!(results(s.sent()).len(), 0);
    assert_eq!(wires(s.sent()), [Out::SessionClose]);
}

/// Spec 6.5 (any, `Closing`): an executor report routed after a stop in the same tick updates the
/// held keys only; the command it ends gets no result.
#[test]
fn an_executor_report_after_a_stop_in_the_same_tick_sends_no_result() {
    let mut s = open();
    s.executor.as_mut().unwrap().delay_ns = 50_000_000;
    send(&mut s, 1, 2_000, &[("slow", press("a"))]);
    s.run_until(ms(2_045));
    assert_eq!(s.executor.as_ref().unwrap().executed.len(), 1, "running, its report due at 2 050");
    s.push(ms(2_048), InputKind::UserStop);
    s.tick_at(ms(2_050));
    assert_eq!(s.schedule().phase(), Phase::Closing);
    s.run_until(ms(3_000));
    assert_eq!(results(s.sent()).len(), 0, "no result once the stop is applied");
    assert_eq!(releases(s.sent()), 1, "the command was executing: released once");
    check(&s);
}

#[test]
fn a_skipped_stop_or_executor_skip_sends_no_client_error() {
    let mut s = open();
    let id = IdStr::new("skip").unwrap();
    s.executor.as_mut().unwrap().script.push(Scripted { id, status: ResultStatus::Skipped, code: Some(ResultCode::StaleContext) });
    s.push_text(ms(2_000), &batch(1, &[("cmd:8", json!({"type": "computer.stop"}))], None));
    send(&mut s, 2, 2_010, &[("skip", press("a")), ("old", press("b"))]);
    s.push_text(ms(2_020), &batch(3, &[("stale", press("c"))], Some(ntp(500))));
    s.run_until(ms(2_200));
    let skipped = |id| not_ok(id, ResultStatus::Skipped, ResultCode::StaleContext);
    assert_eq!(ids(s.sent()), [skipped("cmd:8"), skipped("skip"), ok("old"), skipped("stale")]);
    assert_eq!(client_errors(s.sent()), Vec::<Value>::new(), "no skip is a client error");
    assert_eq!(releases(s.sent()), 1);
}

#[test]
fn a_fresh_stop_releases_and_succeeds() {
    let mut s = open();
    send(&mut s, 1, 2_000, &[("cmd:24", json!({"type": "computer.stop"})), ("next", press("a"))]);
    s.run_until(ms(2_100));
    assert_eq!(ids(s.sent()), [ok("cmd:24"), ok("next")]);
    assert!(position(s.sent(), |e| *e == Sent::Effect(Effect::ReleaseAll)) < position(s.sent(), |e| matches!(e, Sent::Wire { .. })));
    assert_eq!(s.schedule().phase(), Phase::Open);
    assert_o3(s.sent());
}

#[test]
fn a_stale_hangup_releases_and_is_skipped_without_closing() {
    let mut s = open();
    s.push_text(ms(2_000), &batch(1, &[("cmd:22", json!({"type": "computer.hangup"}))], None));
    send(&mut s, 2, 2_010, &[("after", press("a"))]);
    s.run_until(ms(2_200));
    assert_eq!(ids(s.sent()), [not_ok("cmd:22", ResultStatus::Skipped, ResultCode::StaleContext), ok("after")]);
    assert!(position(s.sent(), |e| *e == Sent::Effect(Effect::ReleaseAll)) < position(s.sent(), |e| matches!(e, Sent::Wire { .. })));
    assert_eq!((s.schedule().phase(), s.schedule().close_reason()), (Phase::Open, None));
    assert_eq!(client_errors(s.sent()), Vec::<Value>::new());
    check(&s);
}

#[test]
fn a_server_close_releases_held_input_once() {
    let mut s = holding();
    s.push_text(ms(2_200), r#"{"type":"session.closed","event_id":"e","reason":"idle_timeout"}"#);
    s.run_until(ms(2_300));
    assert_eq!((s.schedule().phase(), releases(s.sent())), (Phase::Closed, 1));
    check(&s);
}

#[test]
fn a_close_that_times_out_or_a_lost_transport_releases_held_input_once() {
    let mut s = holding();
    s.push(ms(2_200), InputKind::UserStop);
    s.run_until(ms(8_000));
    assert_eq!((s.schedule().phase(), releases(s.sent())), (Phase::Closed, 1), "released at the close, not again at its timeout");
    // The stop is this tick's phase (spec 3.2): Commands, before Lifecycle in `ORDER`, releases in
    // the same tick as `session.close` and ahead of it.
    let (close, release) = (position(s.sent(), is_close), position(s.sent(), |e| *e == Sent::Effect(Effect::ReleaseAll)));
    assert_eq!(s.sent()[close].0, s.sent()[release].0, "released in the close's own tick");
    assert!(release < close, "ReleaseAll before session.close");

    let mut s = holding();
    s.push(ms(2_200), InputKind::TransportLost);
    s.run_until(ms(2_300));
    assert_eq!((s.schedule().phase(), releases(s.sent())), (Phase::Closed, 1));
    check(&s);
}

#[test]
fn hangup_with_a_key_held_and_a_review_open_releases_once_hides_the_card_and_closes() {
    let mut s = holding();
    send(&mut s, 2, 2_200, &[("review", json!({"type": "computer.confirm", "at": [0, 0], "ms": 5000, "action": "check"}))]);
    send(&mut s, 3, 2_300, &[("cmd:22", json!({"type": "computer.hangup"}))]);
    s.run_until(ms(2_400));
    assert_eq!(ids(s.sent()), [ok("cmd:22")], "the open review is abandoned, not answered");
    assert_eq!(releases(s.sent()), 1);
    let close = position(s.sent(), is_close);
    assert!(position(s.sent(), |e| *e == Sent::Effect(Effect::ReleaseAll)) < close);
    assert!(position(s.sent(), |e| *e == Sent::Effect(Effect::HideReview)) > close, "the card is hidden after the close too");
    assert_eq!(s.schedule().phase(), Phase::Closing);
    check(&s);
}
