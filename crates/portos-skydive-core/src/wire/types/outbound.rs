//! Client -> server messages (`Out`) and their payload records.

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
        match self {
            Self::Telemetry(_) => "telemetry.report",
            Self::MemoryUpdated(_) => "memory.updated",
            Self::CommandResult(_) | Self::ReviewResult { .. } => "computer.command.results",
            Self::InputNack(_) => "computer.input.nack",
            Self::InputText { .. } => "input.text.append",
            Self::ToolResult { .. } => "tool.result.submit",
            Self::SessionClose => "session.close",
            Self::ClientError(_) => "client.error",
            Self::AttachmentUnavailable(_) => "memory.attachment.unavailable",
        }
    }
}

/// A `telemetry.report` record (`msg_telemetry_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelemetryRecord {
    Startup { observed_at: NtpMs, offer_to_data_channel_open_ms: u64, data_channel_open_to_session_created_ms: u64 },
    Command { observed_at: NtpMs, command_id: IdStr, capture: NtpMs, capture_to_ready_ms: u64, ready_to_start_ms: u64, execution_ms: u64 },
    Guardian { observed_at: NtpMs, check_id: IdStr, client_wait_ms: u64 },
}

/// `memory.updated.outcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateOutcome {
    Committed,
    Rejected,
}

/// `memory.updated` (`msg_memory_updated`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryUpdated {
    pub update_id: IdStr,
    pub outcome: UpdateOutcome,
    pub revision: Option<Revision>,
    pub reason: Option<ArenaRef>,
}

/// `results[].status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultStatus {
    Succeeded,
    Failed,
    Skipped,
    Interrupted,
}

/// `results[].code`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultCode {
    StaleContext,
    UserInput,
    InvalidCommand,
    ExecutionFailed,
    InspectionTimeout,
    InspectionPending,
    ReviewCancelled,
    NoMoreDetail,
}

impl ResultStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Interrupted => "interrupted",
        }
    }
}

impl ResultCode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StaleContext => "stale_context",
            Self::UserInput => "user_input",
            Self::InvalidCommand => "invalid_command",
            Self::ExecutionFailed => "execution_failed",
            Self::InspectionTimeout => "inspection_timeout",
            Self::InspectionPending => "inspection_pending",
            Self::ReviewCancelled => "review_cancelled",
            Self::NoMoreDetail => "no_more_detail",
        }
    }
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

/// How a review (`computer.confirm`) ended (spec 6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewOutcome {
    /// The user pressed Tab.
    Continued,
    /// The countdown ran out, or a newer review replaced it.
    Elapsed,
}

impl ReviewOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Continued => "continued",
            Self::Elapsed => "elapsed",
        }
    }
}

/// `computer.input.nack` scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NackScope {
    Pointer,
    Keyboard,
    /// Both scopes pending in the same frame (spec 5.2).
    All,
}

impl NackScope {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pointer => "pointer",
            Self::Keyboard => "keyboard",
            Self::All => "all",
        }
    }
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

/// `input.text.append.source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextSource {
    Typed,
    SpokenSummary,
}

impl TextSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Typed => "typed",
            Self::SpokenSummary => "spoken_summary",
        }
    }
}

/// `tool.result.submit.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    Succeeded,
    Failed,
}

impl ToolStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
        }
    }
}

/// `client.error.code`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientErrorCode {
    CommandFailed,
}

impl ClientErrorCode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CommandFailed => "command_failed",
        }
    }
}

/// `client.error` (`msg_client_error`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientError {
    pub code: ClientErrorCode,
    pub message: ArenaRef,
    pub command_id: Option<IdStr>,
    pub observed_at: NtpMs,
}

// ---------------------------------------------------------------------------------------------
// Held keys
// ---------------------------------------------------------------------------------------------
