use super::*;
use portos_skydive_input::timing::StepKind;

// --- The reflex path -----------------------------------------------------------------------

#[test]
fn input_during_an_indeterminate_launch_does_not_hide_the_unknown_outcome() {
    use portos_skydive_input::edge::SpotlightError;
    struct LostReply(InputEpoch);
    impl MapSource for LostReply {
        fn mapper(&self, _: CoordEpoch) -> Option<Mapper> {
            None
        }
        fn spotlight(&self, _: &str, _: &dyn Fn() -> bool) -> Result<(), SpotlightError> {
            self.0.bump();
            Err(SpotlightError { kind: "OUTCOME_UNKNOWN".into(), reason: "OUTCOME_UNKNOWN".into() })
        }
    }
    let epoch = InputEpoch::new();
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let mut ex = Executor::new(sink, Arc::new(LostReply(epoch.clone())), epoch.clone(), Config::default());
    assert_eq!(run(&mut ex, &epoch, Command::Spotlight("app".into())).outcome, Outcome::Succeeded);
    let result = run(&mut ex, &epoch, Command::Press(name("enter")));
    assert!(matches!(result.outcome, Outcome::Failed(Failure::Spotlight(e)) if e.kind == "OUTCOME_UNKNOWN"));
    assert!(log.events().is_empty());
}

#[test]
fn a_command_dispatched_before_real_input_is_interrupted_without_sending() {
    let (mut ex, log, e) = rig();
    let j = job(mv(10.0, 10.0), &e);
    e.bump(); // the user touched the mouse after dispatch
    let r = ex.execute(&j);
    assert_eq!(r.outcome, Outcome::Interrupted);
    assert_eq!(r.outcome.wire(), ("interrupted", Some("user_input")));
    assert!(log.input_events().is_empty());
}

#[test]
fn interrupt_mid_drag_releases_the_button() {
    let epoch = InputEpoch::new();
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    // Events: 1 = move to start, 2 = button down, 3.. = drag steps. Real input arrives after the
    // 5th event, which is the third step of the drag.
    let bump = epoch.clone();
    let sink = sink.on_event(move |n, _| {
        if n == 5 {
            bump.bump();
        }
    });
    let mut ex = Executor::new(sink, maps(), epoch.clone(), Config::default());
    assert_eq!(run(&mut ex, &epoch, mv(10.0, 10.0)).outcome, Outcome::Succeeded);
    assert_eq!(run(&mut ex, &epoch, Command::Drag { button: Button::Left }).outcome, Outcome::Succeeded);
    let r = run(&mut ex, &epoch, mv(500.0, 10.0));
    assert_eq!(r.outcome, Outcome::Interrupted);
    let ev = log.input_events();
    assert_eq!(ev.len(), 6, "{ev:?}: stopped at the next step, then released");
    assert_eq!(ev.last(), Some(&SinkEvent::Button(Button::Left, false)), "the button is released");
    assert!(ex.ledger().is_empty());
    assert_eq!(r.held, Modifiers::NONE);
    // The pointer did not reach the target.
    let last_move = ev.iter().rev().find_map(|e| if let SinkEvent::Move(p) = e { Some(*p) } else { None }).unwrap();
    assert!(last_move.x < 1000);
}

#[test]
fn interrupt_mid_text_stops_at_a_chunk_and_releases_held_keys() {
    let epoch = InputEpoch::new();
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    // Events: 1 = hold shift, 2 = first chunk; input arrives after the 2nd.
    let bump = epoch.clone();
    let sink = sink.on_event(move |n, _| {
        if n == 2 {
            bump.bump();
        }
    });
    let mut ex = Executor::new(sink, maps(), epoch.clone(), Config::default());
    run(&mut ex, &epoch, Command::Hold(name("shift")));
    let r = run(&mut ex, &epoch, Command::Text("a".repeat(100)));
    assert_eq!(r.outcome, Outcome::Interrupted);
    let ev = log.input_events();
    assert_eq!(ev, vec![SinkEvent::Key(SHIFT, true), SinkEvent::Text("a".repeat(16)), SinkEvent::Key(SHIFT, false)]);
    assert!(ex.ledger().is_empty());
}

