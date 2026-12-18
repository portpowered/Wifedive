//! Server -> client messages (`In`) and their payload records.

use super::commands::UpdateList;
use super::span::TextSpan;
use super::tasks::TaskChanges;
use crate::bounded::ArenaRef;
use crate::ids::{BatchSeq, IdStr, Revision};
use crate::time::NtpMs;

/// One server message. The server's own `event_id` is not kept: no system uses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum In {
    SessionCreated(SessionCreated),
    Commands(CommandBatch),
    /// `computer.inspect.started`. The codec requires an integer capture time (plan 8.5); one below
    /// 1 is `None`, as the reference reads it.
    InspectStarted {
        capture: Option<NtpMs>,
    },
    SafetyStarted {
        check_id: IdStr,
    },
    /// `outcome` is one of the reference's (`allowed`, `blocked` with an `explanation`,
    /// `cancelled`, `unavailable`): the codec refuses any other (plan 8.5), so it is always `Some`.
    SafetyFinished {
        check_id: IdStr,
        outcome: Option<IdStr>,
    },
    /// Counted and dropped by the schedule.
    LabelUpdated {
        label_id: IdStr,
        title: Option<ArenaRef>,
    },
    MemoryUpdate(MemoryUpdate),
    HistoryRequest(HistoryRequest),
    AttachmentRequest {
        transfer: AttachmentRef,
        update_id: Option<IdStr>,
    },
    AttachmentChunk(AttachmentChunk),
    AttachmentUnavailable(AttachmentRef),
    /// `name` is the tool name when present (also read from `tool`).
    ToolCall {
        call_id: IdStr,
        name: Option<ArenaRef>,
    },
    InputAccepted {
        delivery: Delivery,
        client_event_id: IdStr,
        submission_id: Option<IdStr>,
    },
    TelemetryFrame {
        frame_id: Option<u64>,
        capture: Option<NtpMs>,
    },
    Error(ServerError),
    /// `reason` is one of the reference's close reasons: the codec refuses any other (plan 8.5), so
    /// it is always `Some`.
    SessionClosed {
        reason: Option<IdStr>,
        client_event_id: Option<IdStr>,
    },
    /// `audio_clear`: known, counted and ignored, the one deliberate exception to F13. It is seen
    /// on the data channel without it being clear which side sends it; the server may send it, so
    /// it must not close the session as an unknown type (spec 2.3).
    AudioClear,
}

const _: () = assert!(core::mem::size_of::<In>() <= 256);

/// `session.created`, with the fields the session is validated against.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SessionCreated {
    pub session_id: IdStr,
    pub state_revision: Option<Revision>,
    pub window_index: Option<u32>,
    pub history_id: Option<IdStr>,
    pub history_number: Option<u64>,
    /// The rest of `session.history`; `None` when `resume`, `retention_days` or `remaining_items`
    /// is absent.
    pub history: Option<HistoryEcho>,
    /// Length of `session.tools`; tools are never registered (spec §5.9).
    pub tools_count: u32,
}
impl core::fmt::Debug for SessionCreated {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SessionCreated").field("window_index", &self.window_index).finish_non_exhaustive()
    }
}

/// `computer.commands`: the batch number and its updates, stored as records in the arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandBatch {
    pub batch_seq: BatchSeq,
    pub updates: UpdateList,
}

/// `memory.update`. The codec refuses one without exactly one of `update` or `chunk`, or without
/// their required fields (plan 8.5); the memory system decides the rest, such as the right
/// `base_revision` (spec §5.7), and still refuses a malformed one built by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryUpdate {
    pub update: Option<InlineUpdate>,
    pub chunk: Option<UpdateChunk>,
}

/// An unchunked update body. The codec requires `update_id` and `base_revision` (plan 8.5), so
/// from the wire both are `Some`; `body` is the raw JSON object for the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineUpdate {
    pub update_id: Option<IdStr>,
    pub base_revision: Option<Revision>,
    pub next_task_id: Option<u64>,
    pub body: TextSpan,
}

/// The header of a chunked update's assembled body, decoded by the job thread
/// (`wire::decode_update_header`). Both header fields are `Some` when decoded, as for [`InlineUpdate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateHeader {
    pub update_id: Option<IdStr>,
    pub base_revision: Option<Revision>,
    pub tasks: TaskChanges,
}

/// One slice of a chunked update. `data` spans the base64 text; `len` is its decoded length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateChunk {
    pub update_id: IdStr,
    pub index: u32,
    pub count: u32,
    pub data: TextSpan,
    pub len: u32,
}

/// The history stream a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryStream {
    /// An absent `stream` requests the legacy JSON page.
    Legacy,
    /// `gzip-binary-v1`: binary frames, never downgraded.
    GzipBinaryV1,
    /// An unsupported explicit stream.
    Other,
}

/// `memory.history.request`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryRequest {
    pub origin: Revision,
    pub page: u64,
    pub stream: HistoryStream,
}

/// The transfer an attachment message is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttachmentRef {
    pub transfer_id: IdStr,
    pub attachment_id: IdStr,
}

/// `memory.attachment.chunk`. `data` spans the base64 text; `len` is its decoded length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttachmentChunk {
    pub transfer: AttachmentRef,
    pub index: u32,
    pub count: u32,
    pub data: TextSpan,
    pub len: u32,
}

/// `session.history` apart from its id and number: what the server echoes of the request, which
/// the client requires to be equal to it (`last_item_sequence` present or absent included).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryEcho {
    pub resume: bool,
    pub retention_days: u64,
    pub remaining_items: u64,
    pub last_item_sequence: Option<u64>,
}

/// `input.accepted.delivery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    InferenceTransport,
    /// Absent or anything else: the reference closes the session.
    Other,
}

/// The `error` object of a server `error` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerError {
    pub kind: Option<IdStr>,
    pub code: Option<IdStr>,
    pub message: Option<ArenaRef>,
    pub param: Option<ArenaRef>,
    pub client_event_id: Option<IdStr>,
}
