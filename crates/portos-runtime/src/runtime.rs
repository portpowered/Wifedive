use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant, SystemTime};

use portos_config::model::{LifecycleMode, PortosConfig, RestartPolicy};
use portos_config::{Action, ConfigIssues, DesiredInstance, DesiredState, Home, ObservedInstance, Plan, plan};
use portos_domain::protocol::{DispatchParams, HealthResult, HealthStatus, InstanceStartParams, Outcome};
use portos_domain::{Availability, Message, MessageRef, Route, WorkerRoute, local_route_id};
use portos_jsonrpc::{Limits, RpcError, error_codes};
use portos_plugin_host::{Worker, WorkerError, WorkerEvent, WorkerSpec};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, RwLock, broadcast, mpsc};

use crate::deps::RuntimeDeps;

/// Where a command came from. Policy differs by origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Local API: app, CLI, embedded host.
    Local,
    /// Local MCP clients (`portos mcp`).
    Mcp,
    /// Port OS Cloud through the device client.
    Cloud,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstanceStatus {
    Starting,
    Ready,
    Degraded,
    Backoff,
    Stopping,
    Stopped,
    Disabled,
    Manual,
    /// `on-demand`, not running: its routes are listed from the cache and a
    /// command starts it.
    Idle,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceInfo {
    pub id: String,
    pub plugin: String,
    pub version: String,
    pub status: InstanceStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation_id: Option<String>,
    pub routes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub revision: String,
    /// What the running worker said about itself (`plugin/describe`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_description: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepResult {
    #[serde(flatten)]
    pub action: Action,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReconcileReport {
    pub results: Vec<StepResult>,
}

impl ReconcileReport {
    #[must_use]
    pub fn all_ok(&self) -> bool {
        self.results.iter().all(|r| r.ok)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchReport {
    pub dispatch_id: String,
    pub route: Route,
    pub outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<Message>,
}

/// Where one command (`message/dispatch`) is, for `messages/status`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandStatus {
    pub dispatch_id: String,
    /// The route's local route ID.
    pub route: String,
    pub route_name: String,
    pub instance: String,
    /// The message's `header`: `namespace`, `name`, `version`.
    pub message: Value,
    /// `local`, `mcp` or `cloud`.
    pub origin: &'static str,
    /// `running`, `completed`, `accepted`, `failed` (retry-safe: it did not
    /// happen) or `outcomeUnknown` (it may have happened).
    pub state: &'static str,
    pub started_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
    /// The plugin's last `request/progress` for it: `{message?, fraction?}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<Value>,
}

/// Commands `messages/status` remembers, newest first.
pub const RECENT_COMMANDS: usize = 256;

pub(crate) fn now_rfc3339() -> String {
    portos_computer_use::encode::rfc3339(SystemTime::now())
}

/// Marks a command `outcomeUnknown` if its dispatch stops before it ends,
/// such as when the caller goes away mid-command.
struct CommandGuard<'a> {
    rt: &'a Runtime,
    dispatch_id: String,
    finished: bool,
}

impl Drop for CommandGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.rt.update_command(&self.dispatch_id, |c| {
                c.state = "outcomeUnknown";
                c.finished_at = Some(now_rfc3339());
                c.error = Some(RpcError::new(error_codes::OUTCOME_UNKNOWN, "the caller stopped waiting for the command"));
            });
        }
    }
}

/// Attribute values of a route of an instance shared with Port OS Cloud
/// (`[cloud] publish`), for the device client to send on (architecture
/// plan §8). Routes of instances that are not shared never appear here.
#[derive(Debug, Clone, PartialEq)]
pub struct SharedAttributes {
    pub route: String,
    /// The route's capability interfaces, as full namespaces.
    pub interfaces: Vec<String>,
    /// Changed values (an event) or all known values (a snapshot).
    pub attributes: Map<String, Value>,
    /// When the desktop got each of `attributes` from the plugin, as
    /// RFC 3339, by attribute name.
    pub sampled_at: BTreeMap<String, String>,
}

