//! The sign-in a call is made with: the Codex `auth.json` the instance names or the daemon finds.
//! Nothing here reads or logs a token: the sign-in stays inside its `CredentialSource`.

use std::path::Path;
use std::sync::Arc;

use portos_skydive_transport::{AuthFile, CredentialSource, SkydiveError};

use crate::SkydiveConfig;

/// The sign-in: `auth_file`, which the runtime fills in from the daemon's own `CODEX_HOME` (else
/// `~/.codex/auth.json`) when the instance sets none; else, under a host that does not, the
/// worker's own look (its environment is cleared, so that is `~/.codex/auth.json`).
pub(super) fn credentials(config: &SkydiveConfig) -> Result<Arc<dyn CredentialSource>, SkydiveError> {
    let file = match &config.auth_file {
        Some(path) => AuthFile::at(path),
        None => AuthFile::discover()?,
    };
    if let Some(fake) = test_credentials(file.path()) {
        return Ok(fake);
    }
    Ok(Arc::new(file))
}

/// In a debug build, a sign-in file holding exactly the test fixtures' made-up token and account
/// (`FakeCredentials::dummy`, which authenticate nowhere) is those fake credentials, so the CLI
/// tests can call a loopback test server through the installed worker. A release build has no
/// such case: every file is a real sign-in, which goes only to `https://chatgpt.com`.
#[cfg(debug_assertions)]
fn test_credentials(path: &Path) -> Option<Arc<dyn CredentialSource>> {
    use portos_skydive_transport::FakeCredentials;
    use portos_skydive_transport::credentials::parse_auth_json;

    let read = parse_auth_json(&std::fs::read_to_string(path).ok()?).ok()?;
    let dummy = FakeCredentials::dummy();
    (read == dummy.0).then(|| Arc::new(dummy) as Arc<dyn CredentialSource>)
}

#[cfg(not(debug_assertions))]
fn test_credentials(_path: &Path) -> Option<Arc<dyn CredentialSource>> {
    None
}
