//! The input buffer, the forward lanes and the next-tick lane, with their capacities.

use crate::bounded::{Full, Ring};
use crate::check::Violation;
use crate::input::Input;
use crate::input::bus::{
    ARM_INSPECT_CAP, ARM_REVIEW_CAP, ArmInspect, ArmReview, BATCH_READY_CAP, BatchReady, COMPLETED_CAP, CancelReviewLane, CloseLane,
    Completed, InterruptLane,
};

/// Inputs drained from the channels and not yet applied: late or future stamps.
pub const INPUT_CAP: usize = 512;

/// Bytes the codec may use per tick for decoded text, points and command records. Reset at the start
/// of every tick; running out closes the session with `CLIENT_OVERLOADED`.
pub const WIRE_ARENA: usize = 65_536;

/// Bytes of raw data-channel text held until it is applied: the inbound byte buffer, allocated once,
/// sized for one largest event plus one in flight (spec 3.4; a larger one is over the reference's
/// event cap and is rejected unheld, `InputKind::DcOversized`). The codec reads each text in place.
///
/// Filling it is not a reason to close: it is back-pressure. When a text does not fit (in bytes,
/// or because all `INPUT_CAP` handles are in use),
/// [`Schedule::receive_text`] refuses it with [`TextRefused::NotNow`] and takes nothing, and the
/// driver leaves that message, and every data-channel message after it, in the transport ring, in
/// order, to offer again at a later tick with the same stamp and seq. The ring's own bound (512
/// messages; past it the transport reports `TransportLost`, spec 7) is what ends a hold that never
/// drains. Held texts drain as they are applied, at the next tick: any message (at most 64 KiB)
/// fits an empty hold.
///
/// After a refusal the driver offers no more text until it has called `tick`: every later offer
/// in the same drain is refused too (so order holds), and debug builds record it as the violation
/// `receive-text-stops-after-refusal`.
pub const HOLD_BYTES: usize = 131_072;

// One largest event plus one in flight (spec 3.4).
const _: () = assert!(HOLD_BYTES >= 2 * crate::wire::EVENT_MAX);

/// Room for an encoded `session.close` (it references no arena text), so it is never lost to a
/// full outbox text arena.
pub(super) const CLOSE_TEXT: usize = 128;

/// Why [`Schedule::receive_text`] did not take a text. See [`HOLD_BYTES`] for the rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextRefused {
    /// The holding buffer has no room now. Leave the message, and every data-channel message after
    /// it, in the transport ring and offer it again at a later tick. Nothing is counted as lost.
    NotNow,
    /// Larger than the whole holding buffer, so it could never be taken: user text over
    /// [`HOLD_BYTES`]. Never for a data-channel text, which is `DcOversized` over 65,536 bytes.
    TooLarge,
}

/// A fixed buffer of inputs; entries `0..len` are filled. Allocated once, never grows.
pub struct InputBuf<const N: usize> {
    pub(super) items: Box<[Option<Input>]>,
    pub(super) len: usize,
}

impl<const N: usize> InputBuf<N> {
    #[must_use]
    pub fn new() -> Self {
        Self { items: vec![None; N].into_boxed_slice(), len: 0 }
    }

    /// # Errors
    /// [`Full`] when `N` inputs are buffered.
    pub fn push(&mut self, i: Input) -> Result<(), Full> {
        let slot = self.items.get_mut(self.len).ok_or(Full)?;
        *slot = Some(i);
        self.len = self.len.saturating_add(1);
        Ok(())
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(super) fn filled(&mut self) -> &mut [Option<Input>] {
        self.items.get_mut(..self.len).unwrap_or_default()
    }

    /// By (stamp, source, seq); taken entries (`None`) last.
    pub(super) fn sort(&mut self) {
        self.filled().sort_unstable_by_key(|i| i.as_ref().map_or((true, None), |i| (false, Some(i.key()))));
    }

    pub(super) fn get(&self, i: usize) -> Option<&Input> {
        self.items.get(i)?.as_ref()
    }

    pub(super) fn take(&mut self, i: usize) -> Option<Input> {
        self.items.get_mut(i)?.take()
    }

    /// Moves the remaining entries to the front, keeping their order.
    pub(super) fn compact(&mut self) {
        let mut w = 0usize;
        for r in 0..self.len {
            let v = self.take(r);
            if let Some(v) = v {
                if let Some(slot) = self.items.get_mut(w) {
                    *slot = Some(v);
                }
                w = w.saturating_add(1);
            }
        }
        self.len = w;
    }
}

impl<const N: usize> Default for InputBuf<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// The forward lanes (spec 4.2). Each must be empty when phase B ends.
#[derive(Default)]
pub struct Bus {
    pub interrupts: InterruptLane,
    pub batches: Ring<BatchReady, BATCH_READY_CAP>,
    pub arm_inspect: Ring<ArmInspect, ARM_INSPECT_CAP>,
    pub arm_review: Ring<ArmReview, ARM_REVIEW_CAP>,
    pub cancel_review: CancelReviewLane,
    pub close: CloseLane,
}

impl Bus {
    /// The first lane that still holds a message, as a violation.
    pub(super) fn check_empty(&self) -> Result<(), Violation> {
        let lanes = [
            (self.interrupts.is_empty(), "interrupt-lane-empty-after-phase-b"),
            (self.batches.is_empty(), "batch-ready-lane-empty-after-phase-b"),
            (self.arm_inspect.is_empty(), "arm-inspect-lane-empty-after-phase-b"),
            (self.arm_review.is_empty(), "arm-review-lane-empty-after-phase-b"),
            (self.cancel_review.is_empty(), "cancel-review-lane-empty-after-phase-b"),
            (self.close.is_empty(), "close-lane-empty-after-phase-b"),
        ];
        match lanes.iter().find(|(empty, _)| !empty) {
            Some((_, what)) => Err(Violation::new("schedule", what)),
            None => Ok(()),
        }
    }
}

/// The next-tick lane: `Completed` from Inspect and Review back to Commands (spec 4.2). Sent in one
/// tick, delivered at the end of the next tick's phase A.
#[derive(Default)]
pub struct NextTick {
    pub(super) staged: Ring<Completed, COMPLETED_CAP>,
    pub(super) delivered: Ring<Completed, COMPLETED_CAP>,
}

impl NextTick {
    pub(super) fn deliver(&mut self) {
        while let Some(c) = self.staged.pop() {
            // Cannot fill: at most one inspect and one review are open (spec 4.2).
            let _ = self.delivered.push(c);
        }
    }
}
