//! xAI OAuth device authorization. Only the user code and verification URL
//! belong in the UI. The host owns storage and serializes refreshes.
use crate::Error;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{Client, RequestBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::{Duration, SystemTime};
use tokio::time::{Instant, sleep, timeout_at};
use uuid::Uuid;

const DISCOVERY: &str = "https://auth.x.ai/.well-known/openid-configuration";
const SCOPE: &str = "openid profile email offline_access grok-cli:access api:access";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const MAX_BYTES: usize = 128 * 1024;
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// A secret grant. The local id follows token rotation but changes on sign-in.
#[derive(Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds.
    pub expires_at: u64,
}

pub struct DeviceCode {
    pub user_code: String,
    pub url: String,
    client: Client,
    client_id: String,
    token_endpoint: Url,
    secret: String,
    deadline: Instant,
    interval: Duration,
}

fn client() -> Result<Client, Error> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(REQUEST_TIMEOUT)
        .user_agent(concat!("PortOS/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| Error::Disconnected)
}

fn visible(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic())
}

fn field<'a>(doc: &'a Value, name: &str) -> Result<&'a str, Error> {
    doc[name].as_str().filter(|s| visible(s)).ok_or(Error::Protocol)
}

// The browser can also visit accounts.x.ai. Device and refresh secrets can
// only be posted to the issuer itself. Never take a URL from a saved grant.
fn trusted(raw: &str, browser: bool) -> Result<Url, Error> {
    let url = Url::parse(raw).map_err(|_| Error::Protocol)?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || !(url.host_str() == Some("auth.x.ai") || (browser && url.host_str() == Some("accounts.x.ai")))
    {
        return Err(Error::Protocol);
    }
    Ok(url)
}

enum Reply {
    Success(Value),
    Pending,
    SlowDown,
    Challenge,
}

impl Reply {
    fn success(self) -> Result<Value, Error> {
        match self {
            Self::Success(doc) => Ok(doc),
            Self::Challenge => Err(Error::Disconnected),
            Self::Pending | Self::SlowDown => Err(Error::Protocol),
        }
    }
}

fn transport(e: reqwest::Error) -> Error {
    if e.is_timeout() { Error::Timeout } else { Error::Disconnected }
}

async fn request(builder: RequestBuilder) -> Result<Reply, Error> {
    let mut response = builder.header(reqwest::header::ACCEPT, "application/json").send().await.map_err(transport)?;
    let status = response.status();
    if status == StatusCode::FORBIDDEN && response.headers().get("cf-mitigated").is_some_and(|h| h == "challenge") {
        return Ok(Reply::Challenge);
    }
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        return Err(Error::Disconnected);
    }
    if status.is_redirection() {
        return Err(Error::Protocol);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        if chunk.len() > MAX_BYTES - bytes.len() {
            return Err(Error::Protocol);
        }
        bytes.extend_from_slice(&chunk);
    }
    let doc = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
    match doc["error"].as_str() {
        Some("authorization_pending") => Ok(Reply::Pending),
        Some("slow_down") => Ok(Reply::SlowDown),
        Some("access_denied" | "authorization_denied") => Err(Error::SignInDenied),
        Some("expired_token" | "invalid_grant") => Err(Error::SignInExpired),
        Some("invalid_client" | "unauthorized_client" | "invalid_scope") => Err(Error::ClientRefused),
        _ if status == StatusCode::UNAUTHORIZED => Err(Error::SignInExpired),
        _ if status == StatusCode::FORBIDDEN => Err(Error::PlanRefused),
        None if status.is_success() && doc.is_object() && doc.get("error").is_none() => Ok(Reply::Success(doc)),
        _ => Err(Error::Protocol),
    }
}

async fn discover(client: &Client) -> Result<(Value, Url), Error> {
    let doc = request(client.get(DISCOVERY)).await?.success()?;
    if let Some(issuer) = doc.get("issuer")
        && !matches!(issuer.as_str(), Some("https://auth.x.ai" | "https://auth.x.ai/"))
    {
        return Err(Error::Protocol);
    }
    let token = trusted(field(&doc, "token_endpoint")?, false)?;
    Ok((doc, token))
}

/// Start an explicit sign-in using the host's registered public client.
pub async fn begin(client_id: &str) -> Result<DeviceCode, Error> {
    if !visible(client_id) {
        return Err(Error::ClientRefused);
    }
    let client = client()?;
    let (doc, token) = discover(&client).await?;
    let device = trusted(field(&doc, "device_authorization_endpoint")?, false)?;
    authorize(client, client_id, device, token).await
}

async fn authorize(client: Client, client_id: &str, device: Url, token_endpoint: Url) -> Result<DeviceCode, Error> {
    let doc = request(client.post(device).form(&[("client_id", client_id), ("scope", SCOPE)])).await?.success()?;
    let mut url = trusted(field(&doc, "verification_uri")?, true)?;
    if doc.get("verification_uri_complete").is_some() {
        url = trusted(field(&doc, "verification_uri_complete")?, true)?;
    }
    let lifetime = doc["expires_in"].as_u64().unwrap_or(300).min(900);
    let interval = doc["interval"].as_u64().unwrap_or(5).clamp(1, 900);
    Ok(DeviceCode {
        user_code: field(&doc, "user_code")?.to_owned(),
        url: url.into(),
        client,
        client_id: client_id.to_owned(),
        token_endpoint,
        secret: field(&doc, "device_code")?.to_owned(),
        deadline: Instant::now() + Duration::from_secs(lifetime),
        interval: Duration::from_secs(interval),
    })
}

