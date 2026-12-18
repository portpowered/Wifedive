//! One tray per user and home. The first tray listens on the home's tray
//! endpoint (a named pipe on Windows, a Unix socket in the home's `state`
//! directory elsewhere; only this user can open either, see
//! `portos_runtime::ipc`). A second launch sends it one line, such as
//! `show`, reads `ok` and exits. A quit reply waits for setup command cleanup.
//!
//! The first tray holds `state/tray.lock` for as long as it runs, and only
//! the holder listens. Two trays started at once cannot both listen: on
//! macOS binding the socket replaces an existing socket file, so without
//! the lock the second would take over the first's endpoint.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::sync::Arc;
use std::time::Duration;

use portos_config::Home;
use portos_runtime::ipc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::portos::{Problem, setup_outcome_unknown};
use crate::setup_commands::SetupCommands;

/// What a second launch asks of the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// Open the droid's face (a plain second launch, or the Start-menu
    /// shortcut while the tray runs).
    Show,
    /// Open the setup page (`--setup`).
    Setup,
    /// Open Choose agent, the setup page's agents (`--choose-agent`).
    Choose,
    /// Open the Droid settings window (`--settings`).
    Settings,
    Usage,
    /// Open the Tasks and notes window (`--tasks`).
    Tasks,
    /// Open the Droid settings window at its screen section (`--screen`).
    Screen,
    /// Start at sign-in changed (`--start-at-sign-in on|off`): show it in
    /// the menu.
    SignIn,
    /// Nothing: whether a tray runs (`--status`).
    Ping,
    /// Quit, as the menu's Quit does (`--quit`; the installer's, before it
    /// changes files).
    Quit,
}

impl Request {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Show => "show",
            Self::Setup => "setup",
            Self::Choose => "choose",
            Self::Settings => "settings",
            Self::Usage => "usage",
            Self::Tasks => "tasks",
            Self::Screen => "screen",
            Self::SignIn => "sign-in",
            Self::Ping => "ping",
            Self::Quit => "quit",
        }
    }

    #[must_use]
    pub fn parse(line: &str) -> Option<Self> {
        match line.trim() {
            "show" => Some(Self::Show),
            "setup" => Some(Self::Setup),
            "choose" => Some(Self::Choose),
            "settings" => Some(Self::Settings),
            "usage" => Some(Self::Usage),
            "tasks" => Some(Self::Tasks),
            "screen" => Some(Self::Screen),
            "sign-in" => Some(Self::SignIn),
            "ping" => Some(Self::Ping),
            "quit" => Some(Self::Quit),
            _ => None,
        }
    }
}

/// How long either side waits on the other.
const TIMEOUT: Duration = Duration::from_secs(5);
/// A request line is short; anything longer is refused.
const MAX_LINE: u64 = 64;

/// Hands `request` to the tray already running for `home`. `Ok(false)`
/// when none is running.
///
/// # Errors
/// The IPC endpoint or exchange failed, or the tray refused the request.
pub async fn send(home: &Home, request: Request) -> io::Result<bool> {
    // The endpoint's name comes from the home's canonical path (Windows),
    // which needs the home to exist; the listener creates it too.
    std::fs::create_dir_all(home.state_dir())?;
    let Some(stream) = ipc::dial(&ipc::tray_endpoint(home)).await? else { return Ok(false) };
    let (r, mut w) = tokio::io::split(stream);
    let exchange = async {
        w.write_all(format!("{}\n", request.as_str()).as_bytes()).await?;
        w.flush().await?;
        let mut answer = String::new();
        BufReader::new(r.take(MAX_LINE)).read_line(&mut answer).await?;
        Ok::<_, io::Error>(answer)
    };
    match tokio::time::timeout(TIMEOUT, exchange).await {
        Ok(Ok(answer)) if answer.trim() == "ok" => Ok(true),
        Ok(Ok(answer)) if answer.trim() == "outcome-unknown" => Err(io::Error::other("The tray could not confirm setup command cleanup.")),
        Ok(Ok(_)) => Err(io::Error::other("The tray did not acknowledge the request.")),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "the running tray did not answer")),
    }
}

