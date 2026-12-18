//! W3: the `ChatGPT` access token and account id Skydive authenticates with.
//!
//! Read the way the reference client does: Codex's `auth.json`
//! (`$CODEX_HOME/auth.json`, else `~/.codex/auth.json`), the token from
//! `tokens.access_token` (or a top-level `access_token`), the account from
//! `tokens.account_id` (or `account_id`).
//!
//! Refresh on 401 re-reads the file. Codex rewrites it whenever it refreshes
//! its sign-in, so a newer token appears there; this crate never runs the
//! OAuth refresh itself, which would rotate the refresh token under Codex.
//! The production [`CredentialSource`] asks the pinned Codex (app-server)
//! for a fresh token instead; that is wave 3.
//!
//! Both values are [`Secret`]s: `Debug` and `Display` print `<redacted>`,
//! so they cannot reach a log or a trace by accident.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;

use crate::error::SkydiveError;

/// A value that must never be printed: a token, a header carrying one, an
/// account id. Read it with [`Secret::expose`] only to put it on the wire.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    #[must_use]
    pub fn new(value: impl Into<String>) -> Secret {
        Secret(value.into())
    }

    /// The value itself, for the one place that sends it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// What `POST /realtime/sd` authenticates with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    pub access_token: Secret,
    pub account_id: Secret,
}

/// Where credentials come from, and how a 401 refreshes them.
pub trait CredentialSource: Send + Sync {
    /// The credentials to use now.
    fn current(&self) -> Result<Credentials, SkydiveError>;
    /// Fresh credentials after the server said 401 to `rejected`. An error
    /// (or the same token back) ends the attempt with
    /// [`SkydiveError::Unauthorized`].
    fn refresh(&self, rejected: &Credentials) -> Result<Credentials, SkydiveError>;
    /// Whether these are a real sign-in. Real credentials go only to
    /// `https://chatgpt.com` (see [`crate::signalling::check_endpoint`]);
    /// only a source that says `false` may talk to a loopback test server.
    /// Defaults to `true`, the safe answer.
    fn is_real(&self) -> bool {
        true
    }
}

/// Credentials from Codex's `auth.json`, re-read on refresh.
pub struct AuthFile {
    path: PathBuf,
    cached: Mutex<Option<Credentials>>,
}

impl AuthFile {
    /// The file at `path`.
    #[must_use]
    pub fn at(path: impl Into<PathBuf>) -> AuthFile {
        AuthFile { path: path.into(), cached: Mutex::new(None) }
    }

    /// The file the reference reads: `$CODEX_HOME/auth.json`, else
    /// `~/.codex/auth.json`.
    pub fn discover() -> Result<AuthFile, SkydiveError> {
        let codex_home = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
        auth_file_path(codex_home, dirs::home_dir())
            .map(AuthFile::at)
            .ok_or_else(|| SkydiveError::CredentialsMissing("no CODEX_HOME and no home directory".into()))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read(&self) -> Result<Credentials, SkydiveError> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(SkydiveError::CredentialsMissing(format!("{} does not exist; sign in to Codex", self.path.display())));
            }
            Err(_) => return Err(SkydiveError::CredentialsInvalid("cannot read auth.json")),
        };
        parse_auth_json(&text)
    }
}

impl CredentialSource for AuthFile {
    fn current(&self) -> Result<Credentials, SkydiveError> {
        let mut cached = self.cached.lock().map_err(|_| SkydiveError::CredentialsInvalid("credential cache poisoned"))?;
        if let Some(c) = cached.as_ref() {
            return Ok(c.clone());
        }
        let fresh = self.read()?;
        *cached = Some(fresh.clone());
        Ok(fresh)
    }

    fn refresh(&self, rejected: &Credentials) -> Result<Credentials, SkydiveError> {
        let fresh = self.read()?;
        if fresh.access_token == rejected.access_token {
            return Err(SkydiveError::Unauthorized);
        }
        if let Ok(mut cached) = self.cached.lock() {
            *cached = Some(fresh.clone());
        }
        Ok(fresh)
    }
}

/// `$CODEX_HOME/auth.json` when `CODEX_HOME` is set, else `<home>/.codex/auth.json`.
#[must_use]
pub fn auth_file_path(codex_home: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    codex_home.or_else(|| home.map(|h| h.join(".codex"))).map(|dir| dir.join("auth.json"))
}

