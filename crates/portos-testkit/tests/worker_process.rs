//! Process tests (test plan L2): the real plugin host against the real mock
//! worker, both as a subprocess and in memory.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use portos_domain::protocol::{DispatchParams, InstanceStartParams, Outcome};
use portos_domain::{Message, MessageRef};
use portos_jsonrpc::{Limits, RpcError, error_codes};
use portos_plugin_host::{HostServices, ProcessSpawner, SecretResolver, Spawner, Worker, WorkerError, WorkerEvent, WorkerIo, WorkerSpec};
use serde_json::{Value, json};
use tokio::sync::mpsc;

struct NoSecrets;
impl SecretResolver for NoSecrets {
    fn get(&self, _: &str, _: &str) -> Result<String, RpcError> {
        Err(RpcError::new(error_codes::NOT_FOUND, "none"))
    }
}

struct InMemory;
impl Spawner for InMemory {
    fn spawn(&self, _spec: &WorkerSpec) -> std::io::Result<WorkerIo> {
        Ok(WorkerIo::in_memory(|r, w| portos_plugin_sdk::serve(portos_testkit::MockLight::default(), "0.1.0", r, w)))
    }
}

fn spec(data_dir: PathBuf) -> WorkerSpec {
    WorkerSpec {
        instance_id: "lights".into(),
        plugin_id: "mock-light".into(),
        program: PathBuf::from(env!("CARGO_BIN_EXE_portos-mock-light-worker")),
        args: vec![],
        env: vec![],
        data_dir,
        limits: Limits::default(),
        startup_timeout: Duration::from_secs(10),
        shutdown_timeout: Duration::from_secs(5),
        allowed_secrets: vec![],
    }
}

fn start_params(data_dir: &std::path::Path, config: Value) -> InstanceStartParams {
    InstanceStartParams {
        instance_id: "lights".into(),
        config_revision: "sha256:test".into(),
        data_directory: data_dir.display().to_string(),
        config,
    }
}

fn turn(on: bool, route: &str) -> DispatchParams {
    let msg: Message = MessageRef::parse(if on { "power/turn-on" } else { "power/turn-off" }).unwrap().into_message("1.0", json!({}));
    DispatchParams { instance_id: "lights".into(), local_route_id: route.into(), dispatch_id: "d-1".into(), timeout_ms: 5000, message: msg }
}

async fn start(
    spawner: &dyn Spawner,
    dir: &std::path::Path,
    config: Value,
) -> Result<(Worker, Vec<String>, mpsc::Receiver<WorkerEvent>), WorkerError> {
    let (tx, rx) = mpsc::channel(64);
    let (w, routes) = Worker::start(
        spawner,
        spec(dir.to_path_buf()),
        "gen-1".into(),
        start_params(dir, config),
        tx,
        HostServices::secrets(Arc::new(NoSecrets)),
    )
    .await?;
    Ok((w, routes.routes.into_iter().map(|r| r.native_id).collect(), rx))
}

async fn lifecycle(spawner: &dyn Spawner) {
    let dir = tempfile::tempdir().unwrap();
    let (w, routes, mut events) = start(spawner, dir.path(), json!({})).await.unwrap();
    assert_eq!(routes, vec!["living-room", "kitchen"]);
    assert_eq!(w.plugin_version(), "0.1.0");

    let r = w.dispatch(turn(false, "living-room")).await.unwrap();
    assert_eq!(r.outcome, Outcome::Completed);
    let ev = tokio::time::timeout(Duration::from_secs(5), events.recv()).await.unwrap().unwrap();
    let WorkerEvent::AttributesChanged { change, .. } = ev else { panic!("{ev:?}") };
    assert_eq!(change.native_id, "living-room");
    assert_eq!(change.attributes["power"], "off");
    assert_eq!(w.query_attributes("living-room", vec![]).await.unwrap()["power"], "off");

    let err = w.dispatch(turn(true, "garage")).await.unwrap_err();
    assert_eq!(err.kind(), Some("NOT_FOUND"));
    let mut wrong = turn(true, "kitchen");
    wrong.instance_id = "someone-else".into();
    assert_eq!(w.dispatch(wrong).await.unwrap_err().kind(), Some("DENIED"));

    w.stop().await;
    w.stop().await; // idempotent
    assert!(!w.is_alive());
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), events.recv()).await.unwrap().unwrap();
        if matches!(ev, WorkerEvent::Exited { .. }) {
            break;
        }
    }
}

