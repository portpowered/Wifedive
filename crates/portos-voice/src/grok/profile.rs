//! Optional file-backed xAI grant for trusted hosts. Each profile has its own
//! private directory. A grant can rotate tokens but never changes accounts.
use super::{
    Access, Config, Error, Event, Grok, Input, Provider, WITHIN,
    account::{self, Account},
    resume, validate_for_async,
};
use std::{
    fs::{self, File, OpenOptions},
    io::Write as _,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};
use tokio::sync::mpsc;

/// Provision the public client at build time. Do not ship a third party's id
/// in a release. API-key-only installations need no device grant client.
#[must_use]
pub fn client_id() -> Option<&'static str> {
    option_env!("PORTOS_XAI_CLIENT_ID").map(str::trim).filter(|s| !s.is_empty())
}

fn directory(private: &Path) -> PathBuf {
    private.join("xai")
}

fn lock_file(private: &Path, name: &str) -> Result<File, Error> {
    let dir = directory(private);
    let mut create = fs::DirBuilder::new();
    create.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        create.mode(0o700);
    }
    create.create(&dir).map_err(|_| Error::AccountStore)?;
    let lock =
        OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join(name)).map_err(|_| Error::AccountStore)?;
    Ok(lock)
}

fn store_lock(private: &Path) -> Result<File, Error> {
    let lock = lock_file(private, "lock")?;
    lock.try_lock().map_err(|_| Error::AccountStore)?;
    Ok(lock)
}

// A voice reconnect and a Responses request may encounter the same token
// rotation, even from different processes. Wait asynchronously for both
// 30-second OAuth requests plus the write, then reload under the lock.
// Account replacement and removal still use the non-waiting locks above.
const ROTATION_WAIT: Duration = account::REQUEST_TIMEOUT.saturating_mul(2).saturating_add(Duration::from_secs(5));

async fn reader_lock(private: &Path) -> Result<File, Error> {
    let file = lock_file(private, "lock")?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) => tokio::time::sleep(Duration::from_millis(25)).await,
            Err(fs::TryLockError::Error(_)) => return Err(Error::AccountStore),
        }
    }
}

// Rotation under the same grant remains possible while a call is active.
// Replacing or removing a grant requires every live account socket to close.
fn call_lock(private: &Path, changing_account: bool) -> Result<File, Error> {
    let lock = lock_file(private, "calls")?;
    let result = if changing_account { lock.try_lock() } else { lock.try_lock_shared() };
    result.map_err(|e| match e {
        fs::TryLockError::WouldBlock => Error::CallActive,
        fs::TryLockError::Error(_) => Error::AccountStore,
    })?;
    Ok(lock)
}

fn persist(private: &Path, account: &Account) -> Result<(), Error> {
    let dir = directory(private);
    let mut file = tempfile::NamedTempFile::new_in(&dir).map_err(|_| Error::AccountStore)?;
    let data = serde_json::to_vec(account).map_err(|_| Error::AccountStore)?;
    file.write_all(&data).and_then(|()| file.as_file().sync_all()).map_err(|_| Error::AccountStore)?;
    file.persist(dir.join("credential")).map_err(|_| Error::AccountStore)?;
    Ok(())
}

pub fn save(private: &Path, account: &Account) -> Result<(), Error> {
    let _calls = call_lock(private, true)?;
    let _lock = store_lock(private)?;
    persist(private, account)
}

pub fn sign_out(private: &Path) -> Result<(), Error> {
    let _calls = call_lock(private, true)?;
    let _lock = store_lock(private)?;
    match fs::remove_file(directory(private).join("credential")) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(Error::AccountStore),
    }
}

fn load(private: &Path) -> Result<Account, Error> {
    let data = fs::read(directory(private).join("credential")).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Error::SignInExpired,
        _ => Error::AccountStore,
    })?;
    let grant: Account = serde_json::from_slice(&data).map_err(|_| Error::SignInExpired)?;
    if [&grant.id, &grant.access_token, &grant.refresh_token, &grant.client_id].iter().any(|s| s.trim().is_empty()) {
        return Err(Error::SignInExpired);
    }
    Ok(grant)
}

