//! Long-running modes: `daemon`, `app-server` and `mcp`.

use std::sync::Arc;
use std::time::Duration;

use portos_config::Home;
use portos_domain::MessageRef;
use portos_jsonrpc::{Limits, Peer, RpcError};
use portos_local_mcp::{McpServer, backend};
use portos_runtime::{HomeLock, LocalApi, LockError, Runtime, RuntimeDeps, ipc, watch_config};
use serde_json::Value;
use tokio::sync::{RwLock, RwLockWriteGuard};
use tokio_util::sync::CancellationToken;

use crate::client::{Client, Need};
use crate::exit::{self, Failure};

/// Takes ownership of a home for a long-running mode.
fn own(home: &Home) -> Result<(HomeLock, Arc<Runtime>), Failure> {
    home.init()?;
    let lock = HomeLock::try_acquire(home).map_err(|e| lock_failure(&e))?;
    Ok((lock, open(home)?))
}

fn open(home: &Home) -> Result<Arc<Runtime>, Failure> {
    Runtime::open(home.clone(), RuntimeDeps::production(home)).map_err(|e| Failure::new(exit::FAILURE, e.to_string()))
}

fn lock_failure(e: &LockError) -> Failure {
    match e {
        LockError::Busy(h) => {
            Failure::new(exit::HOME_BUSY, format!("a Port OS runtime is already running for {h}; use `portos status` to reach it"))
        }
        e @ LockError::Io { .. } => Failure::new(exit::FAILURE, e.to_string()),
    }
}

/// How long a starting daemon waits for a temporary runtime to give it the home.
const HANDOVER_WAIT: Duration = Duration::from_mins(1);

