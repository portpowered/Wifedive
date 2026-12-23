//! The real lane's code on a fake pipeline ([`super::fake`]): the lane thread, the epochs, the
//! marks and the link, offline. The log scan is `tests/capture_log.rs` (it needs the process's
//! subscriber to itself).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::significant_drop_tightening)]

use std::sync::Mutex;
use std::time::Instant;

use portos_desktop_contract::keys::Key;
use portos_skydive_core::bounded::BumpArena;
use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::IdStr;
use portos_skydive_core::input::{DisplayEpoch, InputKind};
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::time::NtpMs;
use portos_skydive_core::wire::types as core;
use portos_skydive_input::coords::ScreenPx;
use portos_skydive_input::edge::{CoordEpoch, InputEpoch};
use portos_skydive_input::executor::{Config, FixedMap, MapSource};
use portos_skydive_input::fake::{FakeSink, SinkEvent};
use portos_skydive_media::Epoch as MediaEpoch;
use portos_skydive_transport::transport::Outbound;

use super::fake::{Fake, LIMIT, Rig, Script, Wiring, builder, letterbox, lock, rig, session_rings, started};
use super::*;
use crate::edge::EffectSink;
use crate::edge::input::{InputLane, InstantMap};

mod inspect;

const SHIFT: Key = Key { vk: 0x10, extended: false };

#[test]
fn every_frame_goes_out_with_its_mark_and_the_marks_ntp_is_its_stime() {
    let mut rig = started(Script::default());
    rig.until("30 marks", |r| r.marks().len() >= 30);
    rig.finish();
    let marks = rig.marks();
    assert!(rig.position(|k| matches!(k, InputKind::DisplayEpoch(_))).is_none(), "the call's first display is the session's");
    for m in &marks {
        assert_eq!(m.epoch, FIRST_EPOCH);
        let us = media::MonoTime(m.mono.0).as_us();
        let (s, _) = rig.frames.iter().find(|(s, _)| s.capture_us == us).expect("the frame of every mark went out");
        assert_eq!(s.ntp_ms().0, m.ntp.0, "I8: the STIME is the mark's NTP time");
    }
    assert!(marks.windows(2).all(|w| w[0].seq < w[1].seq && w[0].mono < w[1].mono));
    assert!(rig.frames.windows(2).all(|w| w[0].1 <= w[1].1), "RTP times rise");
    assert!(rig.maps.mapper(CoordEpoch(0)).is_some(), "the first display's transforms are registered");
    assert_eq!(rig.stats().frames_sent, u64::try_from(rig.frames.len()).unwrap());
}

#[test]
fn a_display_change_reaches_the_maps_and_the_loop_before_its_first_mark() {
    let mut rig = started(Script::default());
    rig.until("marks", |r| r.marks().len() >= 3);
    {
        let mut s = rig.script();
        s.display = (2560, 1440);
        s.lagging = Some(1); // a frame of the old display still in the encoder
        s.epoch = 2;
    }
    let maps = Arc::clone(&rig.maps);
    let mut mapped_first = false;
    rig.until("a mark of the new display", |r| {
        // When the loop could first see the epoch, its transforms are already there (I4).
        if r.position(|k| matches!(k, InputKind::DisplayEpoch(_))).is_some() && !mapped_first {
            mapped_first = maps.mapper(CoordEpoch(1)).is_some();
            assert!(mapped_first, "the transforms are registered before DisplayEpoch is sent");
        }
        r.marks().iter().any(|m| m.epoch == Epoch(1))
    });
    rig.finish();
    let epoch_at = rig.position(|k| *k == InputKind::DisplayEpoch(DisplayEpoch(Epoch(1)))).expect("DisplayEpoch(1)");
    let mark_at = rig.position(|k| matches!(k, InputKind::CaptureMark(m) if m.epoch == Epoch(1))).unwrap();
    assert!(epoch_at < mark_at, "the epoch is sent ahead of its first mark");
    let (epoch, mark) = (&rig.items[epoch_at], &rig.items[mark_at]);
    assert_eq!(epoch.stamp, mark.stamp, "stamped as the frame, so it sorts first in the loop (lower seq)");
    assert!(epoch.seq < mark.seq);
    let mapper = rig.maps.mapper(CoordEpoch(1)).unwrap();
    assert_eq!((mapper.display().width, mapper.display().height), (2560, 1440));
    rig.until("the rest", |_| true);
    let last_old = rig.items.iter().rposition(|i| matches!(i.item, InputKind::CaptureMark(m) if m.epoch == FIRST_EPOCH)).unwrap();
    assert!(last_old < epoch_at, "the old display's late frame keeps its epoch, before the change: {:?}", rig.items);
    assert_eq!(rig.marks().len(), rig.frames.len(), "every frame sent has its mark");
    let s = rig.stats();
    assert_eq!((s.display_epochs, s.frames_sent), (1, u64::try_from(rig.frames.len()).unwrap()), "{s:?}");
}

