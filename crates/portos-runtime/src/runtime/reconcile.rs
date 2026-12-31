//! Loading and applying the desired configuration, with last-known-good recovery.

use super::{
    Action, BTreeMap, BTreeSet, ConfigIssues, DesiredInstance, DesiredState, InstanceStatus, ObservedInstance, Ordering, Plan,
    PortosConfig, ReconcileReport, Record, RpcError, Runtime, SharedAttributes, StepResult, Value, error_codes, json, local_route_id,
    off_thread, on_demand, plan, revisions,
};

impl Runtime {
    /// Validates the current configuration without changing anything.
    pub async fn validate(&self) -> Result<DesiredState, ConfigIssues> {
        let (load, home) = (self.deps.load.clone(), self.home.clone());
        off_thread(move || load(&home)).await
    }

    /// Computes what a reconcile would do, without applying it.
    pub async fn plan(&self) -> Result<Plan, ConfigIssues> {
        let desired = self.validate().await?;
        Ok(plan(&desired, &self.observed().await, None))
    }

    /// The configuration this runtime applied last (`config/get`):
    /// `portos.toml` as `config` and each instance file as it was read,
    /// with its file and revision. Both are `null` and `[]` before any was
    /// applied; `lastKnownGood` says it is the copy from
    /// [`reconcile_last_known_good`](Self::reconcile_last_known_good).
    pub async fn applied_config(&self) -> Value {
        let desired = self.last_desired.read().await;
        let instances: Vec<Value> = desired
            .iter()
            .flat_map(|d| d.instances.values())
            .map(|i| {
                let mut v = json!(i.spec);
                v["file"] = json!(i.file.display().to_string());
                v["revision"] = json!(i.revision);
                v
            })
            .collect();
        json!({
            "config": desired.as_ref().map(|d| &d.config),
            "instances": instances,
            "lastKnownGood": self.running_last_known_good(),
        })
    }

    /// The last successfully loaded `portos.toml`.
    pub async fn config(&self) -> Option<PortosConfig> {
        self.last_desired.read().await.as_ref().map(|d| d.config.clone())
    }

    /// `[device_client]` as this runtime applies it: from the accepted
    /// configuration, so a bad edit to `portos.toml` changes nothing, or
    /// read from the file when none was accepted yet (a one-shot `cloud
    /// link` or `unlink`).
    pub async fn device_client(&self) -> Result<portos_config::model::DeviceClientSection, RpcError> {
        if let Some(config) = self.config().await {
            return Ok(config.device_client);
        }
        portos_config::load_config(&self.home)
            .map(|c| c.device_client)
            .map_err(|e| RpcError::new(error_codes::INVALID_CONFIG, format!("portos.toml: {e}")))
    }

    /// Loads configuration and converges running instances onto it.
    /// Serialized: concurrent calls run one after another. Invalid snapshots
    /// keep the last accepted state, except for revoking MCP desktop access.
    ///
    /// `only` limits which instances may be started (one-shot runs).
    pub async fn reconcile(&self, only: Option<&BTreeSet<String>>) -> Result<ReconcileReport, ConfigIssues> {
        let serial = self.reconcile_lock.lock().await;
        let (load, home, keep) = (self.deps.load.clone(), self.home.clone(), only.is_none());
        let desired = off_thread(move || {
            let desired = load(&home)?;
            if keep {
                match portos_config::save_last_known_good(&home, &desired) {
                    Ok(true) => {}
                    Ok(false) => tracing::debug!("the configuration changed while it was applied; the last known good copy is kept"),
                    Err(e) => tracing::warn!(error = %e, "cannot keep a copy of the accepted configuration"),
                }
            }
            Ok(desired)
        })
        .await;
        let desired = match desired {
            Ok(d) => d,
            Err(issues) => {
                // A broken neighboring instance cannot keep the desktop open
                // after the user turns access off. Accept only a revocation
                // from a valid portos.toml. A grant still needs a valid snapshot.
                let home = self.home.clone();
                if off_thread(move || portos_config::load_config(&home).is_ok_and(|c| !c.mcp.allow_computer_use)).await
                    && let Some(active) = self.last_desired.write().await.as_mut()
                {
                    active.config.mcp.allow_computer_use = false;
                }
                return Err(issues);
            }
        };
        self.known_good.store(false, Ordering::SeqCst);
        let revisions = revisions(&desired);
        let report = self.apply(desired, only).await;
        if only.is_none() {
            self.save_last_apply(revisions, &report);
        }
        // `[device_client]` may have changed. Outside the lock: stopping the
        // connection waits for its remote commands, which may need it.
        drop(serial);
        self.sync_cloud_connection().await;
        Ok(report)
    }

