//! The bundled computer-use plugin (architecture plan Phase A,
//! computer-use contract §3–5).
//!
//! Implements `snapshot` 1.0 (`get-snapshot`) and the proposed
//! `computer-use` 1.0 interface: sessions with an app allowlist and expiry,
//! `observe` producing an observation bound to a window and its geometry
//! epoch, and input (`click`, `type-text`, `press-key`) that is revalidated
//! against the live window immediately before it is applied. A stale target
//! is a typed error that requires a fresh observation; input is never
//! retried. `open` starts an installed application by the name a person
//! would use, optionally with an `http`/`https` page: the backend reports
//! which application that is, and the engine allows it only if the session
//! does.
//!
//! The OS work sits behind [`ComputerBackend`]. This build has the
//! deterministic [`FakeBackend`] and, on Windows, the native backend
//! (`native_windows`); [`LocalBackend`] picks one by the instance's
//! `backend` setting. When the daemon runs in the user's session, its
//! worker runs the backend in-process. When it does not, the backend lives
//! in the user-session helper and the worker reaches it through
//! [`RemoteBackend`] (the helper protocol in [`remote`]), which the daemon
//! connects via the user-session [`broker`].
//!
//! Not yet: native backends for macOS and Linux, UI Automation elements on
//! Windows, and the consent prompt, session indicator and stop control of
//! the computer-use contract.

pub mod backend;
pub mod broker;
pub mod encode;
pub mod fake;
pub mod local;
#[cfg(windows)]
pub mod native_windows;
pub mod remote;
pub mod transport;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

use portos_domain::protocol::{AttributesQueryParams, DispatchParams, DispatchResult, InstanceStartParams, Outcome, RoutesEnumerateResult};
use portos_domain::{Availability, CAPABILITY_PREFIX, InterfaceRef, Message, MessageHeader, WorkerRoute};
use portos_jsonrpc::{RpcError, error_codes};
use portos_plugin_sdk::{Context, Plugin};
use serde_json::{Map, Value, json};

pub use crate::backend::ComputerBackend;
use crate::backend::{BackendError, BackendErrorKind, Button, Element, Input, Point, ValidatedAction, WindowRef};
pub use crate::fake::FakeBackend;
pub use crate::local::LocalBackend;
pub use crate::remote::{RemoteBackend, serve_backend};

pub const ROUTE_ID: &str = "computer";
/// Every `computer-use` operation the engine implements.
pub const OPERATIONS: [&str; 17] = [
    "start-session",
    "end-session",
    "list-applications",
    "list-windows",
    "launch-application",
    "open",
    "focus-window",
    "observe",
    "click",
    "move-pointer",
    "drag",
    "scroll",
    "type-text",
    "press-key",
    "wait",
    "perform-element-action",
    "set-element-value",
];
const MAX_SESSIONS: usize = 4;
const MAX_OBSERVATIONS_PER_SESSION: usize = 16;
/// Inline base64 ceiling, below the plugin protocol's 1 MiB frame.
const MAX_INLINE_MEDIA: usize = 512 * 1024;
const MAX_TEXT: usize = 10_000;
/// The longest `wait` (contract §3: bounded, not a long blocking operation).
const MAX_WAIT_MS: u64 = 10_000;
const MAX_DRAG_POINTS: usize = 64;
/// The largest scroll per call, in lines, on either axis.
const MAX_SCROLL: i32 = 100;
/// The longest application name `open` takes.
const MAX_APP_NAME: usize = 64;
/// The longest URL `open` takes.
const MAX_URL: usize = 2048;

fn ns(interface: &str) -> String {
    format!("{CAPABILITY_PREFIX}{interface}")
}

/// A typed failure with the contract's reason in `data.reason`.
fn fail(code: i64, reason: &str, message: impl Into<String>) -> RpcError {
    RpcError::new(code, message).with_data("reason", json!(reason))
}

fn stale(message: &str) -> RpcError {
    fail(error_codes::CONFLICT, "STALE_OBSERVATION", format!("{message}; observe again"))
}

fn backend_error(e: BackendError) -> RpcError {
    match e.kind {
        BackendErrorKind::NotFound => stale(&e.message),
        BackendErrorKind::Unsupported => fail(error_codes::UNSUPPORTED, "UNSUPPORTED_OPERATION", e.message),
        BackendErrorKind::Permission => fail(error_codes::DENIED, "PERMISSION_DENIED", e.message),
        BackendErrorKind::Failed => fail(error_codes::OUTCOME_UNKNOWN, "OUTCOME_UNKNOWN", e.message),
    }
}

