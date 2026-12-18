//! The schedule on the virtual clock (Task 4): routing, Lifecycle through the tick,
//! the close rule (I1), late arrivals, overrun, determinism, and the `session-new` golden replay.
#![allow(clippy::disallowed_methods, clippy::too_many_lines, clippy::unwrap_used, clippy::indexing_slicing)]

use std::fs;
use std::path::PathBuf;

use portos_skydive_core::bounded::BumpArena;
use portos_skydive_core::effects::{Effect, UiState};
use portos_skydive_core::ids::{Epoch, Revision};
use portos_skydive_core::input::bus::{CloseReason, HandshakeStage};
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::input::{InputKey, InputKind, PhysicalInput, PhysicalKind, Scope, Source};
use portos_skydive_core::schedule::SessionConfig;
use portos_skydive_core::sim::{Sent, Sim};
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::systems::lifecycle::{LifecycleConfig, SessionExpect};
use portos_skydive_core::time::{MonoTime, NtpMs};
use portos_skydive_core::wire::types::{InputNack, NackScope, Out};
use portos_skydive_core::wire::{RejectReason, decode_text};
use serde_json::{Value, json};

#[path = "support/private_goldens.rs"]
mod private_goldens;

const NTP0: u64 = 4_006_385_000_000;

fn ms(n: u64) -> MonoTime {
    MonoTime::from_ms(n)
}

/// Offer at 1 000 ms (the sim's t0), answer at 1 050 ms; expects window 0, revision 11144, history 91.
fn cfg(seed: u128) -> SessionConfig {
    SessionConfig {
        seed,
        epoch: Epoch(1),
        lifecycle: LifecycleConfig {
            t_offer: ms(1_000),
            t_answer: ms(1_050),
            expect: SessionExpect { ids: None, window_index: 0, revision: Some(Revision(11_144)), history_number: Some(91), history: None },
        },
        quiet: QuietPeriods::default(),
    }
}

fn sim(seed: u128) -> Sim {
    Sim::new(cfg(seed), ms(1_000), NtpMs(NTP0))
}

const CREATED: &str = r#"{"type":"session.created","event_id":"evt:1","session":{"id":"sess_1","state_revision":11144,"window_index":0,"history":{"number":91,"id":"hist:1"},"tools":[]}}"#;

/// Data channel at 1 131 ms, `session.created` right after; runs to 1 200 ms.
fn open(s: &mut Sim) {
    s.push(ms(1_131), InputKind::DcOpen);
    s.push_text(ms(1_131), CREATED);
    s.run_until(ms(1_200));
    assert_eq!(s.schedule().phase(), Phase::Open);
}

fn wires(sent: &[(MonoTime, Sent)]) -> Vec<Out> {
    sent.iter()
        .filter_map(|(_, e)| match e {
            Sent::Wire { out, .. } => Some(*out),
            Sent::Body { .. } | Sent::Effect(_) => None,
        })
        .collect()
}

fn texts(sent: &[(MonoTime, Sent)]) -> Vec<String> {
    sent.iter()
        .filter_map(|(_, e)| match e {
            Sent::Wire { text, .. } => Some(text.clone()),
            Sent::Body { .. } | Sent::Effect(_) => None,
        })
        .collect()
}

fn ui(sent: &[(MonoTime, Sent)]) -> Vec<UiState> {
    sent.iter()
        .filter_map(|(_, e)| match e {
            Sent::Effect(Effect::UiState(u)) => Some(*u),
            Sent::Wire { .. } | Sent::Body { .. } | Sent::Effect(_) => None,
        })
        .collect()
}

fn pointer(at: u64) -> InputKind {
    InputKind::Physical(PhysicalInput { scope: Scope::Pointer, kind: PhysicalKind::Motion, at: ms(at) })
}

// ---------------------------------------------------------------------------------------------
// Acceptance: the first two lines of `session-new`
// ---------------------------------------------------------------------------------------------

