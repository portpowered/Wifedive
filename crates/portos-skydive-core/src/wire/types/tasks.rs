//! Task metadata used to associate server memory updates with an accepted turn.

use core::num::NonZeroU32;

use crate::ids::EVENT_ID_BYTES;

/// Four pending text receipts and one accepted submission can have task updates in flight.
pub const TEXT_SUBMISSIONS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubmissionKey {
    pub event: [u8; EVENT_ID_BYTES],
    /// Identifies the submission even if a receipt moves it out of the pending list.
    pub token: NonZeroU32,
}

/// Selects the task metadata to keep, even when a single update contains many historical tasks.
/// For chunked updates this snapshot accompanies the final chunk to the assembly job.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TaskQuery {
    pub pending: [Option<SubmissionKey>; TEXT_SUBMISSIONS],
    /// Task ids linked to the corresponding pending slots. Separate arrays keep the query compact.
    pub pending_tasks: [Option<u64>; TEXT_SUBMISSIONS],
    pub accepted: Option<SubmissionKey>,
    pub task: Option<u64>,
    pub generation: u32,
}

impl TaskQuery {
    pub(crate) fn submissions(&self) -> impl Iterator<Item = (Option<SubmissionKey>, Option<u64>)> + '_ {
        self.pending.iter().copied().zip(self.pending_tasks).chain([(self.accepted, self.task)])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubmissionTask {
    pub token: NonZeroU32,
    pub id: u64,
    pub done: bool,
}

/// An exact match for each queried submission or task, plus the newest unfinished speech task.
/// No request text, title or transcript is retained.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TaskChanges {
    pub submissions: [Option<SubmissionTask>; TEXT_SUBMISSIONS + 1],
    pub completed: Option<u64>,
    pub spoken: Option<u64>,
    pub next_id: Option<u64>,
    pub generation: u32,
}
