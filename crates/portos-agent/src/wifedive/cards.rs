//! The Wifedive CX §5 error cards the droid shows for its call: a call that ended without the
//! person ending it ([`end_card`], from the route's `reason` attribute), and a call message that
//! failed for a reason the person can act on ([`card_for`], from the typed reason `portos` gives
//! on its machine-readable error line, since its exit code alone does not say which). A
//! [`CallNotice`] is shown during a call. The page's `errors.js` has each card's title and lines.

use portos_jsonrpc::{ErrorCode, RpcError, error_codes};

use crate::settings::typed;

/// The call dropped (CX C1).
pub const CONNECTION_LOST: &str = "SKYDIVE_CONNECTION_LOST";
/// The call broke a protocol rule: wifedive's fault (CX C2).
pub const PROTOCOL_ERROR: &str = "SKYDIVE_PROTOCOL_ERROR";
/// The server ended the call (CX C3).
pub const CALL_ENDED: &str = "SKYDIVE_CALL_ENDED";
/// The call's tasks and notes could not be saved, so it ended (CX C11).
pub const STORE_UNREADABLE: &str = "SKYDIVE_STORE_UNREADABLE";
/// The server refused this computer's earlier call history; the call started again without it.
pub const HISTORY_REFUSED: &str = "SKYDIVE_HISTORY_REFUSED";
/// The call goes on with text while the microphone is unavailable (CX C8).
pub const MICROPHONE_UNAVAILABLE: &str = "MICROPHONE_UNAVAILABLE";

/// A successful status update that has a card while the call continues.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum CallNotice {
    #[serde(rename = "SKYDIVE_STORE_UNREADABLE")]
    SavedTasksUnreadable,
    #[serde(rename = "SKYDIVE_HISTORY_REFUSED")]
    HistoryRefused,
    #[serde(rename = "MICROPHONE_UNAVAILABLE")]
    MicrophoneUnavailable,
}

impl CallNotice {
    pub(super) fn from_code(code: &str) -> Option<Self> {
        match code {
            STORE_UNREADABLE => Some(Self::SavedTasksUnreadable),
            HISTORY_REFUSED => Some(Self::HistoryRefused),
            _ => None,
        }
    }
}
/// A secure desktop stayed up past `secure_desktop_wait_ms` (CX C5).
pub const SECURE_DESKTOP: &str = "SECURE_DESKTOP";
/// The display grant is off, or the display went away (CX B6).
pub const DISPLAY_GRANT_REQUIRED: &str = "DISPLAY_GRANT_REQUIRED";
/// This account has no Skydive access (CX A5).
pub const NO_ACCESS: &str = "SKYDIVE_NO_ACCESS";
/// The server is busy (CX B4).
pub const BUSY: &str = "SKYDIVE_BUSY";
/// The server answered 503 to the offer: busy, and not sure the call started (CX B4, as amended
/// 2026-12-16). Still `OUTCOME_UNKNOWN`: the offer may have started a call.
pub const BUSY_UNSURE: &str = "SKYDIVE_BUSY_UNSURE";
/// The server no longer takes this version (CX B5).
pub const CLIENT_OUTDATED: &str = "SKYDIVE_CLIENT_OUTDATED";
/// The screen cannot be captured (CX A6, C10).
pub const SCREEN_CAPTURE_UNAVAILABLE: &str = "SCREEN_CAPTURE_UNAVAILABLE";
/// Not signed in, or the sign-in cannot be refreshed (CX B1, reused).
pub const AGENT_NOT_READY: &str = "AGENT_NOT_READY";
/// No network, or media cannot connect (CX B2, B3, reused).
pub const CALL_FAILED: &str = "CALL_FAILED";

/// The computer went to sleep, which ended the call (wave 3 Task 46). No card: the person did it,
/// so the droid just goes back to sleep, as after a screen lock.
pub const SUSPENDED: &str = "SKYDIVE_SUSPENDED";

/// The typed reasons of a call that ended because of something the person did: no card, the droid
/// sleeps.
const QUIET: [&str; 1] = [SUSPENDED];

/// Whether `reason` ended the call for something the person did ([`SUSPENDED`]): no card.
#[must_use]
pub fn is_quiet(reason: &str) -> bool {
    QUIET.contains(&reason)
}

/// Every card for a failed call: shown for a while, then the droid sleeps.
pub const ALL: [&str; 13] = [
    CONNECTION_LOST,
    PROTOCOL_ERROR,
    CALL_ENDED,
    STORE_UNREADABLE,
    SECURE_DESKTOP,
    DISPLAY_GRANT_REQUIRED,
    NO_ACCESS,
    BUSY,
    BUSY_UNSURE,
    CLIENT_OUTDATED,
    SCREEN_CAPTURE_UNAVAILABLE,
    AGENT_NOT_READY,
    CALL_FAILED,
];

