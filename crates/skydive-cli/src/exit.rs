//! The `skydive` command line's exit codes (docs/guides/cli.md, "The `skydive` command line"). Each
//! failure is a typed JSON-RPC error (`code`, `data.type`, `data.reason`); the code follows from it.

use portos_jsonrpc::{ErrorCode, RpcError, error_codes};
use serde_json::json;
use skydive::sessions::{Refusal, SessionError};
use skydive::{Error, ErrorKind};

pub const FAILURE: u8 = 1;
/// A usage error (also clap's code), a bad session name, or no such session.
pub const USAGE: u8 = 2;
/// No usable model sign-in, or the server refused it.
pub const NOT_SIGNED_IN: u8 = 3;
/// What was asked is not built for this OS (`--desktop` off Windows).
pub const PLATFORM_UNSUPPORTED: u8 = 4;
/// Another run holds the session.
pub const SESSION_IN_USE: u8 = 5;
/// A request may have reached the server and no usable answer came.
pub const OUTCOME_UNKNOWN: u8 = 6;

/// `data.reason` of `run --desktop` where there is no desktop add-on.
pub const REASON_PLATFORM_UNSUPPORTED: &str = "platform_unsupported";
/// `data.reason` of a session another run holds.
pub const REASON_SESSION_IN_USE: &str = "session_in_use";

/// A failed command: the typed error and its exit code.
#[derive(Debug)]
pub struct Failure(pub RpcError);

impl Failure {
    fn typed(code: ErrorCode, message: impl Into<String>, reason: Option<&str>) -> Failure {
        let e = RpcError::new(code, message);
        // The application codes carry their type already; name the two standard ones used here.
        let e = match (e.kind(), code) {
            (Some(_), _) => e,
            (None, error_codes::INVALID_PARAMS) => e.with_data("type", json!("INVALID_PARAMS")),
            (None, _) => e.with_data("type", json!("INTERNAL_ERROR")),
        };
        Failure(match reason {
            Some(r) => e.with_data("reason", json!(r)),
            None => e,
        })
    }

    /// `data.reason`, when there is one.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        self.0.data.as_ref().and_then(|d| d.get("reason")).and_then(|r| r.as_str())
    }

    /// The exit code for this failure.
    #[must_use]
    pub fn code(&self) -> u8 {
        match self.reason() {
            Some(REASON_PLATFORM_UNSUPPORTED) => return PLATFORM_UNSUPPORTED,
            Some(REASON_SESSION_IN_USE) => return SESSION_IN_USE,
            _ => {}
        }
        match self.0.code {
            error_codes::DENIED => NOT_SIGNED_IN,
            error_codes::OUTCOME_UNKNOWN => OUTCOME_UNKNOWN,
            error_codes::INVALID_PARAMS | error_codes::INVALID_CONFIG | error_codes::NOT_FOUND => USAGE,
            _ => FAILURE,
        }
    }

    /// The message people read.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.0.message
    }

    /// `--desktop` where this OS has no desktop add-on.
    #[must_use]
    pub fn platform_unsupported(os: &str) -> Failure {
        Failure::typed(
            error_codes::UNSUPPORTED,
            format!("desktop control is not available on {os} yet (try `skydive run --grid`)"),
            Some(REASON_PLATFORM_UNSUPPORTED),
        )
    }

    /// A usage error the command line found itself.
    #[must_use]
    pub fn usage(message: impl Into<String>) -> Failure {
        Failure::typed(error_codes::INVALID_PARAMS, message, None)
    }

    /// Something needed is not there now (the screen cannot be captured); safe to try again.
    #[must_use]
    pub fn unavailable(message: impl Into<String>, reason: &str) -> Failure {
        Failure::typed(error_codes::UNAVAILABLE, message, Some(reason))
    }

    /// One line of JSON for programs (`SKYDIVE_ERROR_FORMAT=json`):
    /// `{"error":{"code","type","reason","message"},"exit":N}`.
    #[must_use]
    pub fn json_line(&self) -> String {
        let mut error = self.0.data.clone().unwrap_or_else(|| json!({}));
        error["code"] = json!(self.0.code);
        error["message"] = json!(self.0.message);
        json!({"error": error, "exit": self.code()}).to_string()
    }

    /// Anything else that went wrong.
    #[must_use]
    pub fn failed(message: impl Into<String>) -> Failure {
        Failure::typed(error_codes::INTERNAL_ERROR, message, None)
    }
}

impl From<SessionError> for Failure {
    fn from(e: SessionError) -> Failure {
        let (code, reason) = match e.refusal {
            Refusal::Invalid => (error_codes::INVALID_PARAMS, "session_invalid"),
            Refusal::NotFound => (error_codes::NOT_FOUND, "session_not_found"),
            Refusal::InUse => (error_codes::CONFLICT, REASON_SESSION_IN_USE),
            Refusal::Unwritable => (error_codes::UNAVAILABLE, "store_unwritable"),
            Refusal::Newer => (error_codes::INVALID_CONFIG, "session_newer"),
        };
        Failure::typed(code, e.to_string(), Some(reason))
    }
}

impl From<Error> for Failure {
    fn from(e: Error) -> Failure {
        let (code, ours) = match e.kind {
            ErrorKind::NotSignedIn => (error_codes::DENIED, Some("not_signed_in")),
            ErrorKind::OutcomeUnknown => (error_codes::OUTCOME_UNKNOWN, None),
            ErrorKind::InvalidConfig => (error_codes::INVALID_CONFIG, None),
            ErrorKind::StoreInUse => (error_codes::CONFLICT, Some(REASON_SESSION_IN_USE)),
            ErrorKind::StoreUnwritable => (error_codes::UNAVAILABLE, Some("store_unwritable")),
            ErrorKind::Unavailable | ErrorKind::Transport => (error_codes::UNAVAILABLE, None),
            ErrorKind::Ended => (error_codes::CONFLICT, None),
            ErrorKind::Internal => (error_codes::INTERNAL_ERROR, None),
        };
        // Ours first where it decides the exit code; else the engine's own reason.
        let reason = ours.map(str::to_owned).or_else(|| e.reason.clone());
        Failure::typed(code, e.to_string(), reason.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_failure_has_its_code_and_reason() {
        let f = Failure::platform_unsupported("Linux");
        assert_eq!((f.code(), f.reason()), (PLATFORM_UNSUPPORTED, Some("platform_unsupported")));
        assert_eq!(f.message(), "desktop control is not available on Linux yet (try `skydive run --grid`)");
        assert_eq!(f.0.data.as_ref().and_then(|d| d["type"].as_str()), Some("UNSUPPORTED"));
        assert_eq!(Failure::usage("no").code(), USAGE);
        assert_eq!(Failure::usage("no").0.kind(), Some("INVALID_PARAMS"));
        assert_eq!(Failure::failed("no").code(), FAILURE);
    }

    #[test]
    fn rpc_codes_map_to_exit_codes() {
        let code = |c| Failure::typed(c, "x", None).code();
        assert_eq!(code(error_codes::DENIED), NOT_SIGNED_IN);
        assert_eq!(code(error_codes::OUTCOME_UNKNOWN), OUTCOME_UNKNOWN);
        assert_eq!(code(error_codes::NOT_FOUND), USAGE);
        assert_eq!(code(error_codes::UNAVAILABLE), FAILURE);
        assert_eq!(Failure::typed(error_codes::CONFLICT, "x", Some(REASON_SESSION_IN_USE)).code(), SESSION_IN_USE);
    }
}
