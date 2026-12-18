//! The command path through the whole schedule (spec 5.3-5.9, 6.3-6.5, 8): dispatch, timing and
//! order, the guard, inspect, review, safety, tools and text input, driven by the sim and its fake
//! edges. Stop, hangup and close are in `commands_close.rs`; outbox room in `commands_room.rs`.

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

#[path = "commands/inspect.rs"]
mod inspect;
mod support;

use portos_skydive_core::bounded::BumpArena;
use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::{Epoch, IdStr, Revision};
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::input::{ExecReport, InputKind, PhysicalKind};
use portos_skydive_core::sim::{FakeCapture, Scripted, Sim};
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::systems::lifecycle::SessionExpect;
use portos_skydive_core::time::{MonoTime, NtpMs};
use portos_skydive_core::wire::decode_text;
use portos_skydive_core::wire::types::{
    ClientError, Command, HeldKeys, In, Out, ResultCode, ResultStatus, ReviewOutcome, TelemetryRecord, TextSource, ToolStatus,
};
use serde_json::{Value, json};
use support::*;

#[test]
fn a_two_command_batch_answers_in_order_each_result_followed_by_its_telemetry() {
    let mut s = open();
    send(&mut s, 1, 2_000, &[("cmd:1", press("a")), ("cmd:2", json!({"type": "computer.sleep", "ms": 300}))]);
    s.run_until(ms(3_000));
    assert_eq!(ids(s.sent()), [ok("cmd:1"), ok("cmd:2")]);
    assert_o3(s.sent());
    let rec = wires(s.sent()).into_iter().find_map(|o| match o {
        Out::Telemetry(TelemetryRecord::Command { command_id, capture_to_ready_ms, ready_to_start_ms, execution_ms, .. })
            if command_id.as_str() == "cmd:2" =>
        {
            Some((capture_to_ready_ms, ready_to_start_ms, execution_ms))
        }
        _ => None,
    });
    // Ready at 2 000 (captured at 1 980); the press ended at 2 002 (the executor's 2 ms); the sleep
    // then ran 300 ms.
    assert_eq!(rec, Some((20, 2, 300)));
    let execute = s.executor.as_ref().unwrap().executed.len();
    assert_eq!(execute, 1, "the sleep is not the executor's");
    check(&s);
}

#[test]
fn a_300_ms_sleep_answers_300_to_305_ms_after_its_start() {
    for at in [2_000, 2_001, 2_003, 2_004] {
        let mut s = open();
        s.push_text(ms(at), &batch(1, &[("cmd:1", json!({"type": "computer.sleep", "ms": 300}))], Some(ntp(at - 20))));
        s.run_until(ms(3_000));
        let r = results(s.sent());
        assert_eq!(r.len(), 1);
        let late = r[0].0.saturating_since(ms(at)) / 1_000_000;
        assert!((300..=305).contains(&late), "batch at {at}: answered {late} ms later");
    }
}

#[test]
fn results_leave_in_command_order_except_inspect_and_confirm() {
    let mut s = open();
    let cmds = [
        ("cmd:1", json!({"type": "computer.inspect"})),
        ("cmd:2", json!({"type": "computer.confirm", "at": [10, 20], "ms": 200, "action": "check"})),
        ("cmd:3", press("a")),
        ("cmd:4", json!({"type": "computer.sleep", "ms": 50})),
        ("cmd:5", press("b")),
    ];
    send(&mut s, 1, 2_000, &cmds);
    s.push_text(ms(2_100), &json!({"type": "computer.inspect.started", "input_video_capture_ntp_ms": ntp(2_000)}).to_string());
    s.run_until(ms(4_000));
    let order: Vec<String> = ids(s.sent()).into_iter().map(|r| r.0).collect();
    assert_eq!(order, ["cmd:3", "cmd:4", "cmd:5", "cmd:2", "cmd:1"]);
    assert_o3(s.sent());
    // Inspect: settled 350 ms after its IDR left (2 000 + 30 ms); its record is all zeros.
    let (t, _) = results(s.sent()).into_iter().find(|(_, r)| r.0 == "cmd:1").unwrap();
    assert!((ms(2_380)..=ms(2_385)).contains(&t), "{t:?}");
    assert!(wires(s.sent()).iter().any(|o| matches!(o, Out::Telemetry(TelemetryRecord::Command {
        command_id, capture_to_ready_ms: 0, ready_to_start_ms: 0, execution_ms: 0, .. }) if command_id.as_str() == "cmd:1")));
    check(&s);
}

