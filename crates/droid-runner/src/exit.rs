//! Why `skydive-roborock` stopped: one exit code per reason a supervisor acts on differently, and
//! the typed error behind it (`data.type`, `data.reason`), as `docs/guides/skydive-library.md`
//! lists them.
//!
//! A restart helps after [`ROBOT_UNAVAILABLE`] or [`FAILURE`]; it never helps after
//! [`NOT_SIGNED_IN`] or [`LINK_REVOKED`] (inject a fresh token, or link again), nor after a usage or
//! config error.

use std::fmt;

use portos_cloud::controller::ControllerError;
use portos_jsonrpc::{ErrorCode, RpcError, error_codes};
use serde_json::{Value, json};

use crate::robot::RobotError;
use skydive::sessions::{Refusal, SessionError};

/// The call ended (Ctrl-C, `SIGTERM`, `--seconds`, the model hung up, the script finished), a stop
/// came before the first camera picture, or `check` passed.
pub const CALL_ENDED: u8 = 0;
/// Anything not listed below (the network, the model's service, a recording that cannot be written).
pub const FAILURE: u8 = 1;
/// The command line is wrong (also clap's code).
pub const USAGE: u8 = 2;
/// `--config`, or a file it names, cannot be read or is not valid.
pub const INVALID_CONFIG: u8 = 3;
/// A message to the robot may have arrived, but no reply came: check the robot first.
pub const OUTCOME_UNKNOWN: u8 = 6;
/// The robot cannot be reached, refused to start remote control, or its camera did not start.
pub const ROBOT_UNAVAILABLE: u8 = 10;
/// No usable sign-in: no Port OS link, an injected Port OS token that expired or was refused, or
/// no ChatGPT sign-in (or an expired one). A restart does not help.
pub const NOT_SIGNED_IN: u8 = 11;
/// Port OS no longer accepts this computer's link: run `portos cloud link` again. A restart does
/// not help.
pub const LINK_REVOKED: u8 = 12;
/// The session is in use by another run.
pub const SESSION_IN_USE: u8 = 13;
/// The session store cannot be made or written.
pub const STORE_UNWRITABLE: u8 = 14;
/// The session was saved by a newer version and cannot be read.
pub const STORE_UNREADABLE: u8 = 15;

/// Why a run or `check` failed: its exit code and the typed error. Never a token, a PIN or an ID
/// beyond what the message already names.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub exit: u8,
    pub error: RpcError,
}

impl Failure {
    #[must_use]
    pub fn new(exit: u8, code: ErrorCode, reason: &str, message: impl Into<String>) -> Self {
        Self { exit, error: RpcError::new(code, message).with_data("reason", json!(reason)) }
    }

    #[must_use]
    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(USAGE, error_codes::INVALID_PARAMS, "USAGE", message)
    }

    #[must_use]
    pub fn invalid_config(reason: &str, message: impl Into<String>) -> Self {
        Self::new(INVALID_CONFIG, error_codes::INVALID_CONFIG, reason, message)
    }

    #[must_use]
    pub fn other(reason: &str, message: impl Into<String>) -> Self {
        Self::new(FAILURE, error_codes::UNAVAILABLE, reason, message)
    }

    #[must_use]
    pub fn robot_unavailable(message: impl Into<String>) -> Self {
        Self::new(ROBOT_UNAVAILABLE, error_codes::UNAVAILABLE, "ROBOT_UNAVAILABLE", message)
    }

    /// No ChatGPT sign-in, or one whose token has expired (`reason` says which).
    #[must_use]
    pub fn chatgpt_not_signed_in(reason: &str, message: impl Into<String>) -> Self {
        Self::new(NOT_SIGNED_IN, error_codes::DENIED, reason, message)
    }

    /// `data.reason`.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        self.error.data.as_ref()?.get("reason")?.as_str()
    }

    /// `{"exit": N, "error": {"code", "type", "reason", "message"}}`.
    #[must_use]
    pub fn json(&self) -> Value {
        json!({
            "exit": self.exit,
            "error": {"code": self.error.code, "type": self.error.kind(), "reason": self.reason(), "message": self.error.message},
        })
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.error.message)
    }
}

impl From<ControllerError> for Failure {
    fn from(e: ControllerError) -> Self {
        let message = e.to_string();
        match e {
            ControllerError::NotLinked => Self::new(NOT_SIGNED_IN, error_codes::NOT_FOUND, "NOT_LINKED", message),
            ControllerError::TokenExpired => Self::new(NOT_SIGNED_IN, error_codes::DENIED, "TOKEN_EXPIRED", message),
            ControllerError::Unauthorized => Self::new(LINK_REVOKED, error_codes::DENIED, "LINK_REVOKED", message),
            ControllerError::Http(_) => Self::robot_unavailable(message),
            // A request that timed out may have reached the robot: never a retry-safe code.
            ControllerError::Timeout | ControllerError::OutcomeUnknown => {
                Self::new(OUTCOME_UNKNOWN, error_codes::OUTCOME_UNKNOWN, "OUTCOME_UNKNOWN", message)
            }
            ControllerError::Refused { .. } => Self::robot_unavailable(message),
        }
    }
}

