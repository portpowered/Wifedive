//! The executor against the recording fake sink: every command type, the reflex path (an input
//! epoch bump stops a command mid-way and releases what is held), `release_all` on stop and on
//! shutdown, and the thread. No sleeps: the fake does not wait and the thread tests loop to a
//! deadline.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::assert_is_empty)]

use std::sync::Arc;
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::{Duration, Instant};

use portos_desktop_contract::keys::Key;
use portos_skydive_input::command::{Button, Command, Coord, KeyRef};
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::{CoordEpoch, ExecReport, Execute, Failure, InputEpoch, Outcome};
use portos_skydive_input::executor::{Config, EpochMaps, Executor, FixedMap, MapSource, RelativeMode, SubmitError, spawn};
use portos_skydive_input::fake::{FakeSink, SinkEvent, SinkLog};
use portos_skydive_input::keymap::{KeyError, Modifier, Modifiers};
use portos_skydive_input::sink::{Axis, KeyPhase};
use serde_json::json;

const CTRL: Key = Key { vk: 0x11, extended: false };
const SHIFT: Key = Key { vk: 0x10, extended: false };
const ALT: Key = Key { vk: 0x12, extended: false };
const HOME: Key = Key { vk: 0x24, extended: true };
const BACKSPACE: Key = Key { vk: 0x08, extended: false };
const ENTER: Key = Key { vk: 0x0D, extended: false };
const C: Key = Key { vk: 0x43, extended: false };
const EPOCH: CoordEpoch = CoordEpoch(1);

fn display() -> DisplayRect {
    // 2048x1320: exactly twice the context frame, so a picture pixel is two screen pixels.
    DisplayRect::new(0, 0, 2048, 1320, 96)
}

fn maps() -> Arc<FixedMap> {
    Arc::new(FixedMap(Mapper::new(display()).unwrap()))
}

fn rig() -> (Executor<FakeSink>, SinkLog, InputEpoch) {
    let (sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let epoch = InputEpoch::new();
    (Executor::new(sink, maps(), epoch.clone(), Config::default()), log, epoch)
}

fn job(cmd: Command, epoch: &InputEpoch) -> Execute {
    Execute { id: "c1".into(), cmd, epoch: EPOCH, input_epoch: epoch.get() }
}

fn run(ex: &mut Executor<FakeSink>, epoch: &InputEpoch, cmd: Command) -> ExecReport {
    ex.execute(&job(cmd, epoch))
}

fn wire(v: serde_json::Value) -> Command {
    Command::from_wire(&v).unwrap()
}

fn mv(x: f64, y: f64) -> Command {
    Command::Move { x: Coord::Absolute(x), y: Coord::Absolute(y) }
}

fn rel(x: f64, y: f64) -> Command {
    Command::Move { x: Coord::Relative(x), y: Coord::Relative(y) }
}

fn name(n: &str) -> KeyRef {
    KeyRef::Name(n.to_owned())
}

// --- Every command type ------------------------------------------------------------------

#[test]
fn move_absolute_maps_through_the_letterbox() {
    let (mut ex, log, e) = rig();
    let r = run(&mut ex, &e, mv(400.0, 300.0));
    assert_eq!(r.outcome, Outcome::Succeeded);
    assert_eq!(log.input_events(), vec![SinkEvent::Move(ScreenPx { x: 800, y: 600 })]);
    assert_eq!(r.id, "c1");
    assert!(r.finished >= r.started);
}

#[test]
fn move_relative_is_scaled_from_the_pointer_and_stops_at_the_display_edge() {
    let (mut ex, log, e) = rig();
    // The pointer starts at (100, 100); 5 picture pixels are 10 screen pixels.
    assert_eq!(run(&mut ex, &e, rel(5.0, -3.0)).outcome, Outcome::Succeeded);
    assert_eq!(run(&mut ex, &e, rel(-1000.0, 0.0)).outcome, Outcome::Succeeded);
    assert_eq!(log.input_events(), vec![SinkEvent::Move(ScreenPx { x: 110, y: 94 }), SinkEvent::Move(ScreenPx { x: 0, y: 94 })]);
}

#[test]
fn move_relative_in_desktop_points_uses_the_display_scale() {
    let (sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let epoch = InputEpoch::new();
    let hi_dpi = Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 192)).unwrap();
    let cfg = Config { relative: RelativeMode::DesktopPoints, ..Config::default() };
    let mut ex = Executor::new(sink, Arc::new(FixedMap(hi_dpi)), epoch.clone(), cfg);
    assert_eq!(run(&mut ex, &epoch, rel(10.0, 5.0)).outcome, Outcome::Succeeded);
    assert_eq!(log.input_events(), vec![SinkEvent::Move(ScreenPx { x: 120, y: 110 })], "200 %: a point is two pixels");
}