/// Takes ownership of a home for the daemon. A runtime that holds the home
/// and does not answer is a temporary one (`portos mcp` with no daemon,
/// which can run for days): the daemon asks it for the home and waits for
/// it. Another daemon that answers keeps the home.
async fn own_for_daemon(home: &Home) -> Result<(HomeLock, Arc<Runtime>), Failure> {
    home.init()?;
    let deadline = tokio::time::Instant::now() + HANDOVER_WAIT;
    let mut request = None;
    let lock = loop {
        match HomeLock::try_acquire(home) {
            Ok(lock) => break Ok(lock),
            Err(LockError::Busy(_)) if tokio::time::Instant::now() < deadline => {
                if matches!(ipc::connect(home).await, Ok(Some(_))) {
                    break Err(lock_failure(&LockError::Busy(home.root().display().to_string())));
                }
                if request.is_none() {
                    tracing::info!("another Port OS runtime holds the home; asking it to hand the home over");
                    match HomeLock::request_handover(home) {
                        Ok(r) => request = Some(r),
                        Err(e) => break Err(Failure::new(exit::HOME_BUSY, format!("cannot ask for the home: {e}"))),
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => break Err(lock_failure(&e)),
        }
    };
    drop(request);
    let lock = lock?;
    Ok((lock, open(home)?))
}

/// Starts configured instances. Invalid configuration is logged, not fatal:
/// the runtime keeps serving and applies the next valid change.
async fn start(runtime: &Runtime) {
    apply_at_start(runtime).await;
    runtime.set_starting(false);
}

async fn apply_at_start(runtime: &Runtime) {
    match runtime.reconcile(None).await {
        Ok(report) => {
            for step in report.results.iter().filter(|s| !s.ok) {
                tracing::warn!(instance = step.action.instance(), error = step.error.as_deref().unwrap_or(""), "instance did not start");
            }
        }
        Err(issues) => match runtime.reconcile_last_known_good().await {
            Some(Ok(_)) => tracing::error!(
                "configuration is invalid; running the last known good configuration, with nothing shared with Port OS Cloud, until it is fixed:\n{issues}"
            ),
            Some(Err(old)) => tracing::error!(
                "configuration is invalid; no instances started until it is fixed:\n{issues}\nThe last known good configuration is no longer valid either:\n{old}"
            ),
            None => tracing::error!("configuration is invalid; no instances started until it is fixed:\n{issues}"),
        },
    }
}

/// Ctrl-C, or SIGTERM on Unix.
pub(crate) async fn terminate_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

pub async fn daemon(home: Home, service: bool) -> Result<(), Failure> {
    if service && cfg!(windows) {
        return Err(Failure::new(
            exit::FAILURE,
            "running under the Windows Service Control Manager arrives with the installer (M4); run `portos daemon` in a terminal for now",
        ));
    }
    let (lock, runtime) = own_for_daemon(&home).await?;
    // Before the wifedive worker starts: its environment is cleared, so the statistics opt-out
    // of this one goes to it in a file.
    crate::wifedive::store_opt_out(&home);
    runtime.mark_serving();
    runtime.set_starting(true);
    let stop = CancellationToken::new();
    // Listen first, so clients can connect while instances start.
    let server = ipc::serve(&home, LocalApi::new(runtime.clone(), stop.clone()), stop.clone())
        .map_err(|e| Failure::new(exit::HOME_BUSY, format!("cannot listen on {}: {e}", ipc::endpoint(&home))))?;
    start(&runtime).await;
    // After local readiness: the cloud never gates local control.
    runtime.hold_cloud_connection().await;
    let watcher = watch_config(runtime.clone(), Duration::from_secs(1), stop.clone());
    tracing::info!(home = %home.root().display(), endpoint = %ipc::endpoint(&home), "portos daemon ready; press Ctrl-C to stop");
    tokio::select! {
        () = terminate_signal() => tracing::info!("stopping"),
        () = stop.cancelled() => tracing::info!("stop requested"),
    }
    stop.cancel();
    let _ = server.await;
    let _ = watcher.await;
    runtime.shutdown().await;
    drop(lock);
    tracing::info!("stopped");
    Ok(())
}

/// The socket path or pipe name `--listen` asks for; `None` for stdio.
fn listen_endpoint(listen: &str) -> Result<Option<String>, Failure> {
    let usage = |why: &str| Err(Failure::new(exit::USAGE, format!("--listen {listen:?}: {why}")));
    if listen == "stdio://" {
        return Ok(None);
    }
    if let Some(path) = listen.strip_prefix("unix://") {
        if cfg!(windows) {
            return usage("unix:// is for Linux and macOS; use pipe://<name> on Windows");
        }
        let path = std::path::Path::new(path);
        if !path.is_absolute() {
            return usage("unix:// needs an absolute socket path");
        }
        // A stale socket is replaced; anything else at the path is kept.
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt;
            if std::fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_socket()) {
                return usage("the path exists and is not a socket");
            }
        }
        return Ok(Some(path.display().to_string()));
    }
    if let Some(name) = listen.strip_prefix("pipe://") {
        if !cfg!(windows) {
            return usage("pipe:// is for Windows; use unix://<path> on Linux and macOS");
        }
        if name.is_empty() || name.len() > 200 || name.contains(['\\', '/']) {
            return usage("pipe:// needs a name without slashes, such as pipe://my-app-portos");
        }
        return Ok(Some(format!(r"\\.\pipe\{name}")));
    }
    usage("use stdio://, unix://<path> or pipe://<name>")
}

/// Resolves once stdin is closed: the parent that started this process is
/// gone or wants it to stop. Input is ignored.
async fn stdin_closed() {
    use tokio::io::AsyncReadExt;
    let mut stdin = tokio::io::stdin();
    let mut buf = [0u8; 1024];
    while matches!(stdin.read(&mut buf).await, Ok(n) if n > 0) {}
}

pub async fn app_server(home: Home, listen: &str) -> Result<(), Failure> {
    let endpoint = listen_endpoint(listen)?;
    let (lock, runtime) = own(&home)?;
    runtime.mark_serving();
    runtime.set_starting(true);
    let stop = CancellationToken::new();
    if let Some(name) = endpoint {
        // Listen first, so clients can connect while instances start.
        let server = ipc::serve_at(&name, LocalApi::new(runtime.clone(), stop.clone()), stop.clone())
            .map_err(|e| Failure::new(exit::FAILURE, format!("cannot listen on {name}: {e}")))?;
        start(&runtime).await;
        runtime.hold_cloud_connection().await;
        tracing::info!(endpoint = %name, "portos app-server ready");
        tokio::select! {
            () = stdin_closed() => {}
            () = stop.cancelled() => {}
            () = terminate_signal() => {}
        }
        stop.cancel();
        let _ = server.await;
        runtime.shutdown().await;
        drop(lock);
        return Ok(());
    }
    start(&runtime).await;
    runtime.hold_cloud_connection().await;
    tracing::info!("portos app-server ready on stdio");
    let peer = Peer::spawn(
        tokio::io::stdin(),
        tokio::io::stdout(),
        "server",
        Arc::new(LocalApi::new(runtime.clone(), stop.clone())),
        Limits::stdio_server(),
    );
    tokio::select! {
        () = peer.closed() => {}
        () = stop.cancelled() => {
            // `shutdown` cancels `stop` before its reply is queued. The parent
            // hangs up once it has the reply; an idle one gets 500 ms.
            let _ = tokio::time::timeout(Duration::from_millis(500), peer.closed()).await;
        }
        () = terminate_signal() => {}
    }
    peer.close().await;
    runtime.shutdown().await;
    drop(lock);
    Ok(())
}

/// Handover first drains ordinary calls. Tokio queues new readers behind
/// a waiting writer, so the requests that interrupt an action must still
/// be able to read the current client while that action is running.
struct McpClient {
    ordinary: RwLock<()>,
    current: RwLock<Option<Client>>,
}

impl McpClient {
    fn new(client: Client) -> Self {
        Self { ordinary: RwLock::new(()), current: RwLock::new(Some(client)) }
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let stop = method == "message/dispatch" && computer_use_stop(&params["message"]);
        let _ordinary = if stop { None } else { Some(self.ordinary.read().await) };
        match self.current.read().await.as_ref() {
            Some(client) => client.call(method, params).await,
            None => Err(crate::client::daemon_stopped()),
        }
    }

    async fn drain(&self) -> RwLockWriteGuard<'_, Option<Client>> {
        let _ordinary = self.ordinary.write().await;
        // Also finish any stops before closing the old runtime.
        self.current.write().await
    }
}

