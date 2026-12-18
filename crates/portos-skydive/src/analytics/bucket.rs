//! The buckets durations and counts are sent as (plan §9.4): never an exact value. Each bucket is a
//! fixed label; a value is put in the first bucket whose upper bound it is below.

use std::time::Duration;

/// A duration, sent as one of these labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurationBucket {
    /// Not measured: the moment never came (no audio came down, the call never reached Listening).
    None,
    UnderSecond,
    OneToThree,
    ThreeToTen,
    TenToThirty,
    HalfToOneMinute,
    OneToThreeMinutes,
    ThreeToTenMinutes,
    TenToThirtyMinutes,
    OverHalfHour,
}

const SECOND: u64 = 1;
const THREE_S: u64 = 3;
const TEN_S: u64 = 10;
const THIRTY_S: u64 = 30;
const MINUTE: u64 = 60;
const THREE_MIN: u64 = 3 * MINUTE;
const TEN_MIN: u64 = 10 * MINUTE;
const THIRTY_MIN: u64 = 30 * MINUTE;

/// Upper bounds (exclusive) in seconds, in order, with their bucket; past the last is
/// [`DurationBucket::OverHalfHour`].
const DURATION_BOUNDS: [(u64, DurationBucket); 8] = [
    (SECOND, DurationBucket::UnderSecond),
    (THREE_S, DurationBucket::OneToThree),
    (TEN_S, DurationBucket::ThreeToTen),
    (THIRTY_S, DurationBucket::TenToThirty),
    (MINUTE, DurationBucket::HalfToOneMinute),
    (THREE_MIN, DurationBucket::OneToThreeMinutes),
    (TEN_MIN, DurationBucket::ThreeToTenMinutes),
    (THIRTY_MIN, DurationBucket::TenToThirtyMinutes),
];

impl DurationBucket {
    /// Every label, in order: the declared values a test checks each sent one against.
    pub const LABELS: [&'static str; 10] = ["none", "<1s", "1-3s", "3-10s", "10-30s", "30-60s", "1-3m", "3-10m", "10-30m", "30m+"];

    /// The bucket `d` falls in; `None` (not measured) when there is no duration.
    #[must_use]
    pub fn of(d: Option<Duration>) -> Self {
        let Some(d) = d else { return Self::None };
        // Compared in whole milliseconds, so 999 ms is under a second and 1000 ms is not.
        let ms = d.as_millis();
        DURATION_BOUNDS.iter().find(|(secs, _)| ms < u128::from(*secs) * u128::from(MS_PER_S)).map_or(Self::OverHalfHour, |(_, b)| *b)
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::UnderSecond => "<1s",
            Self::OneToThree => "1-3s",
            Self::ThreeToTen => "3-10s",
            Self::TenToThirty => "10-30s",
            Self::HalfToOneMinute => "30-60s",
            Self::OneToThreeMinutes => "1-3m",
            Self::ThreeToTenMinutes => "3-10m",
            Self::TenToThirtyMinutes => "10-30m",
            Self::OverHalfHour => "30m+",
        }
    }

    /// The bucket a label names (what the `record` message takes).
    #[must_use]
    pub fn parse(label: &str) -> Option<Self> {
        ALL_DURATIONS.into_iter().find(|b| b.label() == label)
    }
}

const MS_PER_S: u32 = 1_000;

const ALL_DURATIONS: [DurationBucket; 10] = [
    DurationBucket::None,
    DurationBucket::UnderSecond,
    DurationBucket::OneToThree,
    DurationBucket::ThreeToTen,
    DurationBucket::TenToThirty,
    DurationBucket::HalfToOneMinute,
    DurationBucket::OneToThreeMinutes,
    DurationBucket::ThreeToTenMinutes,
    DurationBucket::TenToThirtyMinutes,
    DurationBucket::OverHalfHour,
];

/// A count, sent as one of these labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountBucket {
    Zero,
    One,
    TwoToFive,
    SixToTen,
    ElevenToTwentyFive,
    TwentySixToFifty,
    FiftyOneToHundred,
    OverHundred,
}

const FIVE: u64 = 5;
const TEN: u64 = 10;
const TWENTY_FIVE: u64 = 25;
const FIFTY: u64 = 50;
const HUNDRED: u64 = 100;

impl CountBucket {
    /// Every label, in order.
    pub const LABELS: [&'static str; 8] = ["0", "1", "2-5", "6-10", "11-25", "26-50", "51-100", "101+"];

    #[must_use]
    pub const fn of(n: u64) -> Self {
        match n {
            0 => Self::Zero,
            1 => Self::One,
            n if n <= FIVE => Self::TwoToFive,
            n if n <= TEN => Self::SixToTen,
            n if n <= TWENTY_FIVE => Self::ElevenToTwentyFive,
            n if n <= FIFTY => Self::TwentySixToFifty,
            n if n <= HUNDRED => Self::FiftyOneToHundred,
            _ => Self::OverHundred,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Zero => "0",
            Self::One => "1",
            Self::TwoToFive => "2-5",
            Self::SixToTen => "6-10",
            Self::ElevenToTwentyFive => "11-25",
            Self::TwentySixToFifty => "26-50",
            Self::FiftyOneToHundred => "51-100",
            Self::OverHundred => "101+",
        }
    }
}
