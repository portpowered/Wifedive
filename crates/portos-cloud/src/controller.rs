//! The controller side of Port OS Cloud: with this computer's link, send one
//! capability message to one of the owner's endpoints and wait for its reply,
//! or read an endpoint. The link's access token is for the REST API (its
//! RFC 8707 resource is `[device_client] api_url`) and carries
//! `message:send` and `endpoint:read`; the REST API takes it as a plain
//! Bearer token, without DPoP. Refresh goes through [`Tokens`], shared with
//! the runtime through the stored grant.
//!
//! The wire format is the REST API's, as the Port OS CLI uses it
//! (`portos-backend/cli/internal/api_client/messages.go`, `endpoints.go`):
//!
//! - `POST {api}/message-requests` with an `Idempotency-Key` and
//!   `{target: {type: "ENDPOINT", id, routeId?}, message: {header: {namespace, name, version: "1.0"}, body}, responseType: "SYNC"}`.
//!   HTTP 200 carries the durable request
//!   `{id, status, results: [{targetId, routeId, message?}], errors: [{targetId, routeId, code, error?}], deadline, syncDeadlineSeconds}`:
//!   `SUCCEEDED` returns the result's response message, `FAILED` carries the
//!   delivery error, whose `error.details.providerCode` is the plugin's own
//!   code (such as `remote_control_move_in_progress`), and a `TIMED_OUT`
//!   delivery means the outcome is unknown.
//! - `GET {api}/endpoints?id=<endpoint>` answers `{results: [endpoint]}`.
//! - `GET {api}/message-requests/<id>/hold` keeps what a request set up (a shared camera
//!   subscriber) for as long as it stays open: a long poll that answers `{reason}` (`DETACHED`,
//!   `SESSION_CLOSED` or `EXPIRED`) when it ends, or 404 when there is nothing left to hold. Port
//!   OS detaches the subscriber when no hold is open for 30 s.
//! - Errors are `{family, code, message}`.
//!
//! Port OS addresses messages to endpoints and picks the route; a route ID
//! may be named as well ([`Controller::send_via`]). Nothing is retried
//! automatically except after a 401, which the API answers before it does
//! anything: the token is refreshed once and the same request (same
//! `Idempotency-Key`) is sent again.

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use portos_config::Home;
use portos_config::model::DeviceClientSection;
use portos_jsonrpc::{RpcError, error_codes};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::ws::{CAPABILITY_PREFIX, VERSION};
use crate::{Endpoints, FileGrantStore, GrantStore, HttpsClient, TokenSource, Tokens};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long [`Controller::endpoint`] waits.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// The most pages of 100 that [`Controller::endpoints`] reads.
const MAX_PAGES: usize = 20;

/// Why a controller call failed. Neither `Display` nor `Debug` ever carries
/// a token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControllerError {
    /// No Port OS link is stored for this computer.
    NotLinked,
    /// An injected access token ([`TokenSource`]) has expired or was refused, and is never refreshed:
    /// inject a fresh one. Not a revoked link.
    TokenExpired,
    /// Port OS Cloud no longer accepts the link's tokens, also after a
    /// refresh: sign in again with `portos cloud link`.
    Unauthorized,
    /// Port OS Cloud or the device refused the message before carrying it
    /// out. `code` is the plugin's own code when it gave one (for example
    /// `remote_control_move_in_progress`), otherwise the Port OS error code.
    Refused { code: String, message: String },
    /// No answer in time. For a send, the message was not sent.
    Timeout,
    /// The message may have reached the device, but no usable reply came
    /// back. It is never sent again automatically.
    OutcomeUnknown,
    /// Anything else, with a reason; for a send, the message was not sent.
    Http(String),
}

