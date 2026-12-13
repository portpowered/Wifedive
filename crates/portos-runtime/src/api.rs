//! The local API (architecture plan §9), transport-independent.
//!
//! The same handler serves the daemon's IPC listener, the embedded
//! app-server on stdio, and one-shot ephemeral runs.

use std::sync::Arc;

use portos_domain::{Message, MessageRef};
use portos_jsonrpc::{BoxFuture, Handler, Peer, RpcError, error_codes};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::runtime::{InstanceStatus, Origin, Runtime};

/// Version of the local API method set, negotiated by `initialize`.
pub const LOCAL_API_VERSION: u32 = 1;

/// Local API handler bound to one runtime.
#[derive(Clone)]
pub struct LocalApi {
    runtime: Arc<Runtime>,
    /// Cancelled by `shutdown` (app-server) or `daemon/stop` (IPC).
    stop: CancellationToken,
    /// Live `events/subscribe` subscriptions, across all connections.
    subscriptions: Arc<Subscriptions>,
}

/// At most this many event subscriptions at once, across all connections.
pub const MAX_SUBSCRIPTIONS: usize = 32;

#[derive(Default)]
struct Subscriptions {
    next: std::sync::atomic::AtomicU64,
    live: std::sync::Mutex<std::collections::HashMap<String, CancellationToken>>,
}

impl Subscriptions {
    fn live(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, CancellationToken>> {
        match self.live.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }
}

impl LocalApi {
    #[must_use]
    pub fn new(runtime: Arc<Runtime>, stop: CancellationToken) -> Self {
        Self { runtime, stop, subscriptions: Arc::default() }
    }

    /// `events/subscribe`: forwards the runtime's local events to `peer` as
    /// `events/event` notifications until it unsubscribes or disconnects.
    /// A subscriber that falls more than
    /// [`LOCAL_EVENT_BUFFER`](crate::runtime::LOCAL_EVENT_BUFFER) events
    /// behind gets one `gap` event saying how many it missed.
    fn subscribe(&self, peer: Peer, params: Value) -> Result<Value, RpcError> {
        let p: SubscribeParams = parse(params)?;
        let (rx, seq) = self.runtime.subscribe_events();
        let wanted = move |event: &Value| p.types.as_ref().is_none_or(|t| t.iter().any(|t| event["type"] == t.as_str()));
        let id = self.forward(peer, rx, ("events/event", "event"), wanted)?;
        Ok(json!({"subscription": id, "seq": seq}))
    }

    /// `logs/subscribe`: forwards this process's log lines to `peer` as
    /// `logs/line` notifications until it unsubscribes or disconnects. Lines
    /// are not stored: only those written from now on are sent.
    fn subscribe_logs(&self, peer: Peer, params: Value) -> Result<Value, RpcError> {
        let _: LogSubscribeParams = parse(params)?;
        let (rx, seq) = crate::logs::subscribe();
        let id = self.forward(peer, rx, ("logs/line", "line"), |_: &Value| true)?;
        Ok(json!({"subscription": id, "seq": seq}))
    }

    /// Sends each wanted item from `rx` to `peer` as a `method`
    /// notification `{subscription, <key>: item}`. A subscriber that falls
    /// behind gets one `{"type": "gap", "missed": n}` item instead of the
    /// ones it missed. Subscriptions of all kinds share
    /// [`MAX_SUBSCRIPTIONS`] and end with `*/unsubscribe`, the connection or
    /// the server.
    fn forward(
        &self,
        peer: Peer,
        mut rx: tokio::sync::broadcast::Receiver<Value>,
        (method, key): (&'static str, &'static str),
        wanted: impl Fn(&Value) -> bool + Send + 'static,
    ) -> Result<String, RpcError> {
        use tokio::sync::broadcast::error::RecvError;
        let subs = self.subscriptions.clone();
        let token = self.stop.child_token();
        let id = {
            let mut live = subs.live();
            if live.len() >= MAX_SUBSCRIPTIONS {
                return Err(RpcError::new(error_codes::OVERLOADED, format!("at most {MAX_SUBSCRIPTIONS} subscriptions at once")));
            }
            let id = format!("sub-{}", subs.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1);
            live.insert(id.clone(), token.clone());
            id
        };
        let task_id = id.clone();
        tokio::spawn(async move {
            loop {
                let item = tokio::select! {
                    // Ending wins over an item that is also ready.
                    biased;
                    () = token.cancelled() => break,
                    () = peer.closed() => break,
                    r = rx.recv() => match r {
                        Ok(item) if wanted(&item) => item,
                        Ok(_) => continue,
                        Err(RecvError::Lagged(missed)) => json!({"type": "gap", "missed": missed}),
                        Err(RecvError::Closed) => break,
                    },
                };
                if peer.notify(method, json!({"subscription": task_id, key: item})).await.is_err() {
                    break;
                }
            }
            subs.live().remove(&task_id);
        });
        Ok(id)
    }