#[test]
fn session_new_replay_produces_the_golden_startup_telemetry() {
    let Some(text) = private_goldens::read("session-new/recordings/local-echo-speech-run5/client-trace.jsonl") else { return };
    let mut lines = text.lines().map(|l| serde_json::from_str::<Value>(l).unwrap());
    let (created, startup) = (lines.next().unwrap(), lines.next().unwrap());
    assert_eq!((created["signal"].as_str(), created["type"].as_str()), (Some("client_in"), Some("session.created")));
    assert_eq!((startup["signal"].as_str(), startup["type"].as_str()), (Some("client_out"), Some("telemetry.report")));

    // Undo the trace normalizer for this line: the message type, and `tools_count` for `tools`.
    let mut msg = created["data"].clone();
    msg["type"] = json!("session.created");
    let session = msg["session"].as_object_mut().unwrap();
    let tools = session.remove("tools_count").unwrap().as_u64().unwrap();
    session.insert("tools".into(), Value::Array((0..tools).map(|_| json!({})).collect()));

    // The recording: offer at t0, data channel 131 ms later, `session.created` under 1 ms after that.
    let mut s = sim(7);
    s.push(ms(1_131), InputKind::DcOpen);
    s.push_text(MonoTime(1_131_400_000), &msg.to_string());
    s.run_until(ms(1_200));

    let sent = texts(s.sent());
    assert_eq!(sent.len(), 1, "{sent:?}");
    let mut got: Value = serde_json::from_str(&sent[0]).unwrap();
    let mut want = startup["data"].clone();
    want["type"] = json!("telemetry.report");
    // Ignore ids and times: the event id, and the record's NTP observation.
    want["event_id"] = got["event_id"].clone();
    got["records"][0]["observed_at_ntp_ms"] = json!("<ntp>");
    // Drop drop-2's `*_class` annotation (the value's class is asserted in wire_goldens.rs).
    want["records"][0].as_object_mut().unwrap().remove("observed_at_ntp_ms_class");
    assert_eq!(got, want);
    let session = s.schedule().session().unwrap();
    assert_eq!((session.session_id.as_str(), session.revision, session.history_number), ("<session>", Some(Revision(11_144)), Some(91)));
}

// ---------------------------------------------------------------------------------------------
// Lifecycle through the tick (spec 6.1)
// ---------------------------------------------------------------------------------------------

#[test]
fn startup_telemetry_is_the_first_thing_sent_o1() {
    let mut s = sim(1);
    s.push(ms(1_131), InputKind::DcOpen);
    s.push_text(ms(1_131), CREATED);
    // Real input in the same tick: Guard's NACK would be in phase B, after phase A's telemetry.
    s.push(ms(1_131), pointer(1_131));
    s.push_mark(ms(1_131), Epoch(1), false);
    s.run_until(ms(1_135));
    let outs = wires(s.sent());
    assert!(matches!(outs.first(), Some(Out::Telemetry(_))), "{outs:?}");
    assert!(matches!(outs.get(1), Some(Out::InputNack(_))), "{outs:?}");
    assert!(matches!(s.sent().first(), Some((_, Sent::Wire { .. }))), "telemetry precedes even the UiState");
}

#[test]
fn connect_deadline_closes_8_s_after_the_answer_and_the_sim_jumps_there() {
    let mut s = sim(1);
    let ran = s.run_until(ms(60_000));
    let reason = CloseReason::HandshakeTimeout(HandshakeStage::DataChannel);
    assert_eq!((s.schedule().phase(), s.schedule().close_reason()), (Phase::Closed, Some(reason)));
    assert_eq!(s.sent().last().unwrap().0, ms(9_050));
    assert_eq!(ran, 1, "no idle ticks are run");
    assert_eq!(wires(s.sent()), Vec::<Out>::new());
}

#[test]
fn created_deadline_closes_1553_ms_after_the_data_channel() {
    let mut s = sim(1);
    s.push(ms(1_131), InputKind::DcOpen);
    s.run_until(ms(60_000));
    assert_eq!(s.schedule().close_reason(), Some(CloseReason::HandshakeTimeout(HandshakeStage::SessionCreated)));
    // 2 684 ms is not a tick boundary: the deadline fires on the first tick after it.
    assert_eq!(s.sent().last().unwrap().0, ms(2_685));
}

