use super::*;

#[test]
fn an_inspect_asked_of_a_pipeline_that_fails_is_asked_of_the_next() {
    let mut rig = started(Script { fail_on_inspect: true, ..Script::default() });
    rig.until("marks", |r| r.marks().len() >= 2);
    rig.inspect.request(78, MonoTime(u64::MAX));
    rig.until("inspect still and mark", |r| !r.stills.is_empty() && r.marks().iter().any(|m| m.inspect));
    rig.finish();
    assert_eq!(rig.stats().restarts, 1, "the step after the request failed");
    assert_eq!(rig.stills[0].0, 78);
    assert!(rig.marks().iter().any(|m| m.inspect && m.ntp.0 == rig.stills[0].1.ntp_ms().0));
}

#[test]
fn a_context_frame_leaves_the_inspect_pending() {
    // The lane asks for the inspect after a context frame is already due: that frame must not
    // take the request.
    let mut rig = started(Script::default());
    rig.until("marks", |r| r.marks().len() >= 2);
    rig.script().lagging = Some(1); // the next step lets out a context frame before the inspect frame
    rig.inspect.request(79, MonoTime(u64::MAX));
    rig.until("inspect still and mark", |r| !r.stills.is_empty() && r.marks().iter().any(|m| m.inspect));
    rig.finish();
    assert_eq!(rig.stats().inspects_sent, 1);
}

#[test]
fn inspect_retry_budget_survives_repeated_pipeline_rebuilds() {
    let (link, rx) = sync_channel(2);
    let (time, ctx, _rings) = manual_capture(MonoTime(0), link);
    let script = Arc::new(Mutex::new(Script { manual_time: Some(time), ..Script::default() }));
    let mut build = builder(script.clone());
    let source = build().unwrap();
    ctx.inspect.request(1, MonoTime::from_ms(3_000));
    let mut real = Real::new(source, build, Arc::new(EpochMaps::new()), ctx);
    for _ in 0..2 {
        lock(&script).fail_on_inspect = true;
        let source = real.source.take().unwrap();
        assert!(real.turn(source));
        assert!(real.source.is_none());
        real.rebuild();
    }
    assert!(real.pending.is_none());
    assert!(!lock(&script).inspect);
    let source = real.source.take().unwrap();
    assert!(real.turn(source));
    assert!(matches!(rx.try_recv().unwrap(), Outbound::ObservedVideo { timing, .. } if timing.inspect_for.is_none()));
    real.ctx.inspect.request(2, MonoTime::from_ms(4_000));
    let source = real.source.take().unwrap();
    assert!(real.turn(source));
    assert!(matches!(rx.try_recv().unwrap(), Outbound::ObservedVideo { timing, .. } if timing.inspect_for == Some(2)));
}

#[test]
fn enqueueing_an_inspect_idr_with_parameter_sets_does_not_acknowledge_it() {
    let mut rig = started(Script::default());
    rig.until("marks", |r| r.marks().len() >= 2);
    rig.inspect.request(77, MonoTime(u64::MAX));
    rig.until("inspect still and mark", |r| !r.stills.is_empty() && r.marks().iter().any(|m| m.inspect));
    rig.finish();
    let (request, stime, bytes) = &rig.stills[0];
    assert_eq!(*request, 77);
    assert_eq!(portos_skydive_media::nal::inspect_picture(bytes), Some(portos_skydive_media::Size::new(1504, 846)));
    assert!(rig.marks().iter().any(|m| m.inspect && m.ntp.0 == stime.ntp_ms().0));
    assert_eq!(rig.position(|k| matches!(k, InputKind::InspectSent(_))), None);
    assert_eq!(rig.stats().inspects_sent, 1);
}

#[test]
fn expired_work_is_retired_before_the_next_serial_is_taken() {
    let (link, rx) = sync_channel(3);
    let (time, ctx, _rings) = manual_capture(MonoTime(0), link);
    let script = Arc::new(Mutex::new(Script { manual_time: Some(time.clone()), ..Script::default() }));
    lock(&script).stall_inspect();
    let mut build = builder(script.clone());
    let source = build().unwrap();
    let deadline = MonoTime::from_ms(3_000);
    ctx.inspect.request(1, deadline);
    let mut real = Real::new(source, build, Arc::new(EpochMaps::new()), ctx);
    for ms in [0, 3_000] {
        time.set(MonoTime::from_ms(ms));
        let source = real.source.take().unwrap();
        assert!(real.turn(source));
        assert!(matches!(rx.try_recv().unwrap(), Outbound::ObservedVideo { timing, .. } if timing.inspect_for.is_none()));
        assert_eq!(lock(&script).inspect, ms == 0);
        assert_eq!(real.pending.is_some(), ms == 0);
    }
    lock(&script).encoder = fake::EncoderScript::default();
    real.ctx.inspect.request(2, MonoTime::from_ms(6_000));
    let source = real.source.take().unwrap();
    assert!(real.turn(source));
    assert!(matches!(rx.try_recv().unwrap(), Outbound::ObservedVideo { timing, .. } if timing.inspect_for == Some(2)));
}
