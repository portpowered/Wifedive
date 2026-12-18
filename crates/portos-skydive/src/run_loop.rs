//! The loop thread (`skydive-loop`): the core at its fixed step (core spec 3.1, 7; wire plan
//! "Threads").
//!
//! Each tick samples the clock once, drains the rings in rank order, sorts the inputs by
//! (stamp, source, seq), runs `Schedule::tick` and routes what phase C lets through to the sinks.
//! Ticks fall on the absolute boundaries `t0 + k × TICK_NS`; between them the loop waits in
//! `LoopClock::sleep_until_woken`, its only blocking call (I16). A tick that ends after the next
//! boundary is followed at once by one more, and the boundaries passed over are not replayed.
//!
//! A ring sender with input that has an answer (a data-channel message, an executor report, a
//! store commit, a job result, the UI) wakes the wait: the loop runs an extra tick at once, and
//! the boundary it was waiting for still comes (core spec 3.3). So a command result or a
//! `memory.updated` goes out the moment what it answers arrives, not up to a tick later.
//!
//! The loop ends when the core is closed or `stop` is set, at the latest one tick after `stop`.

mod drain;
mod route;
mod stats;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::schedule::{Counters, Schedule};
use portos_skydive_core::time::{MonoTime, TICK_NS};

use crate::edge::input::InstantMap;
use crate::edge::{LoopClock, Sinks};
use crate::latency::Observer;
use crate::rings::Rings;
use drain::Drain;
use route::{Owed, Router};

pub use stats::{DrainCounts, LoopStats, RouteCounts, StatsCell, TickTimes};

/// The loop thread's name.
pub const THREAD_NAME: &str = "skydive-loop";

/// How often the loop publishes its stats to its [`StatsCell`].
pub const STATS_EVERY_NS: u64 = 1_000_000_000;

/// Why the loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopEnd {
    /// The core closed the session (`Schedule::is_closed`).
    Closed,
    /// `stop` was set.
    Stopped,
}

/// What the loop leaves behind: why it ended, the core's close reason and counters, its own
/// measurements, and the schedule itself (for status and the problem report).
pub struct LoopReport {
    pub end: LoopEnd,
    pub close_reason: Option<CloseReason>,
    /// The reference's text for the close, where it has one (`Schedule::close_detail`).
    pub close_detail: Option<&'static str>,
    pub counters: Counters,
    pub stats: LoopStats,
    pub schedule: Box<Schedule>,
}

impl core::fmt::Debug for LoopReport {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LoopReport")
            .field("end", &self.end)
            .field("close_reason", &self.close_reason)
            .field("close_detail", &self.close_detail)
            .field("counters", &self.counters)
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

/// One session's loop: the schedule, its clock, the rings it drains and the sinks it feeds.
pub struct Loop {
    schedule: Box<Schedule>,
    clock: Arc<dyn LoopClock>,
    rings: Rings,
    sinks: Sinks,
    drain: Drain,
    owed: Owed,
    stats: LoopStats,
    cell: StatsCell,
    published: MonoTime,
    checkpoint: Option<std::sync::mpsc::SyncSender<()>>,
    latency: Option<Observer>,
}

impl Loop {
    /// Everything is allocated here, before the first tick.
    #[must_use]
    pub fn new(schedule: Box<Schedule>, clock: Arc<dyn LoopClock>, rings: Rings, sinks: Sinks) -> Self {
        let published = clock.now();
        Self {
            schedule,
            clock,
            rings,
            sinks,
            drain: Drain::new(),
            owed: Owed::new(),
            stats: LoopStats::default(),
            cell: StatsCell::default(),
            published,
            latency: None,
            checkpoint: None,
        }
    }

    pub(crate) fn with_checkpoint(mut self, checkpoint: Option<std::sync::mpsc::SyncSender<()>>) -> Self {
        self.checkpoint = checkpoint;
        self
    }

    pub(crate) fn with_latency(mut self, latency: Observer, origin: InstantMap) -> Self {
        self.drain.origin = Some(origin);
        self.latency = Some(latency);
        self
    }

    /// Where the loop publishes its stats while it runs, about once a second ([`STATS_EVERY_NS`]),
    /// and once more when it ends. Take it before `spawn`.
    #[must_use]
    pub fn stats(&self) -> StatsCell {
        self.cell.clone()
    }

