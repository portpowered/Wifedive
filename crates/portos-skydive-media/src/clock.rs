//! W18: the session's clocks. This is the only module that reads a clock.
//!
//! [`MonoTime`] is the model-visible monotonic clock, in nanoseconds on the
//! `QueryPerformanceCounter` base (the base Windows Graphics Capture stamps
//! frames on). [`NtpMs`] is wall-clock time in milliseconds since the NTP
//! epoch (1900), which the protocol uses for frame and command times.
//! [`ClockMap`] ties the two together: it is sampled once per session, and
//! every conversion afterwards is pure arithmetic, so a capture stamp and
//! the core's view of it can never disagree (plan §4, invariant I8).

/// Milliseconds from the NTP epoch (1900-01-01) to the Unix epoch.
pub const NTP_UNIX_OFFSET_MS: u64 = 2_208_988_800_000;

/// Nanoseconds in a millisecond.
pub const NS_PER_MS: u64 = 1_000_000;
/// Nanoseconds in a microsecond.
const NS_PER_US: u64 = 1_000;
/// Nanoseconds in a second.
pub const NS_PER_S: u64 = 1_000_000_000;
/// Nanoseconds in one 100 ns tick (the `WinRT` `TimeSpan`, FILETIME and Media Foundation unit).
pub const NS_PER_TICK: u64 = 100;
/// 100 ns ticks in a millisecond.
pub const TICKS_PER_MS: u64 = NS_PER_MS / NS_PER_TICK;
/// FILETIME (1601) to the Unix epoch (1970), in 100 ns ticks.
const FILETIME_UNIX_OFFSET: u64 = 116_444_736_000_000_000;
/// Clock readings `sample` brackets, keeping the tightest.
#[cfg(windows)]
const SAMPLES: usize = 5;
/// The bits of a FILETIME's low half.
#[cfg(windows)]
const DWORD_BITS: u32 = 32;

/// Monotonic time in nanoseconds (QPC base on Windows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct MonoTime(pub u64);

impl MonoTime {
    #[must_use]
    pub const fn from_ms(ms: u64) -> Self {
        Self(ms.saturating_mul(NS_PER_MS))
    }

    /// From a `WinRT` `TimeSpan` on the QPC base (100 ns units), as Windows
    /// Graphics Capture's `SystemRelativeTime` gives. Negative is zero.
    #[must_use]
    pub const fn from_100ns(ticks: i64) -> Self {
        if ticks <= 0 { Self(0) } else { Self(ticks.cast_unsigned().saturating_mul(NS_PER_TICK)) }
    }

    /// In 100 ns units, the Media Foundation sample-time unit.
    #[must_use]
    pub const fn as_100ns(self) -> i64 {
        let t = self.0 / NS_PER_TICK;
        if t > i64::MAX.cast_unsigned() { i64::MAX } else { t.cast_signed() }
    }

    /// Whole microseconds, rounded half up (as the reference client rounds
    /// its capture times for the STIME SEI).
    #[must_use]
    pub const fn as_us(self) -> u64 {
        self.0 / NS_PER_US + if self.0 % NS_PER_US >= NS_PER_US / 2 { 1 } else { 0 }
    }

    /// Nanoseconds from `earlier` to `self`; zero if `earlier` is later.
    #[must_use]
    pub const fn since(self, earlier: MonoTime) -> u64 {
        self.0.saturating_sub(earlier.0)
    }

    #[must_use]
    pub const fn add_ns(self, ns: u64) -> Self {
        Self(self.0.saturating_add(ns))
    }

    /// A capture mark's time: `self`, but at least 1 ms after the previous
    /// mark, so encoder sample times (100 ns units) and the marks' NTP
    /// milliseconds (floored) both strictly rise.
    #[must_use]
    pub const fn mark_after(self, previous: MonoTime) -> Self {
        let floor = previous.add_ns(NS_PER_MS);
        if self.0 < floor.0 { floor } else { self }
    }
}

/// Wall-clock milliseconds since the NTP epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct NtpMs(pub u64);

impl NtpMs {
    #[must_use]
    pub const fn from_unix_ms(ms: u64) -> Self {
        Self(ms.saturating_add(NTP_UNIX_OFFSET_MS))
    }
}

/// One sampled pairing of the two clocks: `mono0` and `ntp0` are the same
/// instant. Sampled once per session ([`ClockMap::sample`] on Windows) and
/// copied to every thread that stamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockMap {
    pub mono0: MonoTime,
    pub ntp0: NtpMs,
}

