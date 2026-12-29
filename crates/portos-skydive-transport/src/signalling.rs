//! W2: `POST /realtime/sd` with the SDP offer; the 201 answer's checks.
//!
//! Retry rules (plan §5.2, AGENTS.md):
//! - not connected (DNS, TCP, TLS): [`SkydiveError::Unavailable`], nothing
//!   was sent, safe to retry;
//! - 401: the offer was not accepted; the credentials are refreshed and the
//!   offer sent once more;
//! - any other status but 2xx and 5xx: [`SkydiveError::Rejected`];
//! - anything after the request may have reached the server (a timeout, a
//!   reset, a 5xx, a 2xx that is not a usable 201):
//!   [`SkydiveError::OutcomeUnknown`], never retried.
//!
//! Where the offer may go ([`check_endpoint`]): real credentials only to
//! `https://chatgpt.com`; fake ones only to a loopback test server.
//!
//! The request's `Debug` redacts the two secret headers, which go on the wire
//! as sensitive `HeaderValue`s; the answer's `Debug` hides the session id
//! and the SDP (ICE password, fingerprint). Nothing here logs.

use std::fmt;
use std::time::Instant;

use serde_json::Value;
use skydive_protocol::CreateSessionResponse;

use crate::credentials::{CredentialSource, Credentials, Secret};
use crate::error::SkydiveError;
use crate::profile::Profile;

/// The only host real credentials are sent to.
pub const REAL_HOST: &str = "chatgpt.com";
/// The longest server error code kept; a longer one is not a code.
const ERROR_CODE_MAX: usize = 64;

/// One header value: plain, or one that must never be printed.
#[derive(Clone)]
enum Field {
    Plain(String),
    Secret(Secret),
}

/// The offer request, ready to send.
#[derive(Clone)]
pub struct OfferRequest {
    pub url: String,
    headers: Vec<(String, Field)>,
    pub body: Vec<u8>,
}

impl OfferRequest {
    /// The headers for the wire, in order; the secret ones are marked
    /// sensitive, so the HTTP stack never prints them either.
    pub fn wire_headers(&self) -> Result<Vec<(&str, reqwest::header::HeaderValue)>, SkydiveError> {
        self.headers
            .iter()
            .map(|(k, v)| {
                let value = match v {
                    Field::Plain(s) => reqwest::header::HeaderValue::from_str(s),
                    Field::Secret(s) => reqwest::header::HeaderValue::from_str(s.expose()).map(|mut value| {
                        value.set_sensitive(true);
                        value
                    }),
                };
                // The error names the header, never its value.
                value
                    .map(|value| (k.as_str(), value))
                    .map_err(|_| SkydiveError::CredentialsInvalid("a header value has characters HTTP cannot carry"))
            })
            .collect()
    }

    /// Header names in order, with plain values and secrets as `None`.
    #[must_use]
    pub fn shown_headers(&self) -> Vec<(&str, Option<&str>)> {
        self.headers
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str(),
                    match v {
                        Field::Plain(s) => Some(s.as_str()),
                        Field::Secret(_) => None,
                    },
                )
            })
            .collect()
    }
}

impl fmt::Debug for OfferRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers: Vec<String> = self.shown_headers().into_iter().map(|(k, v)| format!("{k}: {}", v.unwrap_or("<redacted>"))).collect();
        f.debug_struct("OfferRequest").field("url", &self.url).field("headers", &headers).field("body_bytes", &self.body.len()).finish()
    }
}

/// The request for `body` (from [`Profile::request_body`]) with `creds`.
/// Headers in the app's order; no `accept-encoding`, as this client cannot
/// decompress (the app sends `gzip, deflate, br`; the 201 is small JSON).
#[must_use]
pub fn build_offer_request(profile: &Profile, creds: &Credentials, body: Vec<u8>) -> OfferRequest {
    let mut headers = vec![("content-type".to_owned(), Field::Plain("application/json".to_owned()))];
    headers.extend(profile.headers.iter().map(|(k, v)| (k.clone(), Field::Plain(v.clone()))));
    headers.push(("authorization".to_owned(), Field::Secret(Secret::new(format!("Bearer {}", creds.access_token.expose())))));
    headers.push(("chatgpt-account-id".to_owned(), Field::Secret(creds.account_id.clone())));
    OfferRequest { url: profile.endpoint.clone(), headers, body }
}

/// The server's answer: its session and its SDP. `Debug` shows neither:
/// the SDP carries the ICE password and the DTLS fingerprint.
#[derive(Clone, PartialEq, Eq)]
pub struct Answer {
    pub session_id: String,
    pub sdp: String,
}