fn str_field<'a>(body: &'a Value, key: &str) -> Result<&'a str, RpcError> {
    body.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| RpcError::invalid_params(format!("{key} is required")))
}

/// Instance `[config]`.
#[derive(Debug, Clone)]
pub struct Settings {
    pub backend: String,
    pub name: String,
    pub allowed_apps: BTreeSet<String>,
    pub allow_display_capture: bool,
    pub session_ttl: Duration,
    pub observation_ttl: Duration,
}

impl Settings {
    pub fn from_config(cfg: &Value) -> Self {
        let secs = |k: &str, d: u64| Duration::from_secs(cfg.get(k).and_then(Value::as_u64).unwrap_or(d));
        Self {
            backend: cfg.get("backend").and_then(Value::as_str).unwrap_or("native").to_owned(),
            name: cfg.get("name").and_then(Value::as_str).unwrap_or("This computer").to_owned(),
            allowed_apps: cfg
                .get("allowed_apps")
                .and_then(Value::as_array)
                .map_or_default(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()),
            allow_display_capture: cfg.get("allow_display_capture").and_then(Value::as_bool) == Some(true),
            session_ttl: secs("session_ttl_seconds", 300),
            observation_ttl: secs("observation_ttl_seconds", 60),
        }
    }
}

struct Binding {
    window: WindowRef,
    width: u32,
    height: u32,
    elements: Vec<Element>,
    taken: Instant,
}

/// An `allowed_apps` entry that allows every application.
const ANY_APP: &str = "*";

struct Session {
    allowed: BTreeSet<String>,
    expires: Instant,
    observations: HashMap<String, Binding>,
    order: VecDeque<String>,
}

impl Session {
    fn permits(&self, app: &str) -> bool {
        self.allowed.contains(ANY_APP) || self.allowed.contains(app)
    }
}

/// Policy and state, independent of the plugin transport.
pub struct Engine<B> {
    backend: B,
    settings: Settings,
    sessions: Mutex<HashMap<String, Arc<tokio::sync::Mutex<Session>>>>,
    /// One writer per desktop (contract C08): input from every session goes
    /// through this lock, in arrival order, from the final check against
    /// the live window to the end of the injection.
    input: tokio::sync::Mutex<()>,
    /// The host connection, for `responseFormat: URL` media.
    host: Option<Context>,
}

impl<B: ComputerBackend> Engine<B> {
    pub fn new(backend: B, settings: Settings) -> Self {
        Self { backend, settings, sessions: Mutex::default(), input: tokio::sync::Mutex::new(()), host: None }
    }

