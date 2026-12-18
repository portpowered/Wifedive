use std::path::PathBuf;
use std::process::Stdio;

use portos_domain::MessageRef;
use portos_domain::protocol::{DispatchParams, InstanceStartParams};
use portos_jsonrpc::{Limits, NoopHandler, RpcError, error_codes};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, ReadBuf};
use tokio::process::{ChildStdin, Command};
use tokio::time::timeout;

use super::*;
use crate::{HostServices, SecretResolver, Worker, WorkerError, WorkerIo, WorkerSpec};

const DEADLINE: Duration = Duration::from_secs(10);
const EXIT_CODE: i32 = 73;

fn gated_child(close_stdout: bool) -> (Child, ChildStdin) {
    let python = if cfg!(windows) { "python" } else { "python3" };
    let script = format!("import os\nif {}: os.close(1)\nos.read(0, 1)\nos._exit({EXIT_CODE})", u8::from(close_stdout));
    let mut child = Command::new(python)
        .args(["-B", "-I", "-S", "-c", &script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let gate = child.stdin.take().unwrap();
    (child, gate)
}

fn observe_exit() -> (OnCrash, oneshot::Receiver<Option<i32>>) {
    let (tx, rx) = oneshot::channel();
    let crash = Box::new(move |status: ExitStatus| -> BoxFuture<()> {
        Box::pin(async move {
            let _ = tx.send(status.code());
        })
    });
    (crash, rx)
}

#[tokio::test]
async fn reports_exit_with_eof_withheld_and_bounds_a_stalled_writer() {
    let (child, mut gate) = gated_child(false);
    // The retained reader and writer ends model a descendant holding both worker pipes open.
    let (reader, _withhold_eof) = tokio::io::duplex(1);
    let (writer, mut undrained) = tokio::io::duplex(1);
    let (writer, interrupt) = InterruptibleWriter::new(writer);
    let peer = Peer::spawn(reader, writer, "host", Arc::new(NoopHandler), Limits::default());
    let (events, mut received) = mpsc::channel(1);
    let report = ExitReport { instance_id: "fixture".into(), generation_id: "g".into(), wifedive: true, events };
    let (crash, status) = observe_exit();
    let process = Supervisor::start(
        WorkerProcess::Child(child),
        peer.clone(),
        interrupt,
        Duration::from_millis(500),
        report,
        Arc::new(Redactor::default()),
        Some(crash),
    );

    peer.notify("stall", Value::Null).await.unwrap();
    let mut first = [0];
    timeout(DEADLINE, undrained.read_exact(&mut first)).await.unwrap().unwrap();
    gate.write_all(b"x").await.unwrap();
    let report = async {
        assert_eq!(status.await.unwrap(), Some(EXIT_CODE));
        assert!(matches!(received.recv().await, Some(WorkerEvent::Exited { .. })));
    };
    tokio::select! {
        biased;
        () = process.wait_for_cleanup() => panic!("the exit was reported after transport cleanup"),
        r = timeout(DEADLINE, report) => r.unwrap(),
    }
    timeout(DEADLINE, process.wait_for_cleanup()).await.unwrap();
    assert!(peer.is_closed());
    let mut remainder = Vec::new();
    timeout(DEADLINE, undrained.read_to_end(&mut remainder)).await.unwrap().unwrap();
    assert!(remainder.len() <= 1, "the blocked frame was interrupted and the pipe dropped");
    assert!(received.try_recv().is_err());
}

#[tokio::test]
async fn a_crash_during_graceful_stop_is_reported_before_the_drain_finishes() {
    let (child, mut gate) = gated_child(false);
    let (reader, _withhold_eof) = tokio::io::duplex(1);
    let (writer, mut undrained) = tokio::io::duplex(1);
    let (writer, interrupt) = InterruptibleWriter::new(writer);
    let peer = Peer::spawn(reader, writer, "host", Arc::new(NoopHandler), Limits::default());
    let (events, mut received) = mpsc::channel(1);
    let report = ExitReport { instance_id: "fixture".into(), generation_id: "g".into(), wifedive: true, events };
    let (crash, status) = observe_exit();
    let process = Supervisor::start(WorkerProcess::Child(child), peer.clone(), interrupt, DEADLINE, report, Arc::default(), Some(crash));

    peer.notify("stall", Value::Null).await.unwrap();
    let mut first = [0];
    timeout(DEADLINE, undrained.read_exact(&mut first)).await.unwrap().unwrap();
    process.acknowledge_stop();
    process.stop.send(Stop::Graceful).await.unwrap();
    // Only Peer::close can signal shutdown here. The writer still has a frame to flush.
    timeout(DEADLINE, peer.closed()).await.unwrap();
    gate.write_all(b"x").await.unwrap();
    let report = async {
        assert_eq!(status.await.unwrap(), Some(EXIT_CODE));
        assert!(matches!(received.recv().await, Some(WorkerEvent::Exited { .. })));
    };
    timeout(DEADLINE / 2, report).await.unwrap();
    assert!(matches!(*process.state.borrow(), State::Ready(ProcessExit { reason: None, .. })));

    // Let the original drain finish and verify the supervisor joined it without losing the frame.
    let mut frame = first.to_vec();
    timeout(DEADLINE, undrained.read_to_end(&mut frame)).await.unwrap().unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&frame).unwrap()["method"], "stall");
    timeout(DEADLINE, process.wait_for_cleanup()).await.unwrap();
    assert!(received.try_recv().is_err());
}

struct EofNotice<R>(R, Option<oneshot::Sender<()>>);

