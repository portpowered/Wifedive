mod ink;

use super::bus::CLOSE_TEXT;
use super::route::route_dc;
use super::*;
use crate::bounded::Full;
use crate::effects::TextAt;
use crate::ids::Revision;
use crate::input::bus::Completed;
use crate::input::bus::Interrupt;
use crate::input::{CaptureMark, DisplayEpoch, ExecReport, FrameRange, InspectSent, PhysicalInput, Scope, Source, UserText};
use crate::systems::lifecycle::SessionExpect;
use crate::time::{MonoTime, NtpMs};
use crate::wire::decode_text;
use crate::wire::types::{HeldKeys, ResultStatus, TextSource};

fn cfg() -> SessionConfig {
    SessionConfig {
        seed: 42,
        epoch: Epoch(1),
        lifecycle: LifecycleConfig {
            t_offer: MonoTime::from_ms(0),
            t_answer: MonoTime::from_ms(0),
            expect: SessionExpect { ids: None, window_index: 0, revision: None, history_number: None, history: None },
        },
        quiet: crate::systems::guard::QuietPeriods::default(),
    }
}

fn now(ms: u64) -> Now {
    Now { mono: MonoTime::from_ms(ms), ntp: NtpMs(ms) }
}

#[test]
fn order_is_the_spec_table_and_phase_b_runs_it() {
    let names: Vec<&str> = ORDER.iter().map(|s| s.plan_id()).collect();
    assert_eq!(names, ["C4", "C10", "C5", "C6", "C7", "C8", "C11", "C12", "C13", "C14", "C15", "C3"]);
    let mut s = Schedule::new(cfg());
    s.tick(now(5), [], |_| {});
    if cfg!(debug_assertions) {
        assert_eq!(s.ran().collect::<Vec<_>>(), ORDER);
    }
}

fn mark() -> CaptureMark {
    CaptureMark { seq: crate::ids::FrameSeq(1), ntp: NtpMs(1), mono: MonoTime(1), epoch: Epoch(1), inspect: false }
}

fn motion() -> PhysicalInput {
    PhysicalInput { scope: Scope::Pointer, kind: crate::input::PhysicalKind::Motion, at: MonoTime(1) }
}

fn report() -> ExecReport {
    let id = crate::ids::IdStr::new("c").unwrap();
    ExecReport { id, status: ResultStatus::Succeeded, code: None, held: HeldKeys::new(), at: MonoTime(1) }
}

/// A chunk of update `u` decoded into job slot `slot`, as the driver gives it (spec 7).
fn ready(index: u32, count: u32, slot: u32) -> InputKind {
    InputKind::ChunkReady(crate::input::ChunkReady { update_id: crate::ids::IdStr::new("u").unwrap(), index, count, len: 10, slot })
}

/// A routing row: a decoded data-channel message (as phase A routes it after decoding), or an input kind.
#[derive(Debug)]
enum Row {
    Decoded(crate::wire::types::In),
    Kind(InputKind),
}

/// An inline update with the body the reference requires.
const UPDATE: &str =
    r#"{"update_id":"u","base_revision":1,"next_task_id":1,"tasks":[],"delete_task_ids":[],"files":[],"delete_file_ids":[]}"#;

