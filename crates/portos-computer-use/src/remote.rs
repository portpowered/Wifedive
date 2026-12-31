//! The helper protocol: the computer-use worker's backend, served by the
//! user-session helper (computer-use contract §1 and §5).
//!
//! The worker runs the policy engine; the interactive helper owns capture,
//! accessibility and input. They speak newline-delimited JSON-RPC, with the
//! daemon's session broker in between in production. [`RemoteBackend`] is
//! the worker side and implements [`ComputerBackend`], so the engine is the
//! same whether the backend is in-process or in the helper.
//! [`serve_backend`] is the helper side.
//!
//! | Method | Params | Result |
//! |---|---|---|
//! | `backend/hello` | `{protocolVersion}` | `{protocolVersion, capabilities}` |
//! | `backend/applications` | — | `{applications}` |
//! | `backend/windows` | `{appId}` | `{windows}` |
//! | `backend/observe` | `{windowId}` | observation (`image` is base64 PNG or JPEG) |
//! | `backend/capture-display` | — | observation |
//! | `backend/act` | `{window, input}` | `{}` |
//! | `backend/resolve-application` | `{name}` | `{appId, name}` |
//! | `backend/default-browser` | — | `{appId, name}` |
//! | `backend/open` | `{appId, url}` (`url` may be null) | `{}` |
//! | `backend/focus` | `{windowId}` | `{}` |
//! | `backend/watch-person` | `{watch}` | `{}` |
//! | `backend/person-idle` | — | `{idleMs}` (null when unknown) |
//! | `backend/release-input` | — | `{}` |
//!
//! Version 2 added `resolve-application`, `default-browser` and `open`.
//! Version 3 split input into steps that can hold keys and buttons down,
//! added `watch-person` and `person-idle`, and removed `launch` and elements.
//!
//! Backend errors carry `data.reason`: `NOT_FOUND`, `UNSUPPORTED`,
//! `PERMISSION` or `FAILED`. A lost connection is `FAILED`, which the engine
//! reports as `OUTCOME_UNKNOWN`: input may have reached the helper.
//!
//! Not yet: the broker's authentication and session binding, and the
//! helper's own consent and target checks (contract §1) — those arrive with
//! the native helper in M2.

use std::sync::Arc;
use std::time::Duration;

use portos_jsonrpc::{BoxFuture, CallError, Handler, Limits, NoopHandler, Peer, RpcError, error_codes};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::backend::{
    AppRef, BackendCapabilities, BackendError, BackendErrorKind, BackendResult, ComputerBackend, NativeObservation, ValidatedAction,
    WindowRef,
};

pub const HELPER_PROTOCOL_VERSION: u32 = 3;

/// Observations carry whole screenshots, so this link allows large frames.
#[must_use]
pub fn helper_limits() -> Limits {
    Limits { max_frame_bytes: 64 * 1024 * 1024, ..Limits::default() }
}

const QUICK: Duration = Duration::from_secs(10);
const SLOW: Duration = Duration::from_secs(30);

fn kind_name(kind: BackendErrorKind) -> &'static str {
    match kind {
        BackendErrorKind::NotFound => "NOT_FOUND",
        BackendErrorKind::Unsupported => "UNSUPPORTED",
        BackendErrorKind::Permission => "PERMISSION",
        BackendErrorKind::Failed => "FAILED",
    }
}

fn to_rpc(e: BackendError) -> RpcError {
    let code = match e.kind {
        BackendErrorKind::NotFound => error_codes::NOT_FOUND,
        BackendErrorKind::Unsupported => error_codes::UNSUPPORTED,
        BackendErrorKind::Permission => error_codes::DENIED,
        BackendErrorKind::Failed => error_codes::OUTCOME_UNKNOWN,
    };
    RpcError::new(code, e.message).with_data("reason", json!(kind_name(e.kind)))
}

fn from_call(method: &str, e: CallError) -> BackendError {
    match e {
        CallError::Rpc(e) => {
            let kind = match e.data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str) {
                Some("NOT_FOUND") => BackendErrorKind::NotFound,
                Some("UNSUPPORTED") => BackendErrorKind::Unsupported,
                Some("PERMISSION") => BackendErrorKind::Permission,
                _ => BackendErrorKind::Failed,
            };
            BackendError::new(kind, e.message)
        }
        other => BackendError::new(BackendErrorKind::Failed, format!("helper {method}: {other}; the request may have been applied")),
    }
}