#[test]
fn interrupt_mid_chord_releases_the_modifiers_it_pressed() {
    let epoch = InputEpoch::new();
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    // Ctrl down (1), Win down (2): input arrives; the next step stops and releases both.
    let bump = epoch.clone();
    let sink = sink.on_event(move |n, _| {
        if n == 2 {
            bump.bump();
        }
    });
    let mut ex = Executor::new(sink, maps(), epoch.clone(), Config::default());
    let r = run(&mut ex, &epoch, Command::Hotkey("space_right".into()));
    assert_eq!(r.outcome, Outcome::Interrupted);
    let win = Key { vk: 0x5B, extended: true };
    assert_eq!(
        log.input_events(),
        vec![SinkEvent::Key(CTRL, true), SinkEvent::Key(win, true), SinkEvent::Key(win, false), SinkEvent::Key(CTRL, false)]
    );
    assert!(ex.ledger().is_empty());
}

#[test]
fn interrupt_between_the_down_and_up_of_a_click_releases_the_button() {
    let epoch = InputEpoch::new();
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let bump = epoch.clone();
    let sink = sink.on_event(move |n, _| {
        if n == 1 {
            bump.bump();
        }
    });
    let mut ex = Executor::new(sink, maps(), epoch.clone(), Config::default());
    let r = run(&mut ex, &epoch, Command::Click { button: Button::Right, count: 1 });
    assert_eq!(r.outcome, Outcome::Interrupted);
    assert_eq!(log.input_events(), vec![SinkEvent::Button(Button::Right, true), SinkEvent::Button(Button::Right, false)]);
}

#[test]
fn release_all_releases_everything_held_latest_first() {
    let (mut ex, log, e) = rig();
    run(&mut ex, &e, Command::Hold(name("shift")));
    run(&mut ex, &e, Command::Hold(KeyRef::Char('x')));
    run(&mut ex, &e, Command::Drag { button: Button::Middle });
    log.clear();
    ex.release_all();
    assert_eq!(
        log.input_events(),
        vec![SinkEvent::Button(Button::Middle, false), SinkEvent::Char('x', KeyPhase::Up), SinkEvent::Key(SHIFT, false)]
    );
    ex.release_all();
    assert_eq!(log.input_events().len(), 3, "a second release_all has nothing to do");
}

#[test]
fn idle_check_releases_what_is_held_once_real_input_happens() {
    let (mut ex, log, e) = rig();
    run(&mut ex, &e, Command::Drag { button: Button::Left });
    log.clear();
    ex.idle_check();
    assert!(log.input_events().is_empty(), "no input yet: still held");
    e.bump();
    ex.idle_check();
    assert_eq!(log.input_events(), vec![SinkEvent::Button(Button::Left, false)]);
    ex.idle_check();
    assert_eq!(log.input_events().len(), 1);
}

#[test]
fn dropping_the_executor_releases_what_it_holds() {
    let (mut ex, log, e) = rig();
    run(&mut ex, &e, Command::Hold(name("ctrl")));
    log.clear();
    drop(ex);
    assert_eq!(log.input_events(), vec![SinkEvent::Key(CTRL, false)]);
}

// --- The input thread ----------------------------------------------------------------------

fn wait_report(rx: &Receiver<ExecReport>) -> ExecReport {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(r) = rx.try_recv() {
            return r;
        }
        assert!(Instant::now() < deadline, "no report before the deadline");
        std::thread::yield_now();
    }
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::yield_now();
    }
}

#[test]
fn the_thread_runs_commands_in_order_and_reports_each() {
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let epoch = InputEpoch::new();
    let (tx, rx) = sync_channel(128);
    let h = spawn(sink, maps(), epoch.clone(), Config::default(), tx).unwrap();
    for (i, cmd) in [mv(1.0, 1.0), Command::Click { button: Button::Left, count: 1 }, Command::Text("hi".into())].into_iter().enumerate() {
        h.execute(format!("c{i}"), cmd, EPOCH).unwrap();
    }
    let reports: Vec<ExecReport> = (0..3).map(|_| wait_report(&rx)).collect();
    assert_eq!(reports.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["c0", "c1", "c2"]);
    assert!(reports.iter().all(|r| r.outcome == Outcome::Succeeded));
    assert!(reports.windows(2).all(|w| w[0].finished <= w[1].started), "one command at a time");
    assert_eq!(log.input_events().len(), 4);
    h.shutdown();
}

