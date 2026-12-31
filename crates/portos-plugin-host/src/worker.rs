use std::sync::Arc;
use std::time::Duration;

use portos_domain::protocol::{
    AttributesChanged, AttributesQueryParams, ConfigValidateParams, DispatchParams, DispatchResult, HealthResult, InitializeParams,
    InitializeResult, InstanceRef, InstanceStartParams, MediaCommitParams, MediaCreateParams, MediaCreateResult, MediaObject,
    MessagePublishParams, PROTOCOL_VERSION, RequestProgress, RoutesChanged, RoutesEnumerateResult, SecretGetParams, methods,
};
use portos_jsonrpc::{BoxFuture, CallError, Handler, Peer, RpcError, error_codes};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use crate::WorkerExit;
use crate::spawn::{Spawner, WorkerIo, WorkerSpec};
use crate::stderr::Redactor;
use crate::supervisor::{ExitReport, InterruptibleWriter, OnCrash, Stop, Supervisor};

/// Events a worker generation reports to the runtime.
#[derive(Debug, Clone, PartialEq)]
pub enum WorkerEvent {
    RoutesChanged {
        instance_id: String,
        generation_id: String,
        revision: u64,
    },
    AttributesChanged {
        instance_id: String,
        generation_id: String,
        change: AttributesChanged,
    },
    /// `request/progress`: how a request the host sent is going.
    Progress {
        instance_id: String,
        generation_id: String,
        progress: RequestProgress,
    },
    /// The worker has been reaped (or an in-memory worker has closed).
    Exited {
        instance_id: String,
        generation_id: String,
        reason: Option<WorkerExit>,
    },
}

/// Resolves `secret/get` for a worker. The host has already checked the
/// instance binding and the manifest's declared secret names.
pub trait SecretResolver: Send + Sync + 'static {
    fn get(&self, instance_id: &str, name: &str) -> Result<String, RpcError>;
}

/// The host's media store for `media/create` and `media/commit`
/// (architecture plan §10). The host has already checked the instance
/// binding; the store checks ownership, size, type and hash. Calls may do
/// file I/O, so they run on the blocking pool.
pub trait MediaHost: Send + Sync + 'static {
    fn create(&self, instance_id: &str, mime_type: &str, byte_length: u64) -> Result<MediaCreateResult, RpcError>;
    fn commit(&self, instance_id: &str, media_id: &str, sha256: &str) -> Result<MediaObject, RpcError>;
}

/// Where `message/publish` events go (architecture plan §8). The host has
/// already checked the instance binding and the name; `publish` answers
/// once the event is stored for delivery, or fails.
pub trait EventPublisher: Send + Sync + 'static {
    fn publish(&self, instance_id: String, native_id: String, name: String, body: Value) -> BoxFuture<Result<(), RpcError>>;
}

/// What the host offers a worker besides the protocol itself.
#[derive(Clone)]
pub struct HostServices {
    pub secrets: Arc<dyn SecretResolver>,
    /// `None`: `hostCapabilities.media` is false and media calls are
    /// refused.
    pub media: Option<Arc<dyn MediaHost>>,
    /// `None`: `message/publish` is refused with `UNSUPPORTED`.
    pub events: Option<Arc<dyn EventPublisher>>,
}