#[test]
fn a_display_change_retires_old_geometry_while_the_new_mapper_is_missing() {
    let mut rig = started(Script::default());
    rig.until("first mapper", |r| r.maps.mapper(CoordEpoch(0)).is_some());
    {
        let mut script = rig.script();
        script.display = (2560, 1440);
        script.inspect_width = Some(1920);
        script.epoch = 2;
    }
    rig.until("new epoch", |r| r.position(|k| *k == InputKind::DisplayEpoch(DisplayEpoch(Epoch(1)))).is_some());
    assert_eq!(rig.maps.current(), Some((CoordEpoch(1), None)));
    assert!(rig.maps.mapper(CoordEpoch(0)).is_none());
    rig.script().inspect_width = None;
    rig.until("replacement mapper", |r| r.maps.mapper(CoordEpoch(1)).is_some());
    assert_eq!(rig.maps.current().map(|(epoch, _)| epoch), Some(CoordEpoch(1)));
    rig.finish();
    assert_eq!(rig.stats().display_epochs, 1);
}

#[test]
fn a_display_change_releases_what_the_executor_holds() {
    let (rings, clock) = session_rings();
    let (sink, log) = FakeSink::new(ScreenPx { x: 10, y: 10 });
    let maps: Arc<dyn MapSource> = Arc::new(FixedMap(
        portos_skydive_input::coords::Mapper::new(portos_skydive_input::coords::DisplayRect::new(0, 0, 1920, 1080, 96)).unwrap(),
    ));
    let origin = InstantMap::sample(clock.as_ref());
    let lane = InputLane::spawn(sink, maps, InputEpoch::new(), Config::default(), rings.0.executor.clone(), origin).unwrap();
    let mut arena = BumpArena::<64>::new();
    let key = core::Key::Named(arena.alloc_str("shift").unwrap());
    let effect = Effect::Execute { id: IdStr::new("hold").unwrap(), cmd: core::Command::Hold { key }, epoch: FIRST_EPOCH };
    lane.sink().send(Emitted::Effect { effect, arena: arena.read() }).unwrap();
    let deadline = Instant::now() + LIMIT;
    while !log.input_events().contains(&SinkEvent::Key(SHIFT, true)) {
        assert!(Instant::now() < deadline, "shift was not held");
        thread::yield_now();
    }
    let wiring = Wiring { release: lane.release_handle(), ..Wiring::default() };
    let mut rig = rig(Arc::new(Mutex::new(Script::default())), rings, clock, wiring);
    rig.until("marks", |r| r.marks().len() >= 2);
    assert!(!log.input_events().contains(&SinkEvent::Key(SHIFT, false)), "nothing is released while the display stays");
    change_display(&rig);
    rig.until("the display change", |r| r.position(|k| matches!(k, InputKind::DisplayEpoch(_))).is_some());
    // `release_all` asks the executor, which releases on its own thread.
    let deadline = Instant::now() + LIMIT;
    while !log.input_events().contains(&SinkEvent::Key(SHIFT, false)) {
        assert!(Instant::now() < deadline, "shift was not released: {:?}", log.input_events());
        thread::yield_now();
    }
    rig.finish();
    lane.end();
}

/// The fake's next epoch shows another display (another size): a real display change.
fn change_display(rig: &Rig) {
    let mut s = rig.script();
    s.display = (2560, 1440);
    s.epoch += 1;
}

