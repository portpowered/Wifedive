#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex as StdMutex};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64URL};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use sha2::Digest as _;
use tokio::time::Instant;

use super::*;

const AUTH: &str = "https://auth.test";
const RESOURCE: &str = "https://api.test";

fn endpoints() -> Endpoints {
    Endpoints { auth_base: format!("{AUTH}/"), resource: RESOURCE.to_owned() }
}

/// A scripted Port OS token service. It checks every request the way the
/// real one does and records what it would reject in `violations`.
struct SvcState {
    requests: Vec<(String, BTreeMap<String, String>)>,
    violations: Vec<String>,
    jtis: HashSet<String>,
    device_jkt: Option<String>,
    /// Errors the device-code poll gets, in order, before `after_script`.
    poll_script: VecDeque<&'static str>,
    after_script: &'static str,
    refresh_token: String,
    expires_in: u64,
    issued: u32,
    refreshes: u32,
    revoked: bool,
    revoke_unavailable: bool,
    offline: bool,
    pairing: PairingState,
    /// Authorization codes the browser sign-in was given, by code.
    codes: BTreeMap<String, Code>,
    /// A reply `/auth/token` gives instead of its own, when set.
    token_reply: Option<HttpReply>,
}

/// An authorization code from `/oauth/authorize`: what redeeming it must match.
#[derive(Clone)]
struct Code {
    challenge: String,
    jkt: String,
    redirect_uri: String,
    used: bool,
}

/// The auth link paired tokens carry.
const LINK: &str = "port1/principals/p1/auth-links/l1";

/// `/plugin-auth-code-exchanges`.
#[derive(Default)]
struct PairingState {
    /// How it answers, and whether it pairs.
    reply: (u16, bool),
    /// Each exchange: its body, Bearer token and `Idempotency-Key`.
    exchanges: Vec<(Value, String, String)>,
    /// Paired: tokens issued from now on carry an auth link.
    paired: bool,
    /// The `authLinkId` a 200 names, when not the one tokens carry.
    other_link: Option<&'static str>,
}

struct TokenService(StdMutex<SvcState>);
type Svc = Arc<TokenService>;

