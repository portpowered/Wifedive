//! A token-only credential: an access token injected from a file (for
//! example `/run/secrets/portos/token`), for a run that must not hold a
//! refresh token. It never refreshes. The file is read on each call, so a
//! fresh token written mid-run is used; when the token is expired the call
//! fails with the same "not signed in" error a revoked link gives.

use std::path::{Path, PathBuf};

use crate::grant::{claims_of, principal_of};
use crate::{fail, unix_now};
use portos_jsonrpc::{RpcError, error_codes};

/// An access token read from a file. `Debug` shows the path, never the token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSource {
    path: PathBuf,
}

impl TokenSource {
    /// The token in `path`: the bearer token alone, surrounding whitespace ignored.
    #[must_use]
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The token, if it is still valid: a missing or empty file is `NOT_LINKED`; a token whose `exp`
    /// claim has passed, or will within the refresh margin, is `TOKEN_EXPIRED` (type `DENIED`). A token without an
    /// `exp` (or not a JWT) is taken as it is; Port OS Cloud answers 401 if it is no good.
    pub fn access_token(&self) -> Result<String, RpcError> {
        let token = self.read()?;
        if let Some(exp) = exp_of(&token)
            && exp <= unix_now() + crate::EXPIRY_MARGIN_SECS
        {
            return Err(expired());
        }
        Ok(token)
    }

    /// When the token expires (its `exp` claim, Unix seconds, read without checking its signature).
    /// `None` when the file cannot be read or the token has no `exp`.
    #[must_use]
    pub fn expires_at(&self) -> Option<u64> {
        exp_of(&self.read().ok()?)
    }

    /// The principal the token's `sub` names (`port1/principals/<id>`), for short IDs. `None` when the
    /// file cannot be read or the token names none.
    #[must_use]
    pub fn principal(&self) -> Option<String> {
        principal_of(&self.read().ok()?)
    }

    fn read(&self) -> Result<String, RpcError> {
        let text = std::fs::read_to_string(&self.path).map_err(|e| {
            fail(error_codes::NOT_FOUND, "NOT_LINKED", format!("cannot read the injected Port OS token ({}): {e}", self.path.display()))
        })?;
        let token = text.trim();
        if token.is_empty() {
            return Err(fail(
                error_codes::NOT_FOUND,
                "NOT_LINKED",
                format!("the injected Port OS token file {} is empty", self.path.display()),
            ));
        }
        Ok(token.to_owned())
    }
}

/// The injected token is no longer good: expired, or refused with a 401. Not a revoked link: nothing
/// is stored here to remove, and a fresh token fixes it.
pub(crate) fn expired() -> RpcError {
    fail(
        error_codes::DENIED,
        "TOKEN_EXPIRED",
        "the injected Port OS access token has expired; inject a fresh one with `portos cloud token --export`",
    )
}

/// The token's `exp` (Unix seconds), read without checking its signature.
pub(crate) fn exp_of(token: &str) -> Option<u64> {
    claims_of(token)?["exp"].as_u64()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use serde_json::json;

    fn jwt(claims: &serde_json::Value) -> String {
        format!("e30.{}.c2ln", URL_SAFE_NO_PAD.encode(claims.to_string()))
    }

    fn source(contents: &str) -> (tempfile::TempDir, TokenSource) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        std::fs::write(&path, contents).unwrap();
        (dir, TokenSource::file(path))
    }

    #[test]
    fn a_valid_token_is_read_trimmed_and_names_its_principal() {
        let token = jwt(&json!({"sub": "port1/principals/p1", "exp": unix_now() + 3600}));
        let (_d, s) = source(&format!("{token}\n"));
        assert_eq!(s.access_token().unwrap(), token);
        assert_eq!(s.principal().as_deref(), Some("port1/principals/p1"));
    }

    #[test]
    fn an_expired_token_is_not_signed_in_and_a_fresh_file_is_picked_up() {
        let (d, s) = source(&jwt(&json!({"sub": "port1/principals/p1", "exp": unix_now() - 5})));
        let e = s.access_token().unwrap_err();
        assert_eq!(e.code, error_codes::DENIED);
        assert_eq!(e.data.as_ref().unwrap()["reason"], "TOKEN_EXPIRED");
        assert!(!e.message.contains("e30."), "no token in the message");
        let fresh = jwt(&json!({"exp": unix_now() + 600}));
        std::fs::write(d.path().join("token"), &fresh).unwrap();
        assert_eq!(s.access_token().unwrap(), fresh);
    }

    #[test]
    fn a_token_inside_the_refresh_margin_is_expired() {
        let (_d, s) = source(&jwt(&json!({"exp": unix_now() + crate::EXPIRY_MARGIN_SECS - 5})));
        assert_eq!(s.access_token().unwrap_err().data.unwrap()["reason"], "TOKEN_EXPIRED");
    }

    #[test]
    fn an_opaque_token_without_exp_is_used_as_it_is() {
        let (_d, s) = source("opaque-token");
        assert_eq!(s.access_token().unwrap(), "opaque-token");
        assert_eq!(s.principal(), None);
    }

    #[test]
    fn a_missing_or_empty_file_is_not_linked() {
        let dir = tempfile::tempdir().unwrap();
        for s in [TokenSource::file(dir.path().join("nope")), source("  \n").1] {
            let e = s.access_token().unwrap_err();
            assert_eq!((e.code, e.data.as_ref().unwrap()["reason"].clone()), (error_codes::NOT_FOUND, json!("NOT_LINKED")));
        }
    }

    #[test]
    fn debug_shows_no_token() {
        let (_d, s) = source("SECRET");
        assert!(!format!("{s:?}").contains("SECRET"));
    }
}
