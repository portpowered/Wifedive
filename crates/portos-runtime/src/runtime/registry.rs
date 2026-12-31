//! Instance inventory, route lookup, and on-demand worker leases.

use super::{
    Arc, Availability, BTreeMap, Duration, InstanceInfo, InstanceStatus, Instant, LifecycleMode, Ordering, Record, Route, RpcError,
    Runtime, Value, Worker, WorkerRoute, error_codes, idle_timeout, info, json, local_route_id, mac_addresses, on_demand, valid_routes,
};

impl Runtime {
    /// Configured and running instances.
    pub async fn instances(&self) -> Vec<InstanceInfo> {
        let records = self.records.read().await;
        let desired = self.last_desired.read().await;
        let mut out: BTreeMap<String, InstanceInfo> = BTreeMap::new();
        if let Some(d) = desired.as_ref() {
            for (id, inst) in &d.instances {
                let status = if !inst.spec.instance.enabled {
                    InstanceStatus::Disabled
                } else if inst.spec.lifecycle.mode == LifecycleMode::Manual {
                    InstanceStatus::Manual
                } else {
                    InstanceStatus::Stopped
                };
                out.insert(id.clone(), info(inst, status, None, 0, None));
            }
        }
        for (id, r) in records.iter() {
            let mut i = info(&r.desired, r.status, r.generation.clone(), r.routes.len(), r.last_error.clone());
            i.plugin_description = r.worker.as_ref().and_then(|w| w.description().cloned());
            out.insert(id.clone(), i);
        }
        out.into_values().collect()
    }

    /// All routes of running instances, as the local registry exposes them.
    pub async fn routes(&self) -> Vec<Route> {
        let records = self.records.read().await;
        let mut out = Vec::new();
        for (id, r) in records.iter() {
            let alive = r.worker.as_ref().is_some_and(|w| w.is_alive());
            for wr in &r.routes {
                out.push(Route {
                    local_route_id: local_route_id(&self.installation_id, id, &wr.native_id),
                    instance_id: id.clone(),
                    plugin_id: r.desired.spec.instance.plugin.clone(),
                    native_id: wr.native_id.clone(),
                    display_name: wr.display_name.clone(),
                    interfaces: wr.interfaces.clone(),
                    availability: if alive || r.status == InstanceStatus::Idle { wr.availability } else { Availability::Unavailable },
                    attributes: wr.attributes.clone(),
                    ontological_types: wr.ontological_types.clone(),
                    manufacturer: wr.manufacturer.clone(),
                    model: wr.model.clone(),
                    mac_addresses: mac_addresses(&wr.mac_addresses),
                });
            }
        }
        out
    }

    /// The routes of shared instances (`[cloud] publish`) whose worker
    /// runs: what Port OS Cloud is told this computer has.
    pub async fn shared_routes(&self) -> Vec<Route> {
        let shared: std::collections::HashSet<String> = {
            let records = self.records.read().await;
            records
                .iter()
                .filter(|(_, r)| r.desired.spec.cloud.publish && r.worker.as_ref().is_some_and(|w| w.is_alive()))
                .map(|(id, _)| id.clone())
                .collect()
        };
        self.routes().await.into_iter().filter(|r| shared.contains(&r.instance_id)).collect()
    }

    /// Resolves a target by local route ID, `instance/native` ID, native ID
    /// or exact (case-insensitive) display name. Ambiguity is an error.
    pub async fn resolve(&self, target: &str) -> Result<Route, RpcError> {
        let routes = self.routes().await;
        let matchers: [&dyn Fn(&Route) -> bool; 4] = [
            &|r| r.local_route_id == target,
            &|r| format!("{}/{}", r.instance_id, r.native_id) == target,
            &|r| r.native_id == target,
            &|r| r.display_name.eq_ignore_ascii_case(target),
        ];
        for m in matchers {
            let hits: Vec<&Route> = routes.iter().filter(|r| m(r)).collect();
            match hits.len() {
                0 => {}
                1 => return Ok(hits[0].clone()),
                _ => {
                    let ids: Vec<&str> = hits.iter().map(|r| r.local_route_id.as_str()).collect();
                    return Err(RpcError::new(error_codes::CONFLICT, format!("{target:?} matches {} routes; use a route ID", hits.len()))
                        .with_data("candidates", json!(ids)));
                }
            }
        }
        Err(RpcError::new(error_codes::NOT_FOUND, format!("no device or route matches {target:?}")))
    }

    /// Whether the route's plugin controls the desktop, and whether its
    /// instance is shared, for policy.
    pub(super) async fn policy_flags(&self, route: &Route) -> Result<(bool, bool), RpcError> {
        let records = self.records.read().await;
        let r = records.get(&route.instance_id).ok_or_else(|| RpcError::new(error_codes::NOT_FOUND, "instance not running"))?;
        Ok((r.desired.plugin.manifest.permissions.desktop, r.desired.spec.cloud.publish))
    }

