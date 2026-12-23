//! Wave 3 Task 46: the computer going to sleep, beyond the release table's own rows in
//! `tests/release.rs`. The guard runs on a real input lane over `FakeSink`; the sleep notice is fed
//! to it, as the lock tests feed theirs.
//!
//! - Lock, then sleep (the Modern Standby order): the lock's ending stands, the call ends once.
//! - An executor that cannot release (a blocked sink): the sleep still ends the call, within
//!   `SUSPEND_RELEASE_WAIT`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use portos_desktop_contract::keys::Key;
use portos_skydive_core::bounded::BumpArena;
use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::{Epoch, IdStr};
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::time::{ClockMap, MonoTime, NtpMs};
use portos_skydive_core::wire::types as core;
use portos_skydive_input::command::Button;
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::InputEpoch;
use portos_skydive_input::executor::{Config, FixedMap};
use portos_skydive_input::fake::{FakeSink, SinkEvent, SinkLog};
use portos_skydive_input::sink::{Axis, InputSink, KeyPhase, SinkError};
use portos_skydive_session::edge::desktop::{CallFlags, DesktopCtx, DesktopGuard, DesktopNotice, SUSPEND_RELEASE_WAIT};
use portos_skydive_session::edge::input::{InputLane, InstantMap};
use portos_skydive_session::edge::{EffectSink, LoopClock, ManualClock, UiIn};
use portos_skydive_session::rings::{RingRx, Rings, Senders};

const SHIFT: Key = Key { vk: 0x10, extended: false };
/// How long a test waits for a state, in a deadline loop.
const LIMIT: Duration = Duration::from_secs(15);

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(2)); // a poll interval inside a deadline loop
    }
}

/// Whether `done` holds before the deadline, without panicking, so a test can record it, tear
/// down and only then assert.
fn holds_within(mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(2)); // a poll interval inside a deadline loop
    }
    true
}

/// A gate a key up waits at until the test opens it: an executor stuck in `SendInput`.
#[derive(Clone, Default)]
struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    fn open(&self) {
        *self.0.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.0.1.notify_all();
    }

    fn pass(&self) {
        let mut open = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
        while !*open {
            open = self.0.1.wait(open).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// `FakeSink`, with every key up held at `gate` (none when `gate` is `None`).
struct GatedSink {
    inner: FakeSink,
    gate: Option<Gate>,
}

impl InputSink for GatedSink {
    fn cursor(&mut self) -> Option<ScreenPx> {
        self.inner.cursor()
    }
    fn move_to(&mut self, p: ScreenPx) -> Result<(), SinkError> {
        self.inner.move_to(p)
    }
    fn button(&mut self, button: Button, down: bool) -> Result<(), SinkError> {
        self.inner.button(button, down)
    }
    fn wheel(&mut self, axis: Axis, delta: i32) -> Result<(), SinkError> {
        self.inner.wheel(axis, delta)
    }
    fn key(&mut self, key: Key, down: bool) -> Result<(), SinkError> {
        if let (false, Some(gate)) = (down, &self.gate) {
            gate.pass();
        }
        self.inner.key(key, down)
    }
    fn char_key(&mut self, ch: char, phase: KeyPhase) -> Result<(), SinkError> {
        self.inner.char_key(ch, phase)
    }
    fn text(&mut self, text: &str) -> Result<(), SinkError> {
        self.inner.text(text)
    }
    fn pause(&mut self, d: Duration) {
        self.inner.pause(d);
    }
}

struct Watched {
    guard: DesktopGuard,
    log: SinkLog,
    flags: Arc<CallFlags>,
    ui: RingRx<UiIn>,
    lane: InputLane,
    _senders: Senders,
}

impl Watched {
    fn stops(&mut self) -> usize {
        std::iter::from_fn(|| self.ui.try_next()).filter(|s| matches!(s.item, UiIn::Stop)).count()
    }

    fn shift_ups(&self) -> usize {
        self.log.input_events().iter().filter(|e| **e == SinkEvent::Key(SHIFT, false)).count()
    }
}

/// A guard on a real input lane that holds shift; its key ups wait at `gate`, if any.
fn watched(gate: Option<Gate>) -> Watched {
    let map = ClockMap { mono0: MonoTime(1_000_000_000), ntp0: NtpMs(4_006_385_000_000) };
    let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(MonoTime(1_000_000_000), map));
    let (senders, rings) = Rings::new(&clock);
    let (inner, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap()));
    let origin = InstantMap::sample(clock.as_ref());
    let sink = GatedSink { inner, gate };
    let lane = InputLane::spawn(sink, maps, InputEpoch::new(), Config::default(), senders.executor.clone(), origin).unwrap();
    let mut arena = BumpArena::<64>::new();
    let key = core::Key::Named(arena.alloc_str("shift").unwrap());
    let hold = Effect::Execute { id: IdStr::new("hold").unwrap(), cmd: core::Command::Hold { key }, epoch: Epoch(1) };
    lane.sink().send(Emitted::Effect { effect: hold, arena: arena.read() }).unwrap();
    wait_until("shift down", || log.input_events() == [SinkEvent::Key(SHIFT, true)]);
    let flags = Arc::new(CallFlags::default());
    let ctx = DesktopCtx { release: lane.release_handle(), ui: senders.ui.clone(), overlay: None };
    let guard = DesktopGuard::new(ctx, Arc::clone(&flags), None);
    Watched { guard, log, flags, ui: rings.ui, lane, _senders: senders }
}

