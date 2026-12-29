//! W1: the identity Skydive presents, frozen as the macOS app recorded it.
//!
//! Two files under `profiles/`, compiled in:
//! - `macos-recorded.json`: endpoint, headers (bar the two secrets), the
//!   data channel, screen sizes and the media shape the offer must have.
//! - `macos-request-template.json`: the app's `POST /realtime/sd` body,
//!   verbatim as the app sends it. A session's body is this
//!   template with the session's own ids, history, state snapshot and SDP.
//!
//! Nothing here is Windows-specific: the server is told `platform: macos`
//! and a 1024×660 screen, as plan §7 requires until a Windows identity is
//! recorded.

use std::borrow::Cow;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use skydive_protocol::{CreateSessionRequest, HistoryCursor, ReasoningEffort, SessionConfig, TransportOffer, webrtc};

use crate::error::SkydiveError;

const RECORDED: &str = include_str!("../profiles/macos-recorded.json");
const TEMPLATE: &str = include_str!("../profiles/macos-request-template.json");

/// The largest offer SDP the app sends (10 MiB).
pub const MAX_OFFER_SDP: usize = webrtc::REQUEST_MAX_OFFER_BYTES;
/// The largest `session` object the app sends (8 MiB).
pub const MAX_SESSION_BODY: usize = webrtc::REQUEST_MAX_SESSION_BYTES;
/// The revision of the first-run state snapshot: the reference's empty store (`state.revision = 0`).
pub const FIRST_RUN_REVISION: u64 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct VideoShape {
    pub payload_type: u8,
    pub rtx_payload_type: u8,
    /// The `profile-level-id` the offer's fmtp names (constrained baseline 3.1).
    pub profile_level_id: String,
    /// The one the app's SPS carries (baseline, no constraint flags, 3.1).
    pub sps_profile_level_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AudioShape {
    pub payload_type: u8,
    pub clock_rate: u32,
    pub channels: u8,
    pub min_ptime: u8,
    pub inband_fec: bool,
}

#[derive(Debug, Deserialize)]
struct Recorded {
    name: String,
    endpoint: String,
    headers: serde_json::Map<String, Value>,
    request_timeout_secs: u64,
    data_channel_id: u16,
    data_channel_label: String,
    screen: Size,
    inspect: Size,
    video: VideoShape,
    audio: AudioShape,
}

/// The identity: what a session's request and media must look like.
#[derive(Debug, Clone)]
pub struct Profile {
    pub name: String,
    pub endpoint: String,
    /// Every header but `content-type`, `authorization` and
    /// `chatgpt-account-id`, in the order the app sends them.
    pub headers: Vec<(String, String)>,
    pub request_timeout: Duration,
    pub data_channel_id: u16,
    pub data_channel_label: String,
    pub screen: Size,
    pub inspect: Size,
    pub video: VideoShape,
    pub audio: AudioShape,
    template: CreateSessionRequest<'static>,
}

/// The parts of a session body that change from one session to the next.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionInit {
    /// The device's id (`session.dot_id`).
    pub dot_id: String,
    pub history: HistoryRef,
    /// The client's memory (`session.state_snapshot`), opaque here.
    pub state_snapshot: Value,
    /// Pending typed input (`session.input`).
    pub input: Vec<Value>,
    /// `transport.instant_connect`: only on a reconnect or reservation
    /// reuse, never on the first request (real-app capture 1422). The
    /// recorded template has it; [`Profile::fresh_init`] clears it.
    pub instant_connect: bool,
    /// `session.context` when it is not the recording's: see
    /// [`Profile::with_sizes`].
    pub context: Option<String>,
}

/// `session.history`: which conversation this session continues or starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRef {
    pub id: String,
    pub number: u64,
    pub resume: bool,
    pub remaining_items: u64,
    /// On a resume, the last item number this computer holds of the resumed history (the
    /// reference's `max(id)` suffix of `session<number>/window0/item…`); omitted otherwise.
    pub last_item_sequence: Option<u64>,
}

