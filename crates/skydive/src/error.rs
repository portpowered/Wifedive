//! One error type for the library: a kind to match on, a reason when the engine gave one, and a
//! message for people. Never a token, an id or SDP.

use portos_jsonrpc::{RpcError, error_codes};

/// What went wrong, broadly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// The configuration cannot make a call (a missing surface, a bad size).
    InvalidConfig,
    /// No usable sign-in, or the server refused it.
    NotSignedIn,
    /// Something needed is not there now (the network, a thread, the server). Safe to retry.
    Unavailable,
    /// The connection failed after it was set up.
    Transport,
    /// A request may have reached the server and no usable answer came: do not retry blindly.
    OutcomeUnknown,
    /// The call has already ended.
    Ended,
    /// The saved store is held by another run (its `state.lock`): one run per store.
    StoreInUse,
    /// The saved store's folder cannot be made, opened or written.
    StoreUnwritable,
    Internal,
}

/// A library error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    pub kind: ErrorKind,
    /// The engine's `data.reason`, when it gave one.
    pub reason: Option<String>,
    message: String,
}

impl Error {
    pub(crate) fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self { kind, reason: None, message: message.into() }
    }

    pub(crate) fn config(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidConfig, message)
    }
}

impl From<RpcError> for Error {
    fn from(e: RpcError) -> Self {
        let kind = match e.code {
            error_codes::DENIED => ErrorKind::NotSignedIn,
            error_codes::OUTCOME_UNKNOWN => ErrorKind::OutcomeUnknown,
            error_codes::INVALID_CONFIG | error_codes::INVALID_PARAMS => ErrorKind::InvalidConfig,
            error_codes::UNAVAILABLE | error_codes::OVERLOADED | error_codes::TIMEOUT => ErrorKind::Unavailable,
            error_codes::CONFLICT => ErrorKind::Ended,
            error_codes::INTERNAL_ERROR => ErrorKind::Internal,
            _ => ErrorKind::Transport,
        };
        let reason = e.data.as_ref().and_then(|d| d.get("reason")).and_then(|r| r.as_str()).map(str::to_owned);
        Self { kind, reason, message: e.message }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_errors_keep_their_kind_and_reason() {
        let e: Error = RpcError::new(error_codes::DENIED, "no").with_data("reason", "unauthorized".into()).into();
        assert_eq!((e.kind, e.reason.as_deref()), (ErrorKind::NotSignedIn, Some("unauthorized")));
        let e: Error = RpcError::new(error_codes::OUTCOME_UNKNOWN, "lost").into();
        assert_eq!(e.kind, ErrorKind::OutcomeUnknown);
    }
}