/// Modern Standby can lock the screen before it says the computer sleeps: the lock ends the call
/// (its ending: `user_stop`, no card), and the sleep that follows ends nothing more.
#[test]
fn a_lock_before_the_sleep_ends_the_call_once_as_a_lock() {
    let mut w = watched(None);
    w.guard.on(DesktopNotice::Lock);
    assert_eq!(w.stops(), 1);
    wait_until("shift up on the lock", || w.shift_ups() == 1);
    w.guard.on(DesktopNotice::Suspend);
    assert_eq!((w.stops(), w.flags.end_reason()), (0, None), "the lock's ending stands");
    let log = w.log.clone();
    w.lane.end();
    assert_eq!(log.input_events().iter().filter(|e| **e == SinkEvent::Key(SHIFT, false)).count(), 1, "{:?}", log.input_events());
}

/// An executor that cannot release (stuck in the sink) still lets the sleep end the call: the
/// notice waits `SUSPEND_RELEASE_WAIT` for it, no longer, then sends the `UserStop`. The notice
/// runs on a thread of its own, bounded by the test's deadline, so a regression that waits for
/// good fails instead of hanging; the gate is opened and everything joined before any assertion.
/// The key up is looked for while the lane still runs: the lane's own teardown releases held
/// input too, so a key up seen after it would not show the sleep's release.
#[test]
fn a_blocked_executor_still_ends_the_call_on_sleep_in_time() {
    let gate = Gate::default();
    let Watched { mut guard, log, flags, mut ui, lane, _senders } = watched(Some(gate.clone()));
    let (done, finished) = std::sync::mpsc::sync_channel(1);
    let notice = thread::spawn(move || {
        let started = Instant::now();
        guard.on(DesktopNotice::Suspend);
        let _ = done.send(started.elapsed());
        guard
    });
    let took = finished.recv_timeout(LIMIT);
    let ups_while_stuck = log.input_events().iter().filter(|e| **e == SinkEvent::Key(SHIFT, false)).count();
    gate.open();
    let shift_up = || log.input_events().iter().filter(|e| **e == SinkEvent::Key(SHIFT, false)).count();
    let released = holds_within(|| shift_up() == 1);
    let guard = notice.join().expect("the notice thread");
    let stops = std::iter::from_fn(|| ui.try_next()).filter(|s| matches!(s.item, UiIn::Stop)).count();
    let reason = flags.end_reason();
    lane.end();
    drop(guard);
    let took = took.expect("the sleep notice returned within the test's deadline");
    assert!(took >= SUSPEND_RELEASE_WAIT, "it waited for the release: {took:?}");
    assert!(took < SUSPEND_RELEASE_WAIT + Duration::from_secs(1), "and no longer: {took:?}");
    assert_eq!((stops, reason), (1, Some("SKYDIVE_SUSPENDED")), "the call ends anyway");
    assert_eq!(ups_while_stuck, 0, "the sink was still stuck");
    assert!(released, "the sleep's release reached the sink before the lane ended: {:?}", log.input_events());
}
