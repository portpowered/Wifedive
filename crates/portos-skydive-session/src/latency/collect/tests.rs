#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::time::Instant;

use portos_skydive_core::ids::{BatchSeq, Epoch, EventIds};
use portos_skydive_core::latency::CommandKind;
use portos_skydive_core::time::{ClockMap, NS_PER_S, NtpMs, TICK_NS};
use portos_skydive_input::executor::{Config, DEFAULT_STEP, FixedMap};
use portos_skydive_transport::timing::{ObservationSender, observations};

use std::sync::Arc;
use std::sync::mpsc::sync_channel;

use portos_skydive_core::bounded::BumpArena;
use portos_skydive_core::wire::types::{Command, CommandResult, HeldKeys, ResultStatus};
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::InputEpoch;
use portos_skydive_input::fake::FakeSink;
use portos_skydive_transport::transport::Outbound;

use crate::edge::input::InputLane;
use crate::edge::transport::{Counts, TransportSink};
use crate::edge::{EffectSink, FramePool, LoopClock, ManualClock, Refused};
use crate::rings::Rings;

use super::*;

const KEY: Key = [1; RESULT_KEY_BYTES];
const TICK_US: u64 = TICK_NS / NS_PER_US;
const FRAME_US: u64 = NS_PER_S.div_ceil(portos_skydive_media::CONTEXT_FPS as u64) / NS_PER_US;
const STEP_US: u64 = DEFAULT_STEP.as_secs() * 1_000_000 + DEFAULT_STEP.subsec_micros() as u64;
const BUDGETS: [(Stage, u64); 13] = [
    (Stage::ReceiveToTick, TICK_US),
    (Stage::TickToDecode, TICK_US),
    (Stage::Decode, TICK_US),
    (Stage::DecodeToStaged, TICK_US),
    (Stage::SelectedToDispatch, TICK_US),
    (Stage::ExecutorQueue, TICK_US),
    (Stage::SendInputStep, TICK_US),
    (Stage::InputPacing, STEP_US),
    (Stage::ExecutorToResult, TICK_US),
    (Stage::ResultToStr0m, TICK_US),
    (Stage::InputToCapture, FRAME_US),
    (Stage::EncoderQueue, TICK_US),
    (Stage::EncoderWorkEstimate, TICK_US),
];

fn usec(us: u64) -> MonoTime {
    MonoTime(us * NS_PER_US)
}

struct Rig {
    collector: Collector,
    instant: Instant,
    rtc: ObservationSender<Timing>,
    exec: ObservationSender<ExecTiming>,
    id: IdStr,
    /// The command's `input_video_capture_ntp_ms`.
    capture: Option<NtpMs>,
}

impl Rig {
    fn new(threshold: u32) -> Self {
        let instant = Instant::now();
        let (rtc, from_rtc) = observations(16);
        let (exec, from_exec) = observations(16);
        let collector = Collector::new(InstantMap::new(instant, MonoTime(0)), Some(from_rtc), Some(from_exec), None, threshold);
        Self { collector, instant, rtc, exec, id: IdStr::new("unit-action").unwrap(), capture: None }
    }

    fn wire(&mut self, stage_time: impl Fn(Stage) -> u64) -> MonoTime {
        let tick = stage_time(Stage::ReceiveToTick);
        let start = tick + stage_time(Stage::TickToDecode);
        let decoded = start + stage_time(Stage::Decode);
        let staged = decoded + stage_time(Stage::DecodeToStaged);
        let batch = BatchSeq(1);
        self.collector.mark(Decode::Start { received: MonoTime(0), tick: usec(tick) }, usec(start));
        self.collector.mark(Decode::End { batch: Some((batch, usec(tick))), ready: true }, usec(decoded));
        self.collector.mark(Decode::Admit { id: self.id, kind: CommandKind::Scroll, batch, forwarded: usec(tick) }, usec(staged));
        usec(staged)
    }

