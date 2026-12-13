//! A fake Port OS token service over real HTTP on `127.0.0.1`, for testing
//! the `portos` binary's cloud commands end to end without the internet.
//! It approves the device code on the first poll and records every
//! request. The browser sign-in's `GET /oauth/authorize` approves at once
//! and redirects to the loopback callback with a code (or with
//! `error=access_denied`, see [`FakeTokenService::set_authorize_error`]),
//! and `/auth/token` redeems that code once, checking PKCE, the redirect,
//! the resource and that the DPoP proof's key is the code's `dpop_jkt`;
//! [`sign_in_with_browser`] plays the browser. It also takes `POST /messages` (the API's uplink) with 202, and
//! the pairing exchange (`POST /plugin-auth-code-exchanges`) with 200, after
//! which a refresh issues the paired access token. DPoP proofs and form
//! rules are verified by `portos-cloud`'s own scripted service; this one
//! checks only what the binary must send.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use serde_json::{Value, json};

/// One request the service received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub path: String,
    pub form: BTreeMap<String, String>,
    pub dpop: bool,
    /// The raw body (JSON for `/messages` and the pairing exchange).
    pub body: String,
    pub authorization: Option<String>,
    pub idempotency_key: Option<String>,
}

#[derive(Default)]
struct State {
    requests: Vec<Request>,
    revoke_status: Option<u16>,
    device_code_error: Option<String>,
    access_token: Option<String>,
    paired_access_token: Option<String>,
    paired: bool,
    authorize_error: Option<String>,
    /// Codes `/oauth/authorize` gave out, by code.
    codes: BTreeMap<String, Code>,
    /// `/auth/token` waits while this is set, as a slow Port OS Cloud.
    hold_token: bool,
    /// A `/auth/token` request is waiting.
    token_waiting: bool,
}

/// What redeeming an authorization code must match.
#[derive(Clone)]
struct Code {
    challenge: String,
    jkt: String,
    redirect_uri: String,
    resource: String,
    used: bool,
}

/// The running service; stopped when dropped.
pub struct FakeTokenService {
    url: String,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FakeTokenService {
    /// Listens on an ephemeral port.
    ///
    /// # Panics
    /// If it cannot bind.
    #[must_use]
    #[allow(clippy::panic)] // a test fixture that cannot start fails the test
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("bind: {e}"));
        let url = format!("http://{}", listener.local_addr().unwrap_or_else(|e| panic!("addr: {e}")));
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (state, stop, url) = (state.clone(), stop.clone(), url.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    if let Ok(stream) = stream {
                        let _ = serve(stream, &state, &url, &stop);
                    }
                }
            })
        };
        Self { url, state, stop, thread: Some(thread) }
    }

    /// `http://127.0.0.1:<port>`, for `[device_client] auth_url`.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    #[must_use]
    pub fn requests(&self) -> Vec<Request> {
        lock(&self.state).requests.clone()
    }

    /// Points the home's `[device_client] auth_url` and `api_url` here.
    ///
    /// # Panics
    /// If `portos.toml` cannot be read or written, or has no `[device_client]`.
    #[allow(clippy::panic)]
    pub fn configure(&self, home: &crate::TestHome) {
        let file = home.home.config_file();
        let text = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        let url = &self.url;
        let text = text.replacen(
            "[device_client]
",
            &format!(
                "[device_client]
auth_url = \"{url}\"
api_url = \"{url}\"
"
            ),
            1,
        );
        assert!(text.contains(url.as_str()), "portos.toml has no [device_client] table");
        std::fs::write(&file, text).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    }

    /// How `/auth/token` answers a poll for the device code: `None` (the
    /// default) approves it; otherwise an OAuth error such as
    /// `authorization_pending` or `access_denied`.
    pub fn set_device_code_error(&self, error: Option<&str>) {
        lock(&self.state).device_code_error = error.map(str::to_owned);
    }

    /// The access token `/auth/token` issues (default `at-test`).
    pub fn set_access_token(&self, token: &str) {
        lock(&self.state).access_token = Some(token.to_owned());
    }

    /// The access token a refresh issues once the pairing exchange was
    /// made (default: the same as before it). The exchange answers with
    /// [`FAKE_AUTH_LINK`](crate::FAKE_AUTH_LINK), which [`device_token`](crate::device_token) names.
    pub fn set_paired_access_token(&self, token: &str) {
        lock(&self.state).paired_access_token = Some(token.to_owned());
    }

    /// The `POST /messages` bodies received so far, as JSON.
    #[must_use]
    pub fn messages(&self) -> Vec<Value> {
        self.requests().iter().filter(|r| r.path == "/messages").filter_map(|r| serde_json::from_str(&r.body).ok()).collect()
    }

    /// How `GET /oauth/authorize` answers: `None` (the default) approves
    /// and redirects with a code; otherwise it redirects with this OAuth
    /// error, such as `access_denied` (Cancel on the consent page).
    pub fn set_authorize_error(&self, error: Option<&str>) {
        lock(&self.state).authorize_error = error.map(str::to_owned);
    }

    /// The status `/auth/revoke` answers with (default 200).
    /// While `hold` is true, `/auth/token` requests wait before they are
    /// answered (and recorded), so a test can act while one is in flight.
    pub fn hold_token(&self, hold: bool) {
        lock(&self.state).hold_token = hold;
    }

    /// Whether a `/auth/token` request is waiting for [`Self::hold_token`].
    #[must_use]
    pub fn token_held(&self) -> bool {
        lock(&self.state).token_waiting
    }

    pub fn set_revoke_status(&self, status: u16) {
        lock(&self.state).revoke_status = Some(status);
    }
}