    /// Stores `URL` media with this host (architecture plan §10).
    #[must_use]
    pub fn with_host(mut self, host: Context) -> Self {
        self.host = Some(host);
        self
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<tokio::sync::Mutex<Session>>>> {
        match self.sessions.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    /// Locks a live session: one operation at a time per session.
    async fn session(&self, body: &Value) -> Result<(String, tokio::sync::OwnedMutexGuard<Session>), RpcError> {
        let id = str_field(body, "sessionId")?.to_owned();
        let s = self.sessions().get(&id).cloned();
        let s = s.ok_or_else(|| fail(error_codes::NOT_FOUND, "SESSION_EXPIRED", "no such session; start a new one"))?;
        let guard = s.lock_owned().await;
        if Instant::now() >= guard.expires {
            self.sessions().remove(&id);
            drop(guard);
            let _ = self.backend.release_input().await;
            return Err(fail(error_codes::NOT_FOUND, "SESSION_EXPIRED", "the session expired; start a new one"));
        }
        Ok((id, guard))
    }

    /// Refuses work up front when the interactive session is unreachable:
    /// nothing was sent, so this is an admission failure, not an unknown
    /// outcome. Sessions do not survive it (contract §4: no automatic resume
    /// after helper replacement).
    fn admit(&self) -> Result<(), RpcError> {
        if self.backend.interactive_session_available() {
            return Ok(());
        }
        self.sessions().clear();
        Err(fail(
            error_codes::UNAVAILABLE,
            "SESSION_UNAVAILABLE",
            "the interactive session is not available (is the desktop helper running?)",
        ))
    }

    fn target(body: &Value, session: &Session) -> Result<(String, String), RpcError> {
        let t = body.get("target").ok_or_else(|| RpcError::invalid_params("target is required"))?;
        let app = str_field(t, "appId")?.to_owned();
        let window = str_field(t, "windowId")?.to_owned();
        if !session.permits(&app) {
            return Err(fail(error_codes::DENIED, "TARGET_NOT_ALLOWED", format!("{app} is not allowed in this session")));
        }
        Ok((app, window))
    }

    async fn live_window(&self, app: &str, window: &str) -> Result<WindowRef, RpcError> {
        let windows = self.backend.windows(app).await.map_err(backend_error)?;
        windows.into_iter().find(|w| w.window_id == window).ok_or_else(|| stale("the window is gone"))
    }

    /// Attributes for `attributes/query` (contract §4, negotiation).
    pub fn attributes(&self) -> Map<String, Value> {
        let caps = self.backend.capabilities();
        let available = self.backend.interactive_session_available();
        let active = self.sessions().len();
        let state = match (available, active) {
            (false, _) => "unavailable",
            (true, 0) => "idle",
            (true, _) => "active",
        };
        let mut m = Map::new();
        m.insert("interactive-session-available".into(), json!(available));
        m.insert("session-state".into(), json!(state));
        m.insert("screen-capture-permission".into(), json!(if caps.screen_capture_permission { "granted" } else { "denied" }));
        m.insert("input-control-permission".into(), json!(if caps.input_control_permission { "granted" } else { "denied" }));
        m.insert("supported-operations".into(), json!(caps.operations));
        m.insert("supported-target-modes".into(), json!(["window"]));
        m.insert("backend".into(), json!(caps.kind));
        m
    }

    /// A `MediaContent`: inline base64, or with `URL` a `portos-media:`
    /// object in the host's media store, which local clients read with
    /// `media/get`.
    async fn media(&self, png: &[u8], format: Option<&str>) -> Result<Value, RpcError> {
        match format {
            None | Some("BASE64") => {}
            Some("URL") => {
                let Some(host) = self.host.as_ref().filter(|h| h.supports_media()) else {
                    return Err(fail(
                        error_codes::UNSUPPORTED,
                        "UNSUPPORTED_OPERATION",
                        "URL media needs a host media store, which this host does not offer; request responseFormat BASE64",
                    ));
                };
                let object = host.store_media("image/png", png).await?;
                return Ok(json!({
                    "mimeType": object.mime_type, "byteLength": object.byte_length, "url": object.url,
                    "sha256": object.sha256, "expiresAt": object.expires_at,
                }));
            }
            Some(other) => return Err(RpcError::invalid_params(format!("unknown responseFormat {other:?}"))),
        }
        let data = encode::base64(png);
        if data.len() > MAX_INLINE_MEDIA {
            return Err(fail(
                error_codes::UNSUPPORTED,
                "MEDIA_TOO_LARGE",
                format!("image is {} bytes; the inline limit is {MAX_INLINE_MEDIA}", data.len()),
            ));
        }
        Ok(json!({"mimeType": "image/png", "byteLength": png.len(), "data": data}))
    }

    /// `snapshot/get-snapshot`: the whole display, only when allowed.
    pub async fn get_snapshot(&self, body: &Value) -> Result<Value, RpcError> {
        if !self.settings.allow_display_capture {
            return Err(fail(
                error_codes::DENIED,
                "PERMISSION_DENIED",
                "full-display capture is off; set allow_display_capture = true in this instance, or use a computer-use session",
            ));
        }
        self.admit()?;
        let cap = self.backend.capture_display().await.map_err(backend_error)?;
        let image = self.media(&cap.png, body.get("responseFormat").and_then(Value::as_str)).await?;
        Ok(json!({"image": image, "timeOfSample": encode::rfc3339(SystemTime::now())}))
    }

    /// One `computer-use` message.
    pub async fn computer_use(&self, name: &str, body: &Value) -> Result<Value, RpcError> {
        if !self.backend.capabilities().operations.iter().any(|o| o == name) {
            return Err(fail(
                error_codes::UNSUPPORTED,
                "UNSUPPORTED_OPERATION",
                format!("computer-use/{name} is not supported by this backend"),
            ));
        }
        self.admit()?;
        match name {
            "start-session" => self.start_session(body),
            "end-session" => {
                let id = str_field(body, "sessionId")?;
                let removed = self.sessions().remove(id).is_some();
                self.backend.release_input().await.map_err(backend_error)?;
                Ok(json!({"sessionId": id, "ended": removed}))
            }
            "list-applications" => {
                let (_, s) = self.session(body).await?;
                let apps = self.backend.applications().await.map_err(backend_error)?;
                let list: Vec<Value> =
                    apps.into_iter().filter(|a| s.permits(&a.app_id)).map(|a| json!({"appId": a.app_id, "name": a.name})).collect();
                Ok(json!({"applications": list}))
            }
            "list-windows" => {
                let (_, s) = self.session(body).await?;
                let app = str_field(body, "appId")?;
                if !s.permits(app) {
                    return Err(fail(error_codes::DENIED, "TARGET_NOT_ALLOWED", format!("{app} is not allowed in this session")));
                }
                let windows = self.backend.windows(app).await.map_err(backend_error)?;
                let list: Vec<Value> =
                    windows.into_iter().map(|w| json!({"windowId": w.window_id, "appId": w.app_id, "title": w.title})).collect();
                Ok(json!({"windows": list}))
            }
            "launch-application" => {
                let (sid, s) = self.session(body).await?;
                let app = str_field(body, "appId")?;
                if !s.permits(app) {
                    return Err(fail(error_codes::DENIED, "TARGET_NOT_ALLOWED", format!("{app} is not allowed in this session")));
                }
                let _writer = self.input.lock().await;
                self.backend.launch(app).await.map_err(backend_error)?;
                Ok(json!({"sessionId": sid, "appId": app, "status": "executed"}))
            }
            "open" => self.open(body).await,
            "focus-window" => {
                let (sid, s) = self.session(body).await?;
                let (app, window) = Self::target(body, &s)?;
                let _writer = self.input.lock().await;
                let live = self.live_window(&app, &window).await?;
                self.backend.focus(&live.window_id).await.map_err(backend_error)?;
                Ok(json!({"sessionId": sid, "target": {"appId": app, "windowId": window}, "status": "executed"}))
            }
            "observe" => self.observe(body).await,
            "wait" => self.wait(body).await,
            "click" | "move-pointer" | "drag" | "scroll" | "type-text" | "press-key" | "perform-element-action" | "set-element-value" => {
                self.act(name, body).await
            }
            other => Err(fail(error_codes::UNSUPPORTED, "UNSUPPORTED_OPERATION", format!("computer-use/{other}"))),
        }
    }

    fn start_session(&self, body: &Value) -> Result<Value, RpcError> {
        let configured = &self.settings.allowed_apps;
        let any_app = configured.contains(ANY_APP);
        let allowed: BTreeSet<String> = match body.get("allowedApps").and_then(Value::as_array) {
            Some(req) => {
                let req: BTreeSet<String> = req.iter().filter_map(Value::as_str).map(str::to_owned).collect();
                if let Some(bad) = req.iter().find(|a| !(any_app || configured.contains(*a))) {
                    return Err(fail(error_codes::DENIED, "TARGET_NOT_ALLOWED", format!("{bad} is not in this computer's allowed_apps")));
                }
                req
            }
            None => configured.clone(),
        };
        if allowed.is_empty() {
            return Err(fail(
                error_codes::DENIED,
                "CONSENT_REQUIRED",
                "no applications are allowed; add them to allowed_apps in the instance config",
            ));
        }
        let ttl = body
            .get("ttlSeconds")
            .and_then(Value::as_u64)
            .map_or(self.settings.session_ttl, |s| Duration::from_secs(s).min(self.settings.session_ttl));
        let mut sessions = self.sessions();
        // Expired sessions nobody ended do not count against the limit. A
        // session being used now is locked and kept; it expires on its own.
        let now = Instant::now();
        sessions.retain(|_, s| s.try_lock().map_or(true, |s| s.expires > now));
        if sessions.len() >= MAX_SESSIONS {
            return Err(fail(error_codes::OVERLOADED, "OVERLOADED", "too many computer-use sessions; end one first"));
        }
        let id = format!("sess-{}", uuid_like());
        let list: Vec<&String> = allowed.iter().collect();
        let out = json!({"sessionId": id, "expiresInSeconds": ttl.as_secs(), "allowedApps": list});
        sessions.insert(
            id,
            Arc::new(tokio::sync::Mutex::new(Session {
                allowed,
                expires: Instant::now() + ttl,
                observations: HashMap::new(),
                order: VecDeque::new(),
            })),
        );
        Ok(out)
    }

    /// `open`: an installed application by name (`app`), a web page in the
    /// default browser (`url`), or a page in a named browser (both). The
    /// backend says which application that is; the session must allow it.
    async fn open(&self, body: &Value) -> Result<Value, RpcError> {
        let (sid, s) = self.session(body).await?;
        let name = optional_str(body, "app")?;
        let url = optional_str(body, "url")?;
        if name.is_none() && url.is_none() {
            return Err(RpcError::invalid_params("app or url is required"));
        }
        if let Some(name) = name {
            check_app_name(name)?;
        }
        if let Some(url) = url {
            check_url(url)?;
        }
        let found = match name {
            Some(name) => self.backend.resolve_application(name).await,
            None => self.backend.default_browser().await,
        };
        let app = found.map_err(|e| match e.kind {
            BackendErrorKind::NotFound => fail(error_codes::NOT_FOUND, "UNKNOWN_APPLICATION", e.message),
            // Finding the application changes nothing, so nothing is unknown.
            BackendErrorKind::Failed => RpcError::new(error_codes::UNAVAILABLE, e.message),
            _ => backend_error(e),
        })?;
        if !s.permits(&app.app_id) {
            return Err(fail(
                error_codes::DENIED,
                "TARGET_NOT_ALLOWED",
                format!("{} ({}) is not allowed in this session; add it to allowed_apps in the instance config", app.app_id, app.name),
            ));
        }
        let _writer = self.input.lock().await;
        self.backend.open(&app.app_id, url).await.map_err(|e| match e.kind {
            // The system could not start it: nothing was opened.
            BackendErrorKind::NotFound => fail(error_codes::NOT_FOUND, "UNKNOWN_APPLICATION", e.message),
            _ => backend_error(e),
        })?;
        let mut out = json!({"sessionId": sid, "appId": app.app_id, "name": app.name, "status": "executed"});
        if let Some(url) = url {
            out["url"] = json!(url);
        }
        Ok(out)
    }

    async fn observe(&self, body: &Value) -> Result<Value, RpcError> {
        let (sid, mut s) = self.session(body).await?;
        let (app, window) = Self::target(body, &s)?;
        self.live_window(&app, &window).await?;
        let include: Vec<&str> = body
            .get("include")
            .and_then(Value::as_array)
            .map_or_else(|| vec!["image", "accessibility-tree"], |a| a.iter().filter_map(Value::as_str).collect());
        let obs = self.backend.observe(&window).await.map_err(backend_error)?;
        let bound = obs.window.clone().ok_or_else(|| RpcError::internal("backend returned no window for a window observation"))?;
        let observation_id = format!("obs-{}", uuid_like());
        let mut out = json!({
            "sessionId": sid,
            "observationId": observation_id,
            "target": {"appId": app, "windowId": window},
            "timeOfSample": encode::rfc3339(SystemTime::now()),
            "geometry": {"pixelWidth": obs.width, "pixelHeight": obs.height, "coordinateSpace": "capture-pixels"},
            "expiresInSeconds": self.settings.observation_ttl.as_secs(),
        });
        if include.contains(&"accessibility-tree") {
            out["elements"] = json!(
                obs.elements
                    .iter()
                    .map(|e| json!({
                        "elementId": e.element_id, "role": e.role, "name": e.name, "actions": e.actions,
                        "bounds": {"x": e.bounds.x, "y": e.bounds.y, "width": e.bounds.width, "height": e.bounds.height},
                    }))
                    .collect::<Vec<_>>()
            );
        }
        if include.contains(&"image") {
            out["image"] = self.media(&obs.png, body.get("responseFormat").and_then(Value::as_str)).await?;
        }
        s.observations.insert(
            observation_id.clone(),
            Binding { window: bound, width: obs.width, height: obs.height, elements: obs.elements, taken: Instant::now() },
        );
        s.order.push_back(observation_id);
        while s.order.len() > MAX_OBSERVATIONS_PER_SESSION {
            if let Some(old) = s.order.pop_front() {
                s.observations.remove(&old);
            }
        }
        Ok(out)
    }

    /// A bounded pause. The session is not held while waiting, so other
    /// operations and `end-session` go ahead; a session that ended or
    /// expired meanwhile is reported.
    async fn wait(&self, body: &Value) -> Result<Value, RpcError> {
        let ms = body.get("durationMs").and_then(Value::as_u64).filter(|ms| (1..=MAX_WAIT_MS).contains(ms));
        let ms = ms.ok_or_else(|| RpcError::invalid_params(format!("durationMs must be 1-{MAX_WAIT_MS}")))?;
        let (sid, s) = self.session(body).await?;
        let waited = Duration::from_millis(ms).min(s.expires.saturating_duration_since(Instant::now()));
        drop(s);
        tokio::time::sleep(waited).await;
        self.session(body).await?;
        Ok(json!({"sessionId": sid, "waitedMs": u64::try_from(waited.as_millis()).unwrap_or(u64::MAX)}))
    }

    async fn act(&self, name: &str, body: &Value) -> Result<Value, RpcError> {
        let (sid, s) = self.session(body).await?;
        let (app, window) = Self::target(body, &s)?;
        let obs_id = str_field(body, "observationId")?;
        let b = s.observations.get(obs_id).ok_or_else(|| stale("unknown observation"))?;
        if b.taken.elapsed() > self.settings.observation_ttl {
            return Err(stale("the observation expired"));
        }
        if b.window.window_id != window || b.window.app_id != app {
            return Err(RpcError::invalid_params("the observation is for a different target"));
        }
        let input = match name {
            "click" => click_input(body, b)?,
            "move-pointer" => {
                let Point { x, y } = point(body.get("position"), b)?;
                Input::MovePointer { x, y }
            }
            "drag" => drag_input(body, b)?,
            "scroll" => scroll_input(body, b)?,
            "perform-element-action" => {
                let el = element(body, b)?;
                let action = str_field(body, "action")?;
                if action == "set-value" {
                    return Err(RpcError::invalid_params("use computer-use/set-element-value to set a value"));
                }
                if !el.actions.iter().any(|a| a == action) {
                    return Err(RpcError::invalid_params(format!(
                        "element {} does not offer {action:?}; it offers {:?}",
                        el.element_id, el.actions
                    )));
                }
                Input::ElementAction { element_id: el.element_id.clone(), action: action.to_owned() }
            }
            "set-element-value" => {
                let el = element(body, b)?;
                if !el.actions.iter().any(|a| a == "set-value") {
                    return Err(RpcError::invalid_params(format!("element {} is not editable", el.element_id)));
                }
                let value = str_field(body, "value")?;
                if value.chars().count() > MAX_TEXT {
                    return Err(RpcError::invalid_params(format!("value is longer than {MAX_TEXT} characters")));
                }
                Input::SetElementValue { element_id: el.element_id.clone(), value: value.to_owned() }
            }
            "type-text" => {
                let text = str_field(body, "text")?;
                if text.chars().count() > MAX_TEXT {
                    return Err(RpcError::invalid_params(format!("text is longer than {MAX_TEXT} characters")));
                }
                Input::TypeText(text.to_owned())
            }
            _ => {
                let keys: Vec<String> = body
                    .get("keys")
                    .and_then(Value::as_array)
                    .map_or_default(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect());
                let ok = |k: &String| !k.is_empty() && k.len() <= 24 && k.chars().all(|c| c.is_ascii_alphanumeric() || "+-_".contains(c));
                if keys.is_empty() || keys.len() > 8 || !keys.iter().all(ok) {
                    return Err(RpcError::invalid_params("keys must be 1-8 key names, e.g. [\"ctrl+a\"] or [\"Backspace\"]"));
                }
                Input::PressKeys(keys)
            }
        };
        let _writer = self.input.lock().await;
        // Revalidate against the live window immediately before acting.
        let live = self.live_window(&app, &window).await?;
        if live.epoch != b.window.epoch {
            return Err(stale("the window moved or changed since the observation"));
        }
        if let Err(e) = self.backend.act(ValidatedAction { window: live, input }).await {
            let _ = self.backend.release_input().await;
            return Err(backend_error(e));
        }
        Ok(json!({"sessionId": sid, "observationId": obs_id, "status": "executed"}))
    }
}

/// An optional, non-empty string field.
fn optional_str<'a>(body: &'a Value, key: &str) -> Result<Option<&'a str>, RpcError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.as_str())),
        Some(_) => Err(RpcError::invalid_params(format!("{key} must be a non-empty string"))),
    }
}