#[test]
fn every_routing_row_has_its_owner() {
    let mut arena = Box::new(BumpArena::<WIRE_ARENA>::new());
    let mut dc = |text: &str| match decode_text(text, &mut arena) {
        Ok(m) => Row::Decoded(m),
        Err(r) => Row::Kind(InputKind::DcRejected(r)),
    };
    let id = r#""event_id":"e""#;
    let rows: Vec<(Row, Option<SystemId>)> = vec![
        (Row::Kind(InputKind::DcOpen), Some(SystemId::Lifecycle)),
        (Row::Kind(InputKind::TransportLost), Some(SystemId::Lifecycle)),
        (Row::Kind(InputKind::UserStop), Some(SystemId::Lifecycle)),
        (Row::Kind(InputKind::Hangup), Some(SystemId::Lifecycle)),
        (dc(&format!(r#"{{"type":"session.created",{id},"session":{{"id":"s","window_index":0}}}}"#)), Some(SystemId::Lifecycle)),
        (dc(&format!(r#"{{"type":"error",{id},"error":{{"type":"x","code":"c","message":"m"}}}}"#)), Some(SystemId::Lifecycle)),
        (dc(&format!(r#"{{"type":"session.closed",{id},"reason":"server_closed"}}"#)), Some(SystemId::Lifecycle)),
        (dc(r#"{"type":"no.such.event"}"#), Some(SystemId::Lifecycle)),
        (Row::Kind(InputKind::CaptureMark(mark())), Some(SystemId::Context)),
        (Row::Kind(InputKind::DisplayEpoch(DisplayEpoch(Epoch(2)))), Some(SystemId::Context)),
        (Row::Kind(InputKind::Physical(motion())), Some(SystemId::Guard)),
        (dc(&format!(r#"{{"type":"computer.commands",{id},"batch_seq":1,"updates":[]}}"#)), Some(SystemId::Batches)),
        (Row::Kind(InputKind::ExecReport(report())), Some(SystemId::Commands)),
        (dc(&format!(r#"{{"type":"computer.inspect.started",{id},"input_video_capture_ntp_ms":1}}"#)), Some(SystemId::Inspect)),
        (dc(&format!(r#"{{"type":"telemetry.frame",{id}}}"#)), Some(SystemId::Inspect)),
        (Row::Kind(InputKind::InspectSent(InspectSent { request: 1, capture: NtpMs(1), at: MonoTime(1) })), Some(SystemId::Inspect)),
        (Row::Kind(InputKind::ReviewContinue(1)), Some(SystemId::Review)),
        (dc(&format!(r#"{{"type":"memory.update",{id},"update":{UPDATE}}}"#)), Some(SystemId::Memory)),
        (Row::Kind(ready(0, 1, 0)), Some(SystemId::Memory)),
        (Row::Kind(InputKind::StoreCommitted(Revision(1))), Some(SystemId::Memory)),
        (Row::Kind(InputKind::StoreFailed), Some(SystemId::Memory)),
        (
            dc(&format!(r#"{{"type":"memory.history.request",{id},"origin_revision":1,"page_index":0,"stream":"gzip-binary-v1"}}"#)),
            Some(SystemId::History),
        ),
        (dc(&format!(r#"{{"type":"memory.attachment.request",{id},"transfer_id":"t","attachment_id":"a"}}"#)), Some(SystemId::History)),
        (Row::Kind(InputKind::HistoryJson { index: 0, bytes: 200 }), Some(SystemId::History)),
        (Row::Kind(InputKind::HistoryFrames(FrameRange { first: 0, count: 1 })), Some(SystemId::History)),
        (Row::Kind(InputKind::DcBuffered { free: 1, taken: 0 }), Some(SystemId::History)),
        (dc(&format!(r#"{{"type":"computer.safety.started",{id},"check_id":"c"}}"#)), Some(SystemId::Safety)),
        (dc(&format!(r#"{{"type":"computer.safety.finished",{id},"check_id":"c","outcome":"allowed"}}"#)), Some(SystemId::Safety)),
        (dc(&format!(r#"{{"type":"tool.call",{id},"call_id":"c"}}"#)), Some(SystemId::Tools)),
        (
            Row::Kind(InputKind::UserText(UserText { text: crate::bounded::TextRef(0), source: TextSource::Typed })),
            Some(SystemId::TextInput),
        ),
        (
            dc(&format!(r#"{{"type":"input.accepted",{id},"delivery":"inference_transport","client_event_id":"E"}}"#)),
            Some(SystemId::TextInput),
        ),
        (dc(&format!(r#"{{"type":"computer.label.updated",{id},"label_id":"L1"}}"#)), None),
    ];
    for (row, want) in rows {
        let got = match row {
            Row::Decoded(m) => route_dc(MonoTime(0), m, TextAt::Held(crate::bounded::TextRef(0))).owner(),
            Row::Kind(kind) => {
                assert!(!matches!(kind, InputKind::DcRejected(r) if r.reason != crate::wire::RejectReason::UnknownType), "{kind:?}");
                owner(&Input::new(MonoTime(0), 0, kind))
            }
        };
        assert_eq!(got, want, "{row:?}");
    }
}

#[test]
fn input_buf_sorts_by_stamp_source_seq_and_compacts() {
    let mut b = InputBuf::<8>::new();
    let i = |ms: u64, seq: u32, kind: InputKind| Input::new(MonoTime::from_ms(ms), seq, kind);
    b.push(i(5, 1, InputKind::UserStop)).unwrap();
    b.push(i(5, 0, InputKind::StoreCommitted(Revision(1)))).unwrap();
    b.push(i(3, 9, InputKind::Hangup)).unwrap();
    b.push(i(5, 0, InputKind::DcOpen)).unwrap();
    b.sort();
    let keys: Vec<(u64, Source, u32)> = (0..b.len()).map(|k| b.get(k).unwrap()).map(|i| (i.stamp.0 / 1_000_000, i.source, i.seq)).collect();
    assert_eq!(keys, [(3, Source::Ui, 9), (5, Source::Transport, 0), (5, Source::Store, 0), (5, Source::Ui, 1)]);
    let _ = b.take(1);
    b.compact();
    assert_eq!(b.len(), 3);
    assert_eq!(b.get(1).unwrap().source, Source::Store);
    for _ in 0..5 {
        b.push(i(1, 0, InputKind::Hangup)).unwrap();
    }
    assert_eq!(b.push(i(1, 0, InputKind::Hangup)), Err(Full));
}

#[test]
fn a_message_left_in_a_forward_lane_is_a_violation() {
    let mut s = Schedule::new(cfg());
    assert_eq!(s.lanes_empty(), Ok(()));
    s.bus.interrupts.push(Interrupt { scope: Scope::Pointer, at: MonoTime(1) });
    assert_eq!(s.lanes_empty(), Err(Violation::new("schedule", "interrupt-lane-empty-after-phase-b")));
    let _ = s.bus.interrupts.pop();
    s.bus.close.push(CloseReason::Hangup);
    assert_eq!(s.lanes_empty(), Err(Violation::new("schedule", "close-lane-empty-after-phase-b")));
    let _ = s.bus.close.take();
    let _ = s.next_tick.delivered.push(Completed {
        id: crate::ids::SlotIdx(0),
        outcome: crate::input::bus::Outcome { status: ResultStatus::Succeeded, code: None, review: None },
    });
    assert_eq!(s.lanes_empty(), Err(Violation::new("schedule", "completed-delivered-not-drained")));
}

#[test]
fn next_tick_lane_delivers_one_tick_later() {
    let mut s = Schedule::new(cfg());
    let c = Completed {
        id: crate::ids::SlotIdx(3),
        outcome: crate::input::bus::Outcome { status: ResultStatus::Succeeded, code: None, review: None },
    };
    let _ = s.next_tick.staged.push(c);
    s.tick(now(0), [], |_| {});
    let _ = s.next_tick.staged.push(c);
    assert_eq!(s.deadline(), Some(MonoTime::from_ms(5)), "owed work makes the next tick due");
    s.tick(now(5), [], |_| {});
    // Delivered at the end of phase A, drained by Commands in phase B.
    assert!(s.next_tick.staged.is_empty() && s.next_tick.delivered.is_empty());
    assert_eq!(s.check(), Ok(()));
}

#[test]
fn a_full_outbox_closes_with_client_overloaded_at_the_next_tick() {
    let mut s = Schedule::new(cfg());
    for _ in 0..=crate::effects::OUTBOX_CAP {
        let _ = s.outbox.push(Effect::HideReview);
    }
    let mut sent = 0usize;
    s.tick(now(0), [], |_| sent += 1);
    assert_eq!(sent, crate::effects::OUTBOX_CAP);
    if cfg!(debug_assertions) {
        assert_eq!(s.check(), Err(Violation::new("schedule", "outbox-never-full")));
    }
    assert_eq!(s.deadline(), Some(MonoTime::from_ms(5)), "the close is owed the next tick");
    s.tick(now(5), [], |_| {});
    assert_eq!(
        (s.phase(), s.close_reason()),
        (
            Phase::Closed,
            Some(CloseReason::ClientOverloaded(crate::overflow::Overflow::full(
                crate::overflow::OverflowSource::Outbox,
                crate::effects::OUTBOX_CAP
            )))
        )
    );
}

#[test]
fn a_full_input_buffer_is_counted_and_closes_with_client_overloaded() {
    let mut s = Schedule::new(cfg());
    let inputs = (0..=INPUT_CAP).map(|k| Input::new(MonoTime::from_ms(0), u32::try_from(k).unwrap(), InputKind::ReviewContinue(1)));
    s.tick(now(0), inputs, |_| {});
    assert_eq!(s.counters().inputs_dropped, 1);
    assert_eq!(s.metrics().rejections[0], 0, "the close came first, so the rest arrived after it");
    assert_eq!(s.counters().after_close, u32::try_from(INPUT_CAP).unwrap());
    assert_eq!(
        s.close_reason(),
        Some(CloseReason::ClientOverloaded(crate::overflow::Overflow::full(crate::overflow::OverflowSource::InputBuffer, INPUT_CAP)))
    );
    assert_eq!(s.check(), Ok(()));
}

#[test]
fn a_decoded_chunk_memory_never_sees_gives_its_slot_back() {
    // Before the handshake: rejected, and the slot goes back.
    let mut s = Schedule::new(cfg());
    let mut released = Vec::new();
    s.tick(now(0), [Input::new(MonoTime(0), 0, ready(0, 1, 4))], |e| {
        if let Emitted::Effect { effect: Effect::ChunkRelease { slot }, .. } = e {
            released.push(slot);
        }
    });
    assert_eq!(released, [4]);
    assert_eq!(s.metrics().rejections.iter().sum::<u32>(), 1, "PreHandshake");

    // A full input buffer: the chunk that did not fit gives its slot back too.
    let mut s = open();
    let inputs = (0..=INPUT_CAP).map(|k| Input::new(MonoTime::from_ms(5), u32::try_from(k).unwrap(), ready(1, 2, 7)));
    let mut released = 0usize;
    s.tick(now(5), inputs, |e| released += usize::from(matches!(e, Emitted::Effect { effect: Effect::ChunkRelease { slot: 7 }, .. })));
    assert_eq!(s.counters().inputs_dropped, 1);
    assert!(released >= 1, "the dropped chunk's slot");
}

#[test]
fn decoded_chunks_wait_for_outbox_room_and_no_later_transport_input_overtakes_them() {
    let mut s = open();
    let mut inputs: Vec<Input> = (0..255u32).map(|k| Input::new(MonoTime::from_ms(5), k, ready(k, 255, k))).collect();
    let text = s.receive_text(r#"{"type":"telemetry.frame","event_id":"t"}"#).unwrap();
    inputs.push(Input::new(MonoTime::from_ms(5), 255, text));
    let mut ticks = Vec::new();
    for (k, t) in [5u64, 10, 15].into_iter().enumerate() {
        let mut puts = Vec::new();
        let mut released = 0usize;
        let batch = if k == 0 { core::mem::take(&mut inputs) } else { Vec::new() };
        s.tick(now(t), batch, |e| match e {
            Emitted::Effect { effect: Effect::ChunkPut { index, data: crate::effects::JobRef::Slot { slot, len: 10 }, .. }, .. } => {
                assert_eq!(u32::from(index), slot);
                puts.push(index);
            }
            Emitted::Effect { effect: Effect::ChunkRelease { .. }, .. } => released += 1,
            Emitted::Wire { .. } | Emitted::Body { .. } | Emitted::Effect { .. } => {}
        });
        assert_eq!(released, 0, "every chunk is put, in order");
        ticks.push((puts.len(), s.metrics().inputs[Source::Transport.rank() as usize]));
        assert_eq!(s.check(), Ok(()));
    }
    let room = crate::effects::OUTBOX_CAP - crate::effects::OUTBOX_RESERVE - (phase_a::CHUNK_EFFECTS_MAX - 1);
    assert_eq!(ticks[0].0, room, "as many as leave room for the reserve");
    assert_eq!(ticks[0].0 + ticks[1].0, 255);
    assert_eq!(ticks[2].0, 0);
    assert_eq!(usize::try_from(ticks[1].1 - ticks[0].1).unwrap(), 255 - room + 1, "the text waited behind the chunks");
}

#[test]
fn raw_text_has_no_owner_until_decoded() {
    let mut s = Schedule::new(cfg());
    let kind = s.receive_text(r#"{"type":"tool.call","call_id":"c"}"#).unwrap();
    assert!(matches!(kind, InputKind::DcText(_)));
    assert_eq!(owner(&Input::new(MonoTime(0), 0, kind)), None);
}

/// Opens the session at 0 ms: data channel and `session.created` in one tick.
fn open() -> Box<Schedule> {
    let mut s = Schedule::new(cfg());
    let created = s.receive_text(r#"{"type":"session.created","session":{"id":"s","window_index":0}}"#).unwrap();
    s.tick(now(0), [Input::new(MonoTime(0), 0, InputKind::DcOpen), Input::new(MonoTime(0), 1, created)], |_| {});
    assert_eq!(s.phase(), Phase::Open);
    s
}

#[test]
fn each_input_is_tallied_once_by_its_source() {
    let mut s = open();
    let opened = s.metrics().inputs;
    assert_eq!(opened[Source::Transport.rank() as usize], 2, "DcOpen and session.created");
    let text = s.receive_text(r#"{"type":"telemetry.frame","event_id":"t"}"#).unwrap();
    let inputs = [
        Input::new(MonoTime::from_ms(5), 0, text),
        Input::new(MonoTime::from_ms(5), 1, InputKind::DcBuffered { free: 1, taken: 0 }),
        Input::new(MonoTime::from_ms(5), 2, InputKind::CaptureMark(mark())),
        Input::new(MonoTime::from_ms(5), 3, InputKind::CaptureMark(mark())),
        Input::new(MonoTime::from_ms(5), 4, InputKind::ReviewContinue(1)),
        Input::new(MonoTime::from_ms(5), 5, InputKind::ReviewContinue(1)),
        Input::new(MonoTime::from_ms(5), 6, InputKind::ReviewContinue(1)),
    ];
    let mut sent = [0u32; Source::ALL.len()];
    for i in &inputs {
        sent[i.source.rank() as usize] += 1;
    }
    s.tick(now(5), inputs, |_| {});
    assert_eq!(s.phase(), Phase::Open);
    let m = s.metrics();
    for src in Source::ALL {
        let k = src.rank() as usize;
        assert_eq!(m.inputs[k] - opened[k], sent[k], "{src:?}");
    }
}

#[test]
fn a_full_holding_buffer_refuses_text_for_now_and_does_not_close() {
    let mut s = open();
    let big = format!(r#"{{"type":"tool.call","call_id":"c","pad":"{}"}}"#, "x".repeat(60_000));
    let a = s.receive_text(&big).unwrap();
    let b = s.receive_text(&big).unwrap();
    assert!(!s.can_accept_text(big.len()) && s.can_accept_text(HOLD_BYTES - 2 * big.len()));
    assert_eq!(s.receive_text(&big), Err(TextRefused::NotNow));
    assert_eq!(s.counters().texts_deferred, 1);
    assert_eq!(s.check(), Ok(()));
    s.tick(now(10), [Input::new(MonoTime::from_ms(6), 3, a), Input::new(MonoTime::from_ms(7), 4, b)], |_| {});
    assert_eq!((s.phase(), s.close_reason()), (Phase::Open, None), "held, not closed");
    // Applied in that tick, the held texts are freed at its end.
    assert_eq!(s.buffered(), 0);
    assert!(s.can_accept_text(big.len()));
    assert!(s.receive_text(&big).is_ok());
    assert_eq!(s.phase(), Phase::Open);
    assert_eq!(s.check(), Ok(()));
}

#[test]
fn offering_text_after_a_refusal_before_the_next_tick_is_refused_and_a_violation() {
    let mut s = open();
    let big = format!(r#"{{"type":"tool.call","call_id":"c","pad":"{}"}}"#, "x".repeat(60_000));
    let held = [s.receive_text(&big).unwrap(), s.receive_text(&big).unwrap()];
    assert_eq!(s.receive_text(&big), Err(TextRefused::NotNow));
    let small = r#"{"type":"tool.call","call_id":"d"}"#;
    assert!(s.can_accept_text(small.len()));
    // A driver that skips the refused text and offers the next one would reorder them.
    assert_eq!(s.receive_text(small), Err(TextRefused::NotNow), "refused until the next tick");
    if cfg!(debug_assertions) {
        assert_eq!(s.check(), Err(Violation::new("schedule", "receive-text-stops-after-refusal")));
    }
    s.tick(now(10), held.map(|k| Input::new(MonoTime::from_ms(6), 3, k)), |_| {});
    assert!(s.receive_text(small).is_ok(), "the latch clears at the tick");
}

#[test]
fn a_text_over_the_event_cap_is_rejected_unheld_and_closes_protocol_error() {
    // Spec 3.2: the cap is checked before the holding buffer, so even a text larger than the whole
    // buffer closes `protocol_error`, not `client_overloaded`.
    for len in [crate::wire::EVENT_MAX + 1, HOLD_BYTES + 1] {
        let mut s = open();
        let kind = s.receive_text(&"x".repeat(len)).unwrap();
        assert_eq!(kind, InputKind::DcOversized);
        assert_eq!(s.buffered(), 0, "not held");
        s.tick(now(5), [Input::new(MonoTime::from_ms(5), 0, kind)], |_| {});
        assert_eq!((s.phase(), s.close_reason()), (Phase::Closing, Some(CloseReason::ProtocolError)));
        assert_eq!(s.close_detail(), Some("Skydive event exceeds 65,536 bytes."));
    }
}

#[test]
fn phase_c_encodes_into_the_outbox_text_arena() {
    let mut s = open();
    let held = crate::wire::types::HeldKeys::new();
    let nack = Out::InputNack(crate::wire::types::InputNack {
        scope: crate::wire::types::NackScope::Pointer,
        since: MonoTime::from_ms(1),
        latest: MonoTime::from_ms(2),
        held,
    });
    s.outbox.push(Effect::Wire(nack)).unwrap();
    let mut texts = Vec::new();
    s.tick(now(5), [], |e| {
        if let Emitted::Wire { event_id, out, text } = e {
            assert_eq!(text, crate::wire::encode(&out, event_id.as_str(), &BumpArena::<1>::new()));
            texts.push(text.len());
        }
    });
    assert_eq!(texts.len(), 1);
    assert_eq!(s.outbox.arena().used(), 0, "freed after phase C");

    // A text arena too full for the message: the push is refused, the overflow recorded, and the
    // session closes.
    let fill = "y".repeat(crate::effects::OUTBOX_ARENA - 50);
    s.outbox.alloc_str(&fill).unwrap();
    assert_eq!(s.outbox.push(Effect::Wire(nack)), Err(crate::bounded::Full));
    let mut wires = 0;
    s.tick(now(10), [], |e| wires += usize::from(matches!(e, Emitted::Wire { .. })));
    assert_eq!((wires, s.counters().encode_dropped), (0, 0));
    if cfg!(debug_assertions) {
        assert_eq!(s.check(), Err(Violation::new("schedule", "outbox-never-full")));
    }
    s.tick(now(15), [], |_| {});
    assert_eq!(
        s.close_reason(),
        Some(CloseReason::ClientOverloaded(crate::overflow::Overflow::at(
            crate::overflow::OverflowSource::OutboxText,
            crate::effects::OUTBOX_ARENA,
            fill.len()
        )))
    );
}

#[test]
fn an_oversized_outbound_event_closes_with_its_encoded_size() {
    let mut s = open();
    let text = s.outbox.alloc_str(&"\u{1}".repeat(12_000)).unwrap();
    let event = Out::InputText { text, source: TextSource::Typed };
    let event_id = s.ids.next_id();
    let size = crate::wire::encode(&event, event_id.as_str(), s.outbox.arena()).len();
    let limit = crate::effects::OUTBOUND_EVENT_MAX;
    assert!(size > limit);
    assert_eq!(s.outbox.push(Effect::Wire(event)), Err(Full));
    let mut sent = false;
    s.tick(now(5), [], |e| sent |= matches!(e, Emitted::Wire { .. }));
    assert!(!sent);
    assert_eq!(s.outbox.oversized(), 1);
    s.tick(now(10), [], |_| {});
    let overflow = crate::overflow::Overflow::at(crate::overflow::OverflowSource::OutboundOversized, limit, size);
    assert_eq!(s.close_reason(), Some(CloseReason::ClientOverloaded(overflow)));
}

/// Wire sends of one tick as (event id, text).
fn tick_wires(s: &mut Schedule, t: u64) -> Vec<(EventId, Out, String)> {
    let mut sent = Vec::new();
    s.tick(now(t), [], |e| {
        if let Emitted::Wire { event_id, out, text } = e {
            sent.push((event_id, out, text.to_owned()));
        }
    });
    sent
}

#[test]
fn phase_c_encodes_arena_text_from_the_outbox_arena() {
    let mut s = open();
    let typed = "line one\n\"quoted\" \u{e9}";
    let output = "{\"ok\":true}";
    let text = s.outbox.alloc_str(typed).unwrap();
    let out_ref = s.outbox.alloc_str(output).unwrap();
    let input_text = |text| Out::InputText { text, source: TextSource::Typed };
    let result = |output| Out::ToolResult {
        call_id: crate::ids::IdStr::new("call_1").unwrap(),
        status: crate::wire::types::ToolStatus::Failed,
        output,
    };
    s.outbox.push(Effect::Wire(input_text(text))).unwrap();
    s.outbox.push(Effect::Wire(result(out_ref))).unwrap();
    let sent = tick_wires(&mut s, 5);
    assert_eq!(sent.len(), 2);
    // The same text in a fresh arena encodes the same way through `encode`.
    let mut same: BumpArena<64> = BumpArena::new();
    let want = [input_text(same.alloc_str(typed).unwrap()), result(same.alloc_str(output).unwrap())];
    for ((event_id, _, wire), out) in sent.iter().zip(&want) {
        assert_eq!(*wire, crate::wire::encode(out, event_id.as_str(), &same));
    }
    assert!(sent[0].2.ends_with(r#""text":"line one\n\"quoted\" é"}"#), "{}", sent[0].2);
    assert!(sent[1].2.contains(r#""output":"{\"ok\":true}""#), "{}", sent[1].2);
    assert_eq!(s.check(), Ok(()));
}

#[test]
fn after_an_encode_failure_only_session_close_goes_out_that_tick() {
    let mut s = open();
    let nack = Out::InputNack(crate::wire::types::InputNack {
        scope: crate::wire::types::NackScope::Pointer,
        since: MonoTime::from_ms(1),
        latest: MonoTime::from_ms(2),
        held: HeldKeys::new(),
    });
    // Event ids all have the same length, so this is the NACK's encoded size.
    let nack_len = crate::wire::encode(&nack, "FFFFFFFF-FFFF-4FFF-BFFF-FFFFFFFFFFFF", &BumpArena::<1>::new()).len();
    let long = s.outbox.alloc_str(&"t".repeat(1_000)).unwrap();
    let too_big = Out::InputText { text: long, source: crate::wire::types::TextSource::Typed };
    for e in [too_big, nack, Out::SessionClose] {
        s.outbox.push(Effect::Wire(e)).unwrap();
    }
    // Break the promises behind the outbox's back, leaving exactly room for the NACK: the
    // 1 000-byte text before it cannot fit.
    s.outbox.arena_mut().alloc_str(&"y".repeat(crate::effects::OUTBOX_ARENA - 1_000 - nack_len)).unwrap();
    assert_eq!(crate::effects::OUTBOX_ARENA - s.outbox.arena().used(), nack_len);
    let sent = tick_wires(&mut s, 5);
    // The text does not fit; the NACK after it would, but is not sent (no gap in order);
    // session.close is encoded on the stack and goes out.
    assert!(!sent.iter().any(|(_, o, _)| *o == nack), "the NACK that would fit is not sent");
    assert_eq!(sent.iter().map(|(_, o, _)| *o).collect::<Vec<_>>(), [Out::SessionClose]);
    assert_eq!(sent[0].2, crate::wire::encode(&Out::SessionClose, sent[0].0.as_str(), &BumpArena::<1>::new()));
    assert_eq!(s.counters().encode_dropped, 2);
    if cfg!(debug_assertions) {
        assert_eq!(s.check(), Err(Violation::new("schedule", "outbox-never-full")));
    }
}

#[test]
fn session_close_fits_its_stack_buffer() {
    let id = "FFFFFFFF-FFFF-4FFF-BFFF-FFFFFFFFFFFF";
    assert!(crate::wire::encode(&Out::SessionClose, id, &BumpArena::<1>::new()).len() <= CLOSE_TEXT);
}

#[test]
fn an_arena_reference_kept_across_ticks_is_a_violation_in_debug() {
    let mut s = open();
    let kept = s.outbox.alloc_str("from the last tick").unwrap();
    tick_wires(&mut s, 5); // phase C frees the outbox arena
    s.outbox.alloc_str("this tick's text, at the same offset").unwrap();
    s.outbox.push(Effect::Wire(Out::InputText { text: kept, source: crate::wire::types::TextSource::Typed })).unwrap();
    let sent = tick_wires(&mut s, 10);
    if cfg!(debug_assertions) {
        assert!(sent[0].2.ends_with(r#""text":""}"#), "a stale reference reads nothing: {}", sent[0].2);
        assert_eq!(s.check(), Err(Violation::new("schedule", "arena-refs-live-one-tick")));
    } else {
        assert_eq!(s.check(), Ok(()));
    }
}

#[test]
fn schedule_size_is_bounded() {
    // Spec 5.13: about 400 KiB in one box; the input buffer is a separate boxed slice.
    assert!(core::mem::size_of::<Schedule>() <= 512 * 1024, "{}", core::mem::size_of::<Schedule>());
}

#[test]
fn buffered_receipt_keeps_capture_hook_and_executor_order_and_sleep_deadline() {
    let mut s = Schedule::new(cfg());
    s.tick(now(1), [Input::new(now(1).mono, 0, InputKind::DcOpen)], |_| {});
    let created = s.receive_text(r#"{"type":"session.created","event_id":"e","session":{"id":"s","window_index":0}}"#).unwrap();
    s.tick(now(2), [Input::new(now(2).mono, 1, created)], |_| {});
    assert_eq!(s.phase(), Phase::Open);

    let batch = s
        .receive_text(
            r#"{"type":"computer.commands","event_id":"e","batch_seq":1,"updates":[
        {"op":"ready","command_id":"sleep","command":{"type":"computer.sleep","ms":300},"input_video_capture_ntp_ms":10}
    ]}"#,
        )
        .unwrap();
    let mark = CaptureMark { ntp: NtpMs(10), mono: now(10).mono, ..mark() };
    let forwarded = now(19).mono;
    let received = now(5).mono;
    let inputs = [
        Input { received: Some(received), ..Input::new(forwarded, 2, batch) },
        Input::new(now(10).mono, 0, InputKind::CaptureMark(mark)),
        Input::new(now(15).mono, 0, InputKind::Physical(motion())),
        Input::new(now(18).mono, 0, InputKind::ExecReport(report())),
    ];
    let mut receipts = Vec::new();
    s.tick_observed(
        now(20),
        inputs,
        |_| {},
        |event| {
            if let crate::latency::Decode::Start { received, .. } = event {
                receipts.push(received);
            }
            now(20).mono
        },
    );
    let order: Vec<_> = s.applied().map(|key| key.source).collect();
    assert!(order.ends_with(&[Source::Capture, Source::Hooks, Source::Executor, Source::Transport]));
    assert_eq!(receipts, [received]);
    assert_eq!(s.commands.deadline(), Some(now(319).mono));
}

#[test]
fn memory_markers_carry_the_applied_and_committed_revision_and_stamps() {
    use crate::latency::Decode;
    let mut s = open();
    let body = UPDATE.replace(r#""base_revision":1"#, r#""base_revision":0"#);
    let update = s.receive_text(&format!(r#"{{"type":"memory.update","event_id":"e1","update":{body}}}"#)).unwrap();
    let mut marks = Vec::new();
    let mut observe = |marker| {
        if let Decode::MemoryApplied { received, revision } = marker {
            marks.push(("applied", received, revision));
        }
        if let Decode::MemoryCommitted { committed, revision } = marker {
            marks.push(("committed", committed, revision));
        }
        MonoTime(0)
    };
    let received = Input { received: Some(now(3).mono), ..Input::new(now(4).mono, 1, update) };
    s.tick_observed(now(5), [received], |_| {}, &mut observe);
    s.tick_observed(now(10), [Input::new(now(8).mono, 2, InputKind::StoreFailed)], |_| {}, &mut observe);
    assert_eq!(marks, [("applied", now(3).mono, 1)], "a failed store commits nothing");

    let mut s = open();
    let update = s.receive_text(&format!(r#"{{"type":"memory.update","event_id":"e1","update":{body}}}"#)).unwrap();
    marks.clear();
    let mut observe = |marker| {
        if let Decode::MemoryCommitted { committed, revision } = marker {
            marks.push(("committed", committed, revision));
        }
        MonoTime(0)
    };
    s.tick_observed(now(5), [Input::new(now(4).mono, 1, update)], |_| {}, &mut observe);
    s.tick_observed(now(10), [Input::new(now(8).mono, 2, InputKind::StoreCommitted(Revision(1)))], |_| {}, &mut observe);
    assert_eq!(marks, [("committed", now(8).mono, 1)]);
}