fn display_epochs(rig: &Rig) -> usize {
    rig.items.iter().filter(|i| matches!(i.item, InputKind::DisplayEpoch(_))).count()
}

#[test]
fn a_pipeline_rebuilt_on_the_same_display_keeps_its_epoch_and_frame_numbers_go_on() {
    let mut rig = started(Script::default());
    rig.until("marks", |r| r.marks().len() >= 3);
    {
        let mut s = rig.script();
        s.fail = true;
        s.build_failures = 1; // the first rebuild fails too: the lane waits and tries again
    }
    rig.until("marks of the rebuilt pipeline", |r| r.stats().restarts == 1 && r.marks().len() >= 8);
    rig.finish();
    let marks = rig.marks();
    assert!(marks.windows(2).all(|w| w[0].seq < w[1].seq), "frame numbers go on across the rebuild: {marks:?}");
    assert!(marks.iter().all(|m| m.epoch == FIRST_EPOCH), "the same display: the same epoch");
    assert_eq!((display_epochs(&rig), rig.stats().display_epochs), (0, 0), "nothing released, nothing told");
    assert_eq!(rig.script().builds, 2);
    assert!(rig.script().dropped_on.iter().all(|n| n == THREAD_NAME), "each pipeline is dropped on the lane's thread");
}

#[test]
fn a_pipeline_rebuilt_on_another_display_announces_it() {
    let mut rig = started(Script::default());
    rig.until("marks", |r| r.marks().len() >= 3);
    {
        let mut s = rig.script();
        s.fail = true;
        s.display = (1280, 1024);
    }
    rig.until("a mark of the rebuilt pipeline", |r| r.marks().iter().any(|m| m.epoch == Epoch(1)));
    rig.finish();
    assert!(rig.position(|k| *k == InputKind::DisplayEpoch(DisplayEpoch(Epoch(1)))).is_some());
    assert!(rig.maps.mapper(CoordEpoch(0)).is_none(), "the old display's transforms are retired");
    assert_eq!(rig.stats().restarts, 1);
}

#[test]
fn an_epoch_bump_that_changes_nothing_is_not_a_display_change() {
    let mut rig = started(Script::default());
    rig.until("marks", |r| r.marks().len() >= 3);
    rig.script().epoch = 2; // the same size, rect and DPI
    rig.until("more marks", |r| r.marks().len() >= 8);
    rig.finish();
    assert!(rig.marks().iter().all(|m| m.epoch == FIRST_EPOCH));
    assert_eq!(display_epochs(&rig), 0);
}

#[test]
fn a_command_on_the_old_display_fails_once_the_change_is_announced() {
    let (rings, clock) = session_rings();
    let maps = Arc::new(EpochMaps::new());
    let (sink, log) = FakeSink::new(ScreenPx { x: 10, y: 10 });
    let origin = InstantMap::sample(clock.as_ref());
    let source: Arc<dyn MapSource> = Arc::clone(&maps) as Arc<dyn MapSource>;
    let lane = InputLane::spawn(sink, source, InputEpoch::new(), Config::default(), rings.0.executor.clone(), origin).unwrap();
    let wiring = Wiring { release: lane.release_handle(), maps, ..Wiring::default() };
    let mut rig = rig(Arc::new(Mutex::new(Script::default())), rings, clock, wiring);
    rig.until("marks", |r| r.marks().len() >= 2);
    change_display(&rig);
    rig.until("the display change", |r| display_epochs(r) == 1);
    // The loop has not seen `DisplayEpoch` yet: it still sends a move on the old display.
    let arena = BumpArena::<64>::new();
    let to = core::Command::Move { x: core::Coord::Absolute(100.0), y: core::Coord::Absolute(100.0) };
    for (id, epoch) in [("old", FIRST_EPOCH), ("new", Epoch(1))] {
        let effect = Effect::Execute { id: IdStr::new(id).unwrap(), cmd: to, epoch };
        lane.sink().send(Emitted::Effect { effect, arena: arena.read() }).unwrap();
    }
    let mut reports = Vec::new();
    let deadline = Instant::now() + LIMIT;
    while reports.len() < 2 {
        if let Some(s) = rig.executor.try_next()
            && let InputKind::ExecReport(r) = s.item
        {
            reports.push((r.id.as_str().to_owned(), r.status));
        }
        assert!(Instant::now() < deadline, "no reports: {reports:?}");
        thread::yield_now();
    }
    assert_eq!(reports[0], ("old".into(), core::ResultStatus::Failed), "UnknownEpoch, not the old transform");
    assert_eq!(reports[1], ("new".into(), core::ResultStatus::Succeeded));
    let moves = log.input_events().iter().filter(|e| matches!(e, SinkEvent::Move(_))).count();
    assert_eq!(moves, 1, "only the new display's move moved: {:?}", log.input_events());
    rig.finish();
    lane.end();
}