    fn action(&mut self, stage_time: impl Fn(Stage) -> u64) -> u64 {
        let staged = self.wire(&stage_time);
        let selected = staged.0 / NS_PER_US + 1;
        let dispatch = selected + stage_time(Stage::SelectedToDispatch);
        let started = dispatch + stage_time(Stage::ExecutorQueue);
        let step = stage_time(Stage::SendInputStep);
        let pace = stage_time(Stage::InputPacing);
        let finished = started + step * 2 + pace;
        let result = finished + stage_time(Stage::ExecutorToResult);
        let written = result + stage_time(Stage::ResultToStr0m);
        self.collector.route(Route::Dispatch(self.id, None), usec(dispatch));
        self.collector.route(Route::Result(self.id, KEY, true, portos_skydive_core::latency::e2e::Outcome::Succeeded), usec(result));
        self.collector.command(CommandTrace {
            id: self.id,
            capture: self.capture,
            kind: CommandKind::Scroll,
            forwarded: usec(stage_time(Stage::ReceiveToTick)),
            staged,
            selected: Some(usec(selected)),
            waits_ns: [0; 4],
            ticks_waited: 1,
            decided: usec(finished),
            stale: false,
            review: false,
        });

        let instant = |us| self.instant + Duration::from_micros(us);
        let mut timing = StepTimes { pacing_requested: DEFAULT_STEP, ..StepTimes::default() };
        timing.input.inject(instant(started), instant(started + step));
        timing.input.inject(instant(started + step + pace), instant(finished));
        timing.input.pacing = Duration::from_micros(pace);
        for (i, (from, to)) in [(started, started + step), (started + step + pace, finished)].into_iter().enumerate() {
            timing.log.push(portos_skydive_input::timing::LoggedStep {
                kind: portos_skydive_input::timing::StepKind::Wheel,
                start: instant(from),
                first_send: Some(instant(from)),
                last_send: Some(instant(to)),
                end: instant(to),
                calls: 1,
                accepted: true,
                // Our hook saw the second step's event, in the middle of its call.
                hook: (i == 1).then(|| (instant(from), instant(to))),
            });
        }
        self.exec.observe(ExecTiming {
            id: self.id,
            started: usec(started),
            started_native: instant(started),
            finished: usec(finished),
            timing: Some(timing),
        });
        self.rtc.observe(Timing::TextWritten { tag: TextTiming::Result { key: KEY, enqueued: instant(result) }, at: instant(written) });
        finished
    }

    fn frame(&self, finished: u64, stage_time: impl Fn(Stage) -> u64) -> MonoTime {
        let captured = finished + stage_time(Stage::InputToCapture);
        let submitted = captured + 1;
        let accepted = submitted + stage_time(Stage::EncoderQueue);
        let encoded = accepted + stage_time(Stage::EncoderWorkEstimate);
        self.rtc.observe(Timing::VideoWritten {
            tag: VideoTiming {
                captured: usec(captured).0,
                marked: usec(captured).0,
                arrived: usec(captured).0,
                submitted: usec(submitted).0,
                accepted: Some(usec(accepted).0),
                encoded: usec(encoded).0,
                inspect_selected: None,
                inspect_for: None,
                inspect_size: None,
                fresh: true,
                seq: 7,
                reason: None,
                postponed: false,
            },
            at: self.instant + Duration::from_micros(encoded + 1),
        });
        usec(encoded + TICK_US)
    }

    fn dispatch_scroll(&mut self) -> MonoTime {
        let staged = self.wire(|_| 1);
        let instant = |ms| self.instant + Duration::from_millis(ms);
        self.collector.route(Route::Dispatch(self.id, None), MonoTime::from_ms(5));
        let mut timing = StepTimes::default();
        timing.input.inject(instant(8), instant(11));
        self.exec.observe(ExecTiming {
            id: self.id,
            started: MonoTime::from_ms(7),
            started_native: instant(7),
            finished: MonoTime::from_ms(20),
            timing: Some(timing),
        });
        staged
    }

    fn complete_scroll(&mut self, staged: MonoTime) {
        self.collector.command(CommandTrace {
            id: self.id,
            capture: self.capture,
            kind: CommandKind::Scroll,
            forwarded: usec(1),
            staged,
            selected: Some(staged),
            waits_ns: [0; 4],
            ticks_waited: 1,
            decided: MonoTime::from_ms(20),
            stale: false,
            review: false,
        });
    }
}

