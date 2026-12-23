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
//! deterministic [`FakeBackend`] and the native backend on Windows
//! (`native_windows`) and on Linux with X11 (`native_linux`); [`LocalBackend`] picks one by the instance's
//! `backend` setting. When the daemon runs in the user's session, its
//! worker runs the backend in-process. When it does not, the backend lives
//! in the user-session helper and the worker reaches it through
//! [`RemoteBackend`] (the helper protocol in [`remote`]), which the daemon
//! connects via the user-session [`broker`].
//!
//! Live desktop input outside a session is guarded by policy that lives
//! here too: the display grant ([`grant`]) and physical takeover
//! ([`takeover`]); a backend's activity monitor only reports.
//!
//! Not yet: a native backend for macOS, UI Automation elements on Windows,
//! AT-SPI elements on Linux, and the consent prompt, session indicator and
//! stop control of the computer-use contract.

mod actions;
pub mod backend;
pub mod broker;
pub mod call_history;
mod plugin;
pub use plugin::ComputerUsePlugin;
pub mod encode;
pub mod fake;
pub mod grant;
pub mod local;
#[cfg(target_os = "linux")]
pub mod native_linux;
#[cfg(windows)]
pub mod native_windows;
mod open;
pub mod remote;
pub mod takeover;
pub mod transport;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use portos_domain::CAPABILITY_PREFIX;
use portos_jsonrpc::{RpcError, error_codes};
use portos_plugin_sdk::Context;
use serde_json::{Map, Value, json};

pub use crate::backend::ComputerBackend;
use crate::backend::{BackendError, BackendErrorKind, Element, WindowRef};
pub use crate::fake::FakeBackend;
pub use crate::grant::{DisplayGrant, DisplaySelection};
pub use crate::local::LocalBackend;
pub use crate::remote::{RemoteBackend, serve_backend};
pub use crate::takeover::{Takeover, UserActive};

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
/// Inline base64 ceiling, below the plugin protocol's 1 MiB frame. Backends
/// keep captures inside it ([`encode::fit_image`]).
pub(crate) const MAX_INLINE_MEDIA: usize = 512 * 1024;
const MAX_TEXT: usize = 10_000;
/// The longest `wait` (contract §3: bounded, not a long blocking operation).
const MAX_WAIT_MS: u64 = 10_000;
const MAX_DRAG_POINTS: usize = 64;
/// The largest scroll per call, in lines, on either axis.
const MAX_SCROLL: i32 = 100;
/// How long an input message's `observe` waits, by default, for the
/// window to stop changing before it captures it anyway.
const DEFAULT_SETTLE_MS: u64 = 1500;
/// The longest `observe.settleMs` an input message takes.
const MAX_SETTLE_MS: u64 = 5000;
/// The pause before the first capture after input, and between captures
/// while the window settles.
const SETTLE_STEP: Duration = Duration::from_millis(80);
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
    /// `display_grant`: the whole-monitor grant a realtime worker uses
    /// ([`grant`]). Off by default; app-allowlist sessions ignore it.
    pub display_grant: DisplayGrant,
    pub session_ttl: Duration,
    pub observation_ttl: Duration,
}

