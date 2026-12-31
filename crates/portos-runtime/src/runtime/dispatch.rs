//! Dispatch, origin checks, and command status for local and remote callers.

use portos_domain::protocol::DispatchResult;

use super::{
    Arc, BTreeMap, CommandGuard, CommandStatus, DEFAULT_DISPATCH_TIMEOUT_MS, DispatchParams, DispatchReport, LOCAL_ONLY_MESSAGES, Map,
    MessageRef, Mutex, Origin, Outcome, RECENT_COMMANDS, Route, RpcError, Runtime, STOPS, Value, VecDeque, WIFEDIVE_TASKS, error_codes,
    json, now_rfc3339,
};

impl Runtime {
    /// Dispatches one canonical message to one route.
    ///
    /// Commands to a route are serialized, except for Wifedive's independent snapshot read
    /// and the messages that stop computer use, which reach a command that is running.
    /// Commands to different routes run concurrently. A lost worker yields `OUTCOME_UNKNOWN`.
    pub async fn dispatch(
        &self,
        target: &str,
        message: MessageRef,
        body: Value,
        origin: Origin,
        timeout_ms: Option<u64>,
    ) -> Result<DispatchReport, RpcError> {
        // By the interface's last segment: any namespace of that name is refused.
        let interface = message.namespace.rsplit('/').next().unwrap_or_default();
        let operation = (interface, message.name.as_str());
        let computer_use = interface == "computer-use";
        let delete_data = operation == ("wifedive", "delete-data");
        if origin != Origin::Local && LOCAL_ONLY_MESSAGES.contains(&operation) {
            return Err(RpcError::new(
                error_codes::DENIED,
                format!("{interface}/{} is offered only to local clients on this computer", message.name),
            )
            .with_data("reason", json!("LOCAL_ONLY")));
        }
        let route = self.resolve(target).await?;
        // Serialize reads separately, before acquiring a worker slot. A slow disk can
        // occupy only one slot, and a slow call command cannot hold up a snapshot.
        let lane = if operation == WIFEDIVE_TASKS {
            self.snapshot_lane.clone()
        } else if STOPS.contains(&operation) {
            Arc::default()
        } else {
            self.lane(&route.local_route_id)
        };
        let _serial = lane.lock().await;
        // Resolved again once it is this command's turn: while it waited, the
        // instance may have been replaced or the route removed (test plan
        // F31), so it goes to the route's current worker, or fails without
        // having reached any.
        let route = self.resolve(&route.local_route_id).await?;
        let (desktop, published) = self.policy_flags(&route).await?;
        self.check_policy(&route, desktop, published, origin).await?;
        self.wake(&route.instance_id).await?;
        let iface = route.interface(&message.namespace).ok_or_else(|| {
            RpcError::new(error_codes::UNSUPPORTED, format!("{} does not implement {}", route.display_name, message.namespace))
        })?;
        let message = message.into_message(&iface.version, body);
        let dispatch_id = self.deps.ids.next("dispatch");
        let params = DispatchParams {
            instance_id: route.instance_id.clone(),
            local_route_id: route.native_id.clone(),
            dispatch_id: dispatch_id.clone(),
            timeout_ms: timeout_ms.unwrap_or(DEFAULT_DISPATCH_TIMEOUT_MS),
            message,
        };
        self.record_dispatch(&route, &params, origin);
        let mut guard = CommandGuard { rt: self, dispatch_id: dispatch_id.clone(), finished: false };
        let result = match self.acquire(&route).await {
            Ok(worker) => {
                let result = if computer_use && route.plugin_id == "computer-use" {
                    self.dispatch_desktop(&worker, params, origin).await
                } else {
                    worker.dispatch(params).await
                };
                self.release(&route.instance_id).await;
                result
            }
            Err(e) => Err(e),
        };
        let result = if delete_data && route.plugin_id == "wifedive" {
            super::wifedive_logs::finish(&self.home, &route, result).await
        } else {
            result
        };
        guard.finished = true;
        self.finish_dispatch(&dispatch_id, &result);
        // Once a command has an ID, its error names it, for `messages/status`.
        let result = result.map_err(|e| e.with_data("dispatchId", json!(dispatch_id)))?;
        Ok(DispatchReport { dispatch_id, route, outcome: result.outcome, response: result.response })
    }