#[test]
fn a_move_outside_the_picture_fails_and_sends_nothing() {
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let epoch = InputEpoch::new();
    let wide = Mapper::new(DisplayRect::new(0, 0, 1920, 1080, 96)).unwrap();
    let mut ex = Executor::new(sink, Arc::new(FixedMap(wide)), epoch.clone(), Config::default());
    // The 1920x1080 display's context picture is 1024x576: y 600 is below it.
    let r = run(&mut ex, &epoch, mv(500.0, 600.0));
    assert!(matches!(r.outcome, Outcome::Failed(Failure::OutOfBounds(_))), "{:?}", r.outcome);
    assert_eq!(r.outcome.wire(), ("failed", Some("invalid_command")));
    assert!(log.input_events().is_empty());
    // One absolute axis outside the picture fails even when the other is relative.
    let r = run(&mut ex, &epoch, Command::Move { x: Coord::Relative(1.0), y: Coord::Absolute(576.0) });
    assert!(matches!(r.outcome, Outcome::Failed(Failure::OutOfBounds(_))));
    assert!(log.input_events().is_empty());
}

#[test]
fn an_unknown_coordinate_epoch_fails() {
    struct NoMaps;
    impl MapSource for NoMaps {
        fn mapper(&self, _: CoordEpoch) -> Option<Mapper> {
            None
        }
    }
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let epoch = InputEpoch::new();
    let mut ex = Executor::new(sink, Arc::new(NoMaps), epoch.clone(), Config::default());
    assert_eq!(run(&mut ex, &epoch, mv(1.0, 1.0)).outcome, Outcome::Failed(Failure::UnknownEpoch(EPOCH)));
    assert_eq!(
        run(&mut ex, &epoch, mv(1.0, 1.0)).outcome.wire(),
        ("failed", Some("execution_failed")),
        "only a point off the picture is invalid_command"
    );
    assert!(log.input_events().is_empty());
}

#[test]
fn click_each_button_and_count() {
    let (mut ex, log, e) = rig();
    for (b, count) in [(Button::Left, 1u8), (Button::Right, 1), (Button::Middle, 1), (Button::Left, 2)] {
        log.clear();
        assert_eq!(run(&mut ex, &e, Command::Click { button: b, count }).outcome, Outcome::Succeeded);
        let want: Vec<SinkEvent> = (0..count).flat_map(|_| [SinkEvent::Button(b, true), SinkEvent::Button(b, false)]).collect();
        assert_eq!(log.input_events(), want);
        assert!(ex.ledger().is_empty(), "a click leaves nothing down");
    }
}

#[test]
fn press_a_named_key_and_a_character() {
    let (mut ex, log, e) = rig();
    assert_eq!(run(&mut ex, &e, Command::Press(name("enter"))).outcome, Outcome::Succeeded);
    assert_eq!(log.input_events(), vec![SinkEvent::Key(ENTER, true), SinkEvent::Key(ENTER, false)]);
    log.clear();
    assert_eq!(run(&mut ex, &e, Command::Press(KeyRef::Char('r'))).outcome, Outcome::Succeeded);
    assert_eq!(log.input_events(), vec![SinkEvent::Char('r', KeyPhase::Tap)]);
    log.clear();
    // delete is the Backspace key.
    assert_eq!(run(&mut ex, &e, Command::Press(name("delete"))).outcome, Outcome::Succeeded);
    assert_eq!(log.input_events(), vec![SinkEvent::Key(BACKSPACE, true), SinkEvent::Key(BACKSPACE, false)]);
}

