//! Serializable latency data shared by status, call history and recording.

use std::collections::BTreeMap;

use serde::de::{IgnoredAny, IntoDeserializer, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use super::CommandKind;

macro_rules! stages {
    ($($stage:ident),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum Stage { $($stage),+ }
        impl Stage {
            pub const ALL: [Self; [$(Self::$stage),+].len()] = [$(Self::$stage),+];
        }
    };
}

stages!(
    ReceiveToTick,
    TickToDecode,
    Decode,
    DecodeToStaged,
    StagedToSelected,
    BatchGate,
    QuietPeriod,
    SelectedToDispatch,
    ExecutorQueue,
    ExecutorSetup,
    DispatchToFirstInput,
    InputSpan,
    SendInput,
    SendInputStep,
    InputPacing,
    InputPacingRequested,
    HeldLedger,
    ExecutorWork,
    ExecutorToResult,
    ResultToStr0m,
    AckToStr0m,
    EndToEnd,
    InputToCapture,
    CaptureToEncoder,
    EncoderQueueAndWork,
    EncodedToStr0m,
    FrameAgeAtSend,
    FrameCaptureToSend,
    FrameEncode,
    FrameArrival,
    FrameArrivedToEncoder,
    FrameEncodedToSend,
    ChangeToSend,
    SteadyToSend,
    VisualEndToEnd,
    InspectToCapture,
    InspectToCompletion,
    InspectWriteToCompletion,
    ReviewGate,
    CoreWait,
    SpeechToFirstEvent,
    SpeechToFirstCommand,
    IceRtt,
    AudioSendJitter,
    AudioReceiveJitter,
    CaptureStall,
    OutboxWait,
    InFlightWait,
    SleepGate,
    DecisionToResult,
    EncoderQueue,
    EncoderWorkEstimate,
    InspectSettle,
    OverlayPresent,
    Outstanding,
);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Percentiles {
    pub count: u64,
    pub p50_us: u64,
    /// Added after `p95_us`; 0 in summaries written before it.
    #[serde(default)]
    pub p90_us: u64,
    pub p95_us: u64,
    /// Added after `p95_us`; 0 in summaries written before it.
    #[serde(default)]
    pub p99_us: u64,
    /// The exact largest value (p100).
    pub max_us: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlowAction {
    pub kind: CommandKind,
    /// Written still in pixels, width then height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspect_size: Option<[u32; 2]>,
    pub ticks_waited: u64,
    #[serde(default)]
    pub input_steps: u64,
    #[serde(default, deserialize_with = "read_stages")]
    pub timings_us: BTreeMap<Stage, u64>,
}

/// Add this value to a call-history line or recording index. The schema contains only aggregates,
/// command kinds, picture dimensions and durations, so a consumer can serialize it without a payload redactor.
/// Add fields with defaults, retain existing stage names and units, and ignore unrecognized
/// stage keys when reading a newer summary. A missing field carries no observations.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LatencySummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub e2e: Option<super::e2e::Summary>,
    #[serde(deserialize_with = "read_stages")]
    pub stages: BTreeMap<Stage, Percentiles>,
    pub slowest: Vec<SlowAction>,
    /// Retained even when the inspect is outside the slowest actions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_inspect_size: Option<[u32; 2]>,
    pub freshness_refusals: u64,
    pub omitted_actions: u64,
    pub suppressed_slow_logs: u64,
    pub dropped_observations: u64,
    /// The context stream: why frames went out, predictions, and the receiver's reports.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<VideoSummary>,
}

/// Counts over the call for the context video stream.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoSummary {
    /// Context frames written that carried a new picture (sent as soon as the minimum gap allowed).
    pub change_frames: u64,
    /// Context frames written because the steady gap passed.
    pub steady_frames: u64,
    /// Steady frames moved onto a predicted composite.
    pub postponed_frames: u64,
    /// Inputs whose first change landed on the predicted composite, and those that did not.
    pub predictions_hit: u64,
    pub predictions_missed: u64,
    /// From the receiver's RTCP: NACKs, PLIs and FIRs it sent for video, and packets it reported lost.
    pub nacks: u64,
    pub plis: u64,
    pub firs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packets_lost: Option<u64>,
    /// The latest RTCP fraction lost, in thousandths.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loss_per_mille: Option<u32>,
}

fn read_stages<'de, D: Deserializer<'de>, V: Deserialize<'de>>(d: D) -> Result<BTreeMap<Stage, V>, D::Error> {
    struct Stages<V>(std::marker::PhantomData<V>);
    impl<'de, V: Deserialize<'de>> Visitor<'de> for Stages<V> {
        type Value = BTreeMap<Stage, V>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a map of latency stage names")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut stages = BTreeMap::new();
            while let Some(key) = map.next_key::<String>()? {
                match Stage::deserialize(IntoDeserializer::<M::Error>::into_deserializer(key)) {
                    Ok(stage) => {
                        stages.insert(stage, map.next_value()?);
                    }
                    Err(_) => {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
            }
            Ok(stages)
        }
    }
    d.deserialize_map(Stages(std::marker::PhantomData))
}