impl fmt::Debug for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Answer").field("session_id", &"<redacted>").field("sdp_bytes", &self.sdp.len()).finish()
    }
}

/// Whether an offer may go to `url`: with real credentials only `https` to
/// [`REAL_HOST`] (default port); with fake ones (`real_credentials` false)
/// only a loopback address, so a test that is set up wrong never reaches the
/// network; nothing else.
pub fn check_endpoint(url: &str, real_credentials: bool) -> Result<(), SkydiveError> {
    let url = reqwest::Url::parse(url).map_err(|_| SkydiveError::EndpointRefused("the endpoint is not a URL"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(SkydiveError::EndpointRefused("the endpoint carries a user name or password"));
    }
    let host = url.host_str().unwrap_or_default();
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    match url.scheme() {
        "https" if real_credentials && url.host_str() == Some(REAL_HOST) && url.port().is_none() => Ok(()),
        "https" | "http" if loopback && !real_credentials => Ok(()),
        "https" | "http" if !real_credentials => Err(SkydiveError::EndpointRefused("fake credentials go only to a loopback test server")),
        "https" | "http" if loopback => Err(SkydiveError::EndpointRefused("real credentials go only to https://chatgpt.com")),
        "https" => Err(SkydiveError::EndpointRefused("credentials go only to https://chatgpt.com or a loopback test server")),
        _ => Err(SkydiveError::EndpointRefused("the endpoint must be https://chatgpt.com, or loopback with fake credentials")),
    }
}

/// The outcome of one POST, from its status and body.
pub fn validate_answer(status: u16, body: &[u8]) -> Result<Answer, SkydiveError> {
    match status {
        201 => parse_answer(body).map_err(|why| SkydiveError::OutcomeUnknown(format!("HTTP 201 with an unusable answer: {why}"), None)),
        401 => Err(SkydiveError::Unauthorized),
        200..=299 => Err(SkydiveError::OutcomeUnknown(format!("HTTP {status}, not 201"), None)),
        500..=599 => Err(SkydiveError::ServerError { status }),
        _ => Err(SkydiveError::Rejected { status, code: error_code(body) }),
    }
}

fn parse_answer(body: &[u8]) -> Result<Answer, &'static str> {
    // The parser's own error could quote the body, so it is dropped.
    let CreateSessionResponse { session, transport } =
        serde_json::from_slice(body).map_err(|_| "not JSON with a session.id and a transport.sdp")?;
    let (session_id, sdp) = (session.id, transport.sdp);
    if session_id.is_empty() {
        return Err("no session.id");
    }
    if !sdp.starts_with("v=0") {
        return Err("transport.sdp is not SDP");
    }
    if !sdp.contains("m=application") {
        return Err("the answer has no data channel");
    }
    Ok(Answer { session_id: session_id.into_owned(), sdp: sdp.into_owned() })
}

/// `error.code` (or `code`) of an error body, when it is short and plain.
fn error_code(body: &[u8]) -> Option<String> {
    // By hand: the code is wanted even when the rest of the body is not the protocol's `ErrorResponse`.
    let doc: Value = serde_json::from_slice(body).ok()?;
    let code = doc["error"]["code"].as_str().or_else(|| doc["code"].as_str())?;
    (code.len() <= ERROR_CODE_MAX && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')).then(|| code.to_owned())
}

/// When the POST's phases happened (absolute; the caller subtracts its
/// own start). Times only: no header, id or body.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PostStamps {
    /// The request went to the HTTP stack (first attempt).
    pub post_sent: Option<Instant>,
    /// The response status and headers arrived (last attempt).
    pub response_headers: Option<Instant>,
    /// The whole answer body was read (last attempt).
    pub answer_body: Option<Instant>,
    /// At most two POSTs, including the one an authorization refresh retried.
    pub attempts: [Option<PostAttempt>; 2],
}

/// Safe metadata about one POST.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PostAttempt {
    pub sent: Instant,
    pub headers: Option<Instant>,
    pub body: Option<Instant>,
    pub status: Option<u16>,
}

/// Sends offers.
pub struct SignallingClient {
    http: reqwest::Client,
    profile: Profile,
}

impl SignallingClient {
    /// A client for `profile.endpoint`, which must pass [`check_endpoint`]
    /// for real or for fake credentials; [`SignallingClient::post_offer`]
    /// checks it again for the credentials it is given.
    pub fn new(profile: Profile) -> Result<SignallingClient, SkydiveError> {
        check_endpoint(&profile.endpoint, true).or_else(|_| check_endpoint(&profile.endpoint, false))?;
        let http = reqwest::Client::builder()
            .timeout(profile.request_timeout)
            // The bearer token must not follow a redirect anywhere.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| SkydiveError::Setup(format!("HTTP client: {e}")))?;
        Ok(SignallingClient { http, profile })
    }

