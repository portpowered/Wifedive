//! Phase A routing (spec 2.3): an input resolved to the system that owns it.

use super::order::SystemId;
use crate::effects::TextAt;
use crate::input::bus::CloseReason;
use crate::input::{Input, InputKind, Rejection};
use crate::systems::batches::BatchInput;
use crate::systems::context::ContextInput;
use crate::systems::history::HistoryInput;
use crate::systems::inspect::InspectInput;
use crate::systems::lifecycle::LifecycleInput;
use crate::systems::memory::MemoryInput;
use crate::systems::review::ReviewInput;
use crate::systems::safety::SafetyInput;
use crate::systems::text_input::{TextInputInput, UserBody};
use crate::systems::tools::ToolCall;
use crate::time::MonoTime;
use crate::wire::types::In;

/// An input resolved to its owner's input type.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Routed {
    Lifecycle(LifecycleInput),
    Context(ContextInput),
    Guard(crate::input::PhysicalInput),
    Batches(BatchInput),
    /// The flag identifies an overlay refusal, which carries no held input state.
    Commands(crate::input::ExecReport, bool),
    Inspect(InspectInput),
    Review(ReviewInput),
    Memory(MemoryInput),
    History(HistoryInput),
    Safety(SafetyInput),
    Tools(ToolCall),
    TextInput(TextInputInput),
    /// No owner: counted and dropped.
    Dropped(Dropped),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dropped {
    /// `computer.label.updated` (spec 2.3).
    Label,
    /// `audio_clear` from the server (spec 2.3).
    AudioClear,
    /// Raw text reached the router without being decoded (not reachable through `tick`).
    Undecoded,
    /// The overlay presented a drawing already answered: phase A only measures it.
    Presented,
}

impl Routed {
    pub(super) const fn owner(&self) -> Option<SystemId> {
        Some(match self {
            Self::Lifecycle(_) => SystemId::Lifecycle,
            Self::Context(_) => SystemId::Context,
            Self::Guard(_) => SystemId::Guard,
            Self::Batches(_) => SystemId::Batches,
            Self::Commands(..) => SystemId::Commands,
            Self::Inspect(_) => SystemId::Inspect,
            Self::Review(_) => SystemId::Review,
            Self::Memory(_) => SystemId::Memory,
            Self::History(_) => SystemId::History,
            Self::Safety(_) => SystemId::Safety,
            Self::Tools(_) => SystemId::Tools,
            Self::TextInput(_) => SystemId::TextInput,
            Self::Dropped(_) => return None,
        })
    }
}

/// A decoded data-channel message; its spans point into the text at `at`.
pub(super) fn route_dc(stamp: MonoTime, m: In, at: TextAt) -> Routed {
    match m {
        In::SessionCreated(created) => Routed::Lifecycle(LifecycleInput::Created { at: stamp, created }),
        In::Error(e) => Routed::Lifecycle(LifecycleInput::Error { code: e.code }),
        In::SessionClosed { reason, .. } => Routed::Lifecycle(LifecycleInput::Closed { reason }),
        In::Commands(batch) => Routed::Batches(BatchInput { at: stamp, batch }),
        In::InspectStarted { capture } => Routed::Inspect(InspectInput::Started { capture }),
        In::TelemetryFrame { frame_id, capture } => Routed::Inspect(InspectInput::Frame { frame_id, capture }),
        In::MemoryUpdate(msg) => Routed::Memory(MemoryInput::Update { msg, at }),
        In::HistoryRequest(r) => Routed::History(HistoryInput::Request(r)),
        In::AttachmentRequest { transfer, update_id } => Routed::History(HistoryInput::AttachmentRequest { transfer, update_id }),
        In::AttachmentChunk(c) => Routed::History(HistoryInput::AttachmentChunk(c)),
        In::AttachmentUnavailable(a) => Routed::History(HistoryInput::AttachmentUnavailable(a)),
        In::SafetyStarted { check_id } => Routed::Safety(SafetyInput::Started { check_id }),
        In::SafetyFinished { check_id, outcome } => Routed::Safety(SafetyInput::Finished { check_id, outcome }),
        In::ToolCall { call_id, name } => Routed::Tools(ToolCall { call_id, name }),
        In::InputAccepted { delivery, client_event_id, submission_id } => {
            Routed::TextInput(TextInputInput::Accepted { delivery, client_event_id, submission_id })
        }
        In::LabelUpdated { .. } => Routed::Dropped(Dropped::Label),
        In::AudioClear => Routed::Dropped(Dropped::AudioClear),
    }
}

