//! Client -> server messages (`Out`) and their payload records: what the core hands over, with text
//! in the arena. `wire::encode` turns one into the event the protocol describes. The enums are the
//! protocol's own (`skydive-protocol`, generated from `api/skydive/asyncapi.json`).

pub use skydive_protocol::{ClientErrorCode, NackScope, ResultCode, ResultStatus, ReviewOutcome, TextSource, ToolStatus, UpdateOutcome};

use skydive_protocol::ClientEventType;

use super::inbound::AttachmentRef;
use super::keys::HeldKeys;
use crate::bounded::ArenaRef;
use crate::ids::{IdStr, Revision};
use crate::time::{MonoTime, NtpMs};

/// One client message. The event id is given to `encode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Out {
    /// `telemetry.report` with one record, as the reference sends.
    Telemetry(TelemetryRecord),
    MemoryUpdated(MemoryUpdated),
    CommandResult(CommandResult),
    /// A `computer.confirm` success: `computer.command.results` whose result carries the typed
    /// `output: {"review": "continued" | "elapsed"}` (spec 5.4 rule 6, F12). `result.output` is
    /// `None`.
    ReviewResult {
        result: CommandResult,
        review: ReviewOutcome,
    },
    InputNack(InputNack),
    /// `input.text.append`; its `submission_id` is the event id.
    InputText {
        text: ArenaRef,
        source: TextSource,
    },
    ToolResult {
        call_id: IdStr,
        status: ToolStatus,
        output: ArenaRef,
    },
    SessionClose,
    ClientError(ClientError),
    /// Answer to an attachment request (spec §5.8): `{type, event_id, transfer_id, attachment_id}`.
    AttachmentUnavailable(AttachmentRef),
}

const _: () = assert!(core::mem::size_of::<Out>() <= 256);

impl Out {
    /// The wire `type`.
    #[must_use]
    pub const fn type_name(&self) -> &'static str {
        let event = match self {
            Self::Telemetry(_) => ClientEventType::TelemetryReport,
            Self::MemoryUpdated(_) => ClientEventType::MemoryUpdated,
            Self::CommandResult(_) | Self::ReviewResult { .. } => ClientEventType::CommandResults,
            Self::InputNack(_) => ClientEventType::InputNack,
            Self::InputText { .. } => ClientEventType::InputTextAppend,
            Self::ToolResult { .. } => ClientEventType::ToolResultSubmit,
            Self::SessionClose => ClientEventType::SessionClose,
            Self::ClientError(_) => ClientEventType::ClientErrorReport,
            Self::AttachmentUnavailable(_) => ClientEventType::AttachmentUnavailable,
        };
        event.as_str()
    }
}

/// A `telemetry.report` record (`msg_telemetry_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelemetryRecord {
    Startup { observed_at: NtpMs, offer_to_data_channel_open_ms: u64, data_channel_open_to_session_created_ms: u64 },
    Command { observed_at: NtpMs, command_id: IdStr, capture: NtpMs, capture_to_ready_ms: u64, ready_to_start_ms: u64, execution_ms: u64 },
    Guardian { observed_at: NtpMs, check_id: IdStr, client_wait_ms: u64 },
}

/// `memory.updated` (`msg_memory_updated`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryUpdated {
    pub update_id: IdStr,
    pub outcome: UpdateOutcome,
    pub revision: Option<Revision>,
    pub reason: Option<ArenaRef>,
}

/// `computer.command.results` with one result (`msg_command_result`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandResult {
    pub held: HeldKeys,
    pub command_id: IdStr,
    pub status: ResultStatus,
    pub code: Option<ResultCode>,
    /// Model-clock (local monotonic) time the command finished; written as seconds with six
    /// decimals, as the reference app does. Present on success only.
    pub timestamp: Option<MonoTime>,
    /// Result text written as a JSON string (the Mac app sends `output` as an optional string). The
    /// core never sets it: the one output the recordings show is the review object, which goes out
    /// as [`Out::ReviewResult`].
    pub output: Option<ArenaRef>,
}

/// `computer.input.nack` (`msg_input_nack`): `NACK user-input scope=<s> since=<t> latest=<t>`
/// with model-clock seconds to six decimals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputNack {
    pub scope: NackScope,
    pub since: MonoTime,
    pub latest: MonoTime,
    pub held: HeldKeys,
}

/// `client.error` (`msg_client_error`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientError {
    pub code: ClientErrorCode,
    pub message: ArenaRef,
    pub command_id: Option<IdStr>,
    pub observed_at: NtpMs,
}
