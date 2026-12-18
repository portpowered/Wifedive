//! Local event subscriptions and worker inventory and attribute notifications.

use portos_domain::protocol::RequestProgress;

use super::{
    Availability, BTreeMap, InstanceStatus, RpcError, Runtime, SharedAttributes, Value, WorkerEvent, broadcast, error_codes, json,
    local_route_id, lock_seq, now_rfc3339, on_demand, read_now, valid_routes,
};

impl Runtime {
    /// Attribute changes of shared routes from now on. A receiver that lags
    /// behind should take a fresh [`shared_snapshot`](Self::shared_snapshot).
    #[must_use]
    pub fn subscribe_events(&self) -> (broadcast::Receiver<Value>, u64) {
        let seq = lock_seq(&self.local_events);
        (self.local_tx.subscribe(), *seq)
    }

    /// Sends a local event with the next sequence number. No subscriber is
    /// not an error.
    pub(super) fn emit(&self, mut event: Value) {
        let mut seq = lock_seq(&self.local_events);
        *seq += 1;
        event["seq"] = json!(*seq);
        let _ = self.local_tx.send(event);
    }

    /// Sends an `instance` event for every instance whose status or last
    /// error changed since the last call, and `removed` for one that is no
    /// longer configured. Called after each start and stop, each worker
    /// event and each health tick, so no change goes unreported for longer
    /// than one tick.
    pub(super) async fn publish_status_changes(&self) {
        let mut reported = self.reported.lock().await;
        let now: BTreeMap<String, (InstanceStatus, Option<String>)> =
            self.records.read().await.iter().map(|(id, r)| (id.clone(), (r.status, r.last_error.clone()))).collect();
        for (id, (status, error)) in &now {
            if reported.get(id) != Some(&(*status, error.clone())) {
                let mut event = json!({"type": "instance", "instance": id, "status": status});
                if let Some(e) = error {
                    event["lastError"] = json!(e);
                }
                self.emit(event);
            }
        }
        for id in reported.keys().filter(|id| !now.contains_key(*id)) {
            self.emit(json!({"type": "instance", "instance": id, "status": "removed"}));
        }
        *reported = now;
    }

    pub fn subscribe_shared(&self) -> broadcast::Receiver<SharedAttributes> {
        self.shared_tx.subscribe()
    }

