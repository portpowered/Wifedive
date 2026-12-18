//! A seeded `SplitMix64` for the sim's random walks (feature `sim`): the same seed gives the same
//! numbers on every platform, so a failing walk replays from its seed. Not for anything but tests.

/// Steele, Lea and Flood's `SplitMix64`: a 64-bit counter through a mixing function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub const fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..n` (Lemire's multiply-shift; the bias is below 2^-32 for the small `n` the
    /// walks use). `n == 0` gives 0.
    pub fn below(&mut self, n: u64) -> u64 {
        let wide = u128::from(self.next_u64()).wrapping_mul(u128::from(n)) >> 64;
        // The high half of a 64 x 64 product always fits.
        u64::try_from(wide).unwrap_or(0)
    }

    /// A number in `lo..=hi`; `lo` when `hi < lo`.
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo.saturating_add(self.below(hi.saturating_sub(lo).saturating_add(1)))
    }

    /// True with probability `percent` / 100.
    pub fn chance(&mut self, percent: u64) -> bool {
        /// A percentage's whole.
        const PERCENT: u64 = 100;
        self.below(PERCENT) < percent
    }

    /// An index into `weights` chosen in proportion to its weight; 0 when every weight is 0.
    pub fn pick(&mut self, weights: &[u32]) -> usize {
        let total: u64 = weights.iter().map(|w| u64::from(*w)).sum();
        let mut r = self.below(total);
        for (i, w) in weights.iter().enumerate() {
            let w = u64::from(*w);
            if r < w {
                return i;
            }
            r = r.saturating_sub(w);
        }
        0
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::SplitMix64;

    #[test]
    fn matches_the_reference_sequence_for_seed_0() {
        // Vigna's splitmix64.c from seed 0.
        let mut r = SplitMix64::new(0);
        assert_eq!(r.next_u64(), 0xE220_A839_7B1D_CDAF);
        assert_eq!(r.next_u64(), 0x6E78_9E6A_A1B9_65F4);
        assert_eq!(r.next_u64(), 0x06C4_5D18_8009_454F);
    }

    #[test]
    fn below_range_and_pick_stay_in_bounds() {
        let mut r = SplitMix64::new(42);
        for _ in 0..1_000 {
            assert!(r.below(7) < 7);
            let x = r.range(3, 5);
            assert!((3..=5).contains(&x));
            assert!(matches!(r.pick(&[0, 2, 0, 1]), 1 | 3), "zero weights are never picked");
        }
        assert_eq!(r.below(0), 0);
        assert_eq!(r.pick(&[0, 0]), 0);
    }
}