#[test]
fn overlay_execution_does_not_wait_for_desktop_input_or_a_feedback_frame() {
    let arena = BumpArena::<1>::new();
    let id = IdStr::new("overlay").unwrap();
    let execute = |cmd| Emitted::Effect { effect: Effect::Execute { id, cmd, epoch: Epoch(0) }, arena: arena.read() };
    for cmd in [Command::Angle { degrees: 90.0 }, Command::AnnotationsClear] {
        assert!(matches!(Route::from_emitted(execute(cmd), true), Some(Route::Drawing(_))), "measured until presented");
    }
    assert!(matches!(Route::from_emitted(execute(Command::Release), true), Some(Route::Dispatch(_, None))));
}

/// A drawing is answered when it is handed to the overlay; when it became visible is its own stage.
#[test]
fn a_presented_drawing_records_hand_off_to_visible() {
    let arena = BumpArena::<1>::new();
    let mut rig = Rig::new(0);
    let id = IdStr::new("ink").unwrap();
    let execute = Emitted::Effect { effect: Effect::Execute { id, cmd: Command::AnnotationsClear, epoch: Epoch(0) }, arena: arena.read() };
    rig.collector.route(Route::from_emitted(execute, true).unwrap(), usec(1_000));
    let other = IdStr::new("other").unwrap();
    rig.collector.mark(Decode::Presented { id: other, at: usec(2_000), ok: true }, usec(2_000));
    rig.collector.mark(Decode::Presented { id, at: usec(4_500), ok: true }, usec(5_000));
    rig.collector.mark(Decode::Presented { id, at: usec(9_000), ok: true }, usec(10_000));
    let summary = rig.collector.finish_call(usec(10_000));
    let stage = summary.stages[&Stage::OverlayPresent];
    assert_eq!((stage.count, stage.max_us), (1, 3_500), "once, from hand-off to presentation");
}

fn run_budget(delayed: Option<(Stage, u64)>) -> LatencySummary {
    let stage_time = |stage| {
        if let Some((_, delay)) = delayed.filter(|(target, _)| *target == stage) {
            delay
        } else {
            match stage {
                Stage::ReceiveToTick => TICK_US - 1,
                Stage::InputToCapture => FRAME_US,
                Stage::InputPacing => STEP_US,
                _ => 1,
            }
        }
    };
    let mut rig = Rig::new(0);
    let finished = rig.action(stage_time);
    let now = rig.frame(finished, stage_time);
    rig.collector.finish_call(now)
}

#[test]
fn injected_delay_breaks_each_deterministic_action_budget() {
    let baseline = run_budget(None);
    for (stage, bound) in BUDGETS {
        assert!(baseline.stages[&stage].max_us <= bound, "{stage:?}");
        let delayed = run_budget(Some((stage, bound + TICK_US)));
        assert!(delayed.stages[&stage].max_us > bound, "{stage:?}");
    }
}

#[test]
fn incomplete_actions_warn_once_from_receipt_and_use_the_shared_limiter() {
    for threshold in [0, 250] {
        let mut rig = Rig::new(threshold);
        rig.action(|_| 1);
        rig.collector.poll(MonoTime::from_ms(250), false);
        assert!(!rig.collector.actions[0].warned);
        assert!(rig.collector.actions[0].written);
        assert_eq!(rig.collector.actions[0].outstanding(), Stage::VisualEndToEnd);
        rig.collector.poll(MonoTime::from_ms(251), false);
        assert_eq!(rig.collector.actions[0].warned, threshold > 0);
        rig.id = IdStr::new("another-unit-action").unwrap();
        rig.wire(|_| 2); // remains queued, with no dispatch or result
        rig.collector.poll(MonoTime::from_ms(252), false);
        assert_eq!(rig.collector.pending[0].warned, threshold > 0);
        rig.collector.poll(MonoTime::from_ms(253), false);
        let summary = rig.collector.finish_call(MonoTime::from_ms(300));
        assert_eq!(summary.suppressed_slow_logs, u64::from(threshold > 0));
        assert_eq!(summary.stages[&Stage::Outstanding].count, 2);
        assert_eq!(summary.stages[&Stage::EndToEnd].count, 1);
    }
}