/// An application's name, never a path, a command line or arguments.
fn check_app_name(name: &str) -> Result<(), RpcError> {
    let plain = name.chars().count() <= MAX_APP_NAME && name.chars().all(|c| !c.is_control() && !r#"\/:"*?<>|%&^;`$'"#.contains(c));
    if plain && !name.trim().starts_with('-') {
        Ok(())
    } else {
        Err(RpcError::invalid_params(format!(
            "app must be an application's name, such as \"chrome\" or \"notepad.exe\", at most {MAX_APP_NAME} characters, not a path or command"
        )))
    }
}

/// An absolute `http` or `https` URL with a host, with no spaces, quotes or
/// control characters (percent-encode them), so it reaches the browser as
/// one argument and opens nothing else.
fn check_url(url: &str) -> Result<(), RpcError> {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &url[8..]
    } else if lower.starts_with("http://") {
        &url[7..]
    } else {
        ""
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let clean = url.chars().all(|c| c.is_ascii_graphic() && !r#""<>\^`{|}"#.contains(c));
    if url.len() <= MAX_URL && clean && !host.is_empty() && !host.starts_with('@') {
        Ok(())
    } else {
        Err(RpcError::invalid_params(format!(
            "url must be an http:// or https:// address with a host, at most {MAX_URL} characters, with spaces and quotes percent-encoded"
        )))
    }
}

fn button(body: &Value) -> Result<Button, RpcError> {
    match body.get("button").and_then(Value::as_str).unwrap_or("left") {
        "left" => Ok(Button::Left),
        "right" => Ok(Button::Right),
        "middle" => Ok(Button::Middle),
        other => Err(RpcError::invalid_params(format!("unknown button {other:?}"))),
    }
}

/// The element `elementId` names, which must be in the observation.
fn element<'a>(body: &Value, b: &'a Binding) -> Result<&'a Element, RpcError> {
    let id = str_field(body, "elementId")?;
    b.elements.iter().find(|e| e.element_id == id).ok_or_else(|| stale("the element is not in this observation"))
}

