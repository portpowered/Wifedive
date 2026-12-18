//! A FIFO of slab-held items that counts how each one ends (I3: everything admitted ends exactly
//! once, as ended or abandoned), and settles them in the order they were decided.

use super::{Full, Ring, Slab};
use crate::ids::SlotIdx;

/// At most `N` live items. An item is queued until [`SlotQueue::pop`] takes it off the front (it
/// stays live, addressed by its slot). [`SlotQueue::settle`] decides a live item once, with a `D`:
/// it joins the owed list, and [`SlotQueue::pay`] ends the oldest owed item. A second decision is
/// ignored. [`SlotQueue::abandon_all`] drops everything live.
pub struct SlotQueue<T, D, const N: usize> {
    slots: Slab<T, N>,
    decided: [Option<D>; N],
    queue: Ring<SlotIdx, N>,
    /// Decided, not yet ended, in the order they were decided.
    owed: Ring<SlotIdx, N>,
    admitted: u32,
    ended: u32,
    abandoned: u32,
    /// An `end` found nothing at its slot, or a slot was owed twice.
    broken: bool,
}

impl<T, D, const N: usize> Default for SlotQueue<T, D, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, D, const N: usize> SlotQueue<T, D, N> {
    #[must_use]
    pub fn new() -> Self {
        let decided = core::array::from_fn(|_| None);
        Self { slots: Slab::new(), decided, queue: Ring::new(), owed: Ring::new(), admitted: 0, ended: 0, abandoned: 0, broken: false }
    }

    /// Admits `v` at the back.
    ///
    /// # Errors
    /// [`Full`] when `N` items are live; `v` is not admitted.
    pub fn push(&mut self, v: T) -> Result<SlotIdx, Full> {
        let slot = self.slots.insert(v)?;
        // The ring holds `N` like the slab, so this push only fails if the slab did.
        if self.queue.push(slot).is_err() {
            let _ = self.slots.remove(slot);
            return Err(Full);
        }
        self.admitted = self.admitted.saturating_add(1);
        Ok(slot)
    }

    /// The front slot and its item.
    #[must_use]
    pub fn front(&self) -> Option<(SlotIdx, &T)> {
        let slot = *self.queue.peek()?;
        self.slots.get(slot).map(|v| (slot, v))
    }

    /// Takes the front slot off the queue; its item stays live.
    pub fn pop(&mut self) -> Option<SlotIdx> {
        self.queue.pop()
    }

    #[must_use]
    pub fn get(&self, slot: SlotIdx) -> Option<&T> {
        self.slots.get(slot)
    }

    pub fn get_mut(&mut self, slot: SlotIdx) -> Option<&mut T> {
        self.slots.get_mut(slot)
    }

    /// Decides the live item at `slot` with `d`, once: it is owed and waits for
    /// [`SlotQueue::pay`]. The caller settles a slot after taking it off the queue.
    pub fn settle(&mut self, slot: SlotIdx, d: D) {
        let Some(decided) = self.decided.get_mut(usize::from(slot.0)) else { return };
        if self.slots.get(slot).is_none() {
            self.broken = true;
        } else if decided.is_none() {
            *decided = Some(d);
            // The ring holds `N` like the slab, and a slot is owed once.
            if self.owed.push(slot).is_err() {
                self.broken = true;
            }
        }
    }

    /// Takes every queued item `pred` picks off the queue, in queue order, and decides it with `d`;
    /// the rest keep their order.
    pub fn settle_queued_where(&mut self, pred: impl Fn(&T) -> bool, d: D)
    where
        D: Copy,
    {
        for _ in 0..self.queue.len() {
            let Some(slot) = self.queue.pop() else { break };
            if self.slots.get(slot).is_some_and(&pred) {
                self.settle(slot, d);
            } else {
                let _ = self.queue.push(slot);
            }
        }
    }

    /// Ends the oldest owed item and hands it back with its decision.
    pub fn pay(&mut self) -> Option<(T, D)> {
        let slot = self.owed.pop()?;
        let d = self.decided.get_mut(usize::from(slot.0)).and_then(Option::take);
        let v = self.slots.remove(slot).zip(d);
        match v {
            Some(_) => self.ended = self.ended.saturating_add(1),
            None => self.broken = true,
        }
        v
    }

    /// Items decided and not yet paid.
    #[must_use]
    pub const fn owed(&self) -> usize {
        self.owed.len()
    }

    /// Drops every live item unanswered: queued, taken, waiting or owed.
    pub fn abandon_all(&mut self) {
        while self.queue.pop().is_some() {}
        while self.owed.pop().is_some() {}
        self.decided.iter_mut().for_each(|d| *d = None);
        for i in (0..N).filter_map(|i| u16::try_from(i).ok()) {
            if self.slots.remove(SlotIdx(i)).is_some() {
                self.abandoned = self.abandoned.saturating_add(1);
            }
        }
    }

    /// Live items, queued or taken.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.slots.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    #[must_use]
    pub const fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Whether every admitted item is live, ended or abandoned, and none ended or was owed twice
    /// (I3).
    #[must_use]
    pub fn consistent(&self) -> bool {
        let live = u32::try_from(self.slots.len()).unwrap_or(u32::MAX);
        !self.broken && self.admitted == self.ended.saturating_add(self.abandoned).saturating_add(live)
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    #[test]
    fn items_are_paid_in_the_order_they_were_decided_and_counted_once() {
        let mut q: SlotQueue<u8, char, 4> = SlotQueue::new();
        for v in 1..=4 {
            q.push(v).unwrap();
        }
        assert_eq!(q.push(5), Err(Full));
        let first = q.pop().unwrap();
        assert_eq!(q.get(first), Some(&1));
        q.settle_queued_where(|v| v % 2 == 0, 'e');
        q.settle(first, 'f');
        q.settle(first, 'x');
        assert_eq!((q.front().map(|(_, v)| *v), q.queued(), q.owed(), q.len()), (Some(3), 1, 3, 4), "decided once");
        assert_eq!([q.pay(), q.pay(), q.pay(), q.pay()], [Some((2, 'e')), Some((4, 'e')), Some((1, 'f')), None]);
        assert!(q.consistent());
        q.abandon_all();
        assert!(q.is_empty() && q.consistent());
        q.settle(first, 'f');
        assert!(!q.consistent(), "owing a slot that is not live is caught");
    }
}
