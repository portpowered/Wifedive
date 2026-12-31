//! Revocation must reach actions already inside a computer-use worker.
//! Remember only the sessions started through MCP, on their original worker.
//! The plugin owns cancellation, input release and the user's app policy.

use super::{Arc, DispatchParams, Origin, PortosConfig, RpcError, Runtime, Weak, Worker, json, now_rfc3339};
use portos_domain::protocol::DispatchResult;
use portos_jsonrpc::error_codes;

pub(super) struct Session {
    worker: Weak<Worker>,
    expires: String,
    end: DispatchParams,
}

impl Session {
    async fn stop(self) {
        if let Some(worker) = self.worker.upgrade()
            && let Err(error) = worker.dispatch(self.end).await
        {
            tracing::warn!(code = error.code, "could not confirm the end of a revoked MCP computer session");
        }
    }
}

impl Runtime {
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
            && !self.owns_mcp_session(worker, &params.local_route_id, id)
        {
            return Err(RpcError::new(error_codes::NOT_FOUND, "no such MCP computer session; start a new one")
                .with_data("reason", json!("SESSION_EXPIRED")));
        }
        if name != "start-session" && name != "end-session" {
            return worker.dispatch(params).await;
        }
        let result = worker.dispatch(params.clone()).await?;
        let starting = name == "start-session";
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
            let desired = self.last_desired.read().await;
            let mut sessions = self.mcp_sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = now_rfc3339();
            let owner = Arc::downgrade(worker);
            // The bundled worker uses the same fixed-width UTC timestamp.
            // A local session reusing a short ID must never inherit MCP ownership.
            sessions.retain(|s| {
                s.worker.strong_count() > 0
                    && s.expires >= now
                    && !(s.worker.ptr_eq(&owner) && s.end.local_route_id == params.local_route_id && s.end.message.body["sessionId"] == id)
            });
            if !starting || origin != Origin::Mcp {
                return Ok(result);
            }
            let allowed = desired.as_ref().is_some_and(|d| {
                d.config.desktop.enabled
                    && d.config.mcp.allow_computer_use
                    && d.config.mcp.computer_use_instance.as_ref().is_none_or(|target| *target == params.instance_id)
            });
            let mut end = params;
            end.dispatch_id = self.deps.ids.next("dispatch");
            end.timeout_ms = 3_000;
            end.message.header.name = "end-session".into();
            end.message.body = json!({"sessionId":id});
            let session = Session { worker: owner, expires, end };
            if allowed && !session.expires.is_empty() {
                sessions.push(session);
                None
            } else {
                Some(session)
            }
        };
        if let Some(session) = revoked {
            session.stop().await;
        }
        Ok(result)
    }

    fn owns_mcp_session(&self, worker: &Arc<Worker>, route: &str, id: &str) -> bool {
        let owner = Arc::downgrade(worker);
        self.mcp_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|s| s.worker.ptr_eq(&owner) && s.end.local_route_id == route && s.end.message.body["sessionId"] == id)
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
            sessions
                .extract_if(.., |s| {
                    !mcp.allow_computer_use || mcp.computer_use_instance.as_ref().is_some_and(|id| *id != s.end.instance_id)
                })
                .collect::<Vec<_>>()
        };
        futures_util::future::join_all(revoked.into_iter().map(Session::stop)).await;
    }
}