impl Drop for FakeTokenService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so it sees `stop`.
        let _ = TcpStream::connect(self.url.trim_start_matches("http://"));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn serve(stream: TcpStream, state: &Mutex<State>, url: &str, stop: &AtomicBool) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
    let (mut length, mut dpop) = (0usize, None::<String>);
    let (mut authorization, mut idempotency_key) = (None, None);
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header.trim().is_empty() {
            break;
        }
        let (name, value) = header.split_once(':').unwrap_or((&header, ""));
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse().unwrap_or(0),
            "dpop" => dpop = Some(value.trim().to_owned()),
            "authorization" => authorization = Some(value.trim().to_owned()),
            "idempotency-key" => idempotency_key = Some(value.trim().to_owned()),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let body = String::from_utf8_lossy(&body).into_owned();
    let json = path == "/messages" || path == EXCHANGES;
    let form = if json { BTreeMap::new() } else { parse_form(&body) };
    if path == "/auth/token" && lock(state).hold_token {
        lock(state).token_waiting = true;
        while lock(state).hold_token && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        lock(state).token_waiting = false;
    }
    let (status, reply, location) = if let Some(query) = path.strip_prefix("/oauth/authorize?") {
        let (status, location) = authorize(&parse_form(query), state);
        (status, json!({}), location)
    } else {
        let (status, reply) = respond(&path, &form, dpop.as_deref(), state, url);
        (status, reply, None)
    };
    lock(state).requests.push(Request { path, form, dpop: dpop.is_some(), body, authorization, idempotency_key });
    let text = reply.to_string();
    let location = location.map_or_else(String::new, |l| format!("Location: {l}\r\n"));
    let mut stream = stream;
    write!(
        stream,
        "HTTP/1.1 {status} X\r\n{location}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    )?;
    stream.flush()
}