    fn finish_dispatch(&self, dispatch_id: &str, result: &Result<DispatchResult, RpcError>) {
        self.update_command(dispatch_id, |c| {
            c.finished_at = Some(now_rfc3339());
            match result {
                Ok(r) => {
                    c.state = match r.outcome {
                        Outcome::Completed => "completed",
                        Outcome::Accepted => "accepted",
                    };
                }
                Err(e) => {
                    c.state = if e.code == error_codes::OUTCOME_UNKNOWN { "outcomeUnknown" } else { "failed" };
                    c.error = Some(e.clone());
                }
            }
        });
    }

    fn record_dispatch(&self, route: &Route, params: &DispatchParams, origin: Origin) {
        let dispatch_id = &params.dispatch_id;
        tracing::info!(route = %route.local_route_id, %dispatch_id, ?origin, "dispatch");
        self.track_command(CommandStatus {
            dispatch_id: dispatch_id.clone(),
            route: route.local_route_id.clone(),
            route_name: route.display_name.clone(),
            instance: route.instance_id.clone(),
            message: serde_json::to_value(&params.message.header).unwrap_or(Value::Null),
            origin: match origin {
                Origin::Local => "local",
                Origin::Mcp => "mcp",
                Origin::Cloud => "cloud",
            },
            state: "running",
            started_at: now_rfc3339(),
            finished_at: None,
            error: None,
            progress: None,
        });
    }

    /// The command with this dispatch ID, if it is one of the last
    /// [`RECENT_COMMANDS`].
    #[must_use]
    pub fn command_status(&self, dispatch_id: &str) -> Option<CommandStatus> {
        self.lock_commands().iter().find(|c| c.dispatch_id == dispatch_id).cloned()
    }

    /// The last [`RECENT_COMMANDS`] commands, running or ended, newest first.
    #[must_use]
    pub fn recent_commands(&self) -> Vec<CommandStatus> {
        self.lock_commands().iter().cloned().collect()
    }

    pub(super) fn lock_commands(&self) -> std::sync::MutexGuard<'_, VecDeque<CommandStatus>> {
        match self.commands.lock() {
            Ok(c) => c,
            Err(p) => p.into_inner(),
        }
    }

    pub(super) fn track_command(&self, status: CommandStatus) {
        let mut commands = self.lock_commands();
        commands.push_front(status);
        commands.truncate(RECENT_COMMANDS);
    }

    pub(super) fn update_command(&self, dispatch_id: &str, f: impl FnOnce(&mut CommandStatus)) {
        if let Some(c) = self.lock_commands().iter_mut().find(|c| c.dispatch_id == dispatch_id) {
            f(c);
        }
    }

    pub(super) async fn check_policy(&self, route: &Route, desktop: bool, published: bool, origin: Origin) -> Result<(), RpcError> {
        let config = self.config().await;
        let deny = |why: &str| Err(RpcError::new(error_codes::DENIED, format!("{}: {why}", route.display_name)));
        if desktop && !config.as_ref().is_none_or(|c| c.desktop.enabled) {
            return deny("desktop control is turned off; set [desktop] enabled = true to allow it");
        }
        match origin {
            Origin::Local => Ok(()),
            Origin::Mcp if desktop && !config.as_ref().is_some_and(|c| c.mcp.allow_computer_use) => {
                deny("desktop control is not offered to local MCP clients; set [mcp] allow_computer_use = true to allow it")
            }
            Origin::Mcp
                if desktop
                    && config
                        .as_ref()
                        .and_then(|c| c.mcp.computer_use_instance.as_deref())
                        .is_some_and(|id| id != route.instance_id || route.plugin_id != "computer-use") =>
            {
                Err(RpcError::new(error_codes::DENIED, "This desktop plugin is outside the allowed MCP computer-use instance.")
                    .with_data("reason", json!("TARGET_NOT_ALLOWED")))
            }
            Origin::Cloud if !published => deny("this instance is not shared with Port OS Cloud"),
            // Publication and the device client must both allow it
            // (architecture plan §8).
            Origin::Cloud if !config.as_ref().is_some_and(|c| c.device_client.enabled) => {
                deny("the Port OS device client is turned off; set [device_client] enabled = true to allow it")
            }
            Origin::Cloud if desktop && !config.as_ref().is_some_and(|c| c.desktop.remote_control) => {
                deny("remote computer control is turned off")
            }
            _ => Ok(()),
        }
    }

    /// Current attribute values, straight from the worker.
    pub async fn query_attributes(&self, target: &str) -> Result<(Route, Map<String, Value>), RpcError> {
        let route = self.resolve(target).await?;
        self.wake(&route.instance_id).await?;
        let worker = self.acquire(&route).await?;
        let attrs = worker.query_attributes(&route.native_id, Vec::new()).await;
        self.release(&route.instance_id).await;
        Ok((route, attrs?))
    }

    /// When the desktop got each last known attribute value of a route from
    /// its plugin (RFC 3339, by attribute name); empty for an unknown route.
    pub async fn attribute_read_times(&self, route: &Route) -> BTreeMap<String, String> {
        let records = self.records.read().await;
        records.get(&route.instance_id).and_then(|r| r.read_at.get(&route.native_id)).cloned().unwrap_or_default()
    }

    pub(super) fn lane(&self, route_id: &str) -> Arc<Mutex<()>> {
        let mut lanes = match self.lanes.lock() {
            Ok(l) => l,
            Err(p) => p.into_inner(),
        };
        lanes.entry(route_id.to_owned()).or_default().clone()
    }
}

