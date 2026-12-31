//! Documented exit codes (docs/guides/cli.md).

use std::fmt::Write as _;

use portos_jsonrpc::RpcError;
use serde_json::json;

mod rpc;
#[cfg(test)]
pub use rpc::{DENIED, OUTCOME_UNKNOWN};
pub use rpc::{FAILURE, INVALID_CONFIG, TARGET, USAGE};
/// `--no-ephemeral` and no daemon is running.
pub const NO_DAEMON: u8 = 4;
/// Another runtime owns the home and is not answering, or a daemon is already running.
pub const HOME_BUSY: u8 = 5;
/// A required program is missing (`portos agent`: Codex); `EX_UNAVAILABLE`.
pub const UNAVAILABLE: u8 = 69;

/// With this set to `json`, a failing command also writes [`Failure::json_line`] to stderr, after
/// the `error: ...` line people read, so a program running `portos` can tell failures apart by
/// their typed reason rather than by their words (docs/guides/cli.md).
pub const ERROR_FORMAT_ENV: &str = "PORTOS_ERROR_FORMAT";

#[derive(Debug)]
pub struct Failure {
    pub code: u8,
    pub message: String,
    /// The typed error it came from: its JSON-RPC `code`, `data.type`, `data.reason` and
    /// `data.status` when it had them. None for a failure of the CLI itself.
    pub error: Option<serde_json::Value>,
}

impl Failure {
    pub fn new(code: u8, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), error: None }
    }

    /// Exit with a code and no extra message (already printed).
    pub fn silent(code: u8) -> Self {
        Self { code, message: String::new(), error: None }
    }

    /// One line of JSON for programs: `{"error":{"code","type","reason","status","message"},"exit":N}`;
    /// the fields the error did not have are left out. Never more than the message people see.
    pub fn json_line(&self) -> String {
        let mut error = self.error.clone().unwrap_or_else(|| serde_json::json!({}));
        error["message"] = self.message.clone().into();
        serde_json::json!({"error": error, "exit": self.code}).to_string()
    }
}

/// The home's `layout.toml` is unreadable or invalid: configuration
/// cannot be found, so nothing runs (`INVALID_CONFIG`).
#[allow(clippy::needless_pass_by_value)] // used with `map_err`
pub fn layout(e: portos_config::LayoutError) -> Failure {
    layout_ref(&e)
}

pub fn layout_ref(e: &portos_config::LayoutError) -> Failure {
    RpcError::new(portos_jsonrpc::error_codes::INVALID_CONFIG, e.to_string()).into()
}

pub fn log_unwritable() -> RpcError {
    RpcError::new(portos_jsonrpc::error_codes::UNAVAILABLE, "cannot write the Port OS log").with_data("reason", "LOG_UNWRITABLE".into())
}

pub fn service_definition_unwritable(message: String) -> Failure {
    RpcError::new(portos_jsonrpc::error_codes::UNAVAILABLE, message).with_data("reason", "SERVICE_DEFINITION_UNWRITABLE".into()).into()
}

pub fn delete_confirmation_required(scope: &str) -> RpcError {
    RpcError::new(portos_jsonrpc::error_codes::INVALID_PARAMS, format!("Use --yes to confirm deletion of {scope}."))
        .with_data("type", "INVALID_PARAMS".into())
        .with_data("reason", "SKYDIVE_DELETE_CONFIRM_REQUIRED".into())
}

pub fn invalid_history_instance() -> RpcError {
    RpcError::new(portos_jsonrpc::error_codes::INVALID_PARAMS, "invalid Wifedive history instance name")
        .with_data("type", "INVALID_PARAMS".into())
        .with_data("reason", "INVALID_HISTORY_INSTANCE".into())
}

/// `portos wifedive timeline`: the recording's `index.jsonl` could not be read.
pub fn recording_unreadable(message: String) -> Failure {
    RpcError::new(portos_jsonrpc::error_codes::UNAVAILABLE, message)
        .with_data("type", json!("UNAVAILABLE"))
        .with_data("reason", json!("WIFEDIVE_RECORDING_UNREADABLE"))
        .into()
}

/// `portos wifedive timeline`: the HTML page could not be written.
pub fn timeline_unwritable(message: String) -> Failure {
    RpcError::new(portos_jsonrpc::error_codes::UNAVAILABLE, message)
        .with_data("type", json!("UNAVAILABLE"))
        .with_data("reason", json!("WIFEDIVE_TIMELINE_UNWRITABLE"))
        .into()
}

