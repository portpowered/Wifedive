//! Time newtypes. Checked or saturating arithmetic only; the worker samples the clocks.

/// One scheduler tick.
pub const TICK_NS: u64 = 5_000_000;
/// Nanoseconds in a millisecond.
pub const NS_PER_MS: u64 = 1_000_000;
/// Nanoseconds in a microsecond.
pub const NS_PER_US: u64 = 1_000;
/// Nanoseconds in a second.
pub const NS_PER_S: u64 = 1_000_000_000;
const NS_PER_MS_F64: f64 = 1e6;
const NS_PER_S_F64: f64 = 1e9;

/// Monotonic nanoseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MonoTime(pub u64);

/// Server (NTP) milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NtpMs(pub u64);

/// Both clocks sampled at the same moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Now {
    pub mono: MonoTime,
    pub ntp: NtpMs,
}

/// Fractional milliseconds (a model's `ms`) as nanoseconds; NaN and negatives are 0, too large
/// saturates.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // `as` saturates
pub fn ms_f64_to_ns(ms: f64) -> u64 {
    (ms * NS_PER_MS_F64) as u64
}

impl MonoTime {
    #[must_use]
    pub const fn from_ms(ms: u64) -> Self {
        Self(ms.saturating_mul(NS_PER_MS))
    }

    /// Fractional seconds (a model's `timestamp`); NaN and negatives are 0, too large saturates.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // `as` saturates
    pub fn from_secs_f64(s: f64) -> Self {
        Self((s * NS_PER_S_F64) as u64)
    }
    #[must_use]
    pub const fn as_ns(self) -> u64 {
        self.0
    }
    #[must_use]
    pub const fn checked_add_ns(self, ns: u64) -> Option<Self> {
        match self.0.checked_add(ns) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }
    #[must_use]
    pub const fn saturating_add_ns(self, ns: u64) -> Self {
        Self(self.0.saturating_add(ns))
    }
    #[must_use]
    pub const fn saturating_sub_ns(self, ns: u64) -> Self {
        Self(self.0.saturating_sub(ns))
    }
    /// Nanoseconds from `earlier` to `self`, zero when `earlier` is later.
    #[must_use]
    pub const fn saturating_since(self, earlier: Self) -> u64 {
        self.0.saturating_sub(earlier.0)
    }
}

impl NtpMs {
    #[must_use]
    pub const fn checked_add(self, ms: u64) -> Option<Self> {
        match self.0.checked_add(ms) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }
    #[must_use]
    pub const fn saturating_add(self, ms: u64) -> Self {
        Self(self.0.saturating_add(ms))
    }
    #[must_use]
    pub const fn saturating_since(self, earlier: Self) -> u64 {
        self.0.saturating_sub(earlier.0)
    }
}

/// Maps between the two clocks from one paired sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockMap {
    pub mono0: MonoTime,
    pub ntp0: NtpMs,
}

impl ClockMap {
    /// `ntp = ntp0 + (mono - mono0) / 1_000_000` ms; saturating, and `mono0` when `mono` is earlier.
    #[must_use]
    pub const fn ntp_at(&self, mono: MonoTime) -> NtpMs {
        let ms = mono.0.saturating_sub(self.mono0.0) / NS_PER_MS;
        NtpMs(self.ntp0.0.saturating_add(ms))
    }

    /// Reverse of [`Self::ntp_at`]; saturating, and `mono0` when `ntp` is earlier than `ntp0`.
    #[must_use]
    pub const fn mono_at(&self, ntp: NtpMs) -> MonoTime {
        let ns = ntp.0.saturating_sub(self.ntp0.0).saturating_mul(NS_PER_MS);
        MonoTime(self.mono0.0.saturating_add(ns))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arithmetic_saturates() {
        assert_eq!(MonoTime::from_ms(3), MonoTime(3_000_000));
        assert_eq!(MonoTime::from_ms(u64::MAX), MonoTime(u64::MAX));
        assert_eq!(MonoTime(u64::MAX).checked_add_ns(1), None);
        assert_eq!(MonoTime(u64::MAX).saturating_add_ns(1), MonoTime(u64::MAX));
        assert_eq!(MonoTime(1).saturating_sub_ns(5), MonoTime(0));
        assert_eq!(MonoTime(5).saturating_since(MonoTime(9)), 0);
        assert_eq!(NtpMs(u64::MAX).checked_add(1), None);
        assert_eq!(NtpMs(1).saturating_add(2), NtpMs(3));
    }

    #[test]
    fn clock_map_converts_both_ways() {
        let m = ClockMap { mono0: MonoTime(10_000_000), ntp0: NtpMs(1_000) };
        assert_eq!(m.ntp_at(MonoTime(10_000_000)), NtpMs(1_000));
        assert_eq!(m.ntp_at(MonoTime(15_000_000)), NtpMs(1_005));
        assert_eq!(m.ntp_at(MonoTime(15_999_999)), NtpMs(1_005));
        assert_eq!(m.ntp_at(MonoTime(0)), NtpMs(1_000));
        assert_eq!(m.mono_at(NtpMs(1_005)), MonoTime(15_000_000));
        assert_eq!(m.mono_at(NtpMs(0)), MonoTime(10_000_000));
        let big = ClockMap { mono0: MonoTime(u64::MAX - 1), ntp0: NtpMs(0) };
        assert_eq!(big.mono_at(NtpMs(u64::MAX)), MonoTime(u64::MAX));
    }
}
