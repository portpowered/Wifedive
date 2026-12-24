//! The `wifedive` command line's exit codes (docs/guides/cli.md, "The `wifedive` command line"). Each
//! failure is a typed JSON-RPC error (`code`, `data.type`, `data.reason`); the code follows from it.
//! Every `REASON_*` below has an entry in docs/reference/errors.md (checked by
//! `crates/portos/tests/docs.rs`).

use portos_jsonrpc::{ErrorCode, RpcError, error_codes};
use serde_json::json;
use skydive::sessions::{Refusal, SessionError};
use skydive::{Error, ErrorKind};

pub const FAILURE: u8 = 1;
/// A usage error (also clap's code), a bad session name, no such session, `run --desktop` with the
/// model where there is no policy layer for it (Windows), or without a display grant (Linux).
pub const USAGE: u8 = 2;
/// No usable model sign-in, or the server refused it.
pub const NOT_SIGNED_IN: u8 = 3;
/// What was asked is not built for this OS or session (`--desktop` on macOS, or on Linux under
/// pure Wayland).
pub const PLATFORM_UNSUPPORTED: u8 = 4;
/// Another run holds the session.
pub const SESSION_IN_USE: u8 = 5;
/// A request may have reached the server and no usable answer came.
pub const OUTCOME_UNKNOWN: u8 = 6;

