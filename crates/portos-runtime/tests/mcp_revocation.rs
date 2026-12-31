//! Real SDK, computer-use policy and fake input. Inject stalled reads and a
//! lost end-session response at the worker boundary, never native input.
#![allow(clippy::unwrap_used)] // Every fixture and deadline must succeed.

use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use portos_computer_use::{ComputerUsePlugin, FakeBackend, backend::BackendErrorKind};
use portos_domain::MessageRef;
use portos_domain::protocol::{AttributesQueryParams, DispatchParams, DispatchResult, InstanceStartParams, RoutesEnumerateResult};
use portos_jsonrpc::{RpcError, error_codes};
use portos_plugin_host::{Spawner, WorkerIo, WorkerSpec};
use portos_plugin_sdk::{Context, Plugin};
use portos_runtime::{FileSecrets, InstanceStatus, LocalApi, Origin, Runtime, RuntimeDeps, SequentialIds};
use portos_testkit::TestHome;
use serde_json::{Map, Value, json};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const TARGET: &str = "computer/computer";

#[derive(Clone, Copy, Default)]
enum End {
    #[default]
    Normal,
    Expired,
    Unknown,
    Wedged,
    Paused,
}

#[derive(Clone, Default)]
struct Fixture {
    backend: FakeBackend,
    reads: Arc<AtomicUsize>,
    release: CancellationToken,
    ends: Arc<Mutex<Vec<Value>>>,
    stopped: CancellationToken,
    closed: CancellationToken,
    disconnect: Arc<tokio::sync::Notify>,
    mode: End,
}

struct Desktop(ComputerUsePlugin<FakeBackend>, Fixture);

impl Drop for Desktop {
    fn drop(&mut self) {
        self.1.closed.cancel();
    }
}

impl Plugin for Desktop {
    async fn start(&self, ctx: Context, params: InstanceStartParams) -> Result<(), RpcError> {
        self.0.start(ctx, params).await
    }

    async fn routes(&self) -> Result<RoutesEnumerateResult, RpcError> {
        self.0.routes().await
    }

    async fn query_attributes(&self, params: AttributesQueryParams) -> Result<Map<String, Value>, RpcError> {
        self.1.reads.fetch_add(1, Ordering::SeqCst);
        self.1.release.cancelled().await;
        self.0.query_attributes(params).await
    }

    async fn dispatch(&self, params: DispatchParams) -> Result<DispatchResult, RpcError> {
        if params.message.header.name == "end-session" {
            self.1.ends.lock().unwrap().push(params.message.body["sessionId"].clone());
            match self.1.mode {
                End::Unknown | End::Wedged => return Err(RpcError::new(error_codes::OUTCOME_UNKNOWN, "lost worker response")),
                End::Expired => {
                    self.0.dispatch(params).await?;
                    return Err(RpcError::new(error_codes::NOT_FOUND, "already ended").with_data("reason", json!("SESSION_EXPIRED")));
                }
                End::Paused => self.1.release.cancelled().await,
                End::Normal => {}
            }
        }
        self.0.dispatch(params).await
    }

    async fn stop(&self) {
        if matches!(self.1.mode, End::Wedged) {
            self.1.release.cancelled().await;
        }
        self.0.stop().await;
        self.1.stopped.cancel();
    }
}

impl Spawner for Fixture {
    fn spawn(&self, spec: &WorkerSpec) -> std::io::Result<WorkerIo> {
        assert_eq!(spec.limits.max_outgoing_inflight, 4);
        let worker = Desktop(ComputerUsePlugin::new(self.backend.clone()), self.clone());
        Ok(WorkerIo::in_memory(|r, w| {
            let peer = portos_plugin_sdk::serve(worker, "0.1.0", r, w);
            let (connection, disconnect) = (peer.clone(), self.disconnect.clone());
            tokio::spawn(async move {
                tokio::select! {
                    () = connection.closed() => {}
                    () = disconnect.notified() => connection.close().await,
                }
            });
            peer
        }))
    }
}