impl ClockMap {
    /// The NTP time of a monotonic instant, floored to the millisecond.
    #[must_use]
    pub fn ntp_ms(&self, mono: MonoTime) -> NtpMs {
        let delta = i128::from(mono.0) - i128::from(self.mono0.0);
        // Floor, also for instants before `mono0`.
        let delta_ms = delta.div_euclid(i128::from(NS_PER_MS));
        let ntp = i128::from(self.ntp0.0) + delta_ms;
        NtpMs(u64::try_from(ntp.max(0)).unwrap_or(u64::MAX))
    }

    /// The monotonic instant of an NTP time (the start of that millisecond),
    /// as `wait` needs. Zero if it is before the monotonic clock's origin.
    #[must_use]
    pub fn mono(&self, ntp: NtpMs) -> MonoTime {
        let delta_ms = i128::from(ntp.0) - i128::from(self.ntp0.0);
        let mono = i128::from(self.mono0.0) + delta_ms * i128::from(NS_PER_MS);
        MonoTime(u64::try_from(mono.max(0)).unwrap_or(u64::MAX))
    }

    /// Builds a map from one bracketed reading: monotonic `mono` and wall
    /// time `unix_100ns` (100 ns units since 1970) taken at the same instant.
    /// `mono0` is moved back by the sub-millisecond part of the wall time,
    /// so `(mono0, ntp0)` is an exact pair and no rounding offset remains.
    #[must_use]
    pub fn from_reading(mono: MonoTime, unix_100ns: u64) -> Self {
        let sub_ms_ns = (unix_100ns % TICKS_PER_MS) * NS_PER_TICK;
        Self { mono0: MonoTime(mono.0.saturating_sub(sub_ms_ns)), ntp0: NtpMs::from_unix_ms(unix_100ns / TICKS_PER_MS) }
    }
}

/// Ticks of a counter running at `freq` Hz, in nanoseconds, without
/// overflow for any `u64` tick count.
#[must_use]
pub fn ticks_to_ns(ticks: u64, freq: u64) -> u64 {
    if freq == 0 {
        return 0;
    }
    let ns = u128::from(ticks) * u128::from(NS_PER_S) / u128::from(freq);
    u64::try_from(ns).unwrap_or(u64::MAX)
}

/// FILETIME (100 ns units since 1601) to 100 ns units since 1970.
#[must_use]
pub const fn filetime_to_unix_100ns(filetime: u64) -> u64 {
    filetime.saturating_sub(FILETIME_UNIX_OFFSET)
}

#[cfg(windows)]
pub use os::{from_qpc, now, sample, sleep_until};

#[cfg(windows)]
#[allow(unsafe_code)]
mod os {
    use std::sync::OnceLock;

    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;

    use super::{ClockMap, DWORD_BITS, MonoTime, SAMPLES, filetime_to_unix_100ns, ticks_to_ns};

    fn frequency() -> u64 {
        static FREQ: OnceLock<u64> = OnceLock::new();
        *FREQ.get_or_init(|| {
            let mut f = 0i64;
            // SAFETY: `f` is a valid place for the frequency. It cannot fail
            // on Windows XP and later.
            let _ = unsafe { QueryPerformanceFrequency(&raw mut f) };
            u64::try_from(f).unwrap_or(0)
        })
    }

    fn qpc() -> u64 {
        let mut t = 0i64;
        // SAFETY: `t` is a valid place for the counter; cannot fail.
        let _ = unsafe { QueryPerformanceCounter(&raw mut t) };
        u64::try_from(t).unwrap_or(0)
    }

    /// A raw `QueryPerformanceCounter` reading (as Desktop Duplication's `LastPresentTime` gives
    /// it, in counter ticks, not 100 ns units) on the monotonic clock. Negative is zero.
    #[must_use]
    pub fn from_qpc(ticks: i64) -> MonoTime {
        MonoTime(ticks_to_ns(u64::try_from(ticks).unwrap_or(0), frequency()))
    }

    /// Now on the monotonic clock.
    #[must_use]
    pub fn now() -> MonoTime {
        MonoTime(ticks_to_ns(qpc(), frequency()))
    }

