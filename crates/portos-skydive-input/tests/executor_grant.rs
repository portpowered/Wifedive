//! The executor asking its maps before each step (wire Task 19): a refused step fails with the
//! maps' reason and sends nothing; key-ups and releases are never asked. The maps here are a
//! fence (`Fenced`), not the display grant: the input crate stays policy-free.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::assert_is_empty)]

use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};

use portos_desktop_contract::keys::Key;
use portos_skydive_input::command::{Button, Command, Coord, KeyRef};
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::{CoordEpoch, ExecReport, Execute, Failure, InputEpoch, Outcome};
use portos_skydive_input::executor::{Config, Executor, FixedMap, MapSource};
use portos_skydive_input::fake::{FakeSink, SinkEvent, SinkLog};

const CTRL: Key = Key { vk: 0x11, extended: false };
const HOME: Key = Key { vk: 0x24, extended: true };
/// Every key step allowed.
const ALL: i32 = i32::MAX;

/// Maps that refuse pointer steps right of `x`, and key steps once `keys` checks have been
/// allowed.
struct Fenced {
    inner: FixedMap,
    x: i32,
    keys: Arc<AtomicI32>,
}

impl MapSource for Fenced {
    fn mapper(&self, epoch: CoordEpoch) -> Option<Mapper> {
        self.inner.mapper(epoch)
    }

    fn allow_pointer(&self, at: ScreenPx) -> Result<(), &'static str> {
        if at.x > self.x { Err("OUTSIDE_GRANT") } else { Ok(()) }
    }

    fn allow_keys(&self) -> Result<(), &'static str> {
        let left = self.keys.fetch_sub(1, Ordering::AcqRel);
        if left > 0 { Ok(()) } else { Err("OWN_WINDOW") }
    }
}

struct Rig {
    ex: Executor<FakeSink>,
    log: SinkLog,
    epoch: InputEpoch,
    keys: Arc<AtomicI32>,
}

/// 2048x1320 screen pixels, twice the context frame.
fn fenced(x: i32, keys: i32) -> Rig {
    let (sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let epoch = InputEpoch::new();
    let keys = Arc::new(AtomicI32::new(keys));
    let inner = FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap());
    let maps = Arc::new(Fenced { inner, x, keys: Arc::clone(&keys) });
    Rig { ex: Executor::new(sink, maps, epoch.clone(), Config::default()), log, epoch, keys }
}

impl Rig {
    fn run(&mut self, cmd: Command) -> ExecReport {
        self.ex.execute(&Execute { id: "c1".into(), cmd, epoch: CoordEpoch(1), input_epoch: self.epoch.get() })
    }
}

fn mv(x: f64, y: f64) -> Command {
    Command::Move { x: Coord::Absolute(x), y: Coord::Absolute(y) }
}

fn name(n: &str) -> KeyRef {
    KeyRef::Name(n.to_owned())
}

fn refused(r: &'static str) -> Outcome {
    Outcome::Failed(Failure::Refused(r))
}

#[test]
fn a_refused_pointer_step_fails_with_its_reason_and_sends_nothing() {
    let mut r = fenced(1000, ALL);
    let report = r.run(mv(600.0, 300.0));
    assert_eq!(report.outcome, refused("OUTSIDE_GRANT"));
    assert_eq!(report.outcome.wire(), ("failed", Some("execution_failed")));
    assert!(r.log.input_events().is_empty());
    // A click at the pointer (100, 100) is allowed; once the pointer is past the fence it is not.
    assert_eq!(r.run(Command::Click { button: Button::Left, count: 1 }).outcome, Outcome::Succeeded);
    r.log.clear();
    r.log.set_cursor(ScreenPx { x: 1500, y: 100 });
    r.epoch.bump(); // the pointer moved: the executor reads it again
    assert_eq!(r.run(Command::Click { button: Button::Left, count: 1 }).outcome, refused("OUTSIDE_GRANT"));
    assert_eq!(r.run(Command::Scroll { dx: 0.0, dy: 120.0 }).outcome, refused("OUTSIDE_GRANT"));
    assert!(r.log.input_events().is_empty());
}

