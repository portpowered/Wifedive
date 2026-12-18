//! The typed errors of the transport prototype, and their JSON-RPC form.
//!
//! No variant carries a token, a header value or the account id: messages
//! name what failed, never the secret involved.

use portos_jsonrpc::{RpcError, error_codes};
use serde_json::json;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SkydiveError {
    /// There is no Codex sign-in to borrow (no `auth.json`).
    #[error("no Codex sign-in found: {0}")]
    CredentialsMissing(String),
    /// The sign-in file exists but lacks a token or account id, or is not JSON.
    #[error("the Codex sign-in file is not usable: {0}")]
    CredentialsInvalid(&'static str),
    /// The server answered 401 again after the credentials were re-read.
    #[error("the Skydive server refused the credentials (HTTP 401)")]
    Unauthorized,
    /// A local limit from the app (offer SDP, session body) was exceeded;
    /// nothing was sent.
    #[error("the {what} is {size} bytes, over the {limit}-byte limit")]
    TooLarge { what: &'static str, size: usize, limit: usize },
    /// The offer would go somewhere credentials must not: real credentials
    /// only to `https://chatgpt.com`, fake ones also to a loopback test
    /// server over plain HTTP. Nothing was sent.
    #[error("refusing to send the offer: {0}")]
    EndpointRefused(&'static str),
    /// The request never reached the server (DNS, connect, TLS): safe to retry.
    #[error("cannot reach the Skydive server: {0}")]
    Unavailable(String),
    /// The server answered and did not accept the offer (any status but 201
    /// and 5xx). `code` is the server's `error.code` when it sent one. Three
    /// say what the person can do (Wifedive CX A5, B4, B5): 403, this account
    /// has no Skydive access; 429, the server is busy; 426 (or an `error.code`
    /// naming an outdated client), this version is no longer taken.
    #[error("{}", rejected_message(*status, code.as_deref()))]
    Rejected { status: u16, code: Option<String> },
    /// The offer may have been accepted (sent, then no usable answer): the
    /// server may hold a session. Never retried. The second field names the
    /// stage a failure of the POST itself stopped at (`POST` before the
    /// response arrived, `answer` while its body was read), when it was one.
    #[error("the Skydive offer may have been accepted; outcome unknown: {0}")]
    OutcomeUnknown(String, Option<&'static str>),
    /// The server answered the offer with a 5xx (`status`, in `data.status`): it may hold a
    /// session all the same, so this is [`SkydiveError::OutcomeUnknown`]'s reason and kind, never
    /// retried. A 503 is "busy, and not sure the call started" (Wifedive CX B4).
    #[error("the Skydive offer may have been accepted; outcome unknown: HTTP {status} from the server")]
    ServerError { status: u16 },
    /// Local setup failed before the offer was sent (socket, SDP, offer,
    /// profile, HTTP client). Reason `TRANSPORT`; safe to retry.
    #[error("Skydive setup: {0}")]
    Setup(String),
    /// The WebRTC side failed once the offer may have been accepted (answer,
    /// ICE, DTLS, the session). Reason `TRANSPORT`; not safe to retry.
    #[error("Skydive transport: {0}")]
    Transport(String),
    /// A connect stage ran past its budget. `stage` is one of `POST`,
    /// `answer`, `ICE`, `DTLS`, `DC open`, `session.created`.
    #[error("{}", stage_timeout_message(stage, *budget_ms))]
    StageTimeout { stage: &'static str, budget_ms: u64 },
    /// The session did not start as the app expects (`reason` is a stable
    /// code: `SESSION_CREATED_MISMATCH`, `SERVER_ERROR`, `SERVER_CLOSED`).
    #[error("Skydive session: {detail}")]
    Session { reason: &'static str, detail: String },
}

/// The server's `error.code`s that say this client is too old (with any status but 403 and 429).
const OUTDATED_CODES: [&str; 3] = ["client_outdated", "unsupported_client_version", "upgrade_required"];

/// HTTP 426 Upgrade Required (RFC 9110 §15.5.22): what a server answers a client it no longer takes.
const UPGRADE_REQUIRED: u16 = 426;

/// Whether a rejection says this client is too old: [`UPGRADE_REQUIRED`], or one of
/// [`OUTDATED_CODES`].
fn outdated(status: u16, code: Option<&str>) -> bool {
    status == UPGRADE_REQUIRED || code.is_some_and(|c| OUTDATED_CODES.contains(&c))
}

/// A rejection's message: what it means where the person can act on it, then the status.
fn rejected_message(status: u16, code: Option<&str>) -> String {
    let code_part = code.map_or_else(String::new, |c| format!(" ({c})"));
    match status {
        403 => format!("this account can't use Skydive: HTTP 403{code_part}"),
        429 => format!("OpenAI is busy: HTTP 429{code_part}; try again in a minute"),
        _ if outdated(status, code) => {
            format!("wifedive needs an update: the Skydive server no longer takes this version, HTTP {status}{code_part}")
        }
        _ => format!("the Skydive server rejected the offer: HTTP {status}{code_part}"),
    }
}

/// The reference client's text for a `session.created` timeout, else the
/// stage and budget.
fn stage_timeout_message(stage: &str, budget_ms: u64) -> String {
    if stage == "session.created" {
        "Timed out waiting for Skydive session.created.".to_owned()
    } else {
        format!("Skydive connect timed out at stage {stage} ({budget_ms} ms)")
    }
}

impl SkydiveError {
    /// The stable reason code, for `data.reason`.
    #[must_use]
    pub fn reason(&self) -> &'static str {
        match self {
            SkydiveError::CredentialsMissing(_) => "NO_CREDENTIALS",
            SkydiveError::CredentialsInvalid(_) => "CREDENTIALS_INVALID",
            SkydiveError::Unauthorized => "UNAUTHORIZED",
            SkydiveError::TooLarge { .. } => "TOO_LARGE",
            SkydiveError::EndpointRefused(_) => "ENDPOINT_REFUSED",
            SkydiveError::Unavailable(_) => "SERVER_UNREACHABLE",
            SkydiveError::Rejected { status: 403, .. } => "SKYDIVE_NO_ACCESS",
            SkydiveError::Rejected { status: 429, .. } => "SKYDIVE_BUSY",
            SkydiveError::Rejected { status, code } if outdated(*status, code.as_deref()) => "SKYDIVE_CLIENT_OUTDATED",
            SkydiveError::Rejected { .. } => "OFFER_REJECTED",
            SkydiveError::OutcomeUnknown(..) | SkydiveError::ServerError { .. } => "OFFER_OUTCOME_UNKNOWN",
            SkydiveError::Setup(_) | SkydiveError::Transport(_) => "TRANSPORT",
            SkydiveError::StageTimeout { .. } => "STAGE_TIMEOUT",
            SkydiveError::Session { reason, .. } => reason,
        }
    }

    /// Every stable reason code, for the docs test.
    pub const ALL_REASONS: &'static [&'static str] = &[
        "NO_CREDENTIALS",
        "CREDENTIALS_INVALID",
        "UNAUTHORIZED",
        "TOO_LARGE",
        "ENDPOINT_REFUSED",
        "SERVER_UNREACHABLE",
        "OFFER_REJECTED",
        "SKYDIVE_NO_ACCESS",
        "SKYDIVE_BUSY",
        "SKYDIVE_CLIENT_OUTDATED",
        "OFFER_OUTCOME_UNKNOWN",
        "TRANSPORT",
        "STAGE_TIMEOUT",
        "SESSION_CREATED_MISMATCH",
        "SERVER_ERROR",
        "SERVER_CLOSED",
    ];

    /// Whether the same call may be made again without risk of a second
    /// server session. Only failures known to happen before the offer was
    /// sent qualify (and a refusal by the server: 429 only, as documented).
    /// Once the server answered 201, or the offer may have been accepted, a
    /// session may exist.
    #[must_use]
    pub fn retry_safe(&self) -> bool {
        match self {
            SkydiveError::OutcomeUnknown(..)
            | SkydiveError::ServerError { .. }
            | SkydiveError::Session { .. }
            | SkydiveError::Transport(_)
            | SkydiveError::StageTimeout { .. } => false,
            SkydiveError::Rejected { status, .. } => *status == 429,
            _ => true,
        }
    }

    /// The typed JSON-RPC error (`data.type`, `data.reason`). Every error
    /// has a typed code, so `RpcError::new` sets `data.type`.
    #[must_use]
    pub fn to_rpc_error(&self) -> RpcError {
        let code = match self {
            SkydiveError::Unauthorized | SkydiveError::EndpointRefused(_) => error_codes::DENIED,
            SkydiveError::Rejected { status: 403, .. } => error_codes::DENIED,
            SkydiveError::Rejected { status: 429, .. } => error_codes::OVERLOADED,
            // The app sent something the server will not take (400 and the
            // like): a protocol mismatch, not a server outage.
            SkydiveError::Rejected { .. } => error_codes::INCOMPATIBLE_PROTOCOL,
            SkydiveError::TooLarge { .. } => error_codes::UNSUPPORTED,
            SkydiveError::OutcomeUnknown(..) | SkydiveError::ServerError { .. } => error_codes::OUTCOME_UNKNOWN,
            _ => error_codes::UNAVAILABLE,
        };
        let mut error = RpcError::new(code, self.to_string()).with_data("reason", json!(self.reason()));
        if let SkydiveError::StageTimeout { stage, budget_ms } = self {
            error = error.with_data("stage", json!(stage)).with_data("budget_ms", json!(budget_ms));
        }
        if let SkydiveError::OutcomeUnknown(_, Some(stage)) = self {
            error = error.with_data("stage", json!(stage));
        }
        if let SkydiveError::Rejected { status, .. } | SkydiveError::ServerError { status } = self {
            error = error.with_data("status", json!(status));
        }
        error
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_unknown_maps_to_its_code_and_is_not_retry_safe() {
        let e = SkydiveError::OutcomeUnknown("timed out after sending".into(), Some("POST"));
        assert!(!e.retry_safe());
        let rpc = e.to_rpc_error();
        assert_eq!(rpc.code, error_codes::OUTCOME_UNKNOWN);
        assert_eq!(rpc.kind(), Some("OUTCOME_UNKNOWN"));
        assert_eq!(rpc.data.as_ref().and_then(|d| d.get("reason")).and_then(|r| r.as_str()), Some("OFFER_OUTCOME_UNKNOWN"));
        assert_eq!(rpc.data.as_ref().and_then(|d| d.get("stage")).and_then(|r| r.as_str()), Some("POST"));
        assert!(SkydiveError::OutcomeUnknown("x".into(), None).to_rpc_error().data.unwrap().get("stage").is_none());
    }

    #[test]
    fn a_server_error_carries_its_status() {
        let e = SkydiveError::ServerError { status: 503 };
        assert!(!e.retry_safe());
        assert_eq!(e.to_string(), "the Skydive offer may have been accepted; outcome unknown: HTTP 503 from the server");
        let data = e.to_rpc_error().data.unwrap();
        assert_eq!(
            (data["type"].as_str(), data["reason"].as_str(), data["status"].as_u64()),
            (Some("OUTCOME_UNKNOWN"), Some("OFFER_OUTCOME_UNKNOWN"), Some(503))
        );
        assert!(SkydiveError::OutcomeUnknown("x".into(), None).to_rpc_error().data.unwrap().get("status").is_none());
    }

    #[test]
    fn the_session_created_timeout_has_the_reference_text() {
        let e = SkydiveError::StageTimeout { stage: "session.created", budget_ms: 1553 };
        assert_eq!(e.to_string(), "Timed out waiting for Skydive session.created.");
        let data = e.to_rpc_error().data.unwrap();
        assert_eq!((data["stage"].as_str(), data["budget_ms"].as_u64()), (Some("session.created"), Some(1553)));
    }

    #[test]
    fn rejections_are_typed() {
        let rpc = SkydiveError::Rejected { status: 400, code: Some("invalid_offer".into()) }.to_rpc_error();
        assert_eq!(rpc.kind(), Some("INCOMPATIBLE_PROTOCOL"));
        assert!(rpc.message.contains("invalid_offer"));
        assert_eq!(SkydiveError::Unauthorized.to_rpc_error().kind(), Some("DENIED"));
        assert_eq!(SkydiveError::Rejected { status: 429, code: None }.to_rpc_error().kind(), Some("OVERLOADED"));
        let big = SkydiveError::TooLarge { what: "offer SDP", size: 11, limit: 10 }.to_rpc_error();
        assert_eq!(big.kind(), Some("UNSUPPORTED"));
        assert_eq!(SkydiveError::EndpointRefused("no").to_rpc_error().kind(), Some("DENIED"));
    }

    fn one_of_each() -> Vec<SkydiveError> {
        let session = |reason| SkydiveError::Session { reason, detail: "d".into() };
        let mut all = vec![
            SkydiveError::CredentialsMissing("x".into()),
            SkydiveError::CredentialsInvalid("x"),
            SkydiveError::Unauthorized,
            SkydiveError::TooLarge { what: "w", size: 2, limit: 1 },
            SkydiveError::EndpointRefused("x"),
            SkydiveError::Unavailable("x".into()),
            SkydiveError::Rejected { status: 400, code: None },
            SkydiveError::Rejected { status: 403, code: None },
            SkydiveError::Rejected { status: 429, code: None },
            SkydiveError::Rejected { status: 426, code: None },
            SkydiveError::OutcomeUnknown("x".into(), None),
            SkydiveError::ServerError { status: 503 },
            SkydiveError::Setup("x".into()),
            SkydiveError::Transport("x".into()),
        ];
        all.push(SkydiveError::StageTimeout { stage: "DC open", budget_ms: 8000 });
        all.extend(["SESSION_CREATED_MISMATCH", "SERVER_ERROR", "SERVER_CLOSED"].map(session));
        all
    }

    #[test]
    fn every_error_has_a_type_and_a_listed_reason() {
        let mut seen = vec![];
        for e in one_of_each() {
            let rpc = e.to_rpc_error();
            let data = rpc.data.as_ref().expect("data");
            assert!(data.get("type").and_then(|t| t.as_str()).is_some(), "{e:?} has no data.type");
            assert_eq!(data["reason"], e.reason());
            assert!(SkydiveError::ALL_REASONS.contains(&e.reason()), "{} missing from ALL_REASONS", e.reason());
            seen.push(e.reason());
        }
        for r in SkydiveError::ALL_REASONS {
            assert!(seen.contains(r), "{r} has no variant in the test");
        }
    }

    #[test]
    fn nothing_after_the_offer_is_retry_safe() {
        for e in one_of_each() {
            let after_offer = matches!(
                e,
                SkydiveError::OutcomeUnknown(..)
                    | SkydiveError::ServerError { .. }
                    | SkydiveError::Session { .. }
                    | SkydiveError::Transport(_)
                    | SkydiveError::StageTimeout { .. }
            );
            // A refusal is retry-safe only when it is 429 (busy).
            let rejected = matches!(e, SkydiveError::Rejected { status, .. } if status != 429);
            assert_eq!(e.retry_safe(), !after_offer && !rejected, "{e:?}");
        }
        assert!(SkydiveError::Setup("x".into()).retry_safe());
        assert!(SkydiveError::Rejected { status: 429, code: None }.retry_safe());
        assert!(!SkydiveError::Rejected { status: 400, code: None }.retry_safe());
        assert!(!SkydiveError::StageTimeout { stage: "session.created", budget_ms: 1553 }.retry_safe());
    }

    /// The (reason, status) -> kind table; a changed mapping fails here.
    #[test]
    fn the_kind_table_is_pinned() {
        let rej = |status| SkydiveError::Rejected { status, code: None };
        let session = |reason| SkydiveError::Session { reason, detail: "d".into() };
        let table: Vec<(SkydiveError, &str, &str)> = vec![
            (SkydiveError::CredentialsMissing("x".into()), "NO_CREDENTIALS", "UNAVAILABLE"),
            (SkydiveError::CredentialsInvalid("x"), "CREDENTIALS_INVALID", "UNAVAILABLE"),
            (SkydiveError::Unauthorized, "UNAUTHORIZED", "DENIED"),
            (SkydiveError::TooLarge { what: "w", size: 2, limit: 1 }, "TOO_LARGE", "UNSUPPORTED"),
            (SkydiveError::EndpointRefused("x"), "ENDPOINT_REFUSED", "DENIED"),
            (SkydiveError::Unavailable("x".into()), "SERVER_UNREACHABLE", "UNAVAILABLE"),
            (rej(400), "OFFER_REJECTED", "INCOMPATIBLE_PROTOCOL"),
            (rej(404), "OFFER_REJECTED", "INCOMPATIBLE_PROTOCOL"),
            (rej(403), "SKYDIVE_NO_ACCESS", "DENIED"),
            (rej(429), "SKYDIVE_BUSY", "OVERLOADED"),
            (rej(426), "SKYDIVE_CLIENT_OUTDATED", "INCOMPATIBLE_PROTOCOL"),
            (
                SkydiveError::Rejected { status: 400, code: Some("client_outdated".into()) },
                "SKYDIVE_CLIENT_OUTDATED",
                "INCOMPATIBLE_PROTOCOL",
            ),
            (SkydiveError::OutcomeUnknown("x".into(), None), "OFFER_OUTCOME_UNKNOWN", "OUTCOME_UNKNOWN"),
            (SkydiveError::ServerError { status: 503 }, "OFFER_OUTCOME_UNKNOWN", "OUTCOME_UNKNOWN"),
            (SkydiveError::Setup("x".into()), "TRANSPORT", "UNAVAILABLE"),
            (SkydiveError::Transport("x".into()), "TRANSPORT", "UNAVAILABLE"),
            (SkydiveError::StageTimeout { stage: "ICE", budget_ms: 8000 }, "STAGE_TIMEOUT", "UNAVAILABLE"),
            (session("SESSION_CREATED_MISMATCH"), "SESSION_CREATED_MISMATCH", "UNAVAILABLE"),
            (session("SERVER_ERROR"), "SERVER_ERROR", "UNAVAILABLE"),
            (session("SERVER_CLOSED"), "SERVER_CLOSED", "UNAVAILABLE"),
        ];
        for (error, reason, kind) in table {
            let rpc = error.to_rpc_error();
            assert_eq!((rpc.data.as_ref().unwrap()["reason"].as_str().unwrap(), rpc.kind().unwrap()), (reason, kind), "{error:?}");
        }
    }

    /// The rejections the person can act on say so first (Wifedive CX A5, B4, B5).
    #[test]
    fn rejections_say_what_the_person_can_do() {
        let message = |status, code: Option<&str>| SkydiveError::Rejected { status, code: code.map(Into::into) }.to_string();
        assert_eq!(message(403, None), "this account can't use Skydive: HTTP 403");
        assert_eq!(message(429, Some("rate_limited")), "OpenAI is busy: HTTP 429 (rate_limited); try again in a minute");
        assert!(message(426, None).starts_with("wifedive needs an update: "), "{}", message(426, None));
        assert!(message(400, Some("unsupported_client_version")).starts_with("wifedive needs an update: "));
        assert_eq!(message(400, Some("invalid_offer")), "the Skydive server rejected the offer: HTTP 400 (invalid_offer)");
    }

    #[test]
    fn server_closed_withholds_the_servers_text() {
        let closed = r#"{"type":"session.closed","reason":"secret words"}"#;
        let e = crate::events::check_session_created(closed, "s", 1, &json!({})).unwrap_err();
        assert!(!e.to_string().contains("secret"));
        assert_eq!(e.reason(), "SERVER_CLOSED");
    }
}