    /// Starts the loop on its own thread.
    ///
    /// # Errors
    /// The OS could not start the thread; nothing ran.
    pub fn spawn(self, stop: Arc<AtomicBool>) -> std::io::Result<JoinHandle<LoopReport>> {
        std::thread::Builder::new().name(THREAD_NAME.into()).spawn(move || self.run(&stop))
    }

    /// Ticks on the calling thread until the core is closed or `stop` is set.
    #[must_use]
    pub fn run(mut self, stop: &AtomicBool) -> LoopReport {
        let t0 = self.clock.now();
        let mut served = 0u64;
        let mut woken = false;
        loop {
            if stop.load(Ordering::Acquire) {
                return self.report(LoopEnd::Stopped);
            }
            let started = self.clock.now();
            self.cycle();
            self.stats.ticks = self.stats.ticks.saturating_add(1);
            let ended = self.clock.now();
            self.stats.tick_times.record(ended.saturating_since(started));
            if ended.saturating_since(self.published) >= STATS_EVERY_NS && self.publish() {
                self.published = ended;
            }
            if self.schedule.is_closed() {
                return self.report(LoopEnd::Closed);
            }
            if stop.load(Ordering::Acquire) {
                return self.report(LoopEnd::Stopped);
            }
            (served, woken) = self.wait_next(t0, served, woken);
        }
    }

    /// One tick: drain, sort, tick, route, then let the sinks finish what earlier ticks left.
    fn cycle(&mut self) {
        let now = self.clock.sample();
        let Self { schedule, rings, sinks, drain, owed, stats, latency, clock, .. } = self;
        drain.drain(schedule, rings, owed, now.mono);
        drain.inputs.sort_unstable_by_key(portos_skydive_core::input::Input::key);
        let mut router = Router { sinks, rings, owed, counts: &mut stats.route, now: now.mono };
        if let Some(latency) = latency {
            schedule.tick_observed(
                now,
                drain.inputs.drain(..),
                |e| {
                    let at = clock.now();
                    let delivered = router.route(e);
                    latency.routed(e, at, delivered);
                },
                |marker| {
                    let at = clock.now();
                    latency.mark(marker, at);
                    at
                },
            );
            for trace in schedule.command_traces() {
                latency.command(trace);
            }
        } else {
            schedule.tick(now, drain.inputs.drain(..), |e| {
                router.route(e);
            });
        }
        router.flush();
    }

    /// Waits for the boundary after `served` and returns the one the next tick serves, and whether
    /// a wake ended the wait first (then it is an extra tick, and the boundary is still to come).
    /// A tick that ran past its boundary, or a wake after a later one, is late: the next tick runs
    /// at once, and the boundaries in between are not replayed (core spec 3.1). An extra tick
    /// that runs into the boundary it came before is not late: the boundary's tick follows it at
    /// once.
    fn wait_next(&mut self, t0: MonoTime, served: u64, extra: bool) -> (u64, bool) {
        let next = served.saturating_add(1);
        let due = t0.saturating_add_ns(next.saturating_mul(TICK_NS));
        let passed = self.clock.now() >= due;
        let mut late = passed && !extra;
        if !passed && self.clock.sleep_until_woken(due) && self.clock.now() < due {
            self.stats.woken_ticks = self.stats.woken_ticks.saturating_add(1);
            return (served, true);
        }
        let reached = self.clock.now().saturating_since(t0) / TICK_NS;
        if reached > next {
            late = true;
            self.stats.missed_boundaries = self.stats.missed_boundaries.saturating_add(reached - next);
        }
        if late {
            self.stats.late_ticks = self.stats.late_ticks.saturating_add(1);
        }
        (reached.max(next), false)
    }

    /// Fills in the ring and drain counts and copies the stats to the cell; false when a reader held
    /// it (the next tick tries again).
    fn publish(&mut self) -> bool {
        self.stats.rings = self.rings.stats();
        self.stats.drain = self.drain.counts;
        let published = self.cell.publish(&self.stats);
        if published && let Some(checkpoint) = &self.checkpoint {
            let _ = checkpoint.try_send(());
        }
        published
    }

    fn report(mut self, end: LoopEnd) -> LoopReport {
        // A reader holding the cell this instant misses the last copy; the report has it all.
        let _ = self.publish();
        LoopReport {
            end,
            close_reason: self.schedule.close_reason(),
            close_detail: self.schedule.close_detail(),
            counters: self.schedule.counters(),
            stats: self.stats,
            schedule: self.schedule,
        }
    }
}

#[cfg(test)]
mod ink_tests;
#[cfg(test)]
mod latency_tests;