    /// Changes whenever routes or their sharing may have changed: a worker
    /// started or re-enumerated, or an instance's `[cloud] publish` changed.
    pub fn subscribe_routes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.routes_rev.subscribe()
    }

    pub(super) fn routes_changed(&self) {
        self.routes_rev.send_modify(|r| *r += 1);
    }

    /// The last known attributes of every available route of every shared
    /// instance.
    pub async fn shared_snapshot(&self) -> Vec<SharedAttributes> {
        let records = self.records.read().await;
        let mut out = Vec::new();
        for (id, r) in records.iter().filter(|(_, r)| r.desired.spec.cloud.publish && r.worker.as_ref().is_some_and(|w| w.is_alive())) {
            for wr in r.routes.iter().filter(|wr| wr.availability != Availability::Unavailable && !wr.attributes.is_empty()) {
                out.push(SharedAttributes {
                    route: local_route_id(&self.installation_id, id, &wr.native_id),
                    interfaces: wr.interfaces.iter().map(|i| i.name.clone()).collect(),
                    attributes: wr.attributes.clone(),
                    sampled_at: r.read_at.get(&wr.native_id).cloned().unwrap_or_default(),
                });
            }
        }
        out
    }

    /// Queues an important event of one route for Port OS Cloud
    /// (`message/publish`). It is accepted only for a route of a shared
    /// instance, and only while this runtime holds the cloud connection;
    /// once this returns, the event is stored and survives a restart.
    pub async fn publish_event(&self, instance_id: &str, native_id: &str, name: String, body: Value) -> Result<(), RpcError> {
        let route = {
            let records = self.records.read().await;
            let r = records.get(instance_id).ok_or_else(|| RpcError::new(error_codes::NOT_FOUND, "instance not running"))?;
            if !r.desired.spec.cloud.publish {
                return Err(RpcError::new(
                    error_codes::DENIED,
                    format!("instance {instance_id} is not shared with Port OS Cloud; the event was not kept"),
                )
                .with_data("reason", json!("NOT_SHARED")));
            }
            if !r.routes.iter().any(|wr| wr.native_id == native_id) {
                return Err(RpcError::new(error_codes::NOT_FOUND, format!("instance {instance_id} has no route {native_id:?}")));
            }
            local_route_id(&self.installation_id, instance_id, native_id)
        };
        self.connection.publish(portos_cloud::Event::Important { route, name, body }).await
    }

    pub(super) async fn on_event(&self, event: WorkerEvent) {
        match event {
            WorkerEvent::AttributesChanged { instance_id, generation_id, change } => {
                let mut records = self.records.write().await;
                if let Some(r) = records.get_mut(&instance_id).filter(|r| r.generation.as_deref() == Some(&generation_id))
                    && let Some(route) = r.routes.iter_mut().find(|rt| rt.native_id == change.native_id)
                {
                    let now = now_rfc3339();
                    let read: BTreeMap<String, String> = change.attributes.keys().map(|k| (k.clone(), now.clone())).collect();
                    if !change.attributes.is_empty() {
                        self.emit(json!({
                            "type": "attributes",
                            "instance": instance_id,
                            "route": local_route_id(&self.installation_id, &instance_id, &route.native_id),
                            "attributes": change.attributes,
                        }));
                    }
                    if r.desired.spec.cloud.publish && !change.attributes.is_empty() {
                        // No receiver (no cloud connection) is not an error.
                        let _ = self.shared_tx.send(SharedAttributes {
                            route: local_route_id(&self.installation_id, &instance_id, &route.native_id),
                            interfaces: route.interfaces.iter().map(|i| i.name.clone()).collect(),
                            attributes: change.attributes.clone(),
                            sampled_at: read.clone(),
                        });
                    }
                    r.read_at.entry(route.native_id.clone()).or_default().extend(read);
                    route.attributes.extend(change.attributes);
                }
            }
            WorkerEvent::RoutesChanged { instance_id, generation_id, .. } => self.refresh_routes(&instance_id, &generation_id).await,
            WorkerEvent::Progress { instance_id, generation_id, progress } => {
                self.report_progress(&instance_id, &generation_id, progress).await;
            }
            WorkerEvent::Exited { instance_id, generation_id, reason } => self.on_exit(&instance_id, &generation_id, reason).await,
        }
    }

    async fn report_progress(&self, instance_id: &str, generation_id: &str, progress: RequestProgress) {
        let current = self.records.read().await.get(instance_id).is_some_and(|r| r.generation.as_deref() == Some(generation_id));
        if current {
            if let Some(dispatch_id) = &progress.dispatch_id {
                let mut latest = json!({});
                if let Some(m) = &progress.message {
                    latest["message"] = json!(m);
                }
                if let Some(f) = progress.fraction {
                    latest["fraction"] = json!(f);
                }
                self.update_command(dispatch_id, |c| {
                    if c.instance == instance_id && c.state == "running" {
                        c.progress = Some(latest);
                    }
                });
            }
            let mut event = json!({"type": "progress", "instance": instance_id, "request": progress.id});
            for (key, value) in [
                ("dispatchId", progress.dispatch_id.map(Value::from)),
                ("message", progress.message.map(Value::from)),
                ("fraction", progress.fraction.map(Value::from)),
            ] {
                if let Some(value) = value {
                    event[key] = value;
                }
            }
            self.emit(event);
        }
    }

    async fn refresh_routes(&self, instance_id: &str, generation_id: &str) {
        let worker = {
            let records = self.records.read().await;
            records.get(instance_id).filter(|r| r.generation.as_deref() == Some(generation_id)).and_then(|r| r.worker.clone())
        };
        if let Some(worker) = worker {
            match worker.enumerate_routes().await {
                Ok(inv) => {
                    let mut records = self.records.write().await;
                    if let Some(r) = records.get_mut(instance_id).filter(|r| r.generation.as_deref() == Some(generation_id)) {
                        r.routes = valid_routes(instance_id, inv.routes);
                        r.read_at = read_now(&r.routes, &now_rfc3339());
                        self.routes_changed();
                        if on_demand(&r.desired) {
                            self.save_routes(instance_id, &r.desired.revision, &r.routes);
                        }
                        self.emit(json!({"type": "routes", "instance": instance_id}));
                    }
                }
                Err(e) => tracing::warn!(instance = %instance_id, error = %e, "re-enumeration failed"),
            }
        }
    }
}