#[cfg(test)]
mod snapshot_tests;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use portos_testkit::{InMemorySpawner, TestHome};

    use super::*;
    use crate::{FileSecrets, RuntimeDeps, SequentialIds};

    #[tokio::test]
    async fn wifedive_tasks_is_local_only_and_bypasses_the_command_lane() {
        let home = TestHome::new();
        home.install_mock_light(&std::env::current_exe().unwrap());
        home.add_mock_instance("lights", "");
        let deps = RuntimeDeps {
            spawner: Arc::new(InMemorySpawner::default()),
            secrets: Arc::new(FileSecrets::new(&home.home)),
            ids: Arc::new(SequentialIds::default()),
            media: None,
            load: Arc::new(portos_config::load_snapshot),
        };
        let runtime = Runtime::open(home.home.clone(), deps).unwrap();
        runtime.reconcile(None).await.unwrap();
        let route = runtime.resolve("kitchen").await.unwrap();
        let lane = runtime.lane(&route.local_route_id);
        let guard = lane.lock().await;
        // A stop does not wait for the command it stops.
        for name in ["stop-actions", "end-session"] {
            let message = MessageRef::parse(&format!("computer-use/{name}")).unwrap();
            let stop = runtime.dispatch("kitchen", message, json!({}), Origin::Local, None);
            let answer = tokio::time::timeout(Duration::from_secs(1), stop).await.expect("past the lane");
            assert_eq!(answer.unwrap_err().kind(), Some("UNSUPPORTED"), "the mock is no computer");
        }
        let read = |origin| runtime.dispatch("kitchen", MessageRef::parse("wifedive/get-tasks").unwrap(), json!({}), origin, None);
        for origin in [Origin::Mcp, Origin::Cloud] {
            let forget =
                runtime.dispatch("kitchen", MessageRef::parse("wifedive/forget-history").unwrap(), json!({"confirm":true}), origin, None);
            for request in [read(origin), forget] {
                let result = tokio::time::timeout(Duration::from_secs(1), request).await;
                let err = result.unwrap().unwrap_err();
                assert_eq!(err.kind(), Some("DENIED"));
                assert_eq!(err.data.unwrap()["reason"], "LOCAL_ONLY");
            }
        }
        let result = tokio::time::timeout(Duration::from_secs(1), read(Origin::Local)).await;
        drop(guard);
        runtime.shutdown().await;
        // The mock has no Wifedive interface. This error occurs past the command lane.
        assert_eq!(result.unwrap().unwrap_err().kind(), Some("UNSUPPORTED"));
    }
}