impl HostServices {
    /// Secrets only, no media store and no events.
    #[must_use]
    pub fn secrets(secrets: Arc<dyn SecretResolver>) -> Self {
        Self { secrets, media: None, events: None }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error("failed to start worker: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("worker {step} failed: {error}")]
    Handshake { step: &'static str, error: RpcError },
    #[error("worker speaks protocol {0}; host speaks {PROTOCOL_VERSION}")]
    Incompatible(u32),
}

/// One running worker generation.
pub struct Worker {
    instance_id: String,
    generation_id: String,
    peer: Peer,
    process: Supervisor,
    init: InitializeResult,
    /// The answer to `plugin/describe`, when the worker gave one.
    description: Option<Value>,
    spec: WorkerSpec,
}

impl Worker {
    /// Spawns a worker, runs `initialize`/`initialized`, `plugin/describe`,
    /// `config/validate`, `instance/start` and the first
    /// `routes/enumerate`. On any failure the process is killed.
    pub async fn start(
        spawner: &dyn Spawner,
        spec: WorkerSpec,
        generation_id: String,
        start: InstanceStartParams,
        events: mpsc::Sender<WorkerEvent>,
        services: HostServices,
    ) -> Result<(Worker, RoutesEnumerateResult), WorkerError> {
        let io = spawner.spawn(&spec)?;
        Self::attach(io, spec, generation_id, start, events, services).await
    }

    /// [`start`](Self::start) for a worker already spawned from `spec`. A
    /// caller that must not block an async thread on the spawn (starting a
    /// process can stall while a new executable is scanned) spawns on the
    /// blocking pool and attaches here.
    pub async fn attach(
        io: WorkerIo,
        spec: WorkerSpec,
        generation_id: String,
        start: InstanceStartParams,
        events: mpsc::Sender<WorkerEvent>,
        services: HostServices,
    ) -> Result<(Worker, RoutesEnumerateResult), WorkerError> {
        Self::attach_supervised(io, spec, generation_id, start, events, services, None::<fn(std::process::ExitStatus) -> BoxFuture<()>>)
            .await
    }

    /// Attach a worker and observe unexpected process exits, even if its RPC stream has not closed.
    /// The callback completes before the generation can be restarted.
    pub async fn attach_supervised(
        io: WorkerIo,
        spec: WorkerSpec,
        generation_id: String,
        start: InstanceStartParams,
        events: mpsc::Sender<WorkerEvent>,
        services: HostServices,
        on_crash: Option<impl FnOnce(std::process::ExitStatus) -> BoxFuture<()> + Send + 'static>,
    ) -> Result<(Worker, RoutesEnumerateResult), WorkerError> {
        let redactor = Arc::new(Redactor::default());
        redactor.config(&start.config, &spec.allowed_secrets);
        for (_, value) in &spec.env {
            redactor.remember(value);
        }
        let handler = Arc::new(HostHandler {
            instance_id: spec.instance_id.clone(),
            generation_id: generation_id.clone(),
            allowed_secrets: spec.allowed_secrets.clone(),
            events: events.clone(),
            secrets: services.secrets,
            media: services.media.clone(),
            publisher: services.events,
            redactor: redactor.clone(),
        });
        let (writer, interrupt) = InterruptibleWriter::new(io.writer);
        let peer = Peer::spawn(io.reader, writer, "host", handler, spec.limits);
        let instance_id = spec.instance_id.clone();
        let report = ExitReport {
            instance_id: instance_id.clone(),
            generation_id: generation_id.clone(),
            wifedive: spec.plugin_id == "wifedive",
            events,
        };
        let crash = on_crash.map(|f| Box::new(f) as OnCrash);
        let process = Supervisor::start(io.process, peer.clone(), interrupt, spec.shutdown_timeout, report, redactor, crash);
        match handshake(&peer, &spec, &generation_id, start, services.media.is_some()).await {
            Ok(Handshake { init, description, routes }) => {
                Ok((Worker { instance_id, generation_id, peer, process, init, description, spec }, routes))
            }
            Err(e) => {
                if peer.is_closed() {
                    // The supervisor already gives a closed protocol one shutdown budget to exit.
                    process.wait_for_cleanup().await;
                } else {
                    process.stop(Stop::Kill).await;
                }
                Err(e)
            }
        }
    }

    #[must_use]
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    #[must_use]
    pub fn generation_id(&self) -> &str {
        &self.generation_id
    }

    #[must_use]
    pub fn plugin_version(&self) -> &str {
        &self.init.plugin_version
    }

    /// What the worker said about itself (`plugin/describe`), if anything.
    #[must_use]
    pub fn description(&self) -> Option<&Value> {
        self.description.as_ref()
    }

    #[must_use]
    pub fn is_alive(&self) -> bool {
        !self.peer.is_closed() && !self.is_reaped()
    }

    #[must_use]
    pub fn is_reaped(&self) -> bool {
        self.process.is_reaped()
    }

    /// Whether the exit event can be replayed, including completion of any crash callback.
    #[must_use]
    pub fn exit_ready(&self) -> bool {
        self.process.exit_ready()
    }

    /// Resolves when the worker's protocol stream closes.
    pub async fn exited(&self) {
        self.peer.closed().await;
    }

    /// The typed failure, if available, of a worker whose protocol stream closed.
    pub async fn exit_reason(&self) -> Option<WorkerExit> {
        self.process.exit_reason().await
    }

    pub async fn enumerate_routes(&self) -> Result<RoutesEnumerateResult, RpcError> {
        self.call(methods::ROUTES_ENUMERATE, &self.instance_ref(), self.spec.startup_timeout).await
    }

    /// Dispatches a message. A lost worker or timeout after sending is
    /// `OUTCOME_UNKNOWN`: the side effect may have happened, so callers must
    /// not blindly retry.
    pub async fn dispatch(&self, params: DispatchParams) -> Result<DispatchResult, RpcError> {
        self.dispatch_inner(params, false).await
    }

    /// Dispatches a control message using the reserved capacity of this
    /// worker. Admission and completion share one deadline.
    pub async fn dispatch_priority(&self, params: DispatchParams) -> Result<DispatchResult, RpcError> {
        self.dispatch_inner(params, true).await
    }

    async fn dispatch_inner(&self, params: DispatchParams, priority: bool) -> Result<DispatchResult, RpcError> {
        let budget = Duration::from_millis(params.timeout_ms) + Duration::from_millis(500);
        let value = serde_json::to_value(&params).map_err(|e| RpcError::internal(e.to_string()))?;
        let reply = if priority {
            self.peer.request_priority(methods::MESSAGE_DISPATCH, value, budget).await
        } else {
            self.peer.request(methods::MESSAGE_DISPATCH, value, Some(budget)).await
        };
        let raw = match reply {
            Ok(raw) => raw,
            Err(e) => {
                let reason = if matches!(e, CallError::NotSent | CallError::Closed) { self.exit_reason().await } else { None };
                let error = e.into_outcome_error();
                return Err(match reason {
                    Some(reason) => reason.annotate(error),
                    None => error,
                });
            }
        };
        decode(methods::MESSAGE_DISPATCH, raw)
    }

    pub async fn query_attributes(&self, native_id: &str, names: Vec<String>) -> Result<Map<String, Value>, RpcError> {
        let params = AttributesQueryParams { instance_id: self.instance_id.clone(), native_id: native_id.to_owned(), names };
        let v: Value = self.call(methods::ATTRIBUTES_QUERY, &params, self.spec.startup_timeout).await?;
        match v.get("attributes").cloned().unwrap_or(v) {
            Value::Object(m) => Ok(m),
            _ => Err(RpcError::internal("attributes/query returned a non-object")),
        }
    }

    pub async fn health(&self) -> Result<HealthResult, RpcError> {
        self.call(methods::INSTANCE_HEALTH, &self.instance_ref(), Duration::from_secs(5)).await
    }

    /// Graceful, idempotent stop: `instance/stop`, `shutdown`, close stdin,
    /// wait for exit within the shutdown budget, then kill.
    pub async fn stop(&self) {
        let budget = self.spec.shutdown_timeout;
        if !self.peer.is_closed() {
            let params = json!(self.instance_ref());
            let stopped = if self.spec.limits.reserved_outgoing > 0 {
                self.peer.request_priority(methods::INSTANCE_STOP, params, budget).await
            } else {
                self.peer.request(methods::INSTANCE_STOP, params, Some(budget)).await
            };
            if stopped.is_ok() {
                self.process.acknowledge_stop();
            }
            let _ = self.peer.request(methods::SHUTDOWN, Value::Null, Some(budget)).await;
        }
        self.process.stop(Stop::Graceful).await;
        tracing::debug!(instance = %self.instance_id, generation = %self.generation_id, "worker stopped");
    }

    /// Immediate kill, for revocation or a wedged worker.
    pub async fn kill(&self) {
        self.process.stop(Stop::Kill).await;
    }

    fn instance_ref(&self) -> InstanceRef {
        InstanceRef { instance_id: self.instance_id.clone() }
    }

    async fn call<P: Serialize, R: DeserializeOwned>(&self, method: &'static str, params: &P, timeout: Duration) -> Result<R, RpcError> {
        call(&self.peer, method, params, timeout).await
    }
}

struct Handshake {
    init: InitializeResult,
    description: Option<Value>,
    routes: RoutesEnumerateResult,
}

async fn handshake(
    peer: &Peer,
    spec: &WorkerSpec,
    generation_id: &str,
    start: InstanceStartParams,
    media: bool,
) -> Result<Handshake, WorkerError> {
    let timeout = spec.startup_timeout;
    let mut caps = Map::new();
    caps.insert("secrets".into(), Value::Bool(!spec.allowed_secrets.is_empty()));
    caps.insert("media".into(), Value::Bool(media));
    let init_params = InitializeParams {
        supported_protocol_versions: vec![PROTOCOL_VERSION],
        host_version: env!("CARGO_PKG_VERSION").to_owned(),
        generation_id: generation_id.to_owned(),
        host_capabilities: caps,
    };
    let init: InitializeResult = call(peer, methods::INITIALIZE, &init_params, timeout)
        .await
        .map_err(|error| WorkerError::Handshake { step: "initialize", error })?;
    if init.protocol_version != PROTOCOL_VERSION {
        return Err(WorkerError::Incompatible(init.protocol_version));
    }
    peer.notify(methods::INITIALIZED, json!({}))
        .await
        .map_err(|e| WorkerError::Handshake { step: "initialized", error: e.into_rpc_error() })?;
    // Optional for a worker: METHOD_NOT_FOUND means it has nothing to add.
    let optional = |r: Result<Value, RpcError>| match r {
        Err(e) if e.code == error_codes::METHOD_NOT_FOUND => Ok(None),
        other => other.map(Some),
    };
    let description = match optional(call(peer, methods::PLUGIN_DESCRIBE, &Value::Null, timeout).await) {
        Ok(d) => d.filter(Value::is_object),
        Err(e) => {
            // Metadata only: a worker that cannot describe itself still runs.
            tracing::debug!(instance = %spec.instance_id, error = %e, "plugin/describe failed");
            None
        }
    };
    let validate = ConfigValidateParams { instance_id: start.instance_id.clone(), config: start.config.clone() };
    optional(call(peer, methods::CONFIG_VALIDATE, &validate, timeout).await)
        .map_err(|error| WorkerError::Handshake { step: "config/validate", error })?;
    let _: Value = call(peer, methods::INSTANCE_START, &start, timeout)
        .await
        .map_err(|error| WorkerError::Handshake { step: "instance/start", error })?;
    let routes: RoutesEnumerateResult =
        call(peer, methods::ROUTES_ENUMERATE, &InstanceRef { instance_id: spec.instance_id.clone() }, timeout)
            .await
            .map_err(|error| WorkerError::Handshake { step: "routes/enumerate", error })?;
    Ok(Handshake { init, description, routes })
}

async fn call<P: Serialize, R: DeserializeOwned>(peer: &Peer, method: &'static str, params: &P, timeout: Duration) -> Result<R, RpcError> {
    let value = serde_json::to_value(params).map_err(|e| RpcError::internal(e.to_string()))?;
    let raw = peer.request(method, value, Some(timeout)).await.map_err(CallError::into_rpc_error)?;
    decode(method, raw)
}

fn decode<R: DeserializeOwned>(method: &str, raw: Value) -> Result<R, RpcError> {
    serde_json::from_value(raw).map_err(|e| RpcError::internal(format!("malformed {method} result from worker: {e}")))
}

/// The longest `request/progress` message passed on, in bytes.
const MAX_PROGRESS_MESSAGE: usize = 1000;

/// Handles calls a worker makes to the host.
struct HostHandler {
    instance_id: String,
    generation_id: String,
    allowed_secrets: Vec<String>,
    events: mpsc::Sender<WorkerEvent>,
    secrets: Arc<dyn SecretResolver>,
    media: Option<Arc<dyn MediaHost>>,
    publisher: Option<Arc<dyn EventPublisher>>,
    redactor: Arc<Redactor>,
}

impl HostHandler {
    fn publish_request(&self, params: Value) -> BoxFuture<Result<Value, RpcError>> {
        let checked =
            serde_json::from_value::<MessagePublishParams>(params).map_err(|e| RpcError::invalid_params(e.to_string())).and_then(|p| {
                self.check_binding(&p.instance_id)?;
                if !p.name.split_once('/').is_some_and(|(i, e)| !i.is_empty() && !e.is_empty() && !e.contains('/')) {
                    return Err(RpcError::invalid_params(format!("event name {:?} is not interface/event", p.name)));
                }
                let publisher = self.publisher.clone().ok_or_else(|| {
                    RpcError::new(error_codes::UNSUPPORTED, "this host does not deliver events; it holds no Port OS Cloud connection")
                })?;
                Ok((publisher, p))
            });
        Box::pin(async move {
            let (publisher, p) = checked?;
            publisher.publish(p.instance_id, p.native_id, p.name, p.body).await?;
            Ok(json!({"accepted": true}))
        })
    }

    fn check_binding(&self, claimed: &str) -> Result<(), RpcError> {
        if claimed == self.instance_id {
            Ok(())
        } else {
            Err(RpcError::new(error_codes::DENIED, format!("worker is bound to instance {:?}, not {claimed:?}", self.instance_id)))
        }
    }
}

impl HostHandler {
    fn media_request(&self, method: String, params: Value) -> BoxFuture<Result<Value, RpcError>> {
        let Some(media) = self.media.clone() else {
            return Box::pin(async { Err(RpcError::new(error_codes::UNSUPPORTED, "this host has no media store")) });
        };
        let instance_id = self.instance_id.clone();
        Box::pin(async move {
            let run = move || -> Result<Value, RpcError> {
                let invalid = |e: serde_json::Error| RpcError::invalid_params(e.to_string());
                let denied = |claimed: &str| {
                    RpcError::new(error_codes::DENIED, format!("worker is bound to instance {instance_id:?}, not {claimed:?}"))
                };
                if method == methods::MEDIA_CREATE {
                    let p: MediaCreateParams = serde_json::from_value(params).map_err(invalid)?;
                    if p.instance_id != instance_id {
                        return Err(denied(&p.instance_id));
                    }
                    serde_json::to_value(media.create(&p.instance_id, &p.mime_type, p.byte_length)?)
                } else {
                    let p: MediaCommitParams = serde_json::from_value(params).map_err(invalid)?;
                    if p.instance_id != instance_id {
                        return Err(denied(&p.instance_id));
                    }
                    serde_json::to_value(media.commit(&p.instance_id, &p.media_id, &p.sha256)?)
                }
                .map_err(|e| RpcError::internal(e.to_string()))
            };
            tokio::task::spawn_blocking(run).await.map_err(|e| RpcError::internal(format!("media store task failed: {e}")))?
        })
    }
}

impl Handler for HostHandler {
    fn request(&self, _peer: Peer, method: String, params: Value) -> BoxFuture<Result<Value, RpcError>> {
        if method == methods::MEDIA_CREATE || method == methods::MEDIA_COMMIT {
            return self.media_request(method, params);
        }
        if method == methods::MESSAGE_PUBLISH {
            return self.publish_request(params);
        }
        let result = match method.as_str() {
            methods::SECRET_GET => {
                serde_json::from_value::<SecretGetParams>(params).map_err(|e| RpcError::invalid_params(e.to_string())).and_then(|p| {
                    self.check_binding(&p.instance_id)?;
                    if !self.allowed_secrets.contains(&p.name) {
                        return Err(RpcError::new(
                            error_codes::DENIED,
                            format!("secret {:?} is not declared in the plugin manifest", p.name),
                        ));
                    }
                    self.secrets.get(&p.instance_id, &p.name).map(|v| {
                        self.redactor.remember(&v);
                        json!({ "value": v })
                    })
                })
            }
            other => Err(RpcError::method_not_found(other)),
        };
        Box::pin(async move { result })
    }

    fn notification(&self, _peer: Peer, method: String, params: Value) -> BoxFuture<()> {
        let event = match method.as_str() {
            methods::ROUTES_CHANGED => serde_json::from_value::<RoutesChanged>(params)
                .ok()
                .filter(|c| self.check_binding(&c.instance_id).is_ok())
                .map(|c| WorkerEvent::RoutesChanged {
                    instance_id: c.instance_id,
                    generation_id: self.generation_id.clone(),
                    revision: c.revision,
                }),
            methods::ATTRIBUTES_CHANGED => serde_json::from_value::<AttributesChanged>(params)
                .ok()
                .filter(|c| self.check_binding(&c.instance_id).is_ok())
                .map(|change| WorkerEvent::AttributesChanged {
                    instance_id: change.instance_id.clone(),
                    generation_id: self.generation_id.clone(),
                    change,
                }),
            methods::REQUEST_PROGRESS => serde_json::from_value::<RequestProgress>(params)
                .ok()
                .filter(|p| self.check_binding(&p.instance_id).is_ok())
                .map(|mut progress| {
                    // Bounded, whatever the worker sends.
                    progress.fraction = progress.fraction.filter(|f| f.is_finite()).map(|f| f.clamp(0.0, 1.0));
                    if let Some(m) = progress.message.as_mut()
                        && m.len() > MAX_PROGRESS_MESSAGE
                    {
                        let mut end = MAX_PROGRESS_MESSAGE;
                        while !m.is_char_boundary(end) {
                            end -= 1;
                        }
                        m.truncate(end);
                    }
                    WorkerEvent::Progress { instance_id: progress.instance_id.clone(), generation_id: self.generation_id.clone(), progress }
                }),
            _ => None,
        };
        if event.is_none() {
            tracing::debug!(instance = %self.instance_id, %method, "ignoring unknown or mis-bound worker notification");
        }
        let events = self.events.clone();
        Box::pin(async move {
            if let Some(event) = event {
                // Bounded: coalescible snapshots are dropped under backpressure.
                if events.try_send(event).is_err() {
                    tracing::warn!("dropping worker event: runtime event queue full");
                }
            }
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// Returns `<instance>:<name>`, so a test sees whose secret it got.
    struct EchoSecrets;
    impl SecretResolver for EchoSecrets {
        fn get(&self, instance_id: &str, name: &str) -> Result<String, RpcError> {
            Ok(format!("{instance_id}:{name}"))
        }
    }

    fn handler() -> HostHandler {
        let (events, _) = mpsc::channel(1);
        HostHandler {
            instance_id: "a".into(),
            generation_id: "gen-1".into(),
            allowed_secrets: vec!["api-key".into()],
            events,
            secrets: Arc::new(EchoSecrets),
            media: None,
            publisher: None,
            redactor: Arc::default(),
        }
    }

    /// Keeps what it is given.
    #[derive(Default)]
    struct KeptEvents(std::sync::Mutex<Vec<(String, String, String, Value)>>);
    impl EventPublisher for KeptEvents {
        fn publish(&self, instance_id: String, native_id: String, name: String, body: Value) -> BoxFuture<Result<(), RpcError>> {
            self.0.lock().unwrap().push((instance_id, native_id, name, body));
            Box::pin(async { Ok(()) })
        }
    }

    /// `message/publish` is bound to the worker's instance, needs an
    /// `interface/event` name, and is refused when the host delivers no
    /// events.
    #[tokio::test]
    async fn publish_requests_are_bound_and_checked() {
        let event = json!({"instanceId": "a", "nativeId": "door", "name": "contact/opened", "body": {"at": 1}});
        let err = media_call(&handler(), methods::MESSAGE_PUBLISH, event.clone()).await.unwrap_err();
        assert_eq!(err.kind(), Some("UNSUPPORTED"), "{err:?}");

        let kept = Arc::new(KeptEvents::default());
        let h = HostHandler { publisher: Some(kept.clone()), ..handler() };
        assert_eq!(media_call(&h, methods::MESSAGE_PUBLISH, event).await.unwrap(), json!({"accepted": true}));
        assert_eq!(*kept.0.lock().unwrap(), [("a".into(), "door".into(), "contact/opened".into(), json!({"at": 1}))]);
        let other = json!({"instanceId": "b", "nativeId": "door", "name": "contact/opened"});
        assert_eq!(media_call(&h, methods::MESSAGE_PUBLISH, other).await.unwrap_err().kind(), Some("DENIED"));
        for name in ["opened", "/opened", "contact/", "a/b/c"] {
            let bad = json!({"instanceId": "a", "nativeId": "door", "name": name});
            assert_eq!(media_call(&h, methods::MESSAGE_PUBLISH, bad).await.unwrap_err().code, error_codes::INVALID_PARAMS, "{name}");
        }
        assert_eq!(kept.0.lock().unwrap().len(), 1);
    }

    /// `request/progress` is passed on only for the worker's own instance
    /// and when well formed, with its message and fraction bounded.
    #[tokio::test]
    async fn progress_is_bound_to_the_instance_and_bounded() {
        let (events, mut rx) = mpsc::channel(8);
        let h = HostHandler { events, ..handler() };
        let (r, w) = tokio::io::duplex(64);
        let peer = Peer::spawn(r, w, "test", Arc::new(portos_jsonrpc::NoopHandler), portos_jsonrpc::Limits::default());
        // Two bytes a character, so the cut falls inside one.
        let long = format!("x{}", "\u{e9}".repeat(MAX_PROGRESS_MESSAGE));
        for params in [
            json!({"instanceId": "b", "id": "host:1"}),
            json!({"instanceId": "a"}),
            json!({"instanceId": "a", "id": "host:1", "dispatchId": "d", "message": long, "fraction": 7.5}),
            json!({"instanceId": "a", "id": 2, "fraction": -1}),
        ] {
            h.notification(peer.clone(), methods::REQUEST_PROGRESS.into(), params).await;
        }
        let Some(WorkerEvent::Progress { instance_id, generation_id, progress }) = rx.try_recv().ok() else { panic!("a progress event") };
        assert_eq!((instance_id.as_str(), generation_id.as_str()), ("a", "gen-1"));
        assert_eq!((progress.dispatch_id.as_deref(), progress.fraction), (Some("d"), Some(1.0)));
        let message = progress.message.unwrap();
        assert_eq!(message.len(), MAX_PROGRESS_MESSAGE - 1);
        assert!(message.chars().skip(1).all(|c| c == '\u{e9}'));
        let Some(WorkerEvent::Progress { progress, .. }) = rx.try_recv().ok() else { panic!("a second progress event") };
        assert_eq!((progress.id, progress.fraction), (json!(2), Some(0.0)));
        assert!(rx.try_recv().is_err(), "nothing for another instance or without an id");
    }

    /// Records whose media calls reach the store.
    struct EchoMedia;
    impl MediaHost for EchoMedia {
        fn create(&self, instance_id: &str, mime_type: &str, byte_length: u64) -> Result<MediaCreateResult, RpcError> {
            Ok(MediaCreateResult { media_id: format!("{instance_id}-{mime_type}-{byte_length}"), path: "p".into() })
        }
        fn commit(&self, instance_id: &str, media_id: &str, sha256: &str) -> Result<MediaObject, RpcError> {
            Ok(MediaObject {
                media_id: format!("{instance_id}:{media_id}"),
                mime_type: "image/png".into(),
                byte_length: 1,
                sha256: sha256.into(),
                url: "portos-media:x".into(),
                expires_at: 0,
            })
        }
    }

    async fn media_call(h: &HostHandler, method: &str, params: Value) -> Result<Value, RpcError> {
        let (r, w) = tokio::io::duplex(64);
        let peer = Peer::spawn(r, w, "test", Arc::new(portos_jsonrpc::NoopHandler), portos_jsonrpc::Limits::default());
        h.request(peer, method.to_owned(), params).await
    }

    /// Media calls are bound to the worker's instance, and refused when
    /// the host offers no media store.
    #[tokio::test]
    async fn media_requests_are_bound_to_the_instance() {
        let create = json!({"instanceId": "a", "mimeType": "image/png", "byteLength": 3});
        let err = media_call(&handler(), methods::MEDIA_CREATE, create.clone()).await.unwrap_err();
        assert_eq!(err.kind(), Some("UNSUPPORTED"), "{err:?}");

        let h = HostHandler { media: Some(Arc::new(EchoMedia)), ..handler() };
        assert_eq!(media_call(&h, methods::MEDIA_CREATE, create).await.unwrap()["mediaId"], "a-image/png-3");
        let commit = json!({"instanceId": "a", "mediaId": "m", "sha256": "00"});
        assert_eq!(media_call(&h, methods::MEDIA_COMMIT, commit).await.unwrap()["mediaId"], "a:m");
        for method in [methods::MEDIA_CREATE, methods::MEDIA_COMMIT] {
            let other = json!({"instanceId": "b", "mimeType": "image/png", "byteLength": 3, "mediaId": "m", "sha256": "00"});
            assert_eq!(media_call(&h, method, other).await.unwrap_err().kind(), Some("DENIED"), "{method}");
            let malformed = json!({"instanceId": "a"});
            assert_eq!(media_call(&h, method, malformed).await.unwrap_err().code, error_codes::INVALID_PARAMS, "{method}");
        }
    }

    async fn get(h: &HostHandler, instance_id: &str, name: &str) -> Result<Value, RpcError> {
        let (r, w) = tokio::io::duplex(64);
        let peer = Peer::spawn(r, w, "test", Arc::new(portos_jsonrpc::NoopHandler), portos_jsonrpc::Limits::default());
        h.request(peer, methods::SECRET_GET.to_owned(), json!({"instanceId": instance_id, "name": name})).await
    }

    /// F24: a worker gets only its own instance's declared secrets; asking
    /// for another instance's, or an undeclared name, is denied.
    #[tokio::test]
    async fn f24_secret_requests_are_bound_to_the_instance_and_manifest() {
        let h = handler();
        assert_eq!(get(&h, "a", "api-key").await.unwrap(), json!({"value": "a:api-key"}));
        let err = get(&h, "b", "api-key").await.unwrap_err();
        assert_eq!(err.kind(), Some("DENIED"), "{err:?}");
        assert!(err.message.contains("bound to instance"), "{}", err.message);
        let err = get(&h, "a", "other").await.unwrap_err();
        assert_eq!(err.kind(), Some("DENIED"), "{err:?}");
        assert!(err.message.contains("not declared"), "{}", err.message);
        assert_eq!(get(&h, "a", "../a").await.unwrap_err().kind(), Some("DENIED"));
    }
}