/// `GET /oauth/authorize`: checks the wire contract's parameters and, as a
/// user who approves at once, redirects to the loopback callback with a
/// code and the `state` (or with the configured error). A request that
/// breaks the contract gets a 400 and no redirect, as the real page shows
/// an error.
fn authorize(q: &BTreeMap<String, String>, state: &Mutex<State>) -> (u16, Option<String>) {
    let get = |k: &str| q.get(k).map_or("", String::as_str);
    let redirect = get("redirect_uri");
    let loopback =
        redirect.strip_prefix("http://127.0.0.1:").and_then(|r| r.strip_suffix("/callback")).is_some_and(|p| p.parse::<u16>().is_ok());
    let jkt = get("dpop_jkt");
    let jkt_ok = jkt.len() == 43 && jkt.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let ok = get("response_type") == "code"
        && get("client_id") == "port1/systems/zero/oauth-clients/desktop"
        && get("scope") == "endpoint:read endpoint:write message:read message:send"
        && !get("resource").is_empty()
        && get("code_challenge_method") == "S256"
        && !get("code_challenge").is_empty()
        && !get("state").is_empty()
        && loopback
        && jkt_ok;
    if !ok {
        return (400, None);
    }
    let encode = |v: &str| {
        v.bytes()
            .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
            .collect::<String>()
    };
    let mut s = lock(state);
    if let Some(error) = s.authorize_error.clone() {
        return (302, Some(format!("{redirect}?error={}&state={}", encode(&error), encode(get("state")))));
    }
    let code = format!("code-test-{}", s.codes.len() + 1);
    let entry = Code {
        challenge: get("code_challenge").to_owned(),
        jkt: jkt.to_owned(),
        redirect_uri: redirect.to_owned(),
        resource: get("resource").to_owned(),
        used: false,
    };
    s.codes.insert(code.clone(), entry);
    (302, Some(format!("{redirect}?code={code}&state={}", encode(get("state")))))
}

