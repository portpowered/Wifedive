//! The calls a droid's run makes to Port OS: it reports how it is doing every couple of seconds, and
//! each answer says what to do next. There is no other channel: nothing calls the run.
//!
//! - `POST {api}/internal/agent-runs/{runId}/reports` with `{status, exit?, usage?}` answers
//!   `{desiredState, tasks, viewerOffers, leaseUntil}`.
//! - `POST {api}/internal/agent-runs/{runId}/viewer-answers` with `{viewerId, answerSdp}` answers 204.
//! - `GET {api}/internal/agent-runs/{runId}/agent` answers what is saved about the agent for its next
//!   session, and `POST` with `If-Match` changes it ([`AgentProfile`]).
//! - `POST {api}/internal/agent-runs/{runId}/model-call` with `{offerSdp}` answers `{answerSdp, sessionExpiresAt}`:
//!   Port OS places the run's one call to a model whose key it keeps ([`PlacedModelCall`]).
//!
//! All take the run's own report token as a Bearer token; it is good for nothing else and is never
//! refreshed.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::Endpoints;

/// How long one call may take. A report that hangs must not eat the time the next ones have.
const CALL_TIMEOUT: Duration = Duration::from_secs(8);
/// The same for a report between the first and the last. The run stops everything after five seconds without
/// an answer, so one that is lost on the way is given up in time for another, which goes out on a connection of
/// its own. An answer takes milliseconds.
const REPORT_TIMEOUT: Duration = Duration::from_millis(1500);
/// The same for placing the call to a model: Port OS asks the model's service meanwhile.
const MODEL_CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest answer read: four offers of 64 KiB and the tasks fit many times over.
const ANSWER_MAX: usize = 4 * 1024 * 1024;

/// What a run says it is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RunStatus {
    Starting,
    Running,
    Paused,
    Stopping,
    /// Always the last report, with an [`Exit`].
    Exited,
}

/// Why a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExitReason {
    /// Nothing to do for a while.
    Standby,
    /// One of the run's keys is about to run out: another run carries on with fresh ones.
    Renew,
    ModelTokenRefused,
    /// The agent hung up, or nobody was there any more. Nothing carries on with the session.
    AgentFinished,
    UserStopped,
    TimeLimit,
    UsageLimit,
    ModelRefused,
    ModelLost,
    DeviceRefused,
    DeviceLost,
    InternalError,
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exit {
    pub reason: ExitReason,
    /// For people. Never a key.
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub status: RunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<Exit>,
    /// What the run's models have used so far. Left out while nothing is known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usage: Vec<Usage>,
}

/// Which of the run's models used something.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UsagePart {
    Voice,
    /// The model behind the voice.
    Thinking,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UsageUnit {
    Milliseconds,
    /// Neither read from a cache nor written to one.
    InputTokens,
    CachedInputTokens,
    CacheWriteInputTokens,
    OutputTokens,
}

/// How much of one unit a model has used in this run, as its service counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub part: UsagePart,
    pub unit: UsageUnit,
    /// The total since the run started.
    pub quantity: u64,
}

/// What Port OS wants of the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DesiredState {
    Running,
    /// A person has taken over the device.
    Paused,
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TaskStatus {
    Queued,
    InProgress,
    Done,
    Dropped,
}

/// Something the agent was asked to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTask {
    pub id: String,
    pub text: String,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Where a talking agent's voice is to sound while a viewer that hears it is connected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum VoicePlace {
    /// The viewer's page, and the camera is silent.
    Screen,
    /// The camera, as without a viewer. Also what a place that this version does not know is taken for.
    #[default]
    #[serde(other)]
    Camera,
}

/// Somebody who wants to watch or listen, waiting for an answer.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewerOffer {
    pub viewer_id: String,
    pub offer_sdp: String,
    #[serde(default)]
    pub voice: VoicePlace,
}

impl std::fmt::Debug for ViewerOffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewerOffer")
            .field("viewer_id", &self.viewer_id)
            .field("offer_sdp", &"<hidden>")
            .field("voice", &self.voice)
            .finish()
    }
}

/// The answer to a report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Directions {
    pub desired_state: DesiredState,
    #[serde(default)]
    pub tasks: Vec<AgentTask>,
    #[serde(default)]
    pub viewer_offers: Vec<ViewerOffer>,
    /// Unexpired viewers including unanswered offers. An empty list revokes
    /// every connection. Older servers omit this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_viewer_ids: Option<Vec<String>>,
    /// Port OS counts the run as lost when nothing is reported by then (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_until: Option<String>,
}

/// What the agent may change about itself, for its next session. A field that is missing has its default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSettings {
    pub name: String,
    #[serde(default)]
    pub instructions: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behavior_instructions: Option<String>,
    /// `LOW`, `MEDIUM`, `HIGH` or `XHIGH`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// What is saved about the agent for its next session. The run keeps what it started with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProfile {
    #[serde(flatten)]
    pub settings: AgentSettings,
    /// Whether the owner lets the agent change it.
    pub self_editing: bool,
    /// How many more changes this run may save.
    pub saves_left: u32,
    /// The version, for [`ControlPlane::save_profile`].
    pub etag: String,
}

