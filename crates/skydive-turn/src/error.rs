use std::net::IpAddr;

/// Why a TURN operation failed. Never carries a password, a key or a nonce.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TurnError {
    /// The server refused the credentials (401 after an authenticated retry).
    #[error("the TURN server refused the credentials")]
    Unauthorized,
    /// The server answered with an error response other than 401 or a stale nonce.
    #[error("the TURN server rejected the request: {code} {reason}")]
    Rejected { code: u16, reason: String },
    /// No response after every retransmission.
    #[error("the TURN server did not answer")]
    Timeout,
    /// There is no allocation yet (or it was lost).
    #[error("no TURN allocation")]
    NoAllocation,
    /// There is no installed permission for this peer address.
    #[error("no TURN permission for {0}")]
    NoPermission(IpAddr),
    /// A message from the server could not be parsed or failed its integrity check.
    #[error("malformed TURN message: {0}")]
    Malformed(String),
    /// A socket error.
    #[error("TURN socket error: {0}")]
    Io(String),
}

impl From<std::io::Error> for TurnError {
    fn from(e: std::io::Error) -> Self {
        TurnError::Io(e.to_string())
    }
}