fn service(poll_script: &[&'static str]) -> Svc {
    Arc::new(TokenService(StdMutex::new(SvcState {
        requests: Vec::new(),
        violations: Vec::new(),
        jtis: HashSet::new(),
        device_jkt: None,
        poll_script: poll_script.iter().copied().collect(),
        after_script: "ok",
        refresh_token: String::new(),
        expires_in: 3600,
        issued: 0,
        refreshes: 0,
        revoked: false,
        revoke_unavailable: false,
        offline: false,
        pairing: PairingState { reply: (200, true), ..PairingState::default() },
        codes: BTreeMap::new(),
        token_reply: None,
    })))
}

impl TokenService {
    fn state(&self) -> std::sync::MutexGuard<'_, SvcState> {
        self.0.lock().unwrap()
    }

    /// Verifies a DPoP proof for `url` and returns its key thumbprint.
    fn verify(s: &mut SvcState, proof: &str, url: &str) -> Result<String, String> {
        let parts: Vec<&str> = proof.split('.').collect();
        let [h, c, sig] = parts[..] else { return Err("not a compact JWS".into()) };
        let header: Value = serde_json::from_slice(&B64URL.decode(h).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        let claims: Value = serde_json::from_slice(&B64URL.decode(c).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        if header["typ"] != "dpop+jwt" || header["alg"] != "EdDSA" || header["jwk"]["kty"] != "OKP" || header["jwk"]["crv"] != "Ed25519" {
            return Err(format!("bad header {header}"));
        }
        let x = header["jwk"]["x"].as_str().ok_or("no x")?;
        let key: [u8; 32] = B64URL.decode(x).ok().and_then(|b| b.try_into().ok()).ok_or("bad x")?;
        let signature: [u8; 64] = B64URL.decode(sig).ok().and_then(|b| b.try_into().ok()).ok_or("bad signature encoding")?;
        VerifyingKey::from_bytes(&key)
            .map_err(|e| e.to_string())?
            .verify(format!("{h}.{c}").as_bytes(), &Signature::from_bytes(&signature))
            .map_err(|_| "signature does not verify".to_owned())?;
        if claims["htm"] != "POST" || claims["htu"] != url {
            return Err(format!("htm/htu {} {} for {url}", claims["htm"], claims["htu"]));
        }
        let jti = claims["jti"].as_str().ok_or("no jti")?.to_owned();
        if jti.len() < 16 || !s.jtis.insert(jti) {
            return Err("jti reused or too short".into());
        }
        let iat = claims["iat"].as_u64().ok_or("no iat")?;
        if iat.abs_diff(unix_now()) > 60 {
            return Err("iat not current".into());
        }
        let jkt = thumbprint_of(x);
        if claims["jkt"] != jkt.as_str() {
            return Err("jkt is not the key's thumbprint".into());
        }
        Ok(jkt)
    }

    fn handle(&self, url: &str, form: &[(&str, &str)], dpop: Option<&str>) -> Result<HttpReply, String> {
        let mut s = self.state();
        if s.offline {
            return Err("connection refused".into());
        }
        let form: BTreeMap<String, String> = form.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        s.requests.push((url.to_owned(), form.clone()));
        if url == format!("{AUTH}/auth/token")
            && let Some(r) = &s.token_reply
        {
            return Ok(HttpReply { status: r.status, body: r.body.clone() });
        }
        // RFC 7009: the refresh token proves the right to revoke; no DPoP.
        if url == format!("{AUTH}/auth/revoke") {
            if dpop.is_some() || form.get("client_id").map(String::as_str) != Some(CLIENT_ID) {
                return Ok(s.violation(format!("revoke {form:?}")));
            }
            if s.revoke_unavailable {
                return Ok(reply(503, &json!({"error": "temporarily_unavailable"})));
            }
            if form.get("token") == Some(&s.refresh_token) {
                s.revoked = true;
            }
            return Ok(reply(200, &json!({})));
        }
        let jkt = match dpop.map(|p| Self::verify(&mut s, p, url)) {
            Some(Ok(jkt)) => jkt,
            Some(Err(e)) => return Ok(s.violation(format!("{url}: {e}"))),
            None => return Ok(s.violation(format!("{url}: no DPoP proof"))),
        };
        if form.get("client_id").map(String::as_str) != Some(CLIENT_ID) || form.get("resource").map(String::as_str) != Some(RESOURCE) {
            return Ok(s.violation(format!("{url}: client_id/resource {form:?}")));
        }
        if url == format!("{AUTH}/auth/device-authorization") {
            if form.get("scope").map(String::as_str) != Some("endpoint:read endpoint:write message:read message:send") {
                return Ok(s.violation(format!("scope {:?}", form.get("scope"))));
            }
            let pubkey = STANDARD.decode(form.get("device_pubkey").map_or("", String::as_str)).unwrap_or_default();
            if thumbprint_of(&B64URL.encode(&pubkey)) != jkt {
                return Ok(s.violation("device_pubkey is not the DPoP key".into()));
            }
            s.device_jkt = Some(jkt);
            return Ok(reply(
                200,
                &json!({"device_code": "dc-1", "user_code": "WXYZ-1234", "verification_uri": "https://portos.test/device",
                        "expires_in": 600, "interval": 5}),
            ));
        }
        if url != format!("{AUTH}/auth/token") {
            return Ok(reply(404, &json!({"error": "not_found"})));
        }
        if form.get("grant_type").map(String::as_str) == Some("authorization_code") {
            return Ok(s.redeem(&form, &jkt));
        }
        if s.device_jkt.as_deref() != Some(jkt.as_str()) {
            return Ok(s.violation("token request with a key other than the authorized one".into()));
        }
        match form.get("grant_type").map(String::as_str) {
            Some(DEVICE_CODE_GRANT) => {
                if form.get("device_code").map(String::as_str) != Some("dc-1") {
                    return Ok(s.violation("wrong device code".into()));
                }
                let next = s.poll_script.pop_front().unwrap_or(s.after_script);
                if next == "ok" { Ok(s.issue()) } else { Ok(reply(400, &json!({"error": next}))) }
            }
            Some("refresh_token") => {
                s.refreshes += 1;
                if s.revoked || form.get("refresh_token") != Some(&s.refresh_token) {
                    return Ok(reply(400, &json!({"error": "invalid_grant", "error_description": "refresh token is not valid"})));
                }
                Ok(s.issue())
            }
            other => Ok(s.violation(format!("grant_type {other:?}"))),
        }
    }
}

impl TokenService {
    /// The browser on the consent page, approving: checks the authorize URL
    /// and returns the code the callback would carry.
    fn authorize(&self, url: &str) -> Result<String, String> {
        let parsed = reqwest::Url::parse(url).map_err(|e| e.to_string())?;
        if parsed.as_str().split('?').next() != Some(&format!("{AUTH}/oauth/authorize")) {
            return Err(format!("authorize at {url}"));
        }
        let q: BTreeMap<String, String> = parsed.query_pairs().into_owned().collect();
        let want = [
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("scope", "endpoint:read endpoint:write message:read message:send"),
            ("resource", RESOURCE),
            ("code_challenge_method", "S256"),
        ];
        for (k, v) in want {
            if q.get(k).map(String::as_str) != Some(v) {
                return Err(format!("{k} is {:?}", q.get(k)));
            }
        }
        let redirect = q.get("redirect_uri").ok_or("no redirect_uri")?;
        let port = redirect.strip_prefix("http://127.0.0.1:").and_then(|r| r.strip_suffix("/callback")).ok_or("not a loopback redirect")?;
        port.parse::<u16>().map_err(|e| e.to_string())?;
        let jkt = q.get("dpop_jkt").ok_or("no dpop_jkt")?;
        if jkt.len() != 43 || !jkt.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err(format!("dpop_jkt {jkt:?}"));
        }
        if q.get("state").is_none_or(|s| s.len() != 43) {
            return Err("state".into());
        }
        let mut s = self.state();
        let code = format!("code-{}", s.codes.len() + 1);
        let challenge = q.get("code_challenge").cloned().ok_or("no code_challenge")?;
        s.codes.insert(code.clone(), Code { challenge, jkt: jkt.clone(), redirect_uri: redirect.clone(), used: false });
        Ok(code)
    }
}

impl SvcState {
    /// The authorization code grant for a DPoP-bound code: PKCE, the same
    /// redirect, single use, and a proof from the key the code is bound to.
    fn redeem(&mut self, form: &BTreeMap<String, String>, jkt: &str) -> HttpReply {
        let Some(code) = form.get("code").and_then(|c| self.codes.get_mut(c)) else {
            return reply(400, &json!({"error": "invalid_grant"}));
        };
        if code.used {
            return reply(400, &json!({"error": "invalid_grant", "error_description": "code already used"}));
        }
        code.used = true;
        let code = code.clone();
        let verifier = form.get("code_verifier").map_or("", String::as_str);
        if B64URL.encode(sha2::Sha256::digest(verifier.as_bytes())) != code.challenge {
            return reply(400, &json!({"error": "invalid_grant", "error_description": "PKCE"}));
        }
        if form.get("redirect_uri") != Some(&code.redirect_uri) {
            return self.violation(format!("redirect_uri {:?}", form.get("redirect_uri")));
        }
        if jkt != code.jkt {
            return reply(400, &json!({"error": "invalid_dpop_proof"}));
        }
        self.device_jkt = Some(jkt.to_owned());
        self.issue()
    }

    fn violation(&mut self, v: String) -> HttpReply {
        self.violations.push(v);
        reply(400, &json!({"error": "invalid_request"}))
    }

    fn issue(&mut self) -> HttpReply {
        self.issued += 1;
        self.refresh_token = format!("rt-{}", self.issued);
        let access_token = if self.pairing.paired {
            let claims = json!({crate::ws::AUTH_LINK_CLAIM: LINK, "n": self.issued});
            format!("e30.{}.sig", B64URL.encode(claims.to_string()))
        } else {
            format!("at-{}", self.issued)
        };
        reply(
            200,
            &json!({"access_token": access_token, "refresh_token": self.refresh_token, "token_type": "Bearer",
                    "expires_in": self.expires_in, "scope": SCOPES.join(" ")}),
        )
    }
}

fn reply(status: u16, body: &Value) -> HttpReply {
    HttpReply { status, body: body.to_string().into_bytes() }
}

impl Http for Svc {
    fn post_form(&self, url: &str, form: &[(&str, &str)], dpop: Option<&str>) -> impl Future<Output = Result<HttpReply, String>> + Send {
        let result = self.handle(url, form, dpop);
        async move {
            // Let other callers run between request and reply.
            tokio::task::yield_now().await;
            result
        }
    }

    fn post_json(
        &self,
        url: &str,
        body: &Value,
        bearer: &str,
        idempotency_key: &str,
    ) -> impl Future<Output = Result<HttpReply, String>> + Send {
        let mut s = self.state();
        let result = if s.offline {
            Err("connection refused".to_owned())
        } else if url != format!("{RESOURCE}/plugin-auth-code-exchanges") {
            Ok(reply(404, &json!({"code": "NOT_FOUND"})))
        } else {
            s.pairing.exchanges.push((body.clone(), bearer.to_owned(), idempotency_key.to_owned()));
            let (status, pairs) = s.pairing.reply;
            s.pairing.paired |= pairs;
            Ok(match status {
                200 => reply(200, &json!({"status": "SUCCEEDED", "authLinkId": s.pairing.other_link.unwrap_or(LINK)})),
                409 => reply(409, &json!({"family": "CONFLICT", "code": "IDEMPOTENCY_KEY_IN_FLIGHT", "message": "in flight"})),
                other => reply(other, &json!({"family": "FORBIDDEN", "code": "FORBIDDEN", "message": "no"})),
            })
        };
        async move { result }
    }
}

fn pairing() -> Pairing {
    Pairing {
        plugin_id: "port1/systems/zero/plugins/ba3ab3a3-c7ea-4eaa-90a7-4ecd28fe856f".into(),
        device_id: "7d2e4f60-1a3b-4c5d-8e9f-0a1b2c3d4e5f".into(),
        device_name: Some("Studio PC".into()),
        model: "Port OS Desktop".into(),
    }
}

#[tokio::test]
async fn pairing_exchanges_the_link_then_refreshes_for_a_token_with_an_auth_link() {
    let f = Fixture::new(&[]);
    let tokens = linked(&f).await;
    let token = tokens.pair(&pairing()).await.unwrap();
    assert!(auth_link_of(&token).is_some(), "{token}");
    f.assert_no_violations();
    let exchanges = f.svc.state().pairing.exchanges.clone();
    let refreshes = f.svc.state().refreshes;
    assert_eq!(exchanges.len(), 1);
    let (body, bearer, key) = &exchanges[0];
    assert_eq!(
        body,
        &json!({"principalId": "~self", "pluginId": "port1/systems/zero/plugins/ba3ab3a3-c7ea-4eaa-90a7-4ecd28fe856f",
                "pluginAuthenticationData": {"deviceId": "7d2e4f60-1a3b-4c5d-8e9f-0a1b2c3d4e5f", "deviceName": "Studio PC", "model": "Port OS Desktop"}})
    );
    assert_eq!(bearer, "at-1", "the exchange is made with the link's access token");
    assert!(key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()), "{key}");
    assert_eq!(refreshes, 1);
    assert_eq!(f.stored().unwrap().access_token, token, "the paired token is stored");

    // Paired: nothing more to do, also after a restart.
    assert_eq!(f.tokens().pair(&pairing()).await.unwrap(), token);
    assert_eq!(f.svc.state().pairing.exchanges.len(), 1);
}