impl fmt::Display for ControllerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotLinked => f.write_str("this computer is not linked to Port OS Cloud; run `portos cloud link`"),
            Self::TokenExpired => f.write_str(
                "the injected Port OS access token has expired or was refused; inject a fresh one with `portos cloud token --export`",
            ),
            Self::Unauthorized => f.write_str("Port OS Cloud no longer accepts this computer's sign-in; run `portos cloud link` again"),
            Self::Refused { code, message } => write!(f, "Port OS Cloud refused the message ({code}): {message}"),
            Self::Timeout => f.write_str("Port OS Cloud did not answer in time"),
            Self::OutcomeUnknown => f.write_str(
                "the message may have reached the device, but no usable reply came back; check the device before sending it again",
            ),
            Self::Http(reason) => write!(f, "cannot talk to Port OS Cloud: {reason}"),
        }
    }
}

impl std::error::Error for ControllerError {}

/// The async controller client. See the module docs for the wire format.
pub struct Controller {
    tokens: Credentials,
    http: reqwest::Client,
    api: String,
    read_timeout: Duration,
}

/// Where the access token comes from: the stored link, which refreshes, or an injected token, which never does.
enum Credentials {
    Link(Box<Tokens<HttpsClient, FileGrantStore>>),
    Injected(TokenSource),
    Session(String),
}

impl Credentials {
    async fn access_token(&self) -> Result<String, RpcError> {
        match self {
            Self::Link(tokens) => tokens.access_token().await,
            Self::Injected(source) => source.access_token(),
            Self::Session(token) => Ok(token.clone()),
        }
    }

    /// After a 401. An injected token is not refreshed: a newer one written to its file is used, and
    /// otherwise the call is not signed in.
    async fn refresh_after_unauthorized(&self, rejected: &str) -> Result<String, RpcError> {
        match self {
            Self::Link(tokens) => tokens.refresh_after_unauthorized(rejected).await,
            Self::Session(_) => Err(crate::token_source::expired()),
            Self::Injected(source) => source.access_token().ok().filter(|t| t != rejected).ok_or_else(crate::token_source::expired),
        }
    }
}

/// The longest a hold stays open: Port OS ends one by the session's end, at most an hour.
pub const HOLD_LIMIT: Duration = Duration::from_secs(3700);

/// A message's reply and the durable request that carried it.
#[derive(Debug, Clone, PartialEq)]
pub struct Sent {
    /// The message request's ID: what [`Controller::hold`] holds.
    pub request_id: String,
    /// The response message, or `null` when the device acknowledged without one.
    pub reply: Value,
}

/// How a hold ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldEnd {
    /// Port OS ended it, with its reason (`DETACHED`, `SESSION_CLOSED`, `EXPIRED`).
    Released(String),
    /// Nothing is left to hold (HTTP 404): the subscriber is gone.
    Gone,
    /// [`HoldCancel::cancel`] closed it.
    Cancelled,
}

/// Closes a hold from another thread. Cancelling before the hold starts ends it at once.
#[derive(Clone, Default)]
pub struct HoldCancel {
    cancelled: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
}

impl HoldCancel {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
        self.notify.notify_one();
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    async fn cancelled(&self) {
        while !self.is_cancelled() {
            self.notify.notified().await;
        }
    }
}

impl fmt::Debug for HoldCancel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HoldCancel").field("cancelled", &self.is_cancelled()).finish()
    }
}

/// What one request is.
#[derive(Clone, Copy)]
enum Call<'a> {
    /// A side-effecting message: a reply lost after sending is
    /// [`ControllerError::OutcomeUnknown`].
    Send { body: &'a [u8], key: &'a str },
    /// A read: safe whatever happened.
    Read,
}

impl Controller {
    /// The controller for the link stored in `home`, against the service
    /// `device_client` names (`DeviceClientSection::default()` is Port OS
    /// Cloud itself).
    pub fn from_link(home: &Home, device_client: &DeviceClientSection) -> Result<Self, ControllerError> {
        let endpoints = Endpoints::from_config(device_client).map_err(|e| ControllerError::Http(e.message))?;
        let store = FileGrantStore::new(home);
        match store.load() {
            Ok(Some(_)) => {}
            Ok(None) => return Err(ControllerError::NotLinked),
            Err(e) => return Err(ControllerError::Http(format!("the stored link cannot be read: {}", e.message))),
        }
        let tokens = Tokens::open(HttpsClient::new().map_err(|e| ControllerError::Http(e.message))?, endpoints.clone(), store)
            .map_err(|e| ControllerError::Http(e.message))?;
        Self::with(Credentials::Link(Box::new(tokens)), &endpoints)
    }