/// `run --desktop` where this OS has no desktop add-on, or this session's display is not supported.
pub const REASON_PLATFORM_UNSUPPORTED: &str = "PLATFORM_UNSUPPORTED";
/// `run --desktop` with the model on Windows: refused until the desktop has Permission and Activity
/// in front of it (the policy `portos-computer-use` gives Wifedive). Linux has it: see below.
pub const REASON_DESKTOP_POLICY_MISSING: &str = "DESKTOP_POLICY_MISSING";
/// `run --desktop` with the model on Linux without `--display-grant`, or naming a monitor the
/// display does not have.
pub const REASON_DISPLAY_GRANT_REQUIRED: &str = "DISPLAY_GRANT_REQUIRED";
/// `run --desktop` on Linux with no display in this process and no active, local X11 login of
/// this user to bind to (a service or a remote shell).
pub const REASON_NO_INTERACTIVE_SESSION: &str = "NO_INTERACTIVE_SESSION";
/// A session another run holds.
pub const REASON_SESSION_IN_USE: &str = "SESSION_IN_USE";
/// A session name that is not allowed (or `--new`/`--fresh` without a session to apply to).
pub const REASON_SESSION_INVALID: &str = "SESSION_INVALID";
/// No session by that name.
pub const REASON_SESSION_NOT_FOUND: &str = "SESSION_NOT_FOUND";
/// The session store cannot be written.
pub const REASON_STORE_UNWRITABLE: &str = "STORE_UNWRITABLE";
/// The session was saved by a newer version.
pub const REASON_SESSION_NEWER: &str = "SESSION_NEWER";
/// No usable model sign-in, or the server refused it; the engine's own reason is in `data.cause`.
pub const REASON_NOT_SIGNED_IN: &str = "NOT_SIGNED_IN";
/// `run --desktop` could not capture the screen.
pub const REASON_SCREEN_CAPTURE_UNAVAILABLE: &str = "SCREEN_CAPTURE_UNAVAILABLE";
/// `skydive test`: at least one live check failed (each is printed with what happened).
pub const REASON_SELF_TEST_FAILED: &str = "SELF_TEST_FAILED";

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
            Some(REASON_DESKTOP_POLICY_MISSING | REASON_DISPLAY_GRANT_REQUIRED) => return USAGE,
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
            format!("desktop control is not available on {os} yet (try `wifedive run --grid`)"),
            Some(REASON_PLATFORM_UNSUPPORTED),
        )
    }

    /// `--desktop` where this OS has an add-on but this session's display is not supported (Linux
    /// under pure Wayland): `message` says what would work.
    #[must_use]
    pub fn display_unsupported(message: impl Into<String>) -> Failure {
        Failure::typed(error_codes::UNSUPPORTED, message, Some(REASON_PLATFORM_UNSUPPORTED))
    }

    /// `run --desktop` with the model on Linux needs `--display-grant` (or named a monitor that is
    /// not there): `message` says which.
    #[must_use]
    pub fn display_grant_required(message: impl Into<String>) -> Failure {
        Failure::typed(error_codes::DENIED, message, Some(REASON_DISPLAY_GRANT_REQUIRED))
    }

    /// No X11 display to bind to: a service or a remote shell with no interactive login.
    #[must_use]
    pub fn no_interactive_session(message: impl Into<String>) -> Failure {
        Failure::typed(error_codes::UNAVAILABLE, message, Some(REASON_NO_INTERACTIVE_SESSION))
    }

    /// `run --desktop` with the model on Windows: no policy layer in front of the real mouse and
    /// keyboard in this command line yet.
    #[must_use]
    pub fn desktop_policy_missing() -> Failure {
        Failure::typed(
            error_codes::UNSUPPORTED,
            "`wifedive run --desktop` with the model is not available yet: it has no permission or activity checks in front of \
             the real mouse and keyboard. For policy-backed desktop control use Wifedive (`portos wifedive`); \
             `wifedive run --desktop --no-agent` checks the screen capture",
            Some(REASON_DESKTOP_POLICY_MISSING),
        )
    }

    /// A usage error the command line found itself.
    #[must_use]
    pub fn usage(message: impl Into<String>) -> Failure {
        Failure::typed(error_codes::INVALID_PARAMS, message, None)
    }

    /// The screen cannot be captured; nothing was sent.
    #[must_use]
    pub fn screen_capture_unavailable(message: impl Into<String>) -> Failure {
        Failure::typed(error_codes::UNAVAILABLE, message, Some(REASON_SCREEN_CAPTURE_UNAVAILABLE))
    }

    /// `skydive test`: the checks named failed; each one's line says what happened.
    #[must_use]
    pub fn self_test_failed(names: &[&str]) -> Failure {
        Failure::typed(error_codes::UNAVAILABLE, format!("failed: {}", names.join(", ")), Some(REASON_SELF_TEST_FAILED))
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
            Refusal::Invalid => (error_codes::INVALID_PARAMS, REASON_SESSION_INVALID),
            Refusal::NotFound => (error_codes::NOT_FOUND, REASON_SESSION_NOT_FOUND),
            Refusal::InUse => (error_codes::CONFLICT, REASON_SESSION_IN_USE),
            Refusal::Unwritable => (error_codes::UNAVAILABLE, REASON_STORE_UNWRITABLE),
            Refusal::Newer => (error_codes::INVALID_CONFIG, REASON_SESSION_NEWER),
        };
        Failure::typed(code, e.to_string(), Some(reason))
    }
}

