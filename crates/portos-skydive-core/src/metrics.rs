//! Metrics (spec 3.5): fixed-size counters and histograms the driver reads as one snapshot.
//!
//! Two kinds of fact, and the rule for each:
//!
//! - What goes out is counted in phase C, once the close rule (I1) has let it through: command
//!   results, NACKs, `memory.updated` and history frames mean "sent". What phase C drops is counted
//!   apart (`dropped_after_close`, `encode_dropped`), so sent plus dropped is what was queued.
//! - A system counts what only it can see: Guard its interrupts, Memory and Commands and Inspect
//!   their latencies. A latency is timed to the tick that queued the answer, which is the tick that
//!   sends it; an answer phase C then drops is in the histogram but not in the sent count, and the
//!   dropped counters say how many. `command_latency` covers commands that ran: a refusal (it never
//!   ran) and a review's result (its length is the user's choice) are not timed.
//!
//! Inputs are counted when the schedule applies them, after the close filter; rejections when
//! they are refused. `Schedule::metrics` gathers it all into [`Metrics`]. Nothing here holds
//! content, ids, tokens or account or session ids: only counts and durations. Every operation
//! saturates, indexes with `get`, and never allocates.

use crate::input::bus::CloseReason;
use crate::input::{Rejection, Source};
use crate::time::{MonoTime, NS_PER_MS};
use crate::wire::types::{Out, RejectReason, ResultCode, ResultStatus};

/// Histogram buckets: one per edge and the last for everything above the final edge.
pub const BUCKETS: usize = 13;
/// Upper edges, inclusive, in milliseconds. Bucket `i` counts durations up to `EDGES_MS[i]` (and
/// above the edge before it); the last bucket is everything longer.
pub const EDGES_MS: [u64; BUCKETS - 1] = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1_000, 2_000, 5_000];

pub const SOURCES: usize = 7;
pub const REJECTIONS: usize = 11;
pub const CLOSES: usize = 8;
pub const STATUSES: usize = 4;
/// "No code" and the eight result codes.
pub const CODES: usize = 9;

pub const SOURCE_NAMES: [&str; SOURCES] = ["transport", "job", "capture", "hooks", "executor", "store", "ui"];
/// In the order of `rejection_index`.
pub const REJECTION_NAMES: [&str; REJECTIONS] = [
    "pre_handshake",
    "invalid_json",
    "unknown_type",
    "unknown_op",
    "missing_field",
    "bad_field",
    "id_too_long",
    "arena_full",
    "oversized",
    "bad_batch",
    "bad_event",
];
/// In the order of `close_index`.
pub const CLOSE_NAMES: [&str; CLOSES] =
    ["user_stop", "hangup", "protocol_error", "client_overloaded", "store_unreadable", "connection_lost", "handshake_timeout", "server"];

/// Durations in fixed buckets ([`EDGES_MS`]) and their sum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Histogram {
    pub buckets: [u32; BUCKETS],
    pub sum_ns: u64,
}

impl Histogram {
    pub const EMPTY: Self = Self { buckets: [0; BUCKETS], sum_ns: 0 };

    pub fn record_ns(&mut self, ns: u64) {
        let i = EDGES_MS.iter().position(|e| ns <= e.saturating_mul(NS_PER_MS)).unwrap_or(BUCKETS - 1);
        if let Some(b) = self.buckets.get_mut(i) {
            *b = b.saturating_add(1);
        }
        self.sum_ns = self.sum_ns.saturating_add(ns);
    }

    /// The time from `from`, when there is one, to `to`.
    pub fn record_since(&mut self, from: Option<MonoTime>, to: MonoTime) {
        if let Some(from) = from {
            self.record_ns(to.saturating_since(from));
        }
    }

    /// Durations recorded.
    #[must_use]
    pub fn count(&self) -> u64 {
        self.buckets.iter().fold(0, |n, b| n.saturating_add(u64::from(*b)))
    }
}

/// Command results by status and code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResultCounts {
    counts: [[u32; CODES]; STATUSES],
}