    /// The controller for an injected access token (see [`TokenSource`]), against the service
    /// `device_client` names. The token is sent as it is and never refreshed; when it expires or is
    /// refused, calls fail with [`ControllerError::TokenExpired`].
    pub fn from_token_source(source: TokenSource, device_client: &DeviceClientSection) -> Result<Self, ControllerError> {
        let endpoints = Endpoints::from_config(device_client).map_err(|e| ControllerError::Http(e.message))?;
        Self::with(Credentials::Injected(source), &endpoints)
    }

    fn with(tokens: Credentials, endpoints: &Endpoints) -> Result<Self, ControllerError> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("portos/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|e| ControllerError::Http(format!("cannot set up HTTPS: {e}")))?;
        Ok(Self { tokens, http, api: endpoints.resource.trim_end_matches('/').to_owned(), read_timeout: READ_TIMEOUT })
    }

    /// Sends `interface/message` with `body` to `endpoint` (a full Port OS
    /// endpoint ID; Port OS picks the route) and waits up to `timeout` for
    /// the device's reply. `interface` is a short name such as
    /// `remote-control` or a full capability interface namespace.
    ///
    /// Returns the response message (`{header: {namespace, name, version}, body}`),
    /// or `null` when the device acknowledged without one.
    pub async fn send(
        &self,
        endpoint: &str,
        interface: &str,
        message: &str,
        body: Value,
        timeout: Duration,
    ) -> Result<Value, ControllerError> {
        self.send_via(endpoint, None, interface, message, body, timeout).await
    }

    /// [`send`](Self::send) through the endpoint's route `route`, when given.
    pub async fn send_via(
        &self,
        endpoint: &str,
        route: Option<&str>,
        interface: &str,
        message: &str,
        body: Value,
        timeout: Duration,
    ) -> Result<Value, ControllerError> {
        self.send_request_via(endpoint, route, interface, message, body, timeout).await.map(|sent| sent.reply)
    }

    /// [`send_via`](Self::send_via), and the ID of the message request that carried it, for a
    /// message whose effect lasts only while the request is held ([`hold`](Self::hold)).
    pub async fn send_request_via(
        &self,
        endpoint: &str,
        route: Option<&str>,
        interface: &str,
        message: &str,
        body: Value,
        timeout: Duration,
    ) -> Result<Sent, ControllerError> {
        let deadline = Instant::now() + timeout;
        let request = message_request(endpoint, route, interface, message, body);
        let bytes = serde_json::to_vec(&request).map_err(|e| ControllerError::Http(e.to_string()))?;
        let key = idempotency_key()?;
        let url = format!("{}/message-requests", self.api);
        let (status, reply) = self.exchange(&url, Call::Send { body: &bytes, key: &key }, deadline).await?;
        sent_reply(status, &reply)
    }