#[tokio::test]
async fn pairing_that_is_refused_or_does_not_take_is_a_typed_error() {
    // An exchange in flight, or a sign-in paired already: the refresh shows it took.
    let f = Fixture::new(&[]);
    let tokens = linked(&f).await;
    f.svc.state().pairing.reply = (409, true);
    assert!(auth_link_of(&tokens.pair(&pairing()).await.unwrap()).is_some());

    // Refused: no refresh, and the link is kept.
    let f = Fixture::new(&[]);
    let tokens = linked(&f).await;
    f.svc.state().pairing.reply = (403, false);
    let e = tokens.pair(&pairing()).await.unwrap_err();
    assert_eq!(reason(&e), ("DENIED", "PAIRING_REFUSED"), "{e:?}");
    assert_eq!(f.svc.state().refreshes, 0);
    assert!(tokens.is_linked().await);

    // Accepted, but the refreshed token still has no auth link. Trying
    // again sends the same request under the same key.
    f.svc.state().pairing.reply = (200, false);
    let e = tokens.pair(&pairing()).await.unwrap_err();
    assert_eq!(reason(&e), ("UNAVAILABLE", "PAIRING_INCOMPLETE"), "{e:?}");
    let _ = tokens.pair(&pairing()).await.unwrap_err();
    let exchanges = f.svc.state().pairing.exchanges.clone();
    assert_eq!(exchanges.len(), 3);
    assert_eq!(exchanges[1].2, exchanges[2].2, "a retry reuses the key");

    // A server error is not a refusal.
    f.svc.state().pairing.reply = (503, false);
    assert_eq!(reason(&tokens.pair(&pairing()).await.unwrap_err()), ("UNAVAILABLE", "CLOUD_REJECTED"));

    // Paired, but the refreshed token names another auth link than the
    // exchange returned: connecting would act as that other link.
    let f = Fixture::new(&[]);
    let tokens = linked(&f).await;
    f.svc.state().pairing.other_link = Some("port1/principals/p1/auth-links/l2");
    let e = tokens.pair(&pairing()).await.unwrap_err();
    assert_eq!(reason(&e), ("UNAVAILABLE", "PAIRING_INCOMPLETE"), "{e:?}");
}

struct Fixture {
    svc: Svc,
    _dir: tempfile::TempDir,
    home: portos_config::Home,
}

impl Fixture {
    fn new(poll_script: &[&'static str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = portos_config::Home::new(dir.path());
        Self { svc: service(poll_script), _dir: dir, home }
    }

    fn tokens(&self) -> Tokens<Svc, FileGrantStore> {
        Tokens::open(self.svc.clone(), endpoints(), FileGrantStore::new(&self.home)).unwrap()
    }

    fn stored(&self) -> Option<Grant> {
        FileGrantStore::new(&self.home).load().unwrap()
    }

    fn assert_no_violations(&self) {
        let v = &self.svc.state().violations;
        assert!(v.is_empty(), "the token service would reject: {v:?}");
    }
}

fn reason(e: &RpcError) -> (&str, &str) {
    (e.kind().unwrap_or(""), e.data.as_ref().and_then(|d| d["reason"].as_str()).unwrap_or(""))
}

async fn linked(f: &Fixture) -> Tokens<Svc, FileGrantStore> {
    let tokens = f.tokens();
    tokens.link(|_| {}).await.unwrap();
    tokens
}

#[tokio::test(start_paused = true)]
async fn f10_link_runs_the_device_code_flow_with_dpop_and_stores_the_grant() {
    let f = Fixture::new(&["authorization_pending", "slow_down", "authorization_pending"]);
    let tokens = f.tokens();
    assert!(!tokens.is_linked().await);
    let started = Instant::now();
    let mut shown = None;
    tokens.link(|auth| shown = Some((auth.user_code.clone(), auth.verification_uri.clone()))).await.unwrap();

    assert_eq!(shown.unwrap(), ("WXYZ-1234".to_owned(), "https://portos.test/device".to_owned()));
    f.assert_no_violations();
    // Polls at 0, 5 (pending), 15 (slow_down: +5) and 25 s.
    assert_eq!(started.elapsed(), Duration::from_secs(25));
    let requests = f.svc.state().requests.clone();
    assert_eq!(requests.len(), 5, "{requests:?}");
    assert!(requests[1..].iter().all(|(_, form)| form["grant_type"] == DEVICE_CODE_GRANT));

    // The grant survives a restart, bound to the key that was authorized.
    let reopened = f.tokens();
    assert!(reopened.is_linked().await);
    assert_eq!(reopened.access_token().await.unwrap(), "at-1");
    assert_eq!(f.stored().unwrap().refresh_token.as_deref(), Some("rt-1"));
    let status = reopened.status().await;
    assert_eq!(status["linked"], true);
    assert!(!status.to_string().contains("at-1") && !status.to_string().contains("rt-1"), "{status}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(f.home.private_dir().join("cloud/grant.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "the grant file is private");
    }
}

