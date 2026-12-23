use super::*;
use crate::clock::SessionClock;
use crate::latency::speech::Speech;
use crate::trace::{Options, Output};
use portos_skydive_audio::SampleAnchor;
use portos_skydive_core::latency::e2e::{Outcome, Reason, Source, Summary};
use portos_skydive_media::{change::Change, clock as media};

#[test]
fn successful_write_and_rtc_receipt_survive_delayed_admission() {
    let mut rig = Rig::new(0);
    let event = EventIds::new(7).next_id();
    let tag = TextTiming::Typed { key: event_key(event) };
    rig.rtc.observe(Timing::TextWritten { tag, at: rig.instant + Duration::from_millis(700) });
    let received = MonoTime::from_ms(750);
    rig.collector.mark(Decode::InputAccepted { received, event: IdStr::new(event.as_str()).unwrap() }, MonoTime::from_ms(760));
    let tick = MonoTime::from_ms(900);
    let batch = BatchSeq(2);
    for (ms, seq, ready) in [(770, None, false), (780, Some(BatchSeq(1)), false), (800, Some(batch), true)] {
        rig.collector.mark(Decode::Start { received: MonoTime::from_ms(ms), tick }, tick);
        rig.collector.mark(Decode::End { batch: seq.map(|n| (n, tick)), ready }, tick);
    }
    let mut timing = StepTimes::default();
    let native = rig.instant + Duration::from_millis(905);
    timing.input.inject(native, native);
    timing.effect.record(&timing.input);
    rig.exec.observe(ExecTiming {
        id: rig.id,
        started: MonoTime::from_ms(905),
        started_native: native,
        finished: MonoTime::from_ms(905),
        timing: Some(timing),
    });
    // Separate queues may expose the report before the admission marker.
    rig.collector.poll(MonoTime::from_ms(910), false);
    rig.collector.mark(Decode::Admit { id: rig.id, kind: CommandKind::Click, batch, forwarded: tick }, tick);
    rig.collector.route(Route::Result(rig.id, KEY, true, Outcome::Succeeded), MonoTime::from_ms(920));
    let last = rig.collector.finish_call(MonoTime::from_ms(990)).e2e.unwrap().last.unwrap();
    assert_eq!(last.source, Source::Typed);
    assert_eq!(last.request_to_decision_us, Some(100_000));
    assert_eq!(last.decision_to_input_us, Some(105_000));
}

fn admit(rig: &mut Rig, received: MonoTime, batch: BatchSeq, id: IdStr) {
    let tick = received.saturating_add_ns(TICK_NS);
    rig.collector.mark(Decode::Start { received, tick }, tick);
    rig.collector.mark(Decode::End { batch: Some((batch, tick)), ready: true }, tick);
    rig.collector.mark(Decode::Admit { id, kind: CommandKind::Scroll, batch, forwarded: tick }, tick);
}

fn wheel_input(rig: &mut Rig, id: IdStr, native: Instant) {
    let mut timing = StepTimes::default();
    timing.input.inject(native, native);
    timing.effect.record(&timing.input);
    let at = rig.collector.origin.at(native);
    rig.exec.observe(ExecTiming { id, started: at, started_native: native, finished: at, timing: Some(timing) });
}

fn wheel(rig: &mut Rig, id: IdStr, native: Instant) {
    wheel_input(rig, id, native);
    rig.collector.route(Route::Result(id, KEY, true, Outcome::Succeeded), rig.collector.origin.at(native));
}

fn clock(ns: u64, ntp: u64) -> SessionClock {
    media::ClockMap { mono0: media::MonoTime(ns), ntp0: media::NtpMs(ntp) }.into()
}

fn picture(source_ns: u64, marker: bool) -> Change {
    Change { source_ns, fresh: true, baseline: true, marker, ..Change::default() }
}