#[test]
fn mismatched_created_sends_session_close_and_no_telemetry() {
    let mut s = sim(1);
    s.push(ms(1_131), InputKind::DcOpen);
    s.push_text(ms(1_131), &CREATED.replace("\"window_index\":0", "\"window_index\":1"));
    s.run_until(ms(1_135));
    assert_eq!(wires(s.sent()), [Out::SessionClose]);
    assert_eq!(s.schedule().close_reason(), Some(CloseReason::ProtocolError));
}

#[test]
fn user_stop_closes_then_the_close_deadline_ends_it_with_the_local_reason() {
    let mut s = sim(1);
    open(&mut s);
    s.take_sent();
    s.push(ms(2_000), InputKind::UserStop);
    s.run_until(ms(60_000));
    assert_eq!(wires(s.sent()), [Out::SessionClose]);
    assert_eq!((s.schedule().phase(), s.schedule().close_reason()), (Phase::Closed, Some(CloseReason::UserStop)));
    assert_eq!(s.sent().last().unwrap().0, ms(4_000));
}

#[test]
fn session_closed_ends_an_open_session_with_the_server_reason_and_error_is_counted() {
    let mut s = sim(1);
    open(&mut s);
    s.push_text(ms(2_000), r#"{"type":"error","event_id":"e","error":{"type":"server_error","code":"c","message":"m"}}"#);
    s.run_until(ms(2_000));
    assert_eq!(s.schedule().phase(), Phase::Open);
    assert_eq!(s.schedule().counters().server_errors, 1);
    s.push_text(ms(2_100), r#"{"type":"session.closed","event_id":"e","reason":"idle_timeout"}"#);
    s.run_until(ms(2_100));
    assert!(matches!(s.schedule().close_reason(), Some(CloseReason::Server(Some(r))) if r.as_str() == "idle_timeout"));
}

#[test]
fn transport_lost_closes_with_connection_lost() {
    let mut s = sim(1);
    open(&mut s);
    s.push(ms(2_000), InputKind::TransportLost);
    s.run_until(ms(2_000));
    assert_eq!((s.schedule().phase(), s.schedule().close_reason()), (Phase::Closed, Some(CloseReason::ConnectionLost)));
    assert!(wires(s.sent()).iter().all(|o| *o != Out::SessionClose));
}

#[test]
fn an_unknown_event_type_closes_with_protocol_error_o_s6() {
    let mut s = sim(1);
    open(&mut s);
    s.take_sent();
    s.push_text(ms(2_000), r#"{"type":"no.such.event","event_id":"e"}"#);
    s.run_until(ms(2_000));
    assert_eq!(wires(s.sent()), [Out::SessionClose]);
    assert_eq!(s.schedule().close_reason(), Some(CloseReason::ProtocolError));
    assert_eq!(s.schedule().metrics().rejections[2], 1, "unknown_type");
}

#[test]
fn an_unknown_command_op_closes_with_protocol_error() {
    let mut s = sim(1);
    open(&mut s);
    s.take_sent();
    s.push_text(ms(2_000), r#"{"type":"computer.commands","event_id":"e","batch_seq":1,"updates":[{"op":"rewind","command_id":"c"}]}"#);
    s.run_until(ms(2_000));
    assert_eq!(wires(s.sent()), [Out::SessionClose]);
    assert_eq!(s.schedule().close_reason(), Some(CloseReason::ProtocolError));
}

#[test]
fn every_command_op_in_the_goldens_is_one_the_codec_knows() {
    assert!(command_ops_in(private_goldens::synthetic_dir()) >= 4);
    if let Some(root) = private_goldens::require() {
        let ops = command_ops_in(root);
        assert!(ops > 200, "{ops}");
    }
}

/// The command updates in every client trace under `root`; fails on an op the codec does not know.
fn command_ops_in(root: PathBuf) -> usize {
    let mut stack = vec![root];
    let mut ops = 0;
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            if p.file_name().is_none_or(|n| n != "client-trace.jsonl") {
                continue;
            }
            for line in fs::read_to_string(&p).unwrap().lines() {
                let v: Value = serde_json::from_str(line).unwrap();
                if v["signal"] != "client_in" || v["type"] != "computer.commands" {
                    continue;
                }
                let mut msg = v["data"].clone();
                msg["type"] = json!("computer.commands");
                ops += msg["updates"].as_array().map_or(0, Vec::len);
                let mut arena = Box::new(BumpArena::<65_536>::new());
                if let Err(r) = decode_text(&msg.to_string(), &mut *arena) {
                    assert_ne!(r.reason, RejectReason::UnknownOp, "{}: {line}", p.display());
                }
            }
        }
    }
    ops
}

#[test]
fn inputs_before_the_handshake_are_counted_not_closed() {
    let mut s = sim(1);
    s.push(ms(1_100), pointer(1_100));
    s.push(ms(1_131), InputKind::DcOpen);
    s.push_text(ms(1_140), r#"{"type":"tool.call","event_id":"e","call_id":"c"}"#);
    s.push_text(ms(1_140), r#"{"type":"computer.label.updated","event_id":"e","label_id":"L"}"#);
    s.push_text(ms(1_150), CREATED);
    s.run_until(ms(1_200));
    assert_eq!(s.schedule().phase(), Phase::Open);
    assert_eq!((s.schedule().metrics().rejections[0], s.schedule().counters().labels), (2, 1));
    // The pointer input never reached Guard, so nothing is paused.
    assert!(ui(s.sent()).iter().all(|u| !u.paused));
}

#[test]
fn ui_state_follows_every_phase_change() {
    let mut s = sim(1);
    s.push_user_text(ms(1_020), "early", portos_skydive_core::wire::types::TextSource::Typed);
    s.push(ms(1_131), InputKind::DcOpen);
    s.push_text(ms(1_140), CREATED);
    s.push(ms(2_000), InputKind::Hangup);
    s.run_until(ms(60_000));
    let phases: Vec<Phase> = ui(s.sent()).iter().map(|u| u.phase).collect();
    assert_eq!(phases, [Phase::Connecting, Phase::AwaitingCreated, Phase::Open, Phase::Closing, Phase::Closed]);
    assert_eq!(ui(s.sent()).last().unwrap().reason, Some(CloseReason::Hangup));
}

// ---------------------------------------------------------------------------------------------
// The close rule (I1, O7)
// ---------------------------------------------------------------------------------------------

#[test]
fn nothing_after_session_close_even_from_a_system_that_emits_later_in_the_tick() {
    let mut s = sim(1);
    open(&mut s);
    s.push(ms(2_000), pointer(2_000));
    s.run_until(ms(2_000));
    s.take_sent();

    // One tick: a newer frame (Guard NACKs, before Lifecycle), the user stops (Lifecycle closes), and
    // a system that emits after Lifecycle's update.
    s.push_mark(ms(2_010), Epoch(1), false);
    s.push(ms(2_010), InputKind::UserStop);
    s.schedule_mut().emit_after_lifecycle(Effect::Wire(Out::SessionClose));
    s.tick_at(ms(2_010));
    let outs = wires(s.sent());
    assert!(matches!(outs.as_slice(), [Out::InputNack(_), Out::SessionClose]), "earlier in the tick is sent, later is not: {outs:?}");
    assert!(matches!(s.sent().last(), Some((_, Sent::Effect(Effect::UiState(u)))) if u.phase == Phase::Closing));

    // Later ticks: still nothing, wire or not.
    s.schedule_mut().emit_after_lifecycle(Effect::ClearAnnotations);
    s.push(ms(2_012), pointer(2_012));
    s.push_mark(ms(2_015), Epoch(1), false);
    s.tick_at(ms(2_015));
    assert_eq!(wires(s.sent()).len(), 2);
    assert!(!s.sent().iter().any(|(_, e)| *e == Sent::Effect(Effect::ClearAnnotations)));
    // The hook's close, the second tick's NACK for the newer frame, and the hook's ClearAnnotations
    // (a local clean-up such as ReleaseAll or HideReview would pass).
    assert_eq!(s.schedule().counters().dropped_after_close, 3);
}

// ---------------------------------------------------------------------------------------------
// Phase A: order, late arrivals
// ---------------------------------------------------------------------------------------------

#[test]
fn a_late_arrival_is_applied_next_tick_ahead_of_newer_inputs() {
    let mut s = sim(1);
    open(&mut s);
    s.tick_at(ms(2_000));
    let late = s.push_late(ms(1_998), ms(2_003), pointer(1_998));
    let newer = s.push(ms(2_004), InputKind::ReviewContinue(1));
    s.push(ms(2_004), InputKind::Physical(PhysicalInput { scope: Scope::Keyboard, kind: PhysicalKind::Motion, at: ms(2_004) }));
    s.tick_at(ms(2_005));
    let applied: Vec<InputKey> = s.schedule().applied().collect();
    let tail = &applied[applied.len() - 3..];
    assert_eq!(tail[0], InputKey { stamp: ms(1_998), source: Source::Hooks, seq: late });
    assert_eq!(tail[1], InputKey { stamp: ms(2_004), source: Source::Hooks, seq: newer });
    assert_eq!(tail[2].stamp, ms(2_004));
}

#[test]
fn inputs_stamped_after_now_wait_for_their_tick() {
    let mut s = sim(1);
    open(&mut s);
    // Handed over early (the driver drains everything), stamped later.
    s.push_late(ms(2_012), ms(2_000), InputKind::ReviewContinue(1));
    s.tick_at(ms(2_000));
    assert_eq!(s.schedule().buffered(), 1);
    assert_eq!(s.schedule().deadline(), Some(ms(2_012)));
    s.run_until(ms(2_100));
    assert_eq!(s.schedule().buffered(), 0);
    assert_eq!(s.schedule().applied().last().unwrap().stamp, ms(2_012));
}

#[test]
fn two_large_batches_in_one_tick_close_with_client_overloaded() {
    let mut s = sim(1);
    open(&mut s);
    s.take_sent();
    // 250 updates decode to 250 x 144 bytes = 36 000 bytes of records: one fits the 64 KiB decode
    // arena, two do not. (Previews, so the first batch queues no commands.)
    let batch = |seq: u32| {
        let ups: Vec<String> = (0..250).map(|i| format!(r#"{{"op":"begin","command_id":"c{seq}_{i}"}}"#)).collect();
        format!(r#"{{"type":"computer.commands","event_id":"e","batch_seq":{seq},"updates":[{}]}}"#, ups.join(","))
    };
    s.push_text(ms(2_000), &batch(1));
    s.run_until(ms(2_000));
    assert_eq!(s.schedule().phase(), Phase::Open, "one large batch fits");
    s.push_text(ms(2_010), &batch(2));
    s.push_text(ms(2_010), &batch(3));
    s.run_until(ms(2_010));
    assert_eq!(wires(s.sent()), [Out::SessionClose]);
    assert_eq!(
        s.schedule().close_reason(),
        Some(CloseReason::ClientOverloaded(portos_skydive_core::overflow::Overflow::at(
            portos_skydive_core::overflow::OverflowSource::WireArena,
            65_536,
            36_000
        )))
    );
}

#[test]
fn texts_past_the_holding_buffer_wait_in_the_ring_and_apply_in_order() {
    let mut s = sim(1);
    open(&mut s);
    // Five ~44 KB memory.update chunks (220 KB) offered at once: more than HOLD_BYTES (128 KiB).
    // Two are held per tick; the rest wait in the transport ring (back-pressure), and nothing closes.
    let data = "QUJD".repeat(11_000);
    let mut held = Vec::new();
    for k in 0..5u64 {
        let text =
            format!(r#"{{"type":"memory.update","event_id":"e{k}","chunk":{{"update_id":"u","index":{k},"count":5,"data":"{data}"}}}}"#);
        let stamp = ms(2_000 + k);
        held.push((stamp, s.push_text(stamp, &text)));
    }
    s.run_until(ms(2_100));
    assert!(s.schedule().counters().texts_deferred > 0);
    let applied: Vec<(MonoTime, u32)> =
        s.schedule().applied().filter(|k| k.source == Source::Transport && k.stamp >= ms(2_000)).map(|k| (k.stamp, k.seq)).collect();
    assert_eq!(applied, held, "everything applied, in order, with its own stamp");
    assert_eq!(s.schedule().buffered(), 0);
    assert_eq!((s.schedule().phase(), s.schedule().close_reason()), (Phase::Open, None));
    assert_eq!(s.schedule().check(), Ok(()));
}

// ---------------------------------------------------------------------------------------------
// Overrun, determinism, event ids, the NACK text
// ---------------------------------------------------------------------------------------------

#[test]
fn an_overrun_runs_one_tick_and_replays_none() {
    let mut s = sim(1);
    open(&mut s);
    s.push(ms(2_000), InputKind::UserStop);
    s.run_until(ms(2_000));
    assert_eq!(s.schedule().deadline(), Some(ms(4_000)), "the close deadline");
    let ticks = s.schedule().counters().ticks;
    s.take_sent();
    // The loop wakes 3 ticks after the deadline.
    s.tick_at(ms(4_015));
    assert_eq!(s.schedule().counters().ticks, ticks + 1);
    assert_eq!(s.schedule().deadline(), None);
    let phases: Vec<Phase> = ui(s.sent()).iter().map(|u| u.phase).collect();
    assert_eq!(phases, [Phase::Closed], "the deadline fired once");
}

fn scenario(seed: u128) -> Vec<(MonoTime, Sent)> {
    let mut s = sim(seed);
    open(&mut s);
    for k in 0..20u64 {
        let t = 2_000 + k * 7;
        s.push(ms(t), pointer(t));
        s.push_mark(ms(t + 3), Epoch(1), k % 3 == 0);
        s.push_text(ms(t + 1), r#"{"type":"computer.label.updated","event_id":"e","label_id":"L"}"#);
    }
    s.push(ms(2_500), InputKind::UserStop);
    s.run_until(ms(60_000));
    s.take_sent()
}

#[test]
fn the_same_inputs_give_the_same_effects() {
    let a = scenario(0x1234_5678_9ABC_DEF0_0FED_CBA9_8765_4321);
    let b = scenario(0x1234_5678_9ABC_DEF0_0FED_CBA9_8765_4321);
    assert!(a.len() > 5, "{a:?}");
    assert_eq!(a, b);
    let c = scenario(5);
    assert_ne!(a, c, "event ids follow the seed");
    assert_eq!(wires(&a), wires(&c), "and nothing else does");
}

#[test]
fn phase_c_gives_every_wire_message_a_fresh_upper_case_uuid_v4() {
    let sent = scenario(9);
    let mut seen = std::collections::BTreeSet::new();
    for (_, e) in &sent {
        let Sent::Wire { event_id, text, .. } = e else { continue };
        let id = event_id.as_str();
        assert!(seen.insert(id.to_string()), "unique: {id}");
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert!(matches!(&id[19..20], "8" | "9" | "A" | "B"), "{id}");
        assert!(id.chars().all(|c| c == '-' || c.is_ascii_digit() || c.is_ascii_uppercase()), "{id}");
        let v: Value = serde_json::from_str(text).unwrap();
        assert_eq!(v["event_id"].as_str(), Some(id));
    }
    assert!(seen.len() >= 3);
}

#[test]
fn guard_nack_reaches_the_wire_with_six_decimals() {
    let mut s = sim(1);
    open(&mut s);
    s.take_sent();
    s.push(ms(3_150), pointer(3_150));
    s.push(ms(3_160), pointer(3_160));
    s.push_mark(ms(3_165), Epoch(1), false);
    s.run_until(ms(3_165));
    let outs = wires(s.sent());
    let held = portos_skydive_core::wire::types::HeldKeys::new();
    assert_eq!(outs, [Out::InputNack(InputNack { scope: NackScope::Pointer, since: ms(3_150), latest: ms(3_160), held })]);
    let v: Value = serde_json::from_str(&texts(s.sent())[0]).unwrap();
    assert_eq!(v["nack"].as_str(), Some("NACK user-input scope=pointer since=3.150000 latest=3.160000"));
    // One NACK per frame: the same frame again sends nothing.
    s.push(ms(3_170), pointer(3_170));
    s.run_until(ms(3_175));
    assert_eq!(wires(s.sent()).len(), 1);
}

#[test]
fn the_fake_capture_numbers_frames_from_1() {
    let mut s = sim(1);
    assert_eq!(s.push_mark(ms(1_000), Epoch(1), false).0, 1);
    assert_eq!(s.push_mark(ms(1_005), Epoch(1), false).0, 2);
}
