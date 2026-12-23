//! The Wifedive plugin (Skydive is the protocol it speaks): a realtime computer-use call on this computer.
//!
//! It gives this computer an endpoint with the `wifedive` capability and the
//! messages `start-call`, `end-call`, `say`, `get-status`, `get-tasks`, `get-displays`, `delete-data`, `forget-history` and `record` (usage
//! statistics, [`analytics`]), driven through
//! `portos wifedive` (`portos devices control` and `portos events`). Each
//! message maps to the call library ([`worker::Session`]) and answers with the
//! call's status; the route's attributes are published as the call changes.

// Denied everywhere but `os`, the one module that calls Win32 (wire Task 19).
#![deny(unsafe_code)]
// The worker runs on Windows. Elsewhere the crate builds for its portable parts and tests, and the
// Windows-only wiring leaves some helpers unused.
#![cfg_attr(not(windows), allow(dead_code, unused_imports, clippy::unused_self))]

pub mod analytics;
/// This build's stamp (`portos-tray/build/build_info.rs`): each recording notes it about its client.
pub mod build_info {
    include!("../../portos-tray/build/build_info.rs");
}
pub mod config;
mod delete;
pub mod deps;
#[cfg(windows)]
pub mod desktop_edges;
pub mod displays;
mod ends;
pub mod ledger_file;
#[cfg(windows)]
#[allow(unsafe_code)]
mod os;
/// The overlay's native window, which the engine's overlay thread paints on.
#[cfg(windows)]
pub mod overlay_window;
pub mod own_file;
mod perf_publish;

/// The OS's key state, for the live release test (`tests/live_release.rs`).
#[cfg(all(windows, feature = "test-util"))]
pub mod key_state {
    /// Whether the OS holds virtual key `vk` down now.
    #[must_use]
    pub fn down(vk: u8) -> bool {
        crate::os::key_down(vk)
    }
}
pub mod worker;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use portos_domain::protocol::{AttributesQueryParams, DispatchParams, DispatchResult, InstanceStartParams, Outcome, RoutesEnumerateResult};
use portos_domain::{Availability, CAPABILITY_PREFIX, InterfaceRef, Message, MessageHeader, WorkerRoute};
use portos_jsonrpc::{RpcError, error_codes};
use portos_plugin_sdk::{Context, Plugin};
use portos_skydive_session::edge::audio::Microphone;
use portos_skydive_session::edge::store::view::Snapshots;
use portos_skydive_session::session::Refusal;
use serde_json::{Map, Value, json};

use crate::analytics::Analytics;
use crate::analytics::event::{Event, Feature, Input};
use crate::deps::ConfigCell;

#[cfg(windows)]
mod hotkey;
use crate::worker::{Desktop, MakeDeps, Session, ThisDesktop};

pub use config::{DisplayChoice, SkydiveConfig};

/// The one route this plugin offers.
pub const ROUTE_ID: &str = "wifedive";
/// The capability interface name.
pub const INTERFACE: &str = "wifedive";
/// The messages of the interface.
pub const MESSAGES: [&str; 9] =
    ["start-call", "end-call", "say", "get-status", "get-tasks", "get-displays", "record", "delete-data", "forget-history"];

fn namespace() -> String {
    format!("{CAPABILITY_PREFIX}{INTERFACE}")
}

/// What the route reports as attributes and in `get-status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// `idle` until a call starts.
    pub call_state: String,
    /// Why the last call ended or the worker is not ready, when it says.
    pub reason: Option<String>,
    pub paused: bool,
    pub busy: bool,
    pub thinking: bool,
    /// What the open call can hear from the microphone.
    pub microphone: Microphone,
    /// Elevated-target refusals since the latest call attempt entered connecting.
    pub refused: u64,
    /// Strokes the overlay presented in this call, retained through idle.
    pub ink_drawn: u64,
    /// What the current or last call found at its start and went on despite
    /// (`SKYDIVE_STORE_UNREADABLE`: its saved tasks could not be read, so it started fresh).
    pub notice: Option<String>,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            call_state: "idle".into(),
            reason: None,
            paused: false,
            busy: false,
            thinking: false,
            microphone: Microphone::Absent,
            refused: 0,
            ink_drawn: 0,
            notice: None,
        }
    }
}

