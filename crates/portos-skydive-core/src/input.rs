//! Inputs to the loop (spec 2.3, 3.2), the lane messages between systems (spec 4.2) and the views
//! (spec 4.4).

use crate::bounded::TextRef;
use crate::ids::{Epoch, FrameSeq};
use crate::ids::{IdStr, Revision};
pub use crate::overflow::{Overflow, OverflowSource};
use crate::time::{MonoTime, NtpMs};
use crate::wire::types::{HeldKeys, RejectReason, Rejected, ResultCode, ResultStatus, TextSource, UpdateHeader};

/// The thread that produced an input, as a fixed rank (spec 3.2). Inputs with the same stamp are
/// ordered by this rank, then by `seq`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    Transport = 0,
    Job = 1,
    Capture = 2,
    Hooks = 3,
    Executor = 4,
    Store = 5,
    Ui = 6,
}

impl Source {
    /// Every source, in rank order.
    pub const ALL: [Self; 7] = [Self::Transport, Self::Job, Self::Capture, Self::Hooks, Self::Executor, Self::Store, Self::Ui];

    #[must_use]
    pub const fn rank(self) -> u8 {
        self as u8
    }
}

/// One input to the loop, stamped by the thread that produced it with `ClockMap` at receipt.
/// `seq` counts per source.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Input {
    pub stamp: MonoTime,
    /// Transport receipt for diagnostics only.
    pub received: Option<MonoTime>,
    pub source: Source,
    pub seq: u32,
    pub kind: InputKind,
}

impl Input {
    /// An input whose source is the one `kind` comes from.
    #[must_use]
    pub const fn new(stamp: MonoTime, seq: u32, kind: InputKind) -> Self {
        Self { stamp, received: None, source: kind.source(), seq, kind }
    }

    /// The sort key of phase A: (stamp, source, seq).
    #[must_use]
    pub const fn key(&self) -> InputKey {
        InputKey { stamp: self.stamp, source: self.source, seq: self.seq }
    }
}

/// (stamp, source, seq): the order inputs are applied in, the same live and in a replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InputKey {
    pub stamp: MonoTime,
    pub source: Source,
    pub seq: u32,
}

/// Everything the loop can receive. Each kind has one owner (spec 2.3, `schedule::owner`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputKind {
    // Transport.
    /// The data channel opened.
    DcOpen,
    /// The data channel's send buffer (spec 5.8, 7): `free` bytes of room, net of every frame the
    /// transport has taken from the loop and not yet queued on the channel; `taken` counts the
    /// `WireHistory` frames it has taken this session (wrapping). Sent whenever the buffered amount
    /// falls below the low-water mark, and at least once after each drain while frames are pending.
    DcBuffered {
        free: u32,
        taken: u32,
    },
    TransportLost,
    TransportOverflow(Overflow),
    /// A data-channel text message, held raw by `Schedule::receive_text` and decoded when it is
    /// applied, into that tick's decode arena.
    DcText(TextRef),
    /// A data-channel message the codec refused at dispatch (a `DcText` that did not decode).
    DcRejected(Rejected),
    /// A data-channel text over the reference's 65,536-byte cap, rejected by
    /// `Schedule::receive_text` without holding it (spec 3.2): Lifecycle closes `protocol_error`
    /// as for `Rejected { Oversized }`.
    DcOversized,
    /// A chunk of a chunked `memory.update` that the driver decoded off the loop, before it reached
    /// the transport ring (spec 7): the decoded chunk's fields, its bytes already in job slot
    /// `slot`. The loop never holds its text. Memory answers it with exactly one of `ChunkPut` (of
    /// `JobRef::Slot`) or `ChunkRelease`, so the slot always goes back.
    ChunkReady(ChunkReady),
    InspectSent(InspectSent),
    // Job.
    /// The job joined every chunk of a chunked `memory.update` (answering the last
    /// `Effect::ChunkPut`) and decoded the header of the update they make.
    Assembled(Assembled),
    // Capture.
    CaptureMark(CaptureMark),
    DisplayEpoch(DisplayEpoch),
    // Hooks.
    Physical(PhysicalInput),
    /// Plain Tab with the generation painted when it was pressed (spec 6.4).
    ReviewContinue(u64),
    // Executor.
    ExecReport(ExecReport),
    /// Presentation finished on the overlay thread: the time a drawing became visible, or why it
    /// could not. Measured only; the drawing was answered when it was handed over (spec 5.4 rule 3).
    OverlayReport(ExecReport),
    /// The loop could not hand a drawing to the overlay (its queue full, or no overlay): the drawing
    /// ends failed. The executor's held keys are unaffected.
    OverlayRefused(ExecReport),
    /// The driver could not hand an effect to a ring that must never fill (spec 7): the store's
    /// or the job's, or it refused more commands in one tick than the driver can answer. Its
    /// source is that ring's; Lifecycle closes `CLIENT_OVERLOADED`.
    RingFull(FullRing, crate::overflow::Overflow),
    /// A mandatory effect could not be sent to its lane for a reason other than capacity.
    LaneFailed(FullRing),
    // Store.
    /// The put of this revision is durable (I6). Puts are answered in the order they were sent.
    StoreCommitted(Revision),
    StoreFailed,
    HistoryFrames(FrameRange),
    /// One legacy event, charged by its encoded length including the JSON envelope.
    HistoryJson {
        index: u32,
        bytes: u32,
    },
    HistoryRefused,
    // UI.
    UserText(UserText),
    UserStop,
    /// The user hung up the call.
    Hangup,
}