impl From<Error> for Failure {
    fn from(e: Error) -> Failure {
        let (code, ours) = match e.kind {
            ErrorKind::NotSignedIn => (error_codes::DENIED, Some(REASON_NOT_SIGNED_IN)),
            ErrorKind::OutcomeUnknown => (error_codes::OUTCOME_UNKNOWN, None),
            ErrorKind::InvalidConfig => (error_codes::INVALID_CONFIG, None),
            ErrorKind::StoreInUse => (error_codes::CONFLICT, Some(REASON_SESSION_IN_USE)),
            ErrorKind::StoreUnwritable => (error_codes::UNAVAILABLE, Some(REASON_STORE_UNWRITABLE)),
            ErrorKind::Unavailable | ErrorKind::Transport => (error_codes::UNAVAILABLE, None),
            ErrorKind::Ended => (error_codes::CONFLICT, None),
            ErrorKind::Internal => (error_codes::INTERNAL_ERROR, None),
        };
        // Ours first where it decides the exit code, with the engine's own reason kept as
        // `data.cause`; else the engine's reason.
        match (ours, e.reason.as_deref()) {
            (Some(ours), Some(cause)) => {
                let Failure(f) = Failure::typed(code, e.to_string(), Some(ours));
                Failure(f.with_data("cause", json!(cause)))
            }
            (Some(ours), None) => Failure::typed(code, e.to_string(), Some(ours)),
            (None, reason) => Failure::typed(code, e.to_string(), reason),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn each_failure_has_its_code_and_reason() {
        let f = Failure::platform_unsupported("Linux");
        assert_eq!((f.code(), f.reason()), (PLATFORM_UNSUPPORTED, Some("PLATFORM_UNSUPPORTED")));
        assert_eq!(f.message(), "desktop control is not available on Linux yet (try `wifedive run --grid`)");
        assert_eq!(f.0.data.as_ref().and_then(|d| d["type"].as_str()), Some("UNSUPPORTED"));
        let f = Failure::display_unsupported("desktop capture on Wayland is not supported yet");
        assert_eq!((f.code(), f.reason(), f.0.kind()), (PLATFORM_UNSUPPORTED, Some("PLATFORM_UNSUPPORTED"), Some("UNSUPPORTED")));
        let f = Failure::desktop_policy_missing();
        assert_eq!((f.code(), f.reason(), f.0.kind()), (USAGE, Some("DESKTOP_POLICY_MISSING"), Some("UNSUPPORTED")));
        assert!(f.message().contains("portos wifedive"), "{}", f.message());
        let f = Failure::display_grant_required("pass --display-grant");
        assert_eq!((f.code(), f.reason(), f.0.kind()), (USAGE, Some("DISPLAY_GRANT_REQUIRED"), Some("DENIED")));
        let f = Failure::no_interactive_session("no login");
        assert_eq!((f.code(), f.reason(), f.0.kind()), (FAILURE, Some("NO_INTERACTIVE_SESSION"), Some("UNAVAILABLE")));
        let f = Failure::self_test_failed(&["capture", "takeover"]);
        assert_eq!((f.code(), f.reason(), f.0.kind()), (FAILURE, Some("SELF_TEST_FAILED"), Some("UNAVAILABLE")));
        assert_eq!(f.message(), "failed: capture, takeover");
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

    #[test]
    fn not_signed_in_keeps_the_engines_reason_as_the_cause() {
        let e: Error = RpcError::new(error_codes::DENIED, "no").with_data("reason", json!("UNAUTHORIZED")).into();
        let f = Failure::from(e);
        assert_eq!((f.code(), f.reason()), (NOT_SIGNED_IN, Some("NOT_SIGNED_IN")));
        assert_eq!(f.0.data.as_ref().and_then(|d| d["cause"].as_str()), Some("UNAUTHORIZED"));
        let tmp = tempfile::tempdir().unwrap();
        // Not a sign-in failure: the session refusal that maps to `NOT_FOUND`, checked here too.
        let f = Failure::from(skydive::sessions::show(tmp.path(), "nope").unwrap_err());
        assert_eq!((f.code(), f.reason()), (USAGE, Some("SESSION_NOT_FOUND")));
    }

    #[test]
    fn session_refusals_have_their_codes_and_reasons() {
        use skydive::sessions::{Request, SESSION_FILE, open};
        let tmp = tempfile::tempdir().unwrap();
        let refused = |store: std::path::PathBuf| {
            let req = Request { session: Some("t".into()), new: false, fresh: false, store: Some(store) };
            Failure::from(open(&req, std::time::UNIX_EPOCH).map(drop).unwrap_err())
        };
        // A store that is a file cannot be written.
        let file = tmp.path().join("a-file");
        std::fs::write(&file, b"x").unwrap();
        let f = refused(file);
        assert_eq!((f.code(), f.reason()), (FAILURE, Some("STORE_UNWRITABLE")));
        // A session saved by a newer version is left alone.
        let newer = tmp.path().join("newer");
        std::fs::create_dir_all(newer.join("t")).unwrap();
        std::fs::write(newer.join("t").join(SESSION_FILE), r#"{"format": 99}"#).unwrap();
        let f = refused(newer);
        assert_eq!((f.code(), f.reason()), (USAGE, Some("SESSION_NEWER")));
    }
}