async fn desktop(mode: End) -> (TestHome, Arc<Runtime>, Fixture) {
    let profile = TestHome::new();
    let home = &profile.home;
    let dir = home.plugin_dir("computer-use", "0.1.0");
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::write(dir.join("plugin.toml"), include_str!("../../portos-computer-use/plugin/plugin.toml")).unwrap();
    fs::write(dir.join("config.schema.json"), include_str!("../../portos-computer-use/plugin/config.schema.json")).unwrap();
    fs::write(dir.join(format!("bin/portos-computer-use-worker{}", std::env::consts::EXE_SUFFIX)), b"in-memory").unwrap();
    fs::write(
        home.instances_dir().join("computer.toml"),
        r#"schema_version = 1
[instance]
id = "computer"
plugin = "computer-use"
version = "0.1.0"
[config]
backend = "fake"
allowed_apps = ["fixture-app"]
"#,
    )
    .unwrap();
    let cfg = fs::read_to_string(home.config_file()).unwrap().replace("allow_computer_use = false", "allow_computer_use = true");
    fs::write(home.config_file(), cfg).unwrap();
    let fixture = Fixture { mode, ..Fixture::default() };
    let deps = RuntimeDeps {
        spawner: Arc::new(fixture.clone()),
        secrets: Arc::new(FileSecrets::new(home)),
        ids: Arc::new(SequentialIds::default()),
        media: None,
        load: Arc::new(portos_config::load_snapshot),
    };
    let rt = Runtime::open(home.clone(), deps).unwrap();
    assert!(rt.reconcile(None).await.unwrap().all_ok());
    (profile, rt, fixture)
}

async fn send(rt: &Runtime, origin: Origin, name: &str, body: Value) -> Result<Value, RpcError> {
    let message = MessageRef::parse(&format!("computer-use/{name}")).unwrap();
    Ok(rt.dispatch(TARGET, message, body, origin, None).await?.response.unwrap().body)
}

async fn start(rt: &Runtime, origin: Origin) -> Value {
    send(rt, origin, "start-session", json!({})).await.unwrap()["sessionId"].clone()
}

#[tokio::test]
async fn off_interrupts_the_fourth_session_with_all_ordinary_slots_occupied() {
    let (home, rt, worker) = desktop(End::Normal).await;
    let mut ids = Vec::new();
    for _ in 0..4 {
        ids.push(start(&rt, Origin::Mcp).await);
    }
    let id = &ids[3];
    let seen = send(&rt, Origin::Mcp, "observe", json!({"sessionId":id,"windowId":"win-1"})).await.unwrap();
    let action = send(
        &rt,
        Origin::Mcp,
        "perform-actions",
        json!({"sessionId":id,"observationId":seen["observation"]["observationId"],"actions":[
            {"type":"KEY_DOWN","key":"Shift"},{"type":"WAIT","durationMs":10_000},{"type":"CLICK","position":{"x":20,"y":20}}
        ]}),
    );
    let revoke = async {
        while worker.reads.load(Ordering::SeqCst) != 2 || worker.backend.with_state(|s| s.held.is_empty()) {
            tokio::task::yield_now().await;
        }
        assert_eq!(rt.query_attributes(TARGET).await.unwrap_err().kind(), Some("OVERLOADED"));
        portos_config::set_computer_access(&home.home, &[]).unwrap();
        LocalApi::new(rt.clone(), CancellationToken::new()).call("config/apply", Value::Null).await.unwrap();
        worker.release.cancel();
    };
    let (action, a, b, ()) = timeout(
        Duration::from_secs(7),
        Box::pin(async { tokio::join!(action, rt.query_attributes(TARGET), rt.query_attributes(TARGET), revoke) }),
    )
    .await
    .unwrap();
    assert!(a.is_ok() && b.is_ok());
    assert_eq!(action.unwrap()["stopReason"], "SESSION_ENDED");
    assert_eq!(worker.ends.lock().unwrap().len(), 4);
    assert_eq!(worker.ends.lock().unwrap().first(), Some(id));
    assert!(!worker.stopped.is_cancelled());
    worker.backend.with_state(|s| assert!(s.held.is_empty() && !s.watched && s.counter == 0));
    for id in ids {
        let err = send(&rt, Origin::Local, "list-windows", json!({"sessionId":id})).await.unwrap_err();
        assert_eq!(err.kind(), Some("NOT_FOUND"));
    }
    rt.shutdown().await;
}