    /// `events/unsubscribe` and `logs/unsubscribe`: ends a subscription; no
    /// more of its items are sent once this returns.
    fn unsubscribe(&self, params: Value) -> Result<Value, RpcError> {
        let p: UnsubscribeParams = parse(params)?;
        let token = self.subscriptions.live().remove(&p.subscription);
        let token = token.ok_or_else(|| RpcError::new(error_codes::NOT_FOUND, format!("no subscription {:?}", p.subscription)))?;
        token.cancel();
        Ok(json!({"subscription": p.subscription}))
    }

    /// Calls one method directly (one-shot commands, tests).
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let rt = &self.runtime;
        match method {
            "initialize" => Ok(json!({
                "protocolVersion": LOCAL_API_VERSION,
                "serverInfo": {"name": "portos", "version": env!("CARGO_PKG_VERSION")},
                "installationId": rt.installation_id(),
            })),
            "initialized" => Ok(Value::Null),
            "daemon/status" => Ok(rt.status().await),
            "daemon/health" => Ok(json!({"status": "ok"})),
            "events/subscribe" => {
                Err(RpcError::new(error_codes::UNSUPPORTED, "events/subscribe needs a connection to a daemon or app-server"))
            }
            "logs/subscribe" => Err(RpcError::new(error_codes::UNSUPPORTED, "logs/subscribe needs a connection to a daemon or app-server")),
            "events/unsubscribe" | "logs/unsubscribe" => self.unsubscribe(params),
            "daemon/diagnostics" => Ok(self.diagnostics().await),
            "daemon/stop" | "shutdown" => {
                self.stop.cancel();
                Ok(json!({}))
            }
            "config/validate" => Ok(match rt.validate().await {
                Ok(d) => json!({"valid": true, "instances": d.instances.keys().collect::<Vec<_>>()}),
                Err(issues) => json!({"valid": false, "issues": issues_json(&issues)}),
            }),
            "config/plan" => rt.plan().await.map(|p| json!(p)).map_err(config_error),
            "config/get" => Ok(rt.applied_config().await),
            m if m.starts_with("plugins/") => self.plugins(m, params).await,
            "config/apply" | "config/reload" => rt.reconcile(None).await.map(|r| json!(r)).map_err(config_error),
            "instances/list" => Ok(json!({"instances": rt.instances().await})),
            "instances/enable" | "instances/disable" => {
                let p: InstanceParams = parse(params)?;
                let enabled = method == "instances/enable";
                let desired = rt.validate().await.map_err(config_error)?;
                let instance = desired
                    .instances
                    .get(&p.instance)
                    .ok_or_else(|| RpcError::new(error_codes::NOT_FOUND, format!("no instance {:?}", p.instance)))?;
                let changed = portos_config::set_instance_enabled(&instance.file, enabled)
                    .map_err(|e| RpcError::internal(format!("cannot update {}: {e}", instance.file.display())))?;
                // A daemon or app-server applies it now; a one-shot command
                // leaves it to the next runtime that starts.
                let applied = changed && rt.is_serving();
                if applied {
                    rt.reconcile(None).await.map_err(config_error)?;
                }
                Ok(json!({"instance": p.instance, "enabled": enabled, "changed": changed, "applied": applied}))
            }
            "instances/create" | "instances/update" | "instances/delete" => self.edit_instance(method, params).await,
            "instances/restart" => {
                let p: InstanceParams = parse(params)?;
                if !rt.is_serving() {
                    return Err(RpcError::new(error_codes::UNAVAILABLE, "only a daemon or app-server restarts instances"));
                }
                rt.restart_instance(&p.instance).await?;
                Ok(json!({"instance": p.instance}))
            }
            "routes/list" | "endpoints/list" => Ok(json!({"routes": rt.routes().await})),
            "endpoints/query" => {
                let q: QueryParams = parse(params)?;
                let routes: Vec<_> = rt.routes().await.into_iter().filter(|r| q.matches(r)).collect();
                Ok(json!({"routes": routes}))
            }
            "endpoints/get" => {
                let p: TargetParams = parse(params)?;
                Ok(json!({"route": rt.resolve(&p.target).await?}))
            }
            "attributes/query" => {
                let p: TargetParams = parse(params)?;
                let (route, attributes) = rt.query_attributes(&p.target).await?;
                Ok(json!({"route": route.local_route_id, "attributes": attributes}))
            }
            "message/dispatch" => {
                let p: DispatchRequest = parse(params)?;
                let (mref, body) = p.message.resolve(p.body)?;
                let origin = match p.origin.as_deref() {
                    None | Some("local") => Origin::Local,
                    // A local client may restrict itself to MCP policy; it can
                    // never claim the cloud origin.
                    Some("mcp") => Origin::Mcp,
                    Some(o) => return Err(RpcError::invalid_params(format!("origin must be \"local\" or \"mcp\", not {o:?}"))),
                };
                Ok(json!(rt.dispatch(&p.target, mref, body, origin, p.timeout_ms).await?))
            }
            "messages/status" => message_status(rt, params),
            m if m.starts_with("cloud/") => self.cloud(m, params).await,
            // A media object a worker stored (`portos-media:<id>` in a
            // `MediaContent` with `responseFormat: URL`).
            "media/get" => {
                let p: MediaGetParams = parse(params)?;
                let store = rt.media().ok_or_else(|| RpcError::new(error_codes::UNSUPPORTED, "this runtime has no media store"))?.clone();
                let (object, bytes) = tokio::task::spawn_blocking(move || store.get(&p.media_id))
                    .await
                    .map_err(|e| RpcError::internal(format!("media store task failed: {e}")))??;
                let mut v = serde_json::to_value(object).map_err(|e| RpcError::internal(e.to_string()))?;
                v["data"] = json!(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes));
                Ok(v)
            }
            other => Err(RpcError::method_not_found(other)),
        }
    }

    /// `daemon/diagnostics`: the checks `portos doctor` makes, and what
    /// this runtime sees that the files cannot show: instances that failed
    /// to start or keep failing, and running the last known good
    /// configuration.
    async fn diagnostics(&self) -> Value {
        use crate::diagnostics::{all_ok, check, offline_checks};
        let rt = &self.runtime;
        let home = rt.home().clone();
        let mut checks = match tokio::task::spawn_blocking(move || offline_checks(&home)).await {
            Ok(checks) => checks,
            Err(e) => vec![check("diagnostics", "fail", format!("the checks did not finish: {e}"))],
        };
        let serving = if rt.is_serving() { "serving (daemon or app-server)" } else { "one-shot runtime" };
        checks.push(check("runtime", "ok", serving));
        if rt.running_last_known_good() {
            checks.push(check("config", "warn", "running the last known good configuration; fix the files and apply them"));
        }
        for i in rt.instances().await {
            if matches!(i.status, InstanceStatus::Degraded | InstanceStatus::Backoff) {
                let status = json!(i.status);
                let why = i.last_error.as_deref().unwrap_or("no error reported");
                checks.push(check("instances", "warn", format!("{}: {} ({why})", i.id, status.as_str().unwrap_or_default())));
            }
        }
        json!({"ok": all_ok(&checks), "checks": checks})
    }

    /// `instances/create`, `instances/update` and `instances/delete`: the
    /// instance file is checked as an apply would check it, then written or
    /// removed. A daemon or app-server applies it before answering.
    async fn edit_instance(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        use portos_config::{create_instance, delete_instance, update_instance_config};
        let rt = &self.runtime;
        let home = rt.home().clone();
        let (instance, file, changed) = match method {
            "instances/create" => {
                let p: CreateInstanceParams = parse(params)?;
                let id = p.instance.clone();
                let file = blocking(move || create_instance(&home, &p.instance, &p.plugin, &p.version, &p.config)).await?;
                (id, file, true)
            }
            "instances/update" => {
                let p: UpdateInstanceParams = parse(params)?;
                let id = p.instance.clone();
                let (file, changed) = blocking(move || update_instance_config(&home, &p.instance, &p.config)).await?;
                (id, file, changed)
            }
            _ => {
                let p: InstanceParams = parse(params)?;
                let id = p.instance.clone();
                (id, blocking(move || delete_instance(&home, &p.instance)).await?, true)
            }
        };
        let applied = changed && rt.is_serving();
        if applied {
            rt.reconcile(None).await.map_err(config_error)?;
        }
        Ok(json!({"instance": instance, "file": file.display().to_string(), "changed": changed, "applied": applied}))
    }

    /// The `plugins/*` methods: installed releases, read and removed from
    /// the home off the async threads.
    async fn plugins(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let rt = &self.runtime;
        match method {
            "plugins/list" => {
                let home = rt.home().clone();
                let plugins = tokio::task::spawn_blocking(move || portos_config::installed_plugins(&home))
                    .await
                    .map_err(|e| RpcError::internal(format!("plugin listing failed: {e}")))?;
                Ok(json!({"plugins": plugins}))
            }
            "plugins/install" => {
                let p: InstallParams = parse(params)?;
                if !p.from.is_absolute() {
                    return Err(RpcError::invalid_params(format!(
                        "`from` must be an absolute path, not {:?}",
                        p.from.display().to_string()
                    )));
                }
                let home = rt.home().clone();
                let r = tokio::task::spawn_blocking(move || portos_config::install_plugin(&home, &p.from, p.force))
                    .await
                    .map_err(|e| RpcError::internal(format!("plugin install failed: {e}")))?
                    .map_err(install_error)?;
                let (signature, key) = r.signature.label();
                Ok(json!({
                    "plugin": r.id, "version": r.version, "path": r.path.display().to_string(), "signature": signature, "key": key,
                    "trust": r.trust.label(),
                }))
            }
            "plugins/versions" => {
                let p: PluginParams = parse(params)?;
                let home = rt.home().clone();
                let versions = tokio::task::spawn_blocking(move || portos_config::plugin_versions(&home, &p.plugin))
                    .await
                    .map_err(|e| RpcError::internal(format!("plugin listing failed: {e}")))?
                    .map_err(release_error)?;
                Ok(json!({"versions": versions}))
            }
            "plugins/remove" => {
                let p: ReleaseParams = parse(params)?;
                // A running worker may still use a release its file has
                // moved off until the next apply.
                let applied = rt.applied_config().await;
                let running: Vec<Value> = applied["instances"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|i| i["instance"]["plugin"] == p.plugin.as_str() && i["instance"]["version"] == p.version.as_str())
                    .map(|i| i["instance"]["id"].clone())
                    .collect();
                if !running.is_empty() {
                    let message = format!("{} {} is used by the applied configuration; apply the change first", p.plugin, p.version);
                    return Err(RpcError::new(error_codes::CONFLICT, message)
                        .with_data("reason", json!("PLUGIN_IN_USE"))
                        .with_data("instances", json!(running)));
                }
                let home = rt.home().clone();
                let (plugin, version) = (p.plugin.clone(), p.version.clone());
                let dir = tokio::task::spawn_blocking(move || portos_config::remove_plugin(&home, &plugin, &version))
                    .await
                    .map_err(|e| RpcError::internal(format!("plugin removal failed: {e}")))?
                    .map_err(release_error)?;
                Ok(json!({"plugin": p.plugin, "version": p.version, "path": dir.display().to_string(), "removed": true}))
            }
            other => Err(RpcError::method_not_found(other)),
        }
    }

    /// The `cloud/*` methods.
    async fn cloud(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let rt = &self.runtime;
        match method {
            // The stored link, and on a daemon or embedded app-server the
            // connection it holds.
            "cloud/status" => self.cloud_status().await,
            "cloud/unlink" => {
                // A link still waiting for approval is abandoned first, so
                // it cannot store a grant after this returns.
                rt.linker().cancel().await;
                let endpoints = portos_cloud::Endpoints::from_config(&rt.device_client().await?)?;
                // A held connection unlinks through its client, which stops
                // taking remote commands before the link is removed.
                let u = match rt.connection().unlink().await {
                    Some(unlinked) => {
                        // Whatever else the home holds for the link goes too.
                        portos_cloud::forget(rt.home())?;
                        unlinked?
                    }
                    None => portos_cloud::unlink_home(rt.home(), &portos_cloud::HttpsClient::new()?, &endpoints).await?,
                };
                Ok(json!({"linked": false, "wasLinked": u.was_linked, "revokedAtServer": u.revoked_at_server}))
            }
            "cloud/publication/update" => {
                let p: PublicationParams = parse(params)?;
                let desired = rt.validate().await.map_err(config_error)?;
                let instance = desired
                    .instances
                    .get(&p.instance)
                    .ok_or_else(|| RpcError::new(error_codes::NOT_FOUND, format!("no instance {:?}", p.instance)))?;
                let changed = portos_config::set_instance_publish(&instance.file, p.publish)
                    .map_err(|e| RpcError::internal(format!("cannot update {}: {e}", instance.file.display())))?;
                // A running daemon applies it now, so unpublishing takes
                // effect before this returns; a one-shot has nothing running.
                let running = rt.instances().await.iter().any(|i| i.id == p.instance);
                if changed && running {
                    rt.reconcile(None).await.map_err(config_error)?;
                }
                Ok(json!({"instance": p.instance, "publish": p.publish, "changed": changed}))
            }
            // Device code (the default): returns the code at once; the
            // runtime polls in the background, so this is for a daemon or an
            // embedded app-server. Browser: returns the authorize URL; the
            // caller runs the loopback listener and hands the callback to
            // `cloud/link/complete`. `portos cloud link --device` without a
            // daemon runs the device-code flow itself.
            "cloud/link" => {
                let p: LinkParams = parse(params)?;
                let device_client = rt.device_client().await?;
                match (p.mode.as_deref(), p.redirect_port) {
                    (None | Some("device"), None) => {
                        let weak = std::sync::Arc::downgrade(rt);
                        rt.linker().start(rt.home(), &device_client, move || restart_connection(&weak)).await
                    }
                    (Some("browser"), Some(port)) if port != 0 => rt.linker().start_browser(rt.home(), &device_client, port).await,
                    (Some("browser"), _) => Err(RpcError::invalid_params("a browser link needs the listener's redirectPort (1-65535)")),
                    (None | Some("device"), Some(_)) => Err(RpcError::invalid_params("redirectPort is only for mode \"browser\"")),
                    (Some(other), _) => Err(RpcError::invalid_params(format!("mode must be \"device\" or \"browser\", not {other:?}"))),
                }
            }
            // The browser link's callback, from the process that ran the
            // listener: checks `state`, redeems the code, and answers with
            // `cloud/status` once linked.
            "cloud/link/complete" => {
                let callback: crate::cloud::Callback = parse(params)?;
                let device_client = rt.device_client().await?;
                let weak = std::sync::Arc::downgrade(rt);
                rt.linker().complete(rt.home(), &device_client, callback, move || restart_connection(&weak)).await?;
                self.cloud_status().await
            }
            other => Err(RpcError::method_not_found(other)),
        }
    }
}