#[test]
fn a_drag_to_a_refused_point_does_not_move_at_all() {
    let mut r = fenced(400, ALL);
    assert_eq!(r.run(Command::Drag { button: Button::Left }).outcome, Outcome::Succeeded);
    let down = r.log.input_events();
    assert_eq!(down, [SinkEvent::Button(Button::Left, true)]);
    // From (100, 100) to (800, 100): its end is past the fence, so not one step is taken.
    assert_eq!(r.run(mv(400.0, 50.0)).outcome, refused("OUTSIDE_GRANT"));
    assert_eq!(r.log.input_events(), down, "nothing moved");
    // A drag that ends inside the fence still moves in steps.
    assert_eq!(r.run(mv(150.0, 50.0)).outcome, Outcome::Succeeded);
    assert!(r.log.input_events().iter().filter(|e| matches!(e, SinkEvent::Move(_))).count() > 1);
    // The button is the model's own (its `drag`), so it stays down until a release.
    assert!(!r.ex.ledger().is_empty());
    r.ex.release_all();
    assert_eq!(r.log.input_events().last(), Some(&SinkEvent::Button(Button::Left, false)));
}

#[test]
fn refused_key_steps_send_nothing_and_releases_still_go() {
    let mut r = fenced(i32::MAX, 0);
    for cmd in [Command::Press(name("a")), Command::Press(KeyRef::Char('a')), Command::Hold(name("shift")), Command::Text("hi\n".into())] {
        assert_eq!(r.run(cmd.clone()).outcome, refused("OWN_WINDOW"), "{cmd:?}");
    }
    assert!(r.log.input_events().is_empty());
    assert_eq!(r.run(Command::Release).outcome, Outcome::Succeeded);
}

#[test]
fn a_combo_refused_after_its_lift_leaves_the_lifted_modifier_up_and_released() {
    // cmd held (as Ctrl); press left is Home with Ctrl lifted for the tap.
    let mut r = fenced(i32::MAX, 1);
    assert_eq!(r.run(Command::Hold(name("cmd"))).outcome, Outcome::Succeeded);
    r.log.clear();
    // Home itself is refused: Ctrl was lifted and is not pressed again.
    assert_eq!(r.run(Command::Press(name("left"))).outcome, refused("OWN_WINDOW"));
    assert_eq!(r.log.input_events(), [SinkEvent::Key(CTRL, false)]);
    assert!(r.ex.ledger().is_empty(), "Ctrl is up, so it is no longer held: {:?}", r.ex.ledger());
}

#[test]
fn the_lifted_modifier_goes_back_down_only_where_keys_may_go() {
    // Allowed: the hold, Home; refused: Ctrl going back down.
    let mut r = fenced(i32::MAX, 2);
    assert_eq!(r.run(Command::Hold(name("cmd"))).outcome, Outcome::Succeeded);
    r.log.clear();
    assert_eq!(r.run(Command::Press(name("left"))).outcome, refused("OWN_WINDOW"));
    assert_eq!(r.log.input_events(), [SinkEvent::Key(CTRL, false), SinkEvent::Key(HOME, true), SinkEvent::Key(HOME, false)]);
    assert!(r.ex.ledger().is_empty(), "{:?}", r.ex.ledger());
    // With keys allowed again the same press puts Ctrl back as before.
    r.keys.store(ALL, Ordering::Release);
    assert_eq!(r.run(Command::Hold(name("cmd"))).outcome, Outcome::Succeeded);
    r.log.clear();
    assert_eq!(r.run(Command::Press(name("left"))).outcome, Outcome::Succeeded);
    assert_eq!(r.log.input_events().last(), Some(&SinkEvent::Key(CTRL, true)));
    assert!(r.ex.ledger().key_down(CTRL));
}

/// Maps that let each step through after the input epoch moved, as a release (a secure desktop,
/// real input) does while a step waits on a paused call.
struct Waited {
    inner: FixedMap,
    epoch: InputEpoch,
}

impl MapSource for Waited {
    fn mapper(&self, epoch: CoordEpoch) -> Option<Mapper> {
        self.inner.mapper(epoch)
    }

    fn allow_pointer(&self, _at: ScreenPx) -> Result<(), &'static str> {
        self.epoch.bump();
        Ok(())
    }
}

#[test]
fn a_step_let_through_after_a_release_is_interrupted_and_sends_nothing() {
    let (sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let epoch = InputEpoch::new();
    let inner = FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap());
    let maps = Arc::new(Waited { inner, epoch: epoch.clone() });
    let mut ex = Executor::new(sink, maps, epoch.clone(), Config::default());
    let job = Execute { id: "c1".into(), cmd: mv(200.0, 300.0), epoch: CoordEpoch(1), input_epoch: epoch.get() };
    assert_eq!(ex.execute(&job).outcome, Outcome::Interrupted);
    assert!(log.input_events().is_empty(), "{:?}", log.input_events());
}
