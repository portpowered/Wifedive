//! The runtime as the device client's local dispatcher (architecture plan
//! §8): a remote command takes the same path as a local one, through the
//! route's lane and the same policy, with the cloud origin. Publication and
//! `[desktop] remote_control` are decided here, by the runtime, never by
//! the cloud.

use std::collections::BTreeMap;
use std::sync::Arc;

use portos_domain::{CAPABILITY_PREFIX, MessageRef, Route, catalog};
use portos_jsonrpc::{RpcError, error_codes};
use serde_json::{Map, Value, json};

use crate::{Origin, Runtime};

/// Where a worker's `message/publish` goes: [`Runtime::publish_event`].
pub struct RuntimeEvents(pub std::sync::Weak<Runtime>);

impl portos_plugin_host::EventPublisher for RuntimeEvents {
    fn publish(
        &self,
        instance_id: String,
        native_id: String,
        name: String,
        body: Value,
    ) -> portos_jsonrpc::BoxFuture<Result<(), RpcError>> {
        let rt = self.0.clone();
        Box::pin(async move {
            let rt = rt.upgrade().ok_or_else(|| RpcError::new(error_codes::UNAVAILABLE, "the runtime is shutting down"))?;
            rt.publish_event(&instance_id, &native_id, name, body).await
        })
    }
}

/// [`portos_cloud::LocalDispatch`] for a [`Runtime`].
#[derive(Clone)]
pub struct CloudDispatch(pub Arc<Runtime>);

impl portos_cloud::LocalDispatch for CloudDispatch {
    /// Dispatches a command from Port OS Cloud. A command the route answers
    /// with no response message of its own gets the resulting state of the
    /// command's interface in a `state` list (`interface/attribute` names
    /// and values), read from the worker after the command, which Port OS
    /// Cloud takes as the reply.
    async fn dispatch(&self, route: &str, message: &str, body: Value) -> Result<Value, RpcError> {
        // The cloud addresses routes by the ID they were declared with only:
        // a display name or native ID could match a different route after a
        // local edit.
        let local = self
            .0
            .routes()
            .await
            .into_iter()
            .map(|r| r.local_route_id)
            .find(|id| cloud_route_id(id) == route)
            .ok_or_else(|| RpcError::new(error_codes::NOT_FOUND, format!("no route with the ID {route:?}")))?;
        let message = MessageRef::parse(message).map_err(|e| RpcError::invalid_params(e.to_string()))?;
        let interface = message.namespace.clone();
        let report = self.0.dispatch(&local, message, body, Origin::Cloud, None).await?;
        let mut value = serde_json::to_value(&report).map_err(|e| RpcError::internal(e.to_string()))?;
        if report.response.is_none() {
            // The command was applied; a failed read only makes the state
            // older, so the last known values stand in for it.
            let (attributes, sampled_at) = match self.0.query_attributes(&local).await {
                Ok((_, attributes)) => {
                    let now = crate::runtime::now_rfc3339();
                    let times = attributes.keys().map(|k| (k.clone(), now.clone())).collect();
                    (attributes, times)
                }
                Err(e) => {
                    tracing::debug!(error = %e.message, "cannot read the state after a cloud command; sending the last known state");
                    (report.route.attributes.clone(), self.0.attribute_read_times(&report.route).await)
                }
            };
            value["state"] = Value::Array(interface_state(&report.route, &interface, &attributes, &sampled_at));
        }
        Ok(value)
    }
}

/// The catalog attributes of one of `route`'s interfaces among
/// `attributes`, as `{name: "interface/attribute", value, sampledAt}`, with
/// `sampledAt` (when the value was read) from `sampled_at` where it has one.
fn interface_state(route: &Route, interface: &str, attributes: &Map<String, Value>, sampled_at: &BTreeMap<String, String>) -> Vec<Value> {
    let interfaces: Vec<&str> = route.interfaces.iter().map(|i| i.name.as_str()).collect();
    let wanted = interface.strip_prefix(CAPABILITY_PREFIX).unwrap_or(interface);
    attributes
        .iter()
        .filter(|(name, _)| catalog::interface_of(interfaces.iter().copied(), name) == Some(wanted))
        .map(|(name, value)| {
            let mut item = json!({"name": format!("{wanted}/{}", name.split_once('/').map_or(name.as_str(), |(_, a)| a)), "value": value});
            if let Some(at) = sampled_at.get(name) {
                item["sampledAt"] = json!(at);
            }
            item
        })
        .collect()
}