    /// The route's running worker, counted as in use until
    /// [`release`](Self::release), so an idle stop never cuts a command off.
    pub(super) async fn acquire(&self, route: &Route) -> Result<Arc<Worker>, RpcError> {
        let mut records = self.records.write().await;
        let r = records.get_mut(&route.instance_id).ok_or_else(|| RpcError::new(error_codes::NOT_FOUND, "instance not running"))?;
        let worker = r.worker.clone();
        if let Some(worker) = worker.as_ref().filter(|w| w.is_alive()) {
            r.active += 1;
            r.last_used = Instant::now();
            return Ok(worker.clone());
        }
        let (reason, status) = (r.exit_reason, r.status);
        drop(records);
        let reason = if let Some(worker) = worker { worker.exit_reason().await } else { reason };
        Err(reason.map_or_else(
            || RpcError::new(error_codes::UNAVAILABLE, format!("instance {} is {status:?}", route.instance_id)),
            portos_plugin_host::WorkerExit::rpc_error,
        ))
    }

    pub(super) async fn release(&self, instance_id: &str) {
        if let Some(r) = self.records.write().await.get_mut(instance_id) {
            r.active = r.active.saturating_sub(1);
            r.last_used = Instant::now();
        }
    }

    /// Starts an idle `on-demand` instance for a command.
    pub(super) async fn wake(&self, instance_id: &str) -> Result<(), RpcError> {
        let idle = |records: &BTreeMap<String, Record>| {
            records.get(instance_id).filter(|r| r.status == InstanceStatus::Idle).map(|r| r.desired.clone())
        };
        if idle(&*self.records.read().await).is_none() {
            return Ok(());
        }
        let _serial = self.reconcile_lock.lock().await;
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(RpcError::new(error_codes::UNAVAILABLE, "Port OS is shutting down"));
        }
        // Another command may have started it while this one waited.
        let Some(desired) = idle(&*self.records.read().await) else { return Ok(()) };
        tracing::info!(instance = %instance_id, "starting on-demand instance for a command");
        self.start_instance(desired, true)
            .await
            .map_err(|e| RpcError::new(error_codes::UNAVAILABLE, format!("instance {instance_id} could not start: {e}")))
    }

    /// Stops `on-demand` instances that have had no command for their idle
    /// time (`lifecycle.idle_timeout_seconds`, or [`super::IDLE_TIMEOUT`]), or for
    /// `older_than` when given; their routes stay listed from the cache.
    /// Called every health interval.
    pub async fn stop_idle(&self, older_than: Option<Duration>) {
        let _serial = self.reconcile_lock.lock().await;
        let stopping: Vec<(String, Arc<Worker>)> = {
            let mut records = self.records.write().await;
            records
                .iter_mut()
                .filter(|(_, r)| {
                    on_demand(&r.desired)
                        && r.active == 0
                        && r.last_used.elapsed() >= older_than.unwrap_or_else(|| idle_timeout(&r.desired))
                        && matches!(r.status, InstanceStatus::Ready | InstanceStatus::Degraded)
                })
                .filter_map(|(id, r)| {
                    let worker = r.worker.take()?;
                    r.status = InstanceStatus::Stopping;
                    Some((id.clone(), worker))
                })
                .collect()
        };
        for (id, worker) in stopping {
            tracing::info!(instance = %id, "stopping idle on-demand instance");
            self.stop_retiring_worker(worker).await;
            let mut records = self.records.write().await;
            if let Some(r) = records.get_mut(&id).filter(|r| r.status == InstanceStatus::Stopping) {
                r.status = InstanceStatus::Idle;
                r.generation = None;
                r.restarts = 0;
                r.unhealthy = false;
                r.last_error = None;
                self.save_routes(&id, &r.desired.revision, &r.routes);
            }
        }
    }

    pub(super) fn route_cache(&self, instance_id: &str) -> std::path::PathBuf {
        self.home.state_dir().join("routes").join(format!("{instance_id}.json"))
    }

    /// Keeps an `on-demand` instance's routes for while it is not running.
    /// A failure only costs a start to learn them again.
    pub(super) fn save_routes(&self, instance_id: &str, revision: &str, routes: &[WorkerRoute]) {
        let path = self.route_cache(instance_id);
        let body = json!({ "revision": revision, "routes": routes }).to_string();
        let saved =
            path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| portos_config::atomic_write(&path, body.as_bytes()));
        if let Err(e) = saved {
            tracing::warn!(instance = %instance_id, error = %e, "cannot save the route cache");
        }
    }

    pub(super) fn cached_routes(&self, instance_id: &str, revision: &str) -> Option<Vec<WorkerRoute>> {
        let text = std::fs::read_to_string(self.route_cache(instance_id)).ok()?;
        let mut cache: Value = serde_json::from_str(&text).ok()?;
        if cache["revision"] != revision {
            return None;
        }
        serde_json::from_value(cache["routes"].take()).ok().map(|routes| valid_routes(instance_id, routes))
    }
}
