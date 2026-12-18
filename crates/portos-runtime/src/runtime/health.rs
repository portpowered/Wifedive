//! Health polling and backoff for failed workers.

use portos_plugin_host::WorkerExit;

use super::{
    Arc, Availability, HEALTHY_RESET, HealthResult, HealthStatus, InstanceStatus, MAX_RESTARTS, Ordering, RestartPolicy, Runtime, Worker,
    error_codes, restart_delay,
};

impl Runtime {
    /// Asks every running worker for its health (`instance/health`, plugin
    /// protocol) and shows the answer as the instance's status: a plugin
    /// that reports `degraded`, or a worker that does not answer within 5
    /// seconds, makes the instance `degraded` with the reason, and an `ok`
    /// makes it `ready` again. Commands still go to a degraded worker that
    /// is running; only its status changes. A plugin that does not
    /// implement the method is left alone.
    pub async fn check_health(&self) {
        let workers: Vec<(String, String, Arc<Worker>)> = {
            let records = self.records.read().await;
            records
                .iter()
                .filter(|(_, r)| r.status == InstanceStatus::Ready || (r.status == InstanceStatus::Degraded && r.unhealthy))
                .filter_map(|(id, r)| Some((id.clone(), r.generation.clone()?, r.worker.clone().filter(|w| w.is_alive())?)))
                .collect()
        };
        let mut checks = tokio::task::JoinSet::new();
        for (id, generation, worker) in workers {
            checks.spawn(async move { (id, generation, worker.health().await) });
        }
        while let Some(Ok((id, generation, result))) = checks.join_next().await {
            let mut records = self.records.write().await;
            let Some(r) = records.get_mut(&id).filter(|r| r.generation.as_deref() == Some(&generation) && r.worker.is_some()) else {
                continue;
            };
            if !(r.status == InstanceStatus::Ready || (r.status == InstanceStatus::Degraded && r.unhealthy)) {
                continue;
            }
            let problem = match result {
                Ok(HealthResult { status: HealthStatus::Ok, .. }) => None,
                Ok(HealthResult { status: HealthStatus::Degraded, detail }) => {
                    Some(format!("the plugin reports a problem: {}", detail.as_deref().map_or("no detail given", str::trim)))
                }
                Err(e) if e.code == error_codes::TIMEOUT => Some("the worker did not answer a health check within 5 seconds".to_owned()),
                Err(_) => continue,
            };
            match problem {
                Some(problem) => {
                    if r.last_error.as_deref() != Some(&problem) {
                        tracing::warn!(instance = %id, %problem, "instance is degraded");
                    }
                    r.status = InstanceStatus::Degraded;
                    r.unhealthy = true;
                    r.last_error = Some(problem);
                }
                None if r.unhealthy => {
                    tracing::info!(instance = %id, "instance is healthy again");
                    r.status = InstanceStatus::Ready;
                    r.unhealthy = false;
                    r.last_error = None;
                }
                None => {}
            }
        }
    }

    pub(super) async fn on_exit(&self, id: &str, generation: &str, reason: Option<WorkerExit>) {
        let delay = {
            let mut records = self.records.write().await;
            let Some(r) = records.get_mut(id) else { return };
            let unexpected = r.generation.as_deref() == Some(generation)
                && r.worker.is_some()
                && !matches!(r.status, InstanceStatus::Stopping | InstanceStatus::Stopped);
            if !unexpected {
                return;
            }
            r.worker = None;
            r.status = InstanceStatus::Degraded;
            r.unhealthy = false;
            r.exit_reason = reason;
            r.last_error = Some(reason.map_or_else(|| "worker exited unexpectedly".to_owned(), |why| why.rpc_error().message));
            for route in &mut r.routes {
                route.availability = Availability::Unavailable;
            }
            if r.desired.spec.lifecycle.restart != RestartPolicy::OnFailure || self.shutting_down.load(Ordering::SeqCst) {
                return;
            }
            if r.started_at.is_some_and(|t| t.elapsed() > HEALTHY_RESET) {
                r.restarts = 0;
            }
            if r.restarts >= MAX_RESTARTS {
                let message = format!(
                    "the worker exited {MAX_RESTARTS} times in a row, each within a minute of starting; it is not restarted again until the configuration is applied"
                );
                tracing::error!(instance = %id, "{message}");
                r.last_error = Some(message);
                return;
            }
            r.restarts += 1;
            r.status = InstanceStatus::Backoff;
            let [a, b, ..] = *uuid::Uuid::new_v4().as_bytes();
            restart_delay(r.restarts, u16::from_le_bytes([a, b]))
        };
        tracing::warn!(instance = %id, ?delay, "worker exited; restarting after backoff");
        let weak = self.weak.clone();
        let (id, generation) = (id.to_owned(), generation.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if let Some(rt) = weak.upgrade() {
                rt.restart_after_backoff(&id, &generation).await;
            }
        });
    }

    pub(super) async fn restart_after_backoff(&self, id: &str, generation: &str) {
        let _serial = self.reconcile_lock.lock().await;
        if self.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        let desired = {
            let records = self.records.read().await;
            match records.get(id) {
                Some(r) if r.generation.as_deref() == Some(generation) && r.status == InstanceStatus::Backoff => r.desired.clone(),
                _ => return,
            }
        };
        let _ = self.start_instance(desired, false).await;
    }
}