    /// Holds message request `request_id` open until Port OS ends it, `cancel` closes it, or
    /// [`HOLD_LIMIT`] passes ([`ControllerError::Timeout`]). Only the request's sender may hold it.
    /// A lost connection is an error: hold again within 30 s to keep what the request set up.
    pub async fn hold(&self, request_id: &str, cancel: &HoldCancel) -> Result<HoldEnd, ControllerError> {
        let mut url = reqwest::Url::parse(&self.api).map_err(|e| ControllerError::Http(e.to_string()))?;
        url.path_segments_mut().map_err(|()| ControllerError::Http("the API address cannot take a path".into()))?.pop_if_empty().extend([
            "message-requests",
            request_id,
            "hold",
        ]);
        let held = self.exchange(url.as_str(), Call::Read, Instant::now() + HOLD_LIMIT);
        let (status, reply) = tokio::select! {
            r = held => r?,
            () = cancel.cancelled() => return Ok(HoldEnd::Cancelled),
        };
        match status {
            200..=299 => {}
            404 => return Ok(HoldEnd::Gone),
            401 => return Err(ControllerError::Unauthorized),
            400..=499 => return Err(refused(status, &reply)),
            _ => return Err(ControllerError::Http(format!("Port OS Cloud answered a hold with HTTP {status}"))),
        }
        let reason = serde_json::from_slice::<Value>(&reply).ok().and_then(|v| v["reason"].as_str().map(str::to_owned));
        Ok(HoldEnd::Released(reason.unwrap_or_else(|| "UNKNOWN".into())))
    }

    /// The endpoint `endpoint` as Port OS describes it, with its interfaces
    /// and their configuration (such as the remote-control bounds) and its
    /// routes. Waits at most 30 seconds.
    pub async fn endpoint(&self, endpoint: &str) -> Result<Value, ControllerError> {
        self.endpoints_page(&[("id", endpoint)]).await?.results.into_iter().next().ok_or_else(not_visible)
    }

    /// [`endpoint`](Self::endpoint) with its `attributes`: what the device says of itself, asked now
    /// or, where it does not answer, as last known.
    pub async fn endpoint_state(&self, endpoint: &str) -> Result<Value, ControllerError> {
        let state = [("id", endpoint), ("expand", "interfaces.attributes")];
        let asked = self.endpoints_page(&[&state[..], &[("forceDeviceAttributeQuery", "true")]].concat()).await;
        // A device that cannot be asked: some answer without it, some fail.
        let attributes = |page: &Page| page.results.first().is_some_and(|e| e["attributes"].as_array().is_some_and(|a| !a.is_empty()));
        let page = match asked {
            Ok(page) if attributes(&page) => page,
            Ok(_) | Err(ControllerError::Http(_) | ControllerError::Timeout) => self.endpoints_page(&state).await?,
            Err(e) => return Err(e),
        };
        page.results.into_iter().next().ok_or_else(not_visible)
    }

    /// Every endpoint of the principal `owner` that is on, without its state. Each page may take 30 seconds.
    pub async fn endpoints(&self, owner: &str) -> Result<Vec<Value>, ControllerError> {
        let mut found = Vec::new();
        let mut next: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut query = vec![("owner", owner), ("maxResults", "100")];
            query.extend(next.as_deref().map(|token| ("nextToken", token)));
            let page = self.endpoints_page(&query).await?;
            found.extend(page.results);
            next = page.pagination_context.next_token.filter(|token| !token.is_empty());
            if next.is_none() {
                return Ok(found);
            }
        }
        tracing::warn!(pages = MAX_PAGES, "there are more endpoints than are read");
        Ok(found)
    }

    async fn endpoints_page(&self, query: &[(&str, &str)]) -> Result<Page, ControllerError> {
        let mut url = reqwest::Url::parse(&format!("{}/endpoints", self.api)).map_err(|e| ControllerError::Http(e.to_string()))?;
        url.query_pairs_mut().extend_pairs(query);
        let (status, reply) = self.exchange(url.as_str(), Call::Read, Instant::now() + self.read_timeout).await?;
        read_page(status, &reply)
    }

    /// One request, with one refresh and resend after a 401. A token
    /// refresh is never cut short (that could spend the refresh token
    /// without storing its successor); the deadline is checked after it.
    async fn exchange(&self, url: &str, call: Call<'_>, deadline: Instant) -> Result<(u16, Vec<u8>), ControllerError> {
        let token = self.tokens.access_token().await.map_err(token_error)?;
        let first = self.once(url, call, &token, deadline).await?;
        if first.0 != 401 {
            return Ok(first);
        }
        tracing::debug!("Port OS Cloud refused the access token; refreshing it once");
        let fresh = self.tokens.refresh_after_unauthorized(&token).await.map_err(token_error)?;
        let second = self.once(url, call, &fresh, deadline).await?;
        if second.0 == 401 {
            // A newer injected token refused too is still an expired token: nothing is stored to revoke.
            return Err(match self.tokens {
                Credentials::Link(_) => ControllerError::Unauthorized,
                Credentials::Injected(_) | Credentials::Session(_) => ControllerError::TokenExpired,
            });
        }
        Ok(second)
    }

    async fn once(&self, url: &str, call: Call<'_>, token: &str, deadline: Instant) -> Result<(u16, Vec<u8>), ControllerError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ControllerError::Timeout);
        }
        let request = match call {
            Call::Send { body, key } => self
                .http
                .post(url)
                .header("Idempotency-Key", key)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_vec()),
            Call::Read => self.http.get(url),
        };
        let response = request
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(remaining)
            .send()
            .await
            .map_err(|e| no_reply(&e, call))?;
        let status = response.status().as_u16();
        let body = response.bytes().await.map_err(|e| no_reply(&e, call))?;
        Ok((status, body.to_vec()))
    }
}

