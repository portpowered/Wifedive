//! Commands (C6 with C9): queues ready commands, dispatches them one at a time, and ends every one of
//! them exactly once with a result and, on success, its telemetry (spec 5.4, 6.5).

use crate::bounded::{ArenaRead, Full, Ring};
use crate::check::Violation;
use crate::effects::{Effect, Outbox};
use crate::ids::SlotIdx;
use crate::input::ExecReport;
use crate::input::bus::{
    ARM_INSPECT_CAP, ARM_REVIEW_CAP, ArmInspect, ArmReview, BATCH_READY_CAP, BatchReady, COMPLETED_CAP, CancelReviewLane, CloseLane,
    CloseReason, Completed, InterruptLane, Outcome, arm_review,
};
use crate::input::views::{CommandsView, Phase, PhaseView, Views};
use crate::input::{Overflow, OverflowSource};
use crate::telemetry::{CommandTrace, Decode};
use crate::time::{MonoTime, Now, TICK_NS, ms_f64_to_ns};
use crate::wire::types::{Command, HeldKeys, ResultCode, ResultStatus};

pub const INVALID: &str = "Invalid Skydive command.";
pub const FAILED: &str = "Command failed.";

mod answers;
mod dispatch;
mod drawing;
mod wait;
pub use self::answers::{ARENA, QUEUE_FULL, REFUSED_CAP, SLOTS};
use self::answers::{Answers, Cmd};
pub use self::drawing::DRAWINGS;
use self::drawing::Drawings;

/// The senders Commands may use.
pub struct CommandsPorts<'a> {
    pub arm_inspect: &'a mut Ring<ArmInspect, ARM_INSPECT_CAP>,
    pub arm_review: &'a mut Ring<ArmReview, ARM_REVIEW_CAP>,
    pub cancel_review: &'a mut CancelReviewLane,
    pub close: &'a mut CloseLane,
    pub outbox: &'a mut Outbox,
}

/// What Commands receives: interrupts and batches on the forward lane, completions on the next-tick
/// lane, and this tick's decode arena, which the batches' update records live in.
pub struct CommandsInbox<'a> {
    pub interrupts: &'a mut InterruptLane,
    pub batches: &'a mut Ring<BatchReady, BATCH_READY_CAP>,
    pub completed: &'a mut Ring<Completed, COMPLETED_CAP>,
    pub wire: ArenaRead<'a>,
}

/// The command executing, or sleeping until a time. Drawings handed to the overlay are kept apart
/// ([`Drawings`]): they need not end before the next drawing starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum InFlight {
    #[default]
    Idle,
    Executing(SlotIdx),
    Sleeping(SlotIdx, MonoTime),
}

/// Each command is decided once, then owed its answer, which goes out when there is room.
#[derive(Default)]
pub struct Commands {
    book: Answers,
    in_flight: InFlight,
    /// Annotations handed to the overlay and not yet answered, in command order.
    drawing: Drawings,
    held: HeldKeys,
    /// When the last command that occupied `in_flight` ended: the next one starts from here.
    last_end: MonoTime,
    /// A hangup succeeded: nothing after it starts; the close abandons the rest next tick.
    hung_up: bool,
    /// The close was seen: held input was released once.
    closed: bool,
    /// The next tick, while answers are owed or dispatch waits for room.
    retry_at: Option<MonoTime>,
    /// The live driver acknowledges presentation; recorded replays use the original effect timing.
    overlay_ack: bool,
    /// Last batch containing a possible query starter or continuation. The
    /// executor alone knows the key translation and whether a query is active.
    query_batch: Option<crate::ids::BatchSeq>,
}

// Spec 5.4: about 40 KiB plus the 64 KiB arena (boxed).
const _: () = assert!(core::mem::size_of::<Commands>() <= 44 * 1024);

impl Commands {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn require_overlay_ack(&mut self) {
        self.overlay_ack = true;
    }