#[must_use]
pub fn account_set(private: &Path) -> bool {
    load(private).is_ok()
}

async fn resolve(private: &Path, rejected: Option<&Account>) -> Result<Account, Error> {
    // Bound the entire wait, whether we own the rotation or another
    // process does. Dropping the waiter never discards a rotated grant.
    tokio::time::timeout(ROTATION_WAIT, resolve_under_lock(private, rejected)).await.map_err(|_| Error::Timeout)?
}

async fn resolve_under_lock(private: &Path, rejected: Option<&Account>) -> Result<Account, Error> {
    let lock = reader_lock(private).await?;
    let current = load(private)?;
    if rejected.is_some_and(|old| old.id != current.id) {
        return Err(Error::CredentialChanged);
    }
    let now = account::unix_seconds()?;
    if current.expires_at.saturating_sub(now) > 120 && rejected.is_none_or(|old| old.access_token != current.access_token) {
        return Ok(current);
    }
    let token = account::refresh_endpoint(&current).await?;
    // A caller can close the window or hang up during an exchange. Once
    // started, let rotation finish and persist the new grant under the same
    // lock even if the waiting task (or its runtime) is dropped.
    rotate(private.to_owned(), lock, async move { account::exchange_refresh(&current, token).await }).await
}

async fn rotate(
    private: PathBuf,
    lock: File,
    exchange: impl Future<Output = Result<Account, Error>> + Send + 'static,
) -> Result<Account, Error> {
    tokio::task::spawn_blocking(move || {
        let _lock = lock;
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|_| Error::Disconnected)?;
        let next = rt.block_on(exchange)?;
        persist(&private, &next)?;
        Ok(next)
    })
    .await
    .map_err(|_| Error::AccountStore)?
}

fn login_error(e: Error) -> Error {
    if e == Error::Rejected { Error::SignInExpired } else { e }
}

/// Test a newly approved account before replacing an existing credential.
/// A stale first bearer gets one refresh, never an API key fallback.
pub async fn verify_grant(account: Account, access: &Access) -> Result<(Account, Vec<String>), Error> {
    match validate_access(&account, access).await {
        Err(Error::Rejected) => {
            let renewed = account::refresh(&account).await?;
            let voices = validate_access(&renewed, access).await.map_err(login_error)?;
            Ok((renewed, voices))
        }
        result => Ok((account, result?)),
    }
}

async fn validate_access(account: &Account, access: &Access) -> Result<Vec<String>, Error> {
    let mut voices = Vec::new();
    for model in access.checks() {
        voices = validate_for_async(&account.access_token, model).await?;
    }
    Ok(voices)
}

pub async fn validate_account(private: &Path) -> Result<Vec<String>, Error> {
    validate_account_for(private, None).await
}

/// Validate the selected capability, retrying only a rejected access token.
pub async fn validate_account_for(private: &Path, agent_model: Option<&str>) -> Result<Vec<String>, Error> {
    let account = resolve(private, None).await?;
    match validate_for_async(&account.access_token, agent_model).await {
        Err(Error::Rejected) => {
            let renewed = resolve(private, Some(&account)).await?;
            validate_for_async(&renewed.access_token, agent_model).await.map_err(login_error)
        }
        result => result,
    }
}

/// Keep a single grant across reconnects and agent steps. Only an explicit
/// 401 may trigger a second request, after renewing that same grant.
pub(super) struct CallGrant {
    private: PathBuf,
    identity: OnceLock<String>,
    _lock: File,
}

impl CallGrant {
    pub(super) fn open(private: PathBuf) -> Result<Self, Error> {
        let lock = call_lock(&private, false)?;
        Ok(Self { private, identity: OnceLock::new(), _lock: lock })
    }

