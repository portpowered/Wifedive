//! Whose account the model runs on.

use std::path::PathBuf;
use std::sync::Arc;

use portos_skydive_transport::{AuthFile, CredentialSource, Credentials as Signed, FakeCredentials, Secret, SkydiveError};

use crate::error::{Error, ErrorKind};

/// Where the call's sign-in comes from. Real credentials only ever go to `https://chatgpt.com`.
#[derive(Clone)]
pub enum Credentials {
    /// Codex's `auth.json`, found as Codex finds it (`$CODEX_HOME`, then `~/.codex`).
    Codex,
    /// Codex's `auth.json` at a path.
    CodexFile(PathBuf),
    /// A sign-in the host was handed ([`Credentials::tokens`]). It is never refreshed or written
    /// down: once the server refuses it, the call fails with [`ErrorKind::NotSignedIn`].
    Tokens(Tokens),
    /// Made-up credentials for a test server on loopback; refused by the real one.
    #[doc(hidden)]
    Fake,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Codex => "Credentials::Codex",
            Self::CodexFile(_) => "Credentials::CodexFile",
            Self::Tokens(_) => "Credentials::Tokens",
            Self::Fake => "Credentials::Fake",
        })
    }
}

/// An access token and its account, from the host. Nothing prints them.
#[derive(Clone)]
pub struct Tokens(Signed);

impl CredentialSource for Tokens {
    fn current(&self) -> Result<Signed, SkydiveError> {
        Ok(self.0.clone())
    }

    fn refresh(&self, _rejected: &Signed) -> Result<Signed, SkydiveError> {
        Err(SkydiveError::Unauthorized)
    }
}

impl Credentials {
    /// The ChatGPT sign-in the host holds: for a host that keeps the refresh token elsewhere and
    /// hands this run an access token only.
    #[must_use]
    pub fn tokens(access_token: impl Into<String>, account_id: impl Into<String>) -> Credentials {
        Self::Tokens(Tokens(Signed { access_token: Secret::new(access_token), account_id: Secret::new(account_id) }))
    }

    pub(crate) fn source(&self) -> Result<Arc<dyn CredentialSource>, Error> {
        match self {
            Self::Codex => AuthFile::discover()
                .map(|f| Arc::new(f) as Arc<dyn CredentialSource>)
                .map_err(|_| Error::new(ErrorKind::NotSignedIn, "no Codex sign-in found: sign in to Codex first")),
            Self::CodexFile(path) => Ok(Arc::new(AuthFile::at(path.clone()))),
            Self::Tokens(tokens) => Ok(Arc::new(tokens.clone())),
            Self::Fake => Ok(Arc::new(FakeCredentials::dummy())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_sign_in_is_real_is_never_refreshed_and_never_prints() {
        let credentials = Credentials::tokens("SECRET-token", "SECRET-account");
        assert!(!format!("{credentials:?}").contains("SECRET"));
        let source = credentials.source().unwrap();
        assert!(source.is_real(), "it may only go to the real server");
        let current = source.current().unwrap();
        assert_eq!((current.access_token.expose(), current.account_id.expose()), ("SECRET-token", "SECRET-account"));
        assert!(matches!(source.refresh(&current), Err(SkydiveError::Unauthorized)));
    }
}