    /// A report ends the command in flight; the executor's reports also update the held keys. While
    /// `Closing` (`phase`, as phase A has it now) it does only that: no result is sent (spec 6.5).
    /// A drawing succeeds when it is handed to the overlay, as in the reference; only a refused
    /// hand-off (`overlay`) fails it. Its presentation is measured, not awaited (spec 5.4 rule 3).
    pub fn on_input(&mut self, now: Now, r: ExecReport, overlay: bool, phase: PhaseView, ports: &mut CommandsPorts<'_>) {
        if !overlay {
            self.held = r.held;
        }
        if matches!(phase.phase, Phase::Closing | Phase::Closed) {
            return;
        }
        if overlay {
            // A refused hand-off is reported on the next tick, before the drawing is answered, and
            // is answered in command order with the drawings beside it.
            let code = r.code.unwrap_or(ResultCode::ExecutionFailed);
            self.drawing.fail(|slot| self.book.cmds.get(slot).is_some_and(|c| c.id == r.id), code);
            return;
        }
        let InFlight::Executing(slot) = self.in_flight else { return };
        if self.book.cmds.get(slot).is_none_or(|c| c.id != r.id) {
            return; // a late report for a command already ended
        }
        self.in_flight = InFlight::Idle;
        self.last_end = r.at;
        let code = r.code.unwrap_or(ResultCode::ExecutionFailed);
        // A point outside the picture is invalid, like any invalid command (spec 5.4 rule 10).
        let error = if code == ResultCode::InvalidCommand { INVALID } else { FAILED };
        match r.status {
            ResultStatus::Interrupted => self.book.interrupt_batch(slot, r.at),
            ResultStatus::Failed => self.book.decide(slot, Outcome::failed(code), now.mono, Some(error)),
            // A skip is never a client error: the reference sends none (golden 158, live server).
            ResultStatus::Skipped => self.book.decide(slot, Outcome::not_ok(r.status, code), now.mono, None),
            ResultStatus::Succeeded => self.book.decide(slot, Outcome::SUCCEEDED, r.at, None),
        }
        self.book.flush(now, self.held, ports.outbox);
    }

    pub fn update(
        &mut self,
        now: Now,
        views: &Views<'_>,
        inbox: CommandsInbox<'_>,
        ports: &mut CommandsPorts<'_>,
        observe: &mut impl FnMut(Decode) -> MonoTime,
    ) {
        if matches!(views.phase.phase, Phase::Closing | Phase::Closed) {
            return self.close(inbox, ports.outbox);
        }
        self.book.tick = self.book.tick.saturating_add(1);
        while let Some(i) = inbox.interrupts.pop() {
            if let InFlight::Executing(slot) | InFlight::Sleeping(slot, _) = self.in_flight {
                self.in_flight = InFlight::Idle;
                self.last_end = i.at.max(self.last_end);
                self.book.interrupt_batch(slot, now.mono);
            }
        }
        while let Some(c) = inbox.completed.pop() {
            if self.book.cmds.get(c.id).is_some_and(|c| c.waiting) {
                if let Some(cmd) = self.book.cmds.get_mut(c.id) {
                    cmd.decision = Some(observe(Decode::Stamp));
                }
                self.book.decide(c.id, c.outcome, now.mono, None);
            }
        }
        while let Some(b) = inbox.batches.pop() {
            self.book.flush(now, self.held, ports.outbox); // refusals still owed go first, room allowing
            if self.book.admit(now, b, inbox.wire, observe) {
                ports.close.push(CloseReason::ClientOverloaded(Overflow::full(OverflowSource::CommandRefusals, answers::REFUSED_CAP)));
            }
        }
        // A drawing handed over on an earlier tick and not refused since has succeeded.
        while let Some(d) = self.drawing.settled_before(self.book.tick) {
            self.last_end = self.last_end.max(d.at);
            match d.failed {
                None => self.book.decide(d.slot, Outcome::SUCCEEDED, d.at, None),
                Some(code) => {
                    let error = if code == ResultCode::InvalidCommand { INVALID } else { FAILED };
                    self.book.decide(d.slot, Outcome::failed(code), now.mono, Some(error));
                }
            }
        }
        self.wake(now, observe);
        self.book.flush(now, self.held, ports.outbox);
        self.dispatch(now, views, ports, observe);
        let behind = self.book.owes();
        self.retry_at = self.retry_at.or_else(|| behind.then(|| now.mono.saturating_add_ns(TICK_NS)));
    }

