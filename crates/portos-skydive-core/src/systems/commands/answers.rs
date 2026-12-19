//! Commands' books: the queue of live commands, the refusals owed, and the one place an answer is
//! sent, in the order the commands were decided (spec 5.4, I3).

use crate::bounded::{ArenaRead, BumpArena, Ring, SlotQueue};
use crate::effects::Outbox;
use crate::ids::{BatchSeq, IdStr, SlotIdx};
use crate::input::bus::{BatchReady, Outcome};
use crate::metrics::Histogram;
use crate::telemetry::CommandTrace;
use crate::telemetry::{self, ANSWER_EFFECTS, ANSWER_TEXT, CommandClock, CommandTimes, Decided};
use crate::telemetry::{Decode, WaitDurations};
use crate::time::{MonoTime, Now};
use crate::wire::types::{Command, HeldKeys, ResultCode, UpdateOp};

pub const SLOTS: usize = 128;
/// Command text (spec 5.4).
pub const ARENA: usize = 65_536;
/// Refused commands whose answers wait for room: one full batch (128) beyond a full queue. One more
/// closes the session with `CLIENT_OVERLOADED` (spec 5.4).
pub const REFUSED_CAP: usize = SLOTS;
/// The `client.error` message that follows a refusal.
pub const QUEUE_FULL: &str = "Client command queue is full.";

#[derive(Debug, Clone, Copy)]
pub(super) struct Cmd {
    pub id: IdStr,
    pub batch: BatchSeq,
    /// Its capture, when its batch arrived, and (set at dispatch) the stamp of what let it start.
    pub clock: CommandClock,
    /// An inspect or review that Inspect or Review will complete.
    pub waiting: bool,
    pub command: Command,
    pub staged: MonoTime,
    pub selected: Option<MonoTime>,
    pub waits_ns: WaitDurations,
    pub decision: Option<MonoTime>,
    pub ticks: u64,
    pub stale: bool,
}

impl Cmd {
    fn trace(&self, decided: MonoTime, review: bool, tick: u64) -> CommandTrace {
        CommandTrace {
            id: self.id,
            capture: self.clock.capture,
            kind: self.command.into(),
            forwarded: self.clock.ready,
            staged: self.staged,
            selected: self.selected,
            waits_ns: self.waits_ns,
            ticks_waited: if self.selected.is_some() { self.ticks } else { tick.saturating_sub(self.ticks) },
            decided: self.decision.unwrap_or(decided),
            stale: self.stale,
            review,
        }
    }
}

/// One answer owed.
struct Owed {
    id: IdStr,
    times: Option<CommandTimes>,
    decided: Decided,
    /// Where its latency is timed from; `None` for an answer that is not timed.
    timed_from: Option<MonoTime>,
    trace: CommandTrace,
}

/// Each command is decided once, then owed its answer, which `flush` sends when there is room.
#[derive(Default)]
pub(super) struct Answers {
    pub cmds: Box<SlotQueue<Cmd, Decided, SLOTS>>,
    pub refused: Box<Ring<CommandTrace, REFUSED_CAP>>,
    pub traces: Box<Ring<CommandTrace, { crate::effects::OUTBOX_CAP }>>,
    pub tick: u64,
    pub wait: super::wait::WaitClock,
    /// The text of the live commands, copied out of the decode arena.
    pub arena: Box<BumpArena<ARENA>>,
    latency: Histogram,
}

// The command book, text, and local observations have fixed capacity and are allocated at start.
const _: () = assert!(core::mem::size_of::<Answers>() <= 42 * 1024);

impl Answers {
    /// Batch arrival to the tick that answers it, for commands that ran. A refusal is not timed
    /// (it never ran), nor is a review's result, however it ends (continued, elapsed or cancelled:
    /// its length is the user's choice, spec 3.5).
    pub(super) const fn latency(&self) -> Histogram {
        self.latency
    }

    /// Answers are owed.
    pub(super) fn owes(&self) -> bool {
        self.cmds.owed() > 0 || !self.refused.is_empty()
    }

