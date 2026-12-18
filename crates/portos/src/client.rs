//! One-shot access to a home's runtime: the daemon over IPC when one is
//! running, otherwise a temporary in-process runtime (architecture plan
//! §11a, "One owner per home").

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use portos_config::Home;
use portos_jsonrpc::{CallError, Peer, RpcError, error_codes};
use portos_runtime::{HomeLock, LocalApi, LockError, Runtime, RuntimeDeps, ipc};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::exit::{self, Failure};

/// Which instances a temporary runtime must start.
pub enum Need {
    /// None: load configuration only.
    Nothing,
    /// Every automatically started instance.
    All,
    /// Only these instances.
    Instances(BTreeSet<String>),
}

pub enum Client {
    /// The daemon over IPC. A long-lived client (`portos mcp`) outlives a
    /// daemon restart: when the connection is gone, the next call connects
    /// to the daemon again before it sends anything.
    Daemon {
        home: Home,
        peer: tokio::sync::Mutex<Peer>,
    },
    Ephemeral {
        runtime: Arc<Runtime>,
        api: LocalApi,
        _lock: HomeLock,
    },
}

const IPC_TIMEOUT: Duration = Duration::from_secs(120);

impl Client {
    pub async fn connect(home: &Home, no_ephemeral: bool, need: Need) -> Result<Self, Failure> {
        if let Some(peer) = daemon(home).await? {
            return Ok(Self::daemon_client(home, peer));
        }
        if no_ephemeral {
            return Err(Failure::new(
                exit::NO_DAEMON,
                format!("no Port OS daemon is running for {}; start one with `portos daemon`", home.root().display()),
            ));
        }
        let lock = match HomeLock::try_acquire(home) {
            Ok(lock) => lock,
            Err(LockError::Busy(_)) => return wait_for_daemon(home).await.map(|peer| Self::daemon_client(home, peer)),
            Err(e) => return Err(Failure::new(exit::FAILURE, e.to_string())),
        };
        let runtime = Runtime::open(home.clone(), RuntimeDeps::production(home)).map_err(|e| Failure::new(exit::FAILURE, e.to_string()))?;
        let only = match &need {
            Need::Nothing => Some(BTreeSet::new()),
            Need::All => None,
            Need::Instances(set) => Some(set.clone()),
        };
        match runtime.reconcile(only.as_ref()).await {
            Ok(report) => {
                for step in report.results.iter().filter(|s| !s.ok) {
                    eprintln!("warning: {}: {}", step.action.instance(), step.error.as_deref().unwrap_or("failed"));
                }
            }
            Err(issues) if matches!(need, Need::Nothing) => tracing::debug!("configuration invalid: {issues}"),
            Err(issues) => {
                runtime.shutdown().await;
                return Err(Failure::new(exit::INVALID_CONFIG, format!("configuration is invalid:\n{issues}")));
            }
        }
        if !matches!(need, Need::Nothing) {
            eprintln!(
                "hint: no daemon is running, so a temporary runtime handled this command; run `portos daemon` for faster repeated use"
            );
        }
        let api = LocalApi::new(runtime.clone(), CancellationToken::new());
        Ok(Self::Ephemeral { runtime, api, _lock: lock })
    }

    /// The daemon, if one answers now; never a temporary runtime.
    pub async fn connect_daemon(home: &Home) -> Result<Option<Self>, Failure> {
        Ok(daemon(home).await?.map(|peer| Self::daemon_client(home, peer)))
    }

    fn daemon_client(home: &Home, peer: Peer) -> Self {
        Self::Daemon { home: home.clone(), peer: tokio::sync::Mutex::new(peer) }
    }

    pub fn is_daemon(&self) -> bool {
        matches!(self, Self::Daemon { .. })
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        match self {
            Self::Daemon { home, peer } => {
                let peer = {
                    let mut current = peer.lock().await;
                    if current.is_closed() {
                        // Nothing was sent on the lost connection, so a new
                        // one may carry the request, side effect or not.
                        let fresh = daemon(home).await.ok().flatten().ok_or_else(daemon_stopped)?;
                        tracing::info!("reconnected to the Port OS daemon");
                        *current = fresh;
                    }
                    current.clone()
                };
                peer.request(method, params, Some(IPC_TIMEOUT)).await.map_err(|e| daemon_call_error(method, e))
            }
            Self::Ephemeral { api, .. } => api.call(method, params).await,
        }
    }