#[tokio::test(start_paused = true)]
async fn f10_a_declined_or_expired_link_stores_nothing() {
    let f = Fixture::new(&["authorization_pending", "access_denied"]);
    let e = f.tokens().link(|_| {}).await.unwrap_err();
    assert_eq!(reason(&e), ("DENIED", "LINK_DENIED"));
    assert!(f.stored().is_none());

    let f = Fixture::new(&["expired_token"]);
    assert_eq!(reason(&f.tokens().link(|_| {}).await.unwrap_err()), ("TIMEOUT", "LINK_EXPIRED"));

    // A code that is never approved stops polling when it expires (600 s).
    let f = Fixture::new(&[]);
    f.svc.state().after_script = "authorization_pending";
    let started = Instant::now();
    assert_eq!(reason(&f.tokens().link(|_| {}).await.unwrap_err()), ("TIMEOUT", "LINK_EXPIRED"));
    assert!(started.elapsed() <= Duration::from_secs(600), "{:?}", started.elapsed());
    assert!(f.stored().is_none());
    f.assert_no_violations();
}

#[tokio::test(start_paused = true)]
async fn f10_an_unreachable_cloud_is_a_typed_error() {
    let f = Fixture::new(&[]);
    f.svc.state().offline = true;
    let e = f.tokens().link(|_| panic!("no code without a reply")).await.unwrap_err();
    assert_eq!(reason(&e), ("UNAVAILABLE", "CLOUD_UNREACHABLE"));
    assert!(f.stored().is_none());
}

#[tokio::test(start_paused = true)]
async fn f14_concurrent_401s_refresh_once() {
    let f = Fixture::new(&[]);
    let tokens = Arc::new(linked(&f).await);
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..20 {
        let t = tokens.clone();
        set.spawn(async move { t.refresh_after_unauthorized("at-1").await });
    }
    while let Some(r) = set.join_next().await {
        assert_eq!(r.unwrap().unwrap(), "at-2");
    }
    assert_eq!(f.svc.state().refreshes, 1, "one refresh owner");
    assert_eq!(f.stored().unwrap().refresh_token.as_deref(), Some("rt-2"), "the rotation is persisted");
    f.assert_no_violations();
}

#[tokio::test(start_paused = true)]
async fn f14_a_token_about_to_expire_is_refreshed_before_use() {
    let f = Fixture::new(&[]);
    f.svc.state().expires_in = 30;
    let tokens = linked(&f).await;
    f.svc.state().expires_in = 3600;
    assert_eq!(tokens.access_token().await.unwrap(), "at-2");
    assert_eq!(tokens.access_token().await.unwrap(), "at-2");
    assert_eq!(f.svc.state().refreshes, 1);
    f.assert_no_violations();
}

#[tokio::test(start_paused = true)]
async fn f14_a_failed_refresh_keeps_the_grant_and_a_revoked_one_is_cleared() {
    let f = Fixture::new(&[]);
    let tokens = linked(&f).await;

    f.svc.state().offline = true;
    assert_eq!(reason(&tokens.refresh_after_unauthorized("at-1").await.unwrap_err()), ("UNAVAILABLE", "CLOUD_UNREACHABLE"));
    assert!(tokens.is_linked().await && f.stored().is_some(), "a network failure is not a revocation");
    f.svc.state().offline = false;
    assert_eq!(tokens.refresh_after_unauthorized("at-1").await.unwrap(), "at-2");

    f.svc.state().revoked = true;
    assert_eq!(reason(&tokens.refresh_after_unauthorized("at-2").await.unwrap_err()), ("DENIED", "GRANT_REVOKED"));
    assert!(!tokens.is_linked().await);
    assert!(f.stored().is_none(), "the revoked grant is removed");
    assert_eq!(reason(&tokens.access_token().await.unwrap_err()), ("NOT_FOUND", "NOT_LINKED"));
    f.assert_no_violations();
}

/// I12: unlink revokes the whole grant with its refresh token where the
/// server is reachable, and forgets it locally either way.
#[tokio::test(start_paused = true)]
async fn unlink_revokes_at_the_server_and_forgets_the_grant() {
    let f = Fixture::new(&[]);
    let tokens = linked(&f).await;
    assert_eq!(tokens.unlink().await.unwrap(), Unlinked { was_linked: true, revoked_at_server: true });
    assert!(f.svc.state().revoked, "revoked with the current refresh token");
    assert!(f.stored().is_none());
    assert_eq!(tokens.unlink().await.unwrap(), Unlinked { was_linked: false, revoked_at_server: false });
    assert_eq!(tokens.status().await["linked"], false);
    f.assert_no_violations();

    // Unreachable, or a 503 ("do not claim success"): not revoked, but the
    // local link is gone all the same.
    for unavailable in [true, false] {
        let f = Fixture::new(&[]);
        let tokens = linked(&f).await;
        if unavailable {
            f.svc.state().revoke_unavailable = true;
        } else {
            f.svc.state().offline = true;
        }
        assert_eq!(tokens.unlink().await.unwrap(), Unlinked { was_linked: true, revoked_at_server: false });
        assert!(f.stored().is_none());
        assert!(!f.svc.state().revoked);
    }
}

/// I12 without a running client: the home's link is revoked and removed.
#[tokio::test(start_paused = true)]
async fn unlink_home_revokes_the_stored_grant() {
    let f = Fixture::new(&[]);
    drop(linked(&f).await);
    let unlinked = unlink_home(&f.home, &f.svc, &endpoints()).await.unwrap();
    assert_eq!(unlinked, Unlinked { was_linked: true, revoked_at_server: true });
    assert!(f.svc.state().revoked && f.stored().is_none());
    f.assert_no_violations();
}

#[test]
fn endpoints_need_https_except_on_loopback() {
    for ok in ["https://auth.portoperatingsystem.com", "http://127.0.0.1:8080", "http://localhost:1", "http://[::1]:9"] {
        assert!(Endpoints::new(ok, "https://api.test").is_ok(), "{ok}");
    }
    for bad in ["http://auth.portoperatingsystem.com", "http://10.0.0.5", "ftp://x", "not a url", "http://localhost.evil.test"] {
        let err = Endpoints::new(bad, "https://api.test").unwrap_err();
        assert_eq!(err.kind(), Some("INVALID_CONFIG"), "{bad}");
    }
    assert!(Endpoints::new("https://auth.test", "http://api.test").is_err());
}