    /// Hands a command to its I/O edge, its text copied into the outbox arena.
    fn execute(&mut self, now: Now, slot: SlotIdx, c: &Cmd, views: &Views<'_>, ports: &mut CommandsPorts<'_>) {
        let epoch = views.context.epoch;
        let cmd = ports.outbox.copy_command(c.command, self.book.arena.read());
        match cmd.and_then(|cmd| ports.outbox.push(Effect::Execute { id: c.id, cmd, epoch })) {
            Ok(()) if c.command.is_annotation() => self.drawing.push(slot, self.book.tick, now.mono),
            Ok(()) => self.in_flight = InFlight::Executing(slot),
            Err(Full) => self.book.decide(slot, Outcome::failed(ResultCode::ExecutionFailed), now.mono, Some(FAILED)),
        }
    }

    /// Starts a command the core runs itself (spec 5.4 rules 3-10).
    fn start(&mut self, now: Now, slot: SlotIdx, start: MonoTime, c: &Cmd, epoch: crate::ids::Epoch, ports: &mut CommandsPorts<'_>) {
        match c.command {
            Command::Ink(_) | Command::Angle { .. } => {
                let _ = ports
                    .outbox
                    .copy_command(c.command, self.book.arena.read())
                    .and_then(|cmd| ports.outbox.push(Effect::Draw(cmd, epoch)));
                self.book.decide(slot, Outcome::SUCCEEDED, now.mono, None);
            }
            Command::Sleep { ms } => self.sleep(now, slot, start.saturating_add_ns(ms_f64_to_ns(ms))),
            // The model clock is the observation clock: `MonoTime` seconds (spec 5.4).
            Command::Wait { timestamp } => self.sleep(now, slot, MonoTime::from_secs_f64(timestamp).max(start)),
            Command::Inspect => self.arm_inspect(now, slot, c, ports),
            Command::Confirm { at, ms, action } => {
                let action = action.and_then(|a| ports.outbox.alloc(self.book.arena.get(a)).ok());
                if let Some(old) = arm_review(ports.arm_review, ArmReview::new(slot, start, ms, at, action)) {
                    self.book.decide(old.id, Outcome::REVIEW_CANCELLED, now.mono, None);
                }
                self.book.wait_for(slot);
            }
            Command::ConfirmCancel => {
                while let Some(a) = ports.arm_review.pop() {
                    self.book.decide(a.id, Outcome::REVIEW_CANCELLED, now.mono, None);
                }
                ports.cancel_review.push();
                self.book.decide(slot, Outcome::SUCCEEDED, now.mono, None);
            }
            Command::AnnotationsClear => {
                let _ = ports.outbox.push(Effect::ClearAnnotations);
                self.book.decide(slot, Outcome::SUCCEEDED, now.mono, None);
            }
            Command::Task { .. } => self.book.decide(slot, Outcome::SUCCEEDED, now.mono, None),
            Command::Stop | Command::Hangup => {
                self.release_all(ports.outbox);
                self.book.decide(slot, Outcome::SUCCEEDED, now.mono, None);
                if c.command == Command::Hangup {
                    self.hung_up = true;
                    ports.close.push(CloseReason::Hangup);
                }
            }
            // Desktop commands went to `execute`; canvas commands are not advertised (spec 5.4).
            Command::Move { .. }
            | Command::Click { .. }
            | Command::Drag { .. }
            | Command::Press { .. }
            | Command::Hold { .. }
            | Command::Release
            | Command::Text { .. }
            | Command::Hotkey { .. }
            | Command::Scroll { .. }
            | Command::Draw { .. }
            | Command::CanvasList
            | Command::Unknown { .. }
            | Command::Invalid { .. } => self.book.decide(slot, Outcome::failed(ResultCode::InvalidCommand), now.mono, Some(INVALID)),
        }
    }