    pub async fn close(&self) {
        match self {
            Self::Daemon { peer, .. } => peer.lock().await.close().await,
            Self::Ephemeral { runtime, .. } => runtime.shutdown().await,
        }
    }
}

fn daemon_call_error(method: &str, error: CallError) -> RpcError {
    let side_effecting = matches!(method, "message/dispatch" | "config/apply" | "instances/update" | "instances/restart");
    match error {
        CallError::Closed | CallError::Timeout if method == "instances/create" => RpcError::new(
            error_codes::OUTCOME_UNKNOWN,
            "the daemon did not confirm whether it created the instance; check the instance before retrying",
        )
        .with_data("reason", json!("INSTANCE_CREATE_UNCONFIRMED")),
        CallError::Closed if side_effecting => RpcError::new(
            error_codes::OUTCOME_UNKNOWN,
            "the connection to the Port OS daemon closed while it ran the command; it may or may not have taken effect",
        )
        .with_data("reason", json!("DAEMON_DISCONNECTED")),
        CallError::Timeout if side_effecting => error.into_outcome_error().with_data("reason", json!("DAEMON_REPLY_TIMEOUT")),
        CallError::NotSent | CallError::Closed => daemon_stopped(),
        other => other.into_rpc_error(),
    }
}

/// The daemon this client used is gone and none answers now. Nothing was
/// sent, so retrying is safe once a daemon runs again.
pub(crate) fn daemon_stopped() -> RpcError {
    RpcError::new(error_codes::UNAVAILABLE, "the Port OS daemon stopped; start it again with `portos daemon` (nothing was sent)")
        .with_data("reason", json!("DAEMON_STOPPED"))
}

/// Connects to the daemon and completes the `initialize` handshake.
async fn daemon(home: &Home) -> Result<Option<Peer>, Failure> {
    let Some(peer) = ipc::connect(home).await.map_err(|e| Failure::new(exit::FAILURE, format!("cannot reach the daemon: {e}")))? else {
        return Ok(None);
    };
    peer.request(
        "initialize",
        json!({"clientInfo": {"name": "portos-cli", "version": env!("CARGO_PKG_VERSION")}}),
        Some(Duration::from_secs(10)),
    )
    .await
    .map_err(|e| Failure::new(exit::FAILURE, format!("daemon did not answer: {e}")))?;
    Ok(Some(peer))
}

/// Another runtime holds the lock: usually a daemon that is still starting.
async fn wait_for_daemon(home: &Home) -> Result<Peer, Failure> {
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Some(peer) = daemon(home).await? {
            return Ok(peer);
        }
    }
    Err(Failure::new(
        exit::HOME_BUSY,
        format!("another Port OS runtime owns {} and does not accept commands (an MCP or app-server session?)", home.root().display()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_mutation_replies_have_distinct_reasons_and_exit_six() {
        for method in ["instances/update", "instances/restart"] {
            for (transport, reason) in [(CallError::Closed, "DAEMON_DISCONNECTED"), (CallError::Timeout, "DAEMON_REPLY_TIMEOUT")] {
                let error = daemon_call_error(method, transport);
                assert_eq!(error.code, error_codes::OUTCOME_UNKNOWN);
                assert_eq!(error.kind(), Some("OUTCOME_UNKNOWN"));
                let failure = Failure::from(error);
                assert_eq!(failure.code, 6);
                assert_eq!(failure.error.unwrap()["reason"], reason);
            }
            let unsent = daemon_call_error(method, CallError::NotSent);
            assert_eq!(unsent.kind(), Some("UNAVAILABLE"));
            assert_eq!(unsent.data.unwrap()["reason"], "DAEMON_STOPPED");
        }
        assert_eq!(daemon_call_error("instances/list", CallError::Timeout).kind(), Some("TIMEOUT"));
    }
}