impl Profile {
    /// The recorded macOS identity.
    pub fn macos_recorded() -> Result<Profile, SkydiveError> {
        let recorded: Recorded =
            serde_json::from_str(RECORDED).map_err(|e| SkydiveError::Setup(format!("profiles/macos-recorded.json: {e}")))?;
        let template =
            serde_json::from_str(TEMPLATE).map_err(|e| SkydiveError::Setup(format!("profiles/macos-request-template.json: {e}")))?;
        let headers = recorded.headers.into_iter().map(|(k, v)| (k, v.as_str().unwrap_or_default().to_owned())).collect();
        Ok(Profile {
            name: recorded.name,
            endpoint: recorded.endpoint,
            headers: order_headers(headers),
            request_timeout: Duration::from_secs(recorded.request_timeout_secs),
            data_channel_id: recorded.data_channel_id,
            data_channel_label: recorded.data_channel_label,
            screen: recorded.screen,
            inspect: recorded.inspect,
            video: recorded.video,
            audio: recorded.audio,
            template,
        })
    }

    /// Asks the server for this reasoning effort (`session.computer.reasoning_effort`) in place of
    /// the recording's `xhigh`.
    pub fn set_reasoning_effort(&mut self, effort: ReasoningEffort) {
        self.template.session.computer.reasoning_effort = effort;
    }

    /// The recorded request body, untouched but for [`Profile::set_reasoning_effort`].
    #[must_use]
    pub fn template(&self) -> &CreateSessionRequest<'static> {
        &self.template
    }

    /// The template's own ids, history and snapshot: what the recording sent.
    #[must_use]
    pub fn template_init(&self) -> SessionInit {
        let s = &self.template.session;
        let h = &s.history;
        SessionInit {
            dot_id: s.dot_id.clone().into_owned(),
            history: HistoryRef {
                id: h.id.clone().into_owned(),
                number: h.number,
                resume: h.resume,
                remaining_items: h.remaining_items,
                last_item_sequence: h.last_item_sequence,
            },
            state_snapshot: s.state_snapshot.clone().into_owned(),
            input: s.input.to_vec(),
            instant_connect: self.template.transport.instant_connect.unwrap_or_default(),
            context: None,
        }
    }

    /// A new conversation: fresh history id (upper-case UUID, as the app
    /// writes them) numbered `number`, the recording's device id and
    /// snapshot.
    #[must_use]
    pub fn fresh_init(&self, number: u64) -> SessionInit {
        let mut init = self.template_init();
        init.history = HistoryRef {
            id: uuid::Uuid::new_v4().to_string().to_uppercase(),
            number,
            resume: false,
            remaining_items: 0,
            last_item_sequence: None,
        };
        init.instant_connect = false;
        init
    }

    /// A new conversation as [`Profile::fresh_init`], with
    /// [`first_run_state_snapshot`] for memory: what a client with no store
    /// yet can send.
    #[must_use]
    pub fn first_run_init(&self, number: u64) -> SessionInit {
        let mut init = self.fresh_init(number);
        init.state_snapshot = first_run_state_snapshot();
        init
    }

    /// A new session in the saved conversation, using the durable snapshot and history.
    #[must_use]
    pub fn continuation_init(&self, mut state_snapshot: Value, history: HistoryRef) -> SessionInit {
        let mut init = self.template_init();
        omit_empty_deferred_tasks(&mut state_snapshot);
        init.state_snapshot = state_snapshot;
        init.history = HistoryRef { resume: false, last_item_sequence: None, ..history };
        init.instant_connect = false;
        init
    }

    /// `init` with the context's first line, `Screen W×H, inspect W×H.`,
    /// built from the sizes the caller captures at (the recording's are the
    /// Mac's 1024×660 and 1376×890); the rest of the context is the
    /// recording's.
    #[must_use]
    pub fn with_sizes(&self, mut init: SessionInit, screen: Size, inspect: Size) -> SessionInit {
        let rest = self.template.session.context.split_once('\n').map_or("", |(_, rest)| rest);
        let first = format!("Screen {}\u{d7}{}, inspect {}\u{d7}{}.", screen.width, screen.height, inspect.width, inspect.height);
        init.context = Some(if rest.is_empty() { first } else { format!("{first}\n{rest}") });
        init
    }

    /// The session for `init`: the recording's, with what changes from one session to the next.
    #[must_use]
    pub fn session<'a>(&'a self, init: &'a SessionInit) -> SessionConfig<'a> {
        let recorded = &self.template.session;
        let history = &init.history;
        let mut state_snapshot = Cow::Borrowed(&init.state_snapshot);
        if has_empty_deferred_tasks(&state_snapshot) {
            omit_empty_deferred_tasks(state_snapshot.to_mut());
        }
        SessionConfig {
            dot_id: init.dot_id.as_str().into(),
            history: HistoryCursor {
                id: history.id.as_str().into(),
                number: history.number,
                resume: history.resume,
                retention_days: recorded.history.retention_days,
                remaining_items: history.remaining_items,
                last_item_sequence: history.last_item_sequence,
            },
            state_snapshot,
            input: init.input.as_slice().into(),
            context: init.context.as_deref().map_or_else(|| recorded.context.clone(), Cow::Borrowed),
            ..recorded.clone()
        }
    }

    /// [`Profile::session`] as JSON.
    #[must_use]
    pub fn session_body(&self, init: &SessionInit) -> Value {
        // Its keys are strings and its numbers are whole, so it always has a JSON form.
        serde_json::to_value(self.session(init)).unwrap_or_default()
    }

    /// The whole request body: `session`, and `transport` carrying the offer.
    pub fn request_body(&self, init: &SessionInit, offer_sdp: &str) -> Result<Vec<u8>, SkydiveError> {
        if offer_sdp.len() > MAX_OFFER_SDP {
            return Err(SkydiveError::TooLarge { what: "offer SDP", size: offer_sdp.len(), limit: MAX_OFFER_SDP });
        }
        let session = self.session_body(init);
        let session_len = serde_json::to_vec(&session).map_err(|e| SkydiveError::Setup(e.to_string()))?.len();
        if session_len > MAX_SESSION_BODY {
            return Err(SkydiveError::TooLarge { what: "session body", size: session_len, limit: MAX_SESSION_BODY });
        }
        let transport = TransportOffer {
            kind: self.template.transport.kind,
            dcid: self.data_channel_id,
            sdp: offer_sdp.into(),
            instant_connect: init.instant_connect.then_some(true),
        };
        serde_json::to_vec(&json!({"session": session, "transport": transport})).map_err(|e| SkydiveError::Setup(e.to_string()))
    }
}