const fn status_index(s: ResultStatus) -> usize {
    match s {
        ResultStatus::Succeeded => 0,
        ResultStatus::Failed => 1,
        ResultStatus::Skipped => 2,
        ResultStatus::Interrupted => 3,
    }
}

const fn code_index(c: Option<ResultCode>) -> usize {
    match c {
        None => 0,
        Some(ResultCode::StaleContext) => 1,
        Some(ResultCode::UserInput) => 2,
        Some(ResultCode::InvalidCommand) => 3,
        Some(ResultCode::ExecutionFailed) => 4,
        Some(ResultCode::InspectionTimeout) => 5,
        Some(ResultCode::InspectionPending) => 6,
        Some(ResultCode::ReviewCancelled) => 7,
        Some(ResultCode::NoMoreDetail) => 8,
    }
}

impl ResultCounts {
    pub fn record(&mut self, status: ResultStatus, code: Option<ResultCode>) {
        if let Some(n) = self.counts.get_mut(status_index(status)).and_then(|row| row.get_mut(code_index(code))) {
            *n = n.saturating_add(1);
        }
    }

    /// Results with this status and code (`None`: the result carried no code).
    #[must_use]
    pub fn get(&self, status: ResultStatus, code: Option<ResultCode>) -> u32 {
        self.counts.get(status_index(status)).and_then(|row| row.get(code_index(code))).copied().unwrap_or(0)
    }

    /// Results with this status, whatever the code.
    #[must_use]
    pub fn by_status(&self, status: ResultStatus) -> u64 {
        self.counts.get(status_index(status)).map_or(0, |row| row.iter().fold(0, |n, c| n.saturating_add(u64::from(*c))))
    }

    /// Every result.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.counts.iter().flatten().fold(0, |n, c| n.saturating_add(u64::from(*c)))
    }
}

/// What Guard counts: interrupts raised for real user input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GuardMetrics {
    pub interrupts: u32,
}

/// What the schedule tallies itself: inputs as it applies them, rejections, and the messages phase C
/// lets out (a message the close rule drops is not sent, so it is not counted here: I1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tally {
    pub inputs: [u32; SOURCES],
    pub rejections: [u32; REJECTIONS],
    pub overruns: u32,
    /// Ticks that started more than a tick after the deadline the schedule had asked for.
    pub late_ticks: u32,
    pub lateness: Histogram,
    pub results: ResultCounts,
    pub nacks: u32,
    pub memory_acks: u32,
    pub history_frames: u32,
}

const fn rejection_index(r: Rejection) -> usize {
    match r {
        Rejection::PreHandshake => 0,
        Rejection::Codec(RejectReason::InvalidJson) => 1,
        Rejection::Codec(RejectReason::UnknownType) => 2,
        Rejection::Codec(RejectReason::UnknownOp) => 3,
        Rejection::Codec(RejectReason::MissingField(_)) => 4,
        Rejection::Codec(RejectReason::BadField(_)) => 5,
        Rejection::Codec(RejectReason::IdTooLong) => 6,
        Rejection::Codec(RejectReason::ArenaFull) => 7,
        Rejection::Codec(RejectReason::Oversized) => 8,
        Rejection::Codec(RejectReason::BadBatch(_)) => 9,
        // The last slot: `bad_event` closes the `REJECTION_NAMES` table.
        Rejection::Codec(RejectReason::BadEvent(_)) => REJECTIONS - 1,
    }
}

const fn close_index(r: CloseReason) -> usize {
    match r {
        CloseReason::UserStop => 0,
        CloseReason::Hangup => 1,
        CloseReason::ProtocolError => 2,
        CloseReason::ClientOverloaded(_) => 3,
        CloseReason::StoreUnreadable => 4,
        CloseReason::ConnectionLost | CloseReason::TransportOverflow(_) => 5,
        CloseReason::HandshakeTimeout(_) => 6,
        CloseReason::Server(_) => 7,
    }
}

