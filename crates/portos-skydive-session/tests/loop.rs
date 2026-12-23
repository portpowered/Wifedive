//! The loop thread's timing and shutdown (wire Task 6): boundaries, late ticks, `stop`, and every
//! way the thread ends. Every test's thread is joined by a guard, also when an assertion fails.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::schedule::Schedule;
use portos_skydive_core::time::{ClockMap, MonoTime, Now, TICK_NS};
use portos_skydive_core::wire::types::Out;
use portos_skydive_session::clock::SessionClock;
use portos_skydive_session::edge::{LoopClock, OsClock, Sinks, UiIn};
use portos_skydive_session::rings::{Rings, SendError};
use portos_skydive_session::run_loop::{Loop, LoopEnd};
use portos_skydive_transport::transport::{CloseReason as LinkClosed, Inbound};
use support::{Hook, LIMIT, MakeHook, Running, START, cfg_at, rig, rig_with, wires};

#[test]
fn stop_ends_the_thread_within_one_tick() {
    let mut r = rig(&[]);
    r.step();
    let at = r.asleep();
    let sleeps = r.clock.sleeps();
    r.run.stop.store(true, Ordering::Release);
    r.clock.set(at); // exactly one tick later
    let report = r.finish();
    assert_eq!(r.clock.sleeps(), sleeps, "no further wait");
    assert_eq!((report.end, report.stats.ticks), (LoopEnd::Stopped, 2));
    assert_eq!(r.clock.now().saturating_since(START), TICK_NS * 2);
}

/// The OS clock, counting the loop's waits: one per tick after the first.
struct Counting {
    os: OsClock,
    sleeps: AtomicU64,
}

impl LoopClock for Counting {
    fn now(&self) -> MonoTime {
        self.os.now()
    }
    fn map(&self) -> ClockMap {
        self.os.map()
    }
    fn sleep_until(&self, deadline: MonoTime) {
        self.os.sleep_until(deadline);
        self.sleeps.fetch_add(1, Ordering::Release);
    }
    fn sample(&self) -> Now {
        self.os.sample()
    }
}

#[test]
fn stop_ends_the_thread_on_the_real_clock() {
    let clock = Arc::new(Counting { os: OsClock::new(SessionClock::sample()), sleeps: AtomicU64::new(0) });
    let dyn_clock: Arc<dyn LoopClock> = Arc::clone(&clock) as Arc<dyn LoopClock>;
    let (_tx, rings) = Rings::new(&dyn_clock);
    let session = Schedule::new(cfg_at(clock.now()));
    let mut run = Running::spawn(Loop::new(session, dyn_clock, rings, Sinks::discard()), None);
    let end = Instant::now() + LIMIT;
    while clock.sleeps.load(Ordering::Acquire) < 2 {
        assert!(!run.is_finished(), "the loop ended by itself");
        assert!(Instant::now() < end, "the loop ticks at 200 Hz");
        std::thread::yield_now();
    }
    run.stop.store(true, Ordering::Release);
    let report = run.finish();
    assert_eq!(report.end, LoopEnd::Stopped);
    assert!(report.stats.ticks >= 2);
}

#[test]
fn a_tick_that_overruns_is_followed_by_one_tick_at_once_not_a_burst() {
    // The first UiState takes 12 ms: the tick ends past the next two boundaries.
    let make: MakeHook = Box::new(|clock| {
        let mut first = true;
        let hook: Hook = Box::new(move |_| {
            if std::mem::take(&mut first) {
                clock.advance(12_000_000);
            }
        });
        hook
    });
    let mut r = rig_with(&[], Some(("ui", make)));
    // Ticks at 0 (12 ms long) and at once at 12 ms; then a wait for the 15 ms boundary.
    assert_eq!(r.asleep(), START.saturating_add_ns(3 * TICK_NS));
    assert_eq!(r.clock.sleeps(), 1);
    let report = r.stop();
    assert_eq!((report.stats.ticks, report.stats.late_ticks, report.stats.missed_boundaries), (2, 1, 1));
}

