//! The helper protocol across a real process boundary (test plan: "production
//! native worker and helper broker with fake backend"). The production
//! engine drives `portos-computer-use-helper --backend fake` over its stdio,
//! the way the worker will reach the user-session helper through the broker.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::process::Stdio;
use std::time::Duration;

use portos_computer_use::broker::{Broker, PeerIdentity, Role, attach_worker};
use portos_computer_use::fake::FIXTURE_APP;
use portos_computer_use::{Engine, RemoteBackend, Settings};
use portos_jsonrpc::error_codes;
use serde_json::{Value, json};
use tokio::process::{Child, Command};

const HELPER: &str = env!("CARGO_BIN_EXE_portos-computer-use-helper");
/// A deadline for the helper to react, not a wait for state.
const DEADLINE: Duration = Duration::from_secs(10);

fn spawn(args: &[&str]) -> Child {
    Command::new(HELPER).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap()
}

async fn connect() -> (Child, Engine<RemoteBackend>) {
    let mut child = spawn(&["--backend", "fake"]);
    let (r, w) = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
    let remote = RemoteBackend::connect_streams(r, w).await.unwrap();
    let engine = Engine::new(remote, Settings::from_config(&json!({"backend": "fake", "allowed_apps": [FIXTURE_APP]})).unwrap());
    (child, engine)
}

fn target() -> Value {
    json!({"appId": FIXTURE_APP, "windowId": "win-1"})
}

async fn session(e: &Engine<RemoteBackend>) -> String {
    e.computer_use("start-session", &json!({})).await.unwrap()["sessionId"].as_str().unwrap().to_owned()
}

async fn observe(e: &Engine<RemoteBackend>, sid: &str) -> Value {
    e.computer_use("observe", &json!({"sessionId": sid, "target": target()})).await.unwrap()
}

fn element<'a>(observation: &'a Value, prefix: &str) -> &'a Value {
    observation["elements"].as_array().unwrap().iter().find(|el| el["name"].as_str().unwrap().starts_with(prefix)).unwrap()
}

#[tokio::test]
async fn the_engine_runs_observe_act_observe_through_a_helper_process() {
    let (_child, e) = connect().await;
    let sid = session(&e).await;
    let apps = e.computer_use("list-applications", &json!({"sessionId": sid})).await.unwrap();
    assert_eq!(apps["applications"].as_array().unwrap().len(), 1, "policy runs in the engine, not the helper");

    let o1 = observe(&e, &sid).await;
    assert_eq!(o1["image"]["mimeType"], "image/png");
    let obs = &o1["observationId"];
    let button = element(&o1, "Increment")["elementId"].clone();
    let r = e.computer_use("click", &json!({"sessionId": sid, "observationId": obs, "target": target(), "elementId": button})).await;
    assert_eq!(r.unwrap()["status"], "executed");

    let field = json!({"x": 20, "y": 60});
    e.computer_use("click", &json!({"sessionId": sid, "observationId": obs, "target": target(), "position": field})).await.unwrap();
    e.computer_use("type-text", &json!({"sessionId": sid, "observationId": obs, "target": target(), "text": "hi"})).await.unwrap();

    // The helper's state, seen only through the next observation.
    let o2 = observe(&e, &sid).await;
    assert_eq!(element(&o2, "Name")["name"], "Name: hi");
    assert_ne!(o1["image"]["data"], o2["image"]["data"], "the screenshot shows the new state");
}