    /// Samples the session's [`ClockMap`]: the tightest of a few bracketed
    /// readings of the counter around the precise system time.
    #[must_use]
    pub fn sample() -> ClockMap {
        let mut best: Option<(u64, MonoTime, u64)> = None;
        for _ in 0..SAMPLES {
            let a = now();
            // SAFETY: plain call with no arguments; cannot fail.
            let ft = unsafe { GetSystemTimePreciseAsFileTime() };
            let b = now();
            let width = b.since(a);
            let filetime = (u64::from(ft.dwHighDateTime) << DWORD_BITS) | u64::from(ft.dwLowDateTime);
            let mid = MonoTime(a.0 + width / 2);
            if best.is_none_or(|(w, _, _)| width < w) {
                best = Some((width, mid, filetime_to_unix_100ns(filetime)));
            }
        }
        let (_, mono, unix) = best.unwrap_or((0, now(), 0));
        ClockMap::from_reading(mono, unix)
    }

    /// Waits until `deadline` on the monotonic clock (a high-resolution
    /// timer wait; returns at once if it has passed).
    pub fn sleep_until(deadline: MonoTime) {
        let left = deadline.since(now());
        if left > 0 {
            std::thread::sleep(std::time::Duration::from_nanos(left));
        }
    }
}

/// A captured picture's composition time from its Windows Graphics Capture stamp.
///
/// `SystemRelativeTime` is the compositor's present target: the vertical blank at which the
/// composed picture goes on screen, a refresh after Windows composed it and so mostly after the
/// picture reached us (on a 60 Hz display about 12 ms after, in recordings). A change was in by the
/// vertical blank one refresh (`refresh_ns`) before the target, when the compositor took the
/// windows' contents for this picture: that is its composition time. It is never after the picture
/// `arrived`, and with no refresh period known it is the target, no later than the arrival.
#[must_use]
pub fn composition_time(target: MonoTime, arrived: MonoTime, refresh_ns: Option<u64>) -> MonoTime {
    let composed = MonoTime(target.0.saturating_sub(refresh_ns.unwrap_or(0)));
    if composed.0 > arrived.0 { arrived } else { composed }
}

/// A Desktop Duplication picture's composition time from its `LastPresentTime` (`present`, already
/// on the QPC base, see [`from_qpc`]). Windows does not document which instant the stamp names: one
/// after the picture `arrived` can only be a present target, and is read as Graphics Capture's is
/// ([`composition_time`]); one at or before the arrival is taken as the composite itself. A picture
/// with no stamp (0: only the pointer moved, or the first picture of a duplication) is its arrival.
#[must_use]
pub fn duplication_time(present: MonoTime, arrived: MonoTime, refresh_ns: Option<u64>) -> MonoTime {
    match present {
        MonoTime(0) => arrived,
        p if p > arrived => composition_time(p, arrived, refresh_ns),
        p => p,
    }
}

/// A pointer-only Desktop Duplication picture's composition time. Windows stamps it with the
/// pointer's move (`LastMouseUpdateTime`, `moved`), off the refresh grid, but shows the move only at
/// the next composite: so it is the first refresh boundary at or after the move, counted in whole
/// periods from `grid` (the last present's composition time). Never after the picture `arrived`: a
/// boundary after the arrival is read as [`duplication_time`] reads a present target, the composite
/// one refresh before it, still on the grid. With no move time, no grid or no period known, it is
/// the move as [`duplication_time`] reads it.
///
/// The grid drifts by the period's error (a mode's rate is whole hertz) for each refresh since the
/// last present: a few microseconds a refresh at 60 Hz, reset by every present.
#[must_use]
pub fn pointer_time(moved: MonoTime, grid: Option<MonoTime>, arrived: MonoTime, refresh_ns: Option<u64>) -> MonoTime {
    let boundary = match (grid, refresh_ns) {
        (Some(g), Some(t)) if t > 0 && moved.0 != 0 && g.0 != 0 => {
            if moved >= g {
                g.add_ns(moved.since(g).div_ceil(t) * t)
            } else {
                MonoTime(g.0 - g.since(moved) / t * t)
            }
        }
        _ => moved,
    };
    duplication_time(boundary, arrived, refresh_ns)
}