/// The ID Port OS Cloud knows a route by. It admits route IDs of
/// `[A-Za-z0-9][A-Za-z0-9._:-]{0,127}`: a local route ID that fits is used
/// as it is, and any other (one whose native ID has a `/`, or is too long)
/// becomes `h:` and part of its SHA-256 digest, as stable as the local ID.
pub(crate) fn cloud_route_id(local: &str) -> String {
    use sha2::Digest;
    use std::fmt::Write;
    let fits = local.len() <= 128
        && local.starts_with(|c: char| c.is_ascii_alphanumeric())
        && local.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'));
    if fits {
        return local.to_owned();
    }
    let digest = sha2::Sha256::digest(local.as_bytes());
    digest[..20].iter().fold(String::from("h:"), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// A link to Port OS Cloud run by a long-lived runtime (daemon or embedded
/// app-server) for a local client such as the app (architecture plan §8,
/// M13). One link waits at a time, of either kind:
///
/// - **Device code**: `cloud/link` starts it and returns the code at once,
///   the runtime polls the token service in the background, and
///   `cloud/status` shows `linking` until the grant is stored. Asking again
///   returns the same code.
/// - **Browser**: `cloud/link {mode: "browser", redirectPort}` makes a
///   fresh DPoP key, the PKCE verifier and `state`, keeps them here, and
///   returns the authorize URL. The in-session process that asked runs the
///   one-shot loopback listener and hands the callback to
///   `cloud/link/complete`, which checks `state` and redeems the code. The
///   runtime runs no listener.
///
/// Starting a link of either kind replaces a waiting one of the other kind,
/// and a new browser link replaces a waiting browser link.
pub struct Linker {
    state: Arc<tokio::sync::Mutex<LinkState>>,
    stop: tokio_util::sync::CancellationToken,
}

enum LinkState {
    Idle,
    /// A device-code link, polled in the background.
    Pending {
        view: Value,
        cancel: tokio_util::sync::CancellationToken,
    },
    /// A browser link waiting for its callback.
    Browser {
        link: Box<portos_cloud::BrowserLink>,
        view: Value,
    },
    /// A browser link's code being redeemed.
    Redeeming {
        view: Value,
        cancel: tokio_util::sync::CancellationToken,
    },
    Failed(RpcError),
}

impl LinkState {
    /// Abandons a waiting link of either kind.
    fn abandon(&mut self) -> bool {
        match std::mem::replace(self, Self::Idle) {
            Self::Pending { cancel, .. } | Self::Redeeming { cancel, .. } => {
                cancel.cancel();
                true
            }
            Self::Browser { .. } => true,
            Self::Idle => false,
            failed @ Self::Failed(_) => {
                *self = failed;
                false
            }
        }
    }

    /// A browser link that has waited too long becomes `LINK_EXPIRED`.
    fn expire(&mut self, now: u64) {
        if let Self::Browser { link, .. } = self
            && now >= link.expires_at()
        {
            *self = Self::Failed(link_expired());
        }
    }
}

/// What a browser sign-in's callback carried, for `cloud/link/complete`.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Callback {
    #[serde(default)]
    pub code: Option<String>,
    pub state: String,
    /// An OAuth error instead of a code, such as `access_denied`.
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_description: Option<String>,
}

fn no_pending_link() -> RpcError {
    RpcError::new(
        error_codes::NOT_FOUND,
        "no browser sign-in is waiting for this callback (Port OS restarted, or the sign-in was cancelled or replaced); sign in again",
    )
    .with_data("reason", json!("NO_PENDING_LINK"))
}

/// The link was cancelled, replaced or shut down while its code was on its
/// way to Port OS Cloud: the code may have been redeemed (and a device
/// authorization made) with nothing stored here.
fn link_interrupted() -> RpcError {
    RpcError::new(
        error_codes::OUTCOME_UNKNOWN,
        "the sign-in was cancelled or replaced while Port OS Cloud was finishing it; it may or may not have completed: check `portos cloud status`, then sign in again",
    )
    .with_data("reason", json!("LINK_INTERRUPTED"))
}

fn state_mismatch() -> RpcError {
    RpcError::new(error_codes::DENIED, "the sign-in callback does not belong to this sign-in (its state does not match); sign in again")
        .with_data("reason", json!("STATE_MISMATCH"))
}

fn link_expired() -> RpcError {
    RpcError::new(error_codes::TIMEOUT, "the browser sign-in was not finished within 10 minutes; sign in again")
        .with_data("reason", json!("LINK_EXPIRED"))
}

impl Default for Linker {
    fn default() -> Self {
        Self { state: Arc::new(tokio::sync::Mutex::new(LinkState::Idle)), stop: tokio_util::sync::CancellationToken::new() }
    }
}

impl Drop for Linker {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

fn already_linked(home: &portos_config::Home) -> Result<(), RpcError> {
    if portos_cloud::stored_status(home)?["linked"] == true {
        return Err(RpcError::new(
            error_codes::CONFLICT,
            "this computer is already linked to Port OS Cloud; unlink it first to link it again",
        )
        .with_data("reason", serde_json::json!("ALREADY_LINKED")));
    }
    Ok(())
}

impl Linker {
    /// Starts a device-code link for `home`, or returns the one already
    /// waiting. A waiting browser link is abandoned. `on_linked` runs once
    /// the grant is stored.
    pub async fn start(
        &self,
        home: &portos_config::Home,
        device_client: &portos_config::model::DeviceClientSection,
        on_linked: impl FnOnce() + Send + 'static,
    ) -> Result<Value, RpcError> {
        let mut state = self.state.lock().await;
        if let LinkState::Pending { view, .. } = &*state {
            return Ok(view.clone());
        }
        already_linked(home)?;
        state.abandon();
        // A link that cannot start (no network, a refused request) is the
        // last failure too, for `cloud/status`.
        let started = async {
            let endpoints = portos_cloud::Endpoints::from_config(device_client)?;
            let http = portos_cloud::HttpsClient::new()?;
            let key = portos_cloud::DpopKey::generate().map_err(RpcError::internal)?;
            let auth = portos_cloud::start(&http, &endpoints, &key).await?;
            Ok::<_, RpcError>((endpoints, http, key, auth))
        };
        let (endpoints, http, key, auth) = match started.await {
            Ok(started) => started,
            Err(e) => {
                *state = LinkState::Failed(e.clone());
                return Err(e);
            }
        };
        let view = serde_json::json!({
            "linked": false,
            "state": "linking",
            "mode": "device",
            "userCode": auth.user_code,
            "verificationUri": auth.verification_uri,
            "verificationUriComplete": auth.verification_uri_complete,
            "expiresAt": portos_cloud::unix_now() + auth.expires_in,
        });
        let cancel = self.stop.child_token();
        *state = LinkState::Pending { view: view.clone(), cancel: cancel.clone() };
        let (shared, home) = (self.state.clone(), home.clone());
        tokio::spawn(async move {
            let outcome = tokio::select! {
                () = cancel.cancelled() => return,
                r = portos_cloud::poll(&http, &endpoints, &key, &auth) => r,
            };
            let mut state = shared.lock().await;
            // An unlink that cancelled the link while the reply was on its
            // way wins: nothing is stored.
            if cancel.is_cancelled() {
                return;
            }
            *state = finish(&home, outcome.map(|reply| (reply, key)), on_linked);
        });
        Ok(view)
    }

    /// Starts a browser link whose callback comes to
    /// `http://127.0.0.1:<redirect_port>/callback`, replacing any waiting
    /// link, and returns the authorize URL to open. Nothing is sent to Port
    /// OS Cloud until the callback's code is redeemed.
    pub async fn start_browser(
        &self,
        home: &portos_config::Home,
        device_client: &portos_config::model::DeviceClientSection,
        redirect_port: u16,
    ) -> Result<Value, RpcError> {
        let mut state = self.state.lock().await;
        already_linked(home)?;
        let endpoints = portos_cloud::Endpoints::from_config(device_client)?;
        let link = portos_cloud::BrowserLink::new(redirect_port, portos_cloud::unix_now())?;
        state.abandon();
        let view = serde_json::json!({
            "linked": false,
            "state": "linking",
            "mode": "browser",
            "authorizeUrl": link.authorize_url(&endpoints),
            "expiresAt": link.expires_at(),
        });
        *state = LinkState::Browser { link: Box::new(link), view: view.clone() };
        Ok(view)
    }

    /// Finishes the waiting browser link with its callback: the `state`
    /// must match, then the code is redeemed with the link's verifier and
    /// key and the grant stored; `on_linked` runs after. A callback with an
    /// error, a wrong `state` or after the link expired ends the link.
    /// Without a waiting browser link it is `NO_PENDING_LINK`.
    pub async fn complete(
        &self,
        home: &portos_config::Home,
        device_client: &portos_config::model::DeviceClientSection,
        callback: Callback,
        on_linked: impl FnOnce() + Send + 'static,
    ) -> Result<(), RpcError> {
        let (link, cancel) = {
            let mut state = self.state.lock().await;
            state.expire(portos_cloud::unix_now());
            let (link, view) = match std::mem::replace(&mut *state, LinkState::Idle) {
                LinkState::Browser { link, view } => (link, view),
                LinkState::Failed(e) if e.data.as_ref().is_some_and(|d| d["reason"] == "LINK_EXPIRED") => {
                    *state = LinkState::Failed(e.clone());
                    return Err(e);
                }
                // Nothing waits (Port OS restarted, or the link was
                // cancelled or finished): `cloud/status` says so too, so the
                // window that started it can show why.
                LinkState::Idle => {
                    *state = LinkState::Failed(no_pending_link());
                    return Err(no_pending_link());
                }
                other => {
                    *state = other;
                    return Err(no_pending_link());
                }
            };
            let mut failed = |e: RpcError| {
                *state = LinkState::Failed(e.clone());
                Err(e)
            };
            if callback.state != link.state {
                return failed(state_mismatch());
            }
            if let Some(error) = &callback.error {
                return failed(portos_cloud::callback_error(error, callback.error_description.as_deref()));
            }
            if callback.code.as_deref().is_none_or(str::is_empty) {
                // Not a callback a token service sends; the link stays.
                *state = LinkState::Browser { link, view };
                return Err(RpcError::invalid_params("a callback needs a code or an error"));
            }
            let cancel = self.stop.child_token();
            *state = LinkState::Redeeming { view, cancel: cancel.clone() };
            (link, cancel)
        };
        let code = callback.code.unwrap_or_default();
        let redeemed = async {
            let endpoints = portos_cloud::Endpoints::from_config(device_client)?;
            let http = portos_cloud::HttpsClient::new()?;
            portos_cloud::exchange_code(&http, &endpoints, &link, &code).await
        };
        // Once the code may have been sent, a cancel cannot say nothing
        // happened: the token service may have redeemed it.
        let outcome = tokio::select! {
            () = cancel.cancelled() => return Err(link_interrupted()),
            r = redeemed => r,
        };
        let mut state = self.state.lock().await;
        // An unlink or a new link that replaced this one while the reply
        // was on its way wins: nothing is stored.
        if cancel.is_cancelled() {
            return Err(link_interrupted());
        }
        let failure = outcome.as_ref().err().cloned();
        *state = finish(home, outcome.map(|reply| (reply, link.key.clone())), on_linked);
        failure.map_or(Ok(()), Err)
    }

    /// Fields `cloud/status` adds while unlinked: the waiting link (its
    /// code, or its authorize URL), or why the last link failed (or could
    /// not start).
    pub async fn status(&self) -> Option<Value> {
        let mut state = self.state.lock().await;
        state.expire(portos_cloud::unix_now());
        match &*state {
            LinkState::Idle => None,
            LinkState::Pending { view, .. } | LinkState::Browser { view, .. } | LinkState::Redeeming { view, .. } => Some(view.clone()),
            LinkState::Failed(e) => Some(serde_json::json!({"lastLinkError": e})),
        }
    }

    /// Abandons a waiting link and forgets a failed one. True if a link was
    /// waiting.
    pub async fn cancel(&self) -> bool {
        let mut state = self.state.lock().await;
        let was_pending = state.abandon();
        *state = LinkState::Idle;
        was_pending
    }

    /// Makes the waiting browser link `secs` older, for expiry tests.
    #[cfg(test)]
    pub(crate) async fn age_browser_link(&self, secs: u64) {
        if let LinkState::Browser { link, .. } = &mut *self.state.lock().await {
            link.created_at -= secs;
        }
    }
}

/// Stores the grant a link got, bound to its key, and runs `on_linked`; or
/// keeps why it failed, for `cloud/status`. The state the link ends in.
fn finish(
    home: &portos_config::Home,
    outcome: Result<(portos_cloud::TokenReply, portos_cloud::DpopKey), RpcError>,
    on_linked: impl FnOnce(),
) -> LinkState {
    let stored = outcome.and_then(|(reply, key)| {
        use portos_cloud::GrantStore;
        let grant = portos_cloud::Grant::new(&reply, &key, portos_cloud::unix_now());
        portos_cloud::FileGrantStore::new(home).save(&grant)
    });
    match stored {
        Ok(()) => {
            tracing::info!("linked to Port OS Cloud");
            on_linked();
            LinkState::Idle
        }
        Err(e) => {
            tracing::warn!(error = %e.message, "the Port OS Cloud link did not complete");
            LinkState::Failed(e)
        }
    }
}

type DeviceClient = portos_cloud::Client<portos_cloud::WsGateway, portos_cloud::HttpsClient, portos_cloud::FileGrantStore, CloudDispatch>;

/// The connection to the Port OS device gateway (architecture plan §8,
/// §11a). Only a long-running runtime (daemon or embedded app-server)
/// holds it, and only while the computer is linked and `[device_client]
/// enabled` is true: a one-shot run never connects, because a second
/// socket for the same link would replace the daemon's. Local control
/// never waits for it.
#[derive(Default)]
pub struct Connection {
    held: std::sync::atomic::AtomicBool,
    running: tokio::sync::Mutex<Option<Running>>,
}

struct Running {
    client: Arc<DeviceClient>,
    stop: tokio_util::sync::CancellationToken,
    task: tokio::task::JoinHandle<()>,
    /// The settings it runs with; a change restarts it.
    config: portos_config::model::DeviceClientSection,
}

impl Running {
    async fn stop(self) {
        self.stop.cancel();
        let _ = self.task.await;
    }
}

/// The connection's settings when the accepted configuration enables the
/// device client and the home is linked.
async fn wanted(rt: &Runtime) -> Option<portos_config::model::DeviceClientSection> {
    let config = rt.config().await?;
    let linked = portos_cloud::stored_status(rt.home()).ok()?["linked"] == true;
    (config.device_client.enabled && linked).then_some(config.device_client)
}

fn state_name(state: portos_cloud::State) -> &'static str {
    use portos_cloud::State;
    match state {
        State::Unlinked => "unlinked",
        State::LinkedOffline | State::Backoff => "offline",
        State::Connecting => "connecting",
        State::Online => "online",
        State::Revoked => "revoked",
        State::Refused => "refused",
    }
}

impl Connection {
    /// Lets this runtime hold the connection; then [`sync`](Self::sync).
    /// Whether a daemon or app-server called [`hold`](Self::hold).
    pub fn is_held(&self) -> bool {
        self.held.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub async fn hold(&self, rt: &Arc<Runtime>) {
        self.held.store(true, std::sync::atomic::Ordering::SeqCst);
        self.sync(rt).await;
    }

    /// Starts, stops or restarts the connection to match the link and the
    /// configuration. A connection that ended by itself (revoked, refused)
    /// stays ended until the settings or the link change.
    pub async fn sync(&self, rt: &Arc<Runtime>) {
        if !self.held.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let mut running = self.running.lock().await;
        let wanted = wanted(rt).await;
        if running.as_ref().is_some_and(|r| wanted.as_ref() != Some(&r.config))
            && let Some(r) = running.take()
        {
            r.stop().await;
            tracing::info!("disconnected from Port OS Cloud");
        }
        if running.is_none()
            && let Some(config) = wanted
        {
            match start(rt, config) {
                Ok(r) => *running = Some(r),
                Err(e) => tracing::warn!(error = %e.message, "cannot start the Port OS Cloud connection"),
            }
        }
    }

    /// Restarts it, for a new link.
    pub async fn restart(&self, rt: &Arc<Runtime>) {
        if let Some(r) = self.running.lock().await.take() {
            r.stop().await;
        }
        self.sync(rt).await;
    }

    /// Unlinks through the running client, which closes the connection
    /// first; `None` when none is running.
    pub async fn unlink(&self) -> Option<Result<portos_cloud::Unlinked, RpcError>> {
        let r = self.running.lock().await.take()?;
        let unlinked = r.client.unlink().await;
        r.stop().await;
        Some(unlinked)
    }

    /// Queues an event in the running client's outbox, which stores it
    /// before this returns. Without a running client (not linked, the
    /// device client off, or a one-shot run) nothing would deliver it, so
    /// it is refused rather than kept.
    pub async fn publish(&self, event: portos_cloud::Event) -> Result<(), RpcError> {
        let running = self.running.lock().await;
        let Some(r) = running.as_ref() else {
            return Err(RpcError::new(
                error_codes::UNAVAILABLE,
                "this runtime holds no Port OS Cloud connection (not linked, [device_client] off, or a one-shot run); the event was not kept",
            )
            .with_data("reason", serde_json::json!("NOT_CONNECTED")));
        };
        r.client.publish(event)
    }

    /// Stops it for good (runtime shutdown).
    pub async fn stop(&self) {
        self.held.store(false, std::sync::atomic::Ordering::SeqCst);
        if let Some(r) = self.running.lock().await.take() {
            r.stop().await;
        }
    }

    /// The `connection` field of `cloud/status`: `None` when this runtime
    /// does not hold one (a one-shot run).
    pub async fn status(&self, rt: &Runtime) -> Option<&'static str> {
        if !self.held.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        if let Some(r) = self.running.lock().await.as_ref() {
            return Some(state_name(*r.client.state().borrow()));
        }
        let enabled = rt.config().await.is_some_and(|c| c.device_client.enabled);
        Some(if enabled { "offline" } else { "disabled" })
    }
}

fn start(rt: &Arc<Runtime>, config: portos_config::model::DeviceClientSection) -> Result<Running, RpcError> {
    let home = rt.home();
    let endpoints = portos_cloud::Endpoints::from_config(&config)?;
    let gateway = portos_cloud::WsGateway::from_config(&config)?;
    let tokens =
        Arc::new(portos_cloud::Tokens::open(portos_cloud::HttpsClient::new()?, endpoints, portos_cloud::FileGrantStore::new(home))?);
    let replay = portos_cloud::ReplayGuard::open(home)?;
    let outbox = portos_cloud::Outbox::open(home, portos_cloud::OutboxLimits::default())?;
    let pairing = pairing(rt.installation_id(), &config.device_plugin_id, computer_name());
    let client = Arc::new(portos_cloud::Client::new(gateway, tokens, CloudDispatch(rt.clone()), replay, outbox).with_pairing(pairing));
    let stop = tokio_util::sync::CancellationToken::new();
    let task = {
        let (client, stop) = (client.clone(), stop.clone());
        // Subscribed before the client runs, so no change is missed between
        // the first snapshot and the first event.
        let forward =
            forward_events(Arc::downgrade(rt), rt.subscribe_shared(), rt.subscribe_routes(), client.state(), client.clone(), stop.clone());
        tokio::spawn(async move {
            tokio::join!(client.run(stop), forward);
        })
    };
    tracing::info!("connecting to Port OS Cloud");
    Ok(Running { client, stop, task, config })
}

/// What pairing with `plugin_id` tells Port OS Cloud (`None` when
/// `[device_client] device_plugin_id` is empty): the installation ID, the
/// computer's name cut to 64 characters, and the model.
fn pairing(installation_id: &str, plugin_id: &str, name: Option<String>) -> Option<portos_cloud::Pairing> {
    (!plugin_id.is_empty()).then(|| portos_cloud::Pairing {
        plugin_id: plugin_id.to_owned(),
        device_id: installation_id.to_owned(),
        device_name: name.map(|n| n.trim().chars().take(64).collect::<String>()).filter(|n| !n.is_empty()),
        model: "Port OS Desktop".to_owned(),
    })
}

/// The computer's host name, as the operating system reports it.
fn computer_name() -> Option<String> {
    #[cfg(windows)]
    let name = std::env::var("COMPUTERNAME").ok();
    #[cfg(not(windows))]
    let name = std::fs::read_to_string("/etc/hostname").ok().or_else(|| std::env::var("HOSTNAME").ok());
    name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty())
}