/// A position inside the observation's capture.
fn point(p: Option<&Value>, b: &Binding) -> Result<Point, RpcError> {
    let p = p.ok_or_else(|| RpcError::invalid_params("position is required"))?;
    if p.get("space").and_then(Value::as_str).is_some_and(|s| s != "capture-pixels") {
        return Err(RpcError::invalid_params("position.space must be \"capture-pixels\""));
    }
    let coord = |k: &str| p.get(k).and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok());
    match (coord("x"), coord("y")) {
        (Some(x), Some(y)) if x < b.width && y < b.height => Ok(Point { x, y }),
        _ => Err(RpcError::invalid_params(format!("position must be inside the {}x{} capture", b.width, b.height))),
    }
}

fn click_input(body: &Value, b: &Binding) -> Result<Input, RpcError> {
    let button = button(body)?;
    let count = u8::try_from(body.get("clickCount").and_then(Value::as_u64).unwrap_or(1)).ok().filter(|c| (1..=3).contains(c));
    let count = count.ok_or_else(|| RpcError::invalid_params("clickCount must be 1, 2 or 3"))?;
    if body.get("elementId").is_some() {
        let el = element(body, b)?;
        // Prefer semantic invocation when the element supports it.
        if button == Button::Left && count == 1 && el.actions.iter().any(|a| a == "press") {
            return Ok(Input::ElementAction { element_id: el.element_id.clone(), action: "press".into() });
        }
        let r = el.bounds;
        return Ok(Input::Click { x: r.x + r.width / 2, y: r.y + r.height / 2, button, count });
    }
    let p = body.get("position").ok_or_else(|| RpcError::invalid_params("elementId or position is required"))?;
    let Point { x, y } = point(Some(p), b)?;
    Ok(Input::Click { x, y, button, count })
}