impl Status {
    /// The route's call phase, flags, microphone availability, refusal count and notice.
    #[must_use]
    pub fn attributes(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("callState".into(), json!(self.call_state));
        m.insert("reason".into(), self.reason.as_ref().map_or(Value::Null, |r| json!(r)));
        m.insert("paused".into(), json!(self.paused));
        m.insert("busy".into(), json!(self.busy));
        m.insert("thinking".into(), json!(self.thinking));
        m.insert("microphone".into(), json!(self.microphone.as_str()));
        m.insert("refused".into(), json!({ "count": self.refused, "reason": "ELEVATED_TARGET" }));
        m.insert("inkDrawn".into(), json!(self.ink_drawn));
        m.insert("notice".into(), self.notice.as_ref().map_or(Value::Null, |n| json!(n)));
        m
    }
}

/// How long the attribute watcher waits before it looks again by itself: a change is published
/// as soon as it is woken, and at the latest this long after one that came between two looks.
const WATCH_SLICE: Duration = Duration::from_millis(500);

/// A message's blocking call panicked or never ran: it may have reached the server or the desktop.
const OUTCOME_UNKNOWN: Refusal = Refusal {
    code: error_codes::OUTCOME_UNKNOWN,
    reason: "SKYDIVE_OUTCOME_UNKNOWN",
    message: "the call failed while it ran the command; it may or may not have taken effect: read its status",
};
/// `start-call` whose `own_windows` or `own_processes` is not a list of window handles or process
/// ids.
const OWN_WINDOWS_INVALID: Refusal = Refusal {
    code: error_codes::INVALID_PARAMS,
    reason: "OWN_WINDOWS_INVALID",
    message: "start-call's \"own_windows\" must be a list of window handles and \"own_processes\" a list of process ids",
};
/// `say` without a `text` string.
const TEXT_REQUIRED: Refusal =
    Refusal { code: error_codes::INVALID_PARAMS, reason: "TEXT_REQUIRED", message: "say needs a \"text\" string in its body" };

/// The plugin. One worker serves one instance, with at most one call at a time.
pub struct SkydivePlugin {
    session: Arc<Session>,
    /// The settings calls are made with, once the instance has started.
    config: ConfigCell,
    #[cfg(windows)]
    hotkey_report: Mutex<Option<hotkey::Report>>,
    /// The attribute watcher of the instance's current start.
    watchers: Watchers,
    tasks: Snapshots,
    /// Usage statistics (W21), started with the instance when they are allowed.
    analytics: Arc<Analytics>,
    /// Releases what a killed worker left held, as the instance starts: `None` is
    /// `deps::release_left_held` (tests put a release onto a fake desktop here).
    left_held: Option<LeftHeld>,
}

type LeftHeld = Box<dyn Fn(&SkydiveConfig) -> usize + Send + Sync>;

/// The attribute watchers: the current one, which an instance start replaces and a stop ends, and
/// the revision they publish under, which only grows, across restarts too.
struct Watchers {
    /// The current watcher's stop flag and task. A replaced watcher ends at its next look.
    current: Mutex<Option<(Arc<AtomicBool>, tokio::task::JoinHandle<()>)>>,
    revision: Arc<AtomicU64>,
}

impl Default for Watchers {
    fn default() -> Self {
        // The route is enumerated at revision 1.
        Self { current: Mutex::default(), revision: Arc::new(AtomicU64::new(1)) }
    }
}

