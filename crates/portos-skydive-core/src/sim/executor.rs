//! The fake executor: answers every `Execute` with an `ExecReport` after a fixed delay.

use crate::ids::IdStr;
use crate::input::{ExecReport, InputKind};
use crate::time::MonoTime;
use crate::wire::types::{Command, HeldKeys, ResultCode, ResultStatus};

/// A scripted outcome for one command id; every other command succeeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scripted {
    pub id: IdStr,
    pub status: ResultStatus,
    pub code: Option<ResultCode>,
}

#[derive(Debug, Clone, Default)]
pub struct FakeExecutor {
    /// How long each command takes.
    pub delay_ns: u64,
    pub script: Vec<Scripted>,
    /// What every report says is still held.
    pub held: HeldKeys,
    /// Every command it was given, with the tick it was given on.
    pub executed: Vec<(MonoTime, IdStr, Command)>,
    /// `ReleaseAll` effects seen.
    pub released: u32,
}

impl FakeExecutor {
    #[must_use]
    pub fn new(delay_ms: u64) -> Self {
        Self { delay_ns: delay_ms.saturating_mul(crate::time::NS_PER_MS), ..Self::default() }
    }

    /// The report for `Execute { id, cmd }` given at `t`, and when it arrives.
    pub fn execute(&mut self, t: MonoTime, id: IdStr, cmd: Command) -> (MonoTime, InputKind) {
        self.executed.push((t, id, cmd));
        let at = t.saturating_add_ns(self.delay_ns);
        let (status, code) = self.script.iter().find(|s| s.id == id).map_or((ResultStatus::Succeeded, None), |s| (s.status, s.code));
        (at, InputKind::ExecReport(ExecReport { id, status, code, held: self.held, at }))
    }
}