impl InputKind {
    /// The thread this kind comes from.
    #[must_use]
    pub const fn source(&self) -> Source {
        match self {
            Self::DcOpen
            | Self::DcBuffered { .. }
            | Self::TransportLost
            | Self::TransportOverflow(_)
            | Self::DcText(_)
            | Self::DcRejected(_)
            | Self::DcOversized
            | Self::ChunkReady(_)
            | Self::InspectSent(_) => Source::Transport,
            Self::Assembled(_) => Source::Job,
            Self::CaptureMark(_) | Self::DisplayEpoch(_) => Source::Capture,
            Self::Physical(_) | Self::ReviewContinue(_) => Source::Hooks,
            Self::ExecReport(_) | Self::OverlayReport(_) | Self::OverlayRefused(_) => Source::Executor,
            Self::StoreCommitted(_)
            | Self::StoreFailed
            | Self::HistoryFrames(_)
            | Self::HistoryJson { .. }
            | Self::HistoryRefused
            | Self::RingFull(FullRing::Store, _)
            | Self::LaneFailed(FullRing::Store) => Source::Store,
            Self::RingFull(FullRing::Job, _) | Self::LaneFailed(FullRing::Job) => Source::Job,
            Self::RingFull(FullRing::Executor, _) | Self::LaneFailed(FullRing::Executor) => Source::Executor,
            Self::RingFull(FullRing::Hooks, _) | Self::LaneFailed(FullRing::Hooks) => Source::Hooks,
            Self::RingFull(FullRing::Capture, _) | Self::LaneFailed(FullRing::Capture) => Source::Capture,
            Self::UserText(_) | Self::UserStop | Self::Hangup => Source::Ui,
        }
    }
}

/// A driver ring that must never fill (spec 7), reported full with [`InputKind::RingFull`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullRing {
    Hooks,
    Capture,
    Store,
    Job,
    /// More `Execute` refusals in one tick than the driver can answer with `Failed` reports.
    Executor,
}

/// Why an input reached Lifecycle as a rejection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    /// Not routable before `session.created` (the reference executed it; we do not). Counted.
    PreHandshake,
    /// The codec refused a data-channel message.
    Codec(RejectReason),
}

/// The transport accepted the still (spec 3.3): the answer to `Effect::InspectCapture`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InspectSent {
    /// Session-local serial echoed from the accepted picture, independent of command timestamps.
    pub request: u64,
    /// The still's own STIME, not the context picture the command was based on.
    pub capture: NtpMs,
    /// When the transport accepted the IDR. The settle time counts from here.
    pub at: MonoTime,
}

/// The executor's report on the command in flight (the answer to `Effect::Execute`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecReport {
    /// The command id from `Execute`; a report for a command no longer in flight only updates
    /// `held`.
    pub id: IdStr,
    /// `Succeeded`, `Failed` or `Interrupted` (the executor saw real input and let go, spec 7).
    pub status: ResultStatus,
    /// For `Failed`: the code to report; `None` means `execution_failed`.
    pub code: Option<ResultCode>,
    /// Keys the executor still holds, in press order (spec F7).
    pub held: HeldKeys,
    /// When the command finished, on the executor's monotonic clock.
    pub at: MonoTime,
}

