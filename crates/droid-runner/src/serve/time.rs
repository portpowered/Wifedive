//! The run's clock: one that only goes forward, tied once to the time of day.

use std::sync::Arc;
use std::time::Duration;

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::controls::Clock;

/// The run's time. All waiting is measured on a [`Clock`], which a test can move; the time of day
/// is that clock's plus where it stood when the run started.
#[derive(Clone)]
pub struct RunTime {
    clock: Arc<dyn Clock>,
    /// The time of day when the clock read zero.
    zero: OffsetDateTime,
}

impl RunTime {
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> RunTime {
        RunTime { zero: day_at_zero(clock.as_ref()), clock }
    }

    #[must_use]
    pub fn now(&self) -> Duration {
        self.clock.now()
    }

    /// Blocks for `d` of this clock's time.
    pub fn sleep(&self, d: Duration) {
        std::thread::sleep(self.block_for(d));
    }

    /// How long to block in real time to wait `d` of this clock's.
    #[must_use]
    pub fn block_for(&self, d: Duration) -> Duration {
        self.clock.block_for(d)
    }

    /// The time of day, as Port OS writes it.
    #[must_use]
    pub fn stamp(&self) -> String {
        self.day().replace_nanosecond(0).ok().and_then(|t| t.format(&Rfc3339).ok()).unwrap_or_default()
    }

    /// The time of day, in world time.
    #[must_use]
    pub fn day(&self) -> OffsetDateTime {
        self.zero + self.now()
    }

    /// Where a time of day is on the run's clock; zero for one before the run.
    #[must_use]
    pub fn at(&self, day: OffsetDateTime) -> Duration {
        (day - self.zero).try_into().unwrap_or(Duration::ZERO)
    }

    /// How long ago a time of day was; zero for one to come.
    #[must_use]
    pub fn since(&self, day: OffsetDateTime) -> Duration {
        (self.day() - day).try_into().unwrap_or(Duration::ZERO)
    }
}

/// The time of day when `clock` read zero. The one look at the wall clock: what Port OS gives as a
/// time of day (when a key runs out) is put on `clock` with it, and waited for there.
fn day_at_zero(clock: &dyn Clock) -> OffsetDateTime {
    OffsetDateTime::now_utc() - clock.now()
}

/// A time of day as Port OS writes it.
#[must_use]
pub fn parse(text: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text, &Rfc3339).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clock that stands at a time.
    struct Still(Duration);

    impl Clock for Still {
        fn now(&self) -> Duration {
            self.0
        }
        fn block_for(&self, d: Duration) -> Duration {
            d
        }
    }

    #[test]
    fn a_later_run_counts_from_what_an_earlier_one_wrote_down() {
        let first = RunTime::new(Arc::new(Still(Duration::from_secs(5))));
        let began = parse(&first.stamp()).unwrap();
        // It has gone on for 90 minutes when a run of 7 seconds looks.
        let later = RunTime { zero: first.zero + Duration::from_mins(90), clock: Arc::new(Still(Duration::from_secs(7))) };
        // What is written down has no fractions.
        assert!((5402..=5403).contains(&later.since(began).as_secs()), "{:?}", later.since(began));
        assert_eq!(first.since(began + Duration::from_mins(1)), Duration::ZERO);
    }
}