    /// Starts from the last configuration accepted on this home
    /// (`state/last-known-good/`), for a daemon or app-server whose
    /// configuration is invalid when it starts. Nothing is shared from it:
    /// the device client, every instance's `[cloud] publish`, remote
    /// desktop control and desktop control for MCP clients are off, so a
    /// permission the bad edit may have been taking away is never given
    /// back. `None` when the home has no copy.
    pub async fn reconcile_last_known_good(&self) -> Option<Result<ReconcileReport, ConfigIssues>> {
        let serial = self.reconcile_lock.lock().await;
        let home = self.home.clone();
        let mut desired = match off_thread(move || portos_config::load_last_known_good(&home)).await? {
            Ok(desired) => desired,
            Err(issues) => return Some(Err(issues)),
        };
        desired.config.device_client.enabled = false;
        desired.config.desktop.remote_control = false;
        desired.config.mcp.allow_computer_use = false;
        for inst in desired.instances.values_mut() {
            inst.spec.cloud.publish = false;
        }
        self.known_good.store(true, Ordering::SeqCst);
        let revisions = revisions(&desired);
        let report = self.apply(desired, None).await;
        self.save_last_apply(revisions, &report);
        drop(serial);
        Some(Ok(report))
    }

    /// Whether the runtime runs the last known good configuration.
    #[must_use]
    pub fn running_last_known_good(&self) -> bool {
        self.known_good.load(Ordering::SeqCst)
    }

    /// Converges running instances onto `desired`. The caller holds the
    /// reconcile lock.
    pub(super) async fn apply(&self, desired: DesiredState, only: Option<&BTreeSet<String>>) -> ReconcileReport {
        let the_plan = plan(&desired, &self.observed().await, only);
        // Stops first, one at a time; then the starts, replacements and
        // keeps, each of a different instance, all at once: a plugin that
        // looks for devices as it starts (AirPlay, Cast, IPP, Roku, Sonos)
        // takes 3 to 4 seconds, and one after another they held the daemon's
        // start, and the tray's, for some 20 seconds.
        let (stops, others): (Vec<Action>, Vec<Action>) = the_plan.actions.into_iter().partition(|a| matches!(a, Action::Stop { .. }));
        let mut results = Vec::new();
        for action in stops {
            results.push(self.step(&desired, action).await);
        }
        results.extend(futures_util::future::join_all(others.into_iter().map(|action| self.step(&desired, action))).await);
        // An `on-demand` instance that is not running is listed from its
        // route cache, or, with none for this revision, started once to
        // learn its routes and stopped again when idle.
        let observed = self.observed().await;
        for (id, inst) in desired.instances.iter().filter(|(_, i)| on_demand(i)) {
            if observed.get(id).is_some_and(|o| o.running) {
                continue;
            }
            if let Some(routes) = self.cached_routes(id, &inst.revision) {
                self.records.write().await.insert(id.clone(), Record::idle(inst.clone(), routes));
            } else if only.is_none_or(|set| set.contains(id)) {
                let outcome = self.start_instance(inst.clone(), true).await;
                results.push(StepResult { action: Action::Start { instance: id.clone() }, ok: outcome.is_ok(), error: outcome.err() });
            }
        }
        // Forget stopped instances whose configuration was removed, and idle
        // ones that are no longer `on-demand` as they were.
        self.records.write().await.retain(|id, r| {
            r.worker.is_some()
                || desired
                    .instances
                    .get(id)
                    .is_some_and(|d| r.status != InstanceStatus::Idle || (on_demand(d) && d.revision == r.desired.revision))
        });
        *self.last_desired.write().await = Some(desired);
        ReconcileReport { results }
    }

