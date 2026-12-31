//! Revocation must reach actions already inside a computer-use worker.
//! Remember only the sessions started through MCP, on their original worker.
//! The plugin owns cancellation, input release and the user's app policy.

use super::{Arc, BTreeMap, DispatchParams, Duration, Origin, Outcome, PortosConfig, RpcError, Runtime, Weak, Worker, json, now_rfc3339};
use portos_domain::protocol::DispatchResult;
use portos_jsonrpc::error_codes;

/// Bound the cleanup records for one worker to the bundled engine's four
/// session slots. The engine enforces its live limit across all origins.
const MAX_TRACKED_PER_WORKER: usize = 4;

#[derive(Default)]
pub(super) struct Sessions {
    // Expiration removes access, but only a confirmed end settles release.
    tracked: Vec<Session>,
    stopping: usize,
    unconfirmed: bool,
}

struct Session {
    worker: Weak<Worker>,
    expires: String,
    end: DispatchParams,
}

/// A batch marked pending while the same lock protects its removal. A
/// concurrent revoke must not see an empty registry and report success.
struct Pending(Vec<Session>);

impl Sessions {
    /// Reaping stops further input but cannot confirm a key or button went
    /// up. Keep a warning for the next explicit apply, not a stale owner
    /// that can neither clean up nor be safely transferred to a new worker.
    fn forget_lost_workers(&mut self) {
        let before = self.tracked.len();
        self.tracked.retain(|s| s.worker.upgrade().is_some_and(|worker| !worker.is_reaped()));
        self.unconfirmed |= self.tracked.len() < before;
    }

    fn take(&mut self, mut matches: impl FnMut(&Session) -> bool) -> Pending {
        let batch: Vec<_> = self.tracked.extract_if(.., |s| matches(s)).collect();
        self.stopping += usize::from(!batch.is_empty());
        Pending(batch)
    }
}

fn allowed(config: &PortosConfig, instance: &str) -> bool {
    config.desktop.enabled
        && config.mcp.allow_computer_use
        && config.mcp.computer_use_instance.as_ref().is_none_or(|target| target == instance)
}

fn unconfirmed() -> RpcError {
    RpcError::new(
        error_codes::OUTCOME_UNKNOWN,
        "The worker did not confirm MCP computer session cleanup. Check the computer before continuing.",
    )
}

async fn stop_sessions((worker, ends): (Arc<Worker>, Vec<DispatchParams>)) -> bool {
    if worker.is_reaped() {
        return false;
    }
    // Send each end once. Stops share the worker's reserved capacity, even
    // when the action to interrupt and unrelated reads fill the other slots.
    let results = futures_util::future::join_all(ends.into_iter().map(|end| worker.dispatch_priority(end))).await;
    if results.iter().all(|result| match result {
        Ok(result) => result.outcome == Outcome::Completed,
        Err(e) => {
            let reason = e.data.as_ref().and_then(|data| data["reason"].as_str());
            e.code == error_codes::NOT_FOUND && matches!(reason, Some("SESSION_EXPIRED" | "SESSION_NOT_FOUND"))
        }
    }) {
        return true;
    }

    // The worker may still be injecting input. Give its shutdown hook a
    // chance to release it, then terminate only this original generation.
    // Neither a lost response nor a forced stop confirms the input outcome.
    tracing::warn!(instance = %worker.instance_id(), "could not confirm MCP session cleanup; stopping its worker");
    if !worker.is_reaped() && tokio::time::timeout(Duration::from_secs(1), worker.stop()).await.is_err() {
        worker.kill().await;
    }
    false
}

impl Runtime {
    async fn stop_revoked(&self, Pending(revoked): Pending) -> Result<(), RpcError> {
        if revoked.is_empty() {
            return Ok(());
        }
        let mut workers = BTreeMap::new();
        let mut missing = false;
        for session in revoked {
            if let Some(worker) = session.worker.upgrade() {
                workers.entry(worker.generation_id().to_owned()).or_insert_with(|| (worker, Vec::new())).1.push(session.end);
            } else {
                missing = true;
            }
        }
        // The IPC client may disappear after applying the change. Keep the
        // stop alive, and do not report success while it is still running.
        let registry = self.mcp_sessions.clone();
        let cleanup = tokio::spawn(async move {
            // A missing worker must not short-circuit stops on the others.
            let results = futures_util::future::join_all(workers.into_values().map(stop_sessions)).await;
            let confirmed = !missing && results.into_iter().all(|ok| ok);
            let mut state = registry.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.stopping -= 1;
            state.unconfirmed |= !confirmed;
            confirmed
        });
        if matches!(tokio::time::timeout(Duration::from_secs(5), cleanup).await, Ok(Ok(true))) { Ok(()) } else { Err(unconfirmed()) }
    }