#[tokio::test]
async fn subprocess_lifecycle() {
    lifecycle(&ProcessSpawner).await;
}

#[tokio::test]
async fn in_memory_lifecycle() {
    lifecycle(&InMemory).await;
}

#[tokio::test]
async fn state_survives_a_new_generation() {
    let dir = tempfile::tempdir().unwrap();
    let (w, _, _ev) = start(&ProcessSpawner, dir.path(), json!({})).await.unwrap();
    w.dispatch(turn(false, "kitchen")).await.unwrap();
    w.stop().await;
    let (w2, _, _ev2) = start(&ProcessSpawner, dir.path(), json!({})).await.unwrap();
    assert_eq!(w2.query_attributes("kitchen", vec![]).await.unwrap()["power"], "off");
    w2.stop().await;
}

#[tokio::test]
async fn failed_start_is_reported_and_process_killed() {
    let dir = tempfile::tempdir().unwrap();
    let Err(err) = start(&ProcessSpawner, dir.path(), json!({"fail_start": true})).await else { panic!("expected failure") };
    let WorkerError::Handshake { step, error } = err else { panic!("{err}") };
    assert_eq!(step, "instance/start");
    assert_eq!(error.kind(), Some("INVALID_CONFIG"));
}

#[tokio::test]
async fn crash_mid_command_is_outcome_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let (w, _, _ev) = start(&ProcessSpawner, dir.path(), json!({"exit_on_dispatch": true})).await.unwrap();
    let err = w.dispatch(turn(false, "kitchen")).await.unwrap_err();
    assert_eq!(err.kind(), Some("OUTCOME_UNKNOWN"), "{err}");
    tokio::time::timeout(Duration::from_secs(5), w.exited()).await.unwrap();
    w.stop().await;
}

#[tokio::test]
async fn missing_executable_is_a_spawn_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path().to_path_buf());
    s.program = dir.path().join("nope");
    let (tx, _rx) = mpsc::channel(4);
    let r =
        Worker::start(&ProcessSpawner, s, "g".into(), start_params(dir.path(), json!({})), tx, HostServices::secrets(Arc::new(NoSecrets)))
            .await;
    assert!(matches!(r, Err(WorkerError::Spawn(_))));
}

/// Withhold EOF from the host to model a pipe whose writer is still inherited elsewhere.
struct WithholdEof(Box<dyn tokio::io::AsyncRead + Unpin + Send>);

impl tokio::io::AsyncRead for WithholdEof {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buffer: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buffer.filled().len();
        match std::pin::Pin::new(&mut self.0).poll_read(cx, buffer) {
            std::task::Poll::Ready(Ok(())) if buffer.filled().len() == before => std::task::Poll::Pending,
            result => result,
        }
    }
}

#[tokio::test]
async fn the_supervisor_records_the_actual_exit_without_protocol_eof() {
    let home = portos_testkit::TestHome::new();
    let spec = spec(home.path().join("worker"));
    let mut io = ProcessSpawner.spawn(&spec).unwrap();
    io.reader = Box::new(WithholdEof(io.reader));
    let start = start_params(&spec.data_dir, json!({"exit_on_dispatch": true}));
    let (events, mut received) = mpsc::channel(4);
    let (observed, status) = tokio::sync::oneshot::channel();
    let on_exit = move |exit: std::process::ExitStatus| -> portos_jsonrpc::BoxFuture<()> {
        Box::pin(async move {
            let _ = observed.send(exit.code());
        })
    };
    let (worker, _) =
        Worker::attach_supervised(io, spec, "g".into(), start, events, HostServices::secrets(Arc::new(NoSecrets)), Some(on_exit))
            .await
            .unwrap();

    let (err, observed) = tokio::join!(worker.dispatch(turn(false, "kitchen")), tokio::time::timeout(Duration::from_secs(10), status));
    assert_eq!(err.unwrap_err().kind(), Some("OUTCOME_UNKNOWN"));
    assert_eq!(observed.unwrap().unwrap(), Some(3));
    worker.stop().await;
    let exit = tokio::time::timeout(Duration::from_secs(5), received.recv()).await.unwrap();
    assert!(matches!(exit, Some(WorkerEvent::Exited { .. })));
    assert!(received.try_recv().is_err());
}
