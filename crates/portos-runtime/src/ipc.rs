//! Local IPC transport for the daemon (architecture plan §9): a named pipe
//! on Windows and a Unix domain socket elsewhere, one per home and purpose.
//! The local API endpoint serves the [`LocalApi`]; the computer-use broker
//! endpoint ([`crate::broker`]) serves the user-session broker.
//!
//! Security: the Unix socket is created `0600` in the private state
//! directory, and the local API also checks the peer's credentials
//! (`SO_PEERCRED`): a connection from a user other than the socket's owner
//! (or root) is closed unread, so a loosened file mode does not open the
//! daemon to other users. The Windows pipe rejects remote clients and is
//! created owned by the current user with an access list that grants that
//! user alone ([`portos_ipc_security`]), so Windows checks the client's
//! token when it opens the pipe: another user's process (administrators
//! and `SYSTEM` included) cannot connect, not even to read. Clients check
//! that the pipe they open is owned by their own user ([`dial`]), so a pipe
//! another user created first under the same name is refused. Each accepted connection carries
//! what the transport knows about the peer ([`PeerInfo`]); role checks for
//! an installed service (administrator, operator, session helper) land
//! with it (M4).

#[cfg(windows)]
use std::fmt::Write as _;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use portos_config::Home;
use portos_jsonrpc::{Limits, NoopHandler, Peer};
use sha2::{Digest, Sha256};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::api::LocalApi;

pub use portos_computer_use::transport::{BoxStream, IpcStream, dial};

/// What the transport knows about the connecting process. Unix sockets
/// report the peer's uid and pid (`SO_PEERCRED`/`getpeereid`); the Windows
/// pipe reports the client's pid, and its access list has already checked
/// the client's user.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerInfo {
    pub uid: Option<u32>,
    pub pid: Option<u32>,
    /// The uid that owns the endpoint (the socket file, created by this
    /// process). `None` on Windows.
    pub owner_uid: Option<u32>,
}

impl PeerInfo {
    /// Whether the peer may use an endpoint meant for its owner: on Unix, a
    /// peer of the owner's uid or root, and never a peer whose credentials
    /// could not be read. Always true on Windows, where the pipe's access
    /// list (the current user alone) is the check, made by Windows when the
    /// client opens the pipe.
    #[must_use]
    pub fn is_owner_or_root(&self) -> bool {
        if cfg!(windows) {
            return true;
        }
        matches!((self.uid, self.owner_uid), (Some(peer), Some(owner)) if peer == owner || peer == 0)
    }
}

/// Called for each accepted connection.
pub type OnConnection = Arc<dyn Fn(BoxStream, PeerInfo) + Send + Sync>;

fn pipe_name(home: &Home, suffix: &str) -> String {
    #[cfg(windows)]
    {
        let root = home.root().canonicalize().unwrap_or_else(|_| home.root().to_path_buf());
        let key = root.display().to_string().to_lowercase();
        let digest = Sha256::digest(key.as_bytes());
        let hex = digest.iter().take(8).fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        });
        format!(r"\\.\pipe\portos-{hex}{suffix}")
    }
    #[cfg(not(windows))]
    {
        let _ = Sha256::digest(b"");
        let file = if suffix.is_empty() { "portos.sock".to_owned() } else { format!("portos{suffix}.sock") };
        home.state_dir().join(file).display().to_string()
    }
}

/// The local API endpoint for a home: a pipe name or a socket path.
#[must_use]
pub fn endpoint(home: &Home) -> String {
    pipe_name(home, "")
}

/// The computer-use broker endpoint for a home.
#[must_use]
pub fn broker_endpoint(home: &Home) -> String {
    pipe_name(home, "-broker")
}

/// The tray launcher's endpoint for a home (`portos-tray`): a second launch
/// finds the first through it. Same access control as the local API.
#[must_use]
pub fn tray_endpoint(home: &Home) -> String {
    pipe_name(home, "-tray")
}

/// Binds `name` and hands every accepted connection to `on_connection` until
/// `stop` is cancelled. Binding happens before returning, so a failure is
/// reported immediately.
pub fn listen(name: &str, on_connection: OnConnection, stop: CancellationToken) -> io::Result<JoinHandle<()>> {
    let name = name.to_owned();
    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ServerOptions;
        let mut first = ServerOptions::new();
        first.first_pipe_instance(true).reject_remote_clients(true);
        let mut server = portos_ipc_security::create_user_only(&first, &name)?;
        Ok(tokio::spawn(async move {
            loop {
                tokio::select! {
                    r = server.connect() => {
                        if let Err(e) = r {
                            tracing::warn!(error = %e, "ipc accept failed");
                            continue;
                        }
                        let next = match portos_ipc_security::create_user_only(ServerOptions::new().reject_remote_clients(true), &name) {
                            Ok(s) => s,
                            Err(e) => {
                                tracing::error!(error = %e, "cannot create next pipe instance; ipc stopped");
                                break;
                            }
                        };
                        let connected = std::mem::replace(&mut server, next);
                        let pid = portos_ipc_security::client_process_id(&connected).ok();
                        on_connection(Box::new(connected), PeerInfo { pid, ..PeerInfo::default() });
                    }
                    () = stop.cancelled() => break,
                }
            }
        }))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let path = std::path::PathBuf::from(&name);
        // The caller holds the lock for this endpoint (the home lock, or
        // the tray's `state/tray.lock`), so an existing socket file is stale.
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        let owner = Some(std::fs::metadata(&path)?.uid());
        Ok(tokio::spawn(async move {
            loop {
                tokio::select! {
                    r = listener.accept() => match r {
                        Ok((stream, _)) => {
                            let info = match stream.peer_cred() {
                                Ok(c) => PeerInfo { uid: Some(c.uid()), pid: c.pid().and_then(|p| u32::try_from(p).ok()), owner_uid: owner },
                                Err(_) => PeerInfo { owner_uid: owner, ..PeerInfo::default() },
                            };
                            on_connection(Box::new(stream), info);
                        }
                        Err(e) => tracing::warn!(error = %e, "ipc accept failed"),
                    },
                    () = stop.cancelled() => break,
                }
            }
            let _ = std::fs::remove_file(&path);
        }))
    }
}