fn decode<T: DeserializeOwned>(method: &str, v: Value) -> BackendResult<T> {
    serde_json::from_value(v).map_err(|e| BackendError::new(BackendErrorKind::Failed, format!("helper {method}: malformed result: {e}")))
}

/// The worker side: a [`ComputerBackend`] served by a helper.
#[derive(Clone)]
pub struct RemoteBackend {
    peer: Peer,
    capabilities: Arc<BackendCapabilities>,
}

impl RemoteBackend {
    /// Handshakes over an established helper connection.
    pub async fn connect(peer: Peer) -> BackendResult<Self> {
        let hello = peer
            .request("backend/hello", json!({"protocolVersion": HELPER_PROTOCOL_VERSION}), Some(QUICK))
            .await
            .map_err(|e| from_call("backend/hello", e))?;
        let version = hello.get("protocolVersion").and_then(Value::as_u64);
        if version != Some(u64::from(HELPER_PROTOCOL_VERSION)) {
            return Err(BackendError::new(
                BackendErrorKind::Unsupported,
                format!("helper speaks protocol {version:?}; this worker speaks {HELPER_PROTOCOL_VERSION}"),
            ));
        }
        let capabilities = decode("backend/hello", hello.get("capabilities").cloned().unwrap_or(Value::Null))?;
        Ok(Self { peer, capabilities: Arc::new(capabilities) })
    }

    /// Connects over a stream pair (a broker connection, or a pipe in tests).
    pub async fn connect_streams<R, W>(reader: R, writer: W) -> BackendResult<Self>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::connect(Peer::spawn(reader, writer, "helper-client", Arc::new(NoopHandler), helper_limits())).await
    }

    /// Hangs up on the helper (instance stop). Through the broker this ends
    /// the attachment; the helper must register again for the next one.
    pub async fn close(&self) {
        self.peer.close().await;
    }

    async fn call<T: DeserializeOwned>(&self, method: &str, params: Value, timeout: Duration) -> BackendResult<T> {
        let v = self.peer.request(method, params, Some(timeout)).await.map_err(|e| from_call(method, e))?;
        decode(method, v)
    }

    async fn call_unit(&self, method: &str, params: Value, timeout: Duration) -> BackendResult<()> {
        self.peer.request(method, params, Some(timeout)).await.map(drop).map_err(|e| from_call(method, e))
    }
}

#[derive(serde::Deserialize)]
struct Applications {
    applications: Vec<AppRef>,
}

#[derive(serde::Deserialize)]
struct Windows {
    windows: Vec<WindowRef>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersonIdle {
    idle_ms: Option<u64>,
}

impl ComputerBackend for RemoteBackend {
    fn capabilities(&self) -> BackendCapabilities {
        (*self.capabilities).clone()
    }

    /// A helper that has hung up never comes back on this connection; a
    /// replacement helper is a new `RemoteBackend`, so nothing resumes.
    fn interactive_session_available(&self) -> bool {
        !self.peer.is_closed()
    }

    async fn applications(&self) -> BackendResult<Vec<AppRef>> {
        Ok(self.call::<Applications>("backend/applications", Value::Null, QUICK).await?.applications)
    }

    async fn windows(&self, app_id: &str) -> BackendResult<Vec<WindowRef>> {
        Ok(self.call::<Windows>("backend/windows", json!({"appId": app_id}), QUICK).await?.windows)
    }

    async fn observe(&self, window_id: &str) -> BackendResult<NativeObservation> {
        self.call("backend/observe", json!({"windowId": window_id}), SLOW).await
    }

    async fn capture_display(&self) -> BackendResult<NativeObservation> {
        self.call("backend/capture-display", Value::Null, SLOW).await
    }

    async fn act(&self, action: ValidatedAction) -> BackendResult<()> {
        let params = serde_json::to_value(&action).map_err(|e| BackendError::new(BackendErrorKind::Failed, e.to_string()))?;
        self.call_unit("backend/act", params, SLOW).await
    }

    async fn resolve_application(&self, name: &str) -> BackendResult<AppRef> {
        self.call("backend/resolve-application", json!({"name": name}), QUICK).await
    }

    async fn default_browser(&self) -> BackendResult<AppRef> {
        self.call("backend/default-browser", Value::Null, QUICK).await
    }