/// When the desktop got each attribute value of a route from its plugin,
/// by native route ID and then attribute name.
type ReadTimes = BTreeMap<String, BTreeMap<String, String>>;

/// Every attribute of `routes` as read at `at`.
fn read_now(routes: &[WorkerRoute], at: &str) -> ReadTimes {
    routes.iter().map(|r| (r.native_id.clone(), r.attributes.keys().map(|k| (k.clone(), at.to_owned())).collect())).collect()
}

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("invalid configuration:\n{0}")]
    Config(ConfigIssues),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

struct Record {
    desired: DesiredInstance,
    status: InstanceStatus,
    generation: Option<String>,
    worker: Option<Arc<Worker>>,
    routes: Vec<WorkerRoute>,
    /// When each attribute value in `routes` arrived.
    read_at: ReadTimes,
    last_error: Option<String>,
    exit_reason: Option<portos_plugin_host::WorkerExit>,
    restarts: u32,
    started_at: Option<Instant>,
    /// The status is `Degraded` because of a health check, not an exit.
    unhealthy: bool,
    /// Last command or query, for the idle stop of `on-demand` instances.
    last_used: Instant,
    /// Commands and queries in flight on the worker.
    active: u32,
}

/// The runtime: instance supervision, registry and dispatch.
pub struct Runtime {
    home: Home,
    deps: RuntimeDeps,
    installation_id: String,
    records: RwLock<BTreeMap<String, Record>>,
    last_desired: RwLock<Option<DesiredState>>,
    reconcile_lock: Mutex<()>,
    lanes: std::sync::Mutex<HashMap<String, Arc<Mutex<()>>>>,
    snapshot_lane: Arc<Mutex<()>>,
    mcp_sessions: std::sync::Mutex<Vec<mcp_desktop::Session>>,
    events_tx: mpsc::Sender<WorkerEvent>,
    shared_tx: broadcast::Sender<SharedAttributes>,
    /// Bumped when any instance's routes or sharing change.
    routes_rev: tokio::sync::watch::Sender<u64>,
    /// Local events (`events/subscribe`), each with the next `seq`.
    local_events: std::sync::Mutex<u64>,
    local_tx: broadcast::Sender<Value>,
    /// The last [`RECENT_COMMANDS`] commands, newest first.
    commands: std::sync::Mutex<VecDeque<CommandStatus>>,
    /// The instance statuses last sent as `instance` events.
    reported: Mutex<BTreeMap<String, (InstanceStatus, Option<String>)>>,
    shutting_down: AtomicBool,
    /// A daemon or app-server: set before it listens, so the first client
    /// already gets one (see [`Runtime::mark_serving`]).
    serving: AtomicBool,
    /// A daemon or app-server that is listening but has not finished
    /// starting its instances ([`Runtime::set_starting`]).
    starting: AtomicBool,
    /// Running `state/last-known-good/` because the configuration was
    /// invalid at start.
    known_good: AtomicBool,
    started: Instant,
    linker: crate::cloud::Linker,
    connection: crate::cloud::Connection,
    weak: Weak<Runtime>,
}

const MAX_BACKOFF: Duration = Duration::from_secs(30);
const HEALTHY_RESET: Duration = Duration::from_secs(60);
/// Restarts in a row, each after a worker that ran less than
/// [`HEALTHY_RESET`], before the runtime stops restarting it (the circuit
/// breaker of architecture plan §6). Applying the configuration again
/// starts it afresh.
const MAX_RESTARTS: u32 = 10;
/// Local events a slow subscriber may fall behind by before it is told it
/// missed some (a `gap`).
pub const LOCAL_EVENT_BUFFER: usize = 1024;
/// How often a running worker is asked for its health.
const HEALTH_INTERVAL: Duration = Duration::from_secs(30);
const DEFAULT_DISPATCH_TIMEOUT_MS: u64 = 30_000;
/// Messages that end what an earlier command to the same route is doing, so
/// they cannot wait behind it.
const STOPS: [(&str, &str); 2] = [("computer-use", "stop-actions"), ("computer-use", "end-session")];
const WIFEDIVE_TASKS: (&str, &str) = ("wifedive", "get-tasks");
/// Messages offered only to clients on this computer through the local API
/// (`portos devices control`, the tray): Port OS Desktop's own additions to
/// a canonical interface. Port OS Cloud never sends them, and MCP clients
/// bring the droid forward with `start-session` instead.
const LOCAL_ONLY_MESSAGES: &[(&str, &str)] = &[
    ("assistant-session", "show-avatar"),
    ("assistant-session", "close-avatar"),
    ("assistant-session", "list-voices"),
    ("assistant-session", "usage"),
    ("assistant-session", "sign-in"),
    WIFEDIVE_TASKS,
    ("wifedive", "delete-data"),
    ("wifedive", "forget-history"),
];
/// How long an `on-demand` instance runs without a command, unless its
/// `lifecycle.idle_timeout_seconds` says otherwise.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(portos_config::model::DEFAULT_IDLE_TIMEOUT_SECONDS);