/// Only scheduling changes here. The local API still checks the original
/// request and the runtime applies its usual MCP permissions.
fn computer_use_stop(message: &Value) -> bool {
    let is_stop = |namespace: &str, name: &str| {
        namespace.rsplit('/').next() == Some("computer-use") && matches!(name, "stop-actions" | "end-session")
    };
    if let Some(reference) = message.as_str() {
        return MessageRef::parse(reference).is_ok_and(|m| is_stop(&m.namespace, &m.name));
    }
    let header = &message["header"];
    matches!((header["namespace"].as_str(), header["name"].as_str()), (Some(ns), Some(name)) if is_stop(ns, name))
}

pub async fn mcp(home: Home, no_ephemeral: bool) -> Result<(), Failure> {
    home.init()?;
    let first = Client::connect(&home, no_ephemeral, Need::All).await?;
    tracing::info!(daemon = first.is_daemon(), "portos mcp serving on stdio");
    let client = Arc::new(McpClient::new(first));
    let c = client.clone();
    let server = McpServer::new(backend(move |method, params| {
        let c = c.clone();
        async move { c.call(&method, params).await }
    }));
    let handover = tokio::spawn(hand_over_when_asked(home.clone(), client.clone()));
    let peer = server.serve(tokio::io::stdin(), tokio::io::stdout());
    tokio::select! {
        () = peer.closed() => {}
        () = terminate_signal() => {}
    }
    handover.abort();
    peer.close().await;
    if let Some(client) = client.drain().await.take() {
        client.close().await;
    }
    Ok(())
}

/// A session can run for days. While it holds the home with a temporary
/// runtime, a daemon that starts asks for the home: the session lets its
/// calls finish, stops its runtime, releases the home and talks to the
/// daemon from then on.
async fn hand_over_when_asked(home: Home, client: Arc<McpClient>) {
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let temporary = client.current.read().await.as_ref().is_some_and(|c| !c.is_daemon());
        if !temporary || !HomeLock::handover_wanted(&home) {
            continue;
        }
        let mut current = client.drain().await;
        tracing::info!("a Port OS daemon is starting; handing the home over to it");
        if let Some(old) = current.take() {
            old.close().await;
        }
        *current = after_handover(&home).await;
        match current.as_ref() {
            Some(c) if c.is_daemon() => tracing::info!("now using the Port OS daemon"),
            Some(_) => tracing::warn!("the daemon did not start; serving with a temporary runtime again"),
            None => tracing::warn!("the daemon did not start and the home could not be taken back"),
        }
    }
}

