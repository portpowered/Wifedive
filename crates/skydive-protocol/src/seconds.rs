//! A time in seconds, written with exactly six decimals.

use core::fmt::Write as _;

use serde::de::Error as _;
use serde::ser::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;

const US_PER_S: u64 = 1_000_000;
/// The longest text: 14 digits of seconds, the point and 6 decimals, with room to spare.
const TEXT_MAX: usize = 24;

/// Seconds on the client's monotonic clock, kept as whole microseconds. As JSON it is a number with
/// six decimals (`12.345678`, `14.500000`), as the service's own client writes it. Writing it does not
/// allocate; it needs `serde_json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Seconds {
    pub micros: u64,
}

impl core::fmt::Display for Seconds {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}.{:06}", self.micros / US_PER_S, self.micros % US_PER_S)
    }
}

/// A short text on the stack.
struct Text {
    bytes: [u8; TEXT_MAX],
    len: usize,
}

impl core::fmt::Write for Text {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let end = self.len + s.len();
        self.bytes.get_mut(self.len..end).ok_or(core::fmt::Error)?.copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

impl Serialize for Seconds {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut text = Text { bytes: [0; TEXT_MAX], len: 0 };
        write!(text, "{self}").map_err(S::Error::custom)?;
        let text = core::str::from_utf8(&text.bytes[..text.len]).map_err(S::Error::custom)?;
        serde_json::from_str::<&RawValue>(text).map_err(S::Error::custom)?.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Seconds {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let micros = (f64::deserialize(deserializer)? * US_PER_S as f64).round();
        if !(0.0..=u64::MAX as f64).contains(&micros) {
            return Err(D::Error::custom("seconds must be zero or more"));
        }
        Ok(Self { micros: micros as u64 })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn seconds_have_six_decimals() {
        for (micros, text) in [(0, "0.000000"), (12_345_678, "12.345678"), (14_500_000, "14.500000"), (u64::MAX, "18446744073709.551615")] {
            assert_eq!(serde_json::to_string(&Seconds { micros }).unwrap(), text);
        }
        assert_eq!(serde_json::from_str::<Seconds>("14.5").unwrap(), Seconds { micros: 14_500_000 });
        assert!(serde_json::from_str::<Seconds>("-1").is_err());
    }
}
