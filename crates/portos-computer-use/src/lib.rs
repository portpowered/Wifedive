//! The bundled computer-use plugin (architecture plan Phase A,
//! computer-use contract §3–5).
//!
//! Implements `snapshot` 1.0 (`get-snapshot`) and `computer-use` 1.0:
//! sessions with an app allowlist and expiry, `observe` producing an
//! observation bound to a window and its geometry epoch, and
//! `perform-actions`, the one way to send input: an ordered list of mouse
//! and keyboard actions, checked whole before the first one runs and tied to
//! an observation that is revalidated against the live window as they run
//! ([`actions`]). Input is never retried. `stop-actions` and the person's
//! own mouse or keyboard end a running list. `open` starts an installed
//! application by the name a person would use, optionally with an
//! `http`/`https` page: the backend reports which application that is, and
//! the engine allows it only if the session does.
//!
//! The OS work sits behind [`ComputerBackend`]. This build has the
//! deterministic [`FakeBackend`] and native backends on Windows, Linux and macOS.
//! [`LocalBackend`] picks one by the instance's
//! `backend` setting. When the daemon runs in the user's session, its
//! worker runs the backend in-process. When it does not, the backend lives
//! in the user-session helper and the worker reaches it through
//! [`RemoteBackend`] (the helper protocol in [`remote`]), which the daemon
//! connects via the user-session [`broker`].
//!
//! Two more policies live here: the display grant ([`grant`]), which guards
//! live desktop input outside a session, and physical takeover
//! ([`takeover`]). A backend's activity monitor only reports.
//!
//! Not yet: UI Automation elements on Windows,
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
#[cfg(target_os = "macos")]
pub mod native_macos;
#[cfg(windows)]
pub mod native_windows;
mod open;
pub mod remote;
mod run;
pub mod takeover;
pub mod transport;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

use portos_domain::CAPABILITY_PREFIX;
use portos_jsonrpc::{RpcError, error_codes};
use portos_plugin_sdk::Context;
use serde_json::{Map, Value, json};

pub use crate::backend::ComputerBackend;
use crate::backend::{BackendError, BackendErrorKind, WindowRef};
pub use crate::fake::FakeBackend;
pub use crate::grant::{DisplayGrant, DisplaySelection};
pub use crate::local::LocalBackend;
pub use crate::remote::{RemoteBackend, serve_backend};
pub use crate::takeover::{Takeover, UserActive};

pub const ROUTE_ID: &str = "computer";
/// Every `computer-use` message the engine implements.
pub const OPERATIONS: [&str; 8] =
    ["start-session", "end-session", "list-windows", "open", "focus-window", "observe", "perform-actions", "stop-actions"];
const MAX_SESSIONS: usize = 4;
const MAX_OBSERVATIONS_PER_SESSION: usize = 16;
/// Inline base64 ceiling, below the plugin protocol's 1 MiB frame. Backends
/// keep captures inside it ([`encode::fit_image`]).
pub(crate) const MAX_INLINE_MEDIA: usize = 512 * 1024;
/// How long `observeAfter` waits, by default, for the window to stop
/// changing before it is captured anyway.
const DEFAULT_SETTLE_MS: u64 = 1500;
/// The longest `observeAfter.settleMs`.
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

/// What a session's running actions listen to.
#[derive(Debug, Clone, Copy, Default)]
struct Signal {
    /// The session is over, not only its current actions.
    ended: bool,
}

/// A session and the signal that reaches it while an operation holds it.
struct Entry {
    signal: tokio::sync::watch::Sender<Signal>,
    state: Arc<tokio::sync::Mutex<Session>>,
}

impl Entry {
    // A session can end while a request already owns its state lock but
    // is waiting for the input writer or a backend lookup.
    fn require_active(&self, session: &Session) -> Result<(), RpcError> {
        if self.signal.borrow().ended || Instant::now() >= session.expires {
            return Err(fail(error_codes::NOT_FOUND, "SESSION_EXPIRED", "the session ended or expired; start a new one"));
        }
        Ok(())
    }

    fn end(&self) {
        self.signal.send_modify(|s| s.ended = true);
    }
}

/// The plugin's engine: policy and state, independent of the transport.
pub struct Engine<B> {
    core: Arc<Core<B>>,
}