pub(super) fn route(input: &Input) -> Routed {
    match input.kind {
        InputKind::DcOpen => Routed::Lifecycle(LifecycleInput::DcOpen { at: input.stamp }),
        InputKind::TransportLost => Routed::Lifecycle(LifecycleInput::TransportLost),
        InputKind::TransportOverflow(overflow) => Routed::Lifecycle(LifecycleInput::TransportOverflow(overflow)),
        InputKind::UserStop => Routed::Lifecycle(LifecycleInput::UserStop),
        InputKind::Hangup => Routed::Lifecycle(LifecycleInput::Hangup),
        InputKind::LaneFailed(crate::input::FullRing::Store) => Routed::Lifecycle(LifecycleInput::Close(CloseReason::StoreUnreadable)),
        InputKind::LaneFailed(_) => Routed::Lifecycle(LifecycleInput::Close(CloseReason::ProtocolError)),
        InputKind::RingFull(_, overflow) => Routed::Lifecycle(LifecycleInput::Close(CloseReason::ClientOverloaded(overflow))),
        InputKind::DcRejected(r) => Routed::Lifecycle(LifecycleInput::Rejected(Rejection::Codec(r.reason))),
        InputKind::DcOversized => {
            Routed::Lifecycle(LifecycleInput::Rejected(Rejection::Codec(crate::wire::types::RejectReason::Oversized)))
        }
        InputKind::ChunkReady(c) => Routed::Memory(MemoryInput::Chunk(c)),
        InputKind::Assembled(a) => Routed::Memory(MemoryInput::Assembled(a)),
        InputKind::DcBuffered { free, taken } => Routed::History(HistoryInput::Buffered { free, taken }),
        // Decoded by `Schedule::apply` before routing; its owner follows from the decoded type.
        InputKind::DcText(_) => Routed::Dropped(Dropped::Undecoded),
        InputKind::CaptureMark(m) => Routed::Context(ContextInput::Mark(m)),
        InputKind::DisplayEpoch(d) => Routed::Context(ContextInput::Display(d)),
        InputKind::InspectSent(s) => Routed::Inspect(InspectInput::Sent(s)),
        InputKind::Physical(p) => Routed::Guard(p),
        InputKind::ReviewContinue(generation) => Routed::Review(ReviewInput::Continue(generation)),
        InputKind::ExecReport(r) => Routed::Commands(r, false),
        InputKind::OverlayRefused(r) => Routed::Commands(r, true),
        InputKind::OverlayReport(_) => Routed::Dropped(Dropped::Presented),
        InputKind::StoreCommitted(r) => Routed::Memory(MemoryInput::StoreCommitted(r)),
        InputKind::StoreFailed => Routed::Memory(MemoryInput::StoreFailed),
        InputKind::HistoryFrames(f) => Routed::History(HistoryInput::Frames(f)),
        InputKind::HistoryJson { index, bytes } => Routed::History(HistoryInput::Json { index, bytes }),
        InputKind::HistoryRefused => Routed::History(HistoryInput::Refused),
        // `Schedule::apply` copies the text into the outbox arena before dispatch.
        InputKind::UserText(t) => Routed::TextInput(TextInputInput::User { text: UserBody::Held(t.text), source: t.source, notice: None }),
    }
}

/// The system that owns `input` in phase A once the session is open (spec 2.3); `None` for an input
/// that is counted and dropped. Before the session is open everything not Lifecycle's goes to
/// Lifecycle as `Rejected { PreHandshake }`. Raw `DcText` has no owner until it is decoded: pass
/// the `DcRejected` kind (a decoded message is routed by `route_dc`).
#[must_use]
pub fn owner(input: &Input) -> Option<SystemId> {
    route(input).owner()
}
