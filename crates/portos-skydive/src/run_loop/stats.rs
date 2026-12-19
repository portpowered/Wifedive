//! What the loop measures about itself: tick times, lateness, ring high-water marks and what its
//! routing had to refuse (core spec 3.1, 3.4; wire Task 6).

use std::sync::{Arc, Mutex, PoisonError, TryLockError};

use portos_skydive_core::time::NS_PER_US;

use crate::rings::RingStats;

const FINE: u64 = 100; // 1 µs buckets below 100 µs
const MID: u64 = 1_000; // 10 µs buckets below 1 ms
const COARSE: u64 = 10_000; // 100 µs buckets below 10 ms
const BUCKETS: usize = 281; // 100 + 90 + 90 + one for 10 ms and more
/// The width of a bucket between `FINE` and `MID`, and between `MID` and `COARSE`, in µs.
const MID_STEP: u64 = 10;
const COARSE_STEP: u64 = 100;
/// A whole, in per mille.
const PER_MILLE: u64 = 1_000;
const P50: u64 = 500;
const P99: u64 = 990;

/// Durations in a fixed histogram (no allocation in the loop): 1 µs resolution below 100 µs,
/// 10 µs below 1 ms, 100 µs below 10 ms. The loop keeps one for its ticks and one for how late it
/// woke after a boundary.
#[derive(Debug, Clone)]
pub struct TickTimes {
    buckets: [u32; BUCKETS],
    count: u64,
    max_ns: u64,
}

impl Default for TickTimes {
    fn default() -> Self {
        Self { buckets: [0; BUCKETS], count: 0, max_ns: 0 }
    }
}

fn bucket(ns: u64) -> usize {
    let us = ns / NS_PER_US;
    let b = if us < FINE {
        us
    } else if us < MID {
        FINE + (us - FINE) / MID_STEP
    } else if us < COARSE {
        FINE + (MID - FINE) / MID_STEP + (us - MID) / COARSE_STEP
    } else {
        u64::MAX
    };
    usize::try_from(b).map_or(BUCKETS - 1, |b| b.min(BUCKETS - 1))
}

/// The largest duration a bucket holds, in nanoseconds.
fn upper(b: usize) -> u64 {
    let b = u64::try_from(b).unwrap_or(u64::MAX);
    let us = if b < FINE {
        b + 1
    } else if b < FINE + (MID - FINE) / MID_STEP {
        FINE + (b - FINE + 1) * MID_STEP
    } else {
        MID + (b - FINE - (MID - FINE) / MID_STEP + 1) * COARSE_STEP
    };
    us.saturating_mul(NS_PER_US).saturating_sub(1)
}

impl TickTimes {
    pub fn record(&mut self, ns: u64) {
        if let Some(b) = self.buckets.get_mut(bucket(ns)) {
            *b = b.saturating_add(1);
        }
        self.count = self.count.saturating_add(1);
        self.max_ns = self.max_ns.max(ns);
    }

    #[must_use]
    pub const fn count(&self) -> u64 {
        self.count
    }

    #[must_use]
    pub const fn max_ns(&self) -> u64 {
        self.max_ns
    }

    /// The duration at or below which `per_mille`‰ of ticks finished (bucket resolution, never
    /// more than the longest tick); 0 before the first tick.
    #[must_use]
    pub fn percentile_ns(&self, per_mille: u64) -> u64 {
        let rank = self.count.saturating_mul(per_mille.min(PER_MILLE)).div_ceil(PER_MILLE).max(1);
        let mut seen = 0u64;
        for (b, n) in self.buckets.iter().enumerate() {
            seen = seen.saturating_add(u64::from(*n));
            if seen >= rank && *n > 0 {
                return upper(b).min(self.max_ns);
            }
        }
        0
    }

    #[must_use]
    pub fn p50_ns(&self) -> u64 {
        self.percentile_ns(P50)
    }

    #[must_use]
    pub fn p99_ns(&self) -> u64 {
        self.percentile_ns(P99)
    }
}

/// What routing could not hand over, by rule (core spec 7, "when full").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RouteCounts {
    /// Messages the outbound link refused; the first one fed `TransportLost`.
    pub transport_refused: u32,
    /// `Execute`s the executor refused, each answered `Failed`.
    pub execute_refused: u32,
    /// `ReleaseAll`s the executor refused (the stop sequence releases again, I9).
    pub release_refused: u32,
    /// Overlay effects dropped (a full overlay drops `Draw`).
    pub overlay_dropped: u32,
    /// Individual points outside the epoch picture, independent of whole-command drops.
    pub overlay_points_dropped: u32,
    /// Inspect requests the capture cell refused.
    pub capture_refused: u32,
    /// UI states the UI cell refused.
    pub ui_refused: u32,
    /// Store or job effects refused, or refusals the loop could not answer: each owes the core a
    /// `RingFull` (fed once), and the session closes `CLIENT_OVERLOADED`.
    pub overloads: u32,
}