#[test]
fn press_fn_and_unknown_keys_fail() {
    let (mut ex, log, e) = rig();
    let r = run(&mut ex, &e, Command::Press(name("fn")));
    assert!(matches!(r.outcome, Outcome::Failed(Failure::Key(_))), "{:?}", r.outcome);
    let r = run(&mut ex, &e, Command::Press(name("hyper")));
    assert!(matches!(r.outcome, Outcome::Failed(Failure::Key(_))));
    assert!(log.input_events().is_empty());
}

#[test]
fn text_goes_as_unicode_in_chunks_of_sixteen_with_enter_for_newlines() {
    let (mut ex, log, e) = rig();
    let text = "0123456789abcdefghij\nsecond 🎉 line\tend";
    assert_eq!(run(&mut ex, &e, Command::Text(text.to_owned())).outcome, Outcome::Succeeded);
    let ev = log.input_events();
    let tab = Key { vk: 0x09, extended: false };
    assert_eq!(
        ev,
        vec![
            SinkEvent::Text("0123456789abcdef".into()),
            SinkEvent::Text("ghij".into()),
            SinkEvent::Key(ENTER, true),
            SinkEvent::Key(ENTER, false),
            SinkEvent::Text("second 🎉 line".into()),
            SinkEvent::Key(tab, true),
            SinkEvent::Key(tab, false),
            SinkEvent::Text("end".into()),
        ]
    );
    for e in ev {
        if let SinkEvent::Text(s) = e {
            assert!(s.chars().count() <= 16);
        }
    }
}

#[test]
fn a_long_text_is_8_kib_in_order() {
    let (mut ex, log, e) = rig();
    let text: String = (0..8192).map(|i| char::from(b'a' + u8::try_from(i % 26).unwrap())).collect();
    assert_eq!(run(&mut ex, &e, Command::Text(text.clone())).outcome, Outcome::Succeeded);
    let sent: String = log.input_events().into_iter().filter_map(|e| if let SinkEvent::Text(s) = e { Some(s) } else { None }).collect();
    assert_eq!(sent, text);
}

#[test]
fn text_that_looks_like_a_command_is_just_text() {
    let (mut ex, log, e) = rig();
    let text = "computer.hotkey cmd+q";
    assert_eq!(run(&mut ex, &e, Command::Text(text.into())).outcome, Outcome::Succeeded);
    assert_eq!(log.input_events(), vec![SinkEvent::Text("computer.hotkey ".into()), SinkEvent::Text("cmd+q".into())]);
}

#[test]
fn hotkeys_send_their_windows_chords() {
    let (mut ex, log, e) = rig();
    assert_eq!(run(&mut ex, &e, Command::Hotkey("space_left".into())).outcome, Outcome::Succeeded);
    let win = Key { vk: 0x5B, extended: true };
    let left = Key { vk: 0x25, extended: true };
    assert_eq!(
        log.input_events(),
        vec![
            SinkEvent::Key(CTRL, true),
            SinkEvent::Key(win, true),
            SinkEvent::Key(left, true),
            SinkEvent::Key(left, false),
            SinkEvent::Key(win, false),
            SinkEvent::Key(CTRL, false),
        ]
    );
    log.clear();
    assert_eq!(run(&mut ex, &e, Command::Hotkey("cmd+backspace".into())).outcome, Outcome::Succeeded);
    assert_eq!(
        log.input_events(),
        vec![
            SinkEvent::Key(SHIFT, true),
            SinkEvent::Key(HOME, true),
            SinkEvent::Key(HOME, false),
            SinkEvent::Key(SHIFT, false),
            SinkEvent::Key(BACKSPACE, true),
            SinkEvent::Key(BACKSPACE, false),
        ]
    );
    assert!(ex.ledger().is_empty());
}