/// Hands `request` to the tray that holds the lock for `home` (one started
/// at the same moment may not listen yet), trying until `within` is up.
/// `Ok(false)` when no tray took it.
///
/// # Errors
/// The IPC exchange failed, or the tray refused the request.
pub async fn hand_over(home: &Home, request: Request, within: Duration) -> io::Result<bool> {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        if send(home, request).await? {
            return Ok(true);
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Asks the tray running for `home`, if any, to quit, and waits up to
/// `within` until it has gone. `Ok(false)` when none was running.
///
/// # Errors
/// The tray could not confirm cleanup or exit.
pub async fn quit(home: &Home, within: Duration) -> Result<bool, Problem> {
    match tokio::time::timeout(within, quit_and_wait(home)).await {
        Ok(result) => result.map_err(|e| setup_outcome_unknown(e.to_string())),
        Err(_) => Err(setup_outcome_unknown("The tray did not confirm exit in time.")),
    }
}

async fn quit_and_wait(home: &Home) -> io::Result<bool> {
    if !send(home, Request::Quit).await? {
        return Ok(false);
    }
    loop {
        if ipc::dial(&ipc::tray_endpoint(home)).await?.is_none() {
            return Ok(true);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A remote quit waiting for setup cleanup. The tray keeps its listener alive through the reply.
#[derive(Debug)]
pub struct RemoteQuit {
    outcome: oneshot::Sender<&'static str>,
    written: std::sync::mpsc::Receiver<()>,
}

impl RemoteQuit {
    /// # Errors
    /// The setup worker could not confirm child exit.
    pub fn handle(self, setup: &mut SetupCommands, stop: &CancellationToken, close_ui: impl FnOnce()) -> Result<(), Problem> {
        setup.begin_quit();
        close_ui();
        let result = setup.shutdown();
        let line = if result.is_ok() { "ok\n" } else { "outcome-unknown\n" };
        if self.outcome.send(line).is_ok() {
            // Give the local IPC runtime time to flush its reply before the tray closes.
            let _ = self.written.recv_timeout(Duration::from_millis(250));
        }
        stop.cancel();
        result
    }
}

/// A request from a second tray process.
pub enum Launch {
    Action(Request),
    Quit(RemoteQuit),
}

/// Being the tray for a home: the lock, held until this is dropped.
#[derive(Debug)]
pub struct Owner {
    _lock: File,
}

/// Becomes the tray for `home`: takes its lock, then every request a later
/// launch sends goes to `on_request` until `stop` is cancelled. Fails with
/// `AddrInUse` when another tray holds the lock, or when the endpoint cannot
/// be created. Keep the [`Owner`] for as long as the tray runs.
///
/// # Errors
/// The tray lock or endpoint could not be acquired.
pub fn listen(home: &Home, on_request: impl Fn(Launch) + Send + Sync + 'static, stop: CancellationToken) -> io::Result<Owner> {
    std::fs::create_dir_all(home.state_dir())?;
    let lock = OpenOptions::new().create(true).truncate(false).write(true).open(home.state_dir().join("tray.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(io::Error::new(io::ErrorKind::AddrInUse, "another tray runs for this home")),
        Err(TryLockError::Error(e)) => return Err(e),
    }
    let on_request = Arc::new(on_request);
    let on_connection: ipc::OnConnection = Arc::new(move |stream, peer| {
        if !peer.is_owner_or_root() {
            return;
        }
        let on_request = Arc::clone(&on_request);
        tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(stream);
            let mut line = String::new();
            let mut reader = BufReader::new(r.take(MAX_LINE));
            let read = reader.read_line(&mut line);
            if !matches!(tokio::time::timeout(TIMEOUT, read).await, Ok(Ok(_))) {
                return;
            }
            if Request::parse(&line) == Some(Request::Quit) {
                let (outcome, reply) = oneshot::channel();
                let (done, written) = std::sync::mpsc::sync_channel(1);
                on_request(Launch::Quit(RemoteQuit { outcome, written }));
                if let Ok(Ok(answer)) = tokio::time::timeout(TIMEOUT, reply).await {
                    let _ = w.write_all(answer.as_bytes()).await;
                    let _ = w.flush().await;
                }
                let _ = done.try_send(());
                return;
            }
            let answer = match Request::parse(&line) {
                Some(request) => {
                    on_request(Launch::Action(request));
                    "ok\n"
                }
                None => "unknown\n",
            };
            let _ = w.write_all(answer.as_bytes()).await;
            let _ = w.flush().await;
        });
    });
    ipc::listen(&ipc::tray_endpoint(home), on_connection, stop)?;
    Ok(Owner { _lock: lock })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn requests_are_one_word_lines() {
        for r in [
            Request::Show,
            Request::Setup,
            Request::Choose,
            Request::Settings,
            Request::Usage,
            Request::Tasks,
            Request::Screen,
            Request::SignIn,
            Request::Ping,
            Request::Quit,
        ] {
            assert_eq!(Request::parse(&format!("{}\n", r.as_str())), Some(r));
        }
        assert_eq!(Request::parse("exit"), None);
        assert_eq!(Request::parse(""), None);
    }

    #[tokio::test]
    async fn a_second_launch_hands_its_request_to_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        // No tray yet: nothing takes the request.
        assert!(!send(&home, Request::Show).await.unwrap());

        let got = Arc::new(Mutex::new(Vec::new()));
        let stop = CancellationToken::new();
        let seen = Arc::clone(&got);
        let _owner = listen(
            &home,
            move |launch| {
                seen.lock().unwrap().push(match launch {
                    Launch::Action(request) => request,
                    Launch::Quit(_) => Request::Quit,
                });
            },
            stop.clone(),
        )
        .unwrap();
        assert!(send(&home, Request::Show).await.unwrap());
        assert!(send(&home, Request::Setup).await.unwrap());
        assert!(send(&home, Request::Choose).await.unwrap());
        assert_eq!(*got.lock().unwrap(), [Request::Show, Request::Setup, Request::Choose]);
        // Nothing to quit in another home; here the tray gets `quit` (and,
        // as this one does not stop listening, quitting times out).
        assert!(!quit(&Home::new(dir.path().join("none")), Duration::from_secs(1)).await.unwrap());
        assert_eq!(quit(&home, Duration::from_millis(300)).await.unwrap_err().kind, "OUTCOME_UNKNOWN");
        assert_eq!(got.lock().unwrap().last(), Some(&Request::Quit));

        // Another home has its own tray.
        let other = Home::new(dir.path().join("other"));
        assert!(!send(&other, Request::Show).await.unwrap());
        stop.cancel();
    }

    #[tokio::test]
    async fn only_one_tray_listens_per_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        let stop = CancellationToken::new();
        let got = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&got);
        let first = listen(
            &home,
            move |launch| {
                let Launch::Action(request) = launch else { panic!("expected a launch action") };
                seen.lock().unwrap().push(request);
            },
            stop.clone(),
        )
        .unwrap();
        // A second tray, as if started at the same moment, is refused and
        // leaves the first's endpoint alone (on macOS binding would replace
        // the socket file).
        let second = listen(&home, |_| panic!("the second tray got a request"), stop.clone());
        assert_eq!(second.unwrap_err().kind(), io::ErrorKind::AddrInUse);
        assert!(hand_over(&home, Request::Show, Duration::from_secs(5)).await.unwrap());
        assert_eq!(*got.lock().unwrap(), [Request::Show]);

        // Once the first has gone, the next tray takes over.
        stop.cancel();
        drop(first);
        let stop = CancellationToken::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let _next = loop {
            match listen(&home, |_| {}, stop.clone()) {
                Ok(owner) => break owner,
                // The first's pipe instance (Windows) closes as its task ends.
                Err(e) if std::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let _ = e;
                }
                Err(e) => panic!("the next tray could not listen: {e}"),
            }
        };
        stop.cancel();
    }
}
