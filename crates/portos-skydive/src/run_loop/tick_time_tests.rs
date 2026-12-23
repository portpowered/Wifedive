//! The loop's own timings on the hand-driven clock: a tick over budget is counted, reported to the
//! core as an overrun and written as an `e2e.slow_tick` row; a late wake is counted.
#![allow(clippy::unwrap_used)]

use std::time::{Duration, Instant};

use portos_skydive_core::ids::{Epoch, Revision};
use portos_skydive_core::schedule::{Emitted, SessionConfig};
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::systems::lifecycle::{LifecycleConfig, SessionExpect};
use portos_skydive_core::time::{ClockMap, NS_PER_MS, NtpMs};

use super::*;
use crate::edge::{EffectSink, ManualClock, Refused};

const LIMIT: Duration = Duration::from_secs(10);
const START: MonoTime = MonoTime(1_000_000_000);
const MAP: ClockMap = ClockMap { mono0: START, ntp0: NtpMs(4_006_385_000_000) };
const SLOW_NS: u64 = 6 * NS_PER_MS;

fn config() -> SessionConfig {
    let lifecycle = LifecycleConfig {
        t_offer: START,
        t_answer: START,
        expect: SessionExpect { ids: None, window_index: 0, revision: Some(Revision(1)), history_number: Some(1), history: None },
    };
    SessionConfig { seed: 1, epoch: Epoch(1), lifecycle, quiet: QuietPeriods::default() }
}

/// A UI sink whose first effect (the first tick's UI state) takes `SLOW_NS` on the clock.
struct Slow {
    clock: Arc<ManualClock>,
    first: bool,
}

impl EffectSink for Slow {
    fn send(&mut self, _: Emitted<'_>) -> Result<(), Refused> {
        if core::mem::take(&mut self.first) {
            self.clock.advance(SLOW_NS);
        }
        Ok(())
    }
}

/// The loop on its own thread; dropping it stops it, releases the clock and joins it.
struct Running {
    stop: Arc<AtomicBool>,
    clock: Arc<ManualClock>,
    handle: Option<JoinHandle<LoopReport>>,
}

impl Running {
    fn spawn(lp: Loop, clock: Arc<ManualClock>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let handle = Some(lp.spawn(Arc::clone(&stop)).unwrap());
        Self { stop, clock, handle }
    }

    fn finish(mut self) -> LoopReport {
        self.stop.store(true, Ordering::Release);
        self.clock.release();
        self.handle.take().unwrap().join().unwrap()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.clock.release();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// The loop with a slow first tick, its clock, and the ring senders (dropping the transport's
/// would end the session: the pump is gone).
fn slow_first_tick() -> (Arc<ManualClock>, Loop, crate::rings::Senders) {
    let clock = Arc::new(ManualClock::new(START, MAP));
    let loop_clock: Arc<dyn LoopClock> = clock.clone();
    let (tx, rings) = Rings::new(&loop_clock);
    let mut sinks = Sinks::discard();
    sinks.ui = Box::new(Slow { clock: clock.clone(), first: true });
    (clock, Loop::new(Schedule::new(config()), loop_clock, rings, sinks), tx)
}

#[test]
fn a_six_ms_tick_is_one_tick_over_budget_and_one_overrun() {
    let (clock, lp, _tx) = slow_first_tick();
    let run = Running::spawn(lp, clock.clone());
    // The first tick runs 6 ms, the next at once at 6 ms; then the loop waits for the 10 ms boundary.
    assert_eq!(clock.asleep(LIMIT), Some(START.saturating_add_ns(2 * TICK_NS)));
    assert!(clock.step(LIMIT), "one tick on time");
    let report = run.finish();
    assert_eq!(report.stats.ticks, 3);
    assert_eq!((report.stats.over_budget, report.stats.slow_ticks), (1, 1), "one tick over 5 ms, so over 2 ms");
    assert_eq!(report.schedule.metrics().overruns, 1, "the core heard the overrun");
    assert_eq!(report.stats.tick_times.max_ns(), SLOW_NS);
    assert_eq!(report.stats.tick_times.count(), 3);
    assert_eq!(report.stats.wake_lateness.count(), 1, "one wait reached its boundary");
    assert_eq!((report.stats.wake_lateness.max_ns(), report.stats.late_wakes), (0, 0), "on time");
    assert_eq!(report.stats.to_json()["ticksOver5ms"], 1);
    assert_eq!(report.stats.to_json()["tickMaxUs"], 6_000);
}

#[test]
fn a_wake_over_a_millisecond_late_is_counted() {
    let clock = Arc::new(ManualClock::new(START, MAP));
    let loop_clock: Arc<dyn LoopClock> = clock.clone();
    let (_tx, rings) = Rings::new(&loop_clock);
    let run = Running::spawn(Loop::new(Schedule::new(config()), loop_clock, rings, Sinks::discard()), clock.clone());
    let due = clock.asleep(LIMIT).unwrap();
    let sleeps = clock.sleeps();
    clock.set(due.saturating_add_ns(1_500_000));
    assert!(clock.sleeps_past(sleeps, LIMIT));
    let report = run.finish();
    assert_eq!((report.stats.late_wakes, report.stats.wake_lateness.max_ns()), (1, 1_500_000));
    assert_eq!((report.stats.over_budget, report.schedule.metrics().overruns), (0, 0), "no tick ran long");
    assert_eq!(report.stats.to_json()["wakeLateMaxUs"], 1_500);
}

#[test]
fn a_slow_tick_writes_one_e2e_slow_tick_row() {
    use crate::latency::Collector;
    use crate::trace::{Options, Output};
    use portos_skydive_media::clock as media;

    let home = portos_testkit::TestHome::new();
    let native = Instant::now();
    let origin = InstantMap::new(native, START);
    let options = Options { data_dir: Some(home.path().to_owned()), record: true, trace: false, ..Options::default() };
    let output = Output::start(options, native).unwrap().unwrap();
    let mut collector = Collector::new(origin, None, None, None, 0);
    let (_changes, changes) = portos_skydive_transport::timing::observations(8);
    let session = media::ClockMap { mono0: media::MonoTime(START.0), ntp0: media::NtpMs(MAP.ntp0.0) }.into();
    collector.e2e.connect(session, origin, output.tap(), changes);
    let (clock, lp, _tx) = slow_first_tick();
    let (observer, diagnostics) = crate::latency::start(collector, clock.clone()).unwrap();
    let run = Running::spawn(lp.with_latency(observer, origin), clock.clone());
    assert_eq!(clock.asleep(LIMIT), Some(START.saturating_add_ns(2 * TICK_NS)));
    let report = run.finish();
    drop(report);
    diagnostics.finish().unwrap();
    drop(output);

    let path = std::fs::read_dir(home.path().join("recordings")).unwrap().next().unwrap().unwrap().path();
    let recording = crate::recording::Recording::open(&path).unwrap();
    let rows: Vec<_> = recording.rows().filter(|r| r["type"] == "e2e.slow_tick").cloned().collect();
    assert_eq!(rows.len(), 1, "one row, for the 6 ms tick only");
    let data = &rows[0]["data"];
    assert_eq!(data["duration_us"], 6_000);
    assert_eq!(data["at_ns"], 0, "when the tick started, on the session clock");
    assert_eq!(data["effects"]["ui"], 1, "the UI state it routed");
    assert_eq!(data["inputs"]["transport"], 0);
    assert_eq!(data["text_bytes"], 0);
}