impl<R: AsyncRead + Unpin> AsyncRead for EofNotice<R> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.0).poll_read(cx, buf);
        if matches!(result, Poll::Ready(Ok(())))
            && buf.filled().len() == before
            && let Some(notice) = self.1.take()
        {
            let _ = notice.send(());
        }
        result
    }
}

struct NoSecrets;
impl SecretResolver for NoSecrets {
    fn get(&self, _: &str, _: &str) -> Result<String, RpcError> {
        Err(RpcError::new(error_codes::NOT_FOUND, "fixture has no secrets"))
    }
}

fn fixture(plugin: &str) -> (WorkerSpec, InstanceStartParams) {
    let spec = WorkerSpec {
        instance_id: "fixture".into(),
        plugin_id: plugin.into(),
        program: PathBuf::new(),
        args: vec![],
        env: vec![],
        data_dir: PathBuf::new(),
        limits: Limits::default(),
        startup_timeout: DEADLINE,
        shutdown_timeout: Duration::from_secs(5),
        allowed_secrets: vec![],
    };
    let start = InstanceStartParams {
        instance_id: "fixture".into(),
        config_revision: "test".into(),
        data_directory: String::new(),
        config: json!({}),
    };
    (spec, start)
}

fn exits_on_dispatch() -> WorkerIo {
    let python = if cfg!(windows) { "python" } else { "python3" };
    let script = r#"
import json, os, sys
for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request["method"]
    if method == "message/dispatch":
        os._exit(86)
    result = {}
    if method == "initialize":
        result = {"protocolVersion": 1, "pluginVersion": "test"}
    elif method == "routes/enumerate":
        result = {"revision": 1, "routes": []}
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
"#;
    let mut child = Command::new(python)
        .args(["-B", "-I", "-S", "-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    WorkerIo {
        reader: Box::new(child.stdout.take().unwrap()),
        writer: Box::new(child.stdin.take().unwrap()),
        process: WorkerProcess::Child(child),
    }
}

#[tokio::test]
async fn dispatch_keeps_the_overlay_exit_reason_while_crash_history_is_blocked() {
    let (entered, recording) = oneshot::channel();
    let (release, gate) = oneshot::channel();
    let crash = move |status: ExitStatus| -> BoxFuture<()> {
        Box::pin(async move {
            let _ = entered.send(status.code());
            let _ = gate.await;
        })
    };
    let (events, mut received) = mpsc::channel(1);
    let (spec, start) = fixture("wifedive");
    let services = HostServices::secrets(Arc::new(NoSecrets));
    let (worker, _) = Worker::attach_supervised(exits_on_dispatch(), spec, "g".into(), start, events, services, Some(crash)).await.unwrap();
    let params = DispatchParams {
        instance_id: "fixture".into(),
        local_route_id: "wifedive".into(),
        dispatch_id: "d".into(),
        timeout_ms: 5000,
        message: MessageRef::parse("wifedive/end-call").unwrap().into_message("1.0", json!({})),
    };
    let (result, code) = timeout(DEADLINE, async { tokio::join!(worker.dispatch(params), recording) }).await.unwrap();
    let error = result.unwrap_err();
    assert_eq!(code.unwrap(), Some(86));
    assert_eq!(error.kind(), Some("OUTCOME_UNKNOWN"));
    assert_eq!(error.data.unwrap()["reason"], "SKYDIVE_OVERLAY_TEARDOWN_FAILED");
    assert!(worker.is_reaped());
    assert!(!worker.exit_ready(), "startup must not replay this exit before history finishes");
    assert!(matches!(received.try_recv(), Err(mpsc::error::TryRecvError::Empty)));

    release.send(()).unwrap();
    let reason = Some(WorkerExit::WifediveOverlayTeardown);
    let event = timeout(DEADLINE, received.recv()).await.unwrap().unwrap();
    assert_eq!(event, WorkerEvent::Exited { instance_id: "fixture".into(), generation_id: "g".into(), reason });
    assert!(worker.exit_ready());
    timeout(DEADLINE, worker.stop()).await.unwrap();
}

#[tokio::test]
async fn a_worker_that_closes_stdout_during_handshake_can_exit_naturally() {
    let (mut child, mut gate) = gated_child(true);
    let (notice, eof) = oneshot::channel();
    let reader = EofNotice(child.stdout.take().unwrap(), Some(notice));
    let io = WorkerIo { reader: Box::new(reader), writer: Box::new(tokio::io::sink()), process: WorkerProcess::Child(child) };
    let (spec, start) = fixture("fixture");
    let (events, mut received) = mpsc::channel(1);
    let (crash, status) = observe_exit();
    let mut attach =
        pin!(Worker::attach_supervised(io, spec, "g".into(), start, events, HostServices::secrets(Arc::new(NoSecrets)), Some(crash)));
    tokio::select! {
        r = timeout(DEADLINE, eof) => r.unwrap().unwrap(),
        _ = &mut attach => panic!("startup finished before the fixture closed stdout"),
    }
    // While the fixture is still gated, startup failure must not kill and reap it.
    assert!(timeout(Duration::from_millis(200), &mut attach).await.is_err());
    gate.write_all(b"x").await.unwrap();
    assert!(matches!(timeout(DEADLINE, attach).await.unwrap(), Err(WorkerError::Handshake { step: "initialize", .. })));
    assert_eq!(timeout(DEADLINE, status).await.unwrap().unwrap(), Some(EXIT_CODE));
    assert!(matches!(timeout(DEADLINE, received.recv()).await.unwrap(), Some(WorkerEvent::Exited { .. })));
}