#[test]
fn wait_succeeds_at_its_model_clock_time_or_at_once_when_past() {
    let mut s = open();
    send(
        &mut s,
        1,
        2_000,
        &[("w1", json!({"type": "computer.wait", "timestamp": 1.5})), ("w2", json!({"type": "computer.wait", "timestamp": 2.25}))],
    );
    s.run_until(ms(3_000));
    let r = results(s.sent());
    assert_eq!(r.iter().map(|(t, r)| (*t, r.0.as_str())).collect::<Vec<_>>(), [(ms(2_000), "w1"), (ms(2_250), "w2")]);
    check(&s);
}

#[test]
fn stale_or_missing_captures_are_skipped_and_the_rest_runs() {
    let mut s = open();
    let cmds = [("old", press("a"))];
    s.push_text(ms(2_000), &batch(1, &cmds, Some(ntp(500))));
    s.push_text(ms(2_010), &batch(2, &[("none", press("a"))], None));
    send(&mut s, 3, 2_020, &[("fresh", press("a"))]);
    s.run_until(ms(2_200));
    let stale = |id| not_ok(id, ResultStatus::Skipped, ResultCode::StaleContext);
    assert_eq!(ids(s.sent()), [stale("old"), stale("none"), ok("fresh")]);
    assert_o3(s.sent());
}

/// Plan 8.5, M8 refusals, one per rule.
const REFUSALS: &str = r#"[
  {"type":"computer.move"}, {"type":"computer.move","x":{"absolute":1}}, {"type":"computer.move","x":{},"y":{"relative":0}},
  {"type":"computer.move","x":{"absolute":1,"relative":"a"},"y":{"relative":0}}, {"type":"computer.click"},
  {"type":"computer.click","button":"top"}, {"type":"computer.click","button":1}, {"type":"computer.drag"},
  {"type":"computer.scroll","dy":-1}, {"type":"computer.scroll","dx":0}, {"type":"computer.press"}, {"type":"computer.press","key":""},
  {"type":"computer.press","key":"a\u0001"}, {"type":"computer.press","key":"a","character":"\n"}, {"type":"computer.hold"},
  {"type":"computer.text"}, {"type":"computer.text","text":5}, {"type":"computer.hotkey"}, {"type":"computer.hotkey","name":"mission_control"},
  {"type":"computer.hotkey","name":"cmd+f25"}, {"type":"computer.hotkey","name":"cmd+"}, {"type":"computer.hotkey","name":"win+a"},
  {"type":"computer.move","x":{"absolute":-1},"y":{"relative":0}}, {"type":"computer.move","x":{"absolute":1.5},"y":{"relative":0}},
  {"type":"computer.move","x":{"absolute":1},"y":{"relative":1.5}}, {"type":"computer.move","x":{"relative":"1"},"y":{"relative":0}},
  {"type":"computer.scroll","dx":1.5,"dy":0}, {"type":"computer.scroll","dx":0,"dy":-0.5}, {"type":"computer.scroll","dx":"1","dy":0}, {"type":"computer.sleep"}, {"type":"computer.sleep","ms":-1}, {"type":"computer.wait"},
  {"type":"computer.wait","timestamp":-1}, {"type":"computer.inspect","x":1}, {"type":"computer.annotations.clear","all":true},
  {"type":"computer.confirm","ms":100,"action":"a"}, {"type":"computer.confirm","at":[1,2],"action":"a"},
  {"type":"computer.confirm","at":[1,2],"ms":100}, {"type":"computer.confirm","at":[1,2],"ms":0,"action":"a"},
  {"type":"computer.confirm","at":[1,2],"ms":10001,"action":"a"}, {"type":"computer.confirm","at":[-1,0],"ms":100,"action":"a"},
  {"type":"computer.confirm","at":[0,32769],"ms":100,"action":"a"}, {"type":"computer.confirm","at":[1],"ms":100,"action":"a"},
  {"type":"computer.confirm","at":[1,2],"ms":100,"action":"a\nb"}, {"type":"computer.confirm","at":[1,2],"ms":100,"action":"a\rb"},
  {"type":"computer.confirm","at":[1,2],"ms":100,"action":""}, {"type":"computer.task.finish"}, {"type":"computer.task.finish","task_id":0},
  {"type":"computer.task.dismiss","task_id":-1}, {"type":"computer.task.activate","task_id":1.0},
  {"type":"computer.task.activate","task_id":true}, {"type":"computer.task.activate","task_id":"1"}, {"type":"computer.ink","points":[]},
  {"type":"computer.ink","tool":"brush","points":[]}, {"type":"computer.ink","tool":"pen"},
  {"type":"computer.ink","tool":"bg","points":[],"gesture":"wave"}, {"type":"computer.ink","tool":"pen","points":[],"speed":0},
  {"type":"computer.ink","tool":"pen","points":[],"speed":-1}, {"type":"computer.ink","tool":"pen","points":[],"size":0},
  {"type":"computer.ink","tool":"pen","points":[],"color":1}, {"type":"computer.ink","tool":"pen","points":[1]}
]"#;

