//! W18: the session clock. One sample per session; every thread copies it.
//!
//! The media crate's [`media::clock::ClockMap`] stamps frames and the core's
//! [`core::time::ClockMap`] reads them, so both are built from the same
//! sampled pair (I8): a capture stamp and the core's view of it cannot
//! disagree.

use portos_skydive_core::time as core;
use portos_skydive_media::clock as media;

/// The two views of the session's single sampled clock pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionClock {
    pub media: media::ClockMap,
    pub core: core::ClockMap,
}

impl From<media::ClockMap> for SessionClock {
    fn from(media: media::ClockMap) -> Self {
        let core = core::ClockMap { mono0: core::MonoTime(media.mono0.0), ntp0: core::NtpMs(media.ntp0.0) };
        Self { media, core }
    }
}

impl SessionClock {
    /// Samples the clocks once: the media crate's bracketed reading on
    /// Windows.
    #[must_use]
    pub fn sample() -> Self {
        Self::from(sample_media())
    }
}

/// The one affine conversion used by RTC and native input. QPC (including
/// WGC and WASAPI) already shares the session monotonic nanosecond scale.
#[derive(Clone, Copy, Default)]
pub(crate) struct Origin {
    pub mono_ns: u64,
    pub rec_ns: u64,
}

impl Origin {
    pub fn new(clock: SessionClock, map: crate::edge::input::InstantMap, rec: Option<std::time::Instant>) -> Self {
        let mono_ns = clock.core.mono0.0;
        let rec_ns = rec.map_or(mono_ns, |t| map.at(t).0);
        Self { mono_ns, rec_ns }
    }

    pub fn relative(self, ns: u64) -> u64 {
        ns.saturating_sub(self.mono_ns)
    }
}

/// Now on the session's monotonic clock (QPC on Windows). The loop runs on this clock; wall time
/// enters only through the one sampled [`SessionClock`] (stamps, F30).
#[must_use]
pub fn now() -> media::MonoTime {
    os::now()
}

/// Waits until `deadline` on the monotonic clock; returns at once if it has passed. The loop's only
/// blocking call (I16).
pub fn sleep_until(deadline: media::MonoTime) {
    os::sleep_until(deadline);
}

#[cfg(windows)]
fn sample_media() -> media::ClockMap {
    media::sample()
}

#[cfg(windows)]
mod os {
    pub use portos_skydive_media::clock::{now, sleep_until};
}

/// Not Windows (development builds only): the process's monotonic clock
/// against the system time.
#[cfg(not(windows))]
fn sample_media() -> media::ClockMap {
    use std::time::SystemTime;

    let mono = os::now();
    let unix_ms = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
    media::ClockMap::from_reading(mono, unix_ms.saturating_mul(media::TICKS_PER_MS))
}

#[cfg(not(windows))]
mod os {
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use super::media::MonoTime;

    fn start() -> Instant {
        static START: OnceLock<Instant> = OnceLock::new();
        *START.get_or_init(Instant::now)
    }

    pub fn now() -> MonoTime {
        MonoTime(u64::try_from(start().elapsed().as_nanos()).unwrap_or(u64::MAX))
    }

    pub fn sleep_until(deadline: MonoTime) {
        let left = deadline.since(now());
        if left > 0 {
            std::thread::sleep(Duration::from_nanos(left));
        }
    }
}

#[cfg(test)]
mod tests;
