//! Four pending reads must leave a worker slot for End call.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use portos_domain::protocol::{InstanceStartParams, RoutesEnumerateResult};
use portos_plugin_host::{Spawner, WorkerIo, WorkerSpec};
use portos_plugin_sdk::{Context, Plugin};
use portos_testkit::{MockLight, TestHome};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::{FileSecrets, RuntimeDeps, SequentialIds};

#[derive(Clone, Default)]
struct Stalled {
    count: Arc<AtomicUsize>,
    entered: Arc<Notify>,
    release: CancellationToken,
}

struct Calls(Stalled, MockLight);

impl Plugin for Calls {
    async fn start(&self, ctx: Context, params: InstanceStartParams) -> Result<(), RpcError> {
        self.1.start(ctx, params).await
    }

    async fn routes(&self) -> Result<RoutesEnumerateResult, RpcError> {
        let mut routes = self.1.routes().await?;
        for route in &mut routes.routes {
            route.interfaces = vec![portos_domain::InterfaceRef {
                name: MessageRef::parse("wifedive/get-tasks").unwrap().namespace,
                version: "1.0".into(),
                messages: None,
                configuration: None,
            }];
        }
        Ok(routes)
    }

    async fn dispatch(&self, params: DispatchParams) -> Result<DispatchResult, RpcError> {
        if params.message.header.name == "get-tasks" {
            self.0.count.fetch_add(1, Ordering::SeqCst);
            self.0.entered.notify_one();
            self.0.release.cancelled().await;
        } else {
            assert_eq!(params.message.header.name, "end-call");
        }
        Ok(DispatchResult { outcome: Outcome::Completed, response: None })
    }
}

impl Spawner for Stalled {
    fn spawn(&self, spec: &WorkerSpec) -> std::io::Result<WorkerIo> {
        assert_eq!(spec.limits.max_outgoing_inflight, 4);
        let plugin = Calls(self.clone(), MockLight::in_process());
        Ok(WorkerIo::in_memory(|r, w| portos_plugin_sdk::serve(plugin, "0.1.0", r, w)))
    }
}

#[tokio::test]
async fn end_call_succeeds_with_four_pending_snapshot_reads() {
    let home = TestHome::new();
    home.install_mock_light(&std::env::current_exe().unwrap());
    home.add_mock_instance("lights", "");
    let path = home.home.plugin_dir("mock-light", "0.1.0").join("plugin.toml");
    let manifest = std::fs::read_to_string(&path).unwrap().replace("[execution]", "[execution]\nmax_concurrent_requests = 4");
    std::fs::write(path, manifest).unwrap();
    let gate = Stalled::default();
    let deps = RuntimeDeps {
        spawner: Arc::new(gate.clone()),
        secrets: Arc::new(FileSecrets::new(&home.home)),
        ids: Arc::new(SequentialIds::default()),
        media: None,
        load: Arc::new(portos_config::load_snapshot),
    };
    let rt = Runtime::open(home.home.clone(), deps).unwrap();
    rt.reconcile(None).await.unwrap();
    let send = |name| rt.dispatch("kitchen", MessageRef::parse(name).unwrap(), json!({}), Origin::Local, None);
    let reads = futures_util::future::join_all((0..4).map(|_| send("wifedive/get-tasks")));
    let control = async {
        gate.entered.notified().await;
        let ended = send("wifedive/end-call").await;
        let entered = gate.count.load(Ordering::SeqCst);
        gate.release.cancel();
        (ended, entered)
    };
    let result = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(reads, control) }).await;
    gate.release.cancel();
    rt.shutdown().await;
    let (reads, (ended, entered)) = result.unwrap();
    assert_eq!(ended.unwrap().outcome, Outcome::Completed);
    assert_eq!(entered, 1);
    assert!(reads.iter().all(Result::is_ok));
    assert_eq!(gate.count.load(Ordering::SeqCst), 4);
}