/// The revision of every configured instance.
fn revisions(desired: &DesiredState) -> BTreeMap<String, String> {
    desired.instances.iter().map(|(id, i)| (id.clone(), i.revision.clone())).collect()
}

/// Runs `f` on the blocking pool. Loading the configuration reads and
/// hashes every file of a bundled plugin, which takes seconds on a busy
/// machine. On an async thread that holds up every request the runtime
/// serves, `initialize` included, however many threads are idle: the
/// watcher is woken by a timer on the thread that polls for I/O, and while
/// that thread blocks the idle ones sleep and nothing reads the socket.
pub(crate) async fn off_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(f).await {
        Ok(v) => v,
        Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
        // Cancelled: only when the tokio runtime shuts down before the task
        // started, and the caller goes with it.
        Err(_) => std::future::pending().await,
    }
}

impl Runtime {
    /// Opens the runtime for a home. Does not start any instance; call
    /// [`Runtime::reconcile`]. The caller must hold the [`crate::HomeLock`].
    pub fn open(home: Home, deps: RuntimeDeps) -> Result<Arc<Runtime>, RuntimeError> {
        std::fs::create_dir_all(home.state_dir())?;
        let installation_id = installation_id(&home)?;
        let (events_tx, events_rx) = mpsc::channel(256);
        let rt = Arc::new_cyclic(|weak| Runtime {
            home,
            deps,
            installation_id,
            records: RwLock::new(BTreeMap::new()),
            last_desired: RwLock::new(None),
            reconcile_lock: Mutex::new(()),
            lanes: std::sync::Mutex::new(HashMap::new()),
            snapshot_lane: Arc::default(),
            mcp_sessions: std::sync::Mutex::default(),
            events_tx,
            shared_tx: broadcast::channel(256).0,
            routes_rev: tokio::sync::watch::channel(0).0,
            local_events: std::sync::Mutex::new(0),
            local_tx: broadcast::channel(LOCAL_EVENT_BUFFER).0,
            commands: std::sync::Mutex::new(VecDeque::new()),
            reported: Mutex::new(BTreeMap::new()),
            shutting_down: AtomicBool::new(false),
            serving: AtomicBool::new(false),
            starting: AtomicBool::new(false),
            known_good: AtomicBool::new(false),
            started: Instant::now(),
            linker: crate::cloud::Linker::default(),
            connection: crate::cloud::Connection::default(),
            weak: weak.clone(),
        });
        tokio::spawn(event_loop(Arc::downgrade(&rt), events_rx));
        tokio::spawn(health_loop(Arc::downgrade(&rt)));
        Ok(rt)
    }

    #[must_use]
    pub fn home(&self) -> &Home {
        &self.home
    }

    /// The media store, when workers are offered one.
    #[must_use]
    pub fn media(&self) -> Option<&Arc<portos_media::MediaStore>> {
        self.deps.media.as_ref()
    }

    /// The link a local client started with `cloud/link`.
    #[must_use]
    pub fn linker(&self) -> &crate::cloud::Linker {
        &self.linker
    }