impl DeviceCode {
    /// Poll until approved, denied or expired. Dropping this future cancels
    /// even an in-flight request. The deadline includes time spent in the UI.
    pub async fn poll(&self) -> Result<Account, Error> {
        let form = [("grant_type", DEVICE_GRANT), ("client_id", &self.client_id), ("device_code", &self.secret)];
        let poll = || request(self.client.post(self.token_endpoint.clone()).form(&form));
        let doc = poll_until(self.deadline, self.interval, poll).await?;
        tokens(&doc, &self.client_id, None)
    }
}

async fn poll_until(
    deadline: Instant,
    mut interval: Duration,
    mut poll: impl AsyncFnMut() -> Result<Reply, Error>,
) -> Result<Value, Error> {
    while Instant::now() + interval < deadline {
        sleep(interval).await;
        if Instant::now() >= deadline {
            break;
        }
        match timeout_at(deadline, poll()).await.map_err(|_| Error::SignInExpired)?? {
            Reply::Pending => {}
            Reply::SlowDown => interval += Duration::from_secs(5),
            reply => return reply.success(),
        }
    }
    Err(Error::SignInExpired)
}

/// Refresh a grant without changing it on failure. A successful response can
/// rotate the refresh token. Persist it before using the new bearer.
pub async fn refresh(account: &Account) -> Result<Account, Error> {
    exchange_refresh(account, refresh_endpoint(account).await?).await
}

// Discovery is read-only and can be cancelled. Only the subsequent exchange
// needs to outlive the caller and finish saving a rotated credential.
pub(super) async fn refresh_endpoint(account: &Account) -> Result<Url, Error> {
    if !visible(&account.client_id) || !visible(&account.refresh_token) {
        return Err(Error::Credential);
    }
    let (_, token) = discover(&client()?).await?;
    Ok(token)
}

pub(super) async fn exchange_refresh(account: &Account, token: Url) -> Result<Account, Error> {
    let client = client()?;
    // All challenge retries share the exchange budget. A second reader
    // waiting for the same rotation can then bound its wait reliably.
    tokio::time::timeout(REQUEST_TIMEOUT, refresh_at(&client, &token, account)).await.map_err(|_| Error::Timeout)?
}

async fn refresh_at(client: &Client, token: &Url, account: &Account) -> Result<Account, Error> {
    let form = [("grant_type", "refresh_token"), ("client_id", &account.client_id), ("refresh_token", &account.refresh_token)];
    // A verified intermediary challenge never reached the issuer. A lost
    // response could have rotated the grant, so never replay other failures.
    for attempt in 0..3 {
        if attempt > 0 {
            sleep(Duration::from_millis(250)).await;
        }
        let reply = request(client.post(token.clone()).form(&form)).await?;
        if !matches!(reply, Reply::Challenge) {
            return tokens(&reply.success()?, &account.client_id, Some(account));
        }
    }
    Err(Error::Disconnected)
}

// Persist absolute expiry across worker restarts. Anchor the issuer's Unix
// timestamps once per process so a local clock change cannot move a deadline.
pub(super) fn unix_seconds() -> Result<u64, Error> {
    static CLOCK: std::sync::OnceLock<(std::time::Instant, Option<Duration>)> = std::sync::OnceLock::new();
    let (start, epoch) = CLOCK.get_or_init(|| (std::time::Instant::now(), SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).ok()));
    epoch.and_then(|base| base.checked_add(start.elapsed())).map(|now| now.as_secs()).ok_or(Error::Protocol)
}

fn tokens(doc: &Value, client_id: &str, previous: Option<&Account>) -> Result<Account, Error> {
    let access_token = field(doc, "access_token")?;
    let refresh_token = match previous {
        Some(old) if doc.get("refresh_token").is_none() => &old.refresh_token,
        _ => field(doc, "refresh_token")?,
    };
    let now = unix_seconds()?;
    let expires_at = match doc["expires_in"].as_u64() {
        Some(seconds) => now.checked_add(seconds),
        None => jwt_expiry(access_token),
    }
    .filter(|&expiry| expiry > now)
    .ok_or(Error::Protocol)?;
    Ok(Account {
        id: previous.map_or_else(|| Uuid::new_v4().to_string(), |old| old.id.clone()),
        client_id: client_id.to_owned(),
        access_token: access_token.to_owned(),
        refresh_token: refresh_token.to_owned(),
        expires_at,
    })
}

// Expiration is only a scheduling hint. Never infer identity or permissions
// from an unverified token.
fn jwt_expiry(token: &str) -> Option<u64> {
    let payload = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
    serde_json::from_slice::<Value>(&payload).ok()?["exp"].as_u64()
}

#[cfg(test)]
mod tests;