#[test]
fn overlapping_submissions_keep_their_own_acceptance_decision_and_visible_time() {
    let mut rig = Rig::new(0);
    let (tx, rx) = observations(8);
    rig.collector.e2e.connect(clock(0, 0), rig.collector.origin, None, rx);
    let mut ids = EventIds::new(7);
    let (a, b) = (ids.next_id(), ids.next_id());
    for (event, ms) in [(a, 100), (b, 150)] {
        rig.rtc
            .observe(Timing::TextWritten { tag: TextTiming::Typed { key: event_key(event) }, at: rig.instant + Duration::from_millis(ms) });
    }
    tx.observe((1, picture(MonoTime::from_ms(180).0, false)));
    for (n, event, accepted, command, expected) in [(1, a, 190, 200, 100_000), (2, b, 240, 300, 150_000)] {
        let received = MonoTime::from_ms(accepted);
        let id = IdStr::new(event.as_str()).unwrap();
        rig.collector.mark(Decode::InputAccepted { received, event: id }, received);
        admit(&mut rig, MonoTime::from_ms(command), BatchSeq(n), id);
        let native = rig.instant + Duration::from_millis(command + 5);
        wheel(&mut rig, id, native);
        // Change detection sees the composite that first shows the change (20 ms after the
        // command); the paced frame carrying it is written a slot later (33 ms). Visible counts
        // from the composite.
        let visible = MonoTime::from_ms(command + 20);
        tx.observe((n + 1, picture(visible.0, true)));
        let written = rig.instant + Duration::from_millis(command + 33);
        let tag = VideoTiming {
            captured: visible.0,
            marked: visible.0,
            arrived: visible.0,
            submitted: visible.0,
            accepted: None,
            encoded: visible.0,
            inspect_selected: None,
            inspect_for: None,
            inspect_size: None,
            fresh: true,
            seq: n,
            reason: Some("change"),
            postponed: false,
        };
        rig.rtc.observe(Timing::VideoWritten { tag, at: written });
        rig.collector.poll(MonoTime::from_ms(command + 33), false);
        let m = rig.collector.e2e.breakdown(id).unwrap();
        assert_eq!(m.request_to_decision_us, Some(expected));
        assert_eq!(m.command_offset_us, Some(0));
        assert_eq!(m.request_to_visible_us, Some(expected + 20_000));
    }
    let summary = rig.collector.finish_call(MonoTime::from_ms(400)).e2e.unwrap();
    assert_eq!(summary.groups[&Source::Typed][&CommandKind::Scroll].distributions["request_to_decision"].count, 2);
}

#[test]
fn same_tick_admissions_resolve_both_decoded_requests() {
    let mut rig = Rig::new(0);
    let mut ids = EventIds::new(7);
    let tick = MonoTime::from_ms(200);
    let requests = [(ids.next_id(), 100, 196, BatchSeq(1)), (ids.next_id(), 150, 198, BatchSeq(2))];
    for (event, start, ..) in requests {
        rig.rtc.observe(Timing::TextWritten {
            tag: TextTiming::Typed { key: event_key(event) },
            at: rig.instant + Duration::from_millis(start),
        });
    }
    // Phase A decodes both acceptances and both commands before phase B.
    for (event, _, accepted, batch) in requests {
        let event = IdStr::new(event.as_str()).unwrap();
        rig.collector.mark(Decode::InputAccepted { received: MonoTime::from_ms(accepted), event }, tick);
        rig.collector.mark(Decode::Start { received: MonoTime::from_ms(accepted + 1), tick }, tick);
        rig.collector.mark(Decode::End { batch: Some((batch, tick)), ready: true }, tick);
    }
    for (event, _, _, batch) in requests {
        let id = IdStr::new(event.as_str()).unwrap();
        rig.collector.mark(Decode::Admit { id, kind: CommandKind::Inspect, batch, forwarded: tick }, tick);
    }
    for (event, ..) in requests {
        let id = IdStr::new(event.as_str()).unwrap();
        rig.collector.route(Route::Result(id, KEY, true, Outcome::Succeeded), tick);
    }
    let id = rig.id;
    admit(&mut rig, MonoTime::from_ms(249), BatchSeq(3), id);
    rig.collector.route(Route::Result(id, KEY, true, Outcome::Skipped), MonoTime::from_ms(260));
    rig.collector.poll(MonoTime::from_ms(300), false);
    let summary = rig.collector.e2e.summary(0);
    for (event, start, accepted, _) in requests {
        let m = rig.collector.e2e.breakdown(IdStr::new(event.as_str()).unwrap()).unwrap();
        assert_eq!(m.request_to_decision_us, Some((accepted + 1 - start) * 1000));
        assert_eq!(m.command_offset_us, Some(0));
    }
    assert_eq!(summary.coverage.ambiguous, 0);
    assert_eq!(summary.groups[&Source::Typed][&CommandKind::Inspect].distributions["request_to_decision"].count, 2);
    assert_eq!(rig.collector.e2e.breakdown(id).unwrap().command_offset_us, Some(50_000));
}