/// Tells Port OS Cloud what this computer shares (architecture plan §8):
/// the shared routes, declared each time the connection comes online and
/// whenever they change; and their attributes, every change as it happens
/// and every declared route's last known values each time the connection
/// comes online or the declaration changes, so the cloud starts from
/// current state rather than from whatever happened while offline. Only
/// the attributes of declared interfaces are sent. The outbox coalesces,
/// so a value is sent once even if both carry it.
async fn forward_events(
    rt: std::sync::Weak<Runtime>,
    mut changes: tokio::sync::broadcast::Receiver<crate::SharedAttributes>,
    mut routes: tokio::sync::watch::Receiver<u64>,
    mut state: tokio::sync::watch::Receiver<portos_cloud::State>,
    client: Arc<DeviceClient>,
    stop: tokio_util::sync::CancellationToken,
) {
    use tokio::sync::broadcast::error::RecvError;
    let mut declared: Option<Declared> = None;
    loop {
        let batch = tokio::select! {
            () = stop.cancelled() => return,
            changed = state.changed() => {
                if changed.is_err() {
                    return;
                }
                if *state.borrow_and_update() != portos_cloud::State::Online {
                    continue;
                }
                let Some(rt) = rt.upgrade() else { return };
                // Declared on every connect, before the state of the routes.
                declared = None;
                declare(&rt, &client, &mut declared).await;
                rt.shared_snapshot().await
            }
            changed = routes.changed() => {
                if changed.is_err() {
                    return;
                }
                routes.borrow_and_update();
                let Some(rt) = rt.upgrade() else { return };
                if !declare(&rt, &client, &mut declared).await {
                    continue;
                }
                rt.shared_snapshot().await
            }
            change = changes.recv() => match change {
                Ok(change) => vec![change],
                // Changes were dropped: the current values replace them.
                Err(RecvError::Lagged(_)) => {
                    let Some(rt) = rt.upgrade() else { return };
                    rt.shared_snapshot().await
                }
                Err(RecvError::Closed) => return,
            },
        };
        let Some(declared) = &declared else { continue };
        for shared in &batch {
            let Some(interfaces) = declared.interfaces.get(&shared.route) else { continue };
            for event in events(shared, &cloud_route_id(&shared.route), interfaces) {
                if let Err(e) = client.publish(event) {
                    tracing::warn!(error = %e.message, "cannot queue an event for Port OS Cloud");
                }
            }
        }
    }
}

