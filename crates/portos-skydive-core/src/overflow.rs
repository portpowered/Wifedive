//! Local queue diagnostics. These values carry no protocol or desktop content.

/// The bounded resource that refused a non-droppable item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OverflowSource {
    InputBuffer,
    WireArena,
    BatchReady,
    Outbox,
    OutboxText,
    OutboundOversized,
    CloseText,
    CommandRefusals,
    MemoryAcks,
    StoreQueue,
    StoreSlots,
    JobQueue,
    JobSlots,
    OwedReports,
    HookReports,
    CaptureReports,
    TransportInput,
    TransportOutput,
    TransportBacklog,
}

impl OverflowSource {
    /// Stable status and metric label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::InputBuffer => "input_buffer",
            Self::WireArena => "wire_arena",
            Self::BatchReady => "batch_ready",
            Self::Outbox => "outbox",
            Self::OutboxText => "outbox_text",
            Self::OutboundOversized => "outbound_oversized",
            Self::CloseText => "close_text",
            Self::CommandRefusals => "command_refusals",
            Self::MemoryAcks => "memory_acks",
            Self::StoreQueue => "store_queue",
            Self::StoreSlots => "store_slots",
            Self::JobQueue => "job_queue",
            Self::JobSlots => "job_slots",
            Self::OwedReports => "owed_reports",
            Self::HookReports => "hook_reports",
            Self::CaptureReports => "capture_reports",
            Self::TransportInput => "transport_input",
            Self::TransportOutput => "transport_output",
            Self::TransportBacklog => "transport_backlog",
        }
    }
}

/// Occupancy on rejection in items (queues) or bytes (arenas). For an
/// oversized outbound event, `fill` is the encoded size that was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Overflow {
    #[serde(rename = "queue")]
    pub source: OverflowSource,
    pub capacity: u32,
    pub fill: u32,
}

impl Overflow {
    #[must_use]
    pub fn full(source: OverflowSource, capacity: usize) -> Self {
        Self::at(source, capacity, capacity)
    }

    #[must_use]
    pub fn at(source: OverflowSource, capacity: usize, fill: usize) -> Self {
        Self { source, capacity: u32::try_from(capacity).unwrap_or(u32::MAX), fill: u32::try_from(fill).unwrap_or(u32::MAX) }
    }
}