#[test]
fn secrets_stay_out_of_debug_output() {
    let key = DpopKey::from_seed([7; 32]);
    let reply = TokenReply {
        access_token: "secret-at".into(),
        refresh_token: Some("secret-rt".into()),
        token_type: None,
        expires_in: 60,
        scope: None,
    };
    let grant = Grant::new(&reply, &key, 0);
    let auth = DeviceAuthorization {
        device_code: "secret-dc".into(),
        user_code: "U".into(),
        verification_uri: "v".into(),
        verification_uri_complete: None,
        expires_in: 1,
        interval: 1,
    };
    let text = format!("{grant:?} {auth:?} {key:?}");
    for secret in ["secret-at", "secret-rt", "secret-dc", &STANDARD.encode([7u8; 32])] {
        assert!(!text.contains(secret), "{text}");
    }
}

/// RFC 8037 appendix A.3: the thumbprint of the example Ed25519 key.
#[test]
fn the_thumbprint_matches_rfc_8037() {
    assert_eq!(thumbprint_of("11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo"), "kPrK_qmxVWaYVA9wwBF6Iuo3vVzz7TxHCTwXBygrS4k");
}

// ---- Gateway client (F11–F13, F15–F17) ----

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio_util::sync::CancellationToken;

/// One connection, from the test's side.
struct Conn {
    token: String,
    commands: UnboundedSender<RemoteCommand>,
    out: UnboundedReceiver<Outbound>,
    /// How the session reports its end once `commands` is dropped.
    closed: Arc<StdMutex<Closed>>,
}

impl Conn {
    /// Ends the connection the way the gateway would with `how`.
    fn close(self, how: Closed) {
        *self.closed.lock().unwrap() = how;
    }
}

struct FakeSession {
    commands: UnboundedReceiver<RemoteCommand>,
    out: UnboundedSender<Outbound>,
    closed: Arc<StdMutex<Closed>>,
}

impl GatewaySession for FakeSession {
    fn next(&mut self) -> impl Future<Output = Option<RemoteCommand>> + Send {
        self.commands.recv()
    }

    fn send(&mut self, out: Outbound) -> impl Future<Output = Result<(), String>> + Send {
        let r = self.out.send(out).map_err(|_| "closed".to_owned());
        async move { r }
    }

    fn closed(&self) -> Closed {
        self.closed.lock().unwrap().clone()
    }
}

/// Connection attempts follow `script` (then succeed), and each one is
/// timed; accepted connections go to the test.
struct FakeGateway {
    script: StdMutex<VecDeque<ConnectError>>,
    attempts: StdMutex<Vec<(String, Instant)>>,
    conns: UnboundedSender<Conn>,
}

impl Gateway for Arc<FakeGateway> {
    type Session = FakeSession;

    fn connect(&self, access_token: &str) -> impl Future<Output = Result<FakeSession, ConnectError>> + Send {
        self.attempts.lock().unwrap().push((access_token.to_owned(), Instant::now()));
        let scripted = self.script.lock().unwrap().pop_front();
        let result = if let Some(e) = scripted {
            Err(e)
        } else {
            let (ctx, crx) = unbounded_channel();
            let (otx, orx) = unbounded_channel();
            let closed = Arc::new(StdMutex::new(Closed::Lost));
            let _ = self.conns.send(Conn { token: access_token.to_owned(), commands: ctx, out: orx, closed: closed.clone() });
            Ok(FakeSession { commands: crx, out: otx, closed })
        };
        async move { result }
    }
}

#[derive(Default)]
struct FakeDispatch(StdMutex<Vec<(String, String)>>);

impl LocalDispatch for Arc<FakeDispatch> {
    fn dispatch(&self, route: &str, message: &str, _body: Value) -> impl Future<Output = Result<Value, RpcError>> + Send {
        let mut calls = self.0.lock().unwrap();
        calls.push((route.to_owned(), message.to_owned()));
        let n = calls.len();
        async move { Ok(json!({"applied": n})) }
    }
}

type TestClient = Client<Arc<FakeGateway>, Svc, FileGrantStore, Arc<FakeDispatch>>;

struct Cloud {
    f: Fixture,
    gateway: Arc<FakeGateway>,
    conns: UnboundedReceiver<Conn>,
    dispatch: Arc<FakeDispatch>,
    client: Arc<TestClient>,
    stop: CancellationToken,
    run: tokio::task::JoinHandle<()>,
}

impl Cloud {
    async fn start(script: Vec<ConnectError>, before_run: impl FnOnce(&TestClient)) -> Self {
        Self::start_with(script, ReplayGuard::in_memory(), before_run).await
    }

    async fn start_with(script: Vec<ConnectError>, replay: ReplayGuard, before_run: impl FnOnce(&TestClient)) -> Self {
        let f = Fixture::new(&[]);
        let tokens = Arc::new(linked(&f).await);
        let (conns_tx, conns) = unbounded_channel();
        let gateway = Arc::new(FakeGateway { script: StdMutex::new(script.into()), attempts: StdMutex::default(), conns: conns_tx });
        let dispatch = Arc::new(FakeDispatch::default());
        let outbox = Outbox::in_memory(OutboxLimits::default());
        let client = Arc::new(Client::new(gateway.clone(), tokens, dispatch.clone(), replay, outbox));
        before_run(&client);
        let stop = CancellationToken::new();
        let (c, s) = (client.clone(), stop.clone());
        let run = tokio::spawn(async move { c.run(s).await });
        Self { f, gateway, conns, dispatch, client, stop, run }
    }

    async fn conn(&mut self) -> Conn {
        self.conns.recv().await.expect("a connection")
    }

    fn attempts(&self) -> Vec<(String, Instant)> {
        self.gateway.attempts.lock().unwrap().clone()
    }

    fn dispatched(&self) -> usize {
        self.dispatch.0.lock().unwrap().len()
    }
}

fn command(id: Option<&str>, correlation: &str) -> RemoteCommand {
    RemoteCommand {
        id: id.map(str::to_owned),
        correlation: correlation.to_owned(),
        route: "local:route-1".to_owned(),
        message: "power/turn-off".to_owned(),
        body: json!({}),
        expires_at: None,
    }
}

