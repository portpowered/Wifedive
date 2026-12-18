//! A hand-driven [`LoopClock`] for tests (feature `test-util`; the crate's own tests enable it).

use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use portos_skydive_core::time::{ClockMap, MonoTime};

use super::LoopClock;

#[derive(Debug)]
struct Manual {
    now: MonoTime,
    /// The deadline a thread is waiting for in `sleep_until`.
    sleeping: Option<MonoTime>,
    /// How many waits have started.
    sleeps: u64,
    /// Every wait returns at once (teardown).
    released: bool,
    /// `wake` ends a `sleep_until_woken` (off unless a test turns it on).
    waking: bool,
    /// A wake not yet used by a wait.
    woken: bool,
    /// How many waits a wake ended before their deadline.
    wakes: u64,
}

/// A clock that moves only when a test moves it. `sleep_until` waits until the test sets the time
/// to the deadline or later, so a test steps the loop one tick at a time. Built only for this
/// crate's tests and with the `test-util` feature; nothing in the worker uses it.
#[derive(Debug)]
pub struct ManualClock {
    state: Mutex<Manual>,
    changed: Condvar,
    map: ClockMap,
}

impl ManualClock {
    #[must_use]
    pub const fn new(start: MonoTime, map: ClockMap) -> Self {
        Self {
            state: Mutex::new(Manual { now: start, sleeping: None, sleeps: 0, released: false, waking: false, woken: false, wakes: 0 }),
            changed: Condvar::new(),
            map,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Manual> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Waits on the condition variable until `done` holds or `limit` passes; false on timeout.
    fn wait_for(&self, limit: Duration, mut done: impl FnMut(&Manual) -> bool) -> bool {
        let end = Instant::now() + limit;
        let mut g = self.lock();
        while !done(&g) {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            g = self.changed.wait_timeout(g, left).map_or_else(|p| p.into_inner().0, |(g, _)| g);
        }
        true
    }

    /// Sets the time (never backwards) and wakes a sleeper whose deadline it reaches.
    pub fn set(&self, t: MonoTime) {
        let mut g = self.lock();
        g.now = g.now.max(t);
        drop(g);
        self.changed.notify_all();
    }

    /// Moves the time on by `ns`.
    pub fn advance(&self, ns: u64) {
        let t = self.now().saturating_add_ns(ns);
        self.set(t);
    }

    /// The deadline a thread is asleep on, once one is (within `limit`).
    #[must_use]
    pub fn asleep(&self, limit: Duration) -> Option<MonoTime> {
        let mut at = None;
        self.wait_for(limit, |m| {
            at = m.sleeping;
            at.is_some()
        });
        at
    }

    /// How many waits have started.
    #[must_use]
    pub fn sleeps(&self) -> u64 {
        self.lock().sleeps
    }

    /// Waits until more than `n` waits have started (the loop finished a tick and sleeps again).
    #[must_use]
    pub fn sleeps_past(&self, n: u64, limit: Duration) -> bool {
        self.wait_for(limit, |m| m.sleeps > n && m.sleeping.is_some())
    }

    /// One tick: waits for the sleeper, moves the time to its deadline, and waits until it sleeps
    /// again. False if it did not (it ended, or `limit` passed).
    #[must_use]
    pub fn step(&self, limit: Duration) -> bool {
        let Some(deadline) = self.asleep(limit) else { return false };
        // The sleeper cannot wake before the time moves, so this counts its current wait.
        let n = self.sleeps();
        self.set(deadline);
        self.sleeps_past(n, limit)
    }

    /// Lets [`LoopClock::wake`] end the loop's wait before the time reaches its deadline, as the
    /// session clock does: a ring sender's input then runs a tick at once, at the same time. Off
    /// by default, so a test that steps the loop sees one tick per boundary.
    pub fn set_waking(&self, on: bool) {
        self.lock().waking = on;
    }

    /// How many waits a wake ended before their deadline.
    #[must_use]
    pub fn wakes(&self) -> u64 {
        self.lock().wakes
    }

    /// Every wait, now and later, returns at once: a test's teardown, so no thread stays asleep.
    pub fn release(&self) {
        self.lock().released = true;
        self.changed.notify_all();
    }
}

impl LoopClock for ManualClock {
    fn now(&self) -> MonoTime {
        self.lock().now
    }

    fn map(&self) -> ClockMap {
        self.map
    }

    fn sleep_until(&self, deadline: MonoTime) {
        let mut g = self.lock();
        g.sleeping = Some(deadline);
        g.sleeps = g.sleeps.saturating_add(1);
        self.changed.notify_all();
        while g.now < deadline && !g.released {
            g = self.changed.wait(g).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        g.sleeping = None;
        drop(g);
        self.changed.notify_all();
    }

    fn wake(&self) {
        let mut g = self.lock();
        if g.waking {
            g.woken = true;
            drop(g);
            self.changed.notify_all();
        }
    }

    fn sleep_until_woken(&self, deadline: MonoTime) -> bool {
        let mut g = self.lock();
        g.sleeping = Some(deadline);
        g.sleeps = g.sleeps.saturating_add(1);
        self.changed.notify_all();
        while g.now < deadline && !g.released && !g.woken {
            g = self.changed.wait(g).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        let woken = std::mem::take(&mut g.woken) && g.now < deadline && !g.released;
        if woken {
            g.wakes = g.wakes.saturating_add(1);
        }
        g.sleeping = None;
        drop(g);
        self.changed.notify_all();
        woken
    }
}
