//! The data-channel events milestone M1 needs, as the app writes them.
//!
//! - the server's first event must be `session.created` for the session the
//!   answer named, echoing the request's state revision and history;
//! - the client then sends its startup `telemetry.report`;
//! - `session.close` ends the session.
//!
//! Event ids the client makes are upper-case UUIDs, as the app's.

use std::time::SystemTime;

use serde_json::Value;
use skydive_protocol::{
    ClientEvent, ServerEventType, SessionClose, StartupRecord, StartupTimings, TelemetryRecord, TelemetryReport, webrtc,
};

use crate::error::SkydiveError;

/// NTP time (since 1900) minus Unix time (since 1970), in milliseconds.
pub const NTP_UNIX_OFFSET_MS: u64 = webrtc::TIMING_NTP_UNIX_OFFSET_MS;

/// Now, in NTP milliseconds.
#[must_use]
pub fn ntp_now_ms() -> u64 {
    // A stamp on an outgoing event, not a deadline (F30 allows this form).
    let unix_ms = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    unix_ms + NTP_UNIX_OFFSET_MS
}

/// A client event id.
#[must_use]
pub fn event_id() -> String {
    uuid::Uuid::new_v4().to_string().to_uppercase()
}

/// The `type` of a server event, if it is a JSON object with one.
#[must_use]
pub fn event_type(text: &str) -> Option<String> {
    serde_json::from_str::<Value>(text).ok()?.get("type")?.as_str().map(str::to_owned)
}

/// Reads the event type without building a JSON tree for the surrounding payload.
#[must_use]
pub fn event_type_borrowed(text: &str) -> Option<std::borrow::Cow<'_, str>> {
    use std::borrow::Cow;

    use serde::de::{IgnoredAny, MapAccess, Visitor};

    #[derive(serde::Deserialize)]
    struct Key<'a>(#[serde(borrow)] Cow<'a, str>);

    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Kind<'a> {
        String(#[serde(borrow)] Cow<'a, str>),
        Other(IgnoredAny),
    }

    struct EventType;
    impl<'de> Visitor<'de> for EventType {
        type Value = Option<Cow<'de, str>>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a server event object")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut kind = None;
            while let Some(Key(key)) = map.next_key()? {
                if key == "type" {
                    kind = match map.next_value()? {
                        Kind::String(text) => Some(text),
                        Kind::Other(_) => None,
                    };
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(kind)
        }
    }

    let mut parser = serde_json::Deserializer::from_str(text);
    let kind = serde::Deserializer::deserialize_map(&mut parser, EventType).ok()?;
    parser.end().ok()?;
    kind
}

/// What `session.created` told us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionCreated {
    pub session_id: String,
    pub state_revision: i64,
    pub window_index: u64,
}

/// Checks the server's first event: `session.created` for `session_id`
/// with the request's `revision` and every field of its `history`.
pub fn check_session_created(text: &str, session_id: &str, revision: i64, history: &Value) -> Result<SessionCreated, SkydiveError> {
    let mismatch = |detail: String| SkydiveError::Session { reason: "SESSION_CREATED_MISMATCH", detail };
    let doc: Value = serde_json::from_str(text).map_err(|_| mismatch("the first event is not JSON".into()))?;
    let kind = doc["type"].as_str();
    // Looked at field by field before the typed read, so that a refusal names the field and never
    // quotes the event.
    match kind.and_then(ServerEventType::named) {
        Some(ServerEventType::SessionCreated) => {}
        Some(ServerEventType::ServerError) => {
            // Only plain tokens: the server's free-text `message` may echo
            // what we sent, so it never reaches an error or a log.
            let code = token(doc["error"]["code"].as_str(), "unknown");
            let kind = token(doc["error"]["type"].as_str(), "error");
            let param = token(doc["error"]["param"].as_str(), "none");
            let message = if doc["error"]["message"].as_str().is_some_and(|m| !m.is_empty()) { "withheld" } else { "none" };
            return Err(SkydiveError::Session {
                reason: "SERVER_ERROR",
                detail: format!("the server sent {kind}/{code} before session.created (param {param}, message {message})"),
            });
        }
        Some(ServerEventType::SessionClosed) => {
            // The server's free-text `reason` is withheld, like `error.message`.
            return Err(SkydiveError::Session { reason: "SERVER_CLOSED", detail: "the server closed the session".into() });
        }
        _ => return Err(mismatch(format!("the first event is {}, not session.created", kind.unwrap_or("untyped")))),
    }
    let s = &doc["session"];
    let id = s["id"].as_str().unwrap_or_default();
    if id != session_id {
        return Err(mismatch("session.created names another session than the answer".into()));
    }
    let state_revision = s["state_revision"].as_i64().ok_or_else(|| mismatch("session.created has no state_revision".into()))?;
    if state_revision != revision {
        return Err(mismatch(format!("state_revision {state_revision}, the request had {revision}")));
    }
    let window_index = s["window_index"].as_u64().ok_or_else(|| mismatch("session.created has no window_index".into()))?;
    if let Some(sent) = history.as_object() {
        for (key, value) in sent {
            if &s["history"][key] != value {
                return Err(mismatch(format!("history.{key} differs from the request")));
            }
        }
    }
    Ok(SessionCreated { session_id: id.to_owned(), state_revision, window_index })
}