/// A call to a model that Port OS has placed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacedModelCall {
    pub answer_sdp: String,
    /// When the session ends now (RFC 3339), in place of the time the run was started with.
    pub session_expires_at: String,
}

impl std::fmt::Debug for PlacedModelCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlacedModelCall").field("answer_sdp", &"<hidden>").field("session_expires_at", &self.session_expires_at).finish()
    }
}

/// Why a run's call failed. Never the token or SDP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunCallError {
    /// The report token is wrong, or a newer run has replaced this one: stop.
    Replaced,
    /// The session is over: stop.
    SessionEnded,
    /// The viewer has left.
    ViewerGone,
    /// Port OS did not take the call; the same call would fail again.
    Rejected(u16),
    /// No usable answer: call again.
    Unavailable(String),
}

impl std::fmt::Display for RunCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Replaced => f.write_str("Port OS no longer takes this run's reports"),
            Self::SessionEnded => f.write_str("the session has ended"),
            Self::ViewerGone => f.write_str("the viewer has left"),
            Self::Rejected(status) => write!(f, "Port OS rejected the call (HTTP {status})"),
            Self::Unavailable(why) => write!(f, "cannot reach Port OS: {why}"),
        }
    }
}

impl std::error::Error for RunCallError {}

/// Where a run reports to. Calls block.
pub trait ControlPlane: Send + Sync {
    /// Says how the run is doing and learns what to do next.
    ///
    /// # Errors
    /// See [`RunCallError`].
    fn report(&self, report: &Report) -> Result<Directions, RunCallError>;

    /// Hands a viewer the answer to its offer.
    ///
    /// # Errors
    /// See [`RunCallError`].
    fn answer_viewer(&self, viewer_id: &str, answer_sdp: &str) -> Result<(), RunCallError>;

    /// Reads what is saved about the agent for its next session. `Rejected(404)`: Port OS does not have
    /// this call.
    ///
    /// # Errors
    /// See [`RunCallError`].
    fn profile(&self) -> Result<AgentProfile, RunCallError>;

    /// Replaces it, if it is still version `etag`, and answers with what is saved then. `Rejected(403)`: the
    /// owner does not allow it; `Rejected(412)`: it has changed since; `Rejected(429)`: the run may save no
    /// more. After [`RunCallError::Unavailable`] it may have been saved.
    ///
    /// # Errors
    /// See [`RunCallError`].
    fn save_profile(&self, etag: &str, settings: &AgentSettings) -> Result<AgentProfile, RunCallError>;

    /// Has Port OS place the run's call to its model. Not to be repeated, whatever the answer: there may be a call
    /// all the same. `Rejected(502)`: the model's service refused; `Rejected(409)`: the run is over, has a call or
    /// uses another model; after [`RunCallError::Unavailable`] nobody knows.
    ///
    /// # Errors
    /// See [`RunCallError`].
    fn place_model_call(&self, offer_sdp: &str) -> Result<PlacedModelCall, RunCallError>;
}

/// [`ControlPlane`] over HTTPS.
pub struct HttpControlPlane {
    http: reqwest::Client,
    runtime: tokio::runtime::Runtime,
    /// `{api}/internal/agent-runs/{runId}`.
    base: reqwest::Url,
    token: String,
}

