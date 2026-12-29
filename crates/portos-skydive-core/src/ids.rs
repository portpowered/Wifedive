//! Newtypes for every identifier.

/// Longest id, in UTF-8 bytes.
pub const ID_MAX: usize = skydive_protocol::webrtc::DATA_CHANNEL_ID_MAX_BYTES;

/// The id was longer than [`ID_MAX`] bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdTooLong;

/// A string of at most 64 UTF-8 bytes stored inline.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct IdStr {
    len: u8,
    buf: [u8; ID_MAX],
}

impl IdStr {
    /// # Errors
    /// [`IdTooLong`] when `s` is longer than 64 bytes.
    pub fn new(s: &str) -> Result<Self, IdTooLong> {
        let bytes = s.as_bytes();
        let len = u8::try_from(bytes.len()).map_err(|_| IdTooLong)?;
        let mut buf = [0u8; ID_MAX];
        buf.get_mut(..bytes.len()).ok_or(IdTooLong)?.copy_from_slice(bytes);
        Ok(Self { len, buf })
    }

    /// `s` cut to at most 64 bytes on a character boundary; never fails.
    #[must_use]
    pub fn new_truncated(s: &str) -> Self {
        let mut end = s.len().min(ID_MAX);
        while end > 0 && !s.is_char_boundary(end) {
            end = end.saturating_sub(1);
        }
        let mut buf = [0u8; ID_MAX];
        let bytes = s.as_bytes().get(..end).unwrap_or_default();
        if let Some(dst) = buf.get_mut(..bytes.len()) {
            dst.copy_from_slice(bytes);
        }
        Self { len: u8::try_from(bytes.len()).unwrap_or(0), buf }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.buf.get(..usize::from(self.len)).and_then(|b| core::str::from_utf8(b).ok()).unwrap_or("")
    }
}

impl core::fmt::Debug for IdStr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "IdStr({:?})", self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BatchSeq(pub u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Revision(pub u64);
/// A captured frame's number. Capture numbers frames from 1: `FrameSeq(0)` is never a frame, and
/// the guard uses it as "no NACK sent yet". The sim's fake capture starts at 1 too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrameSeq(pub u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Epoch(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SlotIdx(pub u16);

/// Length of an event id: an upper-case UUID, `8-4-4-4-12` hex digits.
pub const EVENT_ID_LEN: usize = 36;
/// The binary width of a UUID.
pub(crate) const EVENT_ID_BYTES: usize = 16;
/// Hex digits in each group of the canonical UUID string.
const EVENT_ID_GROUPS: [u32; 5] = [8, 4, 4, 4, 12];

/// A client `event_id`: an upper-case UUID v4 string, as the service's other clients send.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct EventId([u8; EVENT_ID_LEN]);

impl EventId {
    #[must_use]
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.0).unwrap_or("")
    }
}

impl core::fmt::Debug for EventId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "EventId({})", self.as_str())
    }
}

/// Packs a canonical client event id without losing any of its digits. Server task lookups can
/// carry several of them in a chunk's bounded metadata.
pub(crate) fn compact_event_id(id: &str) -> Option<[u8; EVENT_ID_BYTES]> {
    let mut parts = id.split('-');
    let mut bits = 0_u128;
    for width in EVENT_ID_GROUPS {
        let part = parts.next()?;
        if part.len() != usize::try_from(width).ok()? || !part.bytes().all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b)) {
            return None;
        }
        bits = bits.wrapping_shl(width.saturating_mul(4)) | u128::from_str_radix(part, 16).ok()?;
    }
    parts.next().is_none().then_some(bits.to_be_bytes())
}

/// Deterministic event-id generator: xorshift128+ seeded through `SplitMix64` from a 128-bit value the
/// caller passes at session start. The core has no randomness of its own (I15); the same seed gives
/// the same ids, which makes replays reproducible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventIds {
    s0: u64,
    s1: u64,
}

