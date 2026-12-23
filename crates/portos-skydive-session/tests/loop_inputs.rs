//! What the loop feeds the core and how it answers refusals (wire Task 6): rank order, the parked
//! text, the drain budget, hooks coalescing, full rings and oversized texts.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use std::time::Instant;

use portos_skydive_core::ids::{Epoch, FrameSeq, IdStr, Revision};
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::{Assembled, CaptureMark, ExecReport, InputKind, PhysicalInput, PhysicalKind, Scope, Source};
use portos_skydive_core::schedule::INPUT_CAP;
use portos_skydive_core::sim::Sent;
use portos_skydive_core::time::{MonoTime, NtpMs};
use portos_skydive_core::wire::types::{HeldKeys, Out, RejectReason, Rejected, ResultStatus, TextSource};
use portos_skydive_session::edge::{LoopClock, UiIn};
use portos_skydive_session::rings::cap;
use portos_skydive_session::run_loop::LoopEnd;
use portos_skydive_transport::transport::Inbound;
use serde_json::json;
use support::{NTP0, START, mark, rig, update, wires};

#[test]
fn inputs_with_equal_stamps_are_applied_in_source_rank_order() {
    let mut r = rig(&[]);
    r.asleep(); // the first tick ran (nothing to do); now every send below gets the same stamp
    let t = r.clock.now();
    let report = ExecReport { id: IdStr::new("x").unwrap(), status: ResultStatus::Succeeded, code: None, held: HeldKeys::new(), at: t };
    let assembled = Assembled { assembly: 0, header: Err(Rejected::new(RejectReason::InvalidJson)) };
    let mark = CaptureMark { seq: FrameSeq(1), ntp: NtpMs(1), mono: t, epoch: Epoch(1), inspect: false };
    // Sent highest rank first, so arrival order is the reverse of rank order.
    r.tx().ui.send(UiIn::Say { text: "hi".into(), source: TextSource::Typed }).unwrap();
    r.tx().store.send(InputKind::StoreCommitted(Revision(1))).unwrap();
    r.tx().executor.send(InputKind::ExecReport(report)).unwrap();
    r.tx().hooks.send(InputKind::Physical(PhysicalInput { scope: Scope::Pointer, kind: PhysicalKind::Motion, at: t })).unwrap();
    r.tx().capture.send(InputKind::CaptureMark(mark)).unwrap();
    r.tx().job.send(InputKind::Assembled(assembled)).unwrap();
    r.tx().transport.send(Inbound::ChannelOpen { at: Instant::now() }).unwrap();
    r.tx().transport.send(Inbound::Buffered { free: 1, taken: 0 }).unwrap();
    r.step();
    let report = r.stop();
    let applied: Vec<(MonoTime, Source, u32)> = report.schedule.applied().map(|k| (k.stamp, k.source, k.seq)).collect();
    let sources: Vec<Source> = applied.iter().map(|a| a.1).collect();
    let rank_order =
        [Source::Transport, Source::Transport, Source::Job, Source::Capture, Source::Hooks, Source::Executor, Source::Store, Source::Ui];
    assert_eq!(sources, rank_order);
    assert!(applied.iter().all(|a| a.0 == t), "{applied:?}");
    assert_eq!((applied[0].2, applied[1].2), (0, 1), "same source: by seq");
}

#[test]
fn a_parked_text_goes_first_and_nothing_from_the_transport_overtakes_it() {
    let mut r = rig(&[]);
    r.open();
    // Three ~60 KB updates: the hold (128 KiB) takes two, refuses the third (`NotNow`), and the
    // report behind it waits too.
    for n in 1..=3 {
        r.text(&update(n, 60_000));
    }
    r.tx().transport.send(Inbound::Buffered { free: 1, taken: 0 }).unwrap();
    let sent_at = r.clock.now();
    r.step();
    r.step();
    let report = r.stop();
    assert!(report.stats.drain.deferred >= 1, "the third waited");
    assert_eq!(report.close_reason, None);
    let transport: Vec<(MonoTime, u32)> =
        report.schedule.applied().filter(|k| k.source == Source::Transport && k.stamp >= sent_at).map(|k| (k.stamp, k.seq)).collect();
    let seqs: Vec<u32> = transport.iter().map(|t| t.1).collect();
    assert_eq!(seqs, [2, 3, 4, 5], "in arrival order across the two ticks");
    assert!(transport.iter().all(|t| t.0 == sent_at), "each at its own stamp");
    let puts = r.sent().iter().filter(|(l, s)| *l == "store" && matches!(s, Sent::Body { .. })).count();
    assert_eq!(puts, 3);
}

#[test]
fn a_refused_command_is_answered_failed() {
    let mut r = rig(&[("executor", 0)]);
    r.tx().capture.send(mark(1, r.clock.now())).unwrap();
    r.open();
    let ntp = NTP0 + r.clock.now().saturating_since(START) / 1_000_000;
    let batch = json!({"type":"computer.commands","event_id":"b1","batch_seq":1,"updates":[
        {"op":"ready","command_id":"c1","command":{"type":"computer.press","key":"a"},"input_video_capture_ntp_ms":ntp}]});
    r.tx().capture.send(mark(2, r.clock.now())).unwrap();
    r.text(&batch.to_string());
    r.step(); // the press is refused
    r.step(); // its `Failed` report is applied
    let report = r.stop();
    assert_eq!(report.stats.route.execute_refused, 1);
    let results: Vec<(String, ResultStatus)> = wires(&r.sent())
        .iter()
        .filter_map(|o| if let Out::CommandResult(c) = o { Some((c.command_id.as_str().to_owned(), c.status)) } else { None })
        .collect();
    assert_eq!(results, [("c1".to_owned(), ResultStatus::Failed)]);
    assert!(report.schedule.applied().any(|k| k.source == Source::Executor), "the report replays from the log");
}