    /// The caller has detached this worker from the registry. A change of
    /// app list can replace it without changing the MCP gate. End its MCP
    /// sessions explicitly: instance shutdown alone cannot confirm release
    /// of held input. Never touch sessions on a replacement generation.
    pub(super) async fn stop_retiring_worker(&self, worker: Arc<Worker>) {
        let owner = Arc::downgrade(&worker);
        let revoked = self.mcp_sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take(|s| s.worker.ptr_eq(&owner));
        if self.stop_revoked(revoked).await.is_ok() {
            worker.stop().await;
        } else if !worker.is_reaped() {
            // Cleanup already attempted graceful shutdown. Do not start a
            // replacement while the previous generation can still act.
            worker.kill().await;
        }
    }

    /// An automatic configuration reload might have performed the revocation
    /// before the user's explicit apply. Report an unconfirmed stop once to
    /// that caller, and always report it while cleanup is still pending.
    pub(crate) fn check_mcp_cleanup(&self) -> Result<(), RpcError> {
        let mut state = self.mcp_sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.forget_lost_workers();
        if state.stopping > 0 || std::mem::take(&mut state.unconfirmed) {
            return Err(unconfirmed());
        }
        Ok(())
    }

    /// Starts on the bundled computer route are serialized. Reclaim expired
    /// records at capacity, without ever forgetting an unconfirmed release.
    /// The caller sends the ends after dropping the registry lock.
    fn reclaim_expired(&self, worker: &Arc<Worker>) -> Result<Option<Pending>, RpcError> {
        let owner = Arc::downgrade(worker);
        let mut sessions = self.mcp_sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if sessions.tracked.iter().filter(|s| s.worker.ptr_eq(&owner)).count() < MAX_TRACKED_PER_WORKER {
            return Ok(None);
        }
        let now = now_rfc3339();
        let expired = sessions.take(|s| s.worker.ptr_eq(&owner) && s.expires <= now);
        if expired.0.is_empty() {
            return Err(RpcError::new(error_codes::OVERLOADED, "too many computer-use sessions; end one first")
                .with_data("reason", json!("OVERLOADED")));
        }
        Ok(Some(expired))
    }