#[test]
fn two_unanswered_acceptances_do_not_guess_a_turn() {
    let mut rig = Rig::new(0);
    let mut ids = EventIds::new(7);
    for ms in [100, 120] {
        let event = ids.next_id();
        rig.rtc
            .observe(Timing::TextWritten { tag: TextTiming::Typed { key: event_key(event) }, at: rig.instant + Duration::from_millis(ms) });
        let received = MonoTime::from_ms(ms + 5);
        rig.collector.mark(Decode::InputAccepted { received, event: IdStr::new(event.as_str()).unwrap() }, received);
    }
    let id = rig.id;
    admit(&mut rig, MonoTime::from_ms(200), BatchSeq(1), id);
    let m = rig.collector.finish_call(MonoTime::from_ms(300)).e2e.unwrap().last.unwrap();
    assert_eq!(m.reason, Some(Reason::AmbiguousTurn));
    assert!(m.request_to_decision_us.is_none());
}

fn mapped_timeline(offset: u64, ntp: u64, anchor_ms: u64, rec_ms: u64, voice: bool, lose_change: bool) -> Measurement {
    let home = portos_testkit::TestHome::new();
    let base = Instant::now();
    let options = Options { data_dir: Some(home.path().to_owned()), record: true, trace: false, ..Options::default() };
    let output = Output::start(options, base + Duration::from_millis(rec_ms)).unwrap().unwrap();
    let mut rig = Rig::new(0);
    let at = |ms| MonoTime(offset + ms * NS_PER_MS);
    let map = InstantMap::new(base + Duration::from_millis(anchor_ms), at(anchor_ms));
    let rtc = InstantMap::new(base + Duration::from_millis(rec_ms + 1), at(rec_ms + 1));
    let (tx, rx) = observations(8);
    rig.collector.origin = map;
    rig.collector.e2e.connect(clock(offset, ntp), map, output.tap(), rx);
    let mut speech = Speech::default();
    if voice {
        let stamp = SampleAnchor { qpc_ns: Some(at(100).0), rate: 48_000, ..Default::default() };
        speech.pcm(0, 0, &vec![0.1; 28_800], &[(0, stamp)], |event| rig.collector.e2e.audio(event));
    } else {
        rig.rtc.observe(Timing::TextWritten { tag: TextTiming::Typed { key: KEY }, at: base + Duration::from_millis(700) });
    }
    let id = rig.id;
    admit(&mut rig, rtc.at(base + Duration::from_millis(800)), BatchSeq(1), id);
    wheel(&mut rig, id, base + Duration::from_millis(805));
    tx.observe((1, picture(at(790).0, false)));
    tx.observe((2, picture(at(810).0, false)));
    let first = picture(at(833).0 + 333_000, true);
    if lose_change {
        tx.observe((3, Change { source_ns: first.source_ns, dropped: 1, ..Change::default() }));
        tx.observe((4, picture(at(866).0, true)));
    } else {
        tx.observe((3, first));
    }
    rig.collector.poll(at(900), false);
    if voice {
        assert!(rig.collector.e2e.breakdown(id).is_none());
        speech.pcm(28_800, 0, &vec![0.0; 11_520], &[], |event| rig.collector.e2e.audio(event));
    }
    let summary = rig.collector.finish_call(at(960)).e2e.unwrap();
    drop(output);
    check_recording(&home, at(anchor_ms).0, at(rec_ms).0, offset, lose_change, &summary);
    summary.last.unwrap()
}

fn check_recording(home: &portos_testkit::TestHome, anchor: u64, rec: u64, offset: u64, lose_change: bool, summary: &Summary) {
    let path = std::fs::read_dir(home.path().join("recordings")).unwrap().next().unwrap().unwrap().path();
    let mut recording = crate::recording::Recording::open(&path).unwrap();
    for row in recording.rows() {
        let line = row.to_string();
        for secret in portos_testkit::skydive::FAKE_SECRETS {
            assert!(!line.contains(secret));
        }
    }
    let origin = &recording.rows().find(|r| r["data"]["event"] == "e2e.clock_origin").unwrap()["data"];
    assert_eq!(origin["mono_ns"], offset);
    assert_eq!(origin["instant_mono_ns"], anchor);
    assert_eq!(origin["rec_ns"], rec);
    let ready = recording.rows().find(|r| r["data"]["event"] == "e2e.command_ready").unwrap();
    assert_eq!(ready["data"]["at_ns"], 800 * NS_PER_MS);
    let replay = recording.e2e_latency().unwrap();
    assert_eq!(replay.incomplete, lose_change);
    assert_eq!(replay.mismatches, 0);
    assert_eq!(summary.dropped_observations, u64::from(lose_change));
    assert_eq!(&replay.summary, summary);
}