    pub(super) async fn request<T, F>(&self, send: impl Fn(String) -> F) -> Result<T, Error>
    where
        F: Future<Output = Result<T, Error>>,
    {
        let account = resolve(&self.private, None).await?;
        resume::bind_key(&self.identity, &account.id)?;
        match send(account.access_token.clone()).await {
            Err(Error::Rejected) => {
                let renewed = resolve(&self.private, Some(&account)).await?;
                send(renewed.access_token).await.map_err(login_error)
            }
            result => result,
        }
    }
}

/// A socket re-reads the account on each connect. A new sign-in has a fresh
/// id, so it can never inherit a previous account's conversation.
pub struct AccountVoice {
    private: PathBuf,
    config: Config,
}

impl AccountVoice {
    /// A normal shutdown should give an outstanding token exchange this
    /// much time to finish, plus a margin for the atomic file replacement.
    pub const EXCHANGE_TIMEOUT: Duration = account::REQUEST_TIMEOUT;

    /// A resolution and handshake, once more on a 401, then session setup.
    /// Hosts with their own startup watchdog should also allow for local IPC.
    pub const READY_TIMEOUT: Duration = ROTATION_WAIT.saturating_add(WITHIN).saturating_mul(2).saturating_add(WITHIN);

    #[must_use]
    pub fn new(private: PathBuf, config: Config) -> Self {
        Self { private, config }
    }
}

impl Provider for AccountVoice {
    async fn run(self, inputs: mpsc::Receiver<Input>, events: mpsc::Sender<Event>) -> Result<(), Error> {
        let config = &self.config;
        let grant = CallGrant::open(self.private)?;
        Box::pin(resume::drive(config, inputs, events, |id| {
            grant.request(move |key| {
                let id = id.clone();
                resume::open_socket(async move { Grok::new(key, config.clone()).connect(id).await })
            })
        }))
        .await
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn account_setup_can_outlast_a_socket_timeout_without_opening_a_socket() {
        let dir = tempfile::tempdir().unwrap();
        let lock = store_lock(dir.path()).unwrap();
        let mut session = crate::Session::start(AccountVoice::new(dir.path().to_owned(), Config::default()));
        // A concurrent exchange owns the lock. No credential is present so
        // releasing the lock ends setup locally, without contacting xAI.
        assert!(tokio::time::timeout(WITHIN * 2, session.next()).await.is_err());
        drop(lock);
        assert_eq!(session.next().await, Err(Error::SignInExpired));
    }

    #[tokio::test]
    async fn rejected_socket_reloads_a_concurrent_rotation_and_retries_only_once() {
        for rejected_again in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let old = Account {
                id: "same".into(),
                client_id: "test".into(),
                access_token: "old".into(),
                refresh_token: "offline fixture".into(),
                expires_at: u64::MAX,
            };
            save(root, &old).unwrap();
            let voice = CallGrant::open(root.to_owned()).unwrap();
            let next = Account { access_token: "next".into(), ..old };
            let attempts = std::cell::RefCell::new(Vec::new());
            let result = voice
                .request(|key| {
                    if key == "old" {
                        let _lock = store_lock(root).unwrap();
                        persist(root, &next).unwrap();
                    }
                    let rejected = key == "old" || rejected_again;
                    attempts.borrow_mut().push(key);
                    std::future::ready(if rejected { Err(Error::Rejected) } else { Ok(()) })
                })
                .await;
            assert_eq!(attempts.into_inner(), ["old", "next"]);
            assert_eq!(result, if rejected_again { Err(Error::SignInExpired) } else { Ok(()) });
        }
    }

