//! Starting and stopping worker generations using their runtime configuration.

use portos_domain::protocol::RoutesEnumerateResult;
use portos_plugin_host::WorkerIo;

use super::{
    Arc, DesiredInstance, Duration, InstanceStartParams, InstanceStatus, Instant, Limits, Ordering, ReadTimes, Record, RpcError, Runtime,
    Worker, WorkerError, WorkerSpec, error_codes, json, now_rfc3339, off_thread, on_demand, read_now, valid_routes,
};

/// How to start `desired`'s worker, with `data_dir` its data directory.
fn worker_spec(desired: &DesiredInstance, data_dir: std::path::PathBuf) -> WorkerSpec {
    let manifest = &desired.plugin.manifest;
    WorkerSpec {
        instance_id: desired.id().to_owned(),
        plugin_id: manifest.plugin.id.clone(),
        program: desired.launch.program.clone(),
        args: desired.launch.args.clone(),
        env: desired.launch.env.clone(),
        data_dir,
        limits: Limits {
            max_outgoing_inflight: usize::try_from(manifest.execution.max_concurrent_requests.max(1)).unwrap_or(8),
            // A stop must reach the worker even when reads and input occupy
            // all ordinary slots. Stay within the manifest's concurrency cap.
            reserved_outgoing: usize::from(manifest.plugin.id == "computer-use"),
            cancel_method: Some(portos_domain::protocol::methods::REQUEST_CANCEL),
            ..Limits::default()
        },
        startup_timeout: Duration::from_millis(manifest.execution.startup_timeout_ms),
        shutdown_timeout: Duration::from_millis(manifest.execution.shutdown_timeout_ms),
        allowed_secrets: manifest.permissions.secrets.clone(),
    }
}

