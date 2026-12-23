//! Why a call ended, typed, when the person did not end it (Wifedive CX §5.3): the refusal a `say`
//! or `start` that was waiting on the call answers with, so `portos wifedive say` exits with the
//! reason the droid's card shows. The route's `reason` attribute stays the close reason's label
//! (`edge::ui::reason_code`); the droid maps those labels to the same cards.

use portos_jsonrpc::error_codes;
use portos_skydive_core::input::bus::CloseReason;

use portos_skydive_session::session::{CALL_ENDED, Refusal};

/// The connection went away, or a connect stage after the answer ran out of time (CX C1).
pub(crate) const CONNECTION_LOST: Refusal = Refusal {
    code: error_codes::UNAVAILABLE,
    reason: "SKYDIVE_CONNECTION_LOST",
    message: "the call dropped: the connection was lost; your keyboard and mouse were released",
};

/// The call broke a protocol rule, or a queue that should never fill did: wifedive's fault (CX C2).
pub(crate) const PROTOCOL_ERROR: Refusal = Refusal {
    code: error_codes::UNAVAILABLE,
    reason: "SKYDIVE_PROTOCOL_ERROR",
    message: "the call ended because something went wrong in wifedive; your keyboard and mouse were released",
};

/// The call's tasks and notes could not be kept (the store's write failed mid-call), so it ended
/// (CX C11).
pub(crate) const STORE_UNREADABLE: Refusal = Refusal {
    code: error_codes::UNAVAILABLE,
    reason: "SKYDIVE_STORE_UNREADABLE",
    message: "the call ended because its tasks and notes couldn't be saved",
};

/// The server ended the call for a reason this version knows (`edge::ui::SERVER_ENDS`): Call
/// ended, with the reason's fixed label under Details (CX C3).
const CLIENT_OVERLOADED: Refusal = Refusal {
    code: error_codes::UNAVAILABLE,
    reason: "SKYDIVE_CLIENT_OVERLOADED",
    message: "a required queue filled and the call ended; read its status for details",
};

const SERVER_ENDED: [Refusal; 3] = [
    server_ended("the server ended the call (server_idle_timeout)"),
    server_ended("the server ended the call (server_time_limit)"),
    server_ended("the server ended the call (server_policy)"),
];

const fn server_ended(message: &'static str) -> Refusal {
    Refusal { code: error_codes::UNAVAILABLE, reason: "SKYDIVE_CALL_ENDED", message }
}

/// The refusal for a call that ended for `reason`; `None` when the person or the model ended it.
#[must_use]
pub(crate) fn refusal(reason: CloseReason) -> Option<&'static Refusal> {
    match reason {
        CloseReason::UserStop | CloseReason::Hangup => None,
        CloseReason::ConnectionLost | CloseReason::TransportOverflow(_) | CloseReason::HandshakeTimeout(_) => Some(&CONNECTION_LOST),
        CloseReason::ProtocolError => Some(&PROTOCOL_ERROR),
        CloseReason::ClientOverloaded(_) => Some(&CLIENT_OVERLOADED),
        CloseReason::StoreUnreadable => Some(&STORE_UNREADABLE),
        // The server ended it (a time limit, a policy): Call ended (CX C3), with the reason's label
        // when it is one this version knows; never the server's own text.
        CloseReason::Server(said) => {
            let label = portos_skydive_session::edge::ui::server_label(said);
            let known = portos_skydive_session::edge::ui::SERVER_ENDS.iter().position(|(_, l)| *l == label);
            Some(known.map_or(&CALL_ENDED, |i| &SERVER_ENDED[i]))
        }
    }
}

#[cfg(test)]
mod tests {
    use portos_skydive_core::ids::IdStr;
    use portos_skydive_core::input::bus::HandshakeStage;

    use super::*;

    #[test]
    fn each_end_the_person_did_not_ask_for_is_typed() {
        let reason = |r| refusal(r).map(|r| r.reason);
        assert_eq!(reason(CloseReason::UserStop), None);
        assert_eq!(reason(CloseReason::Hangup), None);
        assert_eq!(reason(CloseReason::ConnectionLost), Some("SKYDIVE_CONNECTION_LOST"));
        assert_eq!(reason(CloseReason::HandshakeTimeout(HandshakeStage::SessionCreated)), Some("SKYDIVE_CONNECTION_LOST"));
        assert_eq!(reason(CloseReason::ProtocolError), Some("SKYDIVE_PROTOCOL_ERROR"));
        let o = portos_skydive_core::overflow::Overflow::full(portos_skydive_core::overflow::OverflowSource::BatchReady, 8);
        assert_eq!(reason(CloseReason::ClientOverloaded(o)), Some("SKYDIVE_CLIENT_OVERLOADED"));
        assert_eq!(reason(CloseReason::StoreUnreadable), Some("SKYDIVE_STORE_UNREADABLE"));
        assert_eq!(reason(CloseReason::Server(None)), Some("SKYDIVE_CALL_ENDED"));
        for (said, label) in portos_skydive_session::edge::ui::SERVER_ENDS {
            let ended = refusal(CloseReason::Server(IdStr::new(said).ok())).unwrap();
            assert_eq!((ended.reason, ended.message), ("SKYDIVE_CALL_ENDED", format!("the server ended the call ({label})").as_str()));
        }
        let secret = refusal(CloseReason::Server(IdStr::new("secret_words").ok())).unwrap();
        assert_eq!(secret.message, CALL_ENDED.message, "an unknown reason is never shown");
        for r in [&CONNECTION_LOST, &PROTOCOL_ERROR, &CLIENT_OVERLOADED, &STORE_UNREADABLE] {
            let e = r.to_rpc_error();
            assert_eq!((e.kind(), e.data.as_ref().and_then(|d| d["reason"].as_str())), (Some("UNAVAILABLE"), Some(r.reason)));
        }
    }
}
