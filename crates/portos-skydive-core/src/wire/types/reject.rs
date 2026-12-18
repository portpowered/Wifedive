//! Why a message could not be decoded, and the error a refused message carries.

use crate::bounded::Full;

/// Why a message could not be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    /// Not JSON, or not a JSON object.
    InvalidJson,
    /// A `type` the protocol does not have (spec O-S6: the session closes, as in the reference).
    UnknownType,
    /// A `computer.commands` update with an `op` the protocol does not have, or with none (absent,
    /// `null` or not a string): a protocol error, as in the reference (it closes like
    /// [`Self::UnknownType`]).
    UnknownOp,
    /// A required field is absent or `null`.
    MissingField(&'static str),
    /// A field has the wrong JSON type or an impossible value.
    BadField(&'static str),
    /// An identifier is longer than 64 UTF-8 bytes.
    IdTooLong,
    /// The decode arena has no room for the message's text, points or command records.
    ArenaFull,
    /// An event over [`EVENT_MAX`](crate::wire::EVENT_MAX) bytes, of any type: the reference's
    /// decoder error `oversized` ("Skydive event exceeds 65,536 bytes."). It closes the session
    /// `protocol_error` (spec 2.3, 3.2).
    Oversized,
    /// A `computer.commands` batch the codec cannot read in full: `batch_seq`, `updates`, an update
    /// or its `command_id` missing or malformed (the field is named). It closes `protocol_error`
    /// like [`Self::UnknownOp`]: a batch with a hole cannot be answered in order (spec 2.3).
    BadBatch(&'static str),
    /// A known event without a field the reference requires, or with a value outside its enum
    /// (`label_id`, the safety outcome, the close reason, the `memory.update` body, ...; the field
    /// is named). The reference's decoder is closed, so it closes `protocol_error` like
    /// [`Self::UnknownType`] (plan 8.5, M8).
    BadEvent(&'static str),
}

impl RejectReason {
    /// The reference's text for a rejection that ends the session, where it has one.
    #[must_use]
    pub const fn message(self) -> Option<&'static str> {
        match self {
            Self::Oversized => Some("Skydive event exceeds 65,536 bytes."),
            Self::InvalidJson => Some("Skydive event contains invalid JSON."),
            Self::UnknownType | Self::UnknownOp | Self::BadBatch(_) | Self::BadEvent(_) => {
                Some("Skydive event does not match the v1 protocol.")
            }
            Self::MissingField(_) | Self::BadField(_) | Self::IdTooLong | Self::ArenaFull => None,
        }
    }
}

/// A message the codec refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rejected {
    pub reason: RejectReason,
}

impl Rejected {
    #[must_use]
    pub const fn new(reason: RejectReason) -> Self {
        Self { reason }
    }
}

impl From<Full> for Rejected {
    fn from(_: Full) -> Self {
        Self::new(RejectReason::ArenaFull)
    }
}

impl From<crate::ids::IdTooLong> for Rejected {
    fn from(_: crate::ids::IdTooLong) -> Self {
        Self::new(RejectReason::IdTooLong)
    }
}
