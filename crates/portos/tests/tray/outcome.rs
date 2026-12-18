use std::sync::{Arc, Mutex};

use portos_runtime::{LocalApi, Runtime, RuntimeDeps, ipc};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tray_exits_six_when_the_daemon_creates_the_droid_but_loses_the_reply() {
    let th = TestHome::new();
    let bin = installation(th.path().parent().unwrap());
    let rt = Runtime::open(th.home.clone(), RuntimeDeps::production(&th.home)).unwrap();
    rt.mark_serving();
    let stop = CancellationToken::new();
    let api = LocalApi::new(rt.clone(), stop.clone());
    let connections = Arc::new(Mutex::new(JoinSet::new()));
    let tasks = connections.clone();
    let handler: ipc::OnConnection = Arc::new(move |stream, _| {
        let api = api.clone();
        let mut tasks = tasks.lock().unwrap();
        while tasks.try_join_next().is_some() {}
        tasks.spawn(serve_until_create(stream, api));
    });
    let server = ipc::listen(&ipc::endpoint(&th.home), handler, stop.clone()).unwrap();
    let home = th.path().to_owned();
    let result = tokio::task::spawn_blocking(move || check_with(&bin.join(exe("portos-tray")), &home, &[])).await;
    let instances = rt.instances().await;
    stop.cancel();
    server.await.unwrap();
    let mut tasks = std::mem::take(&mut *connections.lock().unwrap());
    while let Some(task) = tasks.join_next().await {
        task.unwrap();
    }
    rt.shutdown().await;

    let (report, code) = result.unwrap();
    assert!(instances.iter().any(|instance| instance.id == "agent" && instance.status == portos_runtime::InstanceStatus::Ready));
    assert_eq!(code, Some(6));
    assert_eq!(report["error"]["type"], "OUTCOME_UNKNOWN");
    assert_eq!(report["error"]["reason"], "DROID_SETUP_FAILED");
}

async fn serve_until_create(stream: ipc::BoxStream, api: LocalApi) {
    let (r, mut w) = tokio::io::split(stream);
    let mut lines = tokio::io::BufReader::new(r).lines();
    while let Ok(Ok(Some(line))) = tokio::time::timeout(Duration::from_secs(30), lines.next_line()).await {
        let request: Value = serde_json::from_str(&line).unwrap();
        let method = request["method"].as_str().unwrap();
        let result = api.call(method, request["params"].clone()).await.unwrap();
        if method == "instances/create" {
            assert_eq!(result["applied"], true);
            return;
        }
        let reply = serde_json::json!({"jsonrpc":"2.0","id":request["id"],"result":result});
        w.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
    }
}
