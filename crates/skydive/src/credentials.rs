//! Whose account the model runs on.

use std::path::PathBuf;
use std::sync::Arc;

use portos_skydive_transport::{AuthFile, CredentialSource, FakeCredentials};

use crate::error::{Error, ErrorKind};

/// Where the call's sign-in comes from. Real credentials only ever go to `https://chatgpt.com`.
#[derive(Clone)]
pub enum Credentials {
    /// Codex's `auth.json`, found as Codex finds it (`$CODEX_HOME`, then `~/.codex`).
    Codex,
    /// Codex's `auth.json` at a path.
    CodexFile(PathBuf),
    /// Made-up credentials for a test server on loopback; refused by the real one.
    #[doc(hidden)]
    Fake,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Codex => "Credentials::Codex",
            Self::CodexFile(_) => "Credentials::CodexFile",
            Self::Fake => "Credentials::Fake",
        })
    }
}

impl Credentials {
    pub(crate) fn source(&self) -> Result<Arc<dyn CredentialSource>, Error> {
        match self {
            Self::Codex => AuthFile::discover()
                .map(|f| Arc::new(f) as Arc<dyn CredentialSource>)
                .map_err(|_| Error::new(ErrorKind::NotSignedIn, "no Codex sign-in found: sign in to Codex first")),
            Self::CodexFile(path) => Ok(Arc::new(AuthFile::at(path.clone()))),
            Self::Fake => Ok(Arc::new(FakeCredentials::dummy())),
        }
    }
}