#[test]
fn a_pipeline_that_does_not_start_in_time_is_refused_and_its_thread_ends_by_itself() {
    let script = Arc::new(Mutex::new(Script::default()));
    let (open, gate) = std::sync::mpsc::sync_channel::<()>(1);
    let shared = Arc::clone(&script);
    let build = move || {
        let _ = gate.recv(); // a pipeline still waiting for its first picture
        Ok(Fake(Arc::clone(&shared)))
    };
    let e = CaptureLane::spawn_within(build, Arc::new(EpochMaps::new()), Duration::from_millis(20)).err();
    assert_eq!(e, Some(MediaError::Unsupported("the capture pipeline did not start in time")));
    open.send(()).unwrap();
    let deadline = Instant::now() + LIMIT;
    while lock(&script).dropped_on.is_empty() {
        assert!(Instant::now() < deadline, "the media thread did not end");
        thread::yield_now();
    }
    assert_eq!(lock(&script).dropped_on, [THREAD_NAME], "the late pipeline is dropped on its own thread");
}

#[test]
fn a_full_link_drops_the_frame_without_a_mark_and_asks_for_a_keyframe() {
    let (rings, clock) = session_rings();
    let script = Arc::new(Mutex::new(Script::default()));
    let mut rig = rig(Arc::clone(&script), rings, clock, Wiring { cap: 1, ..Wiring::default() });
    let deadline = Instant::now() + LIMIT;
    while rig.stats().frames_dropped < 3 {
        assert!(Instant::now() < deadline, "no frame was dropped");
        thread::yield_now();
    }
    rig.finish();
    let s = rig.stats();
    let marks = std::iter::from_fn(|| rig.capture.try_next()).filter(|i| matches!(i.item, InputKind::CaptureMark(_))).count();
    assert_eq!((s.frames_sent, u64::try_from(marks).unwrap()), (1, 1), "only the frame the link took has a mark");
    assert!(lock(&script).keyframes >= 3, "each drop asks for a keyframe");
}

#[test]
fn a_lane_that_cannot_capture_does_not_start_and_leaves_no_thread() {
    let script = Arc::new(Mutex::new(Script { build_failures: 1, ..Script::default() }));
    let e = CaptureLane::spawn(builder(Arc::clone(&script)), Arc::new(EpochMaps::new())).err();
    assert_eq!(e, Some(MediaError::Unsupported("no capture here")));
    // The thread was joined before `spawn` returned: the fake shared state has one owner left.
    assert_eq!(Arc::strong_count(&script), 1);
}

#[test]
fn an_unstarted_lane_drops_its_pipeline_on_its_own_thread() {
    let script = Arc::new(Mutex::new(Script::default()));
    let lane = CaptureLane::spawn(builder(Arc::clone(&script)), Arc::new(EpochMaps::new())).unwrap();
    let (context, inspect) = lane.sizes();
    let s = Script::default();
    let (c, i) = (letterbox(&s, FrameKind::Context, 1).picture, letterbox(&s, FrameKind::Inspect, 1).picture);
    assert_eq!((context.width, context.height, inspect.width, inspect.height), (c.width, c.height, i.width, i.height));
    drop(lane);
    assert_eq!(lock(&script).dropped_on, [THREAD_NAME], "joined, and the pipeline dropped where it was made");
}