/// Plan 8.5, M8: each case is decoded `Invalid` (not unknown, so not just unadvertised) and answered
/// `failed/invalid_command`; the batch and the session go on. The Python port's
/// `validate_command_args` cases are here too.
#[test]
fn every_command_refusal_fails_only_itself_as_invalid_command() {
    let cases: Vec<Value> = serde_json::from_str(REFUSALS).unwrap();
    let mut arena: Box<BumpArena<65_536>> = Box::default();
    for c in &cases {
        let In::Commands(b) = decode_text(&batch(1, &[("x", c.clone())], None), &mut arena).unwrap() else { panic!("{c}") };
        assert!(matches!(b.updates.get(&arena, 0).unwrap().command, Some(Command::Invalid { .. })), "{c}");
        arena.reset();
    }
    let mut s = open();
    let names: Vec<String> = (0..cases.len()).map(|i| format!("c{i}")).collect();
    for (i, c) in cases.iter().enumerate() {
        send(&mut s, i as u64 + 1, 2_000 + 20 * i as u64, &[(&names[i], c.clone())]);
    }
    send(&mut s, cases.len() as u64 + 1, 3_200, &[("good", press("a")), ("prefix", json!({"type": "move", "x": {"absolute": 1}}))]);
    s.run_until(ms(3_400));
    let mut want: Vec<_> = names.iter().map(|n| not_ok(n, ResultStatus::Failed, ResultCode::InvalidCommand)).collect();
    want.extend([ok("good"), not_ok("prefix", ResultStatus::Failed, ResultCode::InvalidCommand)]);
    assert_eq!(ids(s.sent()), want);
    assert_eq!(s.schedule().phase(), Phase::Open);
}

#[test]
fn a_malformed_or_unadvertised_command_fails_only_itself() {
    let mut s = open();
    let cmds = [
        ("bad", json!({"type": "computer.press"})),
        ("unknown", json!({"type": "computer.teleport"})),
        ("canvas", json!({"type": "computer.canvas.list"})),
        ("rect", json!({"type": "computer.rect", "points": ["1,1", "2,2"]})),
        ("good", press("a")),
    ];
    send(&mut s, 1, 2_000, &cmds);
    s.run_until(ms(2_100));
    let invalid = |id| not_ok(id, ResultStatus::Failed, ResultCode::InvalidCommand);
    assert_eq!(ids(s.sent()), [invalid("bad"), invalid("unknown"), invalid("canvas"), invalid("rect"), ok("good")]);
    let errors: Vec<Value> = wire_texts(s.sent()).into_iter().filter(|v| v["type"] == "client.error").collect();
    assert_eq!(errors.len(), 4);
    assert!(errors.iter().all(|e| e["message"] == "Invalid Skydive command."), "{errors:?}");
    assert_o3(s.sent());
}

#[test]
fn an_executor_failure_reports_its_code_and_a_client_error() {
    let mut s = open();
    let id = IdStr::new("cmd:1").unwrap();
    s.executor.as_mut().unwrap().script.push(Scripted { id, status: ResultStatus::Failed, code: None });
    send(&mut s, 1, 2_000, &[("cmd:1", press("a")), ("cmd:2", press("b"))]);
    s.run_until(ms(2_100));
    assert_eq!(ids(s.sent()), [not_ok("cmd:1", ResultStatus::Failed, ResultCode::ExecutionFailed), ok("cmd:2")]);
    let outs = wires(s.sent());
    assert!(matches!(outs[1], Out::ClientError(ClientError { command_id: Some(c), .. }) if c == id));
}