#[tokio::test]
async fn a_failed_revoke_stops_the_worker_once_and_is_reported_after_an_automatic_reload() {
    let (home, rt, worker) = desktop(End::Unknown).await;
    start(&rt, Origin::Mcp).await;
    portos_config::set_computer_access(&home.home, &[]).unwrap();
    fs::write(home.home.instances_dir().join("bad.toml"), "[").unwrap();
    // The watcher notices first. A later explicit apply still needs to
    // distinguish uncertain cleanup from the invalid neighboring instance.
    assert!(rt.reconcile(None).await.is_err());
    assert!(worker.stopped.is_cancelled());
    assert!(!worker.backend.with_state(|s| s.watched));
    let api = LocalApi::new(rt.clone(), CancellationToken::new());
    assert_eq!(api.call("config/apply", Value::Null).await.unwrap_err().kind(), Some("OUTCOME_UNKNOWN"));
    assert_eq!(api.call("config/apply", Value::Null).await.unwrap_err().kind(), Some("INVALID_CONFIG"));
    assert_eq!(worker.ends.lock().unwrap().len(), 1);
    assert_eq!(rt.applied_config().await["config"]["mcp"]["allow_computer_use"], false);
    rt.shutdown().await;
}

#[tokio::test]
async fn an_unresponsive_shutdown_hook_cannot_keep_the_revoked_worker_alive() {
    let (home, rt, worker) = desktop(End::Wedged).await;
    start(&rt, Origin::Mcp).await;
    portos_config::set_computer_access(&home.home, &[]).unwrap();
    let api = LocalApi::new(rt.clone(), CancellationToken::new());
    timeout(Duration::from_secs(7), async {
        assert_eq!(api.call("config/apply", Value::Null).await.unwrap_err().kind(), Some("OUTCOME_UNKNOWN"));
        worker.closed.cancelled().await;
    })
    .await
    .unwrap();
    assert!(!worker.stopped.is_cancelled());
    assert_eq!(worker.ends.lock().unwrap().len(), 1);
    worker.release.cancel();
    api.call("config/apply", Value::Null).await.unwrap();
    assert_eq!(send(&rt, Origin::Mcp, "start-session", json!({})).await.unwrap_err().kind(), Some("DENIED"));
    rt.shutdown().await;
}

async fn hold_shift_then_lose_permission(rt: &Runtime, worker: &Fixture, id: &Value) {
    let seen = send(rt, Origin::Mcp, "observe", json!({"sessionId":id,"windowId":"win-1"})).await.unwrap();
    let held = send(
        rt,
        Origin::Mcp,
        "perform-actions",
        json!({"sessionId":id,"observationId":seen["observation"]["observationId"],"keepHeldMs":10_000,
               "actions":[{"type":"KEY_DOWN","key":"Shift"}]}),
    )
    .await
    .unwrap();
    assert_eq!(held["heldKeys"], json!(["Shift"]));
    worker.backend.with_state(|s| s.release_error = Some(BackendErrorKind::Permission));
}