#[test]
fn speech_first_response_uses_transport_receipt_even_with_late_command_decode() {
    let mut rig = Rig::new(0);
    rig.collector.response.start(MonoTime::from_ms(100));
    for ms in [120, 125] {
        // data channel first, then audio, both before the core decodes
        rig.rtc.observe(Timing::ServerReceipt(rig.instant + Duration::from_millis(ms)));
    }
    rig.collector.poll(MonoTime::from_ms(130), false);
    rig.collector.mark(Decode::Start { received: MonoTime::from_ms(120), tick: MonoTime::from_ms(140) }, MonoTime::from_ms(140));
    rig.collector.mark(Decode::End { batch: None, ready: true }, MonoTime::from_ms(141));
    let summary = rig.collector.finish_call(MonoTime::from_ms(145));
    assert_eq!(summary.stages[&Stage::SpeechToFirstEvent].max_us, 20_000);
    assert_eq!(summary.stages[&Stage::SpeechToFirstCommand].max_us, 20_000);
}

#[test]
fn core_only_decision_and_scheduler_waits_have_distinct_spans() {
    let mut rig = Rig::new(0);
    let staged = rig.wire(|_| 1);
    let selected = staged.saturating_add_ns(10 * NS_PER_MS);
    let decided = selected.saturating_add_ns(2 * NS_PER_MS);
    let result = decided.saturating_add_ns(NS_PER_MS);
    rig.collector.route(Route::Result(rig.id, KEY, true, portos_skydive_core::latency::e2e::Outcome::Succeeded), result);
    rig.collector.command(CommandTrace {
        id: rig.id,
        capture: None,
        kind: CommandKind::Sleep,
        forwarded: usec(1),
        staged,
        selected: Some(selected),
        waits_ns: [NS_PER_MS, 2 * NS_PER_MS, 3 * NS_PER_MS, 4 * NS_PER_MS],
        ticks_waited: 2,
        decided,
        stale: false,
        review: false,
    });
    let summary = rig.collector.finish_call(result);
    for (stage, us) in [
        (Stage::DecodeToStaged, 1),
        (Stage::BatchGate, 0),
        (Stage::OutboxWait, 1_000),
        (Stage::InFlightWait, 2_000),
        (Stage::QuietPeriod, 3_000),
        (Stage::SleepGate, 4_000),
        (Stage::StagedToSelected, 10_000),
        (Stage::DecisionToResult, 1_000),
    ] {
        assert_eq!(summary.stages[&stage].max_us, us);
    }
    assert!(!summary.stages.contains_key(&Stage::ExecutorToResult));
}

#[test]
fn inspect_selection_uses_its_own_stamp_and_frame_age_uses_the_reused_source() {
    let mut rig = Rig::new(0);
    let staged = rig.wire(|_| 1);
    rig.collector.route(Route::Dispatch(rig.id, Some(7)), MonoTime::from_ms(10));
    rig.collector.route(Route::Result(rig.id, KEY, true, portos_skydive_core::latency::e2e::Outcome::Succeeded), MonoTime::from_ms(395));
    rig.collector.command(CommandTrace {
        id: rig.id,
        capture: None,
        kind: CommandKind::Inspect,
        forwarded: usec(1),
        staged,
        selected: Some(MonoTime::from_ms(5)),
        waits_ns: [0; 4],
        ticks_waited: 1,
        decided: MonoTime::from_ms(390),
        stale: false,
        review: false,
    });
    rig.rtc.observe(Timing::VideoWritten {
        tag: VideoTiming {
            captured: MonoTime::from_ms(4).0,
            marked: MonoTime::from_ms(4).0,
            arrived: MonoTime::from_ms(4).0,
            submitted: MonoTime::from_ms(28).0,
            accepted: Some(MonoTime::from_ms(29).0),
            encoded: MonoTime::from_ms(30).0,
            inspect_selected: Some(MonoTime::from_ms(25).0),
            inspect_for: Some(7),
            inspect_size: Some([1504, 846]),
            fresh: false,
            seq: 0,
            reason: None,
            postponed: false,
        },
        at: rig.instant + Duration::from_millis(32),
    });
    let summary = rig.collector.finish_call(MonoTime::from_ms(395));
    assert_eq!(summary.last_inspect_size, Some([1504, 846]));
    for (stage, us) in [
        (Stage::InspectToCapture, 15_000),
        (Stage::CaptureToEncoder, 3_000),
        (Stage::FrameAgeAtSend, 28_000),
        (Stage::EncoderQueue, 1_000),
        (Stage::EncoderWorkEstimate, 1_000),
        (Stage::InspectWriteToCompletion, 358_000),
    ] {
        assert_eq!(summary.stages[&stage].max_us, us);
    }
}