/// History frames the store framed into its pool for one `Snapshot`: pool indices
/// `first..first + count`, in (page, chunk) order. Each range starts where the previous one ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameRange {
    pub first: u32,
    pub count: u32,
}

/// A `memory.update` chunk the driver decoded before the loop; it comes from the transport, in
/// wire order. The fields are those `wire::decode_text` gives the chunk;
/// `len` is the number of bytes decoded into job slot `slot` (1..=32,768).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkReady {
    pub update_id: IdStr,
    pub index: u32,
    pub count: u32,
    pub len: u32,
    pub slot: u32,
}

/// The job's answer for chunk assembly `assembly`: the assembled update's header, or why the bytes
/// are not an update object (`wire::decode_update_header`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Assembled {
    pub assembly: u32,
    pub header: Result<UpdateHeader, Rejected>,
}

/// Text the user typed or spoke. The text is held raw by `Schedule::receive_user_text` until it is
/// applied, then copied into that tick's outbox arena for `input.text.append` (spec 5.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserText {
    pub text: TextRef,
    pub source: TextSource,
}

/// A capture mark: one frame left the capture path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureMark {
    pub seq: FrameSeq,
    pub ntp: NtpMs,
    pub mono: MonoTime,
    pub epoch: Epoch,
    pub inspect: bool,
}

/// The display epoch changed (resolution, scale, position or grant).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayEpoch(pub Epoch);

/// The three input scopes the guard watches, by the class of the physical event (the reference,
/// 2026-12-16; spec 5.2). Each is pending on its own and has its own NACK scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    /// Mouse movement only (no button held).
    Pointer,
    /// Key down, key up and modifier (flags) changes.
    Keyboard,
    /// Mouse button down and up (left, right, middle and other buttons), drags (movement with a
    /// button held), the scroll wheel and gestures.
    All,
}

impl Scope {
    /// Every scope, in NACK order.
    pub const ALL: [Self; 3] = [Self::Pointer, Self::Keyboard, Self::All];

    /// The word used in the NACK text.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Pointer => "pointer",
            Self::Keyboard => "keyboard",
            Self::All => "all",
        }
    }

    /// Its position in [`Self::ALL`].
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// What a real input did. `Down` and `Up` are key and button edges: they decide whether the user
/// still holds something down (spec 5.2). Keys are `Keyboard` edges; mouse buttons are `All` edges,
/// and an `All` `Down` is a click (the click quiet period).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PhysicalKind {
    /// Anything that is not an edge: movement, a drag step, the wheel, a gesture. A modifier key is
    /// not motion: on Windows it is a `Keyboard` `Down` and `Up` like any key.
    Motion,
    Down,
    Up,
}

/// A real (non-injected) input the user made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysicalInput {
    pub scope: Scope,
    pub kind: PhysicalKind,
    pub at: MonoTime,
}

/// A bounded ring of capture marks, structure of arrays. The oldest mark is overwritten when full.
pub struct MarkRing<const N: usize> {
    ntp: [NtpMs; N],
    mono: [MonoTime; N],
    seq: [FrameSeq; N],
    epoch: [Epoch; N],
    head: usize,
    len: usize,
}

impl<const N: usize> MarkRing<N> {
    #[must_use]
    pub const fn new() -> Self {
        Self { ntp: [NtpMs(0); N], mono: [MonoTime(0); N], seq: [FrameSeq(0); N], epoch: [Epoch(0); N], head: 0, len: 0 }
    }

    fn wrap(i: usize) -> usize {
        i.checked_rem(N).unwrap_or(0)
    }