impl Runtime {
    /// Stops an instance's worker, if it runs, and starts a new generation
    /// from the applied configuration, as `instances restart` does. It also
    /// starts an instance that is stopped, `manual`, `degraded` or past its
    /// restart limit, but not a disabled one.
    pub async fn restart_instance(&self, id: &str) -> Result<(), RpcError> {
        let _serial = self.reconcile_lock.lock().await;
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(RpcError::new(error_codes::UNAVAILABLE, "the runtime is stopping"));
        }
        let desired = self.last_desired.read().await.as_ref().and_then(|d| d.instances.get(id).cloned());
        let Some(desired) = desired else {
            return Err(RpcError::new(error_codes::NOT_FOUND, format!("no instance {id:?} in the applied configuration")));
        };
        if !desired.spec.instance.enabled {
            let message = format!("instance {id} is disabled; enable it with `portos instances enable {id}`");
            return Err(RpcError::new(error_codes::CONFLICT, message).with_data("reason", json!("INSTANCE_DISABLED")));
        }
        self.stop_instance(id, false).await;
        self.start_instance(desired, true)
            .await
            .map_err(|e| RpcError::new(error_codes::UNAVAILABLE, format!("instance {id} did not start: {e}")))
    }

    pub(super) fn host_services(&self) -> portos_plugin_host::HostServices {
        let mut services = self.deps.host_services();
        services.events = Some(Arc::new(crate::cloud::RuntimeEvents(self.weak.clone())));
        services
    }

    /// Starts a new generation. `fresh` (a start from the configuration,
    /// not a restart after a crash) also resets the restart count.
    pub(super) async fn start_instance(&self, desired: DesiredInstance, fresh: bool) -> Result<(), String> {
        let started = self.start_generation(desired, fresh).await;
        self.publish_status_changes().await;
        started
    }

    pub(super) async fn start_generation(&self, desired: DesiredInstance, fresh: bool) -> Result<(), String> {
        let id = desired.id().to_owned();
        let generation = self.deps.ids.next("gen");
        self.mark_starting(&id, &generation, desired.clone(), fresh).await;
        let spec = worker_spec(&desired, self.home.instance_data_dir(&id));
        let spawned = match self.prepare_worker(&desired, spec.clone()).await {
            Ok(spawned) => spawned,
            Err(message) => {
                if let Some(record) = self.records.write().await.get_mut(&id).filter(|r| r.generation.as_deref() == Some(&generation)) {
                    record.status = InstanceStatus::Degraded;
                    record.last_error = Some(message.clone());
                }
                return Err(message);
            }
        };
        let start = self.start_params(&desired, &spec.data_dir);
        let on_crash = (spec.plugin_id == "wifedive").then(|| {
            let (home, instance) = (self.home.clone(), id.clone());
            move |status| -> portos_jsonrpc::BoxFuture<()> {
                Box::pin(async move { crate::call_history::record_crash(&home, &instance, status).await })
            }
        });
        let started = match spawned {
            Ok(io) => {
                Worker::attach_supervised(io, spec, generation.clone(), start, self.events_tx.clone(), self.host_services(), on_crash).await
            }
            Err(e) => Err(WorkerError::Spawn(e)),
        };
        self.finish_start(&id, &generation, started).await
    }

    async fn mark_starting(&self, id: &str, generation: &str, desired: DesiredInstance, fresh: bool) {
        let mut records = self.records.write().await;
        let restarts = if fresh { 0 } else { records.get(id).map_or(0, |r| r.restarts) };
        records.insert(
            id.to_owned(),
            Record {
                desired,
                status: InstanceStatus::Starting,
                generation: Some(generation.to_owned()),
                worker: None,
                routes: Vec::new(),
                read_at: ReadTimes::new(),
                last_error: None,
                exit_reason: None,
                restarts,
                started_at: None,
                unhealthy: false,
                last_used: Instant::now(),
                active: 0,
            },
        );
    }

    async fn prepare_worker(&self, desired: &DesiredInstance, spec: WorkerSpec) -> Result<Result<WorkerIo, std::io::Error>, String> {
        // Checking all bundled files and spawning a worker can block on disk or antivirus.
        let (plugin, home, spawner) = (desired.plugin.clone(), self.home.clone(), self.deps.spawner.clone());
        off_thread(move || {
            plugin.reverify(&portos_config::Trust::of_home(&home))?;
            std::fs::create_dir_all(&spec.data_dir)
                .map_err(|e| format!("cannot create data directory {}: {e}", spec.data_dir.display()))?;
            Ok(spawner.spawn(&spec))
        })
        .await
    }

    fn start_params(&self, desired: &DesiredInstance, data_dir: &std::path::Path) -> InstanceStartParams {
        InstanceStartParams {
            instance_id: desired.id().to_owned(),
            config_revision: desired.revision.clone(),
            data_directory: data_dir.display().to_string(),
            config: crate::sign_in::start_config(
                &desired.spec.instance.plugin,
                &desired.config,
                crate::sign_in::bundled_codex_home(&self.home, &desired.spec.instance),
            ),
        }
    }

    async fn finish_start(
        &self,
        id: &str,
        generation: &str,
        started: Result<(Worker, RoutesEnumerateResult), WorkerError>,
    ) -> Result<(), String> {
        let mut records = self.records.write().await;
        let Some(record) = records.get_mut(id).filter(|r| r.generation.as_deref() == Some(generation)) else {
            // Superseded while starting (stopped or replaced): discard.
            drop(records);
            if let Ok((worker, _)) = started {
                worker.stop().await;
            }
            return Err("superseded while starting".to_owned());
        };
        match started {
            Ok((worker, inventory)) => {
                record.routes = valid_routes(id, inventory.routes);
                record.read_at = read_now(&record.routes, &now_rfc3339());
                self.routes_changed();
                let worker = Arc::new(worker);
                record.worker = Some(worker.clone());
                record.status = InstanceStatus::Ready;
                record.started_at = Some(Instant::now());
                record.last_used = Instant::now();
                tracing::info!(instance = %id, %generation, routes = record.routes.len(), "instance ready");
                if on_demand(&record.desired) {
                    self.save_routes(id, &record.desired.revision, &record.routes);
                }
                // An exit delivered during the handshake found no installed worker. Replay it
                // outside the records lock. on_exit ignores a duplicate for this generation.
                let replay_exit = worker.exit_ready();
                drop(records);
                if replay_exit {
                    let events = self.events_tx.clone();
                    let (instance_id, generation_id) = (id.to_owned(), generation.to_owned());
                    tokio::spawn(async move {
                        let reason = worker.exit_reason().await;
                        let _ = events.send(super::WorkerEvent::Exited { instance_id, generation_id, reason }).await;
                    });
                }
                Ok(())
            }
            Err(e) => {
                let message = e.to_string();
                tracing::warn!(instance = %id, error = %message, "instance failed to start");
                record.status = InstanceStatus::Degraded;
                record.last_error = Some(message.clone());
                Err(message)
            }
        }
    }

    pub(super) async fn stop_instance(&self, id: &str, remove: bool) {
        self.stop_generation(id, remove).await;
        self.publish_status_changes().await;
    }

    pub(super) async fn stop_generation(&self, id: &str, remove: bool) {
        let worker = {
            let mut records = self.records.write().await;
            let Some(record) = records.get_mut(id) else { return };
            record.status = InstanceStatus::Stopping;
            record.worker.take()
        };
        if let Some(worker) = worker {
            self.stop_retiring_worker(worker).await;
        }
        let mut records = self.records.write().await;
        if remove {
            records.remove(id);
        } else if let Some(record) = records.get_mut(id) {
            record.status = InstanceStatus::Stopped;
            record.generation = None;
            record.routes.clear();
            record.restarts = 0;
        }
    }

    /// Stops every worker. Explicit shutdown wins over restart/backoff.
    pub async fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.linker.cancel().await;
        self.connection.stop().await;
        let _serial = self.reconcile_lock.lock().await;
        let ids: Vec<String> = self.records.read().await.keys().cloned().collect();
        let mut tasks = Vec::new();
        for id in ids {
            if let Some(rt) = self.weak.upgrade() {
                tasks.push(tokio::spawn(async move { rt.stop_instance(&id, false).await }));
            }
        }
        for t in tasks {
            let _ = t.await;
        }
    }
}