/// A helper that is gone is refused up front: nothing was sent, so this is an
/// admission failure rather than an unknown outcome, and its sessions end
/// (contract §4). A link lost *during* a call is `OUTCOME_UNKNOWN`; the
/// in-crate helper-protocol tests cover that.
#[tokio::test]
async fn a_dead_helper_makes_the_computer_unavailable_and_ends_its_sessions() {
    let (mut child, e) = connect().await;
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    assert_eq!(e.attributes()["interactive-session-available"], true);
    child.kill().await.unwrap();

    // The worker notices when it reads EOF from the helper.
    let deadline = tokio::time::Instant::now() + DEADLINE;
    while e.attributes()["interactive-session-available"] == true {
        assert!(tokio::time::Instant::now() < deadline, "the worker never noticed the helper exit");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(e.attributes()["session-state"], "unavailable");

    let pos = json!({"x": 20, "y": 20});
    let err = e
        .computer_use("click", &json!({"sessionId": sid, "observationId": o["observationId"], "target": target(), "position": pos}))
        .await
        .unwrap_err();
    assert_eq!((err.code, reason(&err)), (error_codes::UNAVAILABLE, "SESSION_UNAVAILABLE"), "{err:?}");
    let err = e.computer_use("start-session", &json!({})).await.unwrap_err();
    assert_eq!(err.code, error_codes::UNAVAILABLE, "{err:?}");
    let err = e.computer_use("observe", &json!({"sessionId": sid, "target": target()})).await.unwrap_err();
    assert_eq!(err.code, error_codes::UNAVAILABLE, "{err:?}");
}

fn reason(e: &portos_jsonrpc::RpcError) -> &str {
    e.data.as_ref().and_then(|d| d["reason"].as_str()).unwrap_or("")
}

#[tokio::test]
async fn the_helper_exits_cleanly_when_the_worker_disconnects() {
    let mut child = spawn(&["--backend", "fake"]);
    drop(child.stdin.take());
    let status = tokio::time::timeout(DEADLINE, child.wait()).await.expect("helper exits on EOF").unwrap();
    assert_eq!(status.code(), Some(0));
}

#[tokio::test]
async fn the_backend_must_be_named() {
    let refused: &[&[&str]] = if cfg!(any(windows, target_os = "linux", target_os = "macos")) {
        &[&[], &["--backend", "quartz"], &["--bogus"]]
    } else {
        &[&[], &["--backend", "native"], &["--bogus"]]
    };
    for args in refused {
        let out = tokio::time::timeout(DEADLINE, spawn(args).wait_with_output()).await.unwrap().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("usage"), "{args:?}");
    }
}

/// On Windows, Linux and macOS the helper serves the native backend, and says so.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn the_helper_serves_the_native_backend() {
    use portos_computer_use::ComputerBackend;
    let mut child = spawn(&["--backend", "native"]);
    let (r, w) = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
    let remote = tokio::time::timeout(DEADLINE, RemoteBackend::connect_streams(r, w)).await.expect("hello in time");
    let remote = remote.expect("the helper says hello");
    assert_eq!(remote.capabilities().kind, "native");
    assert!(!remote.capabilities().operations.iter().any(|o| o == "set-element-value"));
    remote.close().await;
    let status = tokio::time::timeout(DEADLINE, child.wait()).await.expect("helper exits on EOF").unwrap();
    assert_eq!(status.code(), Some(0));
}

fn helper_identity(session: &str) -> PeerIdentity {
    PeerIdentity { role: Role::Helper, user: "alice".into(), session: session.into() }
}

/// The broker serves the helper process's stdio, as it will serve its pipe.
fn broker_with_helper(broker: &Broker, identity: PeerIdentity) -> Child {
    let mut child = spawn(&["--backend", "fake", "--session", "s1"]);
    let stdio = tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap());
    let broker = broker.clone();
    tokio::spawn(async move { broker.serve_connection(stdio, identity).await });
    child
}

#[tokio::test]
async fn a_helper_process_registers_with_the_broker_and_serves_the_attached_worker() {
    let broker = Broker::new();
    let mut child = broker_with_helper(&broker, helper_identity("s1"));
    let deadline = tokio::time::Instant::now() + DEADLINE;
    while broker.sessions().is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "the helper never registered");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let (worker_end, broker_end) = tokio::io::duplex(1024 * 1024);
    let b = broker.clone();
    let worker_identity = PeerIdentity { role: Role::Worker, user: "alice".into(), session: "service".into() };
    tokio::spawn(async move { b.serve_connection(broker_end, worker_identity).await });
    let (_, link) = attach_worker(worker_end, "s1").await.unwrap();
    let (r, w) = tokio::io::split(link);
    let remote = RemoteBackend::connect_streams(r, w).await.unwrap();
    let e = Engine::new(remote.clone(), Settings::from_config(&json!({"backend": "fake", "allowed_apps": [FIXTURE_APP]})).unwrap());
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    let button = element(&o, "Increment")["elementId"].clone();
    let click = json!({"sessionId": sid, "observationId": o["observationId"], "target": target(), "elementId": button});
    assert_eq!(e.computer_use("click", &click).await.unwrap()["status"], "executed");

    // Single-use: the worker hanging up ends the helper's link, and the helper exits.
    remote.close().await;
    let status = tokio::time::timeout(DEADLINE, child.wait()).await.expect("helper exits after the attachment ends").unwrap();
    assert_eq!(status.code(), Some(0));
}

#[tokio::test]
async fn a_helper_process_refused_by_the_broker_exits_1() {
    let broker = Broker::new();
    let child = broker_with_helper(&broker, helper_identity("another-session"));
    let out = tokio::time::timeout(DEADLINE, child.wait_with_output()).await.unwrap().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("refused"));
    assert_eq!(broker.sessions(), []);
}