impl Watchers {
    /// Starts a new current watcher, `spawn` given its stop flag; the one it replaces is told to
    /// end. The stop flag, for a look.
    fn begin(&self, spawn: impl FnOnce(Arc<AtomicBool>) -> tokio::task::JoinHandle<()>) -> Arc<AtomicBool> {
        let stop = Arc::new(AtomicBool::new(false));
        let task = spawn(Arc::clone(&stop));
        let old = self.current.lock().unwrap_or_else(PoisonError::into_inner).replace((Arc::clone(&stop), task));
        if let Some((old, _)) = old {
            old.store(true, Ordering::Release);
        }
        stop
    }

    /// Tells the current watcher to end; its task, to wait for.
    fn end(&self) -> Option<tokio::task::JoinHandle<()>> {
        let (old, task) = self.current.lock().unwrap_or_else(PoisonError::into_inner).take()?;
        old.store(true, Ordering::Release);
        Some(task)
    }
}

/// The next attribute revision: after the enumerated one, and after every one published.
fn next_revision(revision: &AtomicU64) -> u64 {
    revision.fetch_add(1, Ordering::AcqRel) + 1
}

impl Default for SkydivePlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl SkydivePlugin {
    /// Calls on this computer's desktop, made from the instance's settings.
    #[must_use]
    pub fn new() -> Self {
        let config = ConfigCell::default();
        Self::with(deps::make_deps(Arc::clone(&config)), Box::new(ThisDesktop), config)
    }

    /// Calls made by `make` (which may read `config`, set when the instance starts) on `desktop`.
    #[must_use]
    pub fn with(make: MakeDeps, desktop: Box<dyn Desktop>, config: ConfigCell) -> Self {
        let session = Arc::new(Session::new(make, desktop));
        Self {
            session,
            config,
            watchers: Watchers::default(),
            tasks: Snapshots::default(),
            analytics: Arc::default(),
            left_held: None,
            #[cfg(windows)]
            hotkey_report: Mutex::default(),
        }
    }

    /// The call library. The binary keeps a copy, so the last one is dropped (and a running call
    /// ended, which blocks) on its main thread once the host has gone, never on the runtime.
    #[must_use]
    pub fn session(&self) -> Arc<Session> {
        Arc::clone(&self.session)
    }

    /// Usage statistics. The binary keeps a copy, so the request at exit goes once the host has
    /// gone.
    #[must_use]
    pub fn analytics(&self) -> Arc<Analytics> {
        Arc::clone(&self.analytics)
    }

    /// The instance's settings from `params`; before any call, what a killed worker of this
    /// instance left held goes up.
    fn configure(&self, params: &InstanceStartParams) -> Result<(), RpcError> {
        let mut config = SkydiveConfig::from_value(&params.config)?;
        deps::check_display(&config)?;
        config.data_dir = Some(std::path::PathBuf::from(&params.data_directory)).filter(|d| !d.as_os_str().is_empty());
        // The count is logged.
        let _ = self.left_held.as_ref().map_or_else(|| deps::release_left_held(&config), |f| f(&config));
        let mut cell = self.config.lock().unwrap_or_else(PoisonError::into_inner);
        // The droid's windows outlive an instance restart (kept here) and a worker restart (kept in
        // the data directory): a call started by `say` keeps them.
        if let Some(old) = cell.take() {
            (config.own_windows, config.own_processes) = (old.own_windows, old.own_processes);
        } else if let Some(own) = config.data_dir.as_deref().and_then(|d| own_file::OwnFile::in_dir(d).read()) {
            (config.own_windows, config.own_processes) = own;
        }
        self.tasks.clear();
        self.session.configure_history(config.data_dir.as_deref());
        self.analytics.start(&config);
        *cell = Some(config);
        Ok(())
    }

    fn status(&self) -> Status {
        self.session.status().attributes()
    }