    #[tokio::test]
    async fn concurrent_callers_wait_for_rotation_and_reload_the_same_grant() {
        use futures_util::FutureExt as _;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let old = Account {
            id: "same".into(),
            client_id: "test".into(),
            access_token: "old".into(),
            refresh_token: "offline fixture".into(),
            expires_at: u64::MAX,
        };
        save(root, &old).unwrap();
        let voice = CallGrant::open(root.to_owned()).unwrap();
        let agent = CallGrant::open(root.to_owned()).unwrap();
        let lock = store_lock(root).unwrap();
        let next = Account { access_token: "next".into(), ..old.clone() };
        let (release, wait) = tokio::sync::oneshot::channel();
        let rotating = tokio::spawn(rotate(root.to_owned(), lock, async move {
            wait.await.unwrap();
            Ok(next)
        }));
        let first = voice.request(|token| async move { Ok(token) });
        let second = agent.request(|token| async move { Ok(token) });
        let stale = resolve(root, Some(&old));
        tokio::pin!(first, second, stale);
        assert!((&mut first).now_or_never().is_none());
        assert!((&mut second).now_or_never().is_none());
        assert!((&mut stale).now_or_never().is_none());
        assert_eq!(save(root, &old), Err(Error::CallActive));
        assert_eq!(sign_out(root), Err(Error::CallActive));
        release.send(()).unwrap();
        rotating.await.unwrap().unwrap();
        assert_eq!(first.await.unwrap(), "next");
        assert_eq!(second.await.unwrap(), "next");
        assert_eq!(stale.await.unwrap().access_token, "next");
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_rotation_cannot_block_a_reader_forever() {
        let dir = tempfile::tempdir().unwrap();
        let _lock = store_lock(dir.path()).unwrap();
        let start = tokio::time::Instant::now();
        assert!(matches!(resolve(dir.path(), None).await, Err(Error::Timeout)));
        assert_eq!(start.elapsed(), ROTATION_WAIT);
    }

    #[tokio::test]
    async fn cancelling_the_waiter_does_not_lose_a_rotated_grant() {
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path().to_owned();
        let lock = store_lock(&private).unwrap();
        let (started, wait) = tokio::sync::oneshot::channel();
        let (resume, waiting) = tokio::sync::oneshot::channel();
        let exchange = async move {
            started.send(()).unwrap();
            waiting.await.unwrap();
            Ok(Account {
                id: "same".into(),
                client_id: "test".into(),
                access_token: "next".into(),
                refresh_token: "fresh".into(),
                expires_at: u64::MAX,
            })
        };
        let task = tokio::spawn(rotate(private.clone(), lock, exchange));
        wait.await.unwrap();
        task.abort();
        assert!(task.await.is_err());
        resume.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !account_set(&private) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(load(&private).unwrap().refresh_token, "fresh");
    }

    #[tokio::test]
    async fn account_is_private_and_rotation_cannot_cross_grants() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(!account_set(root));
        let mut grant = Account {
            id: "one".into(),
            client_id: "test-client".into(),
            access_token: "private".into(),
            refresh_token: "private-refresh".into(),
            expires_at: u64::MAX,
        };
        save(root, &grant).unwrap();
        assert!(account_set(root));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(fs::metadata(directory(root).join("credential")).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let saved = resolve(root, None).await.unwrap();
        assert_eq!(saved.access_token, "private");
        grant.access_token = "rotated".into();
        save(root, &grant).unwrap();
        assert_eq!(resolve(root, Some(&saved)).await.unwrap().access_token, "rotated");
        grant.id = "two".into();
        save(root, &grant).unwrap();
        assert!(matches!(resolve(root, Some(&saved)).await, Err(Error::CredentialChanged)));
        let call = call_lock(root, false).unwrap();
        assert_eq!(sign_out(root), Err(Error::CallActive));
        assert_eq!(save(root, &grant), Err(Error::CallActive));
        drop(call);
        let lock = store_lock(root).unwrap();
        assert_eq!(sign_out(root), Err(Error::AccountStore));
        drop(lock);
        sign_out(root).unwrap();
        assert!(!account_set(root));
        assert!(matches!(validate_account(root).await, Err(Error::SignInExpired)));
    }
}