#[test]
fn spotlight_succeeds_and_unknown_hotkeys_and_refusals_fail_without_input() {
    let (mut ex, log, e) = rig();
    assert_eq!(run(&mut ex, &e, Command::Hotkey("spotlight".into())).outcome, Outcome::Succeeded);
    for h in ["no_such_hotkey", "cmd+option+escape", "fn"] {
        let r = run(&mut ex, &e, Command::Hotkey(h.into()));
        assert!(matches!(r.outcome, Outcome::Failed(Failure::Key(_))), "{h}: {:?}", r.outcome);
    }
    assert!(log.input_events().is_empty());
}

#[test]
fn a_hotkey_with_input_held_is_refused() {
    let (mut ex, log, e) = rig();
    run(&mut ex, &e, Command::Hold(name("shift")));
    log.clear();
    assert_eq!(run(&mut ex, &e, Command::Hotkey("space_left".into())).outcome, Outcome::Failed(Failure::HeldInput));
    assert!(log.input_events().is_empty());
}

#[test]
fn scroll_up_down_and_sideways_in_wheel_units() {
    let (mut ex, log, e) = rig();
    assert_eq!(run(&mut ex, &e, wire(json!({"type": "computer.scroll", "dy": -120, "dx": 0}))).outcome, Outcome::Succeeded);
    assert_eq!(log.input_events(), vec![SinkEvent::Wheel(Axis::Vertical, -120)], "positive is up, so negative scrolls down");
    log.clear();
    assert_eq!(run(&mut ex, &e, wire(json!({"type": "computer.scroll", "dy": 50, "dx": -30}))).outcome, Outcome::Succeeded);
    assert_eq!(log.input_events(), vec![SinkEvent::Wheel(Axis::Vertical, 50), SinkEvent::Wheel(Axis::Horizontal, -30)]);
    log.clear();
    // 1000 units go in steps of at most 360, not one burst.
    assert_eq!(run(&mut ex, &e, wire(json!({"type": "computer.scroll", "dy": 1000}))).outcome, Outcome::Succeeded);
    assert_eq!(
        log.input_events(),
        vec![SinkEvent::Wheel(Axis::Vertical, 360), SinkEvent::Wheel(Axis::Vertical, 360), SinkEvent::Wheel(Axis::Vertical, 280)]
    );
    log.clear();
    assert_eq!(run(&mut ex, &e, wire(json!({"type": "computer.scroll"}))).outcome, Outcome::Succeeded);
    assert!(log.input_events().is_empty());
}

#[test]
fn drag_holds_the_button_through_moves_until_release() {
    let (mut ex, log, e) = rig();
    assert_eq!(run(&mut ex, &e, mv(50.0, 50.0)).outcome, Outcome::Succeeded);
    assert_eq!(run(&mut ex, &e, Command::Drag { button: Button::Left }).outcome, Outcome::Succeeded);
    assert!(ex.ledger().buttons_down());
    // A second drag of the same button changes nothing.
    assert_eq!(run(&mut ex, &e, Command::Drag { button: Button::Left }).outcome, Outcome::Succeeded);
    log.clear();
    // 100 picture px = 200 screen px: steps of at most 24 px, so 9 moves with 8 ms pauses between.
    assert_eq!(run(&mut ex, &e, mv(150.0, 50.0)).outcome, Outcome::Succeeded);
    let ev = log.events();
    let moves: Vec<ScreenPx> = ev.iter().filter_map(|e| if let SinkEvent::Move(p) = e { Some(*p) } else { None }).collect();
    assert_eq!(moves.len(), 9);
    assert_eq!(moves.last(), Some(&ScreenPx { x: 300, y: 100 }), "ends exactly on the target");
    assert!(moves.windows(2).all(|w| w[1].x > w[0].x && w[1].x - w[0].x <= 25));
    assert_eq!(ev.iter().filter(|e| matches!(e, SinkEvent::Pause(d) if *d == Duration::from_millis(8))).count(), 8);
    log.clear();
    assert_eq!(run(&mut ex, &e, Command::Release).outcome, Outcome::Succeeded);
    assert_eq!(log.input_events(), vec![SinkEvent::Button(Button::Left, false)]);
    assert!(ex.ledger().is_empty());
}