#[test]
fn an_edge_decline_completes_without_executor_work_or_a_feedback_frame() {
    let mut rig = Rig::new(0);
    let staged = rig.wire(|_| 1);
    let now = |ms| rig.instant + Duration::from_millis(ms);
    rig.collector.route(Route::Dispatch(rig.id, None), MonoTime::from_ms(1));
    rig.collector.route(Route::Result(rig.id, KEY, true, portos_skydive_core::latency::e2e::Outcome::Succeeded), MonoTime::from_ms(5));
    rig.collector.command(CommandTrace {
        id: rig.id,
        capture: None,
        kind: CommandKind::Press,
        forwarded: usec(1),
        staged,
        selected: Some(staged),
        waits_ns: [0; 4],
        ticks_waited: 1,
        decided: MonoTime::from_ms(5),
        stale: false,
        review: false,
    });
    rig.exec.observe(ExecTiming {
        id: rig.id,
        started: MonoTime::from_ms(2),
        started_native: now(2),
        finished: MonoTime::from_ms(2),
        timing: None,
    });
    rig.rtc.observe(Timing::TextWritten { tag: TextTiming::Result { key: KEY, enqueued: now(5) }, at: now(6) });
    let summary = rig.collector.finish_call(MonoTime::from_ms(6));
    assert_eq!(summary.stages[&Stage::DecisionToResult].max_us, 3_000);
    for absent in [Stage::Outstanding, Stage::ExecutorWork, Stage::ExecutorToResult, Stage::VisualEndToEnd] {
        assert!(!summary.stages.contains_key(&absent), "{absent:?}");
    }
}

#[test]
fn a_slow_warning_after_execution_names_the_wait_for_result_space() {
    let mut rig = Rig::new(250);
    let staged = rig.dispatch_scroll();
    let instant = |ms| rig.instant + Duration::from_millis(ms);
    let (link, rx) = sync_channel(1);
    let mut transport = TransportSink::new(link.clone(), Arc::new(Counts::default()), FramePool::new()).with_timing();
    link.try_send(Outbound::Text("queue occupied".into())).unwrap();
    let event_id = EventIds::new(1).next_id();
    let result = CommandResult {
        command_id: rig.id,
        held: HeldKeys::new(),
        status: ResultStatus::Succeeded,
        code: None,
        timestamp: Some(MonoTime::from_ms(20)),
        output: None,
    };
    let emitted = Emitted::Wire { out: Out::CommandResult(result), text: "test result", event_id };
    let enqueue = transport.send(emitted);
    assert!(matches!(enqueue, Err(Refused::Overflow(_))));
    rig.collector.route(Route::from_emitted(emitted, enqueue.is_ok()).unwrap(), MonoTime::from_ms(25));

    // The full queue rejected the result. The next poll reads the executor report and crosses
    // the threshold with the completion trace still pending.
    rig.collector.poll(MonoTime::from_ms(251), false);
    let pending = &rig.collector.pending[0];
    assert!(pending.warned, "the in-progress action crossed the warning threshold");
    assert_eq!(pending.sample.outstanding, Some(Stage::ExecutorToResult));
    assert_eq!(pending.sample.steps, 1);
    assert_eq!(get(&pending.sample.timings, Stage::ExecutorQueue), Some(2_000));
    assert_eq!(get(&pending.sample.timings, Stage::ExecutorWork), Some(13_000));
    assert_eq!(get(&pending.sample.timings, Stage::SendInput), Some(3_000));
    assert_eq!(get(&pending.sample.timings, Stage::ExecutorToResult), None);

    assert!(matches!(rx.try_recv().unwrap(), Outbound::Text(_)));
    let enqueue = transport.send(emitted);
    assert!(enqueue.is_ok());
    rig.collector.route(Route::from_emitted(emitted, enqueue.is_ok()).unwrap(), MonoTime::from_ms(260));
    let key = event_key(event_id);
    rig.collector.poll(MonoTime::from_ms(261), false);
    assert_eq!(rig.collector.pending[0].sample.outstanding, Some(Stage::ResultToStr0m));
    rig.rtc.observe(Timing::TextWritten { tag: TextTiming::Result { key, enqueued: instant(260) }, at: instant(262) });
    rig.collector.poll(MonoTime::from_ms(263), false);
    assert_eq!(rig.collector.pending[0].sample.outstanding, Some(Stage::VisualEndToEnd));

    rig.complete_scroll(staged);
    rig.frame(11_000, |_| 1);
    let summary = rig.collector.finish_call(MonoTime::from_ms(265));
    assert_eq!(summary.stages[&Stage::ExecutorToResult].max_us, 240_000);
    assert_eq!(summary.stages[&Stage::SendInputStep].count, 1);
    assert!(!summary.stages.contains_key(&Stage::Outstanding));
}