#[test]
fn ink_draws_and_completes_at_once_and_annotations_clear() {
    let mut s = open();
    let cmds = [
        ("ink", json!({"type": "computer.ink", "tool": "text1", "points": ["350,185"], "text": "hi"})),
        ("clear", json!({"type": "computer.annotations.clear"})),
    ];
    send(&mut s, 1, 2_000, &cmds);
    s.run_until(ms(2_005));
    assert_eq!(ids(s.sent()), [ok("ink"), ok("clear")]);
    let shown: Vec<_> = s.overlay.shown.iter().map(|(_, e)| matches!(e, Effect::Draw(..))).collect();
    assert_eq!(shown, [true, false]);
}

#[test]
fn live_annotations_are_answered_at_hand_off_and_fail_only_when_refused() {
    let mut s = open();
    s.executor = None;
    s.schedule_mut().require_overlay_ack();
    let cmds = [
        ("ink", json!({"type":"computer.ink","tool":"pen","points":["30,40","55,47"]})),
        ("clear", json!({"type":"computer.annotations.clear"})),
    ];
    send(&mut s, 1, 2_000, &cmds);
    s.run_until(ms(2_000));
    assert!(ids(s.sent()).is_empty(), "answered once a refused hand-off would have come back");
    let report = |id, status, at| ExecReport { id: IdStr::new(id).unwrap(), status, code: None, held: HeldKeys::new(), at: ms(at) };
    // The loop could not hand the clear to the overlay; an executor report cannot end a drawing.
    s.push(ms(2_000), InputKind::OverlayRefused(report("clear", ResultStatus::Failed, 2_000)));
    s.push(ms(2_000), InputKind::ExecReport(report("ink", ResultStatus::Failed, 2_000)));
    s.run_until(ms(2_005));
    let answered = [ok("ink"), not_ok("clear", ResultStatus::Failed, ResultCode::ExecutionFailed)];
    assert_eq!(ids(s.sent()), answered);
    // The overlay's presentation report, even a failure, is measured only.
    s.push(ms(2_010), InputKind::OverlayReport(report("ink", ResultStatus::Failed, 2_010)));
    s.run_until(ms(2_015));
    assert_eq!(ids(s.sent()), answered);
    assert_o3(s.sent());
}

#[test]
fn real_input_interrupts_the_command_in_flight_and_the_rest_of_its_batch_only() {
    let mut s = open();
    s.executor.as_mut().unwrap().delay_ns = 100_000_000;
    send(&mut s, 1, 2_000, &[("a1", press("a")), ("a2", json!({"type": "computer.sleep", "ms": 10})), ("a3", press("b"))]);
    send(&mut s, 2, 2_010, &[("b1", json!({"type": "computer.sleep", "ms": 10})), ("b2", press("c"))]);
    s.push(ms(2_050), key_input(2_050, PhysicalKind::Motion));
    s.run_until(ms(3_000));
    let user = |id| not_ok(id, ResultStatus::Interrupted, ResultCode::UserInput);
    // b1 is not a desktop command and runs; b2 needs the desktop while input is pending only if it
    // is dispatched before the frame that clears it.
    let got = ids(s.sent());
    assert_eq!(&got[..4], [user("a1"), user("a2"), user("a3"), ok("b1")]);
    assert_eq!(got.len(), 5);
    let nacks: Vec<Value> = wire_texts(s.sent()).into_iter().filter(|v| v["type"] == "computer.input.nack").collect();
    assert_eq!(nacks.len(), 1, "one frame passed with the input new");
    assert!(nacks[0]["nack"].as_str().unwrap().starts_with("NACK user-input scope=keyboard since=2.050000"));
    check(&s);
}

#[test]
fn a_held_key_keeps_desktop_commands_interrupted_and_a_quiet_period_delays_the_next() {
    let mut s = open_with(QuietPeriods { pointer_ms: 0, keyboard_ms: 200, click_ms: 0 });
    s.push(ms(2_000), key_input(2_000, PhysicalKind::Down));
    send(&mut s, 1, 2_100, &[("held", press("a"))]);
    s.push(ms(2_300), key_input(2_300, PhysicalKind::Up));
    send(&mut s, 2, 2_400, &[("after", press("b"))]);
    s.run_until(ms(3_000));
    let r = results(s.sent());
    assert_eq!(r[0].1.0, "held");
    assert_eq!((r[0].1.1, r[0].1.2), (ResultStatus::Interrupted, Some(ResultCode::UserInput)));
    // The release arrives with the frame at ~2 300, so that frame is not quiet; the next (~2 333)
    // ends the pending input; the 200 ms keyboard quiet period then holds "after" (ready at 2 400)
    // until ~2 535 (+ the 2 ms executor).
    let (t, ref after) = r[1];
    assert_eq!(after.0, "after");
    assert!(t >= ms(2_533) && t <= ms(2_545), "{t:?}");
    let nacks = wire_texts(s.sent()).into_iter().filter(|v| v["type"] == "computer.input.nack").count();
    assert!(nacks >= 9, "one per frame while held: {nacks}");
    check(&s);
}

