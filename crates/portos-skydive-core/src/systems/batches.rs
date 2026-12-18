//! Batches (C5): checks `computer.commands` sequence numbers and hands ready commands to Commands
//! (spec 5.3).

use crate::bounded::{ArenaRead, Ring};
use crate::check::Violation;
use crate::effects::Outbox;
use crate::ids::BatchSeq;
use crate::input::bus::{BATCH_READY_CAP, BatchReady, CloseLane, CloseReason};
use crate::input::views::Views;
use crate::input::{Overflow, OverflowSource};
use crate::time::{MonoTime, Now};
use crate::wire::types::{CommandBatch, UpdateOp};

/// What Batches owns in phase A: a batch and the stamp of the message that carried it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BatchInput {
    pub at: MonoTime,
    pub batch: CommandBatch,
}

/// The senders Batches may use, and this tick's decode arena (read only), which the batch's update
/// records live in.
pub struct BatchesPorts<'a> {
    pub batches: &'a mut Ring<BatchReady, BATCH_READY_CAP>,
    pub close: &'a mut CloseLane,
    pub outbox: &'a mut Outbox,
    pub wire: ArenaRead<'a>,
}

/// Batches receives nothing from other systems.
#[derive(Debug, Default)]
pub struct BatchesInbox;

pub struct Batches {
    next_seq: BatchSeq,
    /// `begin`, `delta`, `cancelled` and unknown updates: counted and dropped.
    previews: u32,
    /// `begin`s of `computer.text`: the model began typing (the reference's `beginsTyping`).
    typing_begins: u32,
}

// Spec 5.3: 8 B, plus the preview and typing counts.
const _: () = assert!(core::mem::size_of::<Batches>() <= 16);

impl Batches {
    #[must_use]
    pub const fn new() -> Self {
        Self { next_seq: BatchSeq(1), previews: 0, typing_begins: 0 }
    }

    /// A gap or a repeat closes the session `protocol_error`; a batch with no `ready` update is only
    /// counted.
    pub fn on_input(&mut self, _now: Now, input: BatchInput, ports: &mut BatchesPorts<'_>) {
        let BatchInput { at, batch } = input;
        if batch.batch_seq != self.next_seq {
            ports.close.push(CloseReason::ProtocolError);
            return;
        }
        self.next_seq = BatchSeq(self.next_seq.0.saturating_add(1));
        let mut ready = false;
        for u in batch.updates.iter_in(ports.wire) {
            if u.op == UpdateOp::Ready {
                ready = true;
            } else {
                self.previews = self.previews.saturating_add(1);
            }
            if u.begins_typing {
                self.typing_begins = self.typing_begins.saturating_add(1);
            }
        }
        if ready && ports.batches.push(BatchReady { seq: batch.batch_seq, at, updates: batch.updates }).is_err() {
            ports.close.push(CloseReason::ClientOverloaded(Overflow::full(OverflowSource::BatchReady, BATCH_READY_CAP)));
        }
    }

    pub const fn update(&mut self, _now: Now, _views: &Views<'_>, _inbox: BatchesInbox, _ports: &mut BatchesPorts<'_>) {}

    /// Preview updates counted so far.
    #[must_use]
    pub const fn previews(&self) -> u32 {
        self.previews
    }

    /// The typing signal: `begin` updates of `computer.text` seen so far.
    #[must_use]
    pub const fn typing_begins(&self) -> u32 {
        self.typing_begins
    }

    #[must_use]
    pub const fn deadline(&self) -> Option<MonoTime> {
        None
    }

    /// # Errors
    /// A [`Violation`] when the expected sequence number fell below 1.
    pub const fn check(&self) -> Result<(), Violation> {
        if self.next_seq.0 == 0 {
            return Err(Violation::new("batches", "seq-starts-at-one"));
        }
        Ok(())
    }
}

impl Default for Batches {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bounded::BumpArena;
    use crate::ids::IdStr;
    use crate::time::NtpMs;
    use crate::wire::types::{Command, CommandUpdate, UpdateList};

    struct Rig {
        b: Batches,
        lane: Ring<BatchReady, BATCH_READY_CAP>,
        close: CloseLane,
        out: Outbox,
        wire: Box<BumpArena<65_536>>,
    }

    const NOW: Now = Now { mono: MonoTime(0), ntp: NtpMs(0) };

    impl Rig {
        fn new() -> Self {
            Self { b: Batches::new(), lane: Ring::new(), close: CloseLane::new(), out: Outbox::new(), wire: Box::new(BumpArena::new()) }
        }
        /// A batch with `ops` updates (`ready` ones carry a sleep).
        fn batch(&mut self, seq: u64, ops: &[UpdateOp]) {
            let ups: Vec<CommandUpdate> = ops
                .iter()
                .map(|&op| CommandUpdate {
                    op,
                    command_id: IdStr::new("c").unwrap(),
                    capture: None,
                    command: (op == UpdateOp::Ready).then_some(Command::Sleep { ms: 1.0 }),
                    begins_typing: op == UpdateOp::Begin,
                })
                .collect();
            let batch = CommandBatch { batch_seq: BatchSeq(seq), updates: UpdateList::write(&mut self.wire, &ups).unwrap() };
            let mut p = BatchesPorts { batches: &mut self.lane, close: &mut self.close, outbox: &mut self.out, wire: self.wire.read() };
            self.b.on_input(NOW, BatchInput { at: MonoTime::from_ms(seq), batch }, &mut p);
            assert_eq!(self.b.check(), Ok(()));
        }
    }

    use UpdateOp::{Begin, Cancelled, Delta, Ready};

    #[test]
    fn ready_batches_go_to_commands_in_order_and_previews_are_counted() {
        let mut r = Rig::new();
        r.batch(1, &[Begin, Delta]);
        r.batch(2, &[Ready]);
        r.batch(3, &[Cancelled, Ready, Ready]);
        assert_eq!(r.b.previews(), 3);
        assert_eq!(r.b.typing_begins(), 1, "the begin raised the typing signal");
        let seqs: Vec<_> = core::iter::from_fn(|| r.lane.pop()).map(|b| (b.seq.0, b.at, b.updates.len())).collect();
        assert_eq!(seqs, [(2, MonoTime::from_ms(2), 1), (3, MonoTime::from_ms(3), 3)], "a preview-only batch is not handed on");
        assert!(r.close.is_empty());
    }

    #[test]
    fn a_gap_or_a_repeat_closes_with_protocol_error() {
        let mut r = Rig::new();
        r.batch(2, &[Ready]);
        assert_eq!(r.close.take(), Some(CloseReason::ProtocolError), "gap: the first batch is 1");
        let mut r = Rig::new();
        r.batch(1, &[Ready]);
        r.batch(1, &[Ready]);
        assert_eq!(r.close.take(), Some(CloseReason::ProtocolError), "repeat");
        assert_eq!(r.lane.len(), 1);
    }

    #[test]
    fn a_full_lane_closes_with_client_overloaded() {
        let mut r = Rig::new();
        for seq in 1..=9 {
            r.batch(seq, &[Ready]);
        }
        assert_eq!(r.close.take(), Some(CloseReason::ClientOverloaded(Overflow::full(OverflowSource::BatchReady, BATCH_READY_CAP))));
    }
}