/// How long a connection may stay open after `stop` so a reply in flight
/// still goes out. A client hangs up once it has its reply, so this only
/// bounds idle clients.
const STOP_GRACE: Duration = Duration::from_millis(500);

/// Serves the local API until `stop` is cancelled. The returned task ends
/// once every connection has closed and flushed its replies, so the reply
/// to `daemon/stop` reaches the client before the daemon exits.
pub fn serve(home: &Home, api: LocalApi, stop: CancellationToken) -> io::Result<JoinHandle<()>> {
    serve_at(&endpoint(home), api, stop)
}

/// [`serve`] on another endpoint: a pipe name or a socket path, such as the
/// one `portos app-server --listen` names. A connection from another user
/// is closed unread ([`PeerInfo::is_owner_or_root`]).
pub fn serve_at(name: &str, api: LocalApi, stop: CancellationToken) -> io::Result<JoinHandle<()>> {
    let connections: Arc<Mutex<JoinSet<()>>> = Arc::default();
    let on_connection = api_connections(api, stop.clone(), connections.clone());
    let listener = listen(name, on_connection, stop)?;
    Ok(tokio::spawn(async move {
        let _ = listener.await;
        let mut set = std::mem::take(&mut *lock(&connections));
        while set.join_next().await.is_some() {}
    }))
}

/// Serves the local API on each accepted connection whose peer passes
/// [`PeerInfo::is_owner_or_root`], tracking it in `tracked`; any other is
/// dropped, which closes it unread.
pub(crate) fn api_connections(api: LocalApi, stop: CancellationToken, tracked: Arc<Mutex<JoinSet<()>>>) -> OnConnection {
    Arc::new(move |stream, info| {
        if !info.is_owner_or_root() {
            tracing::warn!(peer_uid = ?info.uid, peer_pid = ?info.pid, "refused a local API connection from another user");
            return;
        }
        let (r, w) = tokio::io::split(stream);
        let peer = Peer::spawn(r, w, "daemon", Arc::new(api.clone()), Limits::default());
        let stop = stop.clone();
        let mut set = lock(&tracked);
        while set.try_join_next().is_some() {}
        set.spawn(async move {
            tokio::select! {
                () = peer.closed() => {}
                // `daemon/stop` cancels `stop` before its reply is queued.
                () = stop.cancelled() => drop(tokio::time::timeout(STOP_GRACE, peer.closed()).await),
            }
            peer.close().await;
        });
    })
}

fn lock(set: &Mutex<JoinSet<()>>) -> std::sync::MutexGuard<'_, JoinSet<()>> {
    match set.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

/// Connects to the daemon for a home. `Ok(None)` means no daemon is running.
pub async fn connect(home: &Home) -> io::Result<Option<Peer>> {
    connect_with(home, Arc::new(NoopHandler)).await
}

/// [`connect`], with `handler` for what the daemon sends unasked, such as
/// `events/event` notifications.
pub async fn connect_with(home: &Home, handler: Arc<dyn portos_jsonrpc::Handler>) -> io::Result<Option<Peer>> {
    Ok(dial(&endpoint(home)).await?.map(|stream| {
        let (r, w) = tokio::io::split(stream);
        Peer::spawn(r, w, "client", handler, Limits::default())
    }))
}

#[cfg(test)]
mod tests {
    use super::PeerInfo;

    fn peer(uid: Option<u32>, owner_uid: Option<u32>) -> PeerInfo {
        PeerInfo { uid, pid: Some(1), owner_uid }
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_or_root_may_use_an_owner_endpoint() {
        assert!(peer(Some(1000), Some(1000)).is_owner_or_root());
        assert!(peer(Some(0), Some(1000)).is_owner_or_root(), "root may");
        assert!(!peer(Some(1001), Some(1000)).is_owner_or_root(), "another user may not");
        assert!(!peer(None, Some(1000)).is_owner_or_root(), "unreadable credentials are refused");
        assert!(!peer(Some(1000), None).is_owner_or_root(), "an endpoint with no known owner is refused");
    }

    #[cfg(windows)]
    #[test]
    fn the_pipe_dacl_is_the_check_on_windows() {
        assert!(peer(None, None).is_owner_or_root());
    }

    /// A quitting process closes its listener while the one that asked it to quit dials again: the
    /// dial finds a connection or nobody, never an error.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_listener_that_closes_during_a_dial_is_nobody_listening() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..500 {
            let path = dir.path().join(format!("{i}.sock"));
            let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
            let closes = std::thread::spawn(move || drop(listener));
            while super::dial(path.to_str().unwrap()).await.unwrap().is_some() {}
            closes.join().unwrap();
        }
    }
}