    /// Publishes the route's attributes whenever they change, until the instance stops or starts
    /// again (which starts the next watcher).
    fn watch(&self, ctx: Context) {
        let (session, revision) = (Arc::clone(&self.session), Arc::clone(&self.watchers.revision));
        let files = self.config.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(|c| c.data_dir.clone());
        let tracker = analytics::Tracker::new(Arc::clone(&self.analytics), files.map(|d| analytics::files::Files::in_dir(&d)));
        let _ = self.watchers.begin(|stop| {
            let levels = (Arc::clone(&session), ctx.clone(), Arc::clone(&revision), Arc::clone(&stop));
            tokio::spawn(async move { publish_levels(levels.0, levels.1, &levels.3, &levels.2).await });
            let perf = (Arc::clone(&session), Arc::clone(&self.config), ctx.clone(), Arc::clone(&stop), Arc::clone(&revision));
            tokio::spawn(perf_publish::publish(perf.0, perf.1, perf.2, perf.3, perf.4));
            tokio::spawn(async move { publish_changes(session, ctx, &stop, &revision, tracker).await })
        });
    }
}

/// Publishes the attributes each time they differ from the last published (or enumerated) ones.
/// Each look also goes to the usage statistics' `tracker`.
async fn publish_changes(session: Arc<Session>, ctx: Context, stop: &AtomicBool, revision: &AtomicU64, mut tracker: analytics::Tracker) {
    let mut last = session.status().attributes();
    while !stop.load(Ordering::Acquire) {
        let waited = blocking(&session, |s| {
            s.wait_change(WATCH_SLICE);
            s.checkpoint();
            s.reap_finished();
            Ok(())
        });
        if waited.await.is_err() {
            tracing::warn!("the wifedive attribute watcher stopped: its wait did not finish; attributes update only when queried");
            return;
        }
        let status = tracker.sample(&session, false);
        let now = status.attributes();
        if now != last && !stop.load(Ordering::Acquire) {
            ctx.publish_attributes(ROUTE_ID, next_revision(revision), now.attributes()).await;
            last = now;
        }
    }
    // The instance stops: a call still followed ends in its statistics too.
    tracker.sample(&session, true);
}

/// How often the microphone's level is looked at: about 30 times a second, for the droid's level bars.
const LEVEL_SLICE: Duration = Duration::from_millis(33);

/// The route's attributes with the microphone's level (`micLevel`, 0 to 1) in them.
fn with_level(status: &worker::CallStatus) -> Map<String, Value> {
    let mut attributes = status.attributes().attributes();
    attributes.insert("micLevel".into(), json!(status.mic_level()));
    attributes
}

/// Publishes the attributes with the microphone's level each time the level moves (it is in steps, so
/// that is not every look), until `stop`. The level is not a call attribute of the other watcher: it
/// would publish at the level's rate with the usage statistics' look each time.
async fn publish_levels(session: Arc<Session>, ctx: Context, stop: &AtomicBool, revision: &AtomicU64) {
    let mut last = 0.0_f32;
    while !stop.load(Ordering::Acquire) {
        tokio::time::sleep(LEVEL_SLICE).await;
        let status = session.status();
        let level = status.mic_level();
        if (level - last).abs() > f32::EPSILON && !stop.load(Ordering::Acquire) {
            ctx.publish_attributes(ROUTE_ID, next_revision(revision), with_level(&status)).await;
            last = level;
        }
    }
}

/// Runs `f` on the call library on a blocking thread (every call but `status` may block for
/// seconds). A panic, or a runtime that shut down first, is `OUTCOME_UNKNOWN`.
async fn blocking<T: Send + 'static>(
    session: &Arc<Session>,
    f: impl FnOnce(&Session) -> Result<T, RpcError> + Send + 'static,
) -> Result<T, RpcError> {
    let session = Arc::clone(session);
    tokio::task::spawn_blocking(move || f(&session)).await.unwrap_or_else(|_| Err(OUTCOME_UNKNOWN.to_rpc_error()))
}

/// `say`'s text, from `{"text": "..."}`.
fn record_flag(body: &Value) -> Result<bool, RpcError> {
    match body.get("record") {
        None => Ok(false),
        Some(v) => v.as_bool().ok_or_else(|| {
            RpcError::new(error_codes::INVALID_PARAMS, "record must be a boolean")
                .with_data("type", json!("INVALID_PARAMS"))
                .with_data("reason", json!("SETTING_TYPE"))
        }),
    }
}