    /// One action of a reconcile.
    pub(super) async fn step(&self, desired: &DesiredState, action: Action) -> StepResult {
        let outcome = match &action {
            Action::Start { instance } => self.start_instance(desired.instances[instance].clone(), true).await,
            Action::Replace { instance } => {
                self.stop_instance(instance, false).await;
                self.start_instance(desired.instances[instance].clone(), true).await
            }
            Action::Stop { instance, .. } => {
                let removed = !desired.instances.contains_key(instance);
                self.stop_instance(instance, removed).await;
                // A removed instance's media goes with it.
                if removed && let Some(media) = &self.deps.media {
                    media.forget_instance(instance);
                }
                if removed {
                    let _ = std::fs::remove_file(self.route_cache(instance));
                }
                Ok(())
            }
            Action::Keep { instance } => {
                self.keep(&desired.instances[instance]).await;
                Ok(())
            }
        };
        StepResult { action, ok: outcome.is_ok(), error: outcome.err() }
    }

    pub(super) async fn observed(&self) -> BTreeMap<String, ObservedInstance> {
        self.records
            .read()
            .await
            .iter()
            .map(|(id, r)| {
                let running =
                    r.worker.is_some() || matches!(r.status, InstanceStatus::Starting | InstanceStatus::Backoff | InstanceStatus::Ready);
                (id.clone(), ObservedInstance { revision: r.desired.revision.clone(), running })
            })
            .collect()
    }

    /// Takes the settings a running instance's revision does not cover
    /// (`[cloud]`), so a change to them applies to the next command without
    /// replacing the worker. A newly shared instance's current attributes go
    /// to the cloud connection at once.
    pub(super) async fn keep(&self, desired: &DesiredInstance) {
        let id = desired.id();
        let mut records = self.records.write().await;
        let Some(r) = records.get_mut(id) else { return };
        let newly_shared = desired.spec.cloud.publish && !r.desired.spec.cloud.publish;
        if desired.spec.cloud.publish != r.desired.spec.cloud.publish {
            self.routes_changed();
        }
        r.desired = desired.clone();
        if newly_shared && r.worker.as_ref().is_some_and(|w| w.is_alive()) {
            for wr in r.routes.iter().filter(|wr| !wr.attributes.is_empty()) {
                let _ = self.shared_tx.send(SharedAttributes {
                    route: local_route_id(&self.installation_id, id, &wr.native_id),
                    interfaces: wr.interfaces.iter().map(|i| i.name.clone()).collect(),
                    attributes: wr.attributes.clone(),
                    sampled_at: r.read_at.get(&wr.native_id).cloned().unwrap_or_default(),
                });
            }
        }
    }

    pub(super) fn last_apply_path(&self) -> std::path::PathBuf {
        self.home.state_dir().join("last-apply.json")
    }

    /// Keeps what the last full apply did, step by step, with the revision
    /// each instance was applied at, so it outlives a restart (architecture
    /// plan §5, step 4).
    pub(super) fn save_last_apply(&self, revisions: BTreeMap<String, String>, report: &ReconcileReport) {
        use std::time::SystemTime;
        let body = json!({
            "finishedAt": portos_computer_use::encode::rfc3339(SystemTime::now()),
            "lastKnownGood": self.running_last_known_good(),
            "revisions": revisions,
            "results": report.results,
        });
        if let Err(e) = portos_config::atomic_write(&self.last_apply_path(), body.to_string().as_bytes()) {
            tracing::warn!(error = %e, "cannot save the result of the last apply");
        }
        self.emit(json!({
            "type": "apply",
            "changes": report.results.iter().filter(|r| !matches!(r.action, Action::Keep { .. })).count(),
            "failed": report.results.iter().filter(|r| !r.ok).count(),
            "lastKnownGood": self.running_last_known_good(),
        }));
    }

    /// The last full apply on this home, from any run of the runtime:
    /// when it finished and the steps that failed. `None` before the first.
    #[must_use]
    pub fn last_apply(&self) -> Option<Value> {
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(self.last_apply_path()).ok()?).ok()?;
        let failed: Vec<Value> = saved["results"].as_array()?.iter().filter(|r| r["ok"] == false).cloned().collect();
        let steps = saved["results"].as_array().map_or(0, |r| r.iter().filter(|s| s["action"] != "keep").count());
        Some(json!({
            "finishedAt": saved["finishedAt"],
            "lastKnownGood": saved["lastKnownGood"],
            "changes": steps,
            "failed": failed,
        }))
    }
}