#[test]
fn inspect_times_out_3_s_after_ready_and_a_second_one_is_skipped() {
    let mut s = open();
    send(&mut s, 1, 2_000, &[("i1", json!({"type": "computer.inspect"})), ("i2", json!({"type": "computer.inspect"}))]);
    // Starts over 60 s ahead and over 50 ms before the command are ignored (gaps a simpler client leaves open).
    s.push_text(ms(2_100), &json!({"type": "computer.inspect.started", "input_video_capture_ntp_ms": ntp(64_000)}).to_string());
    s.push_text(ms(2_110), &json!({"type": "computer.inspect.started", "input_video_capture_ntp_ms": ntp(1_900)}).to_string());
    s.run_until(ms(6_000));
    let r = results(s.sent());
    assert_eq!(r[0].1, ("i2".to_owned(), ResultStatus::Skipped, Some(ResultCode::InspectionPending), None));
    assert_eq!(r[1].1, ("i1".to_owned(), ResultStatus::Failed, Some(ResultCode::InspectionTimeout), None));
    assert!((ms(5_000)..=ms(5_005)).contains(&r[1].0), "{:?}", r[1].0);
    assert_o3(s.sent());
}

#[test]
fn confirm_elapses_continues_or_is_cancelled() {
    let mut s = open();
    send(&mut s, 1, 2_000, &[("short", json!({"type": "computer.confirm", "at": [350.0, 300.0], "ms": 400, "action": "short review"}))]);
    s.run_until(ms(2_500));
    s.overlay.continue_after_ns = Some(200_000_000);
    send(&mut s, 2, 3_000, &[("long", json!({"type": "computer.confirm", "at": [0, 0], "ms": 5000, "action": "long review"}))]);
    s.run_until(ms(3_500));
    s.overlay.continue_after_ns = None;
    send(&mut s, 3, 4_000, &[("third", json!({"type": "computer.confirm", "at": [0, 0], "ms": 5000, "action": "a"}))]);
    send(&mut s, 4, 4_100, &[("cancel", json!({"type": "computer.confirm.cancel"}))]);
    s.run_until(ms(5_000));
    let r: Vec<_> = results(s.sent()).into_iter().map(|(t, r)| (t, r.0, r.1, r.2, r.3)).collect();
    let elapsed = Some(ReviewOutcome::Elapsed);
    assert_eq!((r[0].1.as_str(), r[0].2, r[0].4), ("short", ResultStatus::Succeeded, elapsed));
    assert!((ms(2_400)..=ms(2_405)).contains(&r[0].0));
    assert_eq!((r[1].1.as_str(), r[1].4), ("long", Some(ReviewOutcome::Continued)));
    assert_eq!((r[2].1.as_str(), r[2].2), ("cancel", ResultStatus::Succeeded));
    assert_eq!((r[3].1.as_str(), r[3].2, r[3].3), ("third", ResultStatus::Interrupted, Some(ResultCode::ReviewCancelled)));
    // The typed output goes out as an object.
    let texts = wire_texts(s.sent());
    let outputs: Vec<&Value> =
        texts.iter().filter(|v| v["type"] == "computer.command.results").filter_map(|v| v["results"][0].get("output")).collect();
    assert_eq!(outputs, [&json!({"review": "elapsed"}), &json!({"review": "continued"})]);
    assert_o3(s.sent());
    check(&s);
}