#[allow(clippy::needless_pass_by_value)] // used with `map_err`
pub fn dev_trust(error: portos_config::DevTrustError) -> Failure {
    use portos_config::DevTrustError;
    use portos_jsonrpc::error_codes as codes;

    let (code, reason) = match error {
        DevTrustError::InvalidConfig => (codes::INVALID_CONFIG, "DEV_TRUST_INVALID_CONFIG"),
        DevTrustError::InvalidHome => (codes::INVALID_CONFIG, "DEV_TRUST_INVALID_HOME"),
        DevTrustError::Io(_) => (codes::UNAVAILABLE, "DEV_TRUST_IO"),
        DevTrustError::Restore { .. } => (codes::OUTCOME_UNKNOWN, "DEV_TRUST_RESTORE_FAILED"),
    };
    RpcError::new(code, error.to_string()).with_data("reason", reason.into()).into()
}

impl From<std::io::Error> for Failure {
    fn from(e: std::io::Error) -> Self {
        Self::new(FAILURE, e.to_string())
    }
}

impl From<RpcError> for Failure {
    fn from(e: RpcError) -> Self {
        let fallback = if e.code == portos_jsonrpc::error_codes::INVALID_PARAMS { USAGE } else { FAILURE };
        let code = e.kind().and_then(rpc::by_type).unwrap_or(fallback);
        let mut message = e.message.clone();
        if let Some(data) = &e.data {
            if let Some(c) = data.get("candidates").and_then(|c| c.as_array()) {
                message.push_str("\ncandidates:");
                for id in c.iter().filter_map(|v| v.as_str()) {
                    message.push_str("\n  ");
                    message.push_str(id);
                }
            }
            if let Some(issues) = data.get("issues").and_then(|c| c.as_array()) {
                for i in issues {
                    let _ = write!(message, "\n  {}: {}", i["file"].as_str().unwrap_or(""), i["message"].as_str().unwrap_or(""));
                }
            }
        }
        let mut typed = serde_json::json!({"code": e.code});
        for key in ["type", "reason", "status"] {
            if let Some(v) = e.data.as_ref().and_then(|d| d.get(key)).filter(|v| v.is_string() || v.is_number()) {
                typed[key] = v.clone();
            }
        }
        Self { code, message, error: Some(typed) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use portos_jsonrpc::error_codes as c;

    #[test]
    fn grok_and_desktop_grants_preserve_error_reasons_and_uncertain_actions() {
        for (code, reason, exit) in [
            (c::UNAVAILABLE, "GROK_AGENT_REFUSED", FAILURE),
            (c::UNAVAILABLE, "COMPUTER_PLUGIN_MISSING", FAILURE),
            (c::UNAVAILABLE, "COMPUTER_ACCESS_WRITE", FAILURE),
            (c::INVALID_CONFIG, "COMPUTER_ACCESS_CONFIG", INVALID_CONFIG),
            (c::CONFLICT, "COMPUTER_ACCESS_CONFLICT", TARGET),
            (c::DENIED, "DESKTOP_DISABLED", DENIED),
            (c::OUTCOME_UNKNOWN, "GROK_AGENT_BUSY", OUTCOME_UNKNOWN),
            (c::OUTCOME_UNKNOWN, "OUTCOME_UNKNOWN", OUTCOME_UNKNOWN),
        ] {
            let error = RpcError::new(code, "droid").with_data("reason", reason.into());
            let failure = Failure::from(error);
            assert_eq!(failure.code, exit);
            assert_eq!(failure.error.unwrap()["reason"], reason);
        }
    }

    #[test]
    fn unavailable_plan_usage_is_a_typed_failure() {
        let failure = Failure::from(portos_agent::codex::usage::unavailable());
        assert_eq!(failure.code, FAILURE);
        let error = failure.error.unwrap();
        assert_eq!(error["type"], "UNAVAILABLE");
        assert_eq!(error["reason"], "USAGE_UNAVAILABLE");
    }

    #[test]
    fn setup_and_practice_problems_use_the_existing_exit_codes() {
        for (code, reason, exit) in [
            (c::UNAVAILABLE, "DROID_SETUP_FAILED", FAILURE),
            (c::UNAVAILABLE, "WIFEDIVE_UNREACHABLE", FAILURE),
            (c::OUTCOME_UNKNOWN, "WIFEDIVE_SETUP_OUTCOME_UNKNOWN", OUTCOME_UNKNOWN),
        ] {
            let error = RpcError::new(code, "setup").with_data("reason", reason.into());
            assert_eq!(Failure::from(error).code, exit);
        }
    }

    #[test]
    fn a_lost_direct_turn_and_a_stale_capture_have_distinct_exit_codes() {
        let lost = RpcError::new(c::OUTCOME_UNKNOWN, "lost reply").with_data("reason", "CODEX_LOST".into());
        let stale = RpcError::new(c::CONFLICT, "capture changed").with_data("reason", "STALE_OBSERVATION".into());
        assert_eq!(Failure::from(lost).code, OUTCOME_UNKNOWN);
        assert_eq!(Failure::from(stale).code, TARGET);
    }

    #[test]
    fn invalid_observation_options_are_usage_errors() {
        let e = RpcError::new(c::INVALID_PARAMS, "invalid observe option")
            .with_data("type", "INVALID_PARAMS".into())
            .with_data("reason", "OBSERVE_INVALID".into());
        assert_eq!(Failure::from(e).code, USAGE);
    }

    #[test]
    fn invalid_droid_service_tier_is_a_configuration_error() {
        let config = serde_json::json!({"wake_engine": "off", "codex_service_tier": "invalid"});
        let failure = Failure::from(portos_agent::settings::Settings::from_config(&config).unwrap_err());
        assert_eq!(failure.code, INVALID_CONFIG);
        let line: serde_json::Value = serde_json::from_str(&failure.json_line()).unwrap();
        assert_eq!(line["error"]["type"], "INVALID_CONFIG");
        assert_eq!(line["error"]["reason"], "SERVICE_TIER_INVALID");
    }

    #[test]
    fn a_hotkey_conflict_maps_to_exit_seven() {
        let e = RpcError::new(c::CONFLICT, "Ctrl+Alt+W is in use by another program").with_data("reason", "HOTKEY_IN_USE".into());
        let failure = Failure::from(e);
        assert_eq!(failure.code, TARGET);
        let line: serde_json::Value = serde_json::from_str(&failure.json_line()).unwrap();
        assert_eq!(line["error"]["type"], "CONFLICT");
        assert_eq!(line["error"]["reason"], "HOTKEY_IN_USE");
    }

    #[test]
    fn hotkey_validation_and_native_errors_map_to_existing_exit_codes() {
        for (code, reason, exit) in
            [(c::INVALID_CONFIG, "HOTKEY_INVALID", INVALID_CONFIG), (c::UNAVAILABLE, "HOTKEY_REGISTRATION_FAILED", FAILURE)]
        {
            let e = RpcError::new(code, "shortcut error").with_data("reason", reason.into());
            assert_eq!(Failure::from(e).code, exit);
        }
    }

    /// The line for programs carries the typed reason and the exit code, and only the words people see.
    #[test]
    fn the_json_line_carries_the_typed_reason() {
        let e = RpcError::new(c::DENIED, "this account can't use Skydive: HTTP 403")
            .with_data("type", "DENIED".into())
            .with_data("reason", "SKYDIVE_NO_ACCESS".into())
            .with_data("status", 403.into())
            .with_data("body", "not this".into());
        let line: serde_json::Value = serde_json::from_str(&Failure::from(e).json_line()).unwrap();
        let want = serde_json::json!({"error": {"code": c::DENIED, "type": "DENIED", "reason": "SKYDIVE_NO_ACCESS", "status": 403,
            "message": "this account can't use Skydive: HTTP 403"}, "exit": DENIED});
        assert_eq!(line, want);
        let plain: serde_json::Value = serde_json::from_str(&Failure::new(USAGE, "bad").json_line()).unwrap();
        assert_eq!(plain, serde_json::json!({"error": {"message": "bad"}, "exit": USAGE}));
    }

    /// Each kind the Skydive transport uses exits as documented in
    /// `docs/reference/errors.md`. The (reason, status) -> kind table is
    /// pinned in `portos-skydive-transport`'s own tests.
    #[test]
    fn the_kinds_skydive_uses_exit_as_documented() {
        let exit = |code| Failure::from(RpcError::new(code, "x")).code;
        assert_eq!(exit(c::OUTCOME_UNKNOWN), OUTCOME_UNKNOWN);
        assert_eq!(exit(c::DENIED), DENIED);
        for code in [c::UNAVAILABLE, c::UNSUPPORTED, c::OVERLOADED, c::INCOMPATIBLE_PROTOCOL] {
            assert_eq!(exit(code), FAILURE, "{code}");
        }
    }

    /// A running call's refusals (`portos-skydive-session/src/session.rs`, `deps.rs`) exit 1, as
    /// `docs/reference/errors.md` says.
    #[test]
    fn skydive_call_refusals_exit_failure() {
        for (code, reason) in [
            (c::OVERLOADED, "SKYDIVE_BUSY"),
            (c::UNAVAILABLE, "SKYDIVE_CALL_ENDED"),
            (c::UNAVAILABLE, "SKYDIVE_NOT_INTERACTIVE"),
            (c::UNAVAILABLE, "SKYDIVE_NOT_CONFIGURED"),
            (c::UNAVAILABLE, "SKYDIVE_RECORDING_UNAVAILABLE"),
            (c::UNAVAILABLE, "SCREEN_CAPTURE_UNAVAILABLE"),
            (c::UNAVAILABLE, "OVERLAY_UNAVAILABLE"),
            (c::UNAVAILABLE, "SECURE_DESKTOP"),
            (c::UNAVAILABLE, "SKYDIVE_SUSPENDED"),
            (c::UNAVAILABLE, "DATA_DIR_UNWRITABLE"),
            (c::UNAVAILABLE, "WIFEDIVE_SETUP_FAILED"),
            (c::TIMEOUT, "SKYDIVE_NOT_OPEN"),
            // A call that ended without the person ending it (`portos-skydive/src/ends.rs`).
            (c::UNAVAILABLE, "SKYDIVE_CONNECTION_LOST"),
            (c::UNAVAILABLE, "SKYDIVE_PROTOCOL_ERROR"),
            (c::UNAVAILABLE, "SKYDIVE_CLIENT_OVERLOADED"),
            (c::UNAVAILABLE, "SKYDIVE_STORE_UNREADABLE"),
            // A refused offer (`portos-skydive-transport/src/error.rs`).
            (c::INCOMPATIBLE_PROTOCOL, "SKYDIVE_CLIENT_OUTDATED"),
        ] {
            let e = RpcError::new(code, "refused").with_data("reason", serde_json::Value::from(reason));
            assert_eq!(Failure::from(e).code, FAILURE, "{reason}");
        }
    }

    /// A 403 offer (Wifedive CX A5): this account has no Skydive access, exit 8.
    #[test]
    fn an_account_without_skydive_exits_denied() {
        let e = RpcError::new(c::DENIED, "no access").with_data("reason", serde_json::Value::from("SKYDIVE_NO_ACCESS"));
        assert_eq!(Failure::from(e).code, DENIED);
    }

    #[test]
    fn wifedive_teardown_failure_preserves_the_exit_and_reason() {
        for (code, expected) in [(c::UNAVAILABLE, FAILURE), (c::OUTCOME_UNKNOWN, OUTCOME_UNKNOWN)] {
            let error = RpcError::new(code, "overlay could not close").with_data("reason", "SKYDIVE_OVERLAY_TEARDOWN_FAILED".into());
            let failure = Failure::from(error);
            assert_eq!(failure.code, expected);
            assert_eq!(failure.error.unwrap()["reason"], "SKYDIVE_OVERLAY_TEARDOWN_FAILED");
        }
    }

    /// The call library's other refusals (`portos-skydive/src/worker.rs`): a second call is a
    /// `CONFLICT` (exit 7), bad text is `INVALID_PARAMS` (exit 2), as `docs/reference/errors.md` says.
    #[test]
    fn skydive_call_conflicts_and_bad_text_exit_as_documented() {
        let running = RpcError::new(c::CONFLICT, "a call is already running").with_data("reason", "SKYDIVE_ALREADY_RUNNING".into());
        assert_eq!(Failure::from(running).code, TARGET);
        for reason in [
            "TEXT_EMPTY",
            "TEXT_TOO_LONG",
            "TEXT_REQUIRED",
            "TASKS_CURSOR_INVALID",
            "OWN_WINDOWS_INVALID",
            "ANALYTICS_EVENT_INVALID",
            "SETTING_TYPE",
            "SKYDIVE_DELETE_CONFIRM_REQUIRED",
        ] {
            let e = RpcError::new(c::INVALID_PARAMS, "bad text")
                .with_data("type", "INVALID_PARAMS".into())
                .with_data("reason", serde_json::Value::from(reason));
            assert_eq!(Failure::from(e).code, USAGE, "{reason}");
        }
        // A Wifedive instance whose `display` is "off" refuses every call (wire Task 19).
        let off = RpcError::new(c::DENIED, "display off").with_data("reason", "DISPLAY_GRANT_REQUIRED".into());
        assert_eq!(Failure::from(off).code, DENIED);
    }

    /// The Wifedive route's worker failed mid-command (`portos-skydive/src/lib.rs`): the call may
    /// have acted, so it is `OUTCOME_UNKNOWN` and exits 6.
    #[test]
    fn a_wifedive_command_that_failed_midway_exits_outcome_unknown() {
        for reason in ["SKYDIVE_OUTCOME_UNKNOWN", "SKYDIVE_DELETE_INCOMPLETE", "WIFEDIVE_SETUP_FAILED"] {
            let e = RpcError::new(c::OUTCOME_UNKNOWN, "unknown").with_data("reason", reason.into());
            assert_eq!(Failure::from(e).code, OUTCOME_UNKNOWN);
        }
    }

    #[test]
    fn an_unconfirmed_instance_create_exits_outcome_unknown() {
        let error = RpcError::new(c::OUTCOME_UNKNOWN, "unknown").with_data("reason", "INSTANCE_CREATE_UNCONFIRMED".into());
        assert_eq!(Failure::from(error).code, OUTCOME_UNKNOWN);
    }

    #[test]
    fn instance_edit_io_errors_exit_failure() {
        let e = RpcError::internal("could not lock or write the instance")
            .with_data("type", "INTERNAL_ERROR".into())
            .with_data("reason", "INSTANCE_EDIT_FAILED".into());
        assert_eq!(Failure::from(e).code, FAILURE);
    }

    /// The droid's wifedive call link (`portos-agent/src/wifedive.rs`), as another agent's
    /// `start-session` on the droid would see it: refused is `CONFLICT` (exit 7), never sent or
    /// failed is `UNAVAILABLE` (exit 1), no answer is `OUTCOME_UNKNOWN` (exit 6).
    #[test]
    fn wifedive_setup_errors_exit_as_documented() {
        use portos_jsonrpc::error_codes as c;
        for (code, reason, status) in
            [(c::OVERLOADED, "WIFEDIVE_SETUP_BUSY", FAILURE), (c::OUTCOME_UNKNOWN, "WIFEDIVE_SETUP_OUTCOME_UNKNOWN", OUTCOME_UNKNOWN)]
        {
            let error = RpcError::new(code, "setup error").with_data("reason", reason.into());
            assert_eq!(Failure::from(error).code, status);
        }
    }

    #[test]
    fn the_droids_wifedive_link_failures_exit_as_documented() {
        let cases = [
            (c::CONFLICT, "CONFLICT", "WIFEDIVE_REFUSED", TARGET),
            (c::UNAVAILABLE, "UNAVAILABLE", "WIFEDIVE_UNREACHABLE", FAILURE),
            (c::UNAVAILABLE, "UNAVAILABLE", "WIFEDIVE_CALL_FAILED", FAILURE),
            (c::UNAVAILABLE, "UNAVAILABLE", "WIFEDIVE_NOT_AVAILABLE", FAILURE),
            (c::OUTCOME_UNKNOWN, "OUTCOME_UNKNOWN", "WIFEDIVE_OUTCOME_UNKNOWN", OUTCOME_UNKNOWN),
        ];
        for (code, kind, reason, exit) in cases {
            let e = RpcError::new(code, "x").with_data("type", kind.into()).with_data("reason", reason.into());
            assert_eq!(Failure::from(e).code, exit, "{reason}");
        }
    }

    /// The display grant's refusals (`portos-computer-use/src/grant.rs`)
    /// are `DENIED` and exit 8, as `docs/reference/errors.md` says.
    #[test]
    fn display_grant_refusals_exit_denied() {
        for reason in ["DISPLAY_GRANT_REQUIRED", "OUTSIDE_GRANT", "OWN_WINDOW", "ELEVATED_TARGET"] {
            let e = RpcError::new(c::DENIED, "refused").with_data("reason", serde_json::Value::from(reason));
            assert_eq!(Failure::from(e).code, DENIED, "{reason}");
        }
    }
}