#[test]
fn an_already_written_frame_clears_the_visual_wait_before_the_completion_trace() {
    for written_ms in [22, 262] {
        let mut rig = Rig::new(250);
        let staged = rig.dispatch_scroll();
        let instant = |ms| rig.instant + Duration::from_millis(ms);
        let enqueued = written_ms - 1;
        rig.collector
            .route(Route::Result(rig.id, KEY, true, portos_skydive_core::latency::e2e::Outcome::Succeeded), MonoTime::from_ms(enqueued));
        rig.frame(11_000, |_| 1);
        rig.rtc.observe(Timing::TextWritten { tag: TextTiming::Result { key: KEY, enqueued: instant(enqueued) }, at: instant(written_ms) });
        // The frame and result are already written when the threshold passes. Only the slower
        // write merits a warning, and neither action is still waiting for visual feedback.
        rig.collector.poll(MonoTime::from_ms(270), false);
        let pending = &rig.collector.pending[0];
        assert_eq!(pending.warned, written_ms > 250);
        assert_eq!(pending.sample.outstanding, None);
        assert_eq!(get(&pending.sample.timings, Stage::Outstanding), None);
        assert_eq!(get(&pending.sample.timings, Stage::VisualEndToEnd), Some(11_005));
        rig.complete_scroll(staged);
        let summary = rig.collector.finish_call(MonoTime::from_ms(275));
        assert_eq!(summary.stages[&Stage::VisualEndToEnd].max_us, 11_005);
        assert_eq!(summary.stages[&Stage::FrameAgeAtSend].max_us, 4);
        assert!(!summary.stages.contains_key(&Stage::Outstanding));
    }
}

#[test]
fn a_core_result_proves_execution_finished_even_without_the_executor_observation() {
    let mut rig = Rig::new(250);
    let staged = rig.wire(|_| 1);
    rig.collector.route(Route::Dispatch(rig.id, None), MonoTime::from_ms(5));
    rig.collector.route(Route::Result(rig.id, KEY, true, portos_skydive_core::latency::e2e::Outcome::Succeeded), MonoTime::from_ms(25));
    rig.collector.command(CommandTrace {
        id: rig.id,
        capture: None,
        kind: CommandKind::Scroll,
        forwarded: usec(1),
        staged,
        selected: Some(staged),
        waits_ns: [0; 4],
        ticks_waited: 1,
        decided: MonoTime::from_ms(20),
        stale: false,
        review: false,
    });
    rig.collector.poll(MonoTime::from_ms(251), false);
    let action = &rig.collector.actions[0];
    assert!(action.warned);
    assert_eq!(action.outstanding(), Stage::ResultToStr0m);
    assert_eq!(get(&action.timings, Stage::ExecutorWork), None);
}