/// `command_latency` leaves out every confirm that was shown, however it ends: continued, elapsed,
/// or cancelled (`interrupted/review_cancelled`, which carries no review output). A shown confirm
/// is not ended by user input (Review owns it); a confirm still queued behind a desktop command
/// that input interrupts ends `interrupted/user_input` without being shown, so it waited on no one
/// and is timed, as are the cancel, the sleep and the interrupted press (spec 3.5).
#[test]
fn a_confirm_is_never_timed_however_it_ends() {
    let mut s = open();
    s.executor.as_mut().unwrap().delay_ns = 100_000_000;
    send(&mut s, 1, 2_000, &[("short", json!({"type": "computer.confirm", "at": [0, 0], "ms": 100, "action": "a"}))]);
    send(&mut s, 2, 2_500, &[("third", json!({"type": "computer.confirm", "at": [0, 0], "ms": 5000, "action": "a"}))]);
    send(&mut s, 3, 2_600, &[("cancel", json!({"type": "computer.confirm.cancel"})), ("nap", json!({"type": "computer.sleep", "ms": 20}))]);
    send(
        &mut s,
        4,
        2_700,
        &[("key", press("a")), ("queued", json!({"type": "computer.confirm", "at": [0, 0], "ms": 5000, "action": "a"}))],
    );
    s.push(ms(2_750), key_input(2_750, PhysicalKind::Motion));
    s.run_until(ms(3_000));
    let r: Vec<_> = results(s.sent()).into_iter().map(|(_, r)| (r.0, r.1, r.2, r.3)).collect();
    let user = |id: &str| (id.to_owned(), ResultStatus::Interrupted, Some(ResultCode::UserInput), None);
    assert_eq!(r.len(), 6, "{r:?}");
    assert!(r.contains(&("third".to_owned(), ResultStatus::Interrupted, Some(ResultCode::ReviewCancelled), None)), "{r:?}");
    assert!(r.contains(&user("key")) && r.contains(&user("queued")), "{r:?}");
    let m = s.schedule().metrics();
    assert_eq!(m.command_latency.count(), 4, "the cancel, the sleep, the press and the unshown confirm: {r:?}");
    assert_eq!(m.results.total(), 6);
    check(&s);
}

/// Three confirms in one batch: Commands' review lane holds two, so the first is evicted there and
/// never shown; the second is shown, then replaced by the third in Review. Both end
/// `interrupted/review_cancelled` with no output (spec 6.4, O-S3).
#[test]
fn a_confirm_evicted_from_the_full_review_lane_is_review_cancelled_without_being_shown() {
    let mut s = open();
    let confirm = |n: u64| json!({"type": "computer.confirm", "at": [0, 0], "ms": 5000 + n, "action": "check"});
    send(&mut s, 1, 2_000, &[("r1", confirm(1)), ("r2", confirm(2)), ("r3", confirm(3))]);
    s.run_until(ms(2_100));
    let cancelled = |id| not_ok(id, ResultStatus::Interrupted, ResultCode::ReviewCancelled);
    assert_eq!(ids(s.sent()), [cancelled("r1"), cancelled("r2")]);
    let shown: Vec<MonoTime> = s
        .sent()
        .iter()
        .filter_map(|(_, e)| match e {
            portos_skydive_core::sim::Sent::Effect(Effect::ShowReview { until, .. }) => Some(*until),
            _ => None,
        })
        .collect();
    assert_eq!(shown.len(), 2, "r1 never reached Review: {shown:?}");
    let outputs: Vec<Value> = wire_texts(s.sent()).into_iter().filter_map(|v| v["results"][0].get("output").cloned()).collect();
    assert!(outputs.is_empty(), "no output: {outputs:?}");
    check(&s);
}