#[test]
fn stop_interrupts_queued_commands_and_releases_what_is_held() {
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let epoch = InputEpoch::new();
    let (tx, rx) = sync_channel(128);
    let h = spawn(sink, maps(), epoch.clone(), Config::default(), tx).unwrap();
    h.execute("a", Command::Drag { button: Button::Left }, EPOCH).unwrap();
    assert_eq!(wait_report(&rx).outcome, Outcome::Succeeded);
    h.release_all(); // computer.stop
    // A command stamped before the stop ends interrupted; one stamped after runs.
    h.submit(Execute { id: "old".into(), cmd: mv(5.0, 5.0), epoch: EPOCH, input_epoch: 0 }).unwrap();
    assert_eq!(wait_report(&rx).outcome, Outcome::Interrupted);
    wait_until("the button release", || log.input_events().contains(&SinkEvent::Button(Button::Left, false)));
    h.execute("new", mv(5.0, 5.0), EPOCH).unwrap();
    let r = wait_report(&rx);
    assert_eq!((r.id.as_str(), r.outcome), ("new", Outcome::Succeeded));
    h.shutdown();
}

#[test]
fn an_idle_thread_releases_held_input_when_real_input_bumps_the_epoch() {
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let epoch = InputEpoch::new();
    let (tx, rx) = sync_channel(128);
    let cfg = Config { idle_poll: Duration::from_millis(1), ..Config::default() };
    let h = spawn(sink, maps(), epoch.clone(), cfg, tx).unwrap();
    h.execute("hold", Command::Hold(name("shift")), EPOCH).unwrap();
    assert_eq!(wait_report(&rx).outcome, Outcome::Succeeded);
    epoch.bump(); // what the hook thread does
    wait_until("the idle release", || log.input_events().contains(&SinkEvent::Key(SHIFT, false)));
    h.shutdown();
}

#[test]
fn shutdown_and_drop_release_what_is_held() {
    for use_shutdown in [true, false] {
        let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
        let epoch = InputEpoch::new();
        let (tx, rx) = sync_channel(128);
        let h = spawn(sink, maps(), epoch.clone(), Config::default(), tx).unwrap();
        h.execute("hold", Command::Hold(name("ctrl")), EPOCH).unwrap();
        wait_report(&rx);
        if use_shutdown {
            h.shutdown();
        } else {
            drop(h);
        }
        assert_eq!(log.input_events().last(), Some(&SinkEvent::Key(CTRL, false)), "shutdown: {use_shutdown}");
    }
}

#[test]
fn a_panic_on_the_input_thread_still_releases_what_is_held() {
    // The executor's Drop runs while the thread unwinds, so a crash does not leave a key down.
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let epoch = InputEpoch::new();
    let sink = sink.on_event(|n, _| {
        assert!(n != 2, "simulated crash");
    });
    let panicking = std::thread::spawn({
        let epoch = epoch.clone();
        move || {
            let mut ex = Executor::new(sink, maps(), epoch.clone(), Config::default());
            ex.execute(&job(Command::Hold(name("shift")), &epoch));
            ex.execute(&job(Command::Hold(name("ctrl")), &epoch));
        }
    });
    assert!(panicking.join().is_err());
    let ev = log.input_events();
    assert_eq!(
        ev,
        vec![SinkEvent::Key(SHIFT, true), SinkEvent::Key(CTRL, true), SinkEvent::Key(CTRL, false), SinkEvent::Key(SHIFT, false)]
    );
}