/// What an [`Engine`] shares with its timers (a session's end, held input's).
pub struct Core<B> {
    backend: B,
    settings: Settings,
    sessions: Mutex<HashMap<String, Arc<Entry>>>,
    stopping: AtomicBool,
    /// One writer per desktop (contract C08): input from every session goes
    /// through this lock, in arrival order, from the final check against
    /// the live window to the end of the injection.
    input: Arc<tokio::sync::Mutex<()>>,
    /// What `perform-actions` left down. Changed only with `input` locked.
    held: Mutex<run::Held>,
    /// The host connection, for `responseFormat: URL` media.
    host: Option<Context>,
}

impl<B> Deref for Engine<B> {
    type Target = Arc<Core<B>>;

    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<B: ComputerBackend> Engine<B> {
    pub fn new(backend: B, settings: Settings) -> Self {
        Self::build(backend, settings, None)
    }

    /// An engine that stores `URL` media with this host (architecture plan §10).
    pub fn with_host(backend: B, settings: Settings, host: Context) -> Self {
        Self::build(backend, settings, Some(host))
    }

    fn build(backend: B, settings: Settings, host: Option<Context>) -> Self {
        let core = Core {
            backend,
            settings,
            stopping: AtomicBool::new(false),
            sessions: Mutex::default(),
            input: Arc::default(),
            held: Mutex::default(),
            host,
        };
        Self { core: Arc::new(core) }
    }
}

impl<B: ComputerBackend> Core<B> {
    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Entry>>> {
        lock(&self.sessions)
    }

    fn entry(&self, body: &Value) -> Result<(String, Arc<Entry>), RpcError> {
        let id = str_field(body, "sessionId")?.to_owned();
        let entry = self.sessions().get(&id).filter(|e| !e.signal.borrow().ended).cloned();
        entry.map(|e| (id, e)).ok_or_else(|| fail(error_codes::NOT_FOUND, "SESSION_EXPIRED", "no such session; start a new one"))
    }

    /// Locks a live session: one operation at a time per session.
    async fn session(self: &Arc<Self>, body: &Value) -> Result<(Arc<Entry>, tokio::sync::OwnedMutexGuard<Session>), RpcError> {
        let (id, entry) = self.entry(body)?;
        let guard = self.locked(&id, &entry).await?;
        Ok((entry, guard))
    }

    async fn locked(self: &Arc<Self>, id: &str, entry: &Entry) -> Result<tokio::sync::OwnedMutexGuard<Session>, RpcError> {
        let guard = entry.state.clone().lock_owned().await;
        if let Err(error) = entry.require_active(&guard) {
            drop(guard);
            self.end(id).await?;
            return Err(error);
        }
        Ok(guard)
    }

    /// Revoke before waiting. Concurrent callers must all wait for running
    /// actions to stop, even if another caller already sent the signal.
    async fn end(self: &Arc<Self>, id: &str) -> Result<(), RpcError> {
        let entry = self.sessions().get(id).cloned();
        if let Some(entry) = entry {
            entry.end();
            self.wait_for_session(id, &entry).await;
        }
        // An earlier end may have revoked the session but failed to release
        // its input. Retry only that cleanup, never any action.
        let released = self.let_go_of(id).await;
        self.unwatch_when_idle().await;
        released
    }

    // Keep a revoked entry reachable until its last native operation has
    // finished. A concurrent end-session must wait for that operation too.
    async fn wait_for_session(&self, id: &str, entry: &Arc<Entry>) {
        let _running = entry.state.lock().await;
        let mut sessions = self.sessions();
        if sessions.get(id).is_some_and(|current| Arc::ptr_eq(current, entry)) {
            sessions.remove(id);
        }
    }

    /// An app grant can be replaced with another while a list has a key down.
    /// Signal every entry before waiting for any one of them. Otherwise an
    /// operation waiting on the desktop could run as its predecessor stops.
    async fn revoke_all(self: &Arc<Self>) -> Result<(), RpcError> {
        let entries = self.sessions().clone();
        for entry in entries.values() {
            entry.end();
        }
        let mut result = Ok(());
        for (id, entry) in entries {
            self.wait_for_session(&id, &entry).await;
            result = result.and(self.let_go_of(&id).await);
        }
        result
    }