/// The token and account in an `auth.json`. Errors never quote the file.
pub fn parse_auth_json(text: &str) -> Result<Credentials, SkydiveError> {
    let doc: Value = serde_json::from_str(text).map_err(|_| SkydiveError::CredentialsInvalid("auth.json is not JSON"))?;
    let field = |name: &str| {
        doc.get("tokens")
            .and_then(|t| t.get(name))
            .or_else(|| doc.get(name))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(|s| Secret::new(s.trim()))
    };
    let access_token = field("access_token").ok_or(SkydiveError::CredentialsInvalid("auth.json has no access token"))?;
    let account_id = field("account_id").ok_or(SkydiveError::CredentialsInvalid("auth.json has no account id"))?;
    Ok(Credentials { access_token, account_id })
}

/// Fixed real credentials, for callers that obtained them elsewhere.
pub struct StaticCredentials(pub Credentials);

impl CredentialSource for StaticCredentials {
    fn current(&self) -> Result<Credentials, SkydiveError> {
        Ok(self.0.clone())
    }

    fn refresh(&self, _rejected: &Credentials) -> Result<Credentials, SkydiveError> {
        Err(SkydiveError::Unauthorized)
    }
}

/// Made-up credentials for test servers: never a real sign-in, so they may
/// go to a loopback endpoint over plain HTTP.
pub struct FakeCredentials(pub Credentials);

impl FakeCredentials {
    /// Placeholder values that authenticate nowhere.
    #[must_use]
    pub fn dummy() -> FakeCredentials {
        FakeCredentials(Credentials { access_token: Secret::new("fake-token"), account_id: Secret::new("fake-account") })
    }
}

impl CredentialSource for FakeCredentials {
    fn current(&self) -> Result<Credentials, SkydiveError> {
        Ok(self.0.clone())
    }

    fn refresh(&self, _rejected: &Credentials) -> Result<Credentials, SkydiveError> {
        Err(SkydiveError::Unauthorized)
    }

    fn is_real(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "eyJhbGciOi.tokenpart.sig-SECRET-TOKEN";
    const ACCOUNT: &str = "acct-SECRET-0000";

    fn sample(token: &str) -> String {
        format!(
            r#"{{"auth_mode":"chatgpt","OPENAI_API_KEY":null,"tokens":{{"id_token":"x","access_token":"{token}","refresh_token":"r","account_id":"{ACCOUNT}"}},"last_refresh":"2026-12-16T00:00:00Z"}}"#
        )
    }

    #[test]
    fn secrets_never_print() {
        let creds = parse_auth_json(&sample(TOKEN)).unwrap();
        let shown = format!("{creds:?} {} {}", creds.access_token, creds.account_id);
        assert!(!shown.contains("SECRET"), "{shown}");
        assert!(shown.contains("<redacted>"));
        assert_eq!(creds.access_token.expose(), TOKEN);
        assert_eq!(creds.account_id.expose(), ACCOUNT);
    }

    #[test]
    fn reads_nested_or_top_level_fields() {
        let top = parse_auth_json(r#"{"access_token":"t1","account_id":"a1"}"#).unwrap();
        assert_eq!(top.access_token.expose(), "t1");
        assert_eq!(top.account_id.expose(), "a1");
        assert_eq!(
            parse_auth_json(r#"{"tokens":{"access_token":"t"}}"#),
            Err(SkydiveError::CredentialsInvalid("auth.json has no account id"))
        );
        assert_eq!(parse_auth_json("not json"), Err(SkydiveError::CredentialsInvalid("auth.json is not JSON")));
    }

    #[test]
    fn path_follows_codex_home_then_home() {
        let p = auth_file_path(Some(PathBuf::from("/c")), Some(PathBuf::from("/h"))).unwrap();
        assert_eq!(p, Path::new("/c").join("auth.json"));
        let p = auth_file_path(None, Some(PathBuf::from("/h"))).unwrap();
        assert_eq!(p, Path::new("/h").join(".codex").join("auth.json"));
        assert_eq!(auth_file_path(None, None), None);
    }

    #[test]
    fn refresh_rereads_the_file_and_refuses_the_same_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(&path, sample("old-token")).unwrap();
        let source = AuthFile::at(&path);
        let first = source.current().unwrap();
        assert_eq!(source.refresh(&first), Err(SkydiveError::Unauthorized));
        std::fs::write(&path, sample("new-token")).unwrap();
        let fresh = source.refresh(&first).unwrap();
        assert_eq!(fresh.access_token.expose(), "new-token");
        assert_eq!(source.current().unwrap().access_token.expose(), "new-token");
    }

    #[test]
    fn a_missing_file_says_where_it_looked() {
        let dir = tempfile::tempdir().unwrap();
        let err = AuthFile::at(dir.path().join("auth.json")).current().unwrap_err();
        assert!(matches!(err, SkydiveError::CredentialsMissing(m) if m.contains("auth.json")));
    }
}