#[test]
fn submitting_after_the_loop_has_gone_reports_closed() {
    let (sink, _log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let epoch = InputEpoch::new();
    let (tx, rx) = sync_channel(1);
    let h = spawn(sink, maps(), epoch, Config::default(), tx).unwrap();
    drop(rx); // the loop has gone: the thread ends at its next report
    h.execute("x", mv(1.0, 1.0), EPOCH).unwrap();
    wait_until("the thread to end", || h.execute("y", mv(1.0, 1.0), EPOCH) == Err(SubmitError::Closed));
}

#[test]
fn shutdown_does_not_hang_when_the_reports_channel_is_full_and_unread() {
    let (sink, _log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let epoch = InputEpoch::new();
    let (tx, rx) = sync_channel(1);
    let h = spawn(sink, maps(), epoch, Config::default(), tx).unwrap();
    // The first report fills the channel; the second blocks the thread delivering it; the rest queue up.
    for i in 0..20 {
        h.execute(format!("c{i}"), mv(1.0, 1.0), EPOCH).unwrap();
    }
    // Nobody reads any more. Shutdown must still return.
    let (done_tx, done_rx) = sync_channel::<()>(1);
    let shutdown = std::thread::spawn(move || {
        h.shutdown();
        let _ = done_tx.send(());
    });
    let acknowledged = done_rx.recv_timeout(Duration::from_secs(10)).is_ok();
    drop(rx);
    shutdown.join().unwrap();
    assert!(acknowledged, "shutdown hung on a full reports channel");
}

#[test]
fn epoch_maps_key_a_mapper_by_its_own_media_epoch() {
    use portos_skydive_media::{Epoch, FrameKind, Size, geom::Letterbox};
    let monitor = Size::new(1920, 1080);
    let display = DisplayRect::new(0, 0, 1920, 1080, 96);
    let picture = |kind| Letterbox::new(monitor, kind, display.scale(), Epoch(7));
    let mapper = Mapper::from_letterboxes(display, picture(FrameKind::Context), picture(FrameKind::Inspect)).unwrap();
    let maps = EpochMaps::new();
    maps.set(mapper);
    assert_eq!(maps.mapper(CoordEpoch(7)), Some(mapper));
    assert_eq!(maps.mapper(CoordEpoch(6)), None);
    let next = Mapper::from_letterboxes(
        display,
        Letterbox::new(monitor, FrameKind::Context, 1.0, Epoch(8)),
        Letterbox::new(monitor, FrameKind::Inspect, 1.0, Epoch(8)),
    )
    .unwrap();
    maps.set(next);
    assert_eq!(maps.mapper(CoordEpoch(7)), Some(mapper), "kept until the new display is announced");
    maps.retire_before(CoordEpoch(8));
    assert_eq!((maps.mapper(CoordEpoch(7)), maps.mapper(CoordEpoch(8))), (None, Some(next)));
}

#[test]
fn epoch_cleanup_is_not_the_first_wheel_step() {
    let (mut ex, log, epoch) = rig();
    run(&mut ex, &epoch, Command::Hold(name("shift")));
    log.clear();
    epoch.bump();
    let r = run(&mut ex, &epoch, Command::Scroll { dx: 0.0, dy: -120.0 });
    assert_eq!(r.outcome, Outcome::Succeeded);
    assert_eq!(log.input_events(), [SinkEvent::Key(SHIFT, false), SinkEvent::Wheel(Axis::Vertical, -120)]);
    assert_eq!(r.timing.input.accepted, 2);
    assert_eq!(r.timing.effect.accepted, 1);
    assert!(r.timing.effect.first_accepted.is_some());
    assert_eq!(r.timing.effect.first_accepted, r.timing.input.last_accepted);
    assert_eq!(r.timing.effect.last_accepted, r.timing.input.last_accepted);
    let logged: Vec<_> = r.timing.log.iter().map(|s| s.kind).collect();
    assert_eq!(logged, [StepKind::Wheel], "a cleanup release is not one of the command's steps");
}

#[test]
fn a_double_click_logs_each_button_edge_with_its_send_times() {
    let (mut ex, _log, epoch) = rig();
    let r = run(&mut ex, &epoch, Command::Click { button: Button::Left, count: 2 });
    assert_eq!(r.outcome, Outcome::Succeeded);
    let steps: Vec<_> = r.timing.log.iter().copied().collect();
    let kinds: Vec<_> = steps.iter().map(|s| s.kind).collect();
    assert_eq!(kinds, [StepKind::ButtonDown, StepKind::ButtonUp, StepKind::ButtonDown, StepKind::ButtonUp]);
    assert_eq!(r.timing.log.omitted, 0);
    for s in &steps {
        let (first, last) = (s.first_send.unwrap(), s.last_send.unwrap());
        assert!(s.start <= first && first <= last && last <= s.end, "{s:?}");
        assert!(s.accepted && s.calls == 1, "{s:?}");
    }
    assert!(steps.windows(2).all(|w| w[0].end <= w[1].start), "one after another");
}
