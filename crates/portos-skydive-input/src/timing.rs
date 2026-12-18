//! Executor timing across native input, pacing and held-input work.

use std::time::{Duration, Instant};

pub use portos_windows_desktop::input_timing::StepTimes as InputTimes;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepTimes {
    pub input: InputTimes,
    /// Command injections only. LAT still includes cleanup in total native work.
    pub effect: EffectTimes,
    pub epoch: u64,
    /// Coarse tile only. Never retain the cursor position in a timing record.
    pub target: Option<u8>,
    pub ledger: Duration,
    pub pacing_requested: Duration,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectTimes {
    pub first_accepted: Option<Instant>,
    pub last_accepted: Option<Instant>,
    pub accepted: u64,
    pub rejected_steps: u64,
}

impl EffectTimes {
    pub fn record(&mut self, step: &InputTimes) {
        self.first_accepted = self.first_accepted.or(step.first_accepted);
        self.last_accepted = step.last_accepted.or(self.last_accepted);
        self.accepted += step.accepted;
        self.rejected_steps += step.rejected_steps;
    }
}