/// A display's refresh period from its mode's rate in hertz; `None` for the 0 and 1 Windows reports
/// for "the hardware's default".
#[must_use]
pub fn refresh_period_ns(hz: u32) -> Option<u64> {
    (hz > 1).then(|| NS_PER_S / u64::from(hz))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_duplication_stamp_is_the_composite_unless_it_is_a_target_after_the_arrival() {
        let arrived = MonoTime(411_838_000_000_000);
        let refresh = refresh_period_ns(60);
        // Before the arrival: the composite itself, whatever the refresh.
        let before = MonoTime(arrived.0 - 3_000_000);
        assert_eq!(duplication_time(before, arrived, refresh), before);
        assert_eq!(duplication_time(arrived, arrived, refresh), arrived);
        // After it: a present target, one refresh back, never after the arrival.
        assert_eq!(duplication_time(arrived.add_ns(12_400_000), arrived, refresh), MonoTime(arrived.0 - 4_266_666));
        assert_eq!(duplication_time(arrived.add_ns(30_000_000), arrived, refresh), arrived);
        assert_eq!(duplication_time(arrived.add_ns(1), arrived, None), arrived);
        // No stamp: the arrival.
        assert_eq!(duplication_time(MonoTime(0), arrived, refresh), arrived);
    }

    #[test]
    fn a_pointer_only_stamp_lands_on_the_refresh_grid_and_never_after_the_arrival() {
        let t = 16_666_666;
        let refresh = Some(t);
        let grid = MonoTime(411_838_000_000_000);
        let on_grid = |m: MonoTime| m.since(grid).is_multiple_of(t) || grid.since(m).is_multiple_of(t);
        // A move 3 ms after the third refresh since the last present shows at the fourth.
        let moved = grid.add_ns(3 * t + 3_000_000);
        let arrived = grid.add_ns(5 * t);
        assert_eq!(pointer_time(moved, Some(grid), arrived, refresh), grid.add_ns(4 * t));
        // On a boundary: that boundary.
        assert_eq!(pointer_time(grid.add_ns(2 * t), Some(grid), arrived, refresh), grid.add_ns(2 * t));
        // Its boundary is after the arrival: the one before, still on the grid, and before the arrival.
        let early = grid.add_ns(4 * t - 1_000);
        let at = pointer_time(moved, Some(grid), early, refresh);
        assert_eq!(at, grid.add_ns(3 * t));
        assert!(at <= early && on_grid(at));
        // A move before the last present (older news): its boundary counted back.
        assert_eq!(pointer_time(MonoTime(grid.0 - t - 5), Some(grid), arrived, refresh), MonoTime(grid.0 - t));
        // Every move over a few refreshes, every arrival from the move to two refreshes on.
        for step in (0..5 * t).step_by(997_331) {
            let moved = grid.add_ns(step);
            for late in (0..2 * t).step_by(3_333_333) {
                let arrived = moved.add_ns(late);
                let at = pointer_time(moved, Some(grid), arrived, refresh);
                assert!(at <= arrived && on_grid(at), "moved +{step}, arrived +{late}: {at:?}");
            }
        }
        // No grid, period or move time: the move as a duplication stamp, or the arrival.
        assert_eq!(pointer_time(moved, None, arrived, refresh), moved);
        assert_eq!(pointer_time(moved, Some(grid), arrived, None), moved);
        assert_eq!(pointer_time(MonoTime(0), Some(grid), arrived, refresh), arrived);
    }

    #[test]
    fn a_present_target_after_the_arrival_becomes_the_composition_one_refresh_before_it() {
        // A recorded 60 Hz picture: arrived at 411 838 s on the QPC clock, its stamp 12.4 ms later.
        let arrived = MonoTime(411_838_000_000_000);
        let target = arrived.add_ns(12_400_000);
        let refresh = refresh_period_ns(60);
        assert_eq!(refresh, Some(16_666_666));
        let composed = composition_time(target, arrived, refresh);
        assert_eq!(composed, MonoTime(arrived.0 - 4_266_666));
        assert!(composed <= arrived);
        // The same basis as `now`: the difference is a refresh, not a unit (100 ns ticks are ns ×100).
        assert_eq!(MonoTime::from_100ns(target.as_100ns()), target);

        // Never after the arrival, whatever the refresh: a picture taken late, a mode reported wrong.
        assert_eq!(composition_time(arrived.add_ns(30_000_000), arrived, refresh), arrived);
        // A stamp already before the arrival (a picture that waited in the pool) keeps its refresh.
        let waited = arrived.add_ns(16_000_000);
        assert_eq!(composition_time(arrived, waited, refresh), MonoTime(arrived.0 - 16_666_666));
        // No refresh known: the target, no later than the arrival.
        assert_eq!(composition_time(target, arrived, None), arrived);
        assert_eq!(composition_time(arrived, waited, None), arrived);
        // At 144 Hz, 120 Hz; Windows' "default" rates say nothing.
        assert_eq!(refresh_period_ns(144), Some(6_944_444));
        assert_eq!(refresh_period_ns(120), Some(8_333_333));
        assert_eq!((refresh_period_ns(0), refresh_period_ns(1)), (None, None));
        assert_eq!(composition_time(MonoTime(5), MonoTime(10), refresh), MonoTime(0), "saturates at zero");
    }

    #[test]
    fn marks_are_a_millisecond_apart_so_sample_and_ntp_times_rise() {
        let map = ClockMap { mono0: MonoTime(5_000_000_000), ntp0: NtpMs(4_006_361_990_484) };
        // Same instant, 1 ns and 100 ns later, sub-millisecond, and earlier.
        let candidates = [5_000_000_000, 5_000_000_000, 5_000_000_001, 5_000_000_100, 5_000_400_000, 4_999_000_000, 5_100_000_000];
        let mut last = MonoTime(0);
        let mut marks = Vec::new();
        for c in candidates {
            last = MonoTime(c).mark_after(last);
            marks.push(last);
        }
        assert_eq!(marks[0], MonoTime(5_000_000_000));
        assert_eq!(marks[1], MonoTime(5_001_000_000));
        assert_eq!(marks[6], MonoTime(5_100_000_000), "a later time is kept as it is");
        for w in marks.windows(2) {
            assert!(w[1].as_100ns() > w[0].as_100ns());
            assert!(map.ntp_ms(w[1]) > map.ntp_ms(w[0]));
        }
    }

    #[test]
    fn ntp_and_mono_convert_both_ways_through_the_map() {
        let map = ClockMap { mono0: MonoTime(5_000_000_000), ntp0: NtpMs(4_006_361_990_484) };
        assert_eq!(map.ntp_ms(MonoTime(5_000_000_000)), NtpMs(4_006_361_990_484));
        assert_eq!(map.ntp_ms(MonoTime(5_033_333_333)), NtpMs(4_006_361_990_517));
        assert_eq!(map.ntp_ms(MonoTime(5_000_999_999)), NtpMs(4_006_361_990_484));
        // Before mono0 it floors too: 0.5 ms earlier is the previous millisecond.
        assert_eq!(map.ntp_ms(MonoTime(4_999_500_000)), NtpMs(4_006_361_990_483));
        assert_eq!(map.mono(NtpMs(4_006_361_990_517)), MonoTime(5_033_000_000));
        assert_eq!(map.ntp_ms(map.mono(NtpMs(4_006_361_990_000))), NtpMs(4_006_361_990_000));
        assert_eq!(map.mono(NtpMs(0)), MonoTime(0));
    }

    #[test]
    fn a_reading_becomes_an_exact_pair() {
        // A wall time 0.4567 ms past a millisecond, in Unix 100 ns units.
        let unix_100ns = 17_818_272_001_234_567;
        let map = ClockMap::from_reading(MonoTime(10_000_000_000), unix_100ns);
        assert_eq!(map.ntp0, NtpMs(1_781_827_200_123 + NTP_UNIX_OFFSET_MS));
        // The 0.4567 ms past the millisecond moved mono0 back.
        assert_eq!(map.mono0, MonoTime(10_000_000_000 - 456_700));
        assert_eq!(map.ntp_ms(MonoTime(10_000_000_000)), map.ntp0);
        assert_eq!(map.ntp_ms(MonoTime(10_000_543_300)), NtpMs(map.ntp0.0 + 1));
    }

    #[test]
    fn counter_and_filetime_conversions() {
        assert_eq!(ticks_to_ns(10_000_000, 10_000_000), 1_000_000_000);
        assert_eq!(ticks_to_ns(3, 3_000_000), 1000);
        assert_eq!(ticks_to_ns(u64::MAX, 1), u64::MAX);
        assert_eq!(ticks_to_ns(5, 0), 0);
        assert_eq!(filetime_to_unix_100ns(116_444_736_000_000_000), 0);
        assert_eq!(MonoTime::from_100ns(123), MonoTime(12_300));
        assert_eq!(MonoTime::from_100ns(-1), MonoTime(0));
        assert_eq!(MonoTime(12_345_678).as_100ns(), 123_456);
        assert_eq!(MonoTime(1_499).as_us(), 1);
        assert_eq!(MonoTime(1_500).as_us(), 2);
        assert_eq!(MonoTime::from_ms(3), MonoTime(3_000_000));
    }

    #[cfg(windows)]
    #[test]
    fn the_live_clock_is_monotonic_and_maps_to_now() {
        let map = sample();
        let a = now();
        let b = now();
        assert!(b >= a);
        let unix_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let ntp_now = map.ntp_ms(now());
        let expected = u64::try_from(unix_ms).unwrap_or(0) + NTP_UNIX_OFFSET_MS;
        assert!(ntp_now.0.abs_diff(expected) < 50, "{ntp_now:?} vs {expected}");
    }
}