    /// The device gateway connection a long-running runtime holds.
    #[must_use]
    pub fn connection(&self) -> &crate::cloud::Connection {
        &self.connection
    }

    /// Holds the Port OS Cloud connection while linked and enabled. Only
    /// long-running modes call this (architecture plan §11a).
    pub async fn hold_cloud_connection(self: &Arc<Self>) {
        self.mark_serving();
        self.connection.hold(self).await;
    }

    /// Marks this runtime as a daemon or app-server. They call it before
    /// they listen: clients can connect while instances start and before
    /// the cloud connection is held, and must already get a runtime that
    /// applies `instances enable|disable` and restarts instances.
    pub fn mark_serving(&self) {
        self.serving.store(true, Ordering::SeqCst);
    }

    /// Whether a daemon or app-server is still starting its instances. They
    /// set it before they listen and clear it once the first apply (or the
    /// last known good configuration) has run, so `daemon/status` tells a
    /// starting runtime from a ready one: before the first apply it has no
    /// instances, all of them "ready".
    pub fn set_starting(&self, starting: bool) {
        self.starting.store(starting, Ordering::SeqCst);
    }

    /// Whether this runtime keeps instances running for its clients: a
    /// daemon or app-server, not a one-shot command.
    #[must_use]
    pub fn is_serving(&self) -> bool {
        self.serving.load(Ordering::SeqCst)
    }

    /// Brings the cloud connection in line with the link and the
    /// configuration; nothing unless [`hold_cloud_connection`](Self::hold_cloud_connection) was called.
    pub async fn sync_cloud_connection(&self) {
        if let Some(rt) = self.weak.upgrade() {
            self.connection.sync(&rt).await;
        }
    }

    #[must_use]
    pub fn installation_id(&self) -> &str {
        &self.installation_id
    }

    /// Summary for `daemon/status` and `portos status`.
    pub async fn status(&self) -> Value {
        let instances = self.instances().await;
        let ready = instances.iter().filter(|i| i.status == InstanceStatus::Ready).count();
        let config = self.config().await;
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "installationId": self.installation_id,
            "home": self.home.root().display().to_string(),
            "name": config.as_ref().map(|c| c.daemon.name.clone()),
            "uptimeSeconds": self.started.elapsed().as_secs(),
            "starting": self.starting.load(Ordering::SeqCst),
            "instances": {"configured": instances.len(), "ready": ready},
            "lastKnownGood": self.running_last_known_good(),
            "lastApply": self.last_apply(),
            "routes": self.routes().await.len(),
            "cloud": {
                "enabled": config.as_ref().is_some_and(|c| c.device_client.enabled),
                "linked": portos_cloud::stored_status(&self.home).is_ok_and(|s| s["linked"] == true),
            },
        })
    }
}

/// The wait before restart number `restarts` (from 1): doubling from 1 s
/// up to [`MAX_BACKOFF`], then a random point in its upper half (`jitter`
/// out of `u16::MAX`), so instances that crash together do not restart in
/// step.
fn restart_delay(restarts: u32, jitter: u16) -> Duration {
    let exp = restarts.saturating_sub(1).min(5);
    let ceiling = Duration::from_secs(1u64 << exp).min(MAX_BACKOFF);
    let half = ceiling / 2;
    half + half.mul_f64(f64::from(jitter) / f64::from(u16::MAX))
}

impl Record {
    fn idle(desired: DesiredInstance, routes: Vec<WorkerRoute>) -> Record {
        Record {
            desired,
            status: InstanceStatus::Idle,
            generation: None,
            worker: None,
            routes,
            // Saved routes from an earlier run: not shared until a worker
            // enumerates them again.
            read_at: ReadTimes::new(),
            last_error: None,
            exit_reason: None,
            restarts: 0,
            started_at: None,
            unhealthy: false,
            last_used: Instant::now(),
            active: 0,
        }
    }
}

fn idle_timeout(inst: &DesiredInstance) -> Duration {
    inst.spec.lifecycle.idle_timeout_seconds.map_or(IDLE_TIMEOUT, Duration::from_secs)
}