    /// Append; once `N` marks are held the oldest is dropped.
    pub fn push(&mut self, m: CaptureMark) {
        let at = if self.len < N {
            let at = Self::wrap(self.head.wrapping_add(self.len));
            self.len = self.len.saturating_add(1);
            at
        } else {
            let at = self.head;
            self.head = Self::wrap(self.head.wrapping_add(1));
            at
        };
        if let (Some(a), Some(b), Some(c), Some(d)) =
            (self.ntp.get_mut(at), self.mono.get_mut(at), self.seq.get_mut(at), self.epoch.get_mut(at))
        {
            *a = m.ntp;
            *b = m.mono;
            *c = m.seq;
            *d = m.epoch;
        }
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The `i`-th mark, oldest first. `inspect` is not stored and reads as false.
    #[must_use]
    pub fn get(&self, i: usize) -> Option<CaptureMark> {
        if i >= self.len {
            return None;
        }
        let at = Self::wrap(self.head.wrapping_add(i));
        Some(CaptureMark {
            seq: *self.seq.get(at)?,
            ntp: *self.ntp.get(at)?,
            mono: *self.mono.get(at)?,
            epoch: *self.epoch.get(at)?,
            inspect: false,
        })
    }

    /// Oldest first.
    pub fn iter(&self) -> impl Iterator<Item = CaptureMark> + '_ {
        (0..self.len).filter_map(move |i| self.get(i))
    }

    #[must_use]
    pub fn newest(&self) -> Option<CaptureMark> {
        self.get(self.len.checked_sub(1)?)
    }
}

impl<const N: usize> Default for MarkRing<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Lane messages between systems (spec 4.2).
pub mod bus {
    use super::{PhysicalInput, Scope};
    use crate::bounded::{ArenaRef, Ring};
    use crate::ids::{BatchSeq, IdStr, SlotIdx};
    use crate::time::{MonoTime, NtpMs, ms_f64_to_ns};
    use crate::wire::types::{Point, ResultCode, ResultStatus, ReviewOutcome, UpdateList};

    /// `Interrupt` capacity (coalesced per scope).
    pub const INTERRUPT_CAP: usize = 3;
    /// `BatchReady` capacity; full sends `Close(ClientOverloaded)`.
    pub const BATCH_READY_CAP: usize = 8;
    /// `ArmInspect` capacity; the extra ones end `skipped/inspection_pending`.
    pub const ARM_INSPECT_CAP: usize = 4;
    /// `ArmReview` capacity; the older one ends `interrupted/review_cancelled`.
    pub const ARM_REVIEW_CAP: usize = 2;
    /// `CancelReview` capacity (coalesced).
    pub const CANCEL_REVIEW_CAP: usize = 1;
    /// `Completed` capacity on the next-tick lane.
    pub const COMPLETED_CAP: usize = 8;
    /// `Close` capacity (coalesced: the first reason wins).
    pub const CLOSE_CAP: usize = 4;