#[test]
fn hooks_coalesce_moves_keeping_the_first_and_the_newest() {
    let mut r = rig(&[]);
    r.asleep();
    let t = r.clock.now();
    let motion = |at| InputKind::Physical(PhysicalInput { scope: Scope::Pointer, kind: PhysicalKind::Motion, at });
    for i in 0..cap::HOOKS as u64 + 3 {
        let at = MonoTime(t.0 - 10_000 + i);
        r.tx().hooks.send_at(at, motion(at)).unwrap();
    }
    r.step();
    let report = r.stop();
    let hooks = report.stats.rings[usize::from(Source::Hooks.rank())];
    // Every move was accepted. Only the earliest and latest reports reach the core.
    assert_eq!((hooks.sent, hooks.dropped, hooks.refused, hooks.high_water), (cap::HOOKS as u64 + 3, cap::HOOKS as u64 + 1, 0, 0));
    let applied: Vec<u32> = report.schedule.applied().filter(|k| k.source == Source::Hooks).map(|k| k.seq).collect();
    let n = u32::try_from(cap::HOOKS).unwrap();
    assert_eq!(applied, [0, n + 2], "the first report, then the newest");
}

#[test]
fn the_drain_takes_no_more_than_the_schedule_has_room_for() {
    let mut r = rig(&[]);
    r.asleep();
    let t = r.clock.now();
    // Earlier marks than the transport reports: in one tick they would be applied first.
    for n in 0..3 {
        r.tx().capture.send_at(MonoTime(t.0 - 1_000), mark(n, MonoTime(t.0 - 1_000))).unwrap();
    }
    for _ in 0..INPUT_CAP {
        r.tx().transport.send(Inbound::Buffered { free: 1, taken: 0 }).unwrap();
    }
    r.step();
    let report = r.stop();
    assert_eq!((report.counters.inputs_dropped, report.close_reason), (0, None));
    let metrics = report.schedule.metrics();
    assert_eq!(metrics.inputs[usize::from(Source::Capture.rank())], 3, "all marks were admitted on the first tick");
    assert_eq!(metrics.inputs[usize::from(Source::Transport.rank())], u32::try_from(INPUT_CAP / 2).unwrap());
    assert_eq!(report.stats.rings[usize::from(Source::Transport.rank())].high_water, INPUT_CAP);
}

#[test]
fn a_ui_stop_runs_on_the_first_tick_with_a_full_transport_ring() {
    let mut r = rig(&[]);
    r.open();
    for _ in 0..cap::TRANSPORT {
        r.tx().transport.send(Inbound::Buffered { free: 1, taken: 0 }).unwrap();
    }
    r.tx().ui.send(UiIn::Stop).unwrap();
    r.step();
    assert!(wires(&r.sent()).contains(&Out::SessionClose));
    assert_eq!(r.stop().close_reason, Some(CloseReason::UserStop));
}

#[test]
fn a_full_store_ring_closes_the_session_client_overloaded() {
    let mut r = rig(&[("store", 2)]);
    r.open();
    r.text(&update(1, 0));
    r.text(&update(2, 0));
    r.step(); // the accepted session and first put fit; the second put is refused
    r.step(); // the next tick closes
    let sent = r.sent();
    assert_eq!(sent.iter().filter(|(l, _)| *l == "store").count(), 2);
    assert_eq!(wires(&sent).last(), Some(&Out::SessionClose));
    // Past the closed deadline (2 s): the core is closed and the loop ends by itself.
    r.clock.advance(3_000_000_000);
    let report = r.finish();
    assert_eq!(
        (report.end, report.close_reason),
        (
            LoopEnd::Closed,
            Some(CloseReason::ClientOverloaded(portos_skydive_core::overflow::Overflow::full(
                portos_skydive_core::overflow::OverflowSource::StoreQueue,
                2
            )))
        )
    );
    assert_eq!(report.stats.route.overloads, 1);
    assert!(report.schedule.applied().any(|k| k.source == Source::Store), "the RingFull input replays from the log");
    assert_eq!(report.stats.late_ticks, 1, "one late tick, not 600 catching up");
}

#[test]
fn a_text_over_the_reference_cap_closes_protocol_error() {
    let mut r = rig(&[]);
    r.open();
    drop(r.sent());
    let big = update(1, 70_000);
    assert!(big.len() > portos_skydive_core::wire::EVENT_MAX);
    r.text(&big);
    r.step();
    let sent = r.sent();
    assert_eq!(wires(&sent).last(), Some(&Out::SessionClose));
    assert!(sent.iter().all(|(l, _)| *l != "job" && *l != "store"), "{sent:?}");
    let report = r.run_out();
    assert_eq!((report.close_reason, report.close_detail), (Some(CloseReason::ProtocolError), Some("Skydive event exceeds 65,536 bytes.")));
}