#[tokio::test]
async fn replacing_apps_on_the_same_instance_reports_failed_input_release() {
    let (home, rt, worker) = desktop(End::Normal).await;
    let id = start(&rt, Origin::Mcp).await;
    hold_shift_then_lose_permission(&rt, &worker, &id).await;
    let file = home.home.instances_dir().join("computer.toml");
    fs::write(&file, fs::read_to_string(&file).unwrap().replace("fixture-app", "other-app")).unwrap();
    let api = LocalApi::new(rt.clone(), CancellationToken::new());
    let err = api.call("config/apply", Value::Null).await.unwrap_err();
    assert_eq!(err.kind(), Some("OUTCOME_UNKNOWN"));
    assert_eq!(worker.ends.lock().unwrap().as_slice(), std::slice::from_ref(&id));
    assert!(worker.stopped.is_cancelled());
    assert_eq!(worker.backend.with_state(|s| s.held.clone()), ["shift"]);
    let old = send(&rt, Origin::Mcp, "list-windows", json!({"sessionId":id})).await.unwrap_err();
    assert_eq!(old.kind(), Some("NOT_FOUND"));
    // Simulate the operator checking and releasing the key. A subsequent
    // apply must not replay the action or end a session on the new worker.
    worker.backend.with_state(|s| {
        s.held.clear();
        s.release_error = None;
    });
    let fresh = send(&rt, Origin::Mcp, "start-session", json!({})).await.unwrap();
    assert_eq!(fresh["allowedApps"], json!(["other-app"]));
    api.call("config/apply", Value::Null).await.unwrap();
    send(&rt, Origin::Mcp, "list-windows", json!({"sessionId":fresh["sessionId"]})).await.unwrap();
    assert_eq!(worker.ends.lock().unwrap().len(), 1);
    rt.shutdown().await;
}

#[tokio::test]
async fn disabling_a_desktop_instance_reports_failed_input_release() {
    let (_home, rt, worker) = desktop(End::Normal).await;
    rt.mark_serving();
    let id = start(&rt, Origin::Mcp).await;
    hold_shift_then_lose_permission(&rt, &worker, &id).await;
    let api = LocalApi::new(rt.clone(), CancellationToken::new());
    let err = api.call("instances/disable", json!({"instance":"computer"})).await.unwrap_err();
    assert_eq!(err.kind(), Some("OUTCOME_UNKNOWN"));
    assert_eq!(*worker.ends.lock().unwrap(), [id]);
    assert!(worker.stopped.is_cancelled());
    assert_eq!(rt.routes().await, [] as [portos_domain::Route; 0]);
    rt.shutdown().await;
}

#[tokio::test]
async fn turning_off_the_desktop_master_reports_failed_release_even_with_a_broken_neighbor() {
    let (home, rt, worker) = desktop(End::Normal).await;
    let id = start(&rt, Origin::Mcp).await;
    hold_shift_then_lose_permission(&rt, &worker, &id).await;
    let file = home.home.config_file();
    let cfg = fs::read_to_string(&file).unwrap().replace("[desktop]\nenabled = true", "[desktop]\nenabled = false");
    fs::write(&file, cfg).unwrap();
    fs::write(home.home.instances_dir().join("bad.toml"), "[").unwrap();
    let api = LocalApi::new(rt.clone(), CancellationToken::new());
    assert_eq!(api.call("config/apply", Value::Null).await.unwrap_err().kind(), Some("OUTCOME_UNKNOWN"));
    assert_eq!(*worker.ends.lock().unwrap(), [id]);
    assert_eq!(rt.applied_config().await["config"]["mcp"]["allow_computer_use"], false);
    rt.shutdown().await;
}

