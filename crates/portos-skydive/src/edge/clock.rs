//! The clock the loop ticks on: the session's monotonic clock ([`OsClock`]), or a hand-driven one
//! for tests (`ManualClock`, feature `test-util`). Wall time enters only through the session's one
//! [`ClockMap`] (F30).

use std::sync::Arc;

use portos_skydive_core::time::{ClockMap, MonoTime, Now};
use portos_skydive_media::clock as media;

use crate::clock::SessionClock;

/// Monotonic time for the loop and the threads that stamp its inputs.
pub trait LoopClock: Send + Sync {
    /// Now on the monotonic clock.
    fn now(&self) -> MonoTime;
    /// The session's one mapping to NTP time.
    fn map(&self) -> ClockMap;
    /// Waits until `deadline` (returns at once if it has passed). The loop's only blocking call.
    fn sleep_until(&self, deadline: MonoTime);

    /// Ends the loop's wait in [`Self::sleep_until_woken`] at once, or its next wait if it is not
    /// waiting: a ring sender with input the loop should apply before the next boundary (core spec
    /// 3.3). A clock that cannot wake ignores it.
    fn wake(&self) {}

    /// As [`Self::sleep_until`], but [`Self::wake`] ends it early; true when it did.
    fn sleep_until_woken(&self, deadline: MonoTime) -> bool {
        self.sleep_until(deadline);
        false
    }

    /// How many waits fell back from the high-resolution timer to a millisecond wait, which can
    /// oversleep a boundary by up to a timer period (`LoopStats::timer_fallbacks`). 0 for a clock
    /// that has no such fallback.
    fn timer_fallbacks(&self) -> u64 {
        0
    }

    /// Both clocks at one instant, as a tick samples them.
    fn sample(&self) -> Now {
        let mono = self.now();
        Now { mono, ntp: self.map().ntp_at(mono) }
    }
}

/// The session clock: QPC on Windows, with the session's sampled NTP mapping, and a wait between
/// ticks that a ring sender can end early.
#[derive(Clone)]
pub struct OsClock {
    map: ClockMap,
    /// `None` when the system could not make one: the loop then only ticks on its boundaries.
    waker: Option<Arc<Waker>>,
}

impl core::fmt::Debug for OsClock {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("OsClock").field("map", &self.map).field("wakes", &self.waker.is_some()).finish()
    }
}

impl OsClock {
    #[must_use]
    pub fn new(session: SessionClock) -> Self {
        Self { map: session.core, waker: Waker::new().ok().map(Arc::new) }
    }
}

impl LoopClock for OsClock {
    fn now(&self) -> MonoTime {
        MonoTime(crate::clock::now().0)
    }

    fn map(&self) -> ClockMap {
        self.map
    }

    fn sleep_until(&self, deadline: MonoTime) {
        crate::clock::sleep_until(media::MonoTime(deadline.0));
    }

    fn wake(&self) {
        if let Some(w) = &self.waker {
            w.wake();
        }
    }

    fn sleep_until_woken(&self, deadline: MonoTime) -> bool {
        let Some(w) = &self.waker else {
            self.sleep_until(deadline);
            return false;
        };
        let left = deadline.saturating_since(self.now());
        left > 0 && w.wait(left)
    }

    fn timer_fallbacks(&self) -> u64 {
        self.waker.as_ref().map_or(0, |w| w.fallbacks())
    }
}

#[cfg(windows)]
pub(crate) use crate::os::LoopWaker as Waker;

/// Not Windows (development builds only): a condition variable, whose timeouts are precise enough
/// there.
#[cfg(not(windows))]
pub(crate) struct Waker {
    woken: std::sync::Mutex<bool>,
    changed: std::sync::Condvar,
}

#[cfg(not(windows))]
impl Waker {
    #[allow(clippy::unnecessary_wraps)] // the Windows one can fail
    pub(crate) fn new() -> std::io::Result<Self> {
        Ok(Self { woken: std::sync::Mutex::new(false), changed: std::sync::Condvar::new() })
    }

    pub(crate) fn wake(&self) {
        *self.woken.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.changed.notify_all();
    }

    #[allow(clippy::unused_self)] // the Windows one counts its fallbacks
    pub(crate) const fn fallbacks(&self) -> u64 {
        0
    }

    pub(crate) fn wait(&self, ns: u64) -> bool {
        let end = std::time::Instant::now() + std::time::Duration::from_nanos(ns);
        let mut woken = self.woken.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        while !*woken {
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            woken = self.changed.wait_timeout(woken, left).map_or_else(|p| p.into_inner().0, |(g, _)| g);
        }
        *woken = false;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND_NS: u64 = 1_000_000_000;

    #[test]
    fn a_wake_ends_the_wait_and_is_used_once() {
        let clock = OsClock::new(SessionClock::sample());
        assert!(clock.waker.is_some(), "the system made the waker");
        // A wake before the wait ends the next wait at once, however far its deadline.
        clock.wake();
        assert!(clock.sleep_until_woken(clock.now().saturating_add_ns(60 * SECOND_NS)));
        // It is used up: the next wait runs to its (near) deadline.
        assert!(!clock.sleep_until_woken(clock.now().saturating_add_ns(1_000_000)));
        assert_eq!(clock.timer_fallbacks(), 0, "both waits armed the high-resolution timer");
    }

    #[test]
    fn a_wake_from_another_thread_ends_a_wait() {
        let clock = OsClock::new(SessionClock::sample());
        let other = clock.clone();
        let waker = std::thread::spawn(move || other.wake());
        // Either the wake lands during the wait or before it; both end it long before a minute.
        assert!(clock.sleep_until_woken(clock.now().saturating_add_ns(60 * SECOND_NS)));
        waker.join().unwrap();
    }
}