    async fn shutdown(self: &Arc<Self>) {
        self.stopping.store(true, Ordering::Release);
        if let Err(error) = self.revoke_all().await {
            eprintln!("computer use: {}", error.message);
        }
        let _writer = self.input.lock().await;
        if let Err(error) = self.let_go().await {
            eprintln!("computer use: {}", error.message);
        }
        self.backend.watch_person(false).await;
    }

    async fn unwatch_when_idle(&self) {
        if self.sessions().is_empty() {
            self.backend.watch_person(false).await;
        }
    }

    /// Refuses work up front when the interactive session is unreachable:
    /// nothing was sent, so this is an admission failure, not an unknown
    /// outcome. Sessions do not survive it (contract §4: no automatic resume
    /// after helper replacement).
    async fn admit(self: &Arc<Self>) -> Result<(), RpcError> {
        if self.backend.interactive_session_available() {
            return Ok(());
        }
        let released = self.revoke_all().await;
        self.unwatch_when_idle().await;
        released?;
        Err(fail(
            error_codes::UNAVAILABLE,
            "SESSION_UNAVAILABLE",
            "the interactive session is not available (is the desktop helper running?)",
        ))
    }

    /// The window an ID names, as it is now, if the session may use it.
    async fn window(&self, id: &str, session: &Session) -> Result<WindowRef, RpcError> {
        let windows = self.backend.all_windows().await.map_err(backend_error)?;
        let window = windows.into_iter().find(|w| w.window_id == id).ok_or_else(|| stale("the window is gone"))?;
        if session.permits(&window.app_id) {
            return Ok(window);
        }
        Err(fail(error_codes::DENIED, "TARGET_NOT_ALLOWED", format!("{} is not allowed in this session", window.app_id)))
    }

    /// The interface configuration this computer declares.
    #[must_use]
    pub fn configuration(&self) -> Map<String, Value> {
        let platform = if cfg!(windows) {
            "WINDOWS"
        } else if cfg!(target_os = "macos") {
            "MACOS"
        } else {
            "LINUX"
        };
        let mut m = Map::new();
        m.insert("platform".into(), json!(platform));
        m.insert("supportedActions".into(), json!(actions::KINDS));
        m.insert("maxBatchActions".into(), json!(actions::MAX_ACTIONS));
        m.insert("maxBatchDuration".into(), json!(actions::MAX_DURATION_MS));
        m
    }

