//! Annotations handed to the overlay whose hand-off is not yet known to have held (spec 5.4 rule 3).

use crate::ids::SlotIdx;
use crate::time::MonoTime;
use crate::wire::types::ResultCode;

/// Drawings that may await their hand-off at once. A drawing injects no input, so the next one is
/// handed over on the tick it arrives. Each is answered on the next tick, once a refused hand-off
/// would have come back; anything else waits for that, so answers keep command order (O4).
pub const DRAWINGS: usize = 8;

/// A drawing handed over: its slot, the tick and the time it was handed over, and why the hand-off
/// failed, if it did.
#[derive(Debug, Clone, Copy)]
struct Handed {
    slot: SlotIdx,
    tick: u64,
    at: MonoTime,
    failed: Option<ResultCode>,
}

/// A drawing whose hand-off is known: it is answered now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Settled {
    pub(super) slot: SlotIdx,
    pub(super) at: MonoTime,
    pub(super) failed: Option<ResultCode>,
}

/// The drawings awaiting their hand-off, oldest first.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Drawings {
    handed: [Option<Handed>; DRAWINGS],
    len: usize,
}

const _: () = assert!(core::mem::size_of::<Drawings>() <= 320);

impl Drawings {
    pub(super) const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(super) const fn is_full(&self) -> bool {
        self.len == DRAWINGS
    }

    pub(super) fn contains(&self, slot: SlotIdx) -> bool {
        self.iter().any(|h| h.slot == slot)
    }

    fn iter(&self) -> impl Iterator<Item = &Handed> {
        self.handed.iter().take(self.len).flatten()
    }

    /// Dispatch checks [`Self::is_full`] first; a push past it is ignored rather than lost silently
    /// in release builds (the command would never end, which `check` reports).
    pub(super) fn push(&mut self, slot: SlotIdx, tick: u64, at: MonoTime) {
        debug_assert!(!self.is_full());
        if let Some(free) = self.handed.get_mut(self.len) {
            *free = Some(Handed { slot, tick, at, failed: None });
            self.len = self.len.saturating_add(1);
        }
    }

    /// Marks the first drawing `matches` accepts failed with `code`; `false` when there is none.
    pub(super) fn fail(&mut self, matches: impl Fn(SlotIdx) -> bool, code: ResultCode) -> bool {
        let Some(h) = self.handed.iter_mut().take(self.len).flatten().find(|h| matches(h.slot)) else { return false };
        h.failed = h.failed.or(Some(code));
        true
    }

    /// Removes the oldest drawing handed over before `tick`: its hand-off has held or failed.
    pub(super) fn settled_before(&mut self, tick: u64) -> Option<Settled> {
        let first = (*self.handed.first()?)?;
        if first.tick >= tick {
            return None;
        }
        self.handed.rotate_left(1);
        if let Some(last) = self.handed.last_mut() {
            *last = None;
        }
        self.len = self.len.saturating_sub(1);
        Some(Settled { slot: first.slot, at: first.at, failed: first.failed })
    }
}

#[cfg(test)]
mod tests {
    use super::{DRAWINGS, Drawings, Settled};
    use crate::ids::SlotIdx;
    use crate::time::MonoTime;
    use crate::wire::types::ResultCode;

    #[test]
    fn drawings_settle_in_hand_off_order_with_their_failures() {
        let mut d = Drawings::default();
        for i in 0..4 {
            d.push(SlotIdx(i), u64::from(i / 2), MonoTime::from_ms(u64::from(i)));
        }
        assert!(d.fail(|s| s == SlotIdx(1), ResultCode::ExecutionFailed));
        assert!(!d.fail(|s| s == SlotIdx(9), ResultCode::ExecutionFailed));
        let settled = |slot, ms, failed| Some(Settled { slot: SlotIdx(slot), at: MonoTime::from_ms(ms), failed });
        assert_eq!(d.settled_before(1), settled(0, 0, None));
        assert_eq!(d.settled_before(1), settled(1, 1, Some(ResultCode::ExecutionFailed)));
        assert_eq!(d.settled_before(1), None, "handed over on tick 1");
        assert!(d.contains(SlotIdx(2)));
        assert_eq!(d.settled_before(2), settled(2, 2, None));
        assert_eq!(d.settled_before(2), settled(3, 3, None));
        assert!(d.is_empty());
        for i in 0..DRAWINGS {
            d.push(SlotIdx(u16::try_from(i).unwrap()), 0, MonoTime(0));
        }
        assert!(d.is_full());
    }
}