fn drag_input(body: &Value, b: &Binding) -> Result<Input, RpcError> {
    let path = body.get("path").and_then(Value::as_array).filter(|p| (2..=MAX_DRAG_POINTS).contains(&p.len()));
    let path = path.ok_or_else(|| RpcError::invalid_params(format!("path must be 2-{MAX_DRAG_POINTS} positions")))?;
    let path = path.iter().map(|p| point(Some(p), b)).collect::<Result<Vec<_>, _>>()?;
    Ok(Input::Drag { path, button: button(body)? })
}

fn scroll_input(body: &Value, b: &Binding) -> Result<Input, RpcError> {
    let Point { x, y } = point(body.get("position"), b)?;
    let delta = |k: &str| match body.get(k) {
        None => Ok(0),
        Some(v) => v
            .as_i64()
            .and_then(|d| i32::try_from(d).ok())
            .filter(|d| d.abs() <= MAX_SCROLL)
            .ok_or_else(|| RpcError::invalid_params(format!("{k} must be a whole number of lines from -{MAX_SCROLL} to {MAX_SCROLL}"))),
    };
    let (dx, dy) = (delta("deltaX")?, delta("deltaY")?);
    if dx == 0 && dy == 0 {
        return Err(RpcError::invalid_params("deltaX or deltaY is required"));
    }
    Ok(Input::Scroll { x, y, dx, dy })
}