impl LocalApi {
    /// `cloud/status`: the stored link, and on a daemon or embedded
    /// app-server the connection it holds; while unlinked, the waiting link
    /// or why the last one failed.
    async fn cloud_status(&self) -> Result<Value, RpcError> {
        let rt = &self.runtime;
        let mut status = portos_cloud::stored_status(rt.home())?;
        if let (Some(connection), Some(fields)) = (rt.connection().status(rt).await, status.as_object_mut())
            && fields.get("linked") == Some(&Value::Bool(true))
        {
            fields.insert("connection".into(), json!(connection));
            if connection == "online" {
                fields.insert("state".into(), json!("linked-online"));
            }
        }
        if status["linked"] == false
            && let (Some(extra), Some(fields)) = (rt.linker().status().await, status.as_object_mut())
        {
            fields.extend(extra.as_object().cloned().unwrap_or_default());
        }
        Ok(status)
    }
}

/// After a new link: the cloud connection starts again with it.
fn restart_connection(weak: &std::sync::Weak<crate::Runtime>) {
    if let Some(rt) = weak.upgrade() {
        tokio::spawn(async move { rt.connection().restart(&rt).await });
    }
}

/// `cloud/link` parameters.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LinkParams {
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    redirect_port: Option<u16>,
}

impl Handler for LocalApi {
    fn request(&self, peer: Peer, method: String, params: Value) -> BoxFuture<Result<Value, RpcError>> {
        let api = self.clone();
        Box::pin(async move {
            match method.as_str() {
                "events/subscribe" => return api.subscribe(peer, params),
                "logs/subscribe" => return api.subscribe_logs(peer, params),
                _ => {}
            }
            api.call(&method, params).await
        })
    }
}

