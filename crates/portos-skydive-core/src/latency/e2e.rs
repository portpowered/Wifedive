//! Local-only response measurements. No payloads, identifiers or clock readings in status.
use super::{CommandKind, Percentiles};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

macro_rules! values {
    ($name:ident, $($value:ident),+) => {
        #[derive(Clone,Copy,Debug,Eq,PartialEq,Ord,PartialOrd,Serialize,Deserialize)]
        #[serde(rename_all="snake_case")]
        pub enum $name { $($value),+ }
    }
}
values!(Source, Voice, Typed, Unknown);
values!(Outcome, Succeeded, Interrupted, Skipped, Declined, Failed, Unknown);
values!(
    Reason,
    NonVisual,
    EarlyDecision,
    AmbiguousTurn,
    AmbiguousChange,
    Interrupted,
    Failed,
    Skipped,
    Declined,
    InsufficientEvidence,
    NoVisualChange,
    MissingFrame,
    Expired,
    EpochChange,
    ClockDiscontinuity,
    Dropped,
    Superseded
);
values!(Quality, VadEstimate, PixelChange, Marker, LegacyEstimate);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Measurement {
    pub source: Source,
    pub kind: CommandKind,
    pub outcome: Outcome,
    pub reason: Option<Reason>,
    pub request_to_decision_us: Option<u64>,
    pub command_offset_us: Option<u64>,
    pub decision_to_visible_us: Option<u64>,
    pub request_to_visible_us: Option<u64>,
    pub decision_to_input_us: Option<u64>,
    pub input_to_visible_us: Option<u64>,
    pub execution_us: Option<u64>,
    pub early_decision_us: Option<i64>,
    pub speech_quality: Option<Quality>,
    pub visual_quality: Option<Quality>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Coverage {
    pub eligible: u64,
    pub measured: u64,
    pub ambiguous: u64,
    pub interrupted: u64,
    pub missing_frame: u64,
    pub expired: u64,
    pub dropped: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Group {
    pub coverage: Coverage,
    #[serde(flatten)]
    pub distributions: BTreeMap<String, Percentiles>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Summary {
    pub version: u32,
    pub groups: BTreeMap<Source, BTreeMap<CommandKind, Group>>,
    pub last: Option<Measurement>,
    pub unmeasured: BTreeMap<Reason, u64>,
    pub coverage: Coverage,
    pub dropped_observations: u64,
}