fn on_demand(inst: &DesiredInstance) -> bool {
    inst.spec.instance.enabled && inst.spec.lifecycle.mode == LifecycleMode::OnDemand
}

fn info(
    inst: &DesiredInstance,
    status: InstanceStatus,
    generation_id: Option<String>,
    routes: usize,
    last_error: Option<String>,
) -> InstanceInfo {
    InstanceInfo {
        id: inst.id().to_owned(),
        plugin: inst.spec.instance.plugin.clone(),
        version: inst.spec.instance.version.clone(),
        status,
        generation_id,
        routes,
        last_error,
        revision: inst.revision.clone(),
        plugin_description: None,
    }
}

/// Drops routes whose native IDs cannot form stable local route IDs.
fn valid_routes(instance: &str, routes: Vec<WorkerRoute>) -> Vec<WorkerRoute> {
    let mut seen = BTreeSet::new();
    routes
        .into_iter()
        .filter(|r| {
            let ok = !r.native_id.is_empty()
                && r.native_id.len() <= 128
                && !r.native_id.chars().any(|c| c == ':' || c == '/' || c.is_control())
                && seen.insert(r.native_id.clone());
            if !ok {
                tracing::warn!(%instance, native_id = %r.native_id, "ignoring route with invalid or duplicate native id");
            }
            ok
        })
        .collect()
}

/// The most hardware addresses one route keeps.
const MAX_MAC_ADDRESSES: usize = 8;

/// A route's MAC addresses as the registry keeps them: normalized, in the
/// plugin's order, each once, at most [`MAX_MAC_ADDRESSES`]. Ones that name
/// no hardware (all zeros, group or locally administered) are dropped, so
/// Port OS Cloud never refuses a declaration for them.
fn mac_addresses(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for mac in raw.iter().filter_map(|m| portos_domain::normalize_mac(m)) {
        if !out.contains(&mac) && out.len() < MAX_MAC_ADDRESSES {
            out.push(mac);
        }
    }
    out
}

/// Reads the installation ID without creating it: `None` when the home has
/// none yet. A corrupt file is an error (test plan F29), never replaced:
/// a new identity would silently change every route ID and, once linked,
/// the cloud identity.
pub fn read_installation_id(home: &Home) -> std::io::Result<Option<String>> {
    let path = home.installation_file();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(std::io::Error::new(e.kind(), format!("cannot read {}: {e}", path.display()))),
    };
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v.get("installationId").and_then(Value::as_str).map(str::to_owned))
        .filter(|id| !id.trim().is_empty())
        .map(Some)
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "the installation identity in {} is corrupt; restore it from a backup, or delete it to create a new identity (every route ID changes)",
                    path.display()
                ),
            )
        })
}

fn installation_id(home: &Home) -> std::io::Result<String> {
    if let Some(id) = read_installation_id(home)? {
        return Ok(id);
    }
    let path = home.installation_file();
    let id = uuid::Uuid::new_v4().to_string();
    portos_config::atomic_write(&path, json!({ "installationId": id }).to_string().as_bytes())?;
    Ok(id)
}

fn lock_seq(m: &std::sync::Mutex<u64>) -> std::sync::MutexGuard<'_, u64> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

async fn event_loop(weak: Weak<Runtime>, mut rx: mpsc::Receiver<WorkerEvent>) {
    while let Some(event) = rx.recv().await {
        let Some(rt) = weak.upgrade() else { break };
        rt.on_event(event).await;
        rt.publish_status_changes().await;
    }
}

async fn health_loop(weak: Weak<Runtime>) {
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + HEALTH_INTERVAL, HEALTH_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let Some(rt) = weak.upgrade() else { break };
        if rt.shutting_down.load(Ordering::SeqCst) {
            break;
        }
        rt.check_health().await;
        rt.stop_idle(None).await;
        rt.publish_status_changes().await;
    }
}

mod dispatch;
mod events;
mod health;
mod mcp_desktop;
mod reconcile;
mod registry;
mod startup;
mod wifedive_logs;

#[cfg(test)]
mod tests;
