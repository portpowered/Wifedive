//! Browser sign-in: the authorization code flow with PKCE (RFC 7636) and a
//! loopback redirect (RFC 8252), with the code bound to a fresh DPoP key
//! (`dpop_jkt`, RFC 9449 §10). The token service mints the same device
//! tokens the device-code flow gives, so pairing and refresh are unchanged.
//!
//! This module only builds the authorize URL and redeems the code. It runs
//! no listener: the in-session process (`portos cloud link`) does, and the
//! runtime that holds the key, the verifier and `state` checks the callback.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use portos_jsonrpc::{RpcError, error_codes};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{CLIENT_ID, DpopKey, Endpoints, Http, SCOPES, TokenOutcome, TokenReply, fail, rejected};

const AUTHORIZATION_CODE_GRANT: &str = "authorization_code";

/// How long a browser sign-in may take, from the authorize URL to the
/// callback: long enough to create an account and verify an email.
pub const BROWSER_LINK_TTL_SECS: u64 = 600;

/// One browser sign-in: a fresh DPoP key, the PKCE verifier and `state`,
/// and the loopback redirect the in-session listener answers. `Debug`
/// shows none of the secrets.
#[derive(Clone)]
pub struct BrowserLink {
    pub key: DpopKey,
    /// The PKCE verifier: 32 random bytes, base64url (43 characters).
    pub verifier: String,
    /// 32 random bytes, base64url; the callback must carry it back.
    pub state: String,
    /// `http://127.0.0.1:<port>/callback`.
    pub redirect_uri: String,
    /// When it was made (Unix seconds), for its expiry.
    pub created_at: u64,
}

impl std::fmt::Debug for BrowserLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserLink")
            .field("key", &self.key)
            .field("redirect_uri", &self.redirect_uri)
            .field("created_at", &self.created_at)
            .finish_non_exhaustive()
    }
}

impl BrowserLink {
    /// A new sign-in for a listener on `127.0.0.1:<redirect_port>`, made at
    /// `now` (Unix seconds). Fails only without OS randomness.
    pub fn new(redirect_port: u16, now: u64) -> Result<Self, RpcError> {
        let key = DpopKey::generate().map_err(RpcError::internal)?;
        Ok(Self {
            key,
            verifier: random_b64()?,
            state: random_b64()?,
            redirect_uri: format!("http://127.0.0.1:{redirect_port}/callback"),
            created_at: now,
        })
    }

    /// The S256 PKCE challenge for the verifier.
    #[must_use]
    pub fn challenge(&self) -> String {
        B64URL.encode(Sha256::digest(self.verifier.as_bytes()))
    }

    /// When the sign-in stops being accepted (Unix seconds).
    #[must_use]
    pub fn expires_at(&self) -> u64 {
        self.created_at + BROWSER_LINK_TTL_SECS
    }

    /// The page to open in the browser: `GET {auth}/oauth/authorize` with
    /// the device's client, scopes and resource, the S256 challenge,
    /// `state` and the key's thumbprint as `dpop_jkt`.
    #[must_use]
    pub fn authorize_url(&self, endpoints: &Endpoints) -> String {
        let scope = SCOPES.join(" ");
        let challenge = self.challenge();
        let jkt = self.key.thumbprint();
        let params = [
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", self.redirect_uri.as_str()),
            ("scope", scope.as_str()),
            ("resource", endpoints.resource.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", self.state.as_str()),
            ("dpop_jkt", jkt.as_str()),
        ];
        // `Endpoints::new` checked the auth base is a URL.
        reqwest::Url::parse_with_params(&endpoints.authorize(), params).map_or_else(|_| endpoints.authorize(), String::from)
    }
}

fn random_b64() -> Result<String, RpcError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| RpcError::internal(format!("no OS randomness: {e}")))?;
    Ok(B64URL.encode(bytes))
}

/// Redeems the callback's `code` at `POST {auth}/auth/token` with the PKCE
/// verifier, the same redirect and resource, and a DPoP proof from the
/// link's key, which the token service checks against the code's
/// `dpop_jkt`.
///
/// A refusal is `CLOUD_REJECTED` with the OAuth error in `oauthError`
/// (`invalid_grant`, `invalid_dpop_proof`, `invalid_target`, ...). No
/// reply at all is `OUTCOME_UNKNOWN`: the code may have been redeemed, and
/// it cannot be redeemed again, so the user signs in again after checking
/// `cloud status`.
pub async fn exchange_code<H: Http>(http: &H, endpoints: &Endpoints, link: &BrowserLink, code: &str) -> Result<TokenReply, RpcError> {
    let form = [
        ("grant_type", AUTHORIZATION_CODE_GRANT),
        ("code", code),
        ("redirect_uri", link.redirect_uri.as_str()),
        ("client_id", CLIENT_ID),
        ("code_verifier", link.verifier.as_str()),
        ("resource", endpoints.resource.as_str()),
    ];
    let url = endpoints.token();
    let proof = link.key.proof("POST", &url).map_err(RpcError::internal)?;
    let unknown = |what: String| {
        fail(
            error_codes::OUTCOME_UNKNOWN,
            "CLOUD_UNREACHABLE",
            format!(
                "{what} while finishing the sign-in; it may or may not have completed: check `portos cloud status`, then sign in again"
            ),
        )
    };
    let reply = http.post_form(&url, &form, Some(&proof)).await.map_err(|e| unknown(format!("no reply from Port OS Cloud ({e})")))?;
    // The code may have been spent and the device authorization made
    // before a server error or an unreadable reply: only a refusal the
    // token service explains (a 4xx) is sure to have redeemed nothing.
    if reply.status >= 500 {
        return Err(unknown(format!("Port OS Cloud answered HTTP {}", reply.status)));
    }
    match crate::token_outcome(&reply) {
        Ok(TokenOutcome::Issued(reply)) => Ok(reply),
        Ok(TokenOutcome::Refused(e)) => Err(rejected(&e)),
        Err(_) if reply.status == 200 => Err(unknown("Port OS Cloud sent an unreadable reply".to_owned())),
        Err(e) => Err(e),
    }
}

/// What a callback carrying `?error=` means: `access_denied` (the user
/// cancelled on the consent page) is `LINK_DENIED`; any other OAuth error
/// is `CLOUD_REJECTED` with it in `oauthError`.
#[must_use]
pub fn callback_error(error: &str, description: Option<&str>) -> RpcError {
    if error == "access_denied" {
        return fail(error_codes::DENIED, "LINK_DENIED", "the sign-in was cancelled in the browser").with_data("oauthError", json!(error));
    }
    let detail = description.map_or_else(String::new, |d| format!(": {d}"));
    fail(error_codes::UNAVAILABLE, "CLOUD_REJECTED", format!("Port OS Cloud refused the sign-in ({error}{detail})"))
        .with_data("oauthError", json!(error))
}
