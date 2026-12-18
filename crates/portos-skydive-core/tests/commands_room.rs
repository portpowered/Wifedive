//! Outbox room (I3): large batches answered whole and in order across ticks, refusals when the
//! queue is full, a reserve for the systems after Commands, and commands that can never fit
//! (spec 4.3, 5.4).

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

use portos_skydive_core::ids::IdStr;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::time::{MonoTime, NtpMs};
use portos_skydive_core::wire::types::{ClientError, Out, ResultCode, ResultStatus, ReviewOutcome};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use portos_skydive_core::effects::Effect;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::sim::Sent;
use support::*;

#[test]
fn a_39_command_batch_is_answered_whole_and_in_order() {
    let mut s = open();
    let names: Vec<String> = (1..=39).map(|i| format!("cmd:{i}")).collect();
    let cmds: Vec<(&str, Value)> = names.iter().map(|n| (n.as_str(), press("a"))).collect();
    send(&mut s, 1, 2_000, &cmds);
    s.run_until(ms(4_000));
    let want: Vec<_> = names.iter().map(|n| ok(n)).collect();
    assert_eq!(ids(s.sent()), want);
    assert_o3(s.sent());
    assert_eq!(s.schedule().counters().encode_dropped, 0);
    check(&s);
}

#[test]
fn more_than_128_queued_commands_fail_the_extras_with_a_client_error() {
    let mut s = open();
    let names: Vec<String> = (1..=130).map(|i| format!("c{i}")).collect();
    let cmds: Vec<(&str, Value)> = names.iter().map(|n| (n.as_str(), json!({"type": "computer.sleep", "ms": 1}))).collect();
    send(&mut s, 1, 2_000, &cmds);
    s.run_until(ms(2_000));
    let first = ids(s.sent());
    assert_eq!(
        first,
        [
            not_ok("c129", ResultStatus::Failed, ResultCode::ExecutionFailed),
            not_ok("c130", ResultStatus::Failed, ResultCode::ExecutionFailed)
        ]
    );
    let errors: Vec<String> =
        wire_texts(s.sent()).iter().filter(|v| v["type"] == "client.error").map(|v| v["message"].as_str().unwrap().to_owned()).collect();
    assert_eq!(errors, ["Client command queue is full.", "Client command queue is full."]);
    s.run_until(ms(4_000));
    assert_eq!(ids(s.sent()).len(), 130);
    check(&s);
}

#[test]
fn more_refusals_than_one_full_batch_close_overloaded_and_release_held_input() {
    let mut s = holding();
    // 128 queue and 128 refusals wait for room; the 257th command in one batch is more than any
    // legal batch brings (spec 5.4) and closes with CLIENT_OVERLOADED.
    let ink = json!({"type": "computer.ink", "tool": "pen", "points": ["1,1"]});
    let names: Vec<String> = (0..257).map(|i| format!("c{i}")).collect();
    let cmds: Vec<(&str, Value)> = names.iter().map(|n| (n.as_str(), ink.clone())).collect();
    send(&mut s, 2, 2_200, &cmds);
    s.run_until(ms(2_300));
    assert_eq!(
        s.schedule().close_reason(),
        Some(CloseReason::ClientOverloaded(portos_skydive_core::overflow::Overflow::full(
            portos_skydive_core::overflow::OverflowSource::CommandRefusals,
            128
        )))
    );
    assert_eq!(releases(s.sent()), 1);
    let answered = ids(s.sent());
    let unique: BTreeSet<&String> = answered.iter().map(|r| &r.0).collect();
    assert_eq!(unique.len(), answered.len(), "no command is answered twice");
    check(&s);
}

/// The ids an ink batch uses: short, 64 digits, or 61 control characters (each escaped to six
/// bytes, `\u0001`, on the wire) and 3 digits, the longest encoding a 64-byte id has.
#[derive(Debug, Clone, Copy)]
enum Ids {
    Short,
    Long,
    Escaped,
}

/// `n` inks of `points` points each, with ids of the given shape.
fn inks(n: usize, points: usize, ids: Ids) -> (Vec<String>, Value) {
    let points: Vec<String> = (0..points).map(|i| format!("{},{}", 100 + i, 100 + i)).collect();
    let id = |i| match ids {
        Ids::Short => format!("cmd:{i}"),
        Ids::Long => format!("{i:0>64}"),
        Ids::Escaped => format!("{}{i:03}", "\u{1}".repeat(61)),
    };
    ((0..n).map(id).collect(), json!({"type": "computer.ink", "tool": "pen", "points": points}))
}

fn answered_ids(sent: &[(MonoTime, Sent)]) -> Vec<String> {
    ids(sent).into_iter().map(|r| r.0).collect()
}

