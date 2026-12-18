//! The virtual clock: both clocks advance only when the sim says so, in whole ticks.
//!
//! The tick is 5 ms by default, as the loop ships; a replay may use a finer one (spec plan 4: the
//! goldens also run at 0.1 ms and must give the same messages apart from times).

use crate::time::{ClockMap, MonoTime, Now, NtpMs, TICK_NS};

/// Ticks fall on `mono0 + k * period` (`TICK_NS` unless set); NTP follows mono through one
/// [`ClockMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualClock {
    map: ClockMap,
    period: u64,
    last: Option<MonoTime>,
}

impl VirtualClock {
    #[must_use]
    pub const fn new(mono0: MonoTime, ntp0: NtpMs) -> Self {
        Self::with_period(mono0, ntp0, TICK_NS)
    }

    /// Ticks `period_ns` apart (at least 1 ns).
    #[must_use]
    pub const fn with_period(mono0: MonoTime, ntp0: NtpMs, period_ns: u64) -> Self {
        let period = if period_ns == 0 { 1 } else { period_ns };
        Self { map: ClockMap { mono0, ntp0 }, period, last: None }
    }

    /// The time between ticks.
    #[must_use]
    pub const fn period(&self) -> u64 {
        self.period
    }

    /// Both clocks at `mono`.
    #[must_use]
    pub const fn at(&self, mono: MonoTime) -> Now {
        Now { mono, ntp: self.map.ntp_at(mono) }
    }

    /// The first tick at or after `t`.
    #[must_use]
    pub const fn align_up(&self, t: MonoTime) -> MonoTime {
        let ticks = t.saturating_since(self.map.mono0).div_ceil(self.period);
        self.map.mono0.saturating_add_ns(ticks.saturating_mul(self.period))
    }

    /// The tick a loop that wants to run at `wanted` runs at: aligned, and after the last tick.
    #[must_use]
    pub fn next_tick(&self, wanted: MonoTime) -> MonoTime {
        let aligned = self.align_up(wanted);
        match self.last {
            Some(last) => aligned.max(last.saturating_add_ns(self.period)),
            None => aligned,
        }
    }

    /// Moves the clock to `t` and returns both clocks there.
    pub const fn advance(&mut self, t: MonoTime) -> Now {
        self.last = Some(t);
        self.at(t)
    }

    /// The last tick run.
    #[must_use]
    pub const fn last(&self) -> Option<MonoTime> {
        self.last
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_are_aligned_and_strictly_after_the_last() {
        let mut c = VirtualClock::new(MonoTime::from_ms(1_000), NtpMs(7_000));
        assert_eq!(c.align_up(MonoTime::from_ms(1_000)), MonoTime::from_ms(1_000));
        assert_eq!(c.align_up(MonoTime(1_000_000_001)), MonoTime::from_ms(1_005));
        assert_eq!(c.align_up(MonoTime::from_ms(1_013)), MonoTime::from_ms(1_015));
        assert_eq!(c.align_up(MonoTime::from_ms(10)), MonoTime::from_ms(1_000), "before t0 is t0");
        let now = c.advance(MonoTime::from_ms(1_015));
        assert_eq!(now, Now { mono: MonoTime::from_ms(1_015), ntp: NtpMs(7_015) });
        assert_eq!(c.next_tick(MonoTime::from_ms(1_001)), MonoTime::from_ms(1_020));
        assert_eq!(c.next_tick(MonoTime::from_ms(1_031)), MonoTime::from_ms(1_035));
    }

    #[test]
    fn a_finer_period_aligns_to_its_own_grid() {
        let mut c = VirtualClock::with_period(MonoTime::from_ms(1_000), NtpMs(7_000), 100_000);
        assert_eq!(c.period(), 100_000);
        assert_eq!(c.align_up(MonoTime(1_000_150_000)), MonoTime(1_000_200_000));
        c.advance(MonoTime(1_000_200_000));
        assert_eq!(c.next_tick(MonoTime(1_000_200_001)), MonoTime(1_000_300_000));
        assert_eq!(VirtualClock::with_period(MonoTime::from_ms(1), NtpMs(0), 0).period(), 1, "never a zero period");
    }
}