/// What Port OS Cloud was last told about the shared routes.
struct Declared {
    routes: Vec<Value>,
    /// The declared interfaces of each declared route (by local route ID),
    /// as full namespaces.
    interfaces: std::collections::HashMap<String, Vec<String>>,
}

/// The most routes one declaration may carry; Port OS Cloud refuses a
/// larger one whole.
const MAX_DECLARED_ROUTES: usize = 32;

/// Queues the declaration of the shared routes when it differs from the
/// last one queued (`None`: none since the connection came online), and
/// says whether it did. A route left out of a declaration is not removed
/// from Port OS Cloud, so an empty one is not sent. Past
/// [`MAX_DECLARED_ROUTES`], the rest are left out with a warning.
async fn declare(rt: &Runtime, client: &DeviceClient, last: &mut Option<Declared>) -> bool {
    let mut declared: Vec<(String, Value)> =
        rt.shared_routes().await.iter().filter_map(|r| Some((r.local_route_id.clone(), declaration(r)?))).collect();
    if declared.len() > MAX_DECLARED_ROUTES {
        tracing::warn!(
            shared = declared.len(),
            declared = MAX_DECLARED_ROUTES,
            "more devices are shared than Port OS Cloud takes from one computer; the rest are not declared"
        );
        declared.truncate(MAX_DECLARED_ROUTES);
    }
    let routes: Vec<Value> = declared.iter().map(|(_, r)| r.clone()).collect();
    if routes.is_empty() || last.as_ref().is_some_and(|d| d.routes == routes) {
        return false;
    }
    let interfaces = declared
        .into_iter()
        .map(|(id, r)| {
            let names = r["interfaces"].as_array().into_iter().flatten().filter_map(|i| i["name"].as_str().map(str::to_owned)).collect();
            (id, names)
        })
        .collect();
    let event = portos_cloud::Event::Routes { device: rt.installation_id().to_owned(), routes: routes.clone() };
    match client.publish(event) {
        Ok(()) => {
            *last = Some(Declared { routes, interfaces });
            true
        }
        Err(e) => {
            tracing::warn!(error = %e.message, "cannot queue the route declaration for Port OS Cloud");
            false
        }
    }
}