/// What draining the rings counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrainCounts {
    /// Transport reports that are not the loop's (media, audio, `Connected`).
    pub ignored: u32,
    /// Items in a ring whose source they are not from (a sender's bug), dropped.
    pub misrouted: u32,
    /// Texts the schedule could never hold (it closes the session itself).
    pub too_large: u32,
    /// Ticks a refused text waited for room.
    pub deferred: u32,
    /// The pump's ring closed without `Closed`; the loop fed `TransportLost` itself.
    pub transport_gone: bool,
    /// `Closed` reports after the core already heard the transport was lost, not fed again.
    pub lost_repeats: u32,
}

/// What one tick did, for an `e2e.slow_tick` row: inputs drained by source (`Source::rank`),
/// effects routed by lane (`route::Lane` order) and text bytes decoded. Fixed size, so the loop
/// fills it every tick without allocating.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TickWork {
    pub inputs: [u32; portos_skydive_core::metrics::SOURCES],
    pub effects: [u32; super::route::LANES],
    pub text_bytes: u64,
}

/// Everything the loop measured.
#[derive(Debug, Clone, Default)]
pub struct LoopStats {
    pub ticks: u64,
    /// Ticks that started late: the one before ran past their boundary, or the wake came after a
    /// later boundary. Each runs once, at once (core spec 3.1).
    pub late_ticks: u64,
    /// Boundaries passed over and not replayed.
    pub missed_boundaries: u64,
    /// Extra ticks a ring sender's wake ran before the next boundary (core spec 3.3).
    pub woken_ticks: u64,
    /// Each tick's work: drain, sort, tick, route.
    pub tick_times: TickTimes,
    /// Ticks whose work took longer than a tick (`TICK_NS`); each is also the core's
    /// `note_overrun`.
    pub over_budget: u64,
    /// Ticks whose work took over 2 ms (`SLOW_TICK_NS`); each writes an `e2e.slow_tick` row.
    pub slow_ticks: u64,
    /// How late the loop woke after the boundary it waited for (a wake for input before it is not
    /// counted): timer and scheduler oversleep.
    pub wake_lateness: TickTimes,
    /// Wakes over 1 ms late (`LATE_WAKE_NS`).
    pub late_wakes: u64,
    /// Waits that fell back from the high-resolution timer to a millisecond wait
    /// (`LoopClock::timer_fallbacks`).
    pub timer_fallbacks: u64,
    /// Each inbound ring's high-water mark and what it dropped, indexed by source rank
    /// (`Source::rank`).
    pub rings: [RingStats; portos_skydive_core::metrics::SOURCES],
    pub route: RouteCounts,
    pub drain: DrainCounts,
}

impl LoopStats {
    /// The `loop` object of `get-status` and of a `calls.jsonl` entry: counts, and durations in µs.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        let us = |ns: u64| ns / NS_PER_US;
        serde_json::json!({
            "ticks": self.ticks,
            "lateTicks": self.late_ticks,
            "missedBoundaries": self.missed_boundaries,
            "wokenTicks": self.woken_ticks,
            "tickP50Us": us(self.tick_times.p50_ns()),
            "tickP99Us": us(self.tick_times.p99_ns()),
            "tickMaxUs": us(self.tick_times.max_ns()),
            "ticksOver2ms": self.slow_ticks,
            "ticksOver5ms": self.over_budget,
            "wakeLateP99Us": us(self.wake_lateness.p99_ns()),
            "wakeLateMaxUs": us(self.wake_lateness.max_ns()),
            "wakesLateOver1ms": self.late_wakes,
            "timerFallbacks": self.timer_fallbacks,
        })
    }
}

/// A copy of the loop's stats that other threads read while it runs (`get-status`): the loop
/// publishes about once a second, and once more when it ends. The loop only ever `try_lock`s it, so
/// a reader holding it makes the loop skip one publish, never wait (I16).
#[derive(Debug, Clone, Default)]
pub struct StatsCell(Arc<Mutex<LoopStats>>);

impl StatsCell {
    /// The stats as last published.
    #[must_use]
    pub fn snapshot(&self) -> LoopStats {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Copies `stats` in (no allocation: every field is inline); false when a reader holds it.
    pub(super) fn publish(&self, stats: &LoopStats) -> bool {
        let mut g = match self.0.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        g.clone_from(stats);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_cover_every_duration_in_order() {
        let mut last = 0;
        for us in [0, 1, 99, 100, 109, 110, 999, 1_000, 1_099, 1_100, 9_999, 10_000, 1_000_000] {
            let b = bucket(us * 1_000);
            assert!(b >= last, "{us} µs");
            assert!(us * 1_000 <= upper(b) || b == BUCKETS - 1, "{us} µs fits bucket {b}");
            last = b;
        }
        assert_eq!(bucket(u64::MAX), BUCKETS - 1);
    }

    #[test]
    fn percentiles_read_the_histogram() {
        let mut t = TickTimes::default();
        assert_eq!(t.p99_ns(), 0);
        for _ in 0..98 {
            t.record(5_000);
        }
        t.record(400_000);
        t.record(2_000_000);
        assert_eq!(t.p50_ns(), 5_999);
        assert_eq!(t.p99_ns(), 409_999);
        assert_eq!(t.percentile_ns(1_000), 2_000_000, "never more than the longest tick");
        assert_eq!((t.count(), t.max_ns()), (100, 2_000_000));
    }
}