const fn splitmix64(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl EventIds {
    #[must_use]
    pub const fn new(seed: u128) -> Self {
        // Truncation is the point: the low and high halves seed the two state words.
        #[allow(clippy::cast_possible_truncation)]
        let (lo, hi) = (seed as u64, (seed >> 64) as u64);
        let s0 = splitmix64(lo);
        let s1 = splitmix64(hi ^ 0x6A09_E667_F3BC_C909);
        // xorshift128+ must not start from the all-zero state.
        if s0 == 0 && s1 == 0 { Self { s0: 1, s1: 2 } } else { Self { s0, s1 } }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.s0;
        let y = self.s1;
        self.s0 = y;
        x ^= x << 23;
        self.s1 = x ^ y ^ (x >> 17) ^ (y >> 26);
        self.s1.wrapping_add(y)
    }

    /// The next id: 128 random bits with the version nibble set to 4 and the variant to `10xx`.
    pub fn next_id(&mut self) -> EventId {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut bytes = [0u8; EVENT_ID_BYTES];
        let (a, b) = bytes.split_at_mut(8);
        a.copy_from_slice(&self.next_u64().to_be_bytes());
        b.copy_from_slice(&self.next_u64().to_be_bytes());
        if let Some(v) = bytes.get_mut(6) {
            *v = (*v & 0x0F) | 0x40;
        }
        if let Some(v) = bytes.get_mut(8) {
            *v = (*v & 0x3F) | 0x80;
        }
        let mut out = [b'-'; EVENT_ID_LEN];
        let mut at = 0usize;
        for (i, byte) in bytes.iter().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                at = at.saturating_add(1); // keep the dash
            }
            for nibble in [byte >> 4, byte & 0x0F] {
                if let (Some(slot), Some(&h)) = (out.get_mut(at), HEX.get(usize::from(nibble))) {
                    *slot = h;
                }
                at = at.saturating_add(1);
            }
        }
        EventId(out)
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    #[test]
    fn event_ids_are_upper_case_uuid_v4() {
        let mut g = EventIds::new(0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210);
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..1_000 {
            let id = g.next_id();
            let s = id.as_str();
            assert_eq!(s.len(), 36);
            let groups: Vec<&str> = s.split('-').collect();
            assert_eq!(groups.iter().map(|g| g.len()).collect::<Vec<_>>(), [8, 4, 4, 4, 12], "{s}");
            assert!(s.chars().all(|c| c == '-' || c.is_ascii_digit() || ('A'..='F').contains(&c)), "{s}");
            assert_eq!(&s[14..15], "4", "version nibble: {s}");
            assert!(matches!(&s[19..20], "8" | "9" | "A" | "B"), "variant 10xx: {s}");
            assert!(seen.insert(s.to_string()), "duplicate {s}");
        }
    }

    #[test]
    fn event_ids_are_deterministic_per_seed() {
        let take = |seed: u128| {
            let mut g = EventIds::new(seed);
            (0..5).map(|_| g.next_id()).collect::<Vec<_>>()
        };
        assert_eq!(take(7), take(7));
        assert_ne!(take(7), take(8));
        assert_ne!(take(1 << 64), take(1), "the high half of the seed matters");
        let zero = take(0);
        assert!(zero.iter().all(|id| id.as_str() != "00000000-0000-4000-8000-000000000000"));
    }

    #[test]
    fn roundtrip_and_limits() {
        assert_eq!(IdStr::new("abc").unwrap().as_str(), "abc");
        assert_eq!(IdStr::new("").unwrap().as_str(), "");
        let max = "x".repeat(ID_MAX);
        assert_eq!(IdStr::new(&max).unwrap().as_str(), max);
        assert_eq!(IdStr::new(&"x".repeat(ID_MAX + 1)), Err(IdTooLong));
        assert_eq!(IdStr::new("héllo").unwrap().as_str(), "héllo");
        assert_eq!(IdStr::new_truncated(&"y".repeat(100)).as_str(), "y".repeat(ID_MAX));
        let multi = format!("{}é", "x".repeat(ID_MAX - 1));
        assert_eq!(IdStr::new_truncated(&multi).as_str(), "x".repeat(ID_MAX - 1), "cut on a char boundary");
        assert_eq!(IdStr::new_truncated("abc").as_str(), "abc");
    }
}