/// A profile of the backend's Port OS Device plugin: the ontological types
/// and capability interfaces Port OS Cloud admits for it. The first type
/// is the one a route without a fitting type gets.
struct Profile {
    id: &'static str,
    types: &'static [&'static str],
    interfaces: &'static [&'static str],
}

const PROFILES: [Profile; 3] = [
    Profile { id: "computer", types: &["COMPUTER", "LAPTOP"], interfaces: &["snapshot", "rtc-session", "connectivity"] },
    Profile {
        id: "media",
        types: &["SPEAKER", "TELEVISION", "STREAMING_DEVICE", "MUSIC_SYSTEM", "SCREEN"],
        interfaces: &["speaker", "media-player", "connectivity"],
    },
    Profile { id: "printer", types: &["PRINTER"], interfaces: &["printer", "connectivity"] },
];

/// A shared route as Port OS Cloud's route discovery takes it, or `None`
/// when no profile fits it. The profile comes from the route's ontological
/// types, or else from its interfaces; only the profile's interfaces are
/// declared. They list no attributes, and messages only when the route
/// implements some of an interface's: Port OS Cloud then admits all the
/// profile has, where a list restricts the route to exactly that list. An
/// interface's configuration, such as what a printer accepts, goes along.
fn declaration(route: &Route) -> Option<Value> {
    let bare: Vec<&str> = route.interfaces.iter().filter_map(|i| i.name.strip_prefix(CAPABILITY_PREFIX)).collect();
    let profile = PROFILES
        .iter()
        .find(|p| route.ontological_types.iter().any(|t| p.types.contains(&t.as_str())))
        .or_else(|| PROFILES.iter().find(|p| bare.iter().any(|i| *i != "connectivity" && p.interfaces.contains(i))))?;
    let interfaces: Vec<Value> = route
        .interfaces
        .iter()
        .filter(|i| i.name.strip_prefix(CAPABILITY_PREFIX).is_some_and(|n| profile.interfaces.contains(&n)))
        .map(|i| {
            let mut declared = json!({"name": i.name, "version": i.version});
            if let Some(messages) = &i.messages {
                declared["messages"] = json!(messages);
            }
            if let Some(configuration) = &i.configuration {
                declared["configuration"] = Value::Object(configuration.clone());
            }
            declared
        })
        .collect();
    if interfaces.is_empty() {
        return None;
    }
    let mut types: Vec<&str> = route.ontological_types.iter().map(String::as_str).filter(|t| profile.types.contains(t)).collect();
    if types.is_empty() {
        types.push(profile.types[0]);
    }
    let mut declared = json!({
        "associatedPluginRouteId": cloud_route_id(&route.local_route_id),
        "name": {"type": "PLAIN", "value": route.display_name},
        "ontologicalTypes": types,
        "pluginProfileId": profile.id,
        "interfaces": interfaces,
    });
    // Informational only: they tell two entries for one device apart, such
    // as a TV reported by its Chromecast and by another provider.
    for (key, value) in [("manufacturer", &route.manufacturer), ("model", &route.model)] {
        if let Some(value) = value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            declared[key] = json!({"type": "PLAIN", "value": value});
        }
    }
    Some(declared)
}