#[test]
fn epochs_number_the_sources_displays_from_the_sessions() {
    let shape = |w: u32| {
        let s = Script { display: (w, 1080), ..Script::default() };
        let rect = MonitorRect { left: 0, top: 0, width: w, height: 1080, dpi: 96 };
        Shape { rect, context: letterbox(&s, FrameKind::Context, 0), inspect: letterbox(&s, FrameKind::Inspect, 0) }
    };
    let mut e = Epochs::default();
    let m = MediaEpoch;
    assert_eq!(e.place(m(1), m(1), || shape(1920)), Place::New { epoch: FIRST_EPOCH, announce: false });
    assert_eq!(e.place(m(1), m(1), || shape(1920)), Place::Current(FIRST_EPOCH));
    assert_eq!(e.place(m(1), m(2), || shape(1920)), Place::Current(FIRST_EPOCH), "a late frame of the known display keeps its epoch");
    assert_eq!(e.place(m(2), m(2), || shape(1920)), Place::Current(FIRST_EPOCH), "a bump with the same display keeps it too");
    assert_eq!(e.place(m(3), m(3), || shape(2560)), Place::New { epoch: Epoch(1), announce: true });
    assert_eq!(e.place(m(2), m(3), || shape(2560)), Place::Stale);
    e.new_source(); // a rebuilt pipeline counts from 1 again
    assert_eq!(e.place(m(3), m(1), || shape(2560)), Place::Stale, "a frame of no current epoch");
    assert_eq!(e.place(m(1), m(1), || shape(2560)), Place::Current(Epoch(1)), "rebuilt on the same display");
    e.new_source();
    assert_eq!(e.place(m(1), m(1), || shape(1280)), Place::New { epoch: Epoch(2), announce: true });
}

#[test]
fn warnings_are_logged_once_whenever_they_change() {
    let mut log = WarningLog::default();
    let w = |dpi_unaware, keyframe_give_ups| MediaWarnings { dpi_unaware, keyframe_give_ups };
    assert_eq!(log.observe(w(false, 0)), None, "nothing to say");
    let line = log.observe(w(true, 0)).unwrap();
    assert!(line.contains("not per-monitor DPI aware"), "{line}");
    assert_eq!(log.observe(w(true, 0)), None, "once");
    let line = log.observe(w(true, 1)).unwrap();
    assert!(line.contains("(1 times this call)"), "{line}");
    assert_eq!(log.observe(w(true, 0)), None, "a new encoder counts from 0: the call's count stays 1");
    let line = log.observe(w(true, 2)).unwrap();
    assert!(line.contains("(3 times this call)"), "{line}");
    log.new_source();
    assert_eq!(log.observe(w(true, 0)), None, "a new pipeline: still 3");
    assert!(log.observe(w(false, 0)).unwrap().contains("physical size again"));
}

#[test]
fn rtp_times_are_capture_times_on_the_90_khz_clock() {
    let origin = media::MonoTime(5_000_000_000);
    assert_eq!(rtp_time(origin, origin), 0);
    assert_eq!(rtp_time(origin, origin.add_ns(1_000_000_000)), 90_000);
    assert_eq!(rtp_time(origin, origin.add_ns(33_333_333)), 2_999);
    assert_eq!(rtp_time(origin, media::MonoTime(0)), 0, "before the origin: 0");
}

fn manual_capture(start: MonoTime, link: SyncSender<Outbound>) -> (Arc<crate::edge::ManualClock>, MediaCtx, crate::rings::Rings) {
    use crate::edge::{InspectCell, LoopClock, ManualClock, MediaCounts, MediaSignals};
    use crate::rings::Rings;
    use portos_skydive_core::time::ClockMap;
    use std::sync::atomic::AtomicBool;

    let clock = crate::clock::SessionClock::from(media::ClockMap { mono0: media::MonoTime(0), ntp0: media::NtpMs(0) });
    let time = Arc::new(ManualClock::new(start, ClockMap { mono0: MonoTime(0), ntp0: NtpMs(0) }));
    let loop_clock: Arc<dyn LoopClock> = time.clone();
    let (senders, rings) = Rings::new(&loop_clock);
    let ctx = MediaCtx {
        link,
        time: loop_clock,
        clock,
        marks: senders.capture,
        inspect: Arc::new(InspectCell::default()),
        signals: MediaSignals::default(),
        stop: Arc::new(AtomicBool::new(false)),
        counts: Arc::new(MediaCounts::default()),
        release: crate::edge::input::ReleaseHandle::default(),
    };
    (time, ctx, rings)
}