fn parse<T: for<'de> Deserialize<'de>>(params: Value) -> Result<T, RpcError> {
    let params = if params.is_null() { json!({}) } else { params };
    serde_json::from_value(params).map_err(|e| RpcError::invalid_params(e.to_string()))
}

fn issues_json(issues: &portos_config::ConfigIssues) -> Value {
    json!(issues.0.iter().map(|i| json!({"file": i.file.display().to_string(), "message": i.message})).collect::<Vec<_>>())
}

fn config_error(issues: portos_config::ConfigIssues) -> RpcError {
    RpcError::new(error_codes::INVALID_CONFIG, "configuration is invalid; nothing was changed").with_data("issues", issues_json(&issues))
}

/// Runs an instance file edit off the async threads.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, portos_config::InstanceEditError> + Send + 'static,
) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| RpcError::internal(format!("instance file task failed: {e}")))?
        .map_err(instance_edit_error)
}

/// An instance file was not written or removed; nothing was changed.
fn instance_edit_error(e: portos_config::InstanceEditError) -> RpcError {
    use portos_config::InstanceEditError as E;
    match e {
        E::InvalidName(_) | E::BadConfig(_) => RpcError::invalid_params(e.to_string()),
        E::Exists { .. } => RpcError::new(error_codes::CONFLICT, e.to_string()).with_data("reason", json!("INSTANCE_EXISTS")),
        E::NotFound { .. } => RpcError::new(error_codes::NOT_FOUND, e.to_string()),
        E::Invalid(issues) => RpcError::new(error_codes::INVALID_CONFIG, "the instance would not be valid; nothing was changed")
            .with_data("issues", issues_json(&issues)),
        E::Unreadable { .. } => RpcError::new(error_codes::INVALID_CONFIG, e.to_string()),
        E::Io { .. } => RpcError::internal(e.to_string()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubscribeParams {
    /// Only these event types; all when absent.
    #[serde(default)]
    types: Option<Vec<String>>,
}

/// `logs/subscribe` takes no parameters yet.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LogSubscribeParams {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnsubscribeParams {
    subscription: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateInstanceParams {
    instance: String,
    plugin: String,
    version: String,
    #[serde(default)]
    config: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateInstanceParams {
    instance: String,
    config: Value,
}

/// A plugin release could not be listed or removed; nothing was changed.
fn install_error(e: portos_config::InstallPluginError) -> RpcError {
    use portos_config::InstallPluginError as E;
    match &e {
        E::Invalid { .. } => RpcError::invalid_params(e.to_string()),
        E::Exists { .. } => {
            RpcError::new(error_codes::CONFLICT, format!("{e}; pass force to replace it")).with_data("reason", json!("PLUGIN_INSTALLED"))
        }
        E::Io { .. } => RpcError::internal(e.to_string()),
    }
}

fn release_error(e: portos_config::RemovePluginError) -> RpcError {
    use portos_config::RemovePluginError as E;
    match &e {
        E::InvalidName(_) => RpcError::invalid_params(e.to_string()),
        E::NotInstalled { .. } => RpcError::new(error_codes::NOT_FOUND, e.to_string()),
        E::InUse { instances, .. } => RpcError::new(error_codes::CONFLICT, e.to_string())
            .with_data("reason", json!("PLUGIN_IN_USE"))
            .with_data("instances", json!(instances)),
        E::Unreadable { .. } => RpcError::new(error_codes::INVALID_CONFIG, e.to_string()),
        E::Io { .. } => RpcError::internal(e.to_string()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginParams {
    plugin: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallParams {
    /// A release directory on this computer.
    from: std::path::PathBuf,
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseParams {
    plugin: String,
    version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstanceParams {
    instance: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MediaGetParams {
    /// The ID or its `portos-media:` URL.
    media_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicationParams {
    instance: String,
    publish: bool,
}

/// `messages/status`: the commands the runtime ran lately, or one of them.
fn message_status(rt: &Runtime, params: Value) -> Result<Value, RpcError> {
    let p: MessageStatusParams = parse(params)?;
    match p.dispatch_id {
        Some(id) => rt
            .command_status(&id)
            .map(|c| json!(c))
            .ok_or_else(|| RpcError::new(error_codes::NOT_FOUND, format!("no recent command has the dispatch ID {id:?}"))),
        None => Ok(json!({"messages": rt.recent_commands()})),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MessageStatusParams {
    #[serde(default)]
    dispatch_id: Option<String>,
}

#[derive(Deserialize)]
struct TargetParams {
    target: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct QueryParams {
    /// Case-insensitive substring of the display name, route ID or instance.
    query: Option<String>,
    /// Interface name, short (`power`) or full namespace.
    interface: Option<String>,
}

impl QueryParams {
    fn matches(&self, r: &portos_domain::Route) -> bool {
        let text_ok = self.query.as_ref().is_none_or(|q| {
            let q = q.to_lowercase();
            [&r.display_name, &r.local_route_id, &r.instance_id].iter().any(|s| s.to_lowercase().contains(&q))
        });
        let iface_ok = self
            .interface
            .as_ref()
            .is_none_or(|i| r.interfaces.iter().any(|x| x.name == *i || x.name.rsplit('/').next() == Some(i.as_str())));
        text_ok && iface_ok
    }
}

/// `message` is either `"power/turn-off"` or a full canonical message.
#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum MessageInput {
    Ref(String),
    Full(Message),
}

impl MessageInput {
    pub(crate) fn resolve(self, body: Option<Value>) -> Result<(MessageRef, Value), RpcError> {
        match self {
            MessageInput::Ref(s) => {
                let r = MessageRef::parse(&s).map_err(|e| RpcError::invalid_params(e.to_string()))?;
                Ok((r, body.unwrap_or_else(|| json!({}))))
            }
            MessageInput::Full(m) => Ok((
                MessageRef { namespace: m.header.namespace, name: m.header.name, version: Some(m.header.version) },
                if m.body.is_null() { body.unwrap_or_else(|| json!({})) } else { m.body },
            )),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DispatchRequest {
    target: String,
    message: MessageInput,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    /// `"local"` (default) or `"mcp"`.
    #[serde(default)]
    origin: Option<String>,
}
