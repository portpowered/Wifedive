use super::*;

/// Feed the callback directly. No hook, key injection or desktop API is involved.
#[test]
fn injected_tab_and_a_tab_with_a_pending_shortcut_modifier_cannot_continue() {
    use HookEvent::{KeyDown, KeyUp};
    const TAB: u8 = 0x09;
    const CTRL: u8 = 0xa2;
    let hotkey = Some([3, b'W']);
    let epoch = InputEpoch::new();
    let mut chord = Chord::default();
    chord.feed(KeyDown(CTRL), hotkey, &epoch, |_| unreachable!());
    let (tx, physical) = sync_channel(4);
    let (keys, controls) = sync_channel(4);
    let ctx = Ctx {
        epoch: epoch.clone(),
        tx: Box::new(move |p| tx.try_send(p)),
        plain_key: Box::new(move |vk| keys.try_send(vk).is_ok()),
        counters: Arc::default(),
        classifier: Classifier::new(),
        hotkey,
        start_press: None,
        chord,
        last_edge: Instant::now(),
        deadzone: DeadZone::off(),
    };
    CTX.with(|c| *c.borrow_mut() = Some(ctx));
    for event in [KeyDown(TAB), KeyUp(TAB), KeyUp(CTRL)] {
        report(event, None, false, |_| false);
    }
    report(KeyDown(TAB), None, true, |_| false);
    assert!(controls.try_recv().is_err());
    report(KeyDown(TAB), None, false, |_| false);
    report(KeyUp(TAB), None, false, |_| false);
    CTX.with(|c| *c.borrow_mut() = None);
    assert_eq!(controls.try_iter().collect::<Vec<_>>(), [TAB]);
    assert_eq!(physical.try_iter().map(|p| p.kind).collect::<Vec<_>>(), [Kind::Down, Kind::Down, Kind::Up, Kind::Up]);
    assert_eq!(epoch.get(), 4);
}

#[test]
fn injected_shift_hold_modifies_physical_tab_without_entering_the_guard() {
    use HookEvent::{KeyDown, KeyUp};
    const TAB: u8 = 0x09;
    const SHIFT: u8 = 0xa0;
    let epoch = InputEpoch::new();
    let (tx, physical) = sync_channel(4);
    let (keys, controls) = sync_channel(4);
    let ctx = Ctx {
        epoch: epoch.clone(),
        tx: Box::new(move |p| tx.try_send(p)),
        plain_key: Box::new(move |vk| keys.try_send(vk).is_ok()),
        counters: Arc::default(),
        classifier: Classifier::new(),
        hotkey: None,
        start_press: None,
        chord: Chord::default(),
        last_edge: Instant::now(),
        deadzone: DeadZone::off(),
    };
    CTX.with(|c| *c.borrow_mut() = Some(ctx));
    // Synthetic computer.hold and release. The fake OS applies each event after its callback.
    report(KeyDown(SHIFT), None, true, |_| false);
    for event in [KeyDown(TAB), KeyUp(TAB)] {
        report(event, None, false, |vk| vk == SHIFT);
    }
    report(KeyUp(SHIFT), None, true, |vk| vk == SHIFT);
    assert!(controls.try_recv().is_err());
    report(KeyDown(TAB), None, false, |_| false);
    report(KeyUp(TAB), None, false, |_| false);
    CTX.with(|c| *c.borrow_mut() = None);
    assert_eq!(controls.try_iter().collect::<Vec<_>>(), [TAB]);
    assert_eq!(physical.try_iter().map(|p| p.kind).collect::<Vec<_>>(), [Kind::Down, Kind::Up]);
    assert_eq!(epoch.get(), 2);
}

/// The dead zone on the hook callback: jitter and moves with no change neither bump the epoch nor
/// queue anything; a real move does; our injected move shifts the anchor; clicks and keys count.
#[test]
fn pointer_jitter_inside_the_dead_zone_is_not_input() {
    use HookEvent::{ButtonDown, ButtonUp, KeyDown, KeyUp, MouseMove};
    let epoch = InputEpoch::new();
    let (tx, physical) = sync_channel(64);
    let counters: Arc<Counters> = Arc::default();
    let mut deadzone = DeadZone::new(portos_skydive_input::deadzone::DEFAULT_DEADZONE_PX, 144);
    deadzone.seed(Point::new(500, 500));
    let ctx = Ctx {
        epoch: epoch.clone(),
        tx: Box::new(move |p| tx.try_send(p)),
        plain_key: Box::new(|_| false),
        counters: Arc::clone(&counters),
        classifier: Classifier::new(),
        hotkey: None,
        start_press: None,
        chord: Chord::default(),
        last_edge: Instant::now(),
        deadzone,
    };
    CTX.with(|c| *c.borrow_mut() = Some(ctx));
    let at = |x, y| Some(Point::new(x, y));
    for i in 0..3_000 {
        let d = 1 + i % 3;
        report(MouseMove, at(500 + d, 500 - d), false, |_| false);
        report(MouseMove, at(500, 500), false, |_| false);
    }
    assert_eq!((epoch.get(), physical.try_iter().count()), (0, 0), "jitter of 1 to 3 px is not input");
    report(MouseMove, at(520, 500), false, |_| false);
    assert_eq!(epoch.get(), 1, "20 px is");
    report(MouseMove, at(900, 300), true, |_| false);
    report(MouseMove, at(902, 300), false, |_| false);
    assert_eq!(epoch.get(), 1, "2 px after our own move is not");
    for event in [ButtonDown(Button(0)), ButtonUp(Button(0)), KeyDown(0x41), KeyUp(0x41)] {
        report(event, if matches!(event, KeyDown(_) | KeyUp(_)) { None } else { at(902, 300) }, false, |_| false);
    }
    CTX.with(|c| *c.borrow_mut() = None);
    assert_eq!(epoch.get(), 5, "a click and a key count as before");
    let kinds: Vec<_> = physical.try_iter().map(|p| (p.scope, p.kind)).collect();
    assert_eq!(
        kinds,
        [
            (Scope::Pointer, Kind::Motion),
            (Scope::All, Kind::Down),
            (Scope::All, Kind::Up),
            (Scope::Keyboard, Kind::Down),
            (Scope::Keyboard, Kind::Up)
        ]
    );
    let stats = counters.snapshot();
    assert_eq!((stats.deadzone, stats.injected, stats.physical), (6_001, 1, 5), "every ignored motion is counted");
}