#[test]
fn a_late_wake_runs_one_tick_and_skips_the_boundaries_it_missed() {
    let mut r = rig(&[]);
    r.step();
    let at = r.asleep();
    let sleeps = r.clock.sleeps();
    r.clock.set(at.saturating_add_ns(3 * TICK_NS + 1));
    assert!(r.clock.sleeps_past(sleeps, LIMIT));
    assert_eq!(r.asleep(), at.saturating_add_ns(4 * TICK_NS), "the next boundary on the grid");
    let report = r.stop();
    // The first tick, the stepped one, the late one; a stop seen on waking ends before a tick.
    assert_eq!((report.stats.ticks, report.stats.late_ticks, report.stats.missed_boundaries), (3, 1, 3));
}

#[test]
fn stats_are_readable_while_the_loop_runs() {
    let mut r = rig(&[]);
    r.step();
    assert_eq!(r.stats.snapshot().ticks, 0, "not a second yet");
    let at = r.asleep();
    let sleeps = r.clock.sleeps();
    r.clock.set(at.saturating_add_ns(1_000_000_000));
    // Wait on the clock, not the cell: a reader that holds the cell makes the loop skip a publish
    // (it never blocks on it), and with a manual clock there is no later tick to retry on.
    assert!(r.clock.sleeps_past(sleeps, LIMIT));
    let seen = r.stats.snapshot();
    assert_eq!((seen.ticks, seen.late_ticks), (3, 1), "published after a second");
    let report = r.stop();
    assert_eq!(r.stats.snapshot().ticks, report.stats.ticks, "and once more at the end");
}

#[test]
fn a_refused_wire_message_loses_the_transport_and_the_loop_ends() {
    let mut r = rig(&[("transport", 0)]);
    r.tx().transport.send(Inbound::ChannelOpen { at: Instant::now() }).unwrap();
    r.text(support::CREATED); // the startup telemetry is refused
    let report = r.run_out();
    assert_eq!((report.end, report.close_reason), (LoopEnd::Closed, Some(CloseReason::ConnectionLost)));
    assert!(report.stats.route.transport_refused >= 1);
}

#[test]
fn a_pump_that_goes_away_ends_the_session() {
    let mut r = rig(&[]);
    r.asleep();
    drop(r.tx.take());
    r.clock.advance(TICK_NS);
    let report = r.finish();
    assert_eq!((report.end, report.close_reason), (LoopEnd::Closed, Some(CloseReason::ConnectionLost)));
    assert!(report.stats.drain.transport_gone);
}

#[test]
fn the_pumps_close_is_fed_once() {
    let mut r = rig(&[]);
    r.asleep();
    let tx = r.tx.take().unwrap();
    tx.transport.send_last(Inbound::Closed(LinkClosed::Remote)).unwrap();
    tx.transport.send(Inbound::Closed(LinkClosed::Remote)).unwrap();
    drop(tx);
    r.clock.advance(TICK_NS);
    let report = r.finish();
    assert_eq!(report.close_reason, Some(CloseReason::ConnectionLost));
    assert_eq!((report.stats.drain.lost_repeats, report.stats.drain.transport_gone), (1, false), "not fed again");
}

#[test]
fn the_user_hanging_up_closes_and_the_loop_ends() {
    let mut r = rig(&[]);
    r.open();
    r.tx().ui.send(UiIn::Hangup).unwrap();
    r.step();
    r.text(r#"{"type":"session.closed","event_id":"evt:c"}"#);
    let report = r.run_out();
    assert_eq!((report.end, report.close_reason), (LoopEnd::Closed, Some(CloseReason::Hangup)));
    assert_eq!(wires(&r.sent()).last(), Some(&Out::SessionClose));
}

#[test]
fn senders_see_the_loop_is_gone_once_it_ends() {
    let mut r = rig(&[]);
    let report = r.stop();
    drop(report); // the rings went with the loop
    assert!(r.tx().ui.is_disconnected());
    assert_eq!(r.tx().ui.send(UiIn::Stop), Err(SendError::Disconnected(UiIn::Stop)));
}

#[test]
fn a_panicking_sink_ends_the_thread() {
    let make: MakeHook = Box::new(|_| Box::new(|_| panic!("a sink broke")));
    let mut r = rig_with(&[], Some(("ui", make)));
    assert!(r.run.join().is_err());
}