fn bump(counts: &mut [u32], i: usize) {
    if let Some(n) = counts.get_mut(i) {
        *n = n.saturating_add(1);
    }
}

impl Tally {
    pub fn input(&mut self, source: Source) {
        bump(&mut self.inputs, usize::from(source.rank()));
    }

    pub fn rejected(&mut self, r: Rejection) {
        bump(&mut self.rejections, rejection_index(r));
    }

    pub const fn overrun(&mut self) {
        self.overruns = self.overruns.saturating_add(1);
    }

    /// A tick started `ns` after the deadline the schedule had asked for.
    pub fn late(&mut self, ns: u64) {
        self.late_ticks = self.late_ticks.saturating_add(1);
        self.lateness.record_ns(ns);
    }

    /// A history frame went out.
    pub const fn frame(&mut self) {
        self.history_frames = self.history_frames.saturating_add(1);
    }

    /// A message went out on the data channel.
    pub fn sent(&mut self, out: &Out) {
        match out {
            Out::CommandResult(r) | Out::ReviewResult { result: r, .. } => self.results.record(r.status, r.code),
            Out::InputNack(_) => self.nacks = self.nacks.saturating_add(1),
            Out::MemoryUpdated(_) => self.memory_acks = self.memory_acks.saturating_add(1),
            Out::Telemetry(_)
            | Out::InputText { .. }
            | Out::ToolResult { .. }
            | Out::SessionClose
            | Out::ClientError(_)
            | Out::AttachmentUnavailable(_) => {}
        }
    }
}

/// Everything the core counts, as one copy the driver can export. Counts are for the session so
/// far; `closes` has the one reason the session closed with, once it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Metrics {
    /// Inputs applied, by source ([`SOURCE_NAMES`]): every input except those that arrive after the
    /// session closed (Lifecycle's own still count).
    pub inputs: [u32; SOURCES],
    /// Inputs refused before they reached an owner, by reason ([`REJECTION_NAMES`]).
    pub rejections: [u32; REJECTIONS],
    /// Command results sent, by status and code.
    pub results: ResultCounts,
    /// NACKs sent.
    pub nacks: u32,
    /// Interrupts Guard raised for real user input.
    pub interrupts: u32,
    /// Ticks the driver reported as overrun ([`crate::schedule::Schedule::note_overrun`]): what only
    /// it sees, a tick that ended after the next boundary.
    pub overruns: u32,
    /// Ticks that started more than a tick after the deadline the schedule asked for (the core's own
    /// view, the same on every run).
    pub late_ticks: u32,
    /// How late those ticks were.
    pub lateness: Histogram,
    /// Session closes, by reason ([`CLOSE_NAMES`]).
    pub closes: [u32; CLOSES],
    /// The queue label and occupancy on an overload close.
    pub close_overflow: Option<crate::overflow::Overflow>,
    /// `memory.updated` acknowledgements sent.
    pub memory_acks: u32,
    /// History frames sent.
    pub history_frames: u32,
    /// Effects phase C dropped because `session.close` had gone out (I1), and the
    /// `computer.commands` and `memory.update` inputs routing dropped while `Closing` (spec 2.3).
    pub dropped_after_close: u32,
    /// Wire messages not sent because the text arena ran out (a bug: the session closes).
    pub encode_dropped: u32,
    /// A memory update's accept to the tick that queued its acknowledgement.
    pub ack_latency: Histogram,
    /// A command's batch arrival to the tick that queued its result. Commands that ran only: not
    /// refusals, and not a review's result.
    pub command_latency: Histogram,
    /// An inspect command's batch arrival to its completion (settled or timed out).
    pub inspect_latency: Histogram,
}

// Fixed and small: no allocation, ever.
const _: () = assert!(core::mem::size_of::<Metrics>() <= 640);