    #[must_use]
    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    /// POSTs `body`. On 401 the credentials are refreshed and the offer
    /// sent once more; nothing else is retried.
    pub async fn post_offer(&self, credentials: &dyn CredentialSource, body: Vec<u8>) -> Result<Answer, SkydiveError> {
        self.post_offer_stamped(credentials, body, &mut PostStamps::default()).await
    }

    /// As [`SignallingClient::post_offer`], noting when the phases happened
    /// in `stamps`, which are filled even when the POST fails.
    pub async fn post_offer_stamped(
        &self,
        credentials: &dyn CredentialSource,
        body: Vec<u8>,
        stamps: &mut PostStamps,
    ) -> Result<Answer, SkydiveError> {
        // Before the credentials are even read.
        check_endpoint(&self.profile.endpoint, credentials.is_real())?;
        let creds = credentials.current()?;
        match self.send_once(&creds, body.clone(), stamps).await {
            Err(SkydiveError::Unauthorized) => {
                let fresh = credentials.refresh(&creds)?;
                self.send_once(&fresh, body, stamps).await
            }
            other => other,
        }
    }

    async fn send_once(&self, creds: &Credentials, body: Vec<u8>, stamps: &mut PostStamps) -> Result<Answer, SkydiveError> {
        let request = build_offer_request(&self.profile, creds, body);
        let mut builder = self.http.post(&request.url);
        for (name, value) in request.wire_headers()? {
            builder = builder.header(name, value);
        }
        let sent = Instant::now();
        let n = usize::from(stamps.post_sent.is_some());
        stamps.post_sent.get_or_insert(sent);
        stamps.attempts[n] = Some(PostAttempt { sent, headers: None, body: None, status: None });
        let response = builder.body(request.body).send().await.map_err(classify_send_error)?;
        let headers = Some(Instant::now());
        stamps.response_headers = headers;
        let status = response.status().as_u16();
        let body = response.bytes().await;
        stamps.answer_body = Some(Instant::now());
        stamps.attempts[n] = Some(PostAttempt { sent, headers, body: stamps.answer_body, status: Some(status) });
        match body {
            Ok(bytes) => validate_answer(status, &bytes),
            // The status is known; only the body went missing.
            Err(_) if status == 401 => Err(SkydiveError::Unauthorized),
            Err(_) if (400..500).contains(&status) => Err(SkydiveError::Rejected { status, code: None }),
            Err(e) => {
                let stage = if e.is_timeout() { "timed out at stage answer" } else { "cut off at stage answer" };
                Err(SkydiveError::OutcomeUnknown(format!("HTTP {status}, then the answer {stage}: {}", e.without_url()), Some("answer")))
            }
        }
    }
}