#[test]
fn clock_offsets_do_not_change_durations() {
    for voice in [false, true] {
        let m = mapped_timeline(0, 0, 125, 30, voice, false);
        assert_eq!(m, mapped_timeline(99 * NS_PER_S, 1_800_000_000_000, 910, 85, voice, false));
        assert_eq!(m.source, if voice { Source::Voice } else { Source::Typed });
        assert_eq!(m.request_to_decision_us, Some(100_000));
        assert_eq!(m.decision_to_visible_us, Some(33_333));
        assert_eq!(m.request_to_visible_us, Some(133_333));
        assert_eq!(m.decision_to_input_us, Some(5_000));
        assert_eq!(m.input_to_visible_us, Some(28_333));
    }
}

#[test]
fn a_dropped_first_change_cannot_be_replaced_by_persistent_pixels() {
    let m = mapped_timeline(0, 0, 125, 30, true, true);
    assert_eq!(m.reason, Some(Reason::Dropped));
    assert_eq!(m.request_to_decision_us, Some(100_000));
    assert_eq!(m.request_to_visible_us, None);
    assert_eq!(m.decision_to_visible_us, None);
}

#[test]
fn a_pre_input_gap_can_recover_across_collector_polls() {
    let mut rig = Rig::new(0);
    let (tx, rx) = observations(4);
    rig.collector.e2e.connect(clock(0, 0), rig.collector.origin, None, rx);
    rig.rtc.observe(Timing::TextWritten { tag: TextTiming::Typed { key: KEY }, at: rig.instant + Duration::from_millis(700) });
    let id = rig.id;
    admit(&mut rig, MonoTime::from_ms(800), BatchSeq(1), id);
    let native = rig.instant + Duration::from_millis(805);
    wheel(&mut rig, id, native);
    tx.observe((1, Change { source_ns: 770 * NS_PER_MS, dropped: 1, ..Change::default() }));
    rig.collector.poll(MonoTime::from_ms(810), false);
    assert!(rig.collector.e2e.breakdown(id).is_none());
    tx.observe((2, Change { baseline: false, ..picture(790 * NS_PER_MS, false) }));
    rig.collector.poll(MonoTime::from_ms(820), false);
    assert!(rig.collector.e2e.breakdown(id).is_none());
    tx.observe((3, picture(833_333_000, true)));
    rig.collector.poll(MonoTime::from_ms(850), false);
    let m = rig.collector.e2e.breakdown(id).unwrap();
    assert_eq!(m.reason, None);
    assert_eq!(m.request_to_decision_us, Some(100_000));
    assert_eq!(m.decision_to_visible_us, Some(33_333));
    assert_eq!(m.request_to_visible_us, Some(133_333));
    assert_eq!(m.decision_to_input_us, Some(5_000));
    assert_eq!(m.input_to_visible_us, Some(28_333));
    assert_eq!(rig.collector.finish_call(MonoTime::from_ms(860)).e2e.unwrap().dropped_observations, 1);
}

#[test]
fn same_tick_result_after_interruption_keeps_only_earlier_pixels() {
    for (stamp, visible) in [(820, Some(120_000)), (830, None), (840, None)] {
        let mut rig = Rig::new(0);
        let (tx, rx) = observations(4);
        rig.collector.e2e.connect(clock(0, 0), rig.collector.origin, None, rx);
        rig.rtc.observe(Timing::TextWritten { tag: TextTiming::Typed { key: KEY }, at: rig.instant + Duration::from_millis(700) });
        let id = rig.id;
        admit(&mut rig, MonoTime::from_ms(800), BatchSeq(1), id);
        tx.observe((1, picture(790 * NS_PER_MS, false)));
        let native = rig.instant + Duration::from_millis(805);
        wheel_input(&mut rig, id, native);
        let tick = MonoTime::from_ms(830);
        rig.collector.mark(Decode::Interrupted { at: tick }, tick);
        // Even a diagnostics poll between phases A and C cannot seal the outcome.
        rig.collector.poll(tick, false);
        rig.collector.route(Route::Result(id, KEY, true, Outcome::Succeeded), tick);
        rig.collector.poll(MonoTime::from_ms(850), false);
        assert!(rig.collector.e2e.breakdown(id).is_none());
        tx.observe((2, picture(stamp * NS_PER_MS, true)));
        rig.collector.poll(MonoTime::from_ms(855), false);
        let m = rig.collector.e2e.breakdown(id).unwrap();
        assert_eq!(m.outcome, Outcome::Succeeded);
        assert_ne!(m.reason, Some(Reason::Interrupted));
        assert_eq!(m.execution_us, Some(30_000));
        assert_eq!(m.request_to_visible_us, visible);
    }
}