    /// The messages this computer implements, when it lacks some: `None`
    /// means all of the interface's.
    #[must_use]
    pub fn messages(&self) -> Option<Vec<String>> {
        let operations = self.backend.capabilities().operations;
        (operations.len() < OPERATIONS.len()).then_some(operations)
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
        let readiness = match (available, caps.screen_capture_permission && caps.input_control_permission) {
            (false, _) => "UNAVAILABLE",
            (true, false) => "PERMISSION_REQUIRED",
            (true, true) => "READY",
        };
        let mut m = Map::new();
        // The interface's own attribute; the others stay on this computer.
        m.insert("readiness".into(), json!({"value": readiness}));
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
    pub async fn get_snapshot(self: &Arc<Self>, body: &Value) -> Result<Value, RpcError> {
        if !self.settings.allow_display_capture {
            return Err(fail(
                error_codes::DENIED,
                "PERMISSION_DENIED",
                "full-display capture is off; set allow_display_capture = true in this instance, or use a computer-use session",
            ));
        }
        self.admit().await?;
        let cap = self.backend.capture_display().await.map_err(backend_error)?;
        let image = self.media(&cap.image, body.get("responseFormat").and_then(Value::as_str)).await?;
        Ok(json!({"image": image, "timeOfSample": encode::rfc3339(SystemTime::now())}))
    }

    /// One `computer-use` message.
    pub async fn computer_use(self: &Arc<Self>, name: &str, body: &Value) -> Result<Value, RpcError> {
        // Cleanup is owned by the engine. It must reach a running action
        // even if a helper is gone or busy checking desktop permissions.
        match name {
            "end-session" => {
                self.end(str_field(body, "sessionId")?).await?;
                return Ok(json!({}));
            }
            "stop-actions" => return self.stop_actions(body).await,
            _ => {}
        }
        if !self.backend.capabilities().operations.iter().any(|o| o == name) {
            let message = if actions::RETIRED.contains(&name) {
                format!("computer-use/{name} is now an action of computer-use/perform-actions")
            } else {
                format!("computer-use/{name} is not supported by this backend")
            };
            return Err(fail(error_codes::UNSUPPORTED, "UNSUPPORTED_OPERATION", message));
        }
        self.admit().await?;
        match name {
            "start-session" => self.start_session(body).await,
            "list-windows" => self.list_windows(body).await,
            "open" => self.open(body).await,
            "focus-window" => self.focus(body).await,
            "observe" => self.observe(body).await,
            "perform-actions" => self.perform_actions(body).await,
            other => Err(fail(error_codes::UNSUPPORTED, "UNSUPPORTED_OPERATION", format!("computer-use/{other}"))),
        }
    }

    /// Every allowed window, the one in front first.
    async fn list_windows(self: &Arc<Self>, body: &Value) -> Result<Value, RpcError> {
        let (entry, s) = self.session(body).await?;
        let windows = self.backend.all_windows().await.map_err(backend_error)?;
        entry.require_active(&s)?;
        // Names are a convenience: without them the IDs still do.
        let apps = self.backend.applications().await.unwrap_or_default();
        entry.require_active(&s)?;
        let list: Vec<Value> = windows
            .into_iter()
            .filter(|w| s.permits(&w.app_id))
            .map(|w| {
                let mut out = window_json(&w);
                if let Some(app) = apps.iter().find(|a| a.app_id == w.app_id) {
                    out["appName"] = json!(app.name);
                }
                out
            })
            .collect();
        Ok(json!({"windows": list}))
    }

    async fn start_session(self: &Arc<Self>, body: &Value) -> Result<Value, RpcError> {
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
        let list: Vec<String> = allowed.iter().cloned().collect();
        let id = self.add_session(Session {
            allowed,
            expires: Instant::now() + ttl,
            observations: HashMap::new(),
            order: VecDeque::new(),
            taken: 0,
        })?;
        // Watched for the whole session, so that a list of actions starts
        // knowing whether the person is busy.
        self.backend.watch_person(true).await;
        if self.stopping.load(Ordering::Acquire) {
            self.end(&id).await?;
            return Err(fail(error_codes::NOT_FOUND, "SESSION_EXPIRED", "the computer-use worker stopped"));
        }
        self.end_after(&id, ttl);
        Ok(json!({"sessionId": id, "allowedApps": list, "expiresAt": encode::rfc3339(SystemTime::now() + ttl)}))
    }

    fn add_session(&self, session: Session) -> Result<String, RpcError> {
        let mut sessions = self.sessions();
        if self.stopping.load(Ordering::Acquire) {
            return Err(fail(error_codes::UNAVAILABLE, "SESSION_UNAVAILABLE", "the computer-use worker is stopping"));
        }
        // Expired sessions nobody ended do not count against the limit. A
        // session being used now is locked and kept; it expires on its own.
        let now = Instant::now();
        sessions.retain(|_, e| e.state.try_lock().map_or(true, |s| s.expires > now));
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
        let entry = Entry { signal: tokio::sync::watch::Sender::default(), state: Arc::new(tokio::sync::Mutex::new(session)) };
        sessions.insert(id.clone(), Arc::new(entry));
        Ok(id)
    }

    /// Ends the session when its time is up, even if nobody asks for it
    /// again: running actions stop and the person is no longer watched.
    fn end_after(self: &Arc<Self>, id: &str, ttl: Duration) {
        let (core, id) = (Arc::downgrade(self), id.to_owned());
        let entry = self.sessions().get(&id).map_or_else(Weak::new, Arc::downgrade);
        tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            let Some(core) = core.upgrade() else { return };
            // The ID may name a newer session by now.
            let same = core.sessions().get(&id).is_some_and(|e| std::ptr::eq(Arc::as_ptr(e), entry.as_ptr()));
            if same && let Err(error) = core.end(&id).await {
                eprintln!("computer use: {}", error.message);
            }
        });
    }
}

fn window_json(w: &WindowRef) -> Value {
    json!({"windowId": w.window_id, "appId": w.app_id, "title": w.title})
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