#[test]
fn hold_and_release_keys_characters_and_modifiers() {
    let (mut ex, log, e) = rig();
    assert_eq!(run(&mut ex, &e, Command::Hold(name("shift"))).outcome, Outcome::Succeeded);
    assert_eq!(run(&mut ex, &e, Command::Hold(name("cmd"))).outcome, Outcome::Succeeded);
    assert_eq!(run(&mut ex, &e, Command::Hold(KeyRef::Char('a'))).outcome, Outcome::Succeeded);
    assert_eq!(log.input_events(), vec![SinkEvent::Key(SHIFT, true), SinkEvent::Key(CTRL, true), SinkEvent::Char('a', KeyPhase::Down)]);
    let r = run(&mut ex, &e, Command::Release);
    assert_eq!(r.held, Modifiers::NONE, "nothing is held after a release");
    log.clear();
    run(&mut ex, &e, Command::Hold(name("option")));
    let held = run(&mut ex, &e, Command::Hold(name("shift"))).held;
    assert_eq!(held, Modifiers::NONE.with(Modifier::Option).with(Modifier::Shift), "the report carries the held modifiers");
    assert_eq!(log.input_events(), vec![SinkEvent::Key(ALT, true), SinkEvent::Key(SHIFT, true)]);
    assert_eq!(run(&mut ex, &e, Command::Hold(name("fn"))).outcome, Outcome::Failed(Failure::Key(KeyError::NoFnKey)));
}

#[test]
fn release_with_nothing_held_succeeds_and_sends_nothing() {
    let (mut ex, log, e) = rig();
    assert_eq!(run(&mut ex, &e, Command::Release).outcome, Outcome::Succeeded);
    assert!(log.input_events().is_empty());
}

#[test]
fn a_held_cmd_makes_a_pressed_key_a_ctrl_shortcut_and_a_navigation_remap() {
    let (mut ex, log, e) = rig();
    run(&mut ex, &e, Command::Hold(name("cmd")));
    log.clear();
    // cmd held (as Ctrl) + press c: Ctrl+C with Ctrl already down, so just the tap.
    assert_eq!(run(&mut ex, &e, Command::Press(KeyRef::Char('c'))).outcome, Outcome::Succeeded);
    assert_eq!(log.input_events(), vec![SinkEvent::Key(C, true), SinkEvent::Key(C, false)]);
    log.clear();
    // cmd held + press left is Home: Ctrl is lifted for the tap and put back.
    assert_eq!(run(&mut ex, &e, Command::Press(name("left"))).outcome, Outcome::Succeeded);
    assert_eq!(
        log.input_events(),
        vec![SinkEvent::Key(CTRL, false), SinkEvent::Key(HOME, true), SinkEvent::Key(HOME, false), SinkEvent::Key(CTRL, true)]
    );
    assert!(ex.ledger().key_down(CTRL), "cmd is still held afterwards");
    // hold cmd + click: the click goes in while Ctrl is down.
    assert_eq!(run(&mut ex, &e, Command::Click { button: Button::Left, count: 1 }).outcome, Outcome::Succeeded);
    assert!(ex.ledger().key_down(CTRL));
}

#[test]
fn press_a_character_while_only_shift_is_held_uses_the_layout() {
    let (mut ex, log, e) = rig();
    run(&mut ex, &e, Command::Hold(name("shift")));
    log.clear();
    run(&mut ex, &e, Command::Press(KeyRef::Char('a')));
    assert_eq!(log.input_events(), vec![SinkEvent::Char('a', KeyPhase::Tap)]);
}

