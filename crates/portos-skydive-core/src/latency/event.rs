use super::{
    CommandKind, Stage,
    e2e::{Measurement, Outcome, Quality, Reason},
};
use crate::ids::IdStr;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub version: u32,
    pub sequence: u64,
    pub at_ns: u64,
    #[serde(flatten)]
    pub data: Data,
}

// `ActionStages` is the largest row; the recorder boxes every row, and it is one per action.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event")]
pub enum Data {
    #[serde(rename = "e2e.clock_origin")]
    ClockOrigin { mono_ns: u64, rec_ns: u64, instant_mono_ns: u64, ns_per_second: u64 },
    #[serde(rename = "e2e.audio_anchor")]
    AudioAnchor { sample_index: u64, position: u64, rate: u32, qpc: bool, restart: bool, synthetic: u64, dropped: u64 },
    #[serde(rename = "e2e.discontinuity")]
    Discontinuity { sample_index: u64 },
    #[serde(rename = "e2e.speech_start")]
    SpeechStart { turn: u64, sample_index: u64, vad_version: u32 },
    #[serde(rename = "e2e.speech_end")]
    SpeechEnd { turn: u64, sample_index: u64, detected_ns: u64, vad_version: u32, quality: Quality },
    #[serde(rename = "e2e.text_sent")]
    TextSent { turn: u64 },
    #[serde(rename = "e2e.input_accepted")]
    InputAccepted { turn: u64 },
    #[serde(rename = "e2e.spoken_summary")]
    SpokenSummary { turn: Option<u64> },
    #[serde(rename = "e2e.batch_received")]
    BatchReceived { turn: Option<u64>, batch: u64, ready: bool },
    #[serde(rename = "e2e.command_ready")]
    CommandReady { turn: Option<u64>, batch: u64, action: u64, kind: CommandKind },
    #[serde(rename = "e2e.input_first")]
    InputFirst { action: u64, epoch: u32, region: u64 },
    #[serde(rename = "e2e.input_last")]
    InputLast { action: u64, accepted: u64 },
    #[serde(rename = "e2e.result")]
    Result { action: u64, outcome: Outcome },
    #[serde(rename = "e2e.frame_sample")]
    FrameSample { frame: u64, epoch: u32, fresh: bool, baseline: bool, tiles: u64, marker: bool },
    #[serde(rename = "e2e.frame_gap")]
    FrameGap { frame: u64, epoch: u32 },
    #[serde(rename = "e2e.interrupted")]
    Interrupted,
    #[serde(rename = "e2e.visible_change")]
    VisibleChange { turn: Option<u64>, batch: u64, action: u64, epoch: u32, frame: u64 },
    #[serde(rename = "e2e.action_complete")]
    ActionComplete { turn: Option<u64>, batch: u64, action: u64, measurement: Measurement },
    #[serde(rename = "e2e.action_unmeasured")]
    ActionUnmeasured { turn: Option<u64>, batch: u64, action: u64, reason: Reason },
    #[serde(rename = "e2e.checkpoint")]
    Checkpoint { closing: bool },
    #[serde(rename = "e2e.finish")]
    Finish { dropped_observations: u64, recording_dropped: u64 },
    /// Every action once, when the latency lane retires it, complete or not.
    #[serde(rename = "e2e.action_stages")]
    ActionStages {
        stages_version: u32,
        action: Option<u64>,
        #[serde(default, with = "protocol_id")]
        command_id: Option<IdStr>,
        /// The command's `input_video_capture_ntp_ms` as the server sent it: the `capture_mark.ntp_ms`
        /// of the frame it decided from. Absent for a command that never completed.
        #[serde(default)]
        capture_ntp_ms: Option<u64>,
        batch_seq: Option<u64>,
        kind: CommandKind,
        outcome: Option<Outcome>,
        ticks_waited: u64,
        waits: Waits,
        /// The stage still outstanding when an incomplete action was retired.
        waiting_for: Option<Stage>,
        /// `capture_mark.seq` of the first frame that showed the effect.
        frame_seq: Option<u64>,
        stamps: ActionStamps,
    },
    /// An injected click or key press: did its first change land on the composite the frame pacer
    /// predicted (`at_ns` is the injection)? `offset_us` is the change's composition time minus
    /// the prediction, absent when no change came.
    #[serde(rename = "e2e.prediction")]
    Prediction { hit: bool, offset_us: Option<i64>, postponed: bool, predicted_ns: u64 },
    /// What change detection saw after a click's or scroll's first input, written when the action
    /// completes (`at_ns`), measured or not. Frames after the input up to then, at most 2 s:
    /// `frames` (readings in the input's display epoch), `gaps` (dropped or retired readings),
    /// `changed_frames` (any changed tile), and `region_frames` (a change the action's own check
    /// accepts: for a click, in its `region` tile outside `noisy`, the tiles already changing just
    /// before the input). The first of each is on the `at_ns` clock. Unlike `e2e.visible_change`, a
    /// later action, the turn or the outcome does not hide the evidence.
    #[serde(rename = "e2e.visual_evidence")]
    VisualEvidence {
        action: u64,
        input_ns: u64,
        region: u64,
        noisy: u64,
        frames: u64,
        gaps: u64,
        changed_frames: u64,
        region_frames: u64,
        first_change_ns: Option<u64>,
        first_region_ns: Option<u64>,
    },
    /// The ICE round trip of the selected candidate pair, about once a second.
    #[serde(rename = "e2e.ice_rtt")]
    IceRtt { rtt_us: u64 },
    /// The remote candidate the call's media flows to, once per call (and again if it changes).
    #[serde(rename = "e2e.remote_candidate")]
    RemoteCandidate { addr: std::net::SocketAddr },
    /// Every acknowledged `memory.update`, once its `memory.updated` was written or given up on.
    #[serde(rename = "e2e.memory_ack")]
    MemoryAck {
        ack_version: u32,
        #[serde(default, with = "protocol_id")]
        update_id: Option<IdStr>,
        revision: u64,
        stamps: AckStamps,
    },
    /// A loop tick that took over 2 ms (`at_ns` is when it started): how long, what phase A
    /// drained by source, what phase C routed by lane, and the data-channel and typed text bytes
    /// it decoded. Counts only.
    #[serde(rename = "e2e.slow_tick")]
    SlowTick { duration_us: u64, inputs: TickInputs, effects: TickEffects, text_bytes: u64 },
}

