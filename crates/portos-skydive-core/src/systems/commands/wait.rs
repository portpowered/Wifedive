//! Cumulative scheduler wait time. A command snapshots the totals at admission and selection.

use crate::telemetry::{WaitDurations, WaitReason};
use crate::time::MonoTime;

#[derive(Default)]
pub(super) struct WaitClock {
    totals: WaitDurations,
    active: Option<(MonoTime, WaitReason)>,
}

const _: () = assert!(core::mem::size_of::<WaitClock>() <= 64);

impl WaitClock {
    pub(super) fn totals(&self, now: MonoTime) -> WaitDurations {
        let mut totals = self.totals;
        if let Some((from, reason)) = self.active
            && let Some(total) = totals.get_mut(reason as usize)
        {
            *total = total.saturating_add(now.saturating_since(from));
        }
        totals
    }

    pub(super) fn set(&mut self, now: MonoTime, reason: Option<WaitReason>) {
        self.totals = self.totals(now);
        self.active = reason.map(|reason| (now, reason));
    }
}