/// The outbox events for one route's attributes. An attribute is sent when
/// it is a catalog attribute of one of `interfaces` (the route's declared
/// interfaces): `volume` of `speaker`, or written `speaker/volume`. It is
/// sent as `interface/attribute` of `route` (the route's cloud ID); anything
/// else stays local. Each carries the time the desktop got it as `sampledAt`.
fn events(shared: &crate::SharedAttributes, route: &str, interfaces: &[String]) -> Vec<portos_cloud::Event> {
    shared
        .attributes
        .iter()
        .filter_map(|(name, value)| {
            let interface = catalog::interface_of(interfaces.iter().map(String::as_str), name)?;
            let attribute = name.split_once('/').map_or(name.as_str(), |(_, a)| a);
            Some(portos_cloud::Event::Attribute {
                route: route.to_owned(),
                name: format!("{interface}/{attribute}"),
                value: value.clone(),
                sampled_at: shared.sampled_at.get(name).cloned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_catalog_attributes_of_the_routes_interfaces_are_sent() {
        let ns = |i: &str| format!("{CAPABILITY_PREFIX}{i}");
        let shared = crate::SharedAttributes {
            route: "r1".into(),
            interfaces: vec![ns("power"), ns("speaker")],
            attributes: serde_json::from_value(json!({
                "power": {"value": "ON"}, "volume": 5, "speaker/muted": true,
                "brightness": 5, "power/state": "on", "speaker/power": 1, "vendor": 1,
            }))
            .unwrap(),
            sampled_at: [
                ("power", "2026-12-03T00:00:00.000Z"),
                ("volume", "2026-12-03T00:00:00.000Z"),
                ("speaker/muted", "2026-12-03T00:00:00.000Z"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
        };
        let sent: Vec<(String, Option<String>)> = events(&shared, "r1", &shared.interfaces)
            .into_iter()
            .map(|e| match e {
                portos_cloud::Event::Attribute { route, name, sampled_at, .. } => {
                    assert_eq!(route, "r1");
                    (name, sampled_at)
                }
                other => panic!("{other:?}"),
            })
            .collect();
        let at = Some("2026-12-03T00:00:00.000Z".to_owned());
        assert_eq!(sent, [("power/power".into(), at.clone()), ("speaker/muted".into(), at.clone()), ("speaker/volume".into(), at)]);
        // Only the declared interfaces' attributes.
        let declared = events(&shared, "r1", &[ns("speaker")]);
        assert_eq!(declared.len(), 2);
        assert!(
            declared
                .iter()
                .all(|e| matches!(e, portos_cloud::Event::Attribute { name, sampled_at: Some(_), .. } if name.starts_with("speaker/")))
        );
    }

    fn route(types: &[&str], interfaces: &[&str], attributes: Value) -> Route {
        Route {
            local_route_id: "local:i:cast:cast/tv".into(),
            instance_id: "cast".into(),
            plugin_id: "google-cast".into(),
            native_id: "cast/tv".into(),
            display_name: "Living Room TV".into(),
            interfaces: interfaces
                .iter()
                .map(|i| portos_domain::InterfaceRef {
                    name: format!("{CAPABILITY_PREFIX}{i}"),
                    version: "1.0".into(),
                    ..Default::default()
                })
                .collect(),
            availability: portos_domain::Availability::Ready,
            attributes: serde_json::from_value(attributes).unwrap(),
            ontological_types: types.iter().map(|t| (*t).to_owned()).collect(),
            manufacturer: None,
            model: None,
            mac_addresses: Vec::new(),
        }
    }

    #[test]
    fn shared_routes_are_declared_in_a_profile_of_the_device_plugin() {
        let tv = route(
            &["TELEVISION"],
            &["speaker", "media-player"],
            json!({"volume": {"value": 20}, "playback-state": {"value": "IDLE"}, "x": 1}),
        );
        assert_eq!(
            declaration(&tv).unwrap(),
            json!({
                "associatedPluginRouteId": cloud_route_id("local:i:cast:cast/tv"),
                "name": {"type": "PLAIN", "value": "Living Room TV"},
                "ontologicalTypes": ["TELEVISION"],
                "pluginProfileId": "media",
                "interfaces": [
                    {"name": format!("{CAPABILITY_PREFIX}speaker"), "version": "1.0"},
                    {"name": format!("{CAPABILITY_PREFIX}media-player"), "version": "1.0"},
                ],
            })
        );

        // A manufacturer and model the device reports go along; blank ones do not.
        let tv = Route { manufacturer: Some(" ".into()), model: Some("BRAVIA 4K VH2".into()), ..tv };
        let declared = declaration(&tv).unwrap();
        assert_eq!((declared.get("manufacturer"), &declared["model"]), (None, &json!({"type": "PLAIN", "value": "BRAVIA 4K VH2"})));

        // The computer: only the interfaces its profile admits.
        let computer = declaration(&route(&["COMPUTER"], &["snapshot", "computer-use"], json!({}))).unwrap();
        assert_eq!(computer["pluginProfileId"], "computer");
        assert_eq!(computer["interfaces"], json!([{"name": format!("{CAPABILITY_PREFIX}snapshot"), "version": "1.0"}]));

        // The RTC receiver: a computer that takes WebRTC sessions, with what it sends and receives.
        let mut receiver = route(&["COMPUTER"], &["rtc-session"], json!({}));
        receiver.interfaces[0].configuration = serde_json::from_value(json!({"iceMode": "FULL_OFFER"})).unwrap();
        let receiver = declaration(&receiver).unwrap();
        assert_eq!(receiver["pluginProfileId"], "computer");
        assert_eq!(
            receiver["interfaces"],
            json!([{"name": format!("{CAPABILITY_PREFIX}rtc-session"), "version": "1.0", "configuration": {"iceMode": "FULL_OFFER"}}])
        );

        // Without a fitting type, the interfaces pick the profile and its first type.
        let speaker = declaration(&route(&["LIGHT"], &["speaker"], json!({}))).unwrap();
        assert_eq!((speaker["pluginProfileId"].as_str(), &speaker["ontologicalTypes"]), (Some("media"), &json!(["SPEAKER"])));

        // A printer: its kind picks the profile, though connectivity alone would not.
        let printer = declaration(&route(&["PRINTER"], &["connectivity"], json!({}))).unwrap();
        assert_eq!((printer["pluginProfileId"].as_str(), &printer["ontologicalTypes"]), (Some("printer"), &json!(["PRINTER"])));
        assert_eq!(printer["interfaces"], json!([{"name": format!("{CAPABILITY_PREFIX}connectivity"), "version": "1.0"}]));

        // A printer that may not print: some of its messages, and what it accepts.
        let mut printer = route(&["PRINTER"], &["printer", "connectivity"], json!({}));
        printer.interfaces[0].messages = Some(vec!["get-job".into(), "cancel-job".into()]);
        printer.interfaces[0].configuration = serde_json::from_value(json!({"supportedDocumentTypes": ["image/jpeg"]})).unwrap();
        assert_eq!(
            declaration(&printer).unwrap()["interfaces"],
            json!([
                {
                    "name": format!("{CAPABILITY_PREFIX}printer"),
                    "version": "1.0",
                    "messages": ["get-job", "cancel-job"],
                    "configuration": {"supportedDocumentTypes": ["image/jpeg"]},
                },
                {"name": format!("{CAPABILITY_PREFIX}connectivity"), "version": "1.0"},
            ])
        );

        // A light fits no profile yet.
        assert!(declaration(&route(&["LIGHT"], &["power", "brightness"], json!({}))).is_none());
        assert!(declaration(&route(&[], &["connectivity"], json!({}))).is_none(), "connectivity alone picks no profile");
    }

    #[test]
    fn pairing_sends_the_installation_id_and_a_bounded_name() {
        let p =
            pairing("7d2e4f60-1a3b-4c5d-8e9f-0a1b2c3d4e5f", "port1/systems/zero/plugins/x", Some(format!(" {} ", "é".repeat(70)))).unwrap();
        assert_eq!((p.device_id.as_str(), p.model.as_str()), ("7d2e4f60-1a3b-4c5d-8e9f-0a1b2c3d4e5f", "Port OS Desktop"));
        assert_eq!(p.device_name.unwrap().chars().count(), 64);
        assert_eq!(pairing("i", "port1/systems/zero/plugins/x", Some("  ".into())).unwrap().device_name, None);
        assert!(pairing("i", "", None).is_none(), "an empty plugin ID turns pairing off");
    }

    #[test]
    fn route_ids_port_os_cloud_refuses_are_replaced_by_a_stable_digest() {
        let fits = "local:0b7c6e0e-8d3b-4c1e-9a52-3f1d2e4b5a69:hue-home:light.1";
        assert_eq!(cloud_route_id(fits), fits);
        let cast = "local:0b7c6e0e-8d3b-4c1e-9a52-3f1d2e4b5a69:cast:cast/5fbcb5064e9bb44467f9b9657e048126";
        let id = cloud_route_id(cast);
        assert_eq!(id, cloud_route_id(cast), "stable");
        assert_ne!(id, cloud_route_id(&cast.replace("5f", "6f")));
        assert!(id.starts_with("h:") && id.len() == 42, "{id}");
        for bad in [" x", "x y", "x@y", "-x", &"x".repeat(129)] {
            assert!(cloud_route_id(bad).starts_with("h:"), "{bad}");
        }
        assert_eq!(cloud_route_id(&"x".repeat(128)), "x".repeat(128));
    }

    #[test]
    fn the_state_after_a_command_is_its_interfaces_catalog_attributes() {
        let tv = route(&["TELEVISION"], &["speaker", "media-player"], json!({}));
        let attributes = serde_json::from_value(json!({
            "volume": {"value": 20}, "speaker/muted": {"value": false}, "playback-state": {"value": "PLAYING"}, "vendor": 1,
        }))
        .unwrap();
        let at = "2026-12-03T00:00:00.000Z";
        let read = BTreeMap::from([("volume".to_owned(), at.to_owned())]);
        assert_eq!(
            interface_state(&tv, &format!("{CAPABILITY_PREFIX}speaker"), &attributes, &read),
            [
                json!({"name": "speaker/muted", "value": {"value": false}}),
                json!({"name": "speaker/volume", "value": {"value": 20}, "sampledAt": at}),
            ]
        );
        assert_eq!(
            interface_state(&tv, &format!("{CAPABILITY_PREFIX}media-player"), &attributes, &read),
            [json!({"name": "media-player/playback-state", "value": {"value": "PLAYING"}})]
        );
        assert_eq!(interface_state(&tv, &format!("{CAPABILITY_PREFIX}power"), &attributes, &read), Vec::<Value>::new());
    }
}