impl Metrics {
    /// Sets `closes` from the reason the session closed with, if it has.
    pub fn set_close(&mut self, reason: Option<CloseReason>) {
        self.closes = [0; CLOSES];
        self.close_overflow = reason.and_then(CloseReason::overflow);
        if let Some(r) = reason {
            bump(&mut self.closes, close_index(r));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_edges_are_inclusive_and_the_last_bucket_takes_the_rest() {
        let mut h = Histogram::default();
        for ns in [0, 1_000_000, 1_000_001, 5_000_000, 5_000_000_000, 5_000_000_001, u64::MAX] {
            h.record_ns(ns);
        }
        assert_eq!(h.buckets[0], 2, "0 and 1 ms");
        assert_eq!(h.buckets[1], 1, "just over 1 ms");
        assert_eq!(h.buckets[2], 1, "5 ms");
        assert_eq!(h.buckets[11], 1, "5 s");
        assert_eq!(h.buckets[12], 2);
        assert_eq!(h.count(), 7);
    }

    #[test]
    fn results_count_by_status_and_code() {
        let mut r = ResultCounts::default();
        r.record(ResultStatus::Succeeded, None);
        r.record(ResultStatus::Succeeded, None);
        r.record(ResultStatus::Skipped, Some(ResultCode::StaleContext));
        assert_eq!((r.get(ResultStatus::Succeeded, None), r.get(ResultStatus::Skipped, Some(ResultCode::StaleContext))), (2, 1));
        assert_eq!((r.by_status(ResultStatus::Succeeded), r.total()), (2, 3));
    }

    #[test]
    fn every_index_is_in_range_and_named() {
        assert_eq!(Source::ALL.len(), SOURCES);
        assert_eq!(close_index(CloseReason::Server(None)), CLOSES - 1);
        assert_eq!(rejection_index(Rejection::Codec(RejectReason::BadEvent("x"))), REJECTIONS - 1);
        assert_eq!(code_index(Some(ResultCode::NoMoreDetail)), CODES - 1);
        let mut m = Metrics::default();
        m.set_close(Some(CloseReason::Hangup));
        assert_eq!(m.closes, [0, 1, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn the_name_tables_follow_the_index_functions() {
        use crate::input::bus::HandshakeStage;
        let rejections = [
            (Rejection::PreHandshake, "pre_handshake"),
            (Rejection::Codec(RejectReason::InvalidJson), "invalid_json"),
            (Rejection::Codec(RejectReason::UnknownType), "unknown_type"),
            (Rejection::Codec(RejectReason::UnknownOp), "unknown_op"),
            (Rejection::Codec(RejectReason::MissingField("f")), "missing_field"),
            (Rejection::Codec(RejectReason::BadField("f")), "bad_field"),
            (Rejection::Codec(RejectReason::IdTooLong), "id_too_long"),
            (Rejection::Codec(RejectReason::ArenaFull), "arena_full"),
            (Rejection::Codec(RejectReason::Oversized), "oversized"),
            (Rejection::Codec(RejectReason::BadBatch("f")), "bad_batch"),
            (Rejection::Codec(RejectReason::BadEvent("f")), "bad_event"),
        ];
        assert_eq!(rejections.len(), REJECTIONS);
        for (r, name) in rejections {
            assert_eq!(REJECTION_NAMES.get(rejection_index(r)), Some(&name));
        }
        let closes = [
            (CloseReason::UserStop, "user_stop"),
            (CloseReason::Hangup, "hangup"),
            (CloseReason::ProtocolError, "protocol_error"),
            (
                CloseReason::ClientOverloaded(crate::overflow::Overflow::full(crate::overflow::OverflowSource::InputBuffer, 512)),
                "client_overloaded",
            ),
            (CloseReason::StoreUnreadable, "store_unreadable"),
            (CloseReason::ConnectionLost, "connection_lost"),
            (CloseReason::HandshakeTimeout(HandshakeStage::DataChannel), "handshake_timeout"),
            (CloseReason::Server(None), "server"),
        ];
        assert_eq!(closes.len(), CLOSES);
        for (r, name) in closes {
            assert_eq!(CLOSE_NAMES.get(close_index(r)), Some(&name));
        }
    }
}