fn say_text(body: &Value) -> Result<String, RpcError> {
    body.get("text").and_then(Value::as_str).map(str::to_owned).ok_or_else(|| TEXT_REQUIRED.to_rpc_error())
}

/// The integers of `body[key]`, when it is there: `None` when it is absent or null.
fn id_list<T>(body: &Value, key: &str, read: impl Fn(&Value) -> Option<T>) -> Result<Option<Vec<T>>, RpcError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            items.iter().map(&read).collect::<Option<Vec<T>>>().map(Some).ok_or_else(|| OWN_WINDOWS_INVALID.to_rpc_error())
        }
        Some(_) => Err(OWN_WINDOWS_INVALID.to_rpc_error()),
    }
}

/// `start-call {own_windows, own_processes}`: the droid's own windows (`HWND`s, as signed integers)
/// and processes, kept with the settings for this call and the next ones (a `say` that starts a
/// call uses the last ones), so the call never clicks or types into them. A list that is absent
/// leaves the last one as it is.
fn take_own_targets(config: &ConfigCell, body: &Value) -> Result<(), RpcError> {
    let windows = id_list(body, "own_windows", |v| v.as_i64().map(i64::cast_unsigned))?;
    let processes = id_list(body, "own_processes", |v| v.as_u64().and_then(|p| u32::try_from(p).ok()))?;
    if let Some(c) = config.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
        let changed = windows.is_some() || processes.is_some();
        if let Some(w) = windows {
            c.own_windows = w;
        }
        if let Some(p) = processes {
            c.own_processes = p;
        }
        // Kept for the next worker: a restart must not leave the droid unprotected.
        if let Some(dir) = c.data_dir.as_deref().filter(|_| changed)
            && own_file::OwnFile::in_dir(dir).write((&c.own_windows, &c.own_processes)).is_err()
        {
            tracing::warn!("skydive: the droid's window list could not be saved");
        }
    }
    Ok(())
}

/// What each message answers: the call's status as `get-status` reads it; `end-call` adds
/// `stopped`, whether a call was running, and `get-status` the instance's configured `settings`.
/// `get-tasks` answers with one page of saved tasks and note availability.
/// `record` answers `{recorded}`, whether statistics are being sent. `delete-data` lists what went.
async fn answer(plugin: &SkydivePlugin, name: &str, body: &Value) -> Result<Value, RpcError> {
    let (session, config, stats) = (&plugin.session, &plugin.config, &plugin.analytics);
    match name {
        "delete-data" => delete::handle(plugin, body, delete::Scope::All).await,
        "forget-history" => delete::handle(plugin, body, delete::Scope::History).await,
        "start-call" => {
            let launch = analytics::launch(body, Input::Voice)?;
            let record = record_flag(body)?;
            take_own_targets(config, body)?;
            #[cfg(windows)]
            let press = hotkey::confirmed_press(config, body);
            #[cfg(not(windows))]
            let press = None;
            stats.launching(launch);
            stats.refused(&launch, blocking(session, move |s| s.start_with_options(record, press).map(|c| c.to_json())).await)
        }
        "say" => {
            let text = say_text(body)?;
            let record = record_flag(body)?;
            let launch = analytics::launch(body, Input::Text)?;
            // A `say` may start the call, so it carries the droid's windows as `start-call` does.
            take_own_targets(config, body)?;
            stats.launching(launch);
            stats.refused(&launch, blocking(session, move |s| s.say_with_recording(text, record).map(|()| s.status().to_json())).await)
        }
        "record" => {
            stats.record(analytics::parse_record(body)?);
            Ok(json!({"recorded": stats.sending()}))
        }
        "end-call" => {
            blocking(session, |s| {
                let report = s.end();
                let mut v = s.status().to_json();
                v["stopped"] = json!(report.is_some());
                if let Some(recording) = report.as_ref().and_then(|r| r.recording.as_ref()) {
                    v["recording"] = recording.json();
                }
                Ok(v)
            })
            .await
        }
        "get-displays" => Ok(displays::answer(config.lock().unwrap_or_else(PoisonError::into_inner).as_ref())),
        "get-tasks" => tasks(plugin, body).await,
        _ => {
            let mut v = session.status_json();
            let config = config.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_default();
            #[cfg(windows)]
            hotkey::status(
                &mut v,
                config.hotkey.as_deref(),
                body,
                &mut plugin.hotkey_report.lock().unwrap_or_else(PoisonError::into_inner),
            );
            v["settings"] = config.settings_json();
            Ok(v)
        }
    }
}