    async fn open(&self, app_id: &str, url: Option<&str>) -> BackendResult<()> {
        self.call_unit("backend/open", json!({"appId": app_id, "url": url}), SLOW).await
    }

    async fn focus(&self, window_id: &str) -> BackendResult<()> {
        self.call_unit("backend/focus", json!({"windowId": window_id}), QUICK).await
    }

    async fn watch_person(&self, watch: bool) {
        // A lost helper shows on the next call.
        let _ = self.call_unit("backend/watch-person", json!({"watch": watch}), QUICK).await;
    }

    async fn person_idle(&self) -> Option<u64> {
        self.call::<PersonIdle>("backend/person-idle", Value::Null, QUICK).await.ok()?.idle_ms
    }

    async fn release_input(&self) -> BackendResult<()> {
        self.call_unit("backend/release-input", Value::Null, QUICK).await
    }
}

struct HelperHandler<B> {
    backend: Arc<B>,
}

fn param<'a>(params: &'a Value, key: &str) -> Result<&'a str, RpcError> {
    params.get(key).and_then(Value::as_str).ok_or_else(|| RpcError::invalid_params(format!("missing {key}")))
}

fn encode<T: Serialize>(v: &T) -> Result<Value, RpcError> {
    serde_json::to_value(v).map_err(|e| RpcError::internal(e.to_string()))
}

impl<B: ComputerBackend> Handler for HelperHandler<B> {
    fn request(&self, _peer: Peer, method: String, params: Value) -> BoxFuture<Result<Value, RpcError>> {
        let backend = self.backend.clone();
        Box::pin(async move {
            let b = backend.as_ref();
            match method.as_str() {
                "backend/hello" => {
                    let offered = params.get("protocolVersion").and_then(Value::as_u64);
                    if offered != Some(u64::from(HELPER_PROTOCOL_VERSION)) {
                        return Err(RpcError::new(
                            error_codes::INCOMPATIBLE_PROTOCOL,
                            format!("helper speaks protocol {HELPER_PROTOCOL_VERSION}; worker offered {offered:?}"),
                        ));
                    }
                    Ok(json!({"protocolVersion": HELPER_PROTOCOL_VERSION, "capabilities": encode(&b.capabilities())?}))
                }
                "backend/applications" => Ok(json!({"applications": encode(&b.applications().await.map_err(to_rpc)?)?})),
                "backend/windows" => Ok(json!({"windows": encode(&b.windows(param(&params, "appId")?).await.map_err(to_rpc)?)?})),
                "backend/observe" => encode(&b.observe(param(&params, "windowId")?).await.map_err(to_rpc)?),
                "backend/capture-display" => encode(&b.capture_display().await.map_err(to_rpc)?),
                "backend/act" => {
                    let action: ValidatedAction = serde_json::from_value(params).map_err(|e| RpcError::invalid_params(e.to_string()))?;
                    b.act(action).await.map_err(to_rpc)?;
                    Ok(json!({}))
                }
                "backend/resolve-application" => encode(&b.resolve_application(param(&params, "name")?).await.map_err(to_rpc)?),
                "backend/default-browser" => encode(&b.default_browser().await.map_err(to_rpc)?),
                "backend/open" => {
                    let url = params.get("url").and_then(Value::as_str);
                    b.open(param(&params, "appId")?, url).await.map_err(to_rpc)?;
                    Ok(json!({}))
                }
                "backend/focus" => {
                    b.focus(param(&params, "windowId")?).await.map_err(to_rpc)?;
                    Ok(json!({}))
                }
                "backend/watch-person" => {
                    b.watch_person(params.get("watch").and_then(Value::as_bool) == Some(true)).await;
                    Ok(json!({}))
                }
                "backend/person-idle" => Ok(json!({"idleMs": b.person_idle().await})),
                "backend/release-input" => {
                    b.release_input().await.map_err(to_rpc)?;
                    Ok(json!({}))
                }
                other => Err(RpcError::method_not_found(other)),
            }
        })
    }
}

/// The helper side: serves `backend` to a worker over a stream pair.
pub fn serve_backend<B, R, W>(backend: B, reader: R, writer: W) -> Peer
where
    B: ComputerBackend,
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    Peer::spawn(reader, writer, "helper", Arc::new(HelperHandler { backend: Arc::new(backend) }), helper_limits())
}

/// Serde for image bytes as base64 text.
pub(crate) mod base64_bytes {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        STANDARD.decode(text).map_err(serde::de::Error::custom)
    }
}