/// The longest token [`token`] keeps.
const TOKEN_MAX: usize = 100;

/// `value` if it is a short plain token (letters, digits, `_ . - [ ]`),
/// else `fallback` when absent or `unprintable`.
fn token(value: Option<&str>, fallback: &str) -> String {
    match value {
        Some(v)
            if !v.is_empty()
                && v.len() <= TOKEN_MAX
                && v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '[' | ']')) =>
        {
            v.to_owned()
        }
        Some(_) => "unprintable".to_owned(),
        None => fallback.to_owned(),
    }
}

/// The startup `telemetry.report` the app sends right after `session.created`.
#[must_use]
pub fn startup_telemetry(
    offer_to_data_channel_open_ms: u64,
    data_channel_open_to_session_created_ms: u64,
    observed_at_ntp_ms: u64,
) -> String {
    let data = StartupTimings { offer_to_data_channel_open_ms, data_channel_open_to_session_created_ms };
    let records = [TelemetryRecord::Startup(StartupRecord { observed_at_ntp_ms, data })];
    write(&ClientEvent::TelemetryReport(TelemetryReport { event_id: event_id().into(), records: records.as_slice().into() }))
}

/// `session.close`.
#[must_use]
pub fn session_close() -> String {
    write(&ClientEvent::SessionClose(SessionClose { event_id: event_id().into() }))
}

/// A client event as JSON. These types always have one.
fn write(event: &ClientEvent<'_>) -> String {
    serde_json::to_string(event).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn created(revision: i64, number: u64) -> String {
        json!({"type": "session.created", "event_id": "event_0123456789abcdefghijk", "session": {
            "id": "sess_1", "state_revision": revision, "window_index": 0,
            "history": {"id": "H", "number": number, "resume": false, "retention_days": 30, "remaining_items": 0},
            "computer": {"platform": "macos"}}})
        .to_string()
    }

    #[test]
    fn session_created_must_echo_the_request() {
        let history = json!({"id": "H", "number": 91, "resume": false, "retention_days": 30, "remaining_items": 0});
        let ok = check_session_created(&created(100, 91), "sess_1", 100, &history).unwrap();
        assert_eq!(ok, SessionCreated { session_id: "sess_1".into(), state_revision: 100, window_index: 0 });
        let reason = |r: Result<SessionCreated, SkydiveError>| r.unwrap_err().reason();
        assert_eq!(reason(check_session_created(&created(101, 91), "sess_1", 100, &history)), "SESSION_CREATED_MISMATCH");
        assert_eq!(reason(check_session_created(&created(100, 92), "sess_1", 100, &history)), "SESSION_CREATED_MISMATCH");
        assert_eq!(reason(check_session_created(&created(100, 91), "sess_2", 100, &history)), "SESSION_CREATED_MISMATCH");
        let err = r#"{"type":"error","error":{"type":"invalid_request_error","code":"invalid_session","message":"m"}}"#;
        assert_eq!(reason(check_session_created(err, "sess_1", 100, &history)), "SERVER_ERROR");
        let leaky = r#"{"type":"error","error":{"type":"invalid_request_error","code":"invalid_session",
            "message":"Bearer SECRET in your request","param":"session.state_snapshot.deferred_tasks.ids"}}"#;
        let detail = check_session_created(leaky, "sess_1", 100, &history).unwrap_err().to_string();
        assert!(!detail.contains("SECRET") && !detail.contains("Bearer"), "{detail}");
        assert!(detail.contains("invalid_request_error/invalid_session"), "{detail}");
        assert!(detail.contains("session.state_snapshot.deferred_tasks.ids"), "{detail}");
        let odd = r#"{"type":"error","error":{"code":"x y SECRET"}}"#;
        let detail = check_session_created(odd, "sess_1", 100, &history).unwrap_err().to_string();
        assert!(!detail.contains("SECRET"), "{detail}");
        let closed = r#"{"type":"session.closed","reason":"server_closed"}"#;
        assert_eq!(reason(check_session_created(closed, "sess_1", 100, &history)), "SERVER_CLOSED");
        let other = r#"{"type":"memory.history.request"}"#;
        assert_eq!(reason(check_session_created(other, "sess_1", 100, &history)), "SESSION_CREATED_MISMATCH");
    }

    #[test]
    fn client_events_have_the_app_shape() {
        let close: Value = serde_json::from_str(&session_close()).unwrap();
        assert_eq!(close["type"], "session.close");
        let id = close["event_id"].as_str().unwrap();
        assert_eq!(id.len(), 36);
        assert_eq!(id, id.to_uppercase());

        let t: Value = serde_json::from_str(&startup_telemetry(1687, 0, 3_975_000_000_000)).unwrap();
        assert_eq!(t["type"], "telemetry.report");
        assert_eq!(t["records"][0]["type"], "startup");
        assert_eq!(t["records"][0]["observed_at_ntp_ms"], 3_975_000_000_000_u64);
        assert_eq!(t["records"][0]["data"], json!({"offer_to_data_channel_open_ms": 1687, "data_channel_open_to_session_created_ms": 0}));
        assert!(ntp_now_ms() > NTP_UNIX_OFFSET_MS);
        assert_eq!(event_type(r#"{"type":"x"}"#).as_deref(), Some("x"));
        assert_eq!(event_type("[]"), None);
    }
}