impl From<RobotError> for Failure {
    fn from(e: RobotError) -> Self {
        let message = e.to_string();
        match e {
            RobotError::NotSignedIn(_) => Self::new(NOT_SIGNED_IN, error_codes::DENIED, "NOT_SIGNED_IN", message),
            RobotError::LinkRevoked(_) => Self::new(LINK_REVOKED, error_codes::DENIED, "LINK_REVOKED", message),
            RobotError::OutcomeUnknown(_) => Self::new(OUTCOME_UNKNOWN, error_codes::OUTCOME_UNKNOWN, "OUTCOME_UNKNOWN", message),
            _ => Self::robot_unavailable(message),
        }
    }
}

impl From<SessionError> for Failure {
    fn from(e: SessionError) -> Self {
        let message = e.to_string();
        match e.refusal {
            Refusal::Invalid => Self::new(USAGE, error_codes::INVALID_PARAMS, "SESSION_INVALID", message),
            Refusal::NotFound => Self::new(USAGE, error_codes::NOT_FOUND, "SESSION_NOT_FOUND", message),
            Refusal::InUse => Self::new(SESSION_IN_USE, error_codes::CONFLICT, "SESSION_IN_USE", message),
            Refusal::Unwritable => Self::new(STORE_UNWRITABLE, error_codes::UNAVAILABLE, "STORE_UNWRITABLE", message),
            Refusal::Newer => Self::new(STORE_UNREADABLE, error_codes::INVALID_CONFIG, "SESSION_NEWER", message),
        }
    }
}

impl From<skydive::Error> for Failure {
    fn from(e: skydive::Error) -> Self {
        use skydive::ErrorKind as K;
        let message = e.to_string();
        let reason = e.reason.clone();
        let reason = |fallback: &str| reason.clone().map_or_else(|| fallback.to_owned(), |r| r.to_ascii_uppercase());
        match e.kind {
            K::NotSignedIn => Self::chatgpt_not_signed_in(&reason("CHATGPT_NOT_SIGNED_IN"), message),
            K::InvalidConfig => Self::invalid_config(&reason("INVALID_CONFIG"), message),
            K::OutcomeUnknown => Self::new(OUTCOME_UNKNOWN, error_codes::OUTCOME_UNKNOWN, &reason("OUTCOME_UNKNOWN"), message),
            K::StoreInUse => Self::new(SESSION_IN_USE, error_codes::CONFLICT, "SESSION_IN_USE", message),
            K::StoreUnwritable => Self::new(STORE_UNWRITABLE, error_codes::UNAVAILABLE, "STORE_UNWRITABLE", message),
            _ => Self::other(&reason("CALL_FAILED"), message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_in_failures_have_their_own_codes() {
        assert_eq!(Failure::from(ControllerError::TokenExpired).exit, NOT_SIGNED_IN);
        assert_eq!(Failure::from(ControllerError::NotLinked).exit, NOT_SIGNED_IN);
        assert_eq!(Failure::from(ControllerError::Unauthorized).exit, LINK_REVOKED);
        assert_eq!(Failure::from(ControllerError::Http("down".into())).exit, ROBOT_UNAVAILABLE);
        assert_eq!(Failure::from(RobotError::NotSignedIn("x".into())).exit, NOT_SIGNED_IN);
        assert_eq!(Failure::from(RobotError::NotSignedIn("x".into())).reason(), Some("NOT_SIGNED_IN"));
        assert_eq!(Failure::from(RobotError::LinkRevoked("x".into())).exit, LINK_REVOKED);
        assert_eq!(Failure::from(RobotError::Unavailable("x".into())).exit, ROBOT_UNAVAILABLE);
        assert_eq!(Failure::from(RobotError::OutcomeUnknown("x".into())).exit, OUTCOME_UNKNOWN);
        assert_eq!(Failure::from(ControllerError::Timeout).exit, OUTCOME_UNKNOWN, "a timed-out request may have arrived");
        assert_eq!(Failure::from(ControllerError::Http("x".into())).exit, ROBOT_UNAVAILABLE);
        let codes = [CALL_ENDED, FAILURE, USAGE, INVALID_CONFIG, OUTCOME_UNKNOWN, ROBOT_UNAVAILABLE, NOT_SIGNED_IN, LINK_REVOKED];
        let more = [SESSION_IN_USE, STORE_UNWRITABLE, STORE_UNREADABLE];
        let all: std::collections::HashSet<u8> = codes.iter().chain(&more).copied().collect();
        assert_eq!(all.len(), codes.len() + more.len(), "distinct");
    }

    #[test]
    fn a_session_saved_by_a_newer_version_is_session_newer() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let dir = tmp.path().join("t");
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(dir.join("session.json"), r#"{"format": 99}"#).unwrap_or_else(|e| unreachable!("{e}"));
        let request = skydive::sessions::Request { session: Some("t".into()), new: false, fresh: false, store: Some(tmp.path().into()) };
        let refused = skydive::sessions::open(&request, std::time::UNIX_EPOCH).map(drop);
        let f = Failure::from(refused.err().unwrap_or_else(|| unreachable!("a newer session opened")));
        assert_eq!((f.exit, f.reason()), (STORE_UNREADABLE, Some("SESSION_NEWER")));
    }

    #[test]
    fn the_json_carries_type_and_reason() {
        let j = Failure::from(ControllerError::TokenExpired).json();
        assert_eq!(
            (j["exit"].as_u64(), j["error"]["type"].as_str(), j["error"]["reason"].as_str()),
            (Some(11), Some("DENIED"), Some("TOKEN_EXPIRED"))
        );
    }
}