    pub(super) async fn dispatch_desktop(
        &self,
        worker: &Arc<Worker>,
        params: DispatchParams,
        origin: Origin,
    ) -> Result<DispatchResult, RpcError> {
        let name = params.message.header.name.as_str();
        // An MCP client must not borrow a local or cloud session. That
        // would put its actions outside the scope of an MCP revocation.
        if origin == Origin::Mcp
            && name != "start-session"
            && let Some(id) = params.message.body["sessionId"].as_str()
            && !self.owns_mcp_session(worker, &params.local_route_id, id, name)
        {
            return Err(RpcError::new(error_codes::NOT_FOUND, "no such MCP computer session; start a new one")
                .with_data("reason", json!("SESSION_EXPIRED")));
        }
        let starting = name == "start-session";
        if starting
            && origin == Origin::Mcp
            && let Some(expired) = self.reclaim_expired(worker)?
        {
            self.stop_revoked(expired).await?;
            // The operator could have revoked access during the cleanup.
            if !self.last_desired.read().await.as_ref().is_some_and(|d| allowed(&d.config, &params.instance_id)) {
                return Err(RpcError::new(error_codes::DENIED, "MCP desktop access was revoked"));
            }
        }
        let result = match name {
            "start-session" => worker.dispatch(params.clone()).await?,
            "end-session" => worker.dispatch_priority(params.clone()).await?,
            "stop-actions" => return worker.dispatch_priority(params).await,
            _ => return worker.dispatch(params).await,
        };
        let body = if starting {
            let Some(response) = &result.response else { return Ok(result) };
            &response.body
        } else {
            &params.message.body
        };
        let Some(id) = body["sessionId"].as_str() else { return Ok(result) };
        let id = id.to_owned();
        let expires = body["expiresAt"].as_str().unwrap_or_default().to_owned();
        // Synchronize recording a newly opened session with narrowing the gate.
        // Never hold the configuration lock across a worker call.
        let revoked = {
            // Hold the registry read lock through insertion. A retiring
            // generation either drains this session or is already detached.
            let records = self.records.read().await;
            let desired = self.last_desired.read().await;
            let mut sessions = self.mcp_sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let owner = Arc::downgrade(worker);
            // A local session reusing a short ID must never inherit MCP
            // ownership. We cannot safely probe the old release by that ID.
            let mut reused = false;
            sessions.tracked.retain(|s| {
                let same =
                    s.worker.ptr_eq(&owner) && s.end.local_route_id == params.local_route_id && s.end.message.body["sessionId"] == id;
                reused |= same && starting && origin != Origin::Mcp;
                !(same && (starting || result.outcome == Outcome::Completed))
            });
            sessions.unconfirmed |= reused;
            sessions.forget_lost_workers();
            if !starting || origin != Origin::Mcp {
                return Ok(result);
            }
            let current = records.get(&params.instance_id).and_then(|r| r.worker.as_ref());
            let allowed = current.is_some_and(|active| Arc::ptr_eq(active, worker))
                && desired.as_ref().is_some_and(|d| allowed(&d.config, &params.instance_id));
            let mut end = params;
            end.dispatch_id = self.deps.ids.next("dispatch");
            end.timeout_ms = 3_000;
            end.message.header.name = "end-session".into();
            end.message.body = json!({"sessionId":id});
            let session = Session { worker: owner, expires, end };
            if allowed && !session.expires.is_empty() {
                sessions.tracked.push(session);
                None
            } else {
                sessions.stopping += 1;
                Some(Pending(vec![session]))
            }
        };
        if let Some(pending) = revoked {
            self.stop_revoked(pending).await?;
            return Err(RpcError::new(error_codes::NOT_FOUND, "the MCP computer session ended before it could be used")
                .with_data("reason", json!("SESSION_EXPIRED")));
        }
        Ok(result)
    }

    fn owns_mcp_session(&self, worker: &Arc<Worker>, route: &str, id: &str, action: &str) -> bool {
        let owner = Arc::downgrade(worker);
        let mut sessions = self.mcp_sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Both clocks are formatted by the same fixed-width UTC encoder.
        let now = now_rfc3339();
        let Some(index) = sessions.tracked.iter().position(|s| {
            s.expires > now && s.worker.ptr_eq(&owner) && s.end.local_route_id == route && s.end.message.body["sessionId"] == id
        }) else {
            return false;
        };
        // The route serializes input. If only the reserved slot is free,
        // interrupt the latest input before waiting for an older session
        // whose caller might have abandoned a slow operation.
        if matches!(action, "perform-actions" | "open" | "focus-window") {
            sessions.tracked[..=index].rotate_right(1);
        }
        true
    }

    /// Apply removals before a slow reconcile. Grants still require a complete
    /// valid snapshot. A change of target first removes access to the old one.
    pub(super) async fn restrict_mcp_desktop(&self, next: &PortosConfig) {
        let revoked = {
            let mut desired = self.last_desired.write().await;
            let Some(active) = desired.as_mut() else { return };
            let mcp = &mut active.config.mcp;
            if !next.desktop.enabled || !next.mcp.allow_computer_use {
                mcp.allow_computer_use = false;
            } else if let Some(target) = &next.mcp.computer_use_instance {
                if mcp.computer_use_instance.as_ref().is_some_and(|id| id != target) {
                    mcp.allow_computer_use = false;
                } else {
                    mcp.computer_use_instance = Some(target.clone());
                }
            }
            let mut sessions = self.mcp_sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.take(|s| !mcp.allow_computer_use || mcp.computer_use_instance.as_ref().is_some_and(|id| *id != s.end.instance_id))
        };
        // check_mcp_cleanup reports failures to the next explicit apply.
        let _ = self.stop_revoked(revoked).await;
    }
}
