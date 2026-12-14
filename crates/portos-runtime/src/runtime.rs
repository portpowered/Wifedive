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
/// Messages offered only to clients on this computer through the local API
/// (`portos devices control`, the tray): Port OS Desktop's own additions to
/// a canonical interface. Port OS Cloud never sends them, and MCP clients
/// bring the droid forward with `start-session` instead.
const LOCAL_ONLY_MESSAGES: &[(&str, &str)] =
    &[("assistant-session", "show-avatar"), ("assistant-session", "close-avatar"), ("assistant-session", "list-voices")];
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

/// How to start `desired`'s worker, with `data_dir` its data directory.
fn worker_spec(desired: &DesiredInstance, data_dir: std::path::PathBuf) -> WorkerSpec {
    let manifest = &desired.plugin.manifest;
    WorkerSpec {
        instance_id: desired.id().to_owned(),
        plugin_id: manifest.plugin.id.clone(),
        program: desired.launch.program.clone(),
        args: desired.launch.args.clone(),
        env: desired.launch.env.clone(),
        data_dir,
        limits: Limits {
            max_outgoing_inflight: usize::try_from(manifest.execution.max_concurrent_requests.max(1)).unwrap_or(8),
            cancel_method: Some(portos_domain::protocol::methods::REQUEST_CANCEL),
            ..Limits::default()
        },
        startup_timeout: Duration::from_millis(manifest.execution.startup_timeout_ms),
        shutdown_timeout: Duration::from_millis(manifest.execution.shutdown_timeout_ms),
        allowed_secrets: manifest.permissions.secrets.clone(),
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

    /// Stops an instance's worker, if it runs, and starts a new generation
    /// from the applied configuration, as `instances restart` does. It also
    /// starts an instance that is stopped, `manual`, `degraded` or past its
    /// restart limit, but not a disabled one.
    pub async fn restart_instance(&self, id: &str) -> Result<(), RpcError> {
        let _serial = self.reconcile_lock.lock().await;
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(RpcError::new(error_codes::UNAVAILABLE, "the runtime is stopping"));
        }
        let desired = self.last_desired.read().await.as_ref().and_then(|d| d.instances.get(id).cloned());
        let Some(desired) = desired else {
            return Err(RpcError::new(error_codes::NOT_FOUND, format!("no instance {id:?} in the applied configuration")));
        };
        if !desired.spec.instance.enabled {
            let message = format!("instance {id} is disabled; enable it with `portos instances enable {id}`");
            return Err(RpcError::new(error_codes::CONFLICT, message).with_data("reason", json!("INSTANCE_DISABLED")));
        }
        self.stop_instance(id, false).await;
        self.start_instance(desired, true)
            .await
            .map_err(|e| RpcError::new(error_codes::UNAVAILABLE, format!("instance {id} did not start: {e}")))
    }

    /// Brings the cloud connection in line with the link and the
    /// configuration; nothing unless [`hold_cloud_connection`](Self::hold_cloud_connection) was called.
    pub async fn sync_cloud_connection(&self) {
        if let Some(rt) = self.weak.upgrade() {
            self.connection.sync(&rt).await;
        }
    }

    /// Attribute changes of shared routes from now on. A receiver that lags
    /// behind should take a fresh [`shared_snapshot`](Self::shared_snapshot).
    #[must_use]
    pub fn subscribe_events(&self) -> (broadcast::Receiver<Value>, u64) {
        let seq = lock_seq(&self.local_events);
        (self.local_tx.subscribe(), *seq)
    }

    /// Sends a local event with the next sequence number. No subscriber is
    /// not an error.
    fn emit(&self, mut event: Value) {
        let mut seq = lock_seq(&self.local_events);
        *seq += 1;
        event["seq"] = json!(*seq);
        let _ = self.local_tx.send(event);
    }

    /// Sends an `instance` event for every instance whose status or last
    /// error changed since the last call, and `removed` for one that is no
    /// longer configured. Called after each start and stop, each worker
    /// event and each health tick, so no change goes unreported for longer
    /// than one tick.
    async fn publish_status_changes(&self) {
        let mut reported = self.reported.lock().await;
        let now: BTreeMap<String, (InstanceStatus, Option<String>)> =
            self.records.read().await.iter().map(|(id, r)| (id.clone(), (r.status, r.last_error.clone()))).collect();
        for (id, (status, error)) in &now {
            if reported.get(id) != Some(&(*status, error.clone())) {
                let mut event = json!({"type": "instance", "instance": id, "status": status});
                if let Some(e) = error {
                    event["lastError"] = json!(e);
                }
                self.emit(event);
            }
        }
        for id in reported.keys().filter(|id| !now.contains_key(*id)) {
            self.emit(json!({"type": "instance", "instance": id, "status": "removed"}));
        }
        *reported = now;
    }

    pub fn subscribe_shared(&self) -> broadcast::Receiver<SharedAttributes> {
        self.shared_tx.subscribe()
    }

    /// Changes whenever routes or their sharing may have changed: a worker
    /// started or re-enumerated, or an instance's `[cloud] publish` changed.
    pub fn subscribe_routes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.routes_rev.subscribe()
    }

    fn routes_changed(&self) {
        self.routes_rev.send_modify(|r| *r += 1);
    }

    /// The last known attributes of every available route of every shared
    /// instance.
    pub async fn shared_snapshot(&self) -> Vec<SharedAttributes> {
        let records = self.records.read().await;
        let mut out = Vec::new();
        for (id, r) in records.iter().filter(|(_, r)| r.desired.spec.cloud.publish && r.worker.as_ref().is_some_and(|w| w.is_alive())) {
            for wr in r.routes.iter().filter(|wr| wr.availability != Availability::Unavailable && !wr.attributes.is_empty()) {
                out.push(SharedAttributes {
                    route: local_route_id(&self.installation_id, id, &wr.native_id),
                    interfaces: wr.interfaces.iter().map(|i| i.name.clone()).collect(),
                    attributes: wr.attributes.clone(),
                    sampled_at: r.read_at.get(&wr.native_id).cloned().unwrap_or_default(),
                });
            }
        }
        out
    }

    #[must_use]
    pub fn installation_id(&self) -> &str {
        &self.installation_id
    }

    /// Validates the current configuration without changing anything.
    pub async fn validate(&self) -> Result<DesiredState, ConfigIssues> {
        let (load, home) = (self.deps.load.clone(), self.home.clone());
        off_thread(move || load(&home)).await
    }

    /// Computes what a reconcile would do, without applying it.
    pub async fn plan(&self) -> Result<Plan, ConfigIssues> {
        let desired = self.validate().await?;
        Ok(plan(&desired, &self.observed().await, None))
    }

    /// The configuration this runtime applied last (`config/get`):
    /// `portos.toml` as `config` and each instance file as it was read,
    /// with its file and revision. Both are `null` and `[]` before any was
    /// applied; `lastKnownGood` says it is the copy from
    /// [`reconcile_last_known_good`](Self::reconcile_last_known_good).
    pub async fn applied_config(&self) -> Value {
        let desired = self.last_desired.read().await;
        let instances: Vec<Value> = desired
            .iter()
            .flat_map(|d| d.instances.values())
            .map(|i| {
                let mut v = json!(i.spec);
                v["file"] = json!(i.file.display().to_string());
                v["revision"] = json!(i.revision);
                v
            })
            .collect();
        json!({
            "config": desired.as_ref().map(|d| &d.config),
            "instances": instances,
            "lastKnownGood": self.running_last_known_good(),
        })
    }

    /// The last successfully loaded `portos.toml`.
    pub async fn config(&self) -> Option<PortosConfig> {
        self.last_desired.read().await.as_ref().map(|d| d.config.clone())
    }

    /// `[device_client]` as this runtime applies it: from the accepted
    /// configuration, so a bad edit to `portos.toml` changes nothing, or
    /// read from the file when none was accepted yet (a one-shot `cloud
    /// link` or `unlink`).
    pub async fn device_client(&self) -> Result<portos_config::model::DeviceClientSection, RpcError> {
        if let Some(config) = self.config().await {
            return Ok(config.device_client);
        }
        portos_config::load_config(&self.home)
            .map(|c| c.device_client)
            .map_err(|e| RpcError::new(error_codes::INVALID_CONFIG, format!("portos.toml: {e}")))
    }

    /// Loads configuration and converges running instances onto it.
    /// Serialized: concurrent calls run one after another. An invalid
    /// configuration changes nothing and keeps the last accepted state.
    ///
    /// `only` limits which instances may be started (one-shot runs).
    pub async fn reconcile(&self, only: Option<&BTreeSet<String>>) -> Result<ReconcileReport, ConfigIssues> {
        let serial = self.reconcile_lock.lock().await;
        let (load, home, keep) = (self.deps.load.clone(), self.home.clone(), only.is_none());
        let desired = off_thread(move || {
            let desired = load(&home)?;
            if keep {
                match portos_config::save_last_known_good(&home, &desired) {
                    Ok(true) => {}
                    Ok(false) => tracing::debug!("the configuration changed while it was applied; the last known good copy is kept"),
                    Err(e) => tracing::warn!(error = %e, "cannot keep a copy of the accepted configuration"),
                }
            }
            Ok(desired)
        })
        .await?;
        self.known_good.store(false, Ordering::SeqCst);
        let revisions = revisions(&desired);
        let report = self.apply(desired, only).await;
        if only.is_none() {
            self.save_last_apply(revisions, &report);
        }
        // `[device_client]` may have changed. Outside the lock: stopping the
        // connection waits for its remote commands, which may need it.
        drop(serial);
        self.sync_cloud_connection().await;
        Ok(report)
    }

    /// Starts from the last configuration accepted on this home
    /// (`state/last-known-good/`), for a daemon or app-server whose
    /// configuration is invalid when it starts. Nothing is shared from it:
    /// the device client, every instance's `[cloud] publish`, remote
    /// desktop control and desktop control for MCP clients are off, so a
    /// permission the bad edit may have been taking away is never given
    /// back. `None` when the home has no copy.
    pub async fn reconcile_last_known_good(&self) -> Option<Result<ReconcileReport, ConfigIssues>> {
        let serial = self.reconcile_lock.lock().await;
        let home = self.home.clone();
        let mut desired = match off_thread(move || portos_config::load_last_known_good(&home)).await? {
            Ok(desired) => desired,
            Err(issues) => return Some(Err(issues)),
        };
        desired.config.device_client.enabled = false;
        desired.config.desktop.remote_control = false;
        desired.config.mcp.allow_computer_use = false;
        for inst in desired.instances.values_mut() {
            inst.spec.cloud.publish = false;
        }
        self.known_good.store(true, Ordering::SeqCst);
        let revisions = revisions(&desired);
        let report = self.apply(desired, None).await;
        self.save_last_apply(revisions, &report);
        drop(serial);
        Some(Ok(report))
    }

    /// Whether the runtime runs the last known good configuration.
    #[must_use]
    pub fn running_last_known_good(&self) -> bool {
        self.known_good.load(Ordering::SeqCst)
    }

    /// Converges running instances onto `desired`. The caller holds the
    /// reconcile lock.
    async fn apply(&self, desired: DesiredState, only: Option<&BTreeSet<String>>) -> ReconcileReport {
        let the_plan = plan(&desired, &self.observed().await, only);
        // Stops first, one at a time; then the starts, replacements and
        // keeps, each of a different instance, all at once: a plugin that
        // looks for devices as it starts (AirPlay, Cast, IPP, Roku, Sonos)
        // takes 3 to 4 seconds, and one after another they held the daemon's
        // start, and the tray's, for some 20 seconds.
        let (stops, others): (Vec<Action>, Vec<Action>) = the_plan.actions.into_iter().partition(|a| matches!(a, Action::Stop { .. }));
        let mut results = Vec::new();
        for action in stops {
            results.push(self.step(&desired, action).await);
        }
        results.extend(futures_util::future::join_all(others.into_iter().map(|action| self.step(&desired, action))).await);
        // An `on-demand` instance that is not running is listed from its
        // route cache, or, with none for this revision, started once to
        // learn its routes and stopped again when idle.
        let observed = self.observed().await;
        for (id, inst) in desired.instances.iter().filter(|(_, i)| on_demand(i)) {
            if observed.get(id).is_some_and(|o| o.running) {
                continue;
            }
            if let Some(routes) = self.cached_routes(id, &inst.revision) {
                self.records.write().await.insert(id.clone(), Record::idle(inst.clone(), routes));
            } else if only.is_none_or(|set| set.contains(id)) {
                let outcome = self.start_instance(inst.clone(), true).await;
                results.push(StepResult { action: Action::Start { instance: id.clone() }, ok: outcome.is_ok(), error: outcome.err() });
            }
        }
        // Forget stopped instances whose configuration was removed, and idle
        // ones that are no longer `on-demand` as they were.
        self.records.write().await.retain(|id, r| {
            r.worker.is_some()
                || desired
                    .instances
                    .get(id)
                    .is_some_and(|d| r.status != InstanceStatus::Idle || (on_demand(d) && d.revision == r.desired.revision))
        });
        *self.last_desired.write().await = Some(desired);
        ReconcileReport { results }
    }

    /// One action of a reconcile.
    async fn step(&self, desired: &DesiredState, action: Action) -> StepResult {
        let outcome = match &action {
            Action::Start { instance } => self.start_instance(desired.instances[instance].clone(), true).await,
            Action::Replace { instance } => {
                self.stop_instance(instance, false).await;
                self.start_instance(desired.instances[instance].clone(), true).await
            }
            Action::Stop { instance, .. } => {
                let removed = !desired.instances.contains_key(instance);
                self.stop_instance(instance, removed).await;
                // A removed instance's media goes with it.
                if removed && let Some(media) = &self.deps.media {
                    media.forget_instance(instance);
                }
                if removed {
                    let _ = std::fs::remove_file(self.route_cache(instance));
                }
                Ok(())
            }
            Action::Keep { instance } => {
                self.keep(&desired.instances[instance]).await;
                Ok(())
            }
        };
        StepResult { action, ok: outcome.is_ok(), error: outcome.err() }
    }

    async fn observed(&self) -> BTreeMap<String, ObservedInstance> {
        self.records
            .read()
            .await
            .iter()
            .map(|(id, r)| {
                let running =
                    r.worker.is_some() || matches!(r.status, InstanceStatus::Starting | InstanceStatus::Backoff | InstanceStatus::Ready);
                (id.clone(), ObservedInstance { revision: r.desired.revision.clone(), running })
            })
            .collect()
    }

    fn host_services(&self) -> portos_plugin_host::HostServices {
        let mut services = self.deps.host_services();
        services.events = Some(Arc::new(crate::cloud::RuntimeEvents(self.weak.clone())));
        services
    }

    /// Queues an important event of one route for Port OS Cloud
    /// (`message/publish`). It is accepted only for a route of a shared
    /// instance, and only while this runtime holds the cloud connection;
    /// once this returns, the event is stored and survives a restart.
    pub async fn publish_event(&self, instance_id: &str, native_id: &str, name: String, body: Value) -> Result<(), RpcError> {
        let route = {
            let records = self.records.read().await;
            let r = records.get(instance_id).ok_or_else(|| RpcError::new(error_codes::NOT_FOUND, "instance not running"))?;
            if !r.desired.spec.cloud.publish {
                return Err(RpcError::new(
                    error_codes::DENIED,
                    format!("instance {instance_id} is not shared with Port OS Cloud; the event was not kept"),
                )
                .with_data("reason", json!("NOT_SHARED")));
            }
            if !r.routes.iter().any(|wr| wr.native_id == native_id) {
                return Err(RpcError::new(error_codes::NOT_FOUND, format!("instance {instance_id} has no route {native_id:?}")));
            }
            local_route_id(&self.installation_id, instance_id, native_id)
        };
        self.connection.publish(portos_cloud::Event::Important { route, name, body }).await
    }

    /// Takes the settings a running instance's revision does not cover
    /// (`[cloud]`), so a change to them applies to the next command without
    /// replacing the worker. A newly shared instance's current attributes go
    /// to the cloud connection at once.
    async fn keep(&self, desired: &DesiredInstance) {
        let id = desired.id();
        let mut records = self.records.write().await;
        let Some(r) = records.get_mut(id) else { return };
        let newly_shared = desired.spec.cloud.publish && !r.desired.spec.cloud.publish;
        if desired.spec.cloud.publish != r.desired.spec.cloud.publish {
            self.routes_changed();
        }
        r.desired = desired.clone();
        if newly_shared && r.worker.as_ref().is_some_and(|w| w.is_alive()) {
            for wr in r.routes.iter().filter(|wr| !wr.attributes.is_empty()) {
                let _ = self.shared_tx.send(SharedAttributes {
                    route: local_route_id(&self.installation_id, id, &wr.native_id),
                    interfaces: wr.interfaces.iter().map(|i| i.name.clone()).collect(),
                    attributes: wr.attributes.clone(),
                    sampled_at: r.read_at.get(&wr.native_id).cloned().unwrap_or_default(),
                });
            }
        }
    }

    /// Starts a new generation. `fresh` (a start from the configuration,
    /// not a restart after a crash) also resets the restart count.
    async fn start_instance(&self, desired: DesiredInstance, fresh: bool) -> Result<(), String> {
        let started = self.start_generation(desired, fresh).await;
        self.publish_status_changes().await;
        started
    }

    async fn start_generation(&self, desired: DesiredInstance, fresh: bool) -> Result<(), String> {
        let id = desired.id().to_owned();
        let generation = self.deps.ids.next("gen");
        {
            let mut records = self.records.write().await;
            let restarts = if fresh { 0 } else { records.get(&id).map_or(0, |r| r.restarts) };
            records.insert(
                id.clone(),
                Record {
                    desired: desired.clone(),
                    status: InstanceStatus::Starting,
                    generation: Some(generation.clone()),
                    worker: None,
                    routes: Vec::new(),
                    read_at: ReadTimes::new(),
                    last_error: None,
                    restarts,
                    started_at: None,
                    unhealthy: false,
                    last_used: Instant::now(),
                    active: 0,
                },
            );
        }
        let data_dir = self.home.instance_data_dir(&id);
        let spec = worker_spec(&desired, data_dir.clone());
        // Off the async threads: checking a bundled release hashes all its
        // files again, and starting a process can stall while a new
        // executable is scanned.
        let prepared = {
            let (plugin, home, dir) = (desired.plugin.clone(), self.home.clone(), data_dir.clone());
            let (spawner, spec) = (self.deps.spawner.clone(), spec.clone());
            off_thread(move || {
                plugin.reverify(&portos_config::Trust::of_home(&home))?;
                std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create data directory {}: {e}", dir.display()))?;
                Ok::<_, String>(spawner.spawn(&spec))
            })
            .await
        };
        let spawned = match prepared {
            Ok(spawned) => spawned,
            Err(message) => {
                if let Some(r) = self.records.write().await.get_mut(&id) {
                    r.status = InstanceStatus::Degraded;
                    r.last_error = Some(message.clone());
                }
                return Err(message);
            }
        };
        let start = InstanceStartParams {
            instance_id: id.clone(),
            config_revision: desired.revision.clone(),
            data_directory: data_dir.display().to_string(),
            config: desired.config.clone(),
        };
        let started = match spawned {
            Ok(io) => Worker::attach(io, spec, generation.clone(), start, self.events_tx.clone(), self.host_services()).await,
            Err(e) => Err(WorkerError::Spawn(e)),
        };
        let mut records = self.records.write().await;
        let Some(record) = records.get_mut(&id).filter(|r| r.generation.as_deref() == Some(generation.as_str())) else {
            // Superseded while starting (stopped or replaced): discard.
            drop(records);
            if let Ok((worker, _)) = started {
                worker.stop().await;
            }
            return Err("superseded while starting".to_owned());
        };
        match started {
            Ok((worker, inventory)) => {
                record.routes = valid_routes(&id, inventory.routes);
                record.read_at = read_now(&record.routes, &now_rfc3339());
                self.routes_changed();
                record.worker = Some(Arc::new(worker));
                record.status = InstanceStatus::Ready;
                record.started_at = Some(Instant::now());
                record.last_used = Instant::now();
                tracing::info!(instance = %id, %generation, routes = record.routes.len(), "instance ready");
                if on_demand(&record.desired) {
                    self.save_routes(&id, &record.desired.revision, &record.routes);
                }
                Ok(())
            }
            Err(e) => {
                let message = e.to_string();
                tracing::warn!(instance = %id, error = %message, "instance failed to start");
                record.status = InstanceStatus::Degraded;
                record.last_error = Some(message.clone());
                Err(message)
            }
        }
    }

    async fn stop_instance(&self, id: &str, remove: bool) {
        self.stop_generation(id, remove).await;
        self.publish_status_changes().await;
    }

    async fn stop_generation(&self, id: &str, remove: bool) {
        let worker = {
            let mut records = self.records.write().await;
            let Some(record) = records.get_mut(id) else { return };
            record.status = InstanceStatus::Stopping;
            record.worker.take()
        };
        if let Some(worker) = worker {
            worker.stop().await;
        }
        let mut records = self.records.write().await;
        if remove {
            records.remove(id);
        } else if let Some(record) = records.get_mut(id) {
            record.status = InstanceStatus::Stopped;
            record.generation = None;
            record.routes.clear();
            record.restarts = 0;
        }
    }

    /// Stops every worker. Explicit shutdown wins over restart/backoff.
    pub async fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.linker.cancel().await;
        self.connection.stop().await;
        let _serial = self.reconcile_lock.lock().await;
        let ids: Vec<String> = self.records.read().await.keys().cloned().collect();
        let mut tasks = Vec::new();
        for id in ids {
            if let Some(rt) = self.weak.upgrade() {
                tasks.push(tokio::spawn(async move { rt.stop_instance(&id, false).await }));
            }
        }
        for t in tasks {
            let _ = t.await;
        }
    }

    /// Configured and running instances.
    pub async fn instances(&self) -> Vec<InstanceInfo> {
        let records = self.records.read().await;
        let desired = self.last_desired.read().await;
        let mut out: BTreeMap<String, InstanceInfo> = BTreeMap::new();
        if let Some(d) = desired.as_ref() {
            for (id, inst) in &d.instances {
                let status = if !inst.spec.instance.enabled {
                    InstanceStatus::Disabled
                } else if inst.spec.lifecycle.mode == LifecycleMode::Manual {
                    InstanceStatus::Manual
                } else {
                    InstanceStatus::Stopped
                };
                out.insert(id.clone(), info(inst, status, None, 0, None));
            }
        }
        for (id, r) in records.iter() {
            let mut i = info(&r.desired, r.status, r.generation.clone(), r.routes.len(), r.last_error.clone());
            i.plugin_description = r.worker.as_ref().and_then(|w| w.description().cloned());
            out.insert(id.clone(), i);
        }
        out.into_values().collect()
    }

    /// All routes of running instances, as the local registry exposes them.
    pub async fn routes(&self) -> Vec<Route> {
        let records = self.records.read().await;
        let mut out = Vec::new();
        for (id, r) in records.iter() {
            let alive = r.worker.as_ref().is_some_and(|w| w.is_alive());
            for wr in &r.routes {
                out.push(Route {
                    local_route_id: local_route_id(&self.installation_id, id, &wr.native_id),
                    instance_id: id.clone(),
                    plugin_id: r.desired.spec.instance.plugin.clone(),
                    native_id: wr.native_id.clone(),
                    display_name: wr.display_name.clone(),
                    interfaces: wr.interfaces.clone(),
                    availability: if alive || r.status == InstanceStatus::Idle { wr.availability } else { Availability::Unavailable },
                    attributes: wr.attributes.clone(),
                    ontological_types: wr.ontological_types.clone(),
                    manufacturer: wr.manufacturer.clone(),
                    model: wr.model.clone(),
                    mac_addresses: mac_addresses(&wr.mac_addresses),
                });
            }
        }
        out
    }

    /// The routes of shared instances (`[cloud] publish`) whose worker
    /// runs: what Port OS Cloud is told this computer has.
    pub async fn shared_routes(&self) -> Vec<Route> {
        let shared: std::collections::HashSet<String> = {
            let records = self.records.read().await;
            records
                .iter()
                .filter(|(_, r)| r.desired.spec.cloud.publish && r.worker.as_ref().is_some_and(|w| w.is_alive()))
                .map(|(id, _)| id.clone())
                .collect()
        };
        self.routes().await.into_iter().filter(|r| shared.contains(&r.instance_id)).collect()
    }

    /// Resolves a target by local route ID, `instance/native` ID, native ID
    /// or exact (case-insensitive) display name. Ambiguity is an error.
    pub async fn resolve(&self, target: &str) -> Result<Route, RpcError> {
        let routes = self.routes().await;
        let matchers: [&dyn Fn(&Route) -> bool; 4] = [
            &|r| r.local_route_id == target,
            &|r| format!("{}/{}", r.instance_id, r.native_id) == target,
            &|r| r.native_id == target,
            &|r| r.display_name.eq_ignore_ascii_case(target),
        ];
        for m in matchers {
            let hits: Vec<&Route> = routes.iter().filter(|r| m(r)).collect();
            match hits.len() {
                0 => {}
                1 => return Ok(hits[0].clone()),
                _ => {
                    let ids: Vec<&str> = hits.iter().map(|r| r.local_route_id.as_str()).collect();
                    return Err(RpcError::new(error_codes::CONFLICT, format!("{target:?} matches {} routes; use a route ID", hits.len()))
                        .with_data("candidates", json!(ids)));
                }
            }
        }
        Err(RpcError::new(error_codes::NOT_FOUND, format!("no device or route matches {target:?}")))
    }

    /// Whether the route's plugin controls the desktop, and whether its
    /// instance is shared, for policy.
    async fn policy_flags(&self, route: &Route) -> Result<(bool, bool), RpcError> {
        let records = self.records.read().await;
        let r = records.get(&route.instance_id).ok_or_else(|| RpcError::new(error_codes::NOT_FOUND, "instance not running"))?;
        Ok((r.desired.plugin.manifest.permissions.desktop, r.desired.spec.cloud.publish))
    }

    /// The route's running worker, counted as in use until
    /// [`release`](Self::release), so an idle stop never cuts a command off.
    async fn acquire(&self, route: &Route) -> Result<Arc<Worker>, RpcError> {
        let mut records = self.records.write().await;
        let r = records.get_mut(&route.instance_id).ok_or_else(|| RpcError::new(error_codes::NOT_FOUND, "instance not running"))?;
        let worker = r
            .worker
            .clone()
            .filter(|w| w.is_alive())
            .ok_or_else(|| RpcError::new(error_codes::UNAVAILABLE, format!("instance {} is {:?}", route.instance_id, r.status)))?;
        r.active += 1;
        r.last_used = Instant::now();
        Ok(worker)
    }

    async fn release(&self, instance_id: &str) {
        if let Some(r) = self.records.write().await.get_mut(instance_id) {
            r.active = r.active.saturating_sub(1);
            r.last_used = Instant::now();
        }
    }

    /// Starts an idle `on-demand` instance for a command.
    async fn wake(&self, instance_id: &str) -> Result<(), RpcError> {
        let idle = |records: &BTreeMap<String, Record>| {
            records.get(instance_id).filter(|r| r.status == InstanceStatus::Idle).map(|r| r.desired.clone())
        };
        if idle(&*self.records.read().await).is_none() {
            return Ok(());
        }
        let _serial = self.reconcile_lock.lock().await;
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(RpcError::new(error_codes::UNAVAILABLE, "Port OS is shutting down"));
        }
        // Another command may have started it while this one waited.
        let Some(desired) = idle(&*self.records.read().await) else { return Ok(()) };
        tracing::info!(instance = %instance_id, "starting on-demand instance for a command");
        self.start_instance(desired, true)
            .await
            .map_err(|e| RpcError::new(error_codes::UNAVAILABLE, format!("instance {instance_id} could not start: {e}")))
    }

    /// Stops `on-demand` instances that have had no command for their idle
    /// time (`lifecycle.idle_timeout_seconds`, or [`IDLE_TIMEOUT`]), or for
    /// `older_than` when given; their routes stay listed from the cache.
    /// Called every health interval.
    pub async fn stop_idle(&self, older_than: Option<Duration>) {
        let _serial = self.reconcile_lock.lock().await;
        let stopping: Vec<(String, Arc<Worker>)> = {
            let mut records = self.records.write().await;
            records
                .iter_mut()
                .filter(|(_, r)| {
                    on_demand(&r.desired)
                        && r.active == 0
                        && r.last_used.elapsed() >= older_than.unwrap_or_else(|| idle_timeout(&r.desired))
                        && matches!(r.status, InstanceStatus::Ready | InstanceStatus::Degraded)
                })
                .filter_map(|(id, r)| {
                    let worker = r.worker.take()?;
                    r.status = InstanceStatus::Stopping;
                    Some((id.clone(), worker))
                })
                .collect()
        };
        for (id, worker) in stopping {
            tracing::info!(instance = %id, "stopping idle on-demand instance");
            worker.stop().await;
            let mut records = self.records.write().await;
            if let Some(r) = records.get_mut(&id).filter(|r| r.status == InstanceStatus::Stopping) {
                r.status = InstanceStatus::Idle;
                r.generation = None;
                r.restarts = 0;
                r.unhealthy = false;
                r.last_error = None;
                self.save_routes(&id, &r.desired.revision, &r.routes);
            }
        }
    }

    fn last_apply_path(&self) -> std::path::PathBuf {
        self.home.state_dir().join("last-apply.json")
    }

    /// Keeps what the last full apply did, step by step, with the revision
    /// each instance was applied at, so it outlives a restart (architecture
    /// plan §5, step 4).
    fn save_last_apply(&self, revisions: BTreeMap<String, String>, report: &ReconcileReport) {
        use std::time::SystemTime;
        let body = json!({
            "finishedAt": portos_computer_use::encode::rfc3339(SystemTime::now()),
            "lastKnownGood": self.running_last_known_good(),
            "revisions": revisions,
            "results": report.results,
        });
        if let Err(e) = portos_config::atomic_write(&self.last_apply_path(), body.to_string().as_bytes()) {
            tracing::warn!(error = %e, "cannot save the result of the last apply");
        }
        self.emit(json!({
            "type": "apply",
            "changes": report.results.iter().filter(|r| !matches!(r.action, Action::Keep { .. })).count(),
            "failed": report.results.iter().filter(|r| !r.ok).count(),
            "lastKnownGood": self.running_last_known_good(),
        }));
    }

    /// The last full apply on this home, from any run of the runtime:
    /// when it finished and the steps that failed. `None` before the first.
    #[must_use]
    pub fn last_apply(&self) -> Option<Value> {
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(self.last_apply_path()).ok()?).ok()?;
        let failed: Vec<Value> = saved["results"].as_array()?.iter().filter(|r| r["ok"] == false).cloned().collect();
        let steps = saved["results"].as_array().map_or(0, |r| r.iter().filter(|s| s["action"] != "keep").count());
        Some(json!({
            "finishedAt": saved["finishedAt"],
            "lastKnownGood": saved["lastKnownGood"],
            "changes": steps,
            "failed": failed,
        }))
    }

    fn route_cache(&self, instance_id: &str) -> std::path::PathBuf {
        self.home.state_dir().join("routes").join(format!("{instance_id}.json"))
    }

    /// Keeps an `on-demand` instance's routes for while it is not running.
    /// A failure only costs a start to learn them again.
    fn save_routes(&self, instance_id: &str, revision: &str, routes: &[WorkerRoute]) {
        let path = self.route_cache(instance_id);
        let body = json!({ "revision": revision, "routes": routes }).to_string();
        let saved =
            path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| portos_config::atomic_write(&path, body.as_bytes()));
        if let Err(e) = saved {
            tracing::warn!(instance = %instance_id, error = %e, "cannot save the route cache");
        }
    }

    fn cached_routes(&self, instance_id: &str, revision: &str) -> Option<Vec<WorkerRoute>> {
        let text = std::fs::read_to_string(self.route_cache(instance_id)).ok()?;
        let mut cache: Value = serde_json::from_str(&text).ok()?;
        if cache["revision"] != revision {
            return None;
        }
        serde_json::from_value(cache["routes"].take()).ok().map(|routes| valid_routes(instance_id, routes))
    }

    /// Dispatches one canonical message to one route.
    ///
    /// Commands to a route are serialized; commands to different routes run
    /// concurrently. Never retried: a lost worker yields `OUTCOME_UNKNOWN`.
    pub async fn dispatch(
        &self,
        target: &str,
        message: MessageRef,
        body: Value,
        origin: Origin,
        timeout_ms: Option<u64>,
    ) -> Result<DispatchReport, RpcError> {
        // By the interface's last segment: any namespace of that name is refused.
        let interface = message.namespace.rsplit('/').next().unwrap_or_default();
        if origin != Origin::Local && LOCAL_ONLY_MESSAGES.contains(&(interface, message.name.as_str())) {
            return Err(RpcError::new(
                error_codes::DENIED,
                format!("{interface}/{} is offered only to local clients on this computer", message.name),
            )
            .with_data("reason", json!("LOCAL_ONLY")));
        }
        let route = self.resolve(target).await?;
        let lane = self.lane(&route.local_route_id);
        let _serial = lane.lock().await;
        // Resolved again once it is this command's turn: while it waited, the
        // instance may have been replaced or the route removed (test plan
        // F31), so it goes to the route's current worker, or fails without
        // having reached any.
        let route = self.resolve(&route.local_route_id).await?;
        let (desktop, published) = self.policy_flags(&route).await?;
        self.check_policy(&route, desktop, published, origin).await?;
        self.wake(&route.instance_id).await?;
        let iface = route.interface(&message.namespace).ok_or_else(|| {
            RpcError::new(error_codes::UNSUPPORTED, format!("{} does not implement {}", route.display_name, message.namespace))
        })?;
        let message = message.into_message(&iface.version, body);
        let dispatch_id = self.deps.ids.next("dispatch");
        let params = DispatchParams {
            instance_id: route.instance_id.clone(),
            local_route_id: route.native_id.clone(),
            dispatch_id: dispatch_id.clone(),
            timeout_ms: timeout_ms.unwrap_or(DEFAULT_DISPATCH_TIMEOUT_MS),
            message,
        };
        tracing::info!(route = %route.local_route_id, %dispatch_id, ?origin, "dispatch");
        self.track_command(CommandStatus {
            dispatch_id: dispatch_id.clone(),
            route: route.local_route_id.clone(),
            route_name: route.display_name.clone(),
            instance: route.instance_id.clone(),
            message: serde_json::to_value(&params.message.header).unwrap_or(Value::Null),
            origin: match origin {
                Origin::Local => "local",
                Origin::Mcp => "mcp",
                Origin::Cloud => "cloud",
            },
            state: "running",
            started_at: now_rfc3339(),
            finished_at: None,
            error: None,
            progress: None,
        });
        let mut guard = CommandGuard { rt: self, dispatch_id: dispatch_id.clone(), finished: false };
        let result = match self.acquire(&route).await {
            Ok(worker) => {
                let result = worker.dispatch(params).await;
                self.release(&route.instance_id).await;
                result
            }
            Err(e) => Err(e),
        };
        guard.finished = true;
        self.update_command(&dispatch_id, |c| {
            c.finished_at = Some(now_rfc3339());
            match &result {
                Ok(r) => {
                    c.state = match r.outcome {
                        Outcome::Completed => "completed",
                        Outcome::Accepted => "accepted",
                    };
                }
                Err(e) => {
                    c.state = if e.code == error_codes::OUTCOME_UNKNOWN { "outcomeUnknown" } else { "failed" };
                    c.error = Some(e.clone());
                }
            }
        });
        // Once a command has an ID, its error names it, for `messages/status`.
        let result = result.map_err(|e| e.with_data("dispatchId", json!(dispatch_id)))?;
        Ok(DispatchReport { dispatch_id, route, outcome: result.outcome, response: result.response })
    }

    /// The command with this dispatch ID, if it is one of the last
    /// [`RECENT_COMMANDS`].
    #[must_use]
    pub fn command_status(&self, dispatch_id: &str) -> Option<CommandStatus> {
        self.lock_commands().iter().find(|c| c.dispatch_id == dispatch_id).cloned()
    }

    /// The last [`RECENT_COMMANDS`] commands, running or ended, newest first.
    #[must_use]
    pub fn recent_commands(&self) -> Vec<CommandStatus> {
        self.lock_commands().iter().cloned().collect()
    }

    fn lock_commands(&self) -> std::sync::MutexGuard<'_, VecDeque<CommandStatus>> {
        match self.commands.lock() {
            Ok(c) => c,
            Err(p) => p.into_inner(),
        }
    }

    fn track_command(&self, status: CommandStatus) {
        let mut commands = self.lock_commands();
        commands.push_front(status);
        commands.truncate(RECENT_COMMANDS);
    }

    fn update_command(&self, dispatch_id: &str, f: impl FnOnce(&mut CommandStatus)) {
        if let Some(c) = self.lock_commands().iter_mut().find(|c| c.dispatch_id == dispatch_id) {
            f(c);
        }
    }

    async fn check_policy(&self, route: &Route, desktop: bool, published: bool, origin: Origin) -> Result<(), RpcError> {
        let config = self.config().await;
        let deny = |why: &str| Err(RpcError::new(error_codes::DENIED, format!("{}: {why}", route.display_name)));
        if desktop && !config.as_ref().is_none_or(|c| c.desktop.enabled) {
            return deny("desktop control is turned off; set [desktop] enabled = true to allow it");
        }
        match origin {
            Origin::Local => Ok(()),
            Origin::Mcp if desktop && !config.as_ref().is_some_and(|c| c.mcp.allow_computer_use) => {
                deny("desktop control is not offered to local MCP clients; set [mcp] allow_computer_use = true to allow it")
            }
            Origin::Cloud if !published => deny("this instance is not shared with Port OS Cloud"),
            // Publication and the device client must both allow it
            // (architecture plan §8).
            Origin::Cloud if !config.as_ref().is_some_and(|c| c.device_client.enabled) => {
                deny("the Port OS device client is turned off; set [device_client] enabled = true to allow it")
            }
            Origin::Cloud if desktop && !config.as_ref().is_some_and(|c| c.desktop.remote_control) => {
                deny("remote computer control is turned off")
            }
            _ => Ok(()),
        }
    }

    /// Current attribute values, straight from the worker.
    pub async fn query_attributes(&self, target: &str) -> Result<(Route, Map<String, Value>), RpcError> {
        let route = self.resolve(target).await?;
        self.wake(&route.instance_id).await?;
        let worker = self.acquire(&route).await?;
        let attrs = worker.query_attributes(&route.native_id, Vec::new()).await;
        self.release(&route.instance_id).await;
        Ok((route, attrs?))
    }

    /// When the desktop got each last known attribute value of a route from
    /// its plugin (RFC 3339, by attribute name); empty for an unknown route.
    pub async fn attribute_read_times(&self, route: &Route) -> BTreeMap<String, String> {
        let records = self.records.read().await;
        records.get(&route.instance_id).and_then(|r| r.read_at.get(&route.native_id)).cloned().unwrap_or_default()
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

    fn lane(&self, route_id: &str) -> Arc<Mutex<()>> {
        let mut lanes = match self.lanes.lock() {
            Ok(l) => l,
            Err(p) => p.into_inner(),
        };
        lanes.entry(route_id.to_owned()).or_default().clone()
    }

    async fn on_event(&self, event: WorkerEvent) {
        match event {
            WorkerEvent::AttributesChanged { instance_id, generation_id, change } => {
                let mut records = self.records.write().await;
                if let Some(r) = records.get_mut(&instance_id).filter(|r| r.generation.as_deref() == Some(&generation_id))
                    && let Some(route) = r.routes.iter_mut().find(|rt| rt.native_id == change.native_id)
                {
                    let now = now_rfc3339();
                    let read: BTreeMap<String, String> = change.attributes.keys().map(|k| (k.clone(), now.clone())).collect();
                    if !change.attributes.is_empty() {
                        self.emit(json!({
                            "type": "attributes",
                            "instance": instance_id,
                            "route": local_route_id(&self.installation_id, &instance_id, &route.native_id),
                            "attributes": change.attributes,
                        }));
                    }
                    if r.desired.spec.cloud.publish && !change.attributes.is_empty() {
                        // No receiver (no cloud connection) is not an error.
                        let _ = self.shared_tx.send(SharedAttributes {
                            route: local_route_id(&self.installation_id, &instance_id, &route.native_id),
                            interfaces: route.interfaces.iter().map(|i| i.name.clone()).collect(),
                            attributes: change.attributes.clone(),
                            sampled_at: read.clone(),
                        });
                    }
                    r.read_at.entry(route.native_id.clone()).or_default().extend(read);
                    route.attributes.extend(change.attributes);
                }
            }
            WorkerEvent::RoutesChanged { instance_id, generation_id, .. } => {
                let worker = {
                    let records = self.records.read().await;
                    records.get(&instance_id).filter(|r| r.generation.as_deref() == Some(&generation_id)).and_then(|r| r.worker.clone())
                };
                if let Some(worker) = worker {
                    match worker.enumerate_routes().await {
                        Ok(inv) => {
                            let mut records = self.records.write().await;
                            if let Some(r) = records.get_mut(&instance_id).filter(|r| r.generation.as_deref() == Some(&generation_id)) {
                                r.routes = valid_routes(&instance_id, inv.routes);
                                r.read_at = read_now(&r.routes, &now_rfc3339());
                                self.routes_changed();
                                if on_demand(&r.desired) {
                                    self.save_routes(&instance_id, &r.desired.revision, &r.routes);
                                }
                                self.emit(json!({"type": "routes", "instance": instance_id}));
                            }
                        }
                        Err(e) => tracing::warn!(instance = %instance_id, error = %e, "re-enumeration failed"),
                    }
                }
            }
            WorkerEvent::Progress { instance_id, generation_id, progress } => {
                let current = self.records.read().await.get(&instance_id).is_some_and(|r| r.generation.as_deref() == Some(&generation_id));
                if current {
                    if let Some(dispatch_id) = &progress.dispatch_id {
                        let mut latest = json!({});
                        if let Some(m) = &progress.message {
                            latest["message"] = json!(m);
                        }
                        if let Some(f) = progress.fraction {
                            latest["fraction"] = json!(f);
                        }
                        self.update_command(dispatch_id, |c| {
                            if c.instance == instance_id && c.state == "running" {
                                c.progress = Some(latest);
                            }
                        });
                    }
                    let mut event = json!({"type": "progress", "instance": instance_id, "request": progress.id});
                    for (key, value) in [
                        ("dispatchId", progress.dispatch_id.map(Value::from)),
                        ("message", progress.message.map(Value::from)),
                        ("fraction", progress.fraction.map(Value::from)),
                    ] {
                        if let Some(value) = value {
                            event[key] = value;
                        }
                    }
                    self.emit(event);
                }
            }
            WorkerEvent::Exited { instance_id, generation_id } => self.on_exit(&instance_id, &generation_id).await,
        }
    }

    /// Asks every running worker for its health (`instance/health`, plugin
    /// protocol) and shows the answer as the instance's status: a plugin
    /// that reports `degraded`, or a worker that does not answer within 5
    /// seconds, makes the instance `degraded` with the reason, and an `ok`
    /// makes it `ready` again. Commands still go to a degraded worker that
    /// is running; only its status changes. A plugin that does not
    /// implement the method is left alone.
    pub async fn check_health(&self) {
        let workers: Vec<(String, String, Arc<Worker>)> = {
            let records = self.records.read().await;
            records
                .iter()
                .filter(|(_, r)| r.status == InstanceStatus::Ready || (r.status == InstanceStatus::Degraded && r.unhealthy))
                .filter_map(|(id, r)| Some((id.clone(), r.generation.clone()?, r.worker.clone().filter(|w| w.is_alive())?)))
                .collect()
        };
        let mut checks = tokio::task::JoinSet::new();
        for (id, generation, worker) in workers {
            checks.spawn(async move { (id, generation, worker.health().await) });
        }
        while let Some(Ok((id, generation, result))) = checks.join_next().await {
            let mut records = self.records.write().await;
            let Some(r) = records.get_mut(&id).filter(|r| r.generation.as_deref() == Some(&generation) && r.worker.is_some()) else {
                continue;
            };
            if !(r.status == InstanceStatus::Ready || (r.status == InstanceStatus::Degraded && r.unhealthy)) {
                continue;
            }
            let problem = match result {
                Ok(HealthResult { status: HealthStatus::Ok, .. }) => None,
                Ok(HealthResult { status: HealthStatus::Degraded, detail }) => {
                    Some(format!("the plugin reports a problem: {}", detail.as_deref().map_or("no detail given", str::trim)))
                }
                Err(e) if e.code == error_codes::TIMEOUT => Some("the worker did not answer a health check within 5 seconds".to_owned()),
                Err(_) => continue,
            };
            match problem {
                Some(problem) => {
                    if r.last_error.as_deref() != Some(&problem) {
                        tracing::warn!(instance = %id, %problem, "instance is degraded");
                    }
                    r.status = InstanceStatus::Degraded;
                    r.unhealthy = true;
                    r.last_error = Some(problem);
                }
                None if r.unhealthy => {
                    tracing::info!(instance = %id, "instance is healthy again");
                    r.status = InstanceStatus::Ready;
                    r.unhealthy = false;
                    r.last_error = None;
                }
                None => {}
            }
        }
    }

    async fn on_exit(&self, id: &str, generation: &str) {
        let delay = {
            let mut records = self.records.write().await;
            let Some(r) = records.get_mut(id) else { return };
            let unexpected = r.generation.as_deref() == Some(generation)
                && r.worker.is_some()
                && !matches!(r.status, InstanceStatus::Stopping | InstanceStatus::Stopped);
            if !unexpected {
                return;
            }
            r.worker = None;
            r.status = InstanceStatus::Degraded;
            r.unhealthy = false;
            r.last_error = Some("worker exited unexpectedly".to_owned());
            for route in &mut r.routes {
                route.availability = Availability::Unavailable;
            }
            if r.desired.spec.lifecycle.restart != RestartPolicy::OnFailure || self.shutting_down.load(Ordering::SeqCst) {
                return;
            }
            if r.started_at.is_some_and(|t| t.elapsed() > HEALTHY_RESET) {
                r.restarts = 0;
            }
            if r.restarts >= MAX_RESTARTS {
                let message = format!(
                    "the worker exited {MAX_RESTARTS} times in a row, each within a minute of starting; it is not restarted again until the configuration is applied"
                );
                tracing::error!(instance = %id, "{message}");
                r.last_error = Some(message);
                return;
            }
            r.restarts += 1;
            r.status = InstanceStatus::Backoff;
            let [a, b, ..] = *uuid::Uuid::new_v4().as_bytes();
            restart_delay(r.restarts, u16::from_le_bytes([a, b]))
        };
        tracing::warn!(instance = %id, ?delay, "worker exited; restarting after backoff");
        let weak = self.weak.clone();
        let (id, generation) = (id.to_owned(), generation.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if let Some(rt) = weak.upgrade() {
                rt.restart_after_backoff(&id, &generation).await;
            }
        });
    }

    async fn restart_after_backoff(&self, id: &str, generation: &str) {
        let _serial = self.reconcile_lock.lock().await;
        if self.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        let desired = {
            let records = self.records.read().await;
            match records.get(id) {
                Some(r) if r.generation.as_deref() == Some(generation) && r.status == InstanceStatus::Backoff => r.desired.clone(),
                _ => return,
            }
        };
        let _ = self.start_instance(desired, false).await;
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

#[cfg(test)]
mod tests;