    /// Guard to Commands, forward lane, capacity 2.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Interrupt {
        pub scope: Scope,
        pub at: MonoTime,
    }

    impl From<PhysicalInput> for Interrupt {
        fn from(p: PhysicalInput) -> Self {
            Self { scope: p.scope, at: p.at }
        }
    }

    /// The `Interrupt` queue. A full queue coalesces: one slot per scope, keeping the earliest `at`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct InterruptLane {
        slots: [Option<Interrupt>; INTERRUPT_CAP],
    }

    impl InterruptLane {
        #[must_use]
        pub const fn new() -> Self {
            Self { slots: [None; INTERRUPT_CAP] }
        }

        pub fn push(&mut self, i: Interrupt) {
            let Some(slot) = self.slots.get_mut(i.scope.index()) else { return };
            match slot {
                Some(old) if old.at <= i.at => {}
                _ => *slot = Some(i),
            }
        }

        /// Pointer first, then keyboard, then all.
        pub fn pop(&mut self) -> Option<Interrupt> {
            self.slots.iter_mut().find_map(Option::take)
        }

        #[must_use]
        pub fn is_empty(&self) -> bool {
            self.slots.iter().all(Option::is_none)
        }
    }

    /// Batches to Commands, forward lane: a checked batch's update records, in this tick's decode
    /// arena (Commands copies what it keeps before the tick ends).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct BatchReady {
        pub seq: BatchSeq,
        /// The batch's input stamp: when its commands became ready.
        pub at: MonoTime,
        pub updates: UpdateList,
    }

    /// Commands to Inspect, forward lane.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct ArmInspect {
        pub command: IdStr,
        pub id: SlotIdx,
        pub t: NtpMs,
        /// When its batch arrived.
        pub ready: MonoTime,
        pub deadline: MonoTime,
    }

    /// An inspect fails this long after its batch arrived (spec 6.3).
    pub const INSPECT_TIMEOUT_NS: u64 = skydive_protocol::webrtc::TIMING_INSPECT_TIMEOUT_MS * crate::time::NS_PER_MS;
    /// The longest, and the default, review countdown (spec 6.4).
    pub const REVIEW_MAX_MS: f64 = 10_000.0;

    impl ArmInspect {
        /// Inspect command `id`, captured at `t`, whose batch arrived at `ready`.
        #[must_use]
        pub const fn new(id: SlotIdx, command: IdStr, t: NtpMs, ready: MonoTime) -> Self {
            Self { id, command, t, ready, deadline: ready.saturating_add_ns(INSPECT_TIMEOUT_NS) }
        }
    }

    /// Commands to Review, forward lane. The action text stays in Commands' arena.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct ArmReview {
        pub id: SlotIdx,
        pub until: MonoTime,
        pub at: Option<Point>,
        pub action: Option<ArenaRef>,
    }

    impl ArmReview {
        /// Review command `id`, started at `start`, counting down `ms` (default and at most 10 s).
        #[must_use]
        pub fn new(id: SlotIdx, start: MonoTime, ms: Option<f64>, at: Option<Point>, action: Option<ArenaRef>) -> Self {
            Self { id, until: start.saturating_add_ns(ms_f64_to_ns(ms.unwrap_or(REVIEW_MAX_MS).min(REVIEW_MAX_MS))), at, action }
        }
    }

    /// Queues `a` on the review lane. When the lane is full its oldest arm makes room and is
    /// returned: a newer confirm replaced that review before it was shown, so it ends
    /// [`Outcome::REVIEW_CANCELLED`].
    pub fn arm_review(lane: &mut Ring<ArmReview, ARM_REVIEW_CAP>, a: ArmReview) -> Option<ArmReview> {
        let old = if lane.is_full() { lane.pop() } else { None };
        let _ = lane.push(a);
        old
    }

    /// The outcome Inspect or Review reports for a command.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Outcome {
        pub status: ResultStatus,
        pub code: Option<ResultCode>,
        pub review: Option<ReviewOutcome>,
    }

    impl Outcome {
        pub const SUCCEEDED: Self = Self { status: ResultStatus::Succeeded, code: None, review: None };
        pub const USER_INPUT: Self = Self::not_ok(ResultStatus::Interrupted, ResultCode::UserInput);
        pub const STALE: Self = Self::not_ok(ResultStatus::Skipped, ResultCode::StaleContext);
        pub const INSPECTION_PENDING: Self = Self::not_ok(ResultStatus::Skipped, ResultCode::InspectionPending);
        /// A review ended by `confirm.cancel` or replaced by a newer confirm (spec 6.4, the
        /// reference's answer to O-S3): no output.
        pub const REVIEW_CANCELLED: Self = Self::not_ok(ResultStatus::Interrupted, ResultCode::ReviewCancelled);

        #[must_use]
        pub const fn failed(code: ResultCode) -> Self {
            Self::not_ok(ResultStatus::Failed, code)
        }

        /// Any status other than `succeeded`, with its code.
        #[must_use]
        pub const fn not_ok(status: ResultStatus, code: ResultCode) -> Self {
            Self { status, code: Some(code), review: None }
        }

        /// A review that ended `elapsed` or `continued`: the command succeeded.
        #[must_use]
        pub const fn reviewed(review: ReviewOutcome) -> Self {
            Self { review: Some(review), ..Self::SUCCEEDED }
        }
    }

    /// Inspect or Review to Commands, next-tick lane, capacity 8.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Completed {
        pub id: SlotIdx,
        pub outcome: Outcome,
    }

    /// Why the session closes. Sent on the `Close` lane, kept by Lifecycle, shown to the UI.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum CloseReason {
        UserStop,
        Hangup,
        /// `protocol_error`: a protocol rule broke (batch gap, unknown event type, session mismatch).
        ProtocolError,
        /// `CLIENT_OVERLOADED`: a bounded queue that should never fill did.
        ClientOverloaded(crate::overflow::Overflow),
        /// `SKYDIVE_STORE_UNREADABLE`.
        StoreUnreadable,
        /// `SKYDIVE_CONNECTION_LOST`: the transport went away.
        ConnectionLost,
        TransportOverflow(crate::overflow::Overflow),
        /// `SKYDIVE_CONNECTION_LOST` because a handshake deadline passed; the stage says which
        /// (spec 6.1, F14), so status and the problem report can tell them apart.
        HandshakeTimeout(HandshakeStage),
        /// The server closed the session, with its reason when it gave one.
        Server(Option<IdStr>),
    }

    impl CloseReason {
        #[must_use]
        pub const fn overflow(self) -> Option<crate::overflow::Overflow> {
            if let Self::ClientOverloaded(overflow) | Self::TransportOverflow(overflow) = self { Some(overflow) } else { None }
        }
    }

    /// The handshake stage whose deadline passed (spec 6.1, F14).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum HandshakeStage {
        /// The answer to the data channel opening (8 s). The transport's matching error is
        /// `STAGE_TIMEOUT` with `data.stage` `DC open`.
        DataChannel,
        /// The data channel opening to `session.created` (1.553 s). The transport's matching error
        /// is `STAGE_TIMEOUT` with `data.stage` `session.created`.
        SessionCreated,
    }

    impl HandshakeStage {
        /// The close-reason stage label.
        #[must_use]
        pub const fn label(self) -> &'static str {
            match self {
                Self::DataChannel => "DATA_CHANNEL_TIMEOUT",
                Self::SessionCreated => "SESSION_CREATED_TIMEOUT",
            }
        }

        /// What the reference says when this stage runs out, where it says something (F14).
        #[must_use]
        pub const fn detail(self) -> Option<&'static str> {
            match self {
                Self::DataChannel => None,
                Self::SessionCreated => Some("Timed out waiting for Skydive session.created."),
            }
        }
    }

    /// Any system to Lifecycle, forward lane, capacity 4: coalesced, the first reason wins.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct CloseLane {
        first: Option<CloseReason>,
    }

    impl CloseLane {
        #[must_use]
        pub const fn new() -> Self {
            Self { first: None }
        }

        /// Keeps the first reason; later ones are dropped.
        pub fn push(&mut self, reason: CloseReason) {
            if self.first.is_none() {
                self.first = Some(reason);
            }
        }

        pub const fn take(&mut self) -> Option<CloseReason> {
            self.first.take()
        }

        #[must_use]
        pub const fn is_empty(&self) -> bool {
            self.first.is_none()
        }
    }

    /// `CancelReview`, forward lane, capacity 1: coalesced to a flag.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct CancelReviewLane {
        set: bool,
    }

    impl CancelReviewLane {
        pub const fn push(&mut self) {
            self.set = true;
        }

        pub const fn take(&mut self) -> bool {
            core::mem::replace(&mut self.set, false)
        }

        #[must_use]
        pub const fn is_empty(&self) -> bool {
            !self.set
        }
    }
}