    /// Sleeps until `until`; one already past ends now, its end stamped `until` (spec C9).
    fn sleep(&mut self, now: Now, slot: SlotIdx, until: MonoTime) {
        self.in_flight = InFlight::Sleeping(slot, until);
        self.wake(now, &mut |_| now.mono);
    }

    fn wake(&mut self, now: Now, observe: &mut impl FnMut(Decode) -> MonoTime) {
        if let InFlight::Sleeping(slot, until) = self.in_flight
            && until <= now.mono
        {
            self.in_flight = InFlight::Idle;
            self.last_end = until;
            if let Some(cmd) = self.book.cmds.get_mut(slot) {
                cmd.decision = Some(observe(Decode::Stamp));
            }
            self.book.decide(slot, Outcome::SUCCEEDED, until, None);
        }
    }

    fn arm_inspect(&mut self, now: Now, slot: SlotIdx, c: &Cmd, ports: &mut CommandsPorts<'_>) {
        let Some(t) = c.clock.capture else { return };
        if ports.arm_inspect.push(ArmInspect::new(slot, c.id, t, c.clock.ready)).is_err() {
            return self.book.decide(slot, Outcome::INSPECTION_PENDING, now.mono, None);
        }
        self.book.wait_for(slot);
    }

    /// Releases everything locally (I9): the executor lets go of every held key and button.
    fn release_all(&mut self, outbox: &mut Outbox) {
        if outbox.push(Effect::ReleaseAll).is_ok() {
            self.held = HeldKeys::new();
        }
    }

    /// The session is closing: held input is released once (I9) and everything still open, queued,
    /// in flight, waiting or owed, is dropped unanswered (spec 6.5).
    fn close(&mut self, inbox: CommandsInbox<'_>, outbox: &mut Outbox) {
        while inbox.interrupts.pop().is_some() || inbox.completed.pop().is_some() || inbox.batches.pop().is_some() {}
        if !self.closed && (!self.held.is_empty() || matches!(self.in_flight, InFlight::Executing(_))) {
            self.release_all(outbox);
        }
        self.closed = true;
        (self.retry_at, self.in_flight) = (None, InFlight::Idle);
        self.drawing = Drawings::default();
        self.book.abandon();
    }

    pub(crate) fn take_trace(&mut self) -> Option<CommandTrace> {
        self.book.traces.pop()
    }

    /// Batch arrival to the tick that answered it, for commands that ran (spec 3.5).
    #[must_use]
    pub const fn latency(&self) -> crate::metrics::Histogram {
        self.book.latency()
    }

    #[must_use]
    pub fn view(&self) -> CommandsView {
        let open_commands = u8::try_from(self.book.cmds.len()).unwrap_or(u8::MAX);
        let busy = self.in_flight != InFlight::Idle || !self.drawing.is_empty() || self.book.cmds.queued() > 0 || self.book.cmds.owed() > 0;
        CommandsView { held_modifiers: self.held, busy, open_commands }
    }

    /// The sleep's end, or the next tick when answers are owed or dispatch waits for room; never a
    /// past time, which would spin the driver.
    #[must_use]
    pub fn deadline(&self) -> Option<MonoTime> {
        let sleep = if let InFlight::Sleeping(_, until) = self.in_flight { Some(until) } else { None };
        sleep.into_iter().chain(self.retry_at).min()
    }

    /// # Errors
    /// A [`Violation`] when a command ended twice, or the counts of commands admitted, ended,
    /// dropped and live disagree (I3).
    pub fn check(&self) -> Result<(), Violation> {
        if self.book.cmds.consistent() { Ok(()) } else { Err(Violation::new("commands", "each-command-ends-once")) }
    }
}
