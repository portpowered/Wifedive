use super::*;

struct StartTogether(Arc<tokio::sync::Barrier>);

struct StartingLight {
    barrier: Arc<tokio::sync::Barrier>,
    light: portos_testkit::MockLight,
}

impl portos_plugin_sdk::Plugin for StartingLight {
    async fn start(
        &self,
        ctx: portos_plugin_sdk::Context,
        params: portos_domain::protocol::InstanceStartParams,
    ) -> Result<(), portos_plugin_sdk::RpcError> {
        self.barrier.wait().await;
        self.light.start(ctx, params).await
    }

    async fn routes(&self) -> Result<portos_domain::protocol::RoutesEnumerateResult, portos_plugin_sdk::RpcError> {
        self.light.routes().await
    }

    async fn dispatch(
        &self,
        params: portos_domain::protocol::DispatchParams,
    ) -> Result<portos_domain::protocol::DispatchResult, portos_plugin_sdk::RpcError> {
        self.light.dispatch(params).await
    }
}

impl Spawner for StartTogether {
    fn spawn(&self, _spec: &portos_plugin_host::WorkerSpec) -> std::io::Result<WorkerIo> {
        let worker = StartingLight { barrier: self.0.clone(), light: portos_testkit::MockLight::in_process() };
        Ok(WorkerIo::in_memory(|r, w| portos_plugin_sdk::serve(worker, "0.1.0", r, w)))
    }
}

/// Each worker must enter start before any worker can report ready.
#[tokio::test]
async fn instances_start_at_the_same_time() {
    let th = TestHome::new();
    th.install_mock_light(&std::env::current_exe().unwrap());
    for id in ["a", "b", "c", "d"] {
        th.add_mock_instance(id, "");
    }
    let deps = RuntimeDeps {
        media: None,
        spawner: Arc::new(StartTogether(Arc::new(tokio::sync::Barrier::new(4)))),
        secrets: Arc::new(FileSecrets::new(&th.home)),
        ids: Arc::new(SequentialIds::default()),
        load: Arc::new(load_snapshot),
    };
    let rt = Runtime::open(th.home.clone(), deps).unwrap();
    let report = rt.reconcile(None).await.unwrap();
    let ready = rt.instances().await.iter().filter(|i| i.status == InstanceStatus::Ready).count();
    rt.shutdown().await;
    assert!(report.all_ok(), "{report:?}");
    assert_eq!(ready, 4);
}