/// The `POST /message-requests` body.
fn message_request(endpoint: &str, route: Option<&str>, interface: &str, message: &str, body: Value) -> Value {
    let namespace = if interface.contains('/') { interface.to_owned() } else { format!("{CAPABILITY_PREFIX}{interface}") };
    // The API validates the body as an object.
    let body = if body.is_null() { json!({}) } else { body };
    let mut target = json!({"type": "ENDPOINT", "id": endpoint});
    if let Some(route) = route {
        target["routeId"] = json!(route);
    }
    json!({
        "target": target,
        "message": {"header": {"namespace": namespace, "name": message, "version": VERSION}, "body": body},
        "responseType": "SYNC",
    })
}

/// A fresh `Idempotency-Key` per message; a resend after a 401 reuses it.
fn idempotency_key() -> Result<String, ControllerError> {
    use std::fmt::Write as _;
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| ControllerError::Http(format!("no OS randomness: {e}")))?;
    Ok(bytes.iter().fold(String::with_capacity(32), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    }))
}

/// No (complete) reply. A connection that never opened sent nothing; for a
/// message, anything later may have reached the device.
fn no_reply(e: &reqwest::Error, call: Call<'_>) -> ControllerError {
    if e.is_connect() || matches!(call, Call::Read) {
        return if e.is_timeout() { ControllerError::Timeout } else { ControllerError::Http(describe(e)) };
    }
    tracing::warn!(error = %describe(e), "no reply from Port OS Cloud after sending a message; its outcome is unknown");
    ControllerError::OutcomeUnknown
}

/// The error and its causes on one line. reqwest names the URL, never a
/// header.
fn describe(e: &reqwest::Error) -> String {
    let mut text = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(s) = source {
        text.push_str(": ");
        text.push_str(&s.to_string());
        source = s.source();
    }
    text
}

fn token_error(e: RpcError) -> ControllerError {
    let reason = e.data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str).unwrap_or("");
    match (e.code, reason) {
        (_, "NOT_LINKED") => ControllerError::NotLinked,
        (_, "TOKEN_EXPIRED") => ControllerError::TokenExpired,
        (code, _) if code == error_codes::DENIED => ControllerError::Unauthorized,
        _ => ControllerError::Http(e.message),
    }
}