/// The daemon that asked for the home, once it answers; a temporary
/// runtime again if it never does.
async fn after_handover(home: &Home) -> Option<Client> {
    let deadline = tokio::time::Instant::now() + HANDOVER_WAIT;
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(c)) = Client::connect_daemon(home).await {
            return Some(c);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    match Client::connect(home, false, Need::All).await {
        Ok(c) => Some(c),
        Err(e) => {
            tracing::warn!("{}", e.message);
            None
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // Fixture setup and the fake worker's replies must succeed.
mod tests {
    use std::fs;
    use std::path::Path;

    use portos_testkit::{TestHome, workspace_bin};
    use serde_json::json;

    use super::*;

    #[test]
    fn only_computer_use_stops_can_pass_a_pending_handover() {
        assert!(computer_use_stop(&json!("computer-use/end-session")));
        assert!(computer_use_stop(&json!("port1/systems/zero/capability-interfaces/computer-use/stop-actions@1.0")));
        assert!(computer_use_stop(&json!({"header":{"namespace":"computer-use","name":"end-session","version":"1.0"}})));
        for message in ["computer-use/perform-actions", "computer-use/start-session", "other/stop-actions", "end-session"] {
            assert!(!computer_use_stop(&json!(message)));
        }
    }

    fn fake_desktop() -> TestHome {
        let th = TestHome::new();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-computer-use/plugin");
        let dir = th.home.plugin_dir("computer-use", "0.1.0");
        fs::create_dir_all(dir.join("bin")).unwrap();
        for file in ["plugin.toml", "config.schema.json"] {
            fs::copy(source.join(file), dir.join(file)).unwrap();
        }
        let worker = workspace_bin("portos-computer-use-worker");
        fs::copy(&worker, dir.join("bin").join(worker.file_name().unwrap())).unwrap();
        fs::write(
            th.home.instances_dir().join("computer.toml"),
            "schema_version = 1\n[instance]\nid = \"computer\"\nplugin = \"computer-use\"\nversion = \"0.1.0\"\n[config]\n\
             backend = \"fake\"\nallowed_apps = [\"fixture-app\"]\n",
        )
        .unwrap();
        let path = th.home.config_file();
        let text = fs::read_to_string(&path).unwrap();
        fs::write(path, text.replace("allow_computer_use = false", "allow_computer_use = true")).unwrap();
        th
    }

    #[tokio::test]
    async fn handover_allows_ending_a_session_during_a_running_action() {
        let th = fake_desktop();
        let first = Client::connect(&th.home, false, Need::All).await.unwrap();
        let client = Arc::new(McpClient::new(first));
        let control = |action: &str, body: Value| {
            let params = json!({"origin":"mcp","target":"computer/computer","message":format!("computer-use/{action}"),"body":body});
            client.call("message/dispatch", params)
        };
        let start = control("start-session", json!({})).await.unwrap();
        let id = &start["response"]["body"]["sessionId"];
        let seen = control("observe", json!({"sessionId":id,"windowId":"win-1"})).await.unwrap();
        let observation = &seen["response"]["body"]["observation"]["observationId"];
        let actions = control(
            "perform-actions",
            json!({"sessionId":id,"observationId":observation,"actions":[
                {"type":"KEY_DOWN","key":"Shift"}, {"type":"WAIT","durationMs":10_000}, {"type":"CLICK","position":{"x":20,"y":20}}
            ]}),
        );

        let _request = HomeLock::request_handover(&th.home).unwrap();
        let cancel = async {
            // A failed read proves the handover writer is queued behind our call.
            while client.ordinary.try_read().is_ok() {
                tokio::task::yield_now().await;
            }
            // The delegate gives its end-session request two seconds.
            let end = control("end-session", json!({"sessionId":id}));
            tokio::select! {
                biased;
                _ = client.call("endpoints/query", json!({})) => unreachable!("ordinary calls must wait for the daemon"),
                result = tokio::time::timeout(Duration::from_secs(2), end) => result,
            }
        };
        // Poll the action first. Stop polling handover as soon as both calls
        // finish: this fixture requests the home without starting a daemon.
        let calls = async { tokio::join!(biased; actions, cancel) };
        let result = tokio::select! {
            biased;
            result = tokio::time::timeout(Duration::from_secs(5), calls) => result,
            () = hand_over_when_asked(th.home.clone(), client.clone()) => unreachable!(),
        };
        client.drain().await.take().unwrap().close().await;
        let (actions, ended) = result.unwrap();
        ended.unwrap().unwrap();
        let body = &actions.unwrap()["response"]["body"];
        assert_eq!(body["outcome"], "STOPPED", "{body}");
        assert_eq!(body["stopReason"], "SESSION_ENDED", "{body}");
        assert!(body["completedActions"].as_u64().unwrap() <= 1);
        assert_eq!(body["heldKeys"], json!([]));
    }
}