async fn expired_shift(rt: &Runtime, worker: &Fixture) -> Value {
    let session = send(rt, Origin::Mcp, "start-session", json!({"ttlSeconds":1})).await.unwrap();
    let id = &session["sessionId"];
    hold_shift_then_lose_permission(rt, worker, id).await;
    let expires = session["expiresAt"].as_str().unwrap();
    timeout(Duration::from_secs(5), async {
        while worker.backend.with_state(|s| s.watched) || portos_computer_use::encode::rfc3339(SystemTime::now()).as_str() <= expires {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(worker.backend.with_state(|s| s.held.clone()), ["shift"]);
    id.clone()
}

#[tokio::test]
async fn off_reports_a_failed_release_even_after_expiry_and_a_new_session() {
    let (home, rt, worker) = desktop(End::Normal).await;
    let old = expired_shift(&rt, &worker).await;
    let fresh = start(&rt, Origin::Mcp).await;
    // The worker accepts idempotent ends. An external end for this stale ID
    // must be rejected before it reaches that worker.
    let stale = send(&rt, Origin::Mcp, "end-session", json!({"sessionId":old})).await.unwrap_err();
    assert_eq!(stale.kind(), Some("NOT_FOUND"));
    assert!(worker.ends.lock().unwrap().is_empty());
    portos_config::set_computer_access(&home.home, &[]).unwrap();
    let api = LocalApi::new(rt.clone(), CancellationToken::new());
    assert_eq!(api.call("config/apply", Value::Null).await.unwrap_err().kind(), Some("OUTCOME_UNKNOWN"));
    let ends = worker.ends.lock().unwrap().clone();
    assert!(ends.len() == 2 && ends.contains(&old) && ends.contains(&fresh));
    assert_eq!(worker.backend.with_state(|s| s.held.clone()), ["shift"]);
    rt.shutdown().await;
}

#[tokio::test]
async fn replacement_can_confirm_the_expired_sessions_release_after_permission_returns() {
    let (home, rt, worker) = desktop(End::Normal).await;
    let old = expired_shift(&rt, &worker).await;
    start(&rt, Origin::Mcp).await;
    worker.backend.with_state(|s| s.release_error = None);
    let file = home.home.instances_dir().join("computer.toml");
    fs::write(&file, fs::read_to_string(&file).unwrap().replace("fixture-app", "other-app")).unwrap();
    LocalApi::new(rt.clone(), CancellationToken::new()).call("config/apply", Value::Null).await.unwrap();
    assert!(worker.ends.lock().unwrap().contains(&old));
    assert!(worker.backend.with_state(|s| s.held.is_empty()));
    assert_eq!(worker.backend.with_state(|s| s.effects.clone()), ["KeyDown(\"shift\")", "release"]);
    rt.shutdown().await;
}

#[tokio::test]
async fn expired_cleanup_records_are_bounded_and_do_not_displace_a_local_session() {
    let (_home, rt, worker) = desktop(End::Normal).await;
    let local = start(&rt, Origin::Local).await;
    for batch in 0..3 {
        for _ in 0..4 {
            send(&rt, Origin::Mcp, "start-session", json!({"ttlSeconds":0})).await.unwrap();
        }
        assert_eq!(worker.ends.lock().unwrap().len(), batch * 4);
    }
    start(&rt, Origin::Mcp).await;
    assert_eq!(worker.ends.lock().unwrap().len(), 12);
    assert!(!worker.ends.lock().unwrap().contains(&local));
    send(&rt, Origin::Local, "list-windows", json!({"sessionId":local})).await.unwrap();
    rt.shutdown().await;
}

#[tokio::test]
async fn a_stalled_expiry_cleanup_does_not_block_revocation_or_reopen_the_gate() {
    let (home, rt, worker) = desktop(End::Paused).await;
    for _ in 0..4 {
        send(&rt, Origin::Mcp, "start-session", json!({"ttlSeconds":0})).await.unwrap();
    }
    let revoke = async {
        while worker.ends.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
        portos_config::set_computer_access(&home.home, &[]).unwrap();
        let api = LocalApi::new(rt.clone(), CancellationToken::new());
        assert_eq!(api.call("config/apply", Value::Null).await.unwrap_err().kind(), Some("OUTCOME_UNKNOWN"));
        assert_eq!(rt.applied_config().await["config"]["mcp"]["allow_computer_use"], false);
        worker.release.cancel();
    };
    let pending = send(&rt, Origin::Mcp, "start-session", json!({}));
    let (result, ()) = timeout(Duration::from_secs(6), Box::pin(async { tokio::join!(pending, revoke) })).await.unwrap();
    assert_eq!(result.unwrap_err().kind(), Some("DENIED"));
    assert_eq!(worker.ends.lock().unwrap().len(), 4);
    assert!(!worker.stopped.is_cancelled());
    rt.shutdown().await;
}

async fn disconnect(rt: &Runtime, worker: &Fixture) {
    let generation = rt.instances().await[0].generation_id.clone();
    worker.disconnect.notify_one();
    timeout(Duration::from_secs(5), async {
        worker.closed.cancelled().await;
        while rt.instances().await.iter().any(|i| i.generation_id == generation && i.status == InstanceStatus::Ready) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn losing_the_worker_with_shift_down_reports_uncertainty_once_and_keeps_mcp_off() {
    let (home, rt, worker) = desktop(End::Normal).await;
    let id = start(&rt, Origin::Mcp).await;
    hold_shift_then_lose_permission(&rt, &worker, &id).await;
    disconnect(&rt, &worker).await;
    assert!(!worker.stopped.is_cancelled());
    assert_eq!(worker.backend.with_state(|s| s.held.clone()), ["shift"]);
    portos_config::set_computer_access(&home.home, &[]).unwrap();
    let api = LocalApi::new(rt.clone(), CancellationToken::new());
    assert_eq!(api.call("config/apply", Value::Null).await.unwrap_err().kind(), Some("OUTCOME_UNKNOWN"));
    assert_eq!(rt.applied_config().await["config"]["mcp"]["allow_computer_use"], false);
    api.call("config/apply", Value::Null).await.unwrap();
    assert_eq!(rt.applied_config().await["config"]["mcp"]["allow_computer_use"], false);
    assert!(worker.ends.lock().unwrap().is_empty(), "a replacement must not receive an old worker's stop");
    rt.shutdown().await;
}

#[tokio::test]
async fn losing_a_worker_after_its_confirmed_session_end_does_not_raise_a_cleanup_warning() {
    let (home, rt, worker) = desktop(End::Normal).await;
    let id = start(&rt, Origin::Mcp).await;
    send(&rt, Origin::Mcp, "end-session", json!({"sessionId":id})).await.unwrap();
    disconnect(&rt, &worker).await;
    portos_config::set_computer_access(&home.home, &[]).unwrap();
    LocalApi::new(rt.clone(), CancellationToken::new()).call("config/apply", Value::Null).await.unwrap();
    assert_eq!(*worker.ends.lock().unwrap(), [id]);
    rt.shutdown().await;
}

#[tokio::test]
async fn an_expired_mcp_session_does_not_interrupt_an_independent_local_session() {
    let (home, rt, worker) = desktop(End::Expired).await;
    let local = start(&rt, Origin::Local).await;
    start(&rt, Origin::Mcp).await;
    let borrowed = send(&rt, Origin::Mcp, "end-session", json!({"sessionId":local})).await.unwrap_err();
    assert_eq!(borrowed.kind(), Some("NOT_FOUND"));
    portos_config::set_computer_access(&home.home, &[]).unwrap();
    LocalApi::new(rt.clone(), CancellationToken::new()).call("config/apply", Value::Null).await.unwrap();
    assert_eq!(worker.ends.lock().unwrap().len(), 1);
    assert!(!worker.stopped.is_cancelled());
    send(&rt, Origin::Local, "list-windows", json!({"sessionId":local})).await.unwrap();
    rt.shutdown().await;
}

#[tokio::test]
async fn disconnecting_the_config_client_cannot_drop_pending_cleanup() {
    let (home, rt, worker) = desktop(End::Paused).await;
    start(&rt, Origin::Mcp).await;
    portos_config::set_computer_access(&home.home, &[]).unwrap();
    let api = LocalApi::new(rt.clone(), CancellationToken::new());
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            result = api.call("config/apply", Value::Null) => assert!(result.is_err(), "{result:?}"),
            () = async {
                while worker.ends.lock().unwrap().is_empty() {
                    tokio::task::yield_now().await;
                }
            } => {}
        }
        assert_eq!(api.call("config/apply", Value::Null).await.unwrap_err().kind(), Some("OUTCOME_UNKNOWN"));
        worker.release.cancel();
        while worker.backend.with_state(|s| s.watched) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(worker.ends.lock().unwrap().len(), 1);
    rt.shutdown().await;
}