impl Settings {
    /// Fails only on an invalid `display_grant` (`INVALID_CONFIG`).
    pub fn from_config(cfg: &Value) -> Result<Self, RpcError> {
        let secs = |k: &str, d: u64| Duration::from_secs(cfg.get(k).and_then(Value::as_u64).unwrap_or(d));
        Ok(Self {
            backend: cfg.get("backend").and_then(Value::as_str).unwrap_or("native").to_owned(),
            name: cfg.get("name").and_then(Value::as_str).unwrap_or("This computer").to_owned(),
            allowed_apps: cfg
                .get("allowed_apps")
                .and_then(Value::as_array)
                .map_or_default(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()),
            allow_display_capture: cfg.get("allow_display_capture").and_then(Value::as_bool) == Some(true),
            display_grant: DisplayGrant::from_config(cfg)?,
            session_ttl: secs("session_ttl_seconds", 300),
            observation_ttl: secs("observation_ttl_seconds", 60),
        })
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
    /// Observations taken so far: the next one's ID is `o<taken + 1>`.
    taken: u64,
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
    async fn media(&self, image: &[u8], format: Option<&str>) -> Result<Value, RpcError> {
        let mime = encode::image_mime(image);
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
                let object = host.store_media(mime, image).await?;
                return Ok(json!({
                    "mimeType": object.mime_type, "byteLength": object.byte_length, "url": object.url,
                    "sha256": object.sha256, "expiresAt": object.expires_at,
                }));
            }
            Some(other) => return Err(RpcError::invalid_params(format!("unknown responseFormat {other:?}"))),
        }
        let data = encode::base64(image);
        if data.len() > MAX_INLINE_MEDIA {
            return Err(fail(
                error_codes::UNSUPPORTED,
                "MEDIA_TOO_LARGE",
                format!("image is {} bytes; the inline limit is {MAX_INLINE_MEDIA}", data.len()),
            ));
        }
        Ok(json!({"mimeType": mime, "byteLength": image.len(), "data": data}))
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
        let image = self.media(&cap.image, body.get("responseFormat").and_then(Value::as_str)).await?;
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
            "list-applications" => self.list_applications(body).await,
            "list-windows" => self.list_windows(body).await,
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
            "focus-window" => self.focus(body).await,
            "observe" => self.observe(&self.in_front(body).await?).await,
            "wait" => self.wait(body).await,
            "click" | "move-pointer" | "drag" | "scroll" | "type-text" | "press-key" | "perform-element-action" | "set-element-value" => {
                self.act(name, body).await
            }
            other => Err(fail(error_codes::UNSUPPORTED, "UNSUPPORTED_OPERATION", format!("computer-use/{other}"))),
        }
    }

    async fn list_applications(&self, body: &Value) -> Result<Value, RpcError> {
        let (_, s) = self.session(body).await?;
        let apps = self.backend.applications().await.map_err(backend_error)?;
        let list: Vec<Value> =
            apps.into_iter().filter(|a| s.permits(&a.app_id)).map(|a| json!({"appId": a.app_id, "name": a.name})).collect();
        Ok(json!({"applications": list}))
    }

    async fn list_windows(&self, body: &Value) -> Result<Value, RpcError> {
        let (_, s) = self.session(body).await?;
        let windows = if body.get("appId").is_some() {
            let app = str_field(body, "appId")?;
            if !s.permits(app) {
                return Err(fail(error_codes::DENIED, "TARGET_NOT_ALLOWED", format!("{app} is not allowed in this session")));
            }
            self.backend.windows(app).await.map_err(backend_error)?
        } else {
            // Without `appId`: every allowed window, the one in front first.
            self.backend.all_windows().await.map_err(backend_error)?.into_iter().filter(|w| s.permits(&w.app_id)).collect()
        };
        let list: Vec<Value> = windows.into_iter().map(|w| json!({"windowId": w.window_id, "appId": w.app_id, "title": w.title})).collect();
        Ok(json!({"windows": list}))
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
        // Short IDs: an agent writes them in every message it sends.
        let id = loop {
            let id = format!("s{}", &uuid_like()[..6]);
            if !sessions.contains_key(&id) {
                break id;
            }
        };
        let list: Vec<&String> = allowed.iter().collect();
        let out = json!({"sessionId": id, "expiresInSeconds": ttl.as_secs(), "allowedApps": list});
        sessions.insert(
            id,
            Arc::new(tokio::sync::Mutex::new(Session {
                allowed,
                expires: Instant::now() + ttl,
                observations: HashMap::new(),
                order: VecDeque::new(),
                taken: 0,
            })),
        );
        Ok(out)
    }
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

#[cfg(test)]
mod tests;