#[test]
fn a_capture_stall_runs_from_the_first_due_frame_without_fresh_delivery_until_recovery() {
    let (link, rx) = sync_channel(1);
    let (time, ctx, _rings) = manual_capture(MonoTime(0), link.clone());
    let counts = ctx.counts.clone();
    let script = Arc::new(Mutex::new(Script { manual_time: Some(time.clone()), ..Script::default() }));
    let mut build = builder(script.clone());
    let source = build().unwrap();
    let mut real = Real::new(source, build, Arc::new(EpochMaps::new()), ctx);
    let step = |real: &mut Real<Fake, _>, ms| {
        time.set(MonoTime::from_ms(ms));
        let source = real.source.take().unwrap();
        assert!(real.turn(source));
    };

    step(&mut real, 30);
    let Outbound::ObservedVideo { timing, .. } = rx.try_recv().unwrap() else { panic!("initial frame missing") };
    link.try_send(Outbound::Text("queue occupied".into())).unwrap();
    step(&mut real, 63); // A fresh frame comes out of the encoder, but its enqueue fails.
    assert!(matches!(rx.try_recv().unwrap(), Outbound::Text(_)));
    lock(&script).reuse_source = Some(media::MonoTime(timing.captured));
    for ms in [97, 130] {
        step(&mut real, ms);
        assert!(matches!(rx.try_recv().unwrap(), Outbound::ObservedVideo { timing, .. } if !timing.fresh));
    }
    lock(&script).fail = true;
    step(&mut real, 2_000);
    assert!(real.source.is_none());
    real.rebuild();
    assert_eq!(counts.stalls.summary().count, 0, "rebuilding alone does not end the stall");
    lock(&script).reuse_source = None;
    step(&mut real, 3_000);
    assert!(matches!(rx.try_recv().unwrap(), Outbound::ObservedVideo { timing, .. } if timing.fresh));
    let stall = counts.stalls.summary();
    assert_eq!((stall.count, stall.max_us), (1, 2_937_000));
}

#[test]
fn a_reused_inspect_starts_capture_stall_timing_at_its_turn() {
    let (link, rx) = sync_channel(1);
    let (time, ctx, _rings) = manual_capture(MonoTime::from_ms(5_000), link);
    let counts = ctx.counts.clone();
    let inspect = ctx.inspect.clone();
    let script = Arc::new(Mutex::new(Script { manual_time: Some(time.clone()), ..Script::default() }));
    let mut build = builder(script.clone());
    let source = build().unwrap();
    let mut real = Real::new(source, build, Arc::new(EpochMaps::new()), ctx);
    let mut turn = || {
        let source = real.source.take().unwrap();
        assert!(real.turn(source));
    };
    turn();
    let Outbound::ObservedVideo { timing, .. } = rx.try_recv().unwrap() else { panic!("initial frame missing") };
    lock(&script).reuse_source = Some(media::MonoTime(timing.captured));
    time.set(MonoTime::from_ms(5_030));
    inspect.request(77, MonoTime(u64::MAX));
    turn();
    assert!(matches!(rx.try_recv().unwrap(), Outbound::ObservedVideo { timing, .. } if !timing.fresh && timing.inspect_for == Some(77)));

    lock(&script).fail = true;
    time.set(MonoTime::from_ms(5_300));
    turn();
    assert!(real.source.is_none());
    real.rebuild();
    lock(&script).reuse_source = None;
    time.set(MonoTime::from_ms(6_030));
    let source = real.source.take().unwrap();
    assert!(real.turn(source));
    assert!(matches!(rx.try_recv().unwrap(), Outbound::ObservedVideo { timing, .. } if timing.fresh));
    let stall = counts.stalls.summary();
    assert_eq!((stall.count, stall.max_us), (1, 1_000_000));
}