    /// The next answer owed: refusals first, then decided commands in the order they were decided.
    fn next(&mut self, now: Now) -> Option<Owed> {
        if let Some(trace) = self.refused.pop() {
            let decided = Decided { outcome: Outcome::failed(ResultCode::ExecutionFailed), end: now.mono, error: Some(QUEUE_FULL) };
            return Some(Owed { id: trace.id, times: None, decided, timed_from: None, trace });
        }
        let (c, decided) = self.cmds.pay()?;
        // A confirm that was shown waited on the user, whatever its outcome says (spec 3.5).
        let user_wait = decided.outcome.review.is_some() || (c.waiting && matches!(c.command, Command::Confirm { .. }));
        let timed_from = (!user_wait).then_some(c.clock.ready);
        Some(Owed {
            id: c.id,
            times: c.clock.ended(decided.end, c.command == Command::Inspect),
            decided,
            timed_from,
            trace: c.trace(decided.end, user_wait, self.tick),
        })
    }

    /// Sends owed answers while one more fits; the rest wait for the next tick, none is dropped (I3).
    pub(super) fn flush(&mut self, now: Now, held: HeldKeys, outbox: &mut Outbox) {
        while outbox.has_room(ANSWER_EFFECTS, ANSWER_TEXT) {
            let Some(o) = self.next(now) else { return };
            self.latency.record_since(o.timed_from, now.mono);
            if self.traces.is_full() {
                let _ = self.traces.pop();
            }
            let _ = self.traces.push(o.trace);
            // An error cannot happen with room checked; the outbox records the overflow.
            if telemetry::send_answer(now, o.id, held, o.times, o.decided, outbox).is_err() {
                return;
            }
        }
    }

    /// The one place a command ends: it is decided once and owed its answer, which `flush` sends in
    /// the order commands were decided (I3).
    pub(super) fn decide(&mut self, slot: SlotIdx, outcome: Outcome, end: MonoTime, error: Option<&'static str>) {
        self.cmds.settle(slot, Decided { outcome, end, error });
    }

    /// Ends the command at `slot` and every queued command of its batch `interrupted/user_input`.
    pub(super) fn interrupt_batch(&mut self, slot: SlotIdx, at: MonoTime) {
        let Some(batch) = self.cmds.get(slot).map(|c| c.batch) else { return };
        let d = Decided { outcome: Outcome::USER_INPUT, end: at, error: None };
        self.cmds.settle(slot, d);
        self.cmds.settle_queued_where(|c| c.batch == batch, d);
    }

    /// The command at `slot` waits for Inspect or Review to complete it.
    pub(super) fn wait_for(&mut self, slot: SlotIdx) {
        if let Some(c) = self.cmds.get_mut(slot) {
            c.waiting = true;
        }
    }

    /// Queues a batch's ready commands, copying them out of the decode arena. One that does not fit
    /// is refused: its answer waits in `refused` for room. `true` when even that has no room (the
    /// session closes `CLIENT_OVERLOADED`).
    pub(super) fn admit(&mut self, now: Now, b: BatchReady, wire: ArenaRead<'_>, observe: &mut impl FnMut(Decode) -> MonoTime) -> bool {
        if self.cmds.is_empty() {
            self.arena.reset();
        }
        let mut overloaded = false;
        for u in b.updates.iter_in(wire).filter(|u| u.op == UpdateOp::Ready) {
            let Some(command) = u.command else { continue };
            let (arena, clock) = (&mut self.arena, CommandClock::ready(u.capture, b.at, now));
            let c = Cmd {
                id: u.command_id,
                batch: b.seq,
                clock,
                waiting: false,
                command,
                staged: MonoTime(0),
                selected: None,
                waits_ns: WaitDurations::default(),
                decision: None,
                ticks: self.tick,
                stale: false,
            };
            let queued = command.copy_into(wire, arena).and_then(|command| self.cmds.push(Cmd { command, ..c }));
            let staged = observe(Decode::Admit { id: c.id, kind: command.into(), batch: b.seq, forwarded: b.at });
            if let Some(slot) = queued.ok().and_then(|slot| self.cmds.get_mut(slot)) {
                slot.staged = staged;
                slot.waits_ns = self.wait.totals(staged);
            } else {
                let c = Cmd { staged, ..c };
                overloaded |= self.refused.push(c.trace(staged, false, self.tick)).is_err();
            }
        }
        overloaded
    }

    /// The session is closing: everything live or owed is dropped unanswered (spec 6.5).
    pub(super) fn abandon(&mut self) {
        self.cmds.abandon_all();
        while self.refused.pop().is_some() {}
    }
}