/// The authorization code grant: the code once, PKCE S256, the same
/// redirect and resource, and a DPoP proof whose key is the code's
/// `dpop_jkt`. The proof's signature is checked by `portos-cloud`'s own
/// scripted service, not here.
fn redeem(form: &BTreeMap<String, String>, dpop: Option<&str>, state: &Mutex<State>) -> Result<(), (&'static str, &'static str)> {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
    use sha2::Digest as _;
    let mut s = lock(state);
    let code = form.get("code").and_then(|c| s.codes.get_mut(c)).ok_or(("invalid_grant", "unknown code"))?;
    if code.used {
        return Err(("invalid_grant", "code already used"));
    }
    code.used = true;
    let code = code.clone();
    let verifier = form.get("code_verifier").map_or("", String::as_str);
    if B64URL.encode(sha2::Sha256::digest(verifier.as_bytes())) != code.challenge {
        return Err(("invalid_grant", "PKCE verification failed"));
    }
    if form.get("redirect_uri") != Some(&code.redirect_uri) {
        return Err(("invalid_grant", "redirect_uri does not match"));
    }
    if form.get("resource").is_none_or(|r| r.is_empty() || *r != code.resource) {
        return Err(("invalid_target", "resource required"));
    }
    // The proof's header carries its public key: its RFC 7638 thumbprint.
    let jkt = dpop.and_then(|proof| {
        let header = B64URL.decode(proof.split('.').next()?).ok()?;
        let header: Value = serde_json::from_slice(&header).ok()?;
        let x = header["jwk"]["x"].as_str()?;
        Some(B64URL.encode(sha2::Sha256::digest(format!(r#"{{"crv":"Ed25519","kty":"OKP","x":"{x}"}}"#))))
    });
    if jkt.as_deref() != Some(code.jkt.as_str()) {
        return Err(("invalid_dpop_proof", "the DPoP proof is not from the key the code is bound to"));
    }
    Ok(())
}

/// Plays the browser for a browser sign-in: opens `authorize_url` (the
/// fake approves at once), follows its redirect to the loopback callback
/// and returns the callback page's status and body.
///
/// # Errors
/// If either request fails, or the authorize page does not redirect.
pub fn sign_in_with_browser(authorize_url: &str) -> std::io::Result<(u16, String)> {
    let (status, location, _) = get(authorize_url)?;
    let location = location.ok_or_else(|| std::io::Error::other(format!("the authorize page answered {status} without a redirect")))?;
    let (status, _, body) = get(&location)?;
    Ok((status, body))
}

/// A plain `GET` of an `http://host:port/path` URL: status, `Location` and body.
///
/// # Errors
/// If the URL is not plain HTTP or the request fails.
pub fn get(url: &str) -> std::io::Result<(u16, Option<String>, String)> {
    let rest = url.strip_prefix("http://").ok_or_else(|| std::io::Error::other(format!("not an http:// URL: {url}")))?;
    let (host, path) = rest.split_once('/').map_or((rest, "/".to_owned()), |(h, p)| (h, format!("/{p}")));
    let mut stream = TcpStream::connect(host)?;
    write!(stream, "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")?;
    stream.flush()?;
    let mut text = String::new();
    stream.read_to_string(&mut text)?;
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let location =
        head.lines().find_map(|l| l.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case("location")).map(|(_, v)| v.trim().to_owned()));
    Ok((status, location, body.to_owned()))
}

const EXCHANGES: &str = "/plugin-auth-code-exchanges";

fn respond(path: &str, form: &BTreeMap<String, String>, dpop: Option<&str>, state: &Mutex<State>, url: &str) -> (u16, Value) {
    let access_token = {
        let s = lock(state);
        let paired = if s.paired { s.paired_access_token.clone() } else { None };
        paired.or_else(|| s.access_token.clone()).unwrap_or_else(|| "at-test".to_owned())
    };
    let tokens = || {
        json!({"access_token": access_token, "refresh_token": "rt-test", "token_type": "Bearer", "expires_in": 3600,
               "scope": "endpoint:read endpoint:write message:read message:send"})
    };
    match path {
        "/auth/device-authorization" => (
            200,
            json!({"device_code": "dc-test", "user_code": "TEST-CODE", "verification_uri": format!("{url}/device"),
                   "expires_in": 600, "interval": 1}),
        ),
        "/auth/token" if form.get("device_code").map(String::as_str) == Some("dc-test") => match lock(state).device_code_error.clone() {
            Some(error) => (400, json!({"error": error})),
            None => (200, tokens()),
        },
        "/auth/token" if form.get("grant_type").map(String::as_str) == Some("refresh_token") => (200, tokens()),
        "/auth/token" if form.get("grant_type").map(String::as_str) == Some("authorization_code") => match redeem(form, dpop, state) {
            Ok(()) => (200, tokens()),
            Err((error, description)) => (400, json!({"error": error, "error_description": description})),
        },
        "/auth/token" => (400, json!({"error": "invalid_grant"})),
        "/auth/revoke" => (lock(state).revoke_status.unwrap_or(200), json!({})),
        "/messages" => (202, json!({"receiptId": "receipt-test"})),
        EXCHANGES => {
            lock(state).paired = true;
            (
                200,
                json!({"id": "port1/principals/p/plugin-auth-code-exchanges/e1", "etag": "\"1\"", "status": "SUCCEEDED",
                         "authLinkId": crate::FAKE_AUTH_LINK}),
            )
        }
        _ => (404, json!({"error": "not_found"})),
    }
}

fn parse_form(body: &str) -> BTreeMap<String, String> {
    body.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, ""))).map(|(k, v)| (decode(k), decode(v))).collect()
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
                if let Some(b) = hex {
                    out.push(b);
                    i += 2;
                } else {
                    out.push(b'%');
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
    use sha2::Digest as _;

    use super::*;

    /// A proof whose header carries the key `x`: all the fake reads.
    fn proof(x: &str) -> String {
        let header = json!({"typ": "dpop+jwt", "alg": "EdDSA", "jwk": {"kty": "OKP", "crv": "Ed25519", "x": x}});
        format!("{}.e30.sig", B64URL.encode(header.to_string()))
    }

    fn jkt(x: &str) -> String {
        B64URL.encode(sha2::Sha256::digest(format!(r#"{{"crv":"Ed25519","kty":"OKP","x":"{x}"}}"#)))
    }

    fn post(url: &str, path: &str, form: &[(&str, &str)], dpop: &str) -> (u16, Value) {
        let host = url.trim_start_matches("http://");
        let body = form
            .iter()
            .map(|(k, v)| format!("{k}={}", v.replace(' ', "+").replace(':', "%3A").replace('/', "%2F")))
            .collect::<Vec<_>>()
            .join("&");
        let mut stream = TcpStream::connect(host).unwrap();
        write!(
            stream,
            "POST {path} HTTP/1.1\r\nHost: {host}\r\nDPoP: {dpop}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        (head.split_whitespace().nth(1).unwrap().parse().unwrap(), serde_json::from_str(body).unwrap())
    }

    fn authorize_url(service: &FakeTokenService, port: u16, x: &str, verifier: &str) -> String {
        let challenge = B64URL.encode(sha2::Sha256::digest(verifier.as_bytes()));
        format!(
            "{}/oauth/authorize?response_type=code&client_id=port1%2Fsystems%2Fzero%2Foauth-clients%2Fdesktop\
             &redirect_uri=http%3A%2F%2F127.0.0.1%3A{port}%2Fcallback&scope=endpoint%3Aread+endpoint%3Awrite+message%3Aread+message%3Asend\
             &resource={}&code_challenge={challenge}&code_challenge_method=S256&state=st-1&dpop_jkt={}",
            service.url(),
            service.url().replace(':', "%3A").replace('/', "%2F"),
            jkt(x)
        )
    }

    #[test]
    fn authorize_redirects_with_a_code_that_redeems_once_with_its_key() {
        let service = FakeTokenService::start();
        let x = B64URL.encode([7u8; 32]);
        let (status, location, _) = get(&authorize_url(&service, 4321, &x, "verifier-1")).unwrap();
        assert_eq!(status, 302);
        let location = location.unwrap();
        assert_eq!(location, "http://127.0.0.1:4321/callback?code=code-test-1&state=st-1");
        let redeem = |dpop: &str, verifier: &str| {
            post(
                service.url(),
                "/auth/token",
                &[
                    ("grant_type", "authorization_code"),
                    ("code", "code-test-1"),
                    ("redirect_uri", "http://127.0.0.1:4321/callback"),
                    ("client_id", "port1/systems/zero/oauth-clients/desktop"),
                    ("code_verifier", verifier),
                    ("resource", service.url()),
                ],
                dpop,
            )
        };
        // Another key than the code's: refused, and the code is spent.
        let (status, body) = redeem(&proof(&B64URL.encode([8u8; 32])), "verifier-1");
        assert_eq!((status, body["error"].as_str()), (400, Some("invalid_dpop_proof")));
        let (status, body) = redeem(&proof(&x), "verifier-1");
        assert_eq!((status, body["error"].as_str()), (400, Some("invalid_grant")), "a reused code");

        // A fresh code with the right key and verifier.
        let (_, location, _) = get(&authorize_url(&service, 4321, &x, "verifier-2")).unwrap();
        assert!(location.unwrap().contains("code=code-test-2"));
        let (status, body) = post(
            service.url(),
            "/auth/token",
            &[
                ("grant_type", "authorization_code"),
                ("code", "code-test-2"),
                ("redirect_uri", "http://127.0.0.1:4321/callback"),
                ("client_id", "port1/systems/zero/oauth-clients/desktop"),
                ("code_verifier", "verifier-2"),
                ("resource", service.url()),
            ],
            &proof(&x),
        );
        assert_eq!((status, body["access_token"].as_str(), body["refresh_token"].as_str()), (200, Some("at-test"), Some("rt-test")));
    }

    #[test]
    fn authorize_can_be_cancelled_and_refuses_a_broken_request() {
        let service = FakeTokenService::start();
        let x = B64URL.encode([7u8; 32]);
        service.set_authorize_error(Some("access_denied"));
        let (status, location, _) = get(&authorize_url(&service, 4321, &x, "v")).unwrap();
        assert_eq!((status, location.as_deref()), (302, Some("http://127.0.0.1:4321/callback?error=access_denied&state=st-1")));
        service.set_authorize_error(None);
        let no_jkt = authorize_url(&service, 4321, &x, "v").replace("&dpop_jkt=", "&other=");
        assert_eq!(get(&no_jkt).unwrap().0, 400, "no dpop_jkt");
        let not_loopback =
            authorize_url(&service, 4321, &x, "v").replace("http%3A%2F%2F127.0.0.1%3A4321", "http%3A%2F%2Fexample.com%3A4321");
        assert_eq!(get(&not_loopback).unwrap().0, 400, "not a loopback redirect");
    }
}