#[test]
fn a_120_ink_batch_of_34_points_each_is_answered_once_in_order_without_closing() {
    // The reviewer's repro: the answers' encoded text is more than one tick's arena holds, so the
    // promised bytes must be counted, not only what is copied so far. (34 points, not the repro's
    // 40: with 64-byte ids the batch must stay within the reference's 65,536-byte event cap.)
    // Escaped ids make each answer's encoding as long as it gets: it closes CLIENT_OVERLOADED if
    // queuing a message does not promise its encoded size. Their inbound escapes cost 6 bytes each,
    // so that batch carries 4 points to stay under the cap; the answers carry no points either way.
    for (shape, points) in [(Ids::Short, 34), (Ids::Long, 34), (Ids::Escaped, 4)] {
        let mut s = open();
        let (names, ink) = inks(120, points, shape);
        let cmds: Vec<(&str, Value)> = names.iter().map(|n| (n.as_str(), ink.clone())).collect();
        send(&mut s, 1, 2_000, &cmds);
        s.run_until(ms(2_500));
        assert_eq!((s.schedule().phase(), s.schedule().close_reason()), (Phase::Open, None), "ids: {shape:?}");
        assert_eq!(answered_ids(s.sent()), names);
        assert_eq!(s.schedule().counters().encode_dropped, 0);
        check(&s);
    }
}

#[test]
fn a_text_too_long_to_ever_fit_fails_and_the_next_command_runs() {
    let mut s = open();
    let big = json!({"type": "computer.text", "text": "a".repeat(63_600)});
    send(&mut s, 1, 2_000, &[("big", big), ("after", press("a"))]);
    s.run_until(ms(3_000));
    assert_eq!(ids(s.sent()), [not_ok("big", ResultStatus::Failed, ResultCode::ExecutionFailed), ok("after")]);
    let errors = client_errors(s.sent());
    assert_eq!((errors.len(), errors[0]["message"].as_str()), (1, Some("Command failed.")));
    assert!(
        !s.sent().iter().any(|(_, e)| matches!(e, Sent::Effect(Effect::Execute { id, .. }) if id.as_str() == "big")),
        "never handed to the executor"
    );
    assert_eq!(s.schedule().deadline(), None, "nothing left to wake for: no busy loop");
    check(&s);
}

#[test]
fn a_stale_text_too_long_to_ever_fit_is_skipped_stale_not_failed() {
    // Freshness comes before the size rule (spec 5.4): no capture time, so it would never run.
    let mut s = open();
    let big = json!({"type": "computer.text", "text": "a".repeat(63_600)});
    s.push_text(ms(2_000), &batch(1, &[("big", big)], None));
    send(&mut s, 2, 2_010, &[("after", press("a"))]);
    s.run_until(ms(3_000));
    assert_eq!(ids(s.sent()), [not_ok("big", ResultStatus::Skipped, ResultCode::StaleContext), ok("after")]);
    assert!(client_errors(s.sent()).is_empty(), "a skip is never a client error");
    check(&s);
}

#[test]
fn refusals_beyond_a_full_queue_are_answered_and_the_session_goes_on() {
    // The reviewer's repro: a 5 s sleep and 127 inks fill the queue; 65 more are refused.
    let mut s = open();
    let ink = json!({"type": "computer.ink", "tool": "pen", "points": ["1,1"]});
    let first: Vec<String> = (0..127).map(|i| format!("a{i}")).collect();
    let mut cmds: Vec<(&str, Value)> = vec![("sleep", json!({"type": "computer.sleep", "ms": 5000}))];
    cmds.extend(first.iter().map(|n| (n.as_str(), ink.clone())));
    send(&mut s, 1, 2_000, &cmds);
    let second: Vec<String> = (0..65).map(|i| format!("b{i}")).collect();
    send(&mut s, 2, 2_030, &second.iter().map(|n| (n.as_str(), ink.clone())).collect::<Vec<_>>());
    s.run_until(ms(2_200));
    assert_eq!((s.schedule().phase(), s.schedule().close_reason()), (Phase::Open, None));
    let refused: Vec<_> = second.iter().map(|n| not_ok(n, ResultStatus::Failed, ResultCode::ExecutionFailed)).collect();
    assert_eq!(ids(s.sent()), refused);
    let errors = client_errors(s.sent());
    assert_eq!(errors.len(), 65);
    assert!(errors.iter().all(|e| e["message"] == "Client command queue is full."));
    s.run_until(ms(7_500));
    let mut want = refused.iter().map(|r| r.0.clone()).collect::<Vec<_>>();
    want.push("sleep".to_owned());
    want.extend(first);
    assert_eq!(answered_ids(s.sent()), want, "each command answered once");
    check(&s);
}