/// The REST API's error body.
#[derive(Deserialize)]
struct ApiError {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    details: Option<ErrorDetails>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ErrorDetails {
    #[serde(default)]
    provider_code: Option<String>,
}

#[derive(Deserialize)]
struct MessageRequest {
    #[serde(default)]
    id: String,
    status: String,
    #[serde(default)]
    results: Vec<RequestResult>,
    #[serde(default)]
    errors: Vec<RequestError>,
}

#[derive(Deserialize)]
struct RequestResult {
    #[serde(default)]
    message: Option<Value>,
}

#[derive(Deserialize)]
struct RequestError {
    code: String,
    #[serde(default)]
    error: Option<ApiError>,
}

/// A refusal the API answered with an HTTP error, before dispatching.
fn refused(status: u16, body: &[u8]) -> ControllerError {
    match serde_json::from_slice::<ApiError>(body) {
        Ok(e) if !e.code.is_empty() => ControllerError::Refused { code: e.code, message: e.message },
        _ => ControllerError::Refused { code: format!("HTTP_{status}"), message: format!("Port OS Cloud answered HTTP {status}") },
    }
}

fn sent_reply(status: u16, body: &[u8]) -> Result<Sent, ControllerError> {
    match status {
        200..=299 => {}
        401 => return Err(ControllerError::Unauthorized),
        400..=499 => return Err(refused(status, body)),
        // A server or proxy error on a synchronous send may come after the
        // dispatch.
        _ => {
            tracing::warn!(status, "Port OS Cloud answered a message with an error; its outcome is unknown");
            return Err(ControllerError::OutcomeUnknown);
        }
    }
    let Ok(request) = serde_json::from_slice::<MessageRequest>(body) else {
        tracing::warn!("Port OS Cloud took a message but its reply is unreadable; its outcome is unknown");
        return Err(ControllerError::OutcomeUnknown);
    };
    match request.status.as_str() {
        "SUCCEEDED" => {
            Ok(Sent { request_id: request.id, reply: request.results.into_iter().find_map(|r| r.message).unwrap_or(Value::Null) })
        }
        "FAILED" => Err(request.errors.into_iter().next().map_or(ControllerError::OutcomeUnknown, delivery_error)),
        // QUEUED or IN_PROGRESS after the synchronous wait, or part of it done.
        _ => Err(ControllerError::OutcomeUnknown),
    }
}

fn delivery_error(e: RequestError) -> ControllerError {
    let unknown = |code: &str| matches!(code.to_ascii_uppercase().replace('-', "_").as_str(), "TIMED_OUT" | "OUTCOME_UNKNOWN");
    if unknown(&e.code)
        || e.error.as_ref().is_some_and(|error| {
            unknown(&error.code) || error.details.as_ref().and_then(|d| d.provider_code.as_deref()).is_some_and(unknown)
        })
    {
        return ControllerError::OutcomeUnknown;
    }
    match e.error {
        Some(error) => {
            let provider = error.details.and_then(|d| d.provider_code).filter(|c| !c.is_empty());
            let code = provider.unwrap_or(if error.code.is_empty() { e.code } else { error.code });
            ControllerError::Refused { code, message: error.message }
        }
        None => ControllerError::Refused { message: format!("the delivery ended {}", e.code), code: e.code },
    }
}

/// A page of `GET /endpoints`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    #[serde(default)]
    results: Vec<Value>,
    #[serde(default)]
    pagination_context: PaginationContext,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PaginationContext {
    #[serde(default)]
    next_token: Option<String>,
}

fn read_page(status: u16, body: &[u8]) -> Result<Page, ControllerError> {
    match status {
        200..=299 => {}
        401 => return Err(ControllerError::Unauthorized),
        400..=499 => return Err(refused(status, body)),
        _ => return Err(ControllerError::Http(format!("Port OS Cloud answered HTTP {status}"))),
    }
    serde_json::from_slice(body).map_err(|e| ControllerError::Http(format!("an unreadable endpoint reply: {e}")))
}

fn not_visible() -> ControllerError {
    ControllerError::Refused { code: "NOT_FOUND".into(), message: "no endpoint with that ID is visible to this computer's link".into() }
}

/// [`Controller`] for plain threads: it owns a current-thread runtime, and
/// each call blocks until it has an answer. Calls from several threads are
/// fine; a call from inside an async runtime is refused (use [`Controller`]
/// there).
pub struct BlockingController {
    runtime: tokio::runtime::Runtime,
    inner: Controller,
}

impl BlockingController {
    /// See [`Controller::from_link`].
    pub fn from_link(home: &Home, device_client: &DeviceClientSection) -> Result<Self, ControllerError> {
        Ok(Self { runtime: Self::runtime()?, inner: Controller::from_link(home, device_client)? })
    }