/// Opaque, unguessable-enough IDs without another dependency.
fn uuid_like() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut h = RandomState::new().build_hasher();
    h.write_u128(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos());
    let a = h.finish();
    let mut h = RandomState::new().build_hasher();
    h.write_u64(a);
    format!("{a:016x}{:016x}", h.finish())
}

/// Makes the backend an instance's `backend` setting names.
type MakeBackend<B> = Box<dyn Fn(&str) -> Option<B> + Send + Sync>;

/// Where the plugin's backend comes from.
enum Source<B> {
    /// This backend, whatever the instance asks for must match it.
    One(B),
    /// The backend the instance's `backend` setting names, made at start.
    Named { kinds: Vec<String>, make: MakeBackend<B> },
}

/// The plugin: one route, `computer`, with `snapshot` and `computer-use`.
pub struct ComputerUsePlugin<B> {
    source: Source<B>,
    engine: RwLock<Option<(Arc<Engine<B>>, String)>>,
}

impl ComputerUsePlugin<LocalBackend> {
    /// The plugin with whichever in-process backend the instance names
    /// (`backend = "native"`, the default, or `"fake"`).
    #[must_use]
    pub fn local() -> Self {
        Self::named(LocalBackend::KINDS.iter().map(|k| (*k).to_owned()).collect(), LocalBackend::named)
    }
}