/// `get-tasks`: a page of the saved tasks. A new snapshot from the menu counts as the feature's use;
/// a cursor's next page does not.
async fn tasks(plugin: &SkydivePlugin, body: &Value) -> Result<Value, RpcError> {
    if body.get("cursor").is_none() && body["menu"] == true {
        plugin.analytics.record(Event::Feature { name: Feature::TasksAndNotes });
    }
    let dir = plugin.config.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(|c| c.data_dir.clone());
    plugin.tasks.answer(dir, body).await
}

impl Plugin for SkydivePlugin {
    async fn validate_config(&self, config: &Value) -> Result<(), RpcError> {
        SkydiveConfig::from_value(config).map(|_| ())
    }

    async fn start(&self, ctx: Context, params: InstanceStartParams) -> Result<(), RpcError> {
        self.configure(&params)?;
        self.watch(ctx);
        Ok(())
    }

    async fn routes(&self) -> Result<RoutesEnumerateResult, RpcError> {
        Ok(RoutesEnumerateResult {
            revision: 1,
            routes: vec![WorkerRoute {
                native_id: ROUTE_ID.into(),
                display_name: "Wifedive".into(),
                interfaces: vec![InterfaceRef { name: namespace(), version: "1.0".into(), messages: None, configuration: None }],
                availability: Availability::Ready,
                attributes: self.status().attributes(),
                ontological_types: vec!["COMPUTER".into()],
                manufacturer: None,
                model: None,
                mac_addresses: Vec::new(),
            }],
        })
    }

    async fn dispatch(&self, params: DispatchParams) -> Result<DispatchResult, RpcError> {
        if params.local_route_id != ROUTE_ID {
            return Err(RpcError::new(error_codes::NOT_FOUND, format!("no route {:?}", params.local_route_id)));
        }
        let h = &params.message.header;
        if h.namespace != namespace() || !MESSAGES.contains(&h.name.as_str()) {
            return Err(RpcError::new(error_codes::UNSUPPORTED, format!("unsupported message {}/{}", h.namespace, h.name)));
        }
        let body = answer(self, &h.name, &params.message.body).await?;
        let status =
            Message { header: MessageHeader { namespace: h.namespace.clone(), name: "status".into(), version: h.version.clone() }, body };
        Ok(DispatchResult { outcome: Outcome::Completed, response: Some(status) })
    }

    async fn query_attributes(&self, _params: AttributesQueryParams) -> Result<Map<String, Value>, RpcError> {
        Ok(self.status().attributes())
    }

    /// Ends a running call (gracefully, as `end-call`), the attribute watcher, and usage
    /// statistics, with their request at exit.
    async fn stop(&self) {
        self.tasks.clear();
        let watcher = self.watchers.end();
        let _ = blocking(&self.session, |s| Ok(s.end())).await;
        // Its last look records the call's end before the request at exit.
        if let Some(watcher) = watcher {
            let _ = tokio::time::timeout(WATCH_SLICE * 2, watcher).await;
        }
        let stats = Arc::clone(&self.analytics);
        let _ = tokio::task::spawn_blocking(move || stats.finish()).await;
    }
}

#[cfg(test)]
mod tests;