#[test]
fn delaying_a_fake_input_call_grows_executor_work_without_adding_pacing() {
    let limit = Duration::from_secs(10);
    let delay = Duration::from_millis(20);
    let mut rig = Rig::new(0);
    let origin = InstantMap::new(rig.instant, MonoTime(0));
    let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(MonoTime(0), ClockMap { mono0: MonoTime(0), ntp0: NtpMs(0) }));
    let (senders, mut rings) = Rings::new(&clock);
    let (entered, wait_entered) = sync_channel(1);
    let (release, wait_release) = sync_channel(1);
    let (sink, _) = FakeSink::new(ScreenPx { x: 10, y: 10 });
    let sink = sink.on_event(move |n, _| {
        if n == 1 && entered.try_send(()).is_ok() {
            let _ = wait_release.recv_timeout(limit);
        }
    });
    let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 640, 480, 96)).unwrap()));
    let mut lane = InputLane::spawn(sink, maps, InputEpoch::new(), Config::default(), senders.executor, origin).unwrap();
    rig.collector.exec = lane.take_timing();
    rig.wire(|_| 0);
    let arena = BumpArena::<64>::new();
    let dispatch = rig.collector.origin.at(Instant::now());
    let effect = Emitted::Effect {
        effect: Effect::Execute { id: rig.id, cmd: Command::Click { button: None }, epoch: Epoch(1) },
        arena: arena.read(),
    };
    rig.collector.route(Route::Dispatch(rig.id, None), dispatch);
    lane.sink().send(effect).unwrap();
    let entered = wait_entered.recv_timeout(limit);
    let until = Instant::now() + delay;
    while Instant::now() < until {
        std::thread::yield_now();
    }
    // Unblock the executor before asserting, including on the timeout path.
    let sent = release.try_send(());
    entered.unwrap();
    sent.unwrap();
    let timeout = Instant::now() + limit;
    while rings.executor.try_next().is_none() {
        assert!(Instant::now() < timeout, "the fake executor did not report");
        std::thread::yield_now();
    }
    lane.end();

    rig.collector.poll(origin.at(Instant::now()), false);
    let sample = &rig.collector.pending[0].sample;
    assert_eq!(sample.outstanding, Some(Stage::ExecutorToResult));
    assert_eq!(sample.steps, 2);
    let work = get(&sample.timings, Stage::SendInput).unwrap();
    assert!(work >= duration(delay), "the injected delay belongs to input work");
    assert!(get(&sample.timings, Stage::ExecutorWork).unwrap() >= work);
    assert_eq!(get(&sample.timings, Stage::InputPacing), Some(0));
    assert_eq!(get(&sample.timings, Stage::InputPacingRequested), Some(0));
}

/// A fresh frame sent as steady carries a picture in which only our own avatar redrew: it does
/// not show the action's change. The next change frame does.
#[test]
fn an_avatar_only_steady_frame_does_not_show_an_actions_change() {
    use portos_skydive_media::pace::SendReason;
    let frame = |captured_us: u64, reason: SendReason| {
        let tag = VideoTiming {
            captured: usec(captured_us).0,
            marked: usec(captured_us).0,
            arrived: usec(captured_us).0,
            submitted: usec(captured_us + 1).0,
            accepted: None,
            encoded: usec(captured_us + 2).0,
            inspect_selected: None,
            inspect_for: None,
            inspect_size: None,
            fresh: true,
            seq: captured_us,
            reason: Some(reason.as_str()),
            postponed: false,
        };
        (tag, usec(captured_us + 3))
    };
    let frames: std::collections::VecDeque<_> =
        [frame(1_000, SendReason::Change), frame(20_000, SendReason::Steady), frame(40_000, SendReason::Change)].into();
    let found = action::matching_frame(&frames, Some(usec(500)), None, Some(usec(10_000))).map(|(tag, _)| tag.captured);
    assert_eq!(found, Some(usec(40_000).0), "not the frame before the input, not the avatar's steady frame");
}

#[path = "tests/requests.rs"]
mod requests;

#[path = "tests/stages.rs"]
mod stages;