/// A send failure: before the request left (retry-safe), or after it may
/// have reached the server (outcome unknown).
fn classify_send_error(e: reqwest::Error) -> SkydiveError {
    let (builder, connect, timeout) = (e.is_builder(), e.is_connect(), e.is_timeout());
    let why = e.without_url();
    if builder {
        return SkydiveError::Setup(format!("cannot build the request: {why}"));
    }
    if connect {
        return SkydiveError::Unavailable(why.to_string());
    }
    let stage = if timeout { "timed out at stage POST, waiting for the response" } else { "failed at stage POST" };
    SkydiveError::OutcomeUnknown(format!("the request may have reached the server; {stage}: {why}"), Some("POST"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::Profile;

    fn creds() -> Credentials {
        Credentials { access_token: Secret::new("tok-SECRET"), account_id: Secret::new("acct-SECRET") }
    }

    #[test]
    fn the_request_carries_the_app_headers_and_hides_the_secrets() {
        let p = Profile::macos_recorded().unwrap();
        let body = p.request_body(&p.template_init(), "v=0\r\n").unwrap();
        let r = build_offer_request(&p, &creds(), body.clone());
        assert_eq!(r.url, "https://chatgpt.com/realtime/sd");
        assert_eq!(r.body, body);
        assert_eq!(
            r.shown_headers(),
            [
                ("content-type", Some("application/json")),
                ("accept", Some("*/*")),
                ("accept-language", Some("en-GB,en;q=0.9")),
                ("priority", Some("u=3")),
                ("oai-client-version", Some("26.1213.1002518")),
                ("user-agent", Some("Skydive/1.0 (macOS) SkydiveEvents/1")),
                ("authorization", None),
                ("chatgpt-account-id", None),
            ]
        );
        let wire = r.wire_headers().unwrap();
        let header = |name: &str| wire.iter().find(|(k, _)| *k == name).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(header("authorization"), "Bearer tok-SECRET");
        assert!(header("authorization").is_sensitive());
        assert_eq!(header("chatgpt-account-id"), "acct-SECRET");
        assert!(header("chatgpt-account-id").is_sensitive());
        assert!(!header("user-agent").is_sensitive());
        assert!(!format!("{:?}", header("authorization")).contains("SECRET"));
        let shown = format!("{r:?}");
        assert!(!shown.contains("SECRET"), "{shown}");
        assert!(shown.contains("authorization: <redacted>"));
    }

    #[test]
    fn a_201_answer_is_checked() {
        let ok = br#"{"session":{"id":"sess_1"},"transport":{"sdp":"v=0\r\nm=audio 9\r\nm=application 9\r\n"}}"#;
        let a = validate_answer(201, ok).unwrap();
        assert_eq!(a.session_id, "sess_1");
        assert!(a.sdp.starts_with("v=0"));
        for bad in [&b"nope"[..], br#"{"session":{},"transport":{"sdp":"v=0"}}"#, br#"{"session":{"id":"s"},"transport":{"sdp":"x"}}"#] {
            assert!(matches!(validate_answer(201, bad), Err(SkydiveError::OutcomeUnknown(..))));
        }
        let shown = format!("{a:?}");
        assert!(!shown.contains("sess_1") && !shown.contains("v=0"), "{shown}");
        let no_dc = br#"{"session":{"id":"s"},"transport":{"sdp":"v=0\r\nm=audio 9\r\n"}}"#;
        assert!(matches!(validate_answer(201, no_dc), Err(SkydiveError::OutcomeUnknown(..))));
    }

    #[test]
    fn statuses_map_to_typed_errors() {
        assert_eq!(validate_answer(401, b""), Err(SkydiveError::Unauthorized));
        let body = br#"{"error":{"type":"invalid_request_error","code":"invalid_offer","message":"A video track is required."}}"#;
        assert_eq!(validate_answer(400, body), Err(SkydiveError::Rejected { status: 400, code: Some("invalid_offer".into()) }));
        assert_eq!(validate_answer(403, b"<html>"), Err(SkydiveError::Rejected { status: 403, code: None }));
        assert!(matches!(validate_answer(502, b""), Err(SkydiveError::ServerError { status: 502 })));
        assert!(matches!(validate_answer(200, b"{}"), Err(SkydiveError::OutcomeUnknown(..))));
        // A code that is not a plain token is not echoed.
        let odd = br#"{"error":{"code":"Bearer abc def"}}"#;
        assert_eq!(validate_answer(400, odd), Err(SkydiveError::Rejected { status: 400, code: None }));
    }

    #[test]
    fn real_credentials_go_only_to_chatgpt_over_https() {
        assert!(check_endpoint("https://chatgpt.com/realtime/sd", true).is_ok());
        for refused in [
            "http://chatgpt.com/realtime/sd",
            "https://chatgpt.com:8443/realtime/sd",
            "https://evil.example/realtime/sd",
            "https://chatgpt.com.evil.example/realtime/sd",
            "https://user:pw@chatgpt.com/realtime/sd",
            "http://127.0.0.1:9/realtime/sd",
            "https://localhost/realtime/sd",
            "ftp://chatgpt.com/x",
            "not a url",
        ] {
            let err = check_endpoint(refused, true).unwrap_err();
            assert_eq!(err.reason(), "ENDPOINT_REFUSED", "{refused}");
            assert!(err.retry_safe());
        }
    }

    #[test]
    fn fake_credentials_go_only_to_loopback() {
        for allowed in ["http://127.0.0.1:9/realtime/sd", "http://localhost:9/x", "http://[::1]:9/x", "https://127.0.0.1:9/x"] {
            assert!(check_endpoint(allowed, false).is_ok(), "{allowed}");
        }
        // Never the network, the real server included: a test home set up wrong stays here.
        for refused in
            ["https://chatgpt.com/realtime/sd", "http://10.0.0.1/x", "http://example.com/x", "https://example.com/x", "ftp://127.0.0.1/x"]
        {
            let err = check_endpoint(refused, false).unwrap_err();
            assert_eq!(err.reason(), "ENDPOINT_REFUSED", "{refused}");
        }
        assert!(SignallingClient::new(Profile::macos_recorded().unwrap()).is_ok(), "the real endpoint, for real credentials");
        let mut profile = Profile::macos_recorded().unwrap();
        profile.endpoint = "http://example.com/realtime/sd".into();
        assert!(SignallingClient::new(profile).is_err());
    }
}
