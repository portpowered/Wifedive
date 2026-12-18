//! The signalling client refuses to send credentials where they must not go, before it reads them
//! and before any network I/O: real ones to a loopback test server, fake ones to the real server.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::{AtomicUsize, Ordering};

use portos_skydive_transport::{CredentialSource, Credentials, FakeCredentials, Profile, SignallingClient, SkydiveError};
use portos_testkit::skydive::{FakeServer, Reply};

/// A credential source that counts how often it is read: sending a request reads it first.
struct Counted<C> {
    inner: C,
    reads: AtomicUsize,
}

impl<C: CredentialSource> CredentialSource for Counted<C> {
    fn current(&self) -> Result<Credentials, SkydiveError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.current()
    }

    fn refresh(&self, rejected: &Credentials) -> Result<Credentials, SkydiveError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.refresh(rejected)
    }

    fn is_real(&self) -> bool {
        self.inner.is_real()
    }
}

/// Real-flavoured credentials: the made-up values, but a source that says it is a real sign-in
/// (the trait's default).
struct RealFlavoured;

impl CredentialSource for RealFlavoured {
    fn current(&self) -> Result<Credentials, SkydiveError> {
        Ok(FakeCredentials::dummy().0)
    }

    fn refresh(&self, _rejected: &Credentials) -> Result<Credentials, SkydiveError> {
        Err(SkydiveError::Unauthorized)
    }
}

fn counted<C>(inner: C) -> Counted<C> {
    Counted { inner, reads: AtomicUsize::new(0) }
}

fn post(endpoint: &str, credentials: &dyn CredentialSource) -> SkydiveError {
    let mut profile = Profile::macos_recorded().unwrap();
    endpoint.clone_into(&mut profile.endpoint);
    let client = SignallingClient::new(profile).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(client.post_offer(credentials, b"{}".to_vec())).unwrap_err()
}

#[test]
fn real_credentials_never_reach_a_loopback_server() {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let server = runtime.block_on(FakeServer::start(vec![Reply::Status(500, "{}".into())]));
    let credentials = counted(RealFlavoured);
    assert!(credentials.is_real());
    let err = post(&server.url, &credentials);
    assert_eq!(err.reason(), "ENDPOINT_REFUSED", "{err:?}");
    assert_eq!(credentials.reads.load(Ordering::SeqCst), 0, "refused before the credentials were read");
    assert_eq!(server.requests.lock().unwrap().len(), 0, "the server received nothing");
    drop(server);
}

/// The real server's address: the refusal comes before the credentials are read, so before a
/// request could be built, and no request leaves this machine.
#[test]
fn fake_credentials_never_reach_the_real_server() {
    let credentials = counted(FakeCredentials::dummy());
    assert!(!credentials.is_real());
    let err = post("https://chatgpt.com/realtime/sd", &credentials);
    assert_eq!(err.reason(), "ENDPOINT_REFUSED", "{err:?}");
    assert_eq!(credentials.reads.load(Ordering::SeqCst), 0, "refused before the credentials were read");
}