#[test]
fn a_sink_failure_is_a_failed_command() {
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let sink = sink.fail_from(1);
    let epoch = InputEpoch::new();
    let mut ex = Executor::new(sink, maps(), epoch.clone(), Config::default());
    let r = run(&mut ex, &epoch, mv(1.0, 1.0));
    assert!(matches!(r.outcome, Outcome::Failed(Failure::Sink(_))));
    assert!(log.input_events().is_empty());
}

#[test]
fn a_failed_click_releases_the_button_it_put_down() {
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let epoch = InputEpoch::new();
    let mut ex = Executor::new(sink.fail_at(2), maps(), epoch.clone(), Config::default());
    let r = run(&mut ex, &epoch, Command::Click { button: Button::Left, count: 1 });
    assert!(matches!(r.outcome, Outcome::Failed(Failure::Sink(_))), "{:?}", r.outcome);
    assert!(ex.ledger().is_empty(), "nothing the click put down stays held");
    assert_eq!(log.input_events(), vec![SinkEvent::Button(Button::Left, true), SinkEvent::Button(Button::Left, false)]);
    assert_eq!(r.held, Modifiers::NONE);
}

#[test]
fn a_failed_chord_releases_its_keys_but_not_the_models_holds() {
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let epoch = InputEpoch::new();
    // Call 1 is the hold; "c" with cmd held is ctrl+c: c down (2) works, c up (3) fails.
    let mut ex = Executor::new(sink.fail_at(3), maps(), epoch.clone(), Config::default());
    assert_eq!(run(&mut ex, &epoch, Command::Hold(name("cmd"))).outcome, Outcome::Succeeded);
    let r = run(&mut ex, &epoch, Command::Press(name("c")));
    assert!(matches!(r.outcome, Outcome::Failed(Failure::Sink(_))), "{:?}", r.outcome);
    assert!(!ex.ledger().key_down(C), "the key the chord put down is released: {:?}", log.input_events());
    assert!(ex.ledger().key_down(CTRL), "the model's own cmd hold stays");
    assert_eq!(r.held, Modifiers::NONE.with(Modifier::Cmd));
    assert_eq!(log.input_events().last(), Some(&SinkEvent::Key(C, false)));
}

#[test]
fn a_chord_failing_on_its_second_call_leaves_nothing_down() {
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let epoch = InputEpoch::new();
    let mut ex = Executor::new(sink.fail_at(2), maps(), epoch.clone(), Config::default());
    let r = run(&mut ex, &epoch, Command::Hotkey("cmd+backspace".into()));
    assert!(matches!(r.outcome, Outcome::Failed(Failure::Sink(_))), "{:?}", r.outcome);
    assert!(ex.ledger().is_empty(), "{:?}", log.input_events());
    assert_eq!(r.held, Modifiers::NONE);
    let ev = log.input_events();
    let downs = ev.iter().filter(|e| matches!(e, SinkEvent::Key(_, true))).count();
    let ups = ev.iter().filter(|e| matches!(e, SinkEvent::Key(_, false))).count();
    assert_eq!((downs, ups), (1, 1), "the one key that went down came back up: {ev:?}");
}

#[test]
fn a_relative_move_after_real_input_starts_from_where_the_pointer_is() {
    let (mut ex, log, e) = rig();
    assert_eq!(run(&mut ex, &e, rel(5.0, 0.0)).outcome, Outcome::Succeeded); // (100,100) -> (110,100)
    e.bump(); // a person touched the machine
    log.set_cursor(ScreenPx { x: 500, y: 400 }); // and moved the pointer
    log.clear();
    assert_eq!(run(&mut ex, &e, rel(5.0, 0.0)).outcome, Outcome::Succeeded);
    assert_eq!(log.input_events(), vec![SinkEvent::Move(ScreenPx { x: 510, y: 400 })]);
}

#[path = "executor/reflex.rs"]
mod reflex;