#[test]
fn a_stalled_encoder_reopens_without_rebuilding_capture_and_sends_a_fresh_idr() {
    let mut r = started(Script::default());
    r.until("first frames", |r| r.frames.len() >= 3);
    let (last, time) = *r.frames.last().unwrap();
    r.script().stall_encoder();
    r.until("a new IDR and capture mark", |r| {
        r.stats().encoder_restarts == 1
            && r.idrs.last().is_some_and(|idr| {
                idr.capture_us > last.capture_us && r.marks().iter().any(|m| media::MonoTime(m.mono.0).as_us() == idr.capture_us)
            })
    });
    let idr = r.idrs.last().unwrap();
    assert!(idr.capture_us > last.capture_us);
    assert!(r.frames.iter().any(|(mark, rtp)| mark == idr && *rtp > time));
    assert_eq!(r.stats().restarts, 0);
    assert_eq!(r.stats().display_epochs, 0);
    assert_eq!(r.script().builds, 1);
    r.finish();
    assert_eq!(r.script().dropped_on.len(), 1);
}

#[test]
fn a_failed_hardware_reopen_tries_software_without_rebuilding_capture() {
    let mut r = started(Script::default());
    r.until("original picture", |r| !r.idrs.is_empty());
    {
        let mut script = r.script();
        script.encoder.hardware_failures = 1;
        script.stall_encoder();
    }
    r.until("software replacement picture", |r| r.stats().encoder_restarts == 1 && r.idrs.len() == 2);
    assert_eq!(r.script().encoder.attempts, [true, false]);
    assert_eq!(r.stats().restarts, 0);
}

#[test]
fn a_second_stall_inside_the_window_chooses_software() {
    let mut r = started(Script::default());
    r.script().stall_encoder();
    r.until("hardware reopened", |r| r.stats().encoder_restarts == 1);
    r.script().stall_encoder();
    r.until("software reopened", |r| r.stats().encoder_restarts == 2);
    assert_eq!(r.script().encoder.attempts, [true, false]);
    assert_eq!(r.stats().restarts, 0);
}

#[test]
fn failed_encoder_reopens_keep_the_repeat_history_across_a_full_rebuild() {
    let mut r = started(Script::default());
    {
        let mut script = r.script();
        script.encoder.hardware_failures = 1;
        script.encoder.software_failures = 1;
        script.stall_encoder();
    }
    r.until("the rebuilt source's picture", |r| r.stats().restarts == 1 && !r.idrs.is_empty());
    r.script().stall_encoder();
    r.until("software reopened", |r| r.stats().encoder_restarts == 1);
    assert_eq!(r.script().encoder.attempts, [true, false, false]);
    assert_eq!(r.script().builds, 2);
}

#[test]
fn shutdown_and_rebuild_deliver_pending_source_stamps_in_the_registered_epoch() {
    use portos_skydive_media::change::Change;
    use portos_skydive_transport::timing::observations;
    for rebuilding in [false, true] {
        let (link, _rx) = sync_channel(2);
        let (time, mut ctx, _rings) = manual_capture(MonoTime::from_ms(100), link);
        let (tx, changes) = observations(4);
        Arc::get_mut(&mut ctx.counts).unwrap().changes.0 = Some(tx);
        ctx.signals.connected.store(true, Ordering::Release);
        let script = Arc::new(Mutex::new(Script { manual_time: Some(time), ..Script::default() }));
        let mut build = builder(script.clone());
        let mut real = Real::new(build().unwrap(), build, Arc::new(EpochMaps::new()), ctx);
        let source = real.source.take().unwrap();
        assert!(real.turn(source));
        {
            let mut s = lock(&script);
            s.pending_changes = vec![
                Change { epoch: 1, source_ns: 123, fresh: true, marker: true, ..Change::default() },
                Change { epoch: 1, source_ns: 456, dropped: 1, ..Change::default() },
            ];
            s.epoch = 2;
            s.display = (2560, 1440);
            s.fail = rebuilding;
        }
        if rebuilding {
            let source = real.source.take().unwrap();
            assert!(real.turn(source));
            assert!(real.source.is_none());
        }
        real.ctx.stop.store(true, Ordering::Release);
        real.run();
        let observed: Vec<_> = changes.try_iter().map(|(n, c)| (n, c.source_ns, c.epoch, c.marker, c.dropped)).collect();
        assert_eq!(observed, [(1, 123, FIRST_EPOCH.0, true, 0), (2, 456, FIRST_EPOCH.0, false, 1)]);
    }
}