impl HttpControlPlane {
    /// For run `run_id` on the API at `api_url`: `https`, or plain HTTP on this machine's loopback
    /// address (a test).
    ///
    /// # Errors
    /// The address cannot be used, or the client cannot be set up.
    pub fn new(api_url: &str, run_id: &str, report_token: impl Into<String>) -> Result<HttpControlPlane, RunCallError> {
        let failed = |e: String| RunCallError::Unavailable(e);
        Endpoints::new(api_url, api_url).map_err(|_| failed("the API address must be https".into()))?;
        let mut base = reqwest::Url::parse(api_url).map_err(|e| failed(e.to_string()))?;
        base.path_segments_mut().map_err(|()| failed("the API address cannot take a path".into()))?.pop_if_empty().extend([
            "internal",
            "agent-runs",
            run_id,
        ]);
        let http = reqwest::Client::builder()
            .user_agent(concat!("portos-droid-runner/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .timeout(CALL_TIMEOUT)
            // A call that is given up closes its connection, and the next one does not wait behind it.
            .http1_only()
            .build()
            .map_err(|e| failed(e.to_string()))?;
        // Two threads: a viewer's answer never waits for a slow report, or the other way round.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("droid-control-plane")
            .enable_all()
            .build()
            .map_err(|e| failed(e.to_string()))?;
        Ok(HttpControlPlane { http, runtime, base, token: report_token.into() })
    }

    fn post(&self, call: &str, body: &serde_json::Value) -> Result<Vec<u8>, RunCallError> {
        self.send(self.request(reqwest::Method::POST, call).body(body.to_string()), &[])
    }

    fn request(&self, method: reqwest::Method, call: &str) -> reqwest::RequestBuilder {
        let mut url = self.base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.push(call);
        }
        self.http.request(method, url).bearer_auth(&self.token).header(reqwest::header::CONTENT_TYPE, "application/json")
    }

    /// Sends a call and reads its answer. The statuses in `own` mean something to this call only and are
    /// passed on as [`RunCallError::Rejected`].
    fn send(&self, request: reqwest::RequestBuilder, own: &[u16]) -> Result<Vec<u8>, RunCallError> {
        // `without_url`: the address names the run.
        let unavailable = |e: reqwest::Error| RunCallError::Unavailable(e.without_url().to_string());
        self.runtime.block_on(async {
            let mut response = request.send().await.map_err(unavailable)?;
            match response.status().as_u16() {
                200..=299 => {}
                status if own.contains(&status) => return Err(RunCallError::Rejected(status)),
                401 => return Err(RunCallError::Replaced),
                404 => return Err(RunCallError::ViewerGone),
                409 => return Err(RunCallError::SessionEnded),
                status @ (408 | 429 | 500..) => return Err(RunCallError::Unavailable(format!("HTTP {status}"))),
                status => return Err(RunCallError::Rejected(status)),
            }
            let mut answer = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(unavailable)? {
                if answer.len() + chunk.len() > ANSWER_MAX {
                    return Err(RunCallError::Unavailable("the answer is too long".into()));
                }
                answer.extend_from_slice(&chunk);
            }
            Ok(answer)
        })
    }
}

impl ControlPlane for HttpControlPlane {
    fn report(&self, report: &Report) -> Result<Directions, RunCallError> {
        let body = serde_json::to_value(report).map_err(|e| RunCallError::Unavailable(e.to_string()))?;
        // The first has Port OS clean up behind the start, and the last has nothing after it to make up for it.
        let between = report.exit.is_none() && report.status != RunStatus::Starting;
        let limit = if between { REPORT_TIMEOUT } else { CALL_TIMEOUT };
        let request = self.request(reqwest::Method::POST, "reports").timeout(limit).body(body.to_string());
        let answer = self.send(request, &[]).map_err(|e| match e {
            // A report names no viewer: the run itself is not there.
            RunCallError::ViewerGone => RunCallError::Rejected(404),
            e => e,
        })?;
        serde_json::from_slice(&answer).map_err(|_| RunCallError::Unavailable("the answer to a report is not readable".into()))
    }

    fn answer_viewer(&self, viewer_id: &str, answer_sdp: &str) -> Result<(), RunCallError> {
        self.post("viewer-answers", &json!({ "viewerId": viewer_id, "answerSdp": answer_sdp })).map(drop)
    }

    fn profile(&self) -> Result<AgentProfile, RunCallError> {
        read_profile(&self.send(self.request(reqwest::Method::GET, "agent"), &[404])?)
    }

    fn save_profile(&self, etag: &str, settings: &AgentSettings) -> Result<AgentProfile, RunCallError> {
        let body = serde_json::to_string(settings).map_err(|e| RunCallError::Unavailable(e.to_string()))?;
        let request = self.request(reqwest::Method::POST, "agent").header(reqwest::header::IF_MATCH, etag).body(body);
        read_profile(&self.send(request, &[404, 429])?)
    }

    fn place_model_call(&self, offer_sdp: &str) -> Result<PlacedModelCall, RunCallError> {
        let body = json!({ "offerSdp": offer_sdp }).to_string();
        let request = self.request(reqwest::Method::POST, "model-call").timeout(MODEL_CALL_TIMEOUT).body(body);
        let answer = self.send(request, &[404, 409, 502, 503])?;
        serde_json::from_slice(&answer).map_err(|_| RunCallError::Unavailable("the answer to the model call is not readable".into()))
    }
}

fn read_profile(answer: &[u8]) -> Result<AgentProfile, RunCallError> {
    serde_json::from_slice(answer).map_err(|_| RunCallError::Unavailable("what is saved about the agent is not readable".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_viewers_offer_says_where_the_voice_sounds_and_anything_unknown_is_the_camera() {
        let place = |voice: &str| {
            let offer = format!(r#"{{"viewerId":"v","offerSdp":"x"{voice}}}"#);
            serde_json::from_str::<ViewerOffer>(&offer).map(|o| o.voice).ok()
        };
        assert_eq!(place(""), Some(VoicePlace::Camera), "a Port OS that does not say");
        assert_eq!(place(r#","voice":"CAMERA""#), Some(VoicePlace::Camera));
        assert_eq!(place(r#","voice":"SCREEN""#), Some(VoicePlace::Screen));
        assert_eq!(place(r#","voice":"NEXT_DOOR""#), Some(VoicePlace::Camera), "a later Port OS");
        assert_eq!(serde_json::to_string(&VoicePlace::Camera).ok().as_deref(), Some(r#""CAMERA""#));
    }
}
