//! Invariant checks and the schedule's deadline.

use super::{Schedule, SystemId};
use crate::check::Violation;
use crate::time::{MonoTime, TICK_NS};

impl Schedule {
    pub(super) fn check_system(&mut self, id: SystemId) {
        let r = match id {
            SystemId::Context => self.context.check(),
            SystemId::Guard => self.guard.check(),
            SystemId::Batches => self.batches.check(),
            SystemId::Commands => self.commands.check(),
            SystemId::Inspect => self.inspect.check(),
            SystemId::Review => self.review.check(),
            SystemId::Memory => self.memory.check(),
            SystemId::History => self.history.check(),
            SystemId::Safety => self.safety.check(),
            SystemId::Tools => self.tools.check(),
            SystemId::TextInput => self.text_input.check(),
            SystemId::Lifecycle => self.lifecycle.check(),
        };
        if let Err(v) = r {
            self.record(v);
        }
    }

    pub(super) const fn record(&mut self, v: Violation) {
        if self.violation.is_none() {
            self.violation = Some(v);
        }
    }

    /// The first violation any check recorded, then every system's own check.
    ///
    /// # Errors
    /// The first [`Violation`] found.
    pub fn check(&self) -> Result<(), Violation> {
        if let Some(v) = self.violation {
            return Err(v);
        }
        // Debug builds: something read an arena through a reference from an earlier tick.
        if self.wire_arena.stale() > 0 || self.outbox.arena().stale() > 0 {
            return Err(Violation::new("schedule", "arena-refs-live-one-tick"));
        }
        self.context.check()?;
        self.guard.check()?;
        self.batches.check()?;
        self.commands.check()?;
        self.inspect.check()?;
        self.review.check()?;
        self.memory.check()?;
        self.history.check()?;
        self.safety.check()?;
        self.tools.check()?;
        self.text_input.check()?;
        self.lifecycle.check()
    }

    /// The earliest moment a tick has work without new input: a system deadline, a buffered input
    /// stamped later, or lane work owed to the next tick.
    #[must_use]
    pub fn deadline(&self) -> Option<MonoTime> {
        let systems = [
            self.context.deadline(),
            self.guard.deadline(),
            self.batches.deadline(),
            self.commands.deadline(),
            self.inspect.deadline(),
            self.review.deadline(),
            self.memory.deadline(),
            self.history.deadline(),
            self.safety.deadline(),
            self.tools.deadline(),
            self.text_input.deadline(),
            self.lifecycle.deadline(),
        ];
        let last = self.last_now.map(|n| n.mono);
        let next = last.map(|l| l.saturating_add_ns(TICK_NS));
        let owed = (!self.next_tick.staged.is_empty() || self.overloaded.is_some() || self.invalid_body).then_some(next).flatten();
        let buffered = (0..self.inputs.len())
            .filter_map(|i| self.inputs.get(i))
            .filter_map(|i| if last.is_some_and(|l| i.stamp <= l) { next } else { Some(i.stamp) })
            .min();
        let due = systems.into_iter().flatten().chain(owed).chain(buffered).min();
        // A deadline at or before the last tick would spin the driver: owed work waits a tick.
        debug_assert!(due.zip(last).is_none_or(|(d, l)| d > l), "deadline {due:?} is not after the last tick {last:?}");
        due
    }
}