impl<B: ComputerBackend + Clone> ComputerUsePlugin<B> {
    /// The plugin with this backend; an instance must name its kind.
    pub fn new(backend: B) -> Self {
        Self { source: Source::One(backend), engine: RwLock::new(None) }
    }

    /// The plugin with the backend `make` returns for the instance's
    /// `backend` setting; `kinds` are the names it accepts.
    pub fn named(kinds: Vec<String>, make: impl Fn(&str) -> Option<B> + Send + Sync + 'static) -> Self {
        Self { source: Source::Named { kinds, make: Box::new(make) }, engine: RwLock::new(None) }
    }

    fn backend_for(&self, kind: &str) -> Result<B, RpcError> {
        let (backend, available) = match &self.source {
            Source::One(b) => {
                let available = b.capabilities().kind;
                ((available == kind).then(|| b.clone()), vec![available])
            }
            Source::Named { kinds, make } => (make(kind), kinds.clone()),
        };
        backend.ok_or_else(|| {
            RpcError::new(
                error_codes::UNSUPPORTED,
                format!("backend {kind:?} is not available here (available: {}); see the computer-use guide", available.join(", ")),
            )
            .with_data("reason", json!("BACKEND_UNAVAILABLE"))
        })
    }

    fn engine(&self) -> Result<(Arc<Engine<B>>, String), RpcError> {
        let g = match self.engine.read() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        g.clone().ok_or_else(|| RpcError::new(error_codes::UNAVAILABLE, "not started"))
    }
}

impl<B: ComputerBackend + Clone> Plugin for ComputerUsePlugin<B> {
    async fn start(&self, ctx: Context, params: InstanceStartParams) -> Result<(), RpcError> {
        let settings = Settings::from_config(&params.config);
        let backend = self.backend_for(&settings.backend)?;
        let name = settings.name.clone();
        let engine = Arc::new(Engine::new(backend, settings).with_host(ctx));
        if let Ok(mut g) = self.engine.write() {
            *g = Some((engine, name));
        }
        Ok(())
    }

    async fn routes(&self) -> Result<RoutesEnumerateResult, RpcError> {
        let (engine, name) = self.engine()?;
        Ok(RoutesEnumerateResult {
            revision: 1,
            routes: vec![WorkerRoute {
                native_id: ROUTE_ID.into(),
                display_name: name,
                interfaces: vec![
                    InterfaceRef { name: ns("snapshot"), version: "1.0".into(), ..Default::default() },
                    InterfaceRef { name: ns("computer-use"), version: "1.0".into(), ..Default::default() },
                ],
                availability: Availability::Ready,
                attributes: engine.attributes(),
                ontological_types: vec!["COMPUTER".into()],
                manufacturer: None,
                model: None,
                mac_addresses: Vec::new(),
            }],
        })
    }

    async fn dispatch(&self, params: DispatchParams) -> Result<DispatchResult, RpcError> {
        let (engine, _) = self.engine()?;
        if params.local_route_id != ROUTE_ID {
            return Err(RpcError::new(error_codes::NOT_FOUND, format!("no route {:?}", params.local_route_id)));
        }
        let h = &params.message.header;
        let body = &params.message.body;
        let (response_name, out) = if h.namespace == ns("snapshot") && h.name == "get-snapshot" {
            ("get-snapshot-response".to_owned(), engine.get_snapshot(body).await?)
        } else if h.namespace == ns("computer-use") {
            (format!("{}-response", h.name), engine.computer_use(&h.name, body).await?)
        } else {
            return Err(RpcError::new(error_codes::UNSUPPORTED, format!("unsupported message {}/{}", h.namespace, h.name)));
        };
        Ok(DispatchResult {
            outcome: Outcome::Completed,
            response: Some(Message {
                header: MessageHeader { namespace: h.namespace.clone(), name: response_name, version: h.version.clone() },
                body: out,
            }),
        })
    }

    async fn query_attributes(&self, _params: AttributesQueryParams) -> Result<Map<String, Value>, RpcError> {
        Ok(self.engine()?.0.attributes())
    }
}

#[cfg(test)]
mod tests;
