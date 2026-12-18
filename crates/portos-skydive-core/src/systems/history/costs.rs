//! Cumulative byte charges indexed by the session's packet numbers. Keep old charges
//! until their slots are reused so even a delayed buffer report accounts for in-flight bytes.

// Room for the whole 4,096-slot frame pool plus packets on their way to the transport.
// One extra prefix separates the start and end of a full window.
const CAPACITY: u32 = 8_192;
const SLOTS: usize = CAPACITY as usize + 1;

pub(super) struct Costs {
    prefix: Box<[u32]>,
    pub(super) end: u32,
    taken: u32,
}

const _: () = assert!(core::mem::size_of::<Costs>() + SLOTS * core::mem::size_of::<u32>() <= 33 * 1024);

impl Default for Costs {
    fn default() -> Self {
        Self { prefix: vec![0; SLOTS].into_boxed_slice(), end: 0, taken: 0 }
    }
}

impl Costs {
    fn sum(&self, index: u32) -> u32 {
        self.prefix.get(index as usize % SLOTS).copied().unwrap_or_default()
    }

    pub(super) fn append(&mut self, count: u32, cost: u32) -> bool {
        let Some(end) = self.end.checked_add(count) else { return false };
        if end.saturating_sub(self.taken) > CAPACITY {
            return false;
        }
        // Even 8,192 maximum-sized events fit in u32. Prefixes may wrap over a
        // whole session, but wrapping subtraction recovers the exact window sum.
        let mut sum = self.sum(self.end);
        while self.end < end {
            sum = sum.wrapping_add(cost);
            self.end = self.end.saturating_add(1);
            if let Some(slot) = self.prefix.get_mut(self.end as usize % SLOTS) {
                *slot = sum;
            }
        }
        true
    }

    pub(super) fn at(&self, index: u32) -> u32 {
        self.sum(index.saturating_add(1)).wrapping_sub(self.sum(index))
    }

    pub(super) fn in_flight(&mut self, sent: u32, taken: u32) -> u32 {
        let through = taken.min(sent);
        self.taken = self.taken.max(through);
        if self.end.saturating_sub(through) > CAPACITY {
            return u32::MAX;
        }
        self.sum(sent).wrapping_sub(self.sum(through))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapping_indices_and_sums_preserve_delayed_credit() {
        let mut costs = Costs::default();
        for round in 1_u32..=10 {
            assert!(costs.append(CAPACITY, 65_536));
            assert!(!costs.append(1, 1));
            let end = round.saturating_mul(CAPACITY);
            assert_eq!(costs.in_flight(end, end), 0);
            assert_eq!(costs.in_flight(end, end.saturating_sub(2)), 131_072);
            assert_eq!(costs.at(end.saturating_sub(1)), 65_536);
        }
        assert_eq!(costs.in_flight(10 * CAPACITY, 0), u32::MAX);
    }
}