#[test]
fn explicit_release_of_a_drag_reports_effective_input() {
    use portos_skydive_input::command::{Button, Command as InputCommand};
    use portos_skydive_input::edge::{CoordEpoch, Execute, Outcome as InputOutcome};
    use portos_skydive_input::executor::Executor;
    use portos_skydive_input::fake::SinkEvent;

    let (sink, log) = FakeSink::new(ScreenPx { x: 10, y: 10 });
    let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 640, 480, 96)).unwrap()));
    let epoch = InputEpoch::new();
    let mut executor = Executor::new(sink, maps, epoch.clone(), Config::default());
    let mut rig = Rig::new(0);
    let id = rig.id;
    let job = |cmd| Execute { id: id.as_str().into(), cmd, epoch: CoordEpoch(1), input_epoch: epoch.get() };
    assert_eq!(executor.execute(&job(InputCommand::Drag { button: Button::Left })).outcome, InputOutcome::Succeeded);
    assert!(executor.ledger().buttons_down());
    log.clear();
    let report = executor.execute(&job(InputCommand::Release));
    assert_eq!(report.outcome, InputOutcome::Succeeded);
    assert_eq!(log.input_events(), vec![SinkEvent::Button(Button::Left, false)]);
    let effect = &report.timing.effect;
    assert_eq!(effect.accepted, 1);
    let first = effect.first_accepted.unwrap();
    assert_eq!(Some(first), report.timing.input.first_accepted);
    assert_eq!(effect.last_accepted, Some(first));

    let map = InstantMap::new(first, MonoTime::from_ms(805));
    rig.collector.origin = map;
    let sent = first.checked_sub(Duration::from_millis(105)).unwrap();
    rig.rtc.observe(Timing::TextWritten { tag: TextTiming::Typed { key: KEY }, at: sent });
    let tick = MonoTime::from_ms(805);
    let batch = BatchSeq(1);
    rig.collector.mark(Decode::Start { received: MonoTime::from_ms(800), tick }, tick);
    rig.collector.mark(Decode::End { batch: Some((batch, tick)), ready: true }, tick);
    rig.collector.mark(Decode::Admit { id, kind: CommandKind::Release, batch, forwarded: tick }, tick);
    let finished = map.at(report.finished);
    rig.exec.observe(ExecTiming {
        id,
        started: map.at(report.started),
        started_native: report.started,
        finished,
        timing: Some(report.timing),
    });
    rig.collector.route(Route::Result(id, KEY, true, Outcome::Succeeded), finished);
    let m = rig.collector.finish_call(finished).e2e.unwrap().last.unwrap();
    assert_eq!(m.kind, CommandKind::Release);
    assert_eq!(m.reason, Some(Reason::NonVisual));
    assert_eq!(m.decision_to_input_us, Some(5_000));
}

#[test]
fn a_full_frame_queue_invalidates_the_next_comparison() {
    let mut rig = Rig::new(0);
    let (tx, rx) = observations(1);
    rig.collector.e2e.connect(clock(0, 0), rig.collector.origin, None, rx);
    rig.rtc.observe(Timing::TextWritten { tag: TextTiming::Typed { key: KEY }, at: rig.instant });
    let id = rig.id;
    admit(&mut rig, MonoTime::from_ms(100), BatchSeq(1), id);
    let native = rig.instant + Duration::from_millis(105);
    wheel(&mut rig, id, native);
    tx.observe((1, picture(MonoTime::from_ms(90).0, false)));
    tx.observe((2, picture(MonoTime::from_ms(120).0, true)));
    rig.collector.poll(MonoTime::from_ms(130), false);
    tx.observe((3, picture(MonoTime::from_ms(150).0, true)));
    let s = rig.collector.finish_call(MonoTime::from_ms(160)).e2e.unwrap();
    assert_eq!(s.dropped_observations, 1);
    assert_eq!(s.last.unwrap().reason, Some(Reason::Dropped));
    assert_eq!(s.coverage.measured, 0);
}