#[test]
fn safety_reports_the_wait_and_tools_are_undeclared() {
    let mut s = open();
    s.push_text(ms(2_000), r#"{"type":"computer.safety.started","check_id":"chk"}"#);
    s.push_text(ms(2_100), r#"{"type":"computer.safety.started","check_id":"chk"}"#);
    s.push_text(ms(2_250), r#"{"type":"computer.safety.finished","check_id":"chk","outcome":"allowed"}"#);
    s.push_text(ms(2_300), r#"{"type":"computer.safety.finished","check_id":"other","outcome":"allowed"}"#);
    s.push_text(ms(2_400), r#"{"type":"tool.call","call_id":"call_1","name":"anything"}"#);
    s.run_until(ms(2_500));
    let outs = wires(s.sent());
    assert!(matches!(outs[0], Out::Telemetry(TelemetryRecord::Guardian { client_wait_ms: 250, .. })), "{outs:?}");
    assert!(matches!(outs[1], Out::ToolResult { status: ToolStatus::Failed, .. }));
    assert_eq!(outs.len(), 2, "the unmatched finished sends nothing");
    assert_eq!(wire_texts(s.sent())[1]["output"], "Tool not declared by Skydive.");
}

#[test]
fn user_text_goes_out_and_its_receipt_matches_the_event_id() {
    let mut s = open();
    s.push_user_text(ms(2_000), "hello", TextSource::Typed);
    s.push_user_text(ms(2_000), "", TextSource::Typed);
    s.push_user_text(ms(2_000), &"x".repeat(8_193), TextSource::SpokenSummary);
    s.run_until(ms(2_005));
    let texts = wire_texts(s.sent());
    assert_eq!(texts.len(), 1);
    assert_eq!(
        (texts[0]["type"].as_str(), texts[0]["text"].as_str(), texts[0]["source"].as_str()),
        (Some("input.text.append"), Some("hello"), Some("typed"))
    );
    let event_id = texts[0]["event_id"].as_str().unwrap().to_owned();
    assert_eq!(texts[0]["submission_id"].as_str(), Some(event_id.as_str()));
    let accepted = |client: &str, sub: Option<&str>| {
        let mut v = json!({"type": "input.accepted", "delivery": "inference_transport", "client_event_id": client});
        if let Some(sub) = sub {
            v["submission_id"] = json!(sub);
        }
        v.to_string()
    };
    s.push_text(ms(2_100), &accepted(&event_id, Some("someone-else")));
    s.push_text(ms(2_110), &accepted("evt:64", None));
    s.push_text(ms(2_120), &accepted(&event_id, Some(&event_id)));
    s.push_text(ms(2_130), &accepted("nobody", Some("nobody")));
    s.run_until(ms(2_200));
    let c = s.schedule().text_input();
    assert_eq!((c.sent, c.dropped, c.mismatched, c.other_receipts, c.accepted, c.unexpected), (1, 2, 1, 1, 1, 1));
    assert_eq!(s.schedule().phase(), Phase::Open);
}

/// When a trace line happened on the sim's clock: the recording's `dt_ms` counts from the offer,
/// and the sim's offer is at 1 000 ms.
fn trace_at(l: &Value) -> u64 {
    1_000 + l["dt_ms"].as_f64().unwrap().round() as u64
}

/// The message a trace line recorded, undoing the trace normalizer: the type, `tools` for
/// `tools_count`, a capture 50 ms before arrival for `has_capture_ts`, `preview` for `has_preview`.
fn trace_message(l: &Value) -> String {
    let mut msg = l["data"].clone();
    msg["type"] = l["type"].clone();
    if let Some(session) = msg.get_mut("session").and_then(Value::as_object_mut) {
        let tools = session.remove("tools_count").and_then(|v| v.as_u64()).unwrap_or(0);
        session.insert("tools".into(), Value::Array((0..tools).map(|_| json!({})).collect()));
    }
    for u in msg.get_mut("updates").and_then(Value::as_array_mut).into_iter().flatten() {
        let u = u.as_object_mut().unwrap();
        if u.remove("has_capture_ts") == Some(Value::Bool(true)) {
            u.insert("input_video_capture_ntp_ms".into(), json!(ntp(trace_at(l)) - 50));
        }
        if u.remove("has_preview") == Some(Value::Bool(true)) {
            u.insert("preview".into(), json!({}));
        }
        if let Some(c) = u.get_mut("command").and_then(Value::as_object_mut) {
            c.remove("points_count");
        }
    }
    msg.to_string()
}

/// Feeds the trace's inbound messages and user text to `s`; returns the results it recorded.
fn feed_trace(s: &mut Sim, lines: &[Value]) -> Vec<(String, String, Option<String>)> {
    let mut want = Vec::new();
    for l in lines {
        let t = trace_at(l);
        match (l["signal"].as_str().unwrap_or(""), l["type"].as_str().unwrap_or("")) {
            ("client_in", "session.created") => {
                s.push(ms(t - 1), InputKind::DcOpen);
                s.push_text(ms(t), &trace_message(l));
            }
            ("client_in", "computer.commands" | "input.accepted") => {
                s.push_text(ms(t), &trace_message(l));
            }
            ("client_out", "input.text.append") => {
                s.push_user_text(ms(t - 1), l["data"]["text"].as_str().unwrap_or("typed"), TextSource::Typed);
            }
            ("client_out", "computer.command.results") => {
                for r in l["data"]["results"].as_array().unwrap() {
                    let (id, status) = (r["command_id"].as_str().unwrap().to_owned(), r["status"].as_str().unwrap().to_owned());
                    want.push((id, status, r["code"].as_str().map(str::to_owned)));
                }
            }
            _ => {}
        }
    }
    want
}

#[test]
fn piano_151_replay_gives_the_goldens_15_results_in_order() {
    let Some(text) = support::private_goldens::read("piano/recordings/real-server-piano-151/client-trace.jsonl") else { return };
    let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let mut cfg = cfg(QuietPeriods::default());
    cfg.lifecycle.expect =
        SessionExpect { ids: None, window_index: 0, revision: Some(Revision(11_144)), history_number: Some(151), history: None };
    let mut s = Sim::new(cfg, ms(1_000), NtpMs(NTP0));
    s.capture = Some(FakeCapture::new(ms(1_000), Epoch(1)));
    let want = feed_trace(&mut s, &lines);
    s.run_until(ms(lines.iter().map(trace_at).max().unwrap() + 1_000));
    let got: Vec<_> = results(s.sent())
        .into_iter()
        .map(|(_, (id, st, code, _))| (id, st.as_str().to_owned(), code.map(|c| c.as_str().to_owned())))
        .collect();
    assert_eq!(want.len(), 15);
    assert_eq!(got, want);
    assert_o3(s.sent());
    assert_eq!(s.schedule().phase(), Phase::Open);
    check(&s);
}

#[test]
fn a_point_outside_the_picture_is_an_invalid_command() {
    let mut s = open();
    let id = IdStr::new("far").unwrap();
    s.executor.as_mut().unwrap().script.push(Scripted { id, status: ResultStatus::Failed, code: Some(ResultCode::InvalidCommand) });
    send(&mut s, 1, 2_000, &[("far", json!({"type": "computer.move", "x": 5000, "y": 5000}))]);
    s.run_until(ms(2_100));
    assert_eq!(ids(s.sent()), [not_ok("far", ResultStatus::Failed, ResultCode::InvalidCommand)]);
    let errors = client_errors(s.sent());
    assert_eq!((errors.len(), errors[0]["message"].as_str()), (1, Some("Invalid Skydive command.")));
}

#[test]
fn after_a_display_change_the_next_text_carries_the_reference_sentence_once() {
    use portos_skydive_core::input::DisplayEpoch;
    use portos_skydive_core::systems::text_input::DISPLAY_CHANGED;
    let mut s = open();
    s.push(ms(2_000), InputKind::DisplayEpoch(DisplayEpoch(Epoch(2))));
    s.push_user_text(ms(2_100), "go on", TextSource::Typed);
    s.push_user_text(ms(2_200), "and again", TextSource::Typed);
    s.run_until(ms(2_300));
    let texts: Vec<String> = wire_texts(s.sent()).iter().map(|v| v["text"].as_str().unwrap().to_owned()).collect();
    assert_eq!(texts, [format!("go on\n\n{DISPLAY_CHANGED}"), "and again".to_owned()]);
    assert!(DISPLAY_CHANGED.starts_with("The screen you see has changed to a different display."));
}

#[test]
fn a_display_change_in_the_same_tick_as_user_text_puts_the_sentence_on_that_text() {
    use portos_skydive_core::input::DisplayEpoch;
    use portos_skydive_core::systems::text_input::DISPLAY_CHANGED;
    let mut s = open();
    s.push(ms(2_000), InputKind::DisplayEpoch(DisplayEpoch(Epoch(2))));
    s.push_user_text(ms(2_000), "go on", TextSource::Typed);
    s.push_user_text(ms(2_100), "and again", TextSource::Typed);
    s.run_until(ms(2_200));
    let texts: Vec<String> = wire_texts(s.sent()).iter().map(|v| v["text"].as_str().unwrap().to_owned()).collect();
    assert_eq!(texts, [format!("go on\n\n{DISPLAY_CHANGED}"), "and again".to_owned()]);
}

/// `send_text_size_source_validation`: an `input.text.append` is 1..8192 UTF-8 bytes. The display
/// sentence joins a text only when the whole fits; otherwise the text goes out alone and the next
/// one that fits carries the sentence.
#[test]
fn text_with_display_notice_never_exceeds_8192_bytes() {
    use portos_skydive_core::input::DisplayEpoch;
    use portos_skydive_core::systems::text_input::DISPLAY_CHANGED;
    let mut s = open();
    s.push(ms(2_000), InputKind::DisplayEpoch(DisplayEpoch(Epoch(2))));
    s.push_user_text(ms(2_100), &"x".repeat(8_192), TextSource::Typed);
    s.push_user_text(ms(2_200), "go on", TextSource::Typed);
    s.run_until(ms(2_300));
    let texts: Vec<String> = wire_texts(s.sent()).iter().map(|v| v["text"].as_str().unwrap().to_owned()).collect();
    assert_eq!(texts, ["x".repeat(8_192), format!("go on\n\n{DISPLAY_CHANGED}")]);
    assert!(texts.iter().all(|t| t.len() <= 8_192));
}