async fn next_reply(conn: &mut Conn) -> (String, Result<Value, RpcError>) {
    match conn.out.recv().await.expect("a reply") {
        Outbound::Reply { correlation, result } => (correlation, result),
        other @ Outbound::Event { .. } => panic!("expected a reply, got {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn f11_a_remote_command_is_dispatched_and_answered_with_its_correlation() {
    let mut cloud = Cloud::start(vec![], |_| {}).await;
    let mut conn = cloud.conn().await;
    assert_eq!(conn.token, "at-1");
    assert_eq!(*cloud.client.state().borrow(), State::Online);
    conn.commands.send(command(None, "opaque-7")).unwrap();
    let (correlation, result) = next_reply(&mut conn).await;
    assert_eq!(correlation, "opaque-7");
    assert_eq!(result.unwrap(), json!({"applied": 1}));
    assert_eq!(cloud.dispatch.0.lock().unwrap()[0], ("local:route-1".to_owned(), "power/turn-off".to_owned()));
    cloud.stop.cancel();
    (&mut cloud.run).await.unwrap();
    assert_eq!(*cloud.client.state().borrow(), State::LinkedOffline);
}

#[tokio::test(start_paused = true)]
async fn f13_reconnect_backs_off_with_jitter_and_expired_commands_never_run() {
    let unavailable = || ConnectError::Unavailable("refused".into());
    let mut cloud = Cloud::start(vec![unavailable(), unavailable(), unavailable()], |_| {}).await;
    let conn = cloud.conn().await;
    let at: Vec<Instant> = cloud.attempts().iter().map(|a| a.1).collect();
    assert_eq!(at.len(), 4);
    // Ceilings of 1, 2 and 4 s, each waited for at least half.
    for (i, ceiling) in [1u64, 2, 4].iter().enumerate() {
        let gap = at[i + 1] - at[i];
        assert!(gap >= Duration::from_millis(ceiling * 500) && gap <= Duration::from_secs(*ceiling), "attempt {i}: {gap:?}");
    }

    // The connection drops: the client reconnects by itself.
    drop(conn);
    let mut conn = cloud.conn().await;
    assert_eq!(cloud.attempts().len(), 5);

    let mut stale = command(Some("cmd-old"), "c-old");
    stale.expires_at = Some(unix_now() - 1);
    conn.commands.send(stale).unwrap();
    let (_, result) = next_reply(&mut conn).await;
    assert_eq!(reason(&result.unwrap_err()), ("TIMEOUT", "COMMAND_EXPIRED"));
    assert_eq!(cloud.dispatched(), 0, "an expired command is not applied");
}

#[tokio::test(start_paused = true)]
async fn f14_a_401_from_the_gateway_refreshes_once_and_reconnects() {
    let mut cloud = Cloud::start(vec![ConnectError::Unauthorized], |_| {}).await;
    let conn = cloud.conn().await;
    assert_eq!(conn.token, "at-2");
    let attempts = cloud.attempts();
    assert_eq!(attempts.iter().map(|a| a.0.as_str()).collect::<Vec<_>>(), ["at-1", "at-2"]);
    assert_eq!(attempts[1].1, attempts[0].1, "a fresh token is tried at once");
    assert_eq!(cloud.f.svc.state().refreshes, 1);
    cloud.f.assert_no_violations();
}

#[tokio::test(start_paused = true)]
async fn f14_a_gateway_that_keeps_refusing_tokens_is_backed_off() {
    let cloud = Cloud::start(vec![ConnectError::Unauthorized, ConnectError::Unauthorized, ConnectError::Unauthorized], |_| {}).await;
    let mut cloud = cloud;
    cloud.conn().await;
    let at: Vec<Instant> = cloud.attempts().iter().map(|a| a.1).collect();
    assert_eq!(at.len(), 4);
    assert!(at[2] > at[1] && at[3] > at[2], "no tight refresh loop: {at:?}");
}

#[tokio::test(start_paused = true)]
async fn f13_a_cycled_connection_reconnects_at_once_and_a_lost_one_backs_off() {
    let mut cloud = Cloud::start(vec![], |_| {}).await;
    cloud.conn().await.close(Closed::Cycle);
    cloud.conn().await.close(Closed::Lost);
    cloud.conn().await;
    let at: Vec<Instant> = cloud.attempts().iter().map(|a| a.1).collect();
    assert_eq!(at[1], at[0], "a cycle (4000) reconnects at once");
    assert!(at[2] - at[1] >= Duration::from_millis(500), "a lost connection backs off: {at:?}");
}

#[tokio::test(start_paused = true)]
async fn f14_an_unauthorized_close_refreshes_and_reconnects_but_not_forever() {
    let mut cloud = Cloud::start(vec![], |_| {}).await;
    let conn = cloud.conn().await;
    assert_eq!(conn.token, "at-1");
    conn.close(Closed::Unauthorized);
    let conn = cloud.conn().await;
    assert_eq!(conn.token, "at-2", "the token is refreshed before reconnecting");
    conn.close(Closed::Unauthorized);
    cloud.conn().await.close(Closed::Unauthorized);
    (&mut cloud.run).await.unwrap();
    assert_eq!(*cloud.client.state().borrow(), State::Refused, "three unauthorized closes in a row stop the client");
    assert!(cloud.f.stored().is_some(), "the link is kept: the user decides");
}

#[tokio::test(start_paused = true)]
async fn f15_a_replaced_or_refused_connection_stops_the_client() {
    let mut cloud = Cloud::start(vec![], |_| {}).await;
    cloud.conn().await.close(Closed::Refused("replaced".into()));
    (&mut cloud.run).await.unwrap();
    assert_eq!(*cloud.client.state().borrow(), State::Refused);
    assert_eq!(cloud.attempts().len(), 1, "no reconnect: another connection owns the link");

    let mut cloud = Cloud::start(vec![ConnectError::Refused("no auth link".into())], |_| {}).await;
    (&mut cloud.run).await.unwrap();
    assert_eq!(*cloud.client.state().borrow(), State::Refused);
    assert!(cloud.conns.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn f15_a_revoked_link_stops_the_client_and_keeps_nothing() {
    let mut cloud = Cloud::start(vec![ConnectError::Unauthorized], |_| {}).await;
    cloud.f.svc.state().revoked = true;
    (&mut cloud.run).await.unwrap();
    assert_eq!(*cloud.client.state().borrow(), State::Revoked);
    assert!(cloud.f.stored().is_none());
}

#[tokio::test(start_paused = true)]
async fn f15_unlink_closes_the_connection_and_refuses_remote_commands() {
    let mut cloud = Cloud::start(vec![], |_| {}).await;
    let mut conn = cloud.conn().await;
    assert!(cloud.client.unlink().await.unwrap().was_linked);
    (&mut cloud.run).await.unwrap();
    assert_eq!(*cloud.client.state().borrow(), State::Unlinked);
    assert!(conn.out.recv().await.is_none(), "the session is closed");
    assert!(conn.commands.send(command(None, "late")).is_err(), "nothing listens for remote commands");
    assert_eq!(cloud.dispatched(), 0);
    assert!(cloud.f.stored().is_none());
}

#[tokio::test(start_paused = true)]
async fn f16_a_duplicate_command_is_applied_once() {
    let mut cloud = Cloud::start(vec![], |_| {}).await;
    let mut conn = cloud.conn().await;
    conn.commands.send(command(Some("cmd-1"), "first")).unwrap();
    let (_, first) = next_reply(&mut conn).await;
    conn.commands.send(command(Some("cmd-1"), "again")).unwrap();
    let (correlation, again) = next_reply(&mut conn).await;
    assert_eq!(correlation, "again");
    assert_eq!(again, first, "the duplicate gets the recorded result");
    assert_eq!(cloud.dispatched(), 1);
}

#[tokio::test(start_paused = true)]
async fn f16_a_command_interrupted_by_a_crash_is_outcome_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let home = portos_config::Home::new(dir.path());
    // The daemon recorded the command as started, then died.
    assert_eq!(ReplayGuard::open(&home).unwrap().begin("cmd-9", unix_now()).unwrap(), Begin::New);
    let mut cloud = Cloud::start_with(vec![], ReplayGuard::open(&home).unwrap(), |_| {}).await;
    let mut conn = cloud.conn().await;
    conn.commands.send(command(Some("cmd-9"), "retry")).unwrap();
    let (_, result) = next_reply(&mut conn).await;
    assert_eq!(reason(&result.unwrap_err()), ("OUTCOME_UNKNOWN", "INTERRUPTED"));
    assert_eq!(cloud.dispatched(), 0, "a command that may have acted is not run again");
}

#[tokio::test(start_paused = true)]
async fn f17_events_wait_while_offline_and_go_out_on_connect() {
    let attribute = |v: &str| Event::Attribute { route: "r".into(), name: "power/power".into(), value: json!(v), sampled_at: None };
    let mut cloud = Cloud::start(vec![ConnectError::Unavailable("down".into())], |c| {
        c.publish(attribute("on")).unwrap();
        c.publish(attribute("off")).unwrap();
    })
    .await;
    let mut conn = cloud.conn().await;
    match conn.out.recv().await.unwrap() {
        Outbound::Event { event, .. } => assert_eq!(event, attribute("off"), "coalesced to the latest value"),
        other @ Outbound::Reply { .. } => panic!("{other:?}"),
    }
    cloud.client.publish(attribute("on")).unwrap();
    assert!(matches!(conn.out.recv().await.unwrap(), Outbound::Event { event, .. } if event == attribute("on")));
}

#[test]
fn f17_the_outbox_is_bounded_coalesces_and_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let home = portos_config::Home::new(dir.path());
    let limits = OutboxLimits { max_events: 3, max_bytes: 4096, ttl_secs: 100 };
    let attr = |route: &str, v: i64| Event::Attribute { route: route.into(), name: "level".into(), value: json!(v), sampled_at: None };
    let important = |n: i64| Event::Important { route: "r".into(), name: "alarm".into(), body: json!(n) };

    let mut outbox = Outbox::open(&home, limits).unwrap();
    for v in 0..10 {
        outbox.push(attr("a", v), 0).unwrap();
    }
    assert_eq!(outbox.pending(0).iter().map(|(_, e)| e.clone()).collect::<Vec<_>>(), [attr("a", 9)]);
    outbox.push(important(1), 0).unwrap();
    outbox.push(important(2), 0).unwrap();
    outbox.push(attr("b", 1), 0).unwrap();
    // Full: the oldest attribute makes room, important events stay.
    outbox.push(important(3), 0).unwrap();
    let kinds: Vec<Event> = outbox.pending(0).into_iter().map(|(_, e)| e).collect();
    assert_eq!(kinds, [important(1), important(2), important(3)]);
    let e = outbox.push(important(4), 0).unwrap_err();
    assert_eq!(reason(&e), ("OVERLOADED", "OUTBOX_FULL"));
    let e = outbox.push(Event::Important { route: "r".into(), name: "big".into(), body: json!("x".repeat(5000)) }, 0).unwrap_err();
    assert_eq!(reason(&e), ("OVERLOADED", "OUTBOX_FULL"));

    // A newer route declaration replaces the pending one.
    let routes = |n: &str| Event::Routes { device: "d".into(), routes: vec![json!({"associatedPluginRouteId": n})] };
    let mut declared = Outbox::in_memory(limits);
    declared.push(routes("old"), 0).unwrap();
    declared.push(attr("a", 1), 0).unwrap();
    declared.push(routes("new"), 0).unwrap();
    assert_eq!(declared.pending(0).into_iter().map(|(_, e)| e).collect::<Vec<_>>(), [attr("a", 1), routes("new")]);

    // A restart keeps what was not sent; an ack removes one; expiry is explicit.
    let mut reopened = Outbox::open(&home, limits).unwrap();
    let pending = reopened.pending(0);
    assert_eq!(pending.len(), 3);
    reopened.ack(pending[0].0).unwrap();
    assert_eq!(Outbox::open(&home, limits).unwrap().len(), 2);
    assert!(reopened.pending(100).is_empty(), "expired after the TTL");
}

/// F15, I12 (the local half): without a running client, the stored link is
/// read for status and removed by unlink, with the events waiting for it.
/// Status never includes a token.
#[test]
fn the_stored_link_can_be_read_and_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let home = portos_config::Home::new(dir.path());
    assert_eq!(stored_status(&home).unwrap(), json!({"linked": false, "state": "unlinked"}));
    assert!(!forget(&home).unwrap(), "nothing to unlink");

    let reply = TokenReply {
        access_token: "secret-at".into(),
        refresh_token: Some("secret-rt".into()),
        token_type: None,
        expires_in: 3600,
        scope: Some(SCOPES.join(" ")),
    };
    FileGrantStore::new(&home).save(&Grant::new(&reply, &DpopKey::from_seed([3; 32]), 1000)).unwrap();
    let event = Event::Important { route: "r".into(), name: "n".into(), body: json!({}) };
    Outbox::open(&home, OutboxLimits::default()).unwrap().push(event, unix_now()).unwrap();
    let status = stored_status(&home).unwrap();
    assert_eq!(status, json!({"linked": true, "state": "linked-offline", "scope": SCOPES.join(" "), "accessTokenExpiresAt": 4600}));

    assert!(forget(&home).unwrap());
    assert_eq!(stored_status(&home).unwrap()["linked"], false);
    assert!(Outbox::open(&home, OutboxLimits::default()).unwrap().is_empty(), "no event reaches a later link");

    // An unreadable grant is an error for status, and unlink removes it.
    let path = home.private_dir().join("cloud").join("grant.json");
    std::fs::write(&path, "{").unwrap();
    assert!(stored_status(&home).is_err());
    assert!(forget(&home).unwrap());
    assert!(!path.exists());
}

/// The browser sign-in's authorize URL carries every parameter of the wire
/// contract: the device's client, scopes and resource, the loopback
/// redirect, the S256 challenge of the verifier, `state`, and the key's
/// thumbprint as `dpop_jkt`.
#[test]
fn authorize_url_has_every_wire_param() {
    let link = BrowserLink::new(53_682, 1_000).unwrap();
    let url = reqwest::Url::parse(&link.authorize_url(&endpoints())).unwrap();
    assert_eq!(url.as_str().split('?').next(), Some("https://auth.test/oauth/authorize"));
    let q: BTreeMap<String, String> = url.query_pairs().into_owned().collect();
    let challenge = B64URL.encode(sha2::Sha256::digest(link.verifier.as_bytes()));
    let want: BTreeMap<String, String> = [
        ("response_type", "code"),
        ("client_id", CLIENT_ID),
        ("redirect_uri", "http://127.0.0.1:53682/callback"),
        ("scope", "endpoint:read endpoint:write message:read message:send"),
        ("resource", RESOURCE),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("state", link.state.as_str()),
        ("dpop_jkt", link.key.thumbprint().as_str()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    assert_eq!(q, want);
    for secret in [&link.verifier, &link.state] {
        assert_eq!(secret.len(), 43, "32 random bytes, base64url");
        assert!(secret.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    }
    assert_eq!(link.key.thumbprint().len(), 43);
    assert_eq!(link.expires_at(), 1_600);
    let other = BrowserLink::new(53_682, 1_000).unwrap();
    assert!(
        other.verifier != link.verifier && other.state != link.state && other.key.thumbprint() != link.key.thumbprint(),
        "fresh each time"
    );
    let shown = format!("{link:?}");
    assert!(!shown.contains(&link.verifier) && !shown.contains(&link.state), "{shown}");
}

/// The code is redeemed with the verifier, the same redirect and resource,
/// and a DPoP proof for `POST {auth}/auth/token` from the link's key.
#[tokio::test]
async fn exchange_code_sends_pkce_and_a_dpop_proof() {
    let f = Fixture::new(&[]);
    let link = BrowserLink::new(40_000, unix_now()).unwrap();
    let code = f.svc.authorize(&link.authorize_url(&endpoints())).unwrap();
    let reply = exchange_code(&f.svc, &endpoints(), &link, &code).await.unwrap();
    assert_eq!(reply.access_token, "at-1");
    f.assert_no_violations();
    let (url, form) = f.svc.state().requests.last().cloned().unwrap();
    assert_eq!(url, format!("{AUTH}/auth/token"));
    let want: BTreeMap<String, String> = [
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("redirect_uri", "http://127.0.0.1:40000/callback"),
        ("client_id", CLIENT_ID),
        ("code_verifier", link.verifier.as_str()),
        ("resource", RESOURCE),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    assert_eq!(form, want);
}

/// Refusals are typed, with the OAuth error kept; no reply at all may have
/// redeemed the code, so it is `OUTCOME_UNKNOWN`.
#[tokio::test]
async fn exchange_code_maps_token_errors() {
    let oauth = |e: &RpcError| e.data.as_ref().and_then(|d| d["oauthError"].as_str()).unwrap_or("").to_owned();
    let f = Fixture::new(&[]);
    let link = BrowserLink::new(40_000, unix_now()).unwrap();
    let code = f.svc.authorize(&link.authorize_url(&endpoints())).unwrap();

    // Another key than the code is bound to.
    let mut thief = link.clone();
    thief.key = DpopKey::generate().unwrap();
    let e = exchange_code(&f.svc, &endpoints(), &thief, &code).await.err().unwrap();
    assert_eq!((reason(&e), oauth(&e).as_str()), (("UNAVAILABLE", "CLOUD_REJECTED"), "invalid_dpop_proof"), "{e:?}");

    // The code is spent: a second redeem, even with the right key.
    let e = exchange_code(&f.svc, &endpoints(), &link, &code).await.err().unwrap();
    assert_eq!((reason(&e), oauth(&e).as_str()), (("UNAVAILABLE", "CLOUD_REJECTED"), "invalid_grant"), "{e:?}");

    // A reply that says nothing usable may follow a redeemed code: the
    // outcome is unknown, never a refusal.
    for (status, body) in [(503, &b"{\"error\":\"temporarily_unavailable\"}"[..]), (502, b"<html>bad gateway</html>"), (200, b"not json")] {
        f.svc.state().token_reply = Some(HttpReply { status, body: body.to_vec() });
        let e = exchange_code(&f.svc, &endpoints(), &link, "code-9").await.err().unwrap();
        assert_eq!(reason(&e), ("OUTCOME_UNKNOWN", "CLOUD_UNREACHABLE"), "HTTP {status}: {e:?}");
    }
    f.svc.state().token_reply = None;

    f.svc.state().offline = true;
    let e = exchange_code(&f.svc, &endpoints(), &link, "code-9").await.err().unwrap();
    assert_eq!(reason(&e), ("OUTCOME_UNKNOWN", "CLOUD_UNREACHABLE"), "{e:?}");

    assert_eq!(reason(&callback_error("access_denied", None)), ("DENIED", "LINK_DENIED"));
    let e = callback_error("server_error", Some("down"));
    assert_eq!((reason(&e), oauth(&e).as_str()), (("UNAVAILABLE", "CLOUD_REJECTED"), "server_error"));
}

/// A browser sign-in stores a grant bound to the link's key, which then
/// refreshes and pairs like a device-code link.
#[tokio::test]
async fn link_with_code_saves_the_grant() {
    let f = Fixture::new(&[]);
    let tokens = f.tokens();
    let link = BrowserLink::new(40_000, unix_now()).unwrap();
    let code = f.svc.authorize(&link.authorize_url(&endpoints())).unwrap();
    tokens.link_with_code(&link, &code).await.unwrap();
    let stored = f.stored().unwrap();
    assert_eq!(stored.key().unwrap().thumbprint(), link.key.thumbprint());
    assert_eq!(stored.refresh_token.as_deref(), Some("rt-1"));
    assert!(tokens.is_linked().await);
    assert!(auth_link_of(&tokens.pair(&pairing()).await.unwrap()).is_some(), "pairs and refreshes with the link's key");
    f.assert_no_violations();

    // A refused code stores nothing.
    let f = Fixture::new(&[]);
    let e = f.tokens().link_with_code(&link, "no-such-code").await.unwrap_err();
    assert_eq!(reason(&e), ("UNAVAILABLE", "CLOUD_REJECTED"));
    assert!(f.stored().is_none());
}