/// The route's `reason` labels (`portos-skydive` `edge::ui::reason_code` and the session watch's
/// own) that end a call with a card, and the card. `user_stop` and `hangup` have none.
const ENDS: [(&str, ErrorCode, &str, &str); 11] = [
    ("connection_lost", error_codes::UNAVAILABLE, CONNECTION_LOST, "the call dropped: the connection was lost"),
    // Media never connected: a firewall or VPN may be in the way (CX B3).
    ("handshake_timeout", error_codes::UNAVAILABLE, CALL_FAILED, "Skydive connect timed out at stage handshake"),
    ("session_created_timeout", error_codes::UNAVAILABLE, CALL_FAILED, "Skydive connect timed out at stage session.created"),
    ("protocol_error", error_codes::UNAVAILABLE, PROTOCOL_ERROR, "the call ended because something went wrong in wifedive"),
    ("client_overloaded", error_codes::UNAVAILABLE, PROTOCOL_ERROR, "the call ended because wifedive fell behind"),
    ("store_unreadable", error_codes::UNAVAILABLE, STORE_UNREADABLE, "the call ended because its tasks and notes couldn't be saved"),
    ("server", error_codes::UNAVAILABLE, CALL_ENDED, "the server ended the call"),
    // The server's reasons the worker knows, as its fixed labels (CX C3: under Details).
    ("server_idle_timeout", error_codes::UNAVAILABLE, CALL_ENDED, "the server ended the call (server_idle_timeout)"),
    ("server_time_limit", error_codes::UNAVAILABLE, CALL_ENDED, "the server ended the call (server_time_limit)"),
    ("server_policy", error_codes::UNAVAILABLE, CALL_ENDED, "the server ended the call (server_policy)"),
    ("SECURE_DESKTOP", error_codes::UNAVAILABLE, SECURE_DESKTOP, "an administrator prompt or the sign-in screen stayed up"),
];

/// What a card adds when the call ended while a desktop action ran (CX C1).
pub const MID_ACTION: &str = "the last action may not have finished, so check the screen";

/// The card for a call that ended with the route's `reason` label, or `None` (the person or the
/// model ended it, or a label this droid does not know). `working`: a desktop action was running
/// when it ended, which the card says may not have finished.
#[must_use]
pub fn end_card(label: &str, working: bool) -> Option<RpcError> {
    let (code, reason, message) = if label == DISPLAY_GRANT_REQUIRED {
        (error_codes::DENIED, DISPLAY_GRANT_REQUIRED, "the display the call acts on was disconnected".to_owned())
    } else {
        let (_, code, reason, message) = ENDS.iter().find(|(l, ..)| *l == label)?;
        (*code, *reason, format!("{message}; your keyboard and mouse were released"))
    };
    Some(typed(code, reason, if working { format!("{message}; {MID_ACTION}") } else { message }))
}

/// The typed reasons (`data.reason`) of a failed call message that have a card, and the card.
const REASONS: [(&str, ErrorCode, &str); 12] = [
    ("SKYDIVE_NO_ACCESS", error_codes::DENIED, NO_ACCESS),
    ("SKYDIVE_BUSY", error_codes::OVERLOADED, BUSY),
    ("SKYDIVE_CLIENT_OUTDATED", error_codes::INCOMPATIBLE_PROTOCOL, CLIENT_OUTDATED),
    ("DISPLAY_GRANT_REQUIRED", error_codes::DENIED, DISPLAY_GRANT_REQUIRED),
    ("SCREEN_CAPTURE_UNAVAILABLE", error_codes::UNAVAILABLE, SCREEN_CAPTURE_UNAVAILABLE),
    ("SKYDIVE_STORE_UNREADABLE", error_codes::UNAVAILABLE, STORE_UNREADABLE),
    ("SKYDIVE_CLIENT_OVERLOADED", error_codes::UNAVAILABLE, PROTOCOL_ERROR),
    ("NO_CREDENTIALS", error_codes::UNAVAILABLE, AGENT_NOT_READY),
    ("CREDENTIALS_INVALID", error_codes::UNAVAILABLE, AGENT_NOT_READY),
    ("UNAUTHORIZED", error_codes::DENIED, AGENT_NOT_READY),
    ("SERVER_UNREACHABLE", error_codes::UNAVAILABLE, CALL_FAILED),
    ("STAGE_TIMEOUT", error_codes::UNAVAILABLE, CALL_FAILED),
];

/// The HTTP status of a busy server whose answer leaves the call's start unknown.
const SERVICE_UNAVAILABLE: u64 = 503;