/// The server rejects `deferred_tasks` with an empty `ids` list
/// (`invalid_session`, param `session.state_snapshot.deferred_tasks.ids`):
/// with no deferred tasks the key is left out. `deferred_files` may be `[]`.
fn omit_empty_deferred_tasks(snapshot: &mut Value) {
    let empty = has_empty_deferred_tasks(snapshot);
    if let Some(object) = snapshot.as_object_mut().filter(|_| empty) {
        object.remove("deferred_tasks");
    }
}

fn has_empty_deferred_tasks(snapshot: &Value) -> bool {
    snapshot.get("deferred_tasks").is_some_and(|d| d.get("ids").and_then(Value::as_array).is_none_or(Vec::is_empty))
}

/// The reference's fresh-store `state_snapshot`: revision 0, no `last_update_id` (it is NULL in a
/// new store and never invented), no tasks or files, and no `deferred_tasks` at all (never an
/// empty `ids`).
#[must_use]
pub fn first_run_state_snapshot() -> Value {
    json!({
        "version": 1,
        "revision": FIRST_RUN_REVISION,
        "next_task_id": 1,
        "tasks": [],
        "files": [],
        "deferred_files": [],
    })
}

/// The app's header order (the map in the profile file is sorted).
fn order_headers(mut headers: Vec<(String, String)>) -> Vec<(String, String)> {
    const ORDER: [&str; 5] = ["accept", "accept-language", "priority", "oai-client-version", "user-agent"];
    headers.sort_by_key(|(k, _)| ORDER.iter().position(|o| o == k).unwrap_or(ORDER.len()));
    headers
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The recorded request body, as recorded.
    fn recording() -> Value {
        serde_json::from_str(TEMPLATE).unwrap()
    }

    /// The context's size line comes from the caller's sizes; the default
    /// is the recording's Mac sizes.
    #[test]
    fn the_context_takes_the_callers_sizes() {
        let p = Profile::macos_recorded().unwrap();
        let default = p.session_body(&p.first_run_init(1));
        assert!(default["context"].as_str().unwrap().starts_with("Screen 1024\u{d7}660, inspect 1376\u{d7}890.\nDefault text1"));
        let init = p.with_sizes(p.first_run_init(1), Size { width: 1920, height: 1080 }, Size { width: 1456, height: 819 });
        let context = p.session_body(&init)["context"].as_str().unwrap().to_owned();
        assert_eq!(context.lines().next(), Some("Screen 1920\u{d7}1080, inspect 1456\u{d7}819."));
        assert!(context.contains("Default save folder"), "{context}");
    }

    /// Capture 1422: the first request has no `instant_connect`; the
    /// recorded (reconnect) one has it.
    #[test]
    fn instant_connect_is_only_for_a_reconnect() {
        let p = Profile::macos_recorded().unwrap();
        let first: Value = serde_json::from_slice(&p.request_body(&p.first_run_init(1), "v=0\r\n").unwrap()).unwrap();
        assert!(first["transport"].get("instant_connect").is_none(), "{first}");
        let mut again = p.fresh_init(2);
        again.instant_connect = true;
        let body: Value = serde_json::from_slice(&p.request_body(&again, "v=0\r\n").unwrap()).unwrap();
        assert_eq!(body["transport"]["instant_connect"], true);
    }

    /// The server refuses an empty `deferred_tasks.ids`: the session body
    /// leaves `deferred_tasks` out when there are none, and keeps it when
    /// there is a task.
    #[test]
    fn deferred_tasks_are_omitted_when_empty() {
        let p = Profile::macos_recorded().unwrap();
        let init = p.first_run_init(7);
        assert_eq!(init.history.number, 7);
        let body = p.session_body(&init);
        let snapshot = body["state_snapshot"].as_object().unwrap();
        assert!(!snapshot.contains_key("deferred_tasks"), "{snapshot:?}");
        assert_eq!(snapshot["deferred_files"], json!([]));
        // The recorded template has the empty list: it is dropped too.
        let template = p.session_body(&p.template_init());
        assert!(template["state_snapshot"].get("deferred_tasks").is_none());
        // With a task the key stays.
        let mut with_task = p.first_run_init(1);
        with_task.state_snapshot["deferred_tasks"] = json!({"ids": [3]});
        assert_eq!(p.session_body(&with_task)["state_snapshot"]["deferred_tasks"]["ids"], json!([3]));
        let wire = String::from_utf8(p.request_body(&init, "v=0\r\n").unwrap()).unwrap();
        assert!(!wire.contains("deferred_tasks"), "{wire}");
    }

    /// The reference values, pinned: a change to the profile files must
    /// change this test too.
    #[test]
    fn the_recorded_identity_is_pinned() {
        let p = Profile::macos_recorded().unwrap();
        assert_eq!(p.endpoint, "https://chatgpt.com/realtime/sd");
        let headers: Vec<(&str, &str)> = p.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(
            headers,
            [
                ("accept", "*/*"),
                ("accept-language", "en-GB,en;q=0.9"),
                ("priority", "u=3"),
                ("oai-client-version", "26.1213.1002518"),
                ("user-agent", "Skydive/1.0 (macOS) SkydiveEvents/1"),
            ]
        );
        assert_eq!(p.request_timeout, Duration::from_secs(45));
        assert_eq!((p.data_channel_id, p.data_channel_label.as_str()), (0, ""));
        assert_eq!(p.screen, Size { width: 1024, height: 660 });
        assert_eq!(p.inspect, Size { width: 1376, height: 890 });
        assert_eq!((p.video.payload_type, p.video.rtx_payload_type), (98, 99));
        assert_eq!((p.video.profile_level_id.as_str(), p.video.sps_profile_level_id.as_str()), ("42e01f", "42001f"));
        assert_eq!((p.audio.payload_type, p.audio.clock_rate, p.audio.channels), (111, 48000, 2));

        let s = &recording()["session"];
        assert_eq!(s["type"], "skydive");
        assert_eq!(s["frame_telemetry"], true);
        assert_eq!(
            s["context"],
            "Screen 1024\u{d7}660, inspect 1376\u{d7}890.\nDefault text1 SIZE=11.9\nDefault save folder: \"~/Documents/Skydive\""
        );
        let c = &s["computer"];
        assert_eq!(c["platform"], "macos");
        assert_eq!(c["reasoning_effort"], "xhigh");
        let mut low = Profile::macos_recorded().unwrap();
        low.set_reasoning_effort(ReasoningEffort::Low);
        assert_eq!(low.session_body(&low.template_init())["computer"]["reasoning_effort"], "low", "the effort asked for is sent");
        assert_eq!(c["inspect"], true);
        assert_eq!(c["command_extensions"], json!(["confirm", "hangup"]), "the recording is left as recorded");
        assert_eq!(p.session_body(&p.template_init())["computer"]["command_extensions"], c["command_extensions"]);
        assert!(c["keyboard"].get("layout").is_none(), "no keyboard.layout");
        assert_eq!(c["drawing"]["supported"], json!(["ink", "annotations.clear"]));
        assert_eq!(c["timing"], json!({"client_monotonic": true, "sleep_mode": "relative", "client_action_freshness": true}));
        assert_eq!(c["previews"], json!(["label_text"]));
        assert_eq!(c["keyboard"]["symbolic_hotkeys"], json!(["space_left", "space_right"]));
        let keys: Vec<String> = (1..=20).map(|n| format!("f{n}")).chain(["help".to_owned()]).collect();
        assert_eq!(c["keyboard"]["keys"], json!(keys));
        assert_eq!(recording()["transport"], json!({"type": "webrtc", "instant_connect": true, "dcid": 0, "sdp": ""}));
    }

    /// Plan §7.1: the built body equals the recorded one except the
    /// session's ids and the SDP.
    #[test]
    fn built_body_equals_the_recording_but_ids_and_sdp() {
        let p = Profile::macos_recorded().unwrap();
        assert!(serde_json::to_value(p.template()).unwrap() == recording(), "the protocol's request type loses a recorded field");
        let same: Value = serde_json::from_slice(&p.request_body(&p.template_init(), "").unwrap()).unwrap();
        // Only the empty `deferred_tasks` is left out.
        let mut expected = recording();
        expected["session"]["state_snapshot"].as_object_mut().unwrap().remove("deferred_tasks");
        // Compare without dumping either session body on a mismatch.
        assert!(same.eq(&expected), "the reconnect body differs from the recording");

        let init = p.fresh_init(7);
        let built: Value = serde_json::from_slice(&p.request_body(&init, "v=0\r\n").unwrap()).unwrap();
        assert_eq!(built["session"]["computer"]["command_extensions"], json!(["confirm", "hangup"]));
        assert_eq!(built["transport"]["sdp"], "v=0\r\n");
        assert_eq!(built["session"]["history"]["number"], 7);
        assert!(built["session"]["history"]["id"].ne(&recording()["session"]["history"]["id"]));
        let mut normalised = built.clone();
        normalised["transport"]["sdp"] = json!("");
        normalised["session"]["history"] = recording()["session"]["history"].clone();
        normalised["session"]["state_snapshot"] = recording()["session"]["state_snapshot"].clone();
        normalised["transport"]["instant_connect"] = json!(true); // fresh_init is a first connect
        assert!(normalised.eq(&recording()), "the normalized first-connect body differs from the recording");
        // fresh_init keeps the recorded snapshot, minus the empty list.
        assert!(built["session"]["state_snapshot"].get("deferred_tasks").is_none());
    }

    #[test]
    fn limits_are_enforced_before_sending() {
        let p = Profile::macos_recorded().unwrap();
        let big = "a".repeat(MAX_OFFER_SDP + 1);
        assert!(matches!(p.request_body(&p.template_init(), &big), Err(SkydiveError::TooLarge { what: "offer SDP", .. })));
        let mut init = p.template_init();
        init.state_snapshot = json!({"blob": "b".repeat(MAX_SESSION_BODY)});
        assert!(matches!(p.request_body(&init, ""), Err(SkydiveError::TooLarge { what: "session body", .. })));
    }
}