/// Views published after `update` (spec 4.4). A system later in `ORDER` reads the current tick's
/// view, an earlier one the previous tick's.
pub mod views;

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod tests {
    use super::bus::{Interrupt, InterruptLane};
    use super::*;

    fn mark(n: u64) -> CaptureMark {
        CaptureMark { seq: FrameSeq(n), ntp: NtpMs(n), mono: MonoTime(n), epoch: Epoch(1), inspect: false }
    }

    #[test]
    fn mark_ring_wraps_and_keeps_newest() {
        let mut r = MarkRing::<4>::new();
        for n in 1..=6 {
            r.push(mark(n));
        }
        assert_eq!(r.len(), 4);
        assert_eq!(r.iter().map(|m| m.seq.0).collect::<Vec<_>>(), [3, 4, 5, 6]);
        assert_eq!(r.newest().map(|m| m.seq.0), Some(6));
        assert_eq!(r.get(4), None);
    }

    #[test]
    fn interrupt_lane_coalesces_to_earliest_per_scope() {
        let mut l = InterruptLane::new();
        l.push(Interrupt { scope: Scope::Pointer, at: MonoTime(9) });
        l.push(Interrupt { scope: Scope::Pointer, at: MonoTime(5) });
        l.push(Interrupt { scope: Scope::Pointer, at: MonoTime(7) });
        l.push(Interrupt { scope: Scope::Keyboard, at: MonoTime(1) });
        assert_eq!(l.pop(), Some(Interrupt { scope: Scope::Pointer, at: MonoTime(5) }));
        assert_eq!(l.pop(), Some(Interrupt { scope: Scope::Keyboard, at: MonoTime(1) }));
        assert!(l.is_empty());
    }
}