/// The card for a failed call message with the typed `reason` and HTTP `status` it came with: its
/// code and reason. `unknown` is whether its outcome is unknown (`portos` exit 6): that one keeps
/// `OUTCOME_UNKNOWN`, and only a 503 has a card of its own.
#[must_use]
pub fn card_for(reason: &str, status: Option<u64>, unknown: bool) -> Option<(ErrorCode, &'static str)> {
    if unknown {
        return (status == Some(SERVICE_UNAVAILABLE)).then_some((error_codes::OUTCOME_UNKNOWN, BUSY_UNSURE));
    }
    REASONS.iter().find(|(r, ..)| *r == reason).map(|(_, code, card)| (*code, *card))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn reason(e: &RpcError) -> &str {
        e.data.as_ref().unwrap()["reason"].as_str().unwrap()
    }

    #[test]
    fn an_end_the_person_did_not_ask_for_has_a_card() {
        for (label, want) in [
            ("connection_lost", CONNECTION_LOST),
            ("handshake_timeout", CALL_FAILED),
            ("session_created_timeout", CALL_FAILED),
            ("protocol_error", PROTOCOL_ERROR),
            ("client_overloaded", PROTOCOL_ERROR),
            ("store_unreadable", STORE_UNREADABLE),
            ("server", CALL_ENDED),
            ("SECURE_DESKTOP", SECURE_DESKTOP),
            ("DISPLAY_GRANT_REQUIRED", DISPLAY_GRANT_REQUIRED),
        ] {
            let e = end_card(label, false).unwrap();
            assert_eq!(reason(&e), want, "{label}");
            assert!(e.kind().is_some(), "{label} is typed");
            assert!(ALL.contains(&want));
        }
        assert!(end_card("connection_lost", false).unwrap().message.ends_with("your keyboard and mouse were released"));
        assert!(end_card("connection_lost", true).unwrap().message.ends_with(MID_ACTION), "CX C1: an action was running");
        // The firewall words of the reused card (CX B3).
        assert!(end_card("handshake_timeout", false).unwrap().message.starts_with("Skydive connect timed out at stage"));
        for label in ["user_stop", "hangup", "SKYDIVE_CALL_ENDED", "SKYDIVE_SUSPENDED", "something-new"] {
            assert!(end_card(label, true).is_none(), "{label}");
        }
    }

    /// The server's reasons the worker knows reach the card as their fixed labels, under Details
    /// (CX C3); anything else the worker sends as `server`, with no reason.
    #[test]
    fn a_server_end_shows_its_label_and_never_the_servers_words() {
        for label in ["server_idle_timeout", "server_time_limit", "server_policy"] {
            let e = end_card(label, false).unwrap();
            assert_eq!(reason(&e), CALL_ENDED, "{label}");
            assert!(e.message.starts_with(&format!("the server ended the call ({label})")), "{}", e.message);
        }
        assert!(end_card("server", false).unwrap().message.starts_with("the server ended the call;"));
    }

    #[test]
    fn the_typed_reason_names_the_card() {
        let card = |reason| card_for(reason, None, false).map(|(_, r)| r);
        assert_eq!(card("SKYDIVE_NO_ACCESS"), Some(NO_ACCESS));
        assert_eq!(card("SKYDIVE_BUSY"), Some(BUSY));
        assert_eq!(card("SKYDIVE_CLIENT_OUTDATED"), Some(CLIENT_OUTDATED));
        assert_eq!(card("DISPLAY_GRANT_REQUIRED"), Some(DISPLAY_GRANT_REQUIRED));
        assert_eq!(card("NO_CREDENTIALS"), Some(AGENT_NOT_READY));
        assert_eq!(card("SERVER_UNREACHABLE"), Some(CALL_FAILED));
        assert_eq!(card("STAGE_TIMEOUT"), Some(CALL_FAILED));
        assert_eq!(card("SKYDIVE_ALREADY_RUNNING"), None);
        // A 503: busy, and the call may have started, so still OUTCOME_UNKNOWN (CX B4).
        assert_eq!(card_for("OFFER_OUTCOME_UNKNOWN", Some(503), true), Some((error_codes::OUTCOME_UNKNOWN, BUSY_UNSURE)));
        assert_eq!(card_for("OFFER_OUTCOME_UNKNOWN", None, true), None);
        assert_eq!(card_for("SKYDIVE_BUSY", None, true), None, "an unknown outcome never gets a retry-safe card");
        for (_, _, r) in REASONS {
            assert!(ALL.contains(&r), "{r}");
        }
    }

    /// The computer's sleep ended the call: the person did it, so neither the end nor a failed
    /// message has a card, and it is not one of the cards.
    #[test]
    fn sleep_has_no_card() {
        assert!(is_quiet(SUSPENDED) && !is_quiet("SKYDIVE_CALL_ENDED"));
        assert!(end_card(SUSPENDED, true).is_none());
        assert_eq!(card_for(SUSPENDED, None, false), None);
        assert!(!ALL.contains(&SUSPENDED));
    }
}
