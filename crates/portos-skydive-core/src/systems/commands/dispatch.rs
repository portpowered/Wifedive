//! Selects ready commands and measures scheduler waits.

use super::{Cmd, Commands, CommandsPorts, FAILED, InFlight};
use crate::fresh::fresh;
use crate::ids::SlotIdx;
use crate::input::{bus::Outcome, views::Views};
use crate::telemetry::{ANSWER_EFFECTS, ANSWER_TEXT, COMMAND_TEXT_MAX, Decode, WaitReason as Wait};
use crate::time::{MonoTime, Now, TICK_NS};
use crate::wire::types::{Command, ResultCode};

// Selection copies one bounded command record before mutating its slot.
const _: () = assert!(core::mem::size_of::<Cmd>() <= 384);

impl Commands {
    /// Starts queued commands while nothing is in flight or owed (spec 5.4 rules 1-10). It stops for
    /// the tick when one more command's answer might not fit in the outbox (I3).
    pub(super) fn dispatch(
        &mut self,
        now: Now,
        views: &Views<'_>,
        ports: &mut CommandsPorts<'_>,
        observe: &mut impl FnMut(Decode) -> MonoTime,
    ) {
        self.retry_at = None;
        loop {
            let Some((slot, &c)) = self.book.cmds.front() else {
                self.book.wait.set(observe(Decode::Stamp), None);
                return;
            };
            if self.hung_up {
                self.book.wait.set(observe(Decode::Stamp), None);
                return;
            }
            let (fresh, desktop) = (fresh(&views.context.ctx, c.clock.capture), c.command.needs_desktop());
            if let Some(wait) = self.blocked(&c, fresh) {
                self.book.wait.set(observe(Decode::Stamp), Some(wait));
                return;
            }
            let text = Some(c.command.text_len()).filter(|n| *n <= COMMAND_TEXT_MAX);
            // A new batch can start with an operation invisible to the executor (e.g. sleep).
            // Preserve dispatch order even if multiple batches arrived while a key was in flight.
            let cancel =
                self.query_batch.is_some_and(|seq| seq != c.batch) && !matches!(c.command, Command::Text { .. } | Command::Press { .. });
            if !ports.outbox.has_room(ANSWER_EFFECTS.saturating_add(usize::from(cancel)), ANSWER_TEXT.saturating_add(text.unwrap_or(0))) {
                self.retry_at = Some(now.mono.saturating_add_ns(TICK_NS));
                self.book.wait.set(observe(Decode::Stamp), Some(Wait::Outbox));
                return;
            }
            if fresh
                && desktop
                && !views.guard.any()
                && let Some(resume) = views.guard.resume_at.filter(|r| *r > now.mono)
            {
                self.last_end = self.last_end.max(resume);
                self.book.wait.set(observe(Decode::Stamp), Some(Wait::Quiet));
                return;
            }
            if cancel {
                self.query_batch = None;
                let _ = ports.outbox.push(crate::effects::Effect::CancelSpotlight);
            }
            if matches!(c.command, Command::Hotkey { .. } | Command::Press { .. })
                || (self.query_batch.is_some() && matches!(c.command, Command::Text { .. }))
            {
                self.query_batch = Some(c.batch);
            }
            self.select(slot, &c, fresh, observe);
            self.run_selected(now, views, ports, slot, &c, fresh);
            if self.in_flight == InFlight::Idle
                && !self.drawing.contains(slot)
                && let Some(cmd) = self.book.cmds.get_mut(slot)
                && !cmd.waiting
            {
                cmd.decision = Some(observe(Decode::Stamp));
            }
            self.book.flush(now, self.held, ports.outbox);
        }
    }

    fn select(&mut self, slot: SlotIdx, c: &Cmd, fresh: bool, observe: &mut impl FnMut(Decode) -> MonoTime) {
        let ticks_waited = self.book.tick.saturating_sub(c.ticks);
        let selected = observe(Decode::Selected { id: c.id, forwarded: c.clock.ready, ticks_waited });
        self.book.wait.set(selected, None);
        let totals = self.book.wait.totals(selected);
        let _ = self.book.cmds.pop();
        let start = c.clock.ready.max(self.last_end);
        if let Some(s) = self.book.cmds.get_mut(slot) {
            s.clock.start = start;
            s.selected = Some(selected);
            for (previous, total) in s.waits_ns.iter_mut().zip(totals) {
                *previous = total.saturating_sub(*previous);
            }
            s.ticks = ticks_waited;
            s.stale = !fresh;
        }
    }

    /// What `c` (`fresh` or not) waits for. A drawing the overlay will present goes to it on the
    /// tick it arrives, beside drawings not yet presented; anything else waits for them all, so
    /// answers keep command order (O4).
    fn blocked(&self, c: &Cmd, fresh: bool) -> Option<Wait> {
        match self.in_flight {
            InFlight::Executing(_) => Some(Wait::InFlight),
            InFlight::Sleeping(..) => Some(Wait::Sleep),
            InFlight::Idle if !self.drawing.is_empty() && (self.drawing.is_full() || !self.draws(c, fresh)) => Some(Wait::InFlight),
            InFlight::Idle if self.book.owes() => Some(Wait::Outbox),
            InFlight::Idle => None,
        }
    }

    /// Whether `c` will be handed to the overlay and answered when it is presented.
    fn draws(&self, c: &Cmd, fresh: bool) -> bool {
        self.overlay_ack && fresh && c.command.is_annotation() && c.command.text_len() <= COMMAND_TEXT_MAX
    }

    fn run_selected(&mut self, now: Now, views: &Views<'_>, ports: &mut CommandsPorts<'_>, slot: SlotIdx, c: &Cmd, fresh: bool) {
        let desktop = c.command.needs_desktop();
        // Stale and user-input come first: a command that would not run anyway is answered as
        // such, whatever its size. A malformed or unknown command is never stale: it is
        // `failed/invalid_command` whatever its capture (spec 5.4 rule 1, review 32 ruling).
        let malformed = matches!(c.command, Command::Invalid { .. } | Command::Unknown { .. });
        if !fresh && !malformed {
            // Held input is released even when the stop or hangup is skipped (I9); a skipped
            // hangup does not close.
            if matches!(c.command, Command::Stop | Command::Hangup) {
                self.release_all(ports.outbox);
            }
            self.book.decide(slot, Outcome::STALE, now.mono, None);
        } else if desktop && views.guard.any() {
            self.book.decide(slot, Outcome::USER_INPUT, now.mono, None);
        } else if c.command.text_len() > COMMAND_TEXT_MAX {
            // It could never be copied out with its answer; a full outbox failed it before.
            self.book.decide(slot, Outcome::failed(ResultCode::ExecutionFailed), now.mono, Some(FAILED));
        } else if desktop || self.draws(c, fresh) {
            self.execute(now, slot, c, views, ports);
        } else {
            self.start(now, slot, c.clock.ready.max(self.last_end), c, views.context.epoch, ports);
        }
    }
}