/// A tick's inputs by source (`Source::rank` order).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TickInputs {
    pub transport: u32,
    pub job: u32,
    pub capture: u32,
    pub hooks: u32,
    pub executor: u32,
    pub store: u32,
    pub ui: u32,
}

impl From<[u32; crate::metrics::SOURCES]> for TickInputs {
    fn from([transport, job, capture, hooks, executor, store, ui]: [u32; crate::metrics::SOURCES]) -> Self {
        Self { transport, job, capture, hooks, executor, store, ui }
    }
}

/// A tick's routed effects by the sink they went to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TickEffects {
    pub transport: u32,
    pub executor: u32,
    pub capture: u32,
    pub overlay: u32,
    pub store: u32,
    pub job: u32,
    pub ui: u32,
}

/// Session-relative times, as `at_ns`. Absent when the stage did not happen or was not observed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActionStamps {
    /// The batch reached the transport.
    pub received_ns: Option<u64>,
    pub decoded_ns: Option<u64>,
    pub staged_ns: Option<u64>,
    pub selected_ns: Option<u64>,
    pub dispatched_ns: Option<u64>,
    /// The core decided the outcome (for ink and other overlay commands, when it drew).
    pub decided_ns: Option<u64>,
    pub input_first_ns: Option<u64>,
    pub input_last_ns: Option<u64>,
    pub executed_ns: Option<u64>,
    pub result_queued_ns: Option<u64>,
    pub result_sent_ns: Option<u64>,
    /// The first frame after the input that showed a change: the compositor's present target for
    /// it (when it scans out). It can be a little after `frame_captured_ns` and `frame_sent_ns`.
    pub frame_composed_ns: Option<u64>,
    /// That frame's `capture_mark.mono_ns` on this clock: no later than `frame_composed_ns`, and
    /// before `frame_sent_ns`.
    pub frame_captured_ns: Option<u64>,
    /// str0m took that frame.
    pub frame_sent_ns: Option<u64>,
    /// Ink and other drawings: the overlay presented it (drawings are answered at hand-off).
    pub presented_ns: Option<u64>,
}

/// Time spent before selection, by what the scheduler waited for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Waits {
    pub outbox_ns: u64,
    pub in_flight_ns: u64,
    pub quiet_ns: u64,
    pub sleep_ns: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AckStamps {
    pub received_ns: Option<u64>,
    pub applied_ns: Option<u64>,
    /// The store lane reported the commit (after its flush).
    pub committed_ns: Option<u64>,
    pub ack_queued_ns: Option<u64>,
    pub ack_sent_ns: Option<u64>,
}

/// Protocol correlation ids as strings. The recorder writes each as the call-local stand-in
/// (`cmd:42`, `upd:4`) its redacted wire rows give it, never the server's own id.
mod protocol_id {
    use crate::ids::IdStr;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[allow(clippy::ref_option)] // serde's `with` passes a reference
    pub fn serialize<S: Serializer>(id: &Option<IdStr>, s: S) -> Result<S::Ok, S::Error> {
        id.as_ref().map(IdStr::as_str).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<IdStr>, D::Error> {
        Ok(Option::<String>::deserialize(d)?.map(|s| IdStr::new_truncated(&s)))
    }
}