#[test]
fn texts_beyond_the_queue_arena_are_refused_and_the_session_goes_on() {
    // 50 KB of text waits behind a 5 s sleep; of 30 more 1 000-byte texts, those past the queue's
    // 64 KiB arena are refused (each batch fits one tick's decode arena).
    let mut s = open();
    let text = json!({"type": "computer.text", "text": "x".repeat(1_000)});
    let first: Vec<String> = (0..50).map(|i| format!("t{i}")).collect();
    let mut cmds: Vec<(&str, Value)> = vec![("sleep", json!({"type": "computer.sleep", "ms": 5000}))];
    cmds.extend(first.iter().map(|n| (n.as_str(), text.clone())));
    send(&mut s, 1, 2_000, &cmds);
    let second: Vec<String> = (0..30).map(|i| format!("u{i}")).collect();
    send(&mut s, 2, 2_030, &second.iter().map(|n| (n.as_str(), text.clone())).collect::<Vec<_>>());
    s.run_until(ms(8_000));
    assert_eq!((s.schedule().phase(), s.schedule().close_reason()), (Phase::Open, None));
    let mut got = answered_ids(s.sent());
    got.sort();
    let mut want: Vec<String> = first.iter().chain(&second).cloned().chain(["sleep".to_owned()]).collect();
    want.sort();
    assert_eq!(got, want, "each command answered once");
    let refused = client_errors(s.sent()).iter().filter(|e| e["message"] == "Client command queue is full.").count();
    assert!(refused > 0 && refused < 30, "{refused}");
    check(&s);
}

#[test]
fn a_120_command_ink_batch_is_answered_whole_in_order_across_ticks() {
    let mut s = open();
    let ink = json!({"type": "computer.ink", "tool": "pen", "points": ["350,185", "351,186", "352,187"]});
    let names: Vec<String> = (0..120).map(|i| format!("ink{i}")).collect();
    let cmds: Vec<(&str, Value)> = names.iter().map(|n| (n.as_str(), ink.clone())).collect();
    send(&mut s, 1, 2_000, &cmds);
    s.run_until(ms(2_100));
    let r = results(s.sent());
    let got: Vec<&str> = r.iter().map(|(_, r)| r.0.as_str()).collect();
    assert_eq!(got, names.iter().map(String::as_str).collect::<Vec<_>>(), "each exactly once, in order");
    let ticks: std::collections::BTreeSet<MonoTime> = r.iter().map(|(t, _)| *t).collect();
    assert!(ticks.len() > 1, "one tick's outbox cannot hold 360 effects");
    assert_eq!(s.overlay.shown.len(), 120);
    assert_eq!(s.schedule().phase(), Phase::Open);
    assert_o3(s.sent());
    check(&s);
}

#[test]
fn one_answer_fits_its_text_reserve() {
    use portos_skydive_core::bounded::BumpArena;
    use portos_skydive_core::input::bus::Outcome;
    use portos_skydive_core::systems::commands::QUEUE_FULL;
    use portos_skydive_core::telemetry::{ANSWER_TEXT, CommandTimes, answer};
    use portos_skydive_core::wire::types::{ClientErrorCode, HeldKey, HeldKeys, KEY_NAMES};
    // 64 control characters: each is escaped to six bytes (`\u00XX`) on the wire, the longest a
    // 64-byte id encodes to.
    let id = IdStr::new(&"\u{1}".repeat(64)).unwrap();
    let mut held = HeldKeys::new();
    let mut names = KEY_NAMES.to_vec();
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    for n in &names[..HeldKeys::CAP] {
        held.push(HeldKey::from_name(n).unwrap()).unwrap();
    }
    let big = MonoTime(u64::MAX / 2);
    let times = CommandTimes { capture: NtpMs(0), ready: MonoTime(0), ready_ntp: NtpMs(u64::MAX / 2), start: MonoTime(0), end: big };
    let (result, record) = answer(NtpMs(u64::MAX), id, held, Outcome::reviewed(ReviewOutcome::Continued), big, Some(times));
    let mut arena: Box<BumpArena<65_536>> = Box::default();
    let message = arena.alloc_str(QUEUE_FULL).unwrap();
    let error =
        Out::ClientError(ClientError { code: ClientErrorCode::CommandFailed, message, command_id: Some(id), observed_at: NtpMs(u64::MAX) });
    let event_id = "F".repeat(36);
    let mut total = QUEUE_FULL.len();
    for out in [result, record.unwrap(), error] {
        let mut text = String::new();
        portos_skydive_core::wire::encode_into(&out, &event_id, arena.read(), &mut text).unwrap();
        total += text.len();
    }
    assert!(total <= ANSWER_TEXT, "{total} bytes");
}