    /// Use the current Port CLI session without persisting its token.
    pub fn from_port_token(token: String) -> Result<(Self, Option<String>), ControllerError> {
        let endpoints = Endpoints::from_config(&DeviceClientSection::default()).map_err(|e| ControllerError::Http(e.message))?;
        let principal = crate::grant::principal_of(&token);
        let inner = Controller::with(Credentials::Session(token), &endpoints)?;
        Ok((Self { runtime: Self::runtime()?, inner }, principal))
    }

    /// For an access token the host holds in memory, against the service `device_client` names. The
    /// token is never refreshed: once it is refused, calls fail with [`ControllerError::TokenExpired`].
    pub fn from_access_token(token: String, device_client: &DeviceClientSection) -> Result<Self, ControllerError> {
        let endpoints = Endpoints::from_config(device_client).map_err(|e| ControllerError::Http(e.message))?;
        Ok(Self { runtime: Self::runtime()?, inner: Controller::with(Credentials::Session(token), &endpoints)? })
    }

    /// See [`Controller::from_token_source`].
    pub fn from_token_source(source: TokenSource, device_client: &DeviceClientSection) -> Result<Self, ControllerError> {
        Ok(Self { runtime: Self::runtime()?, inner: Controller::from_token_source(source, device_client)? })
    }

    fn runtime() -> Result<tokio::runtime::Runtime, ControllerError> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| ControllerError::Http(format!("cannot start the controller's runtime: {e}")))
    }

    /// See [`Controller::send`].
    pub fn send(&self, endpoint: &str, interface: &str, message: &str, body: Value, timeout: Duration) -> Result<Value, ControllerError> {
        self.block(self.inner.send(endpoint, interface, message, body, timeout))
    }

    /// See [`Controller::send_via`].
    pub fn send_via(
        &self,
        endpoint: &str,
        route: Option<&str>,
        interface: &str,
        message: &str,
        body: Value,
        timeout: Duration,
    ) -> Result<Value, ControllerError> {
        self.block(self.inner.send_via(endpoint, route, interface, message, body, timeout))
    }

    /// See [`Controller::send_request_via`].
    pub fn send_request_via(
        &self,
        endpoint: &str,
        route: Option<&str>,
        interface: &str,
        message: &str,
        body: Value,
        timeout: Duration,
    ) -> Result<Sent, ControllerError> {
        self.block(self.inner.send_request_via(endpoint, route, interface, message, body, timeout))
    }

    /// See [`Controller::hold`]. Blocks the calling thread until the hold ends.
    pub fn hold(&self, request_id: &str, cancel: &HoldCancel) -> Result<HoldEnd, ControllerError> {
        self.block(self.inner.hold(request_id, cancel))
    }

    /// See [`Controller::endpoint`].
    pub fn endpoint(&self, endpoint: &str) -> Result<Value, ControllerError> {
        self.block(self.inner.endpoint(endpoint))
    }

    /// See [`Controller::endpoint_state`].
    pub fn endpoint_state(&self, endpoint: &str) -> Result<Value, ControllerError> {
        self.block(self.inner.endpoint_state(endpoint))
    }

    /// See [`Controller::endpoints`].
    pub fn endpoints(&self, owner: &str) -> Result<Vec<Value>, ControllerError> {
        self.block(self.inner.endpoints(owner))
    }

    fn block<T>(&self, call: impl Future<Output = Result<T, ControllerError>>) -> Result<T, ControllerError> {
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err(ControllerError::Http("BlockingController was called inside an async runtime; use Controller there".into()));
        }
        self.runtime.block_on(call)
    }
}

#[cfg(test)]
mod tests;
