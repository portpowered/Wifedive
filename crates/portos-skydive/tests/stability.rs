//! Offline call through the worker with a fake input executor, encoder and loopback server.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use portos_skydive::worker::{Desktop, Session};
use portos_skydive_core::input::views::Phase;
use portos_skydive_input::executor::EpochMaps;
use portos_skydive_session::edge::capture::{CaptureLane, fake};
use portos_testkit::skydive::{FAKE_SECRETS, FakeSkydive, Script, Step};
use serde_json::json;
use tracing_subscriber::util::SubscriberInitExt;

static SERIAL: Mutex<()> = Mutex::new(());

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Interactive;

impl Desktop for Interactive {
    fn interactive(&self) -> bool {
        true
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + call::LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::yield_now();
    }
}

fn arena_overflow() -> serde_json::Value {
    // A single event whose 500 records need 72,000 bytes. This remains a hard overflow.
    let updates: Vec<_> = (0..500).map(|n| json!({"op": "begin", "command_id": format!("c{n}")})).collect();
    json!({"type": "computer.commands", "event_id": "batch", "batch_seq": 1, "updates": updates})
}

fn server() -> FakeSkydive {
    let steps = vec![
        Step::SessionCreated,
        Step::AwaitClient { type_: "input.text.append".into(), timeout: call::LIMIT },
        Step::Send(arena_overflow()),
    ];
    FakeSkydive::start(Script { steps, accept_text: false })
}

#[test]
fn encoder_recovery_and_queue_overflow_reach_status_and_logs_without_secrets() {
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let capture = Capture::default();
    let writer = capture.clone();
    let spec = portos_skydive_transport::log::spec_from(None, Some("trace".into()));
    portos_skydive_transport::log::subscriber(&spec, move || writer.clone()).try_init().unwrap();
    let server = server();
    let endpoint = server.endpoint();
    let script: fake::Shared = Arc::default();
    let source = Arc::clone(&script);
    let session = Session::new(
        Box::new(move || {
            let (mut deps, _) = call::deps(&endpoint);
            let lane = CaptureLane::spawn(fake::builder(Arc::clone(&source)), Arc::new(EpochMaps::new())).unwrap();
            deps.media = Box::new(lane);
            Ok(deps)
        }),
        Box::new(Interactive),
    );
    session.start().unwrap();
    wait("the call to open", || session.status().session.is_some_and(|s| s.phase == Phase::Open));
    fake::lock(&script).stall_encoder();
    wait("an encoder restart", || session.status().to_json()["media"]["encoderRestarts"] == 1);
    assert_eq!(session.status().to_json()["phase"], "open");
    assert_eq!(session.status().to_json()["media"]["captureRestarts"], 0);
    session.say("test".into()).unwrap();
    wait("the overload close", || session.status().session.is_some_and(|s| s.ended));
    let status = session.status().to_json();
    assert_eq!(status["reason"], "client_overloaded");
    assert_eq!(status["overflow"], json!({"queue": "wire_arena", "capacity": 65_536, "fill": 0}));
    // end() joins the session, including when it reaps an already-finished handle.
    let _ = session.end();
    assert_eq!(portos_skydive::worker::unjoined_threads(), 0);
    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert_eq!(logs.matches("skydive queue overflow").count(), 1);
    assert_eq!(logs.matches("encoder restarted after a stall").count(), 1);
    for value in ["wire_arena", "capacity=65536", "fill=0"] {
        assert!(logs.contains(value), "missing overflow diagnostics");
    }
    let diagnostics = format!("{logs}{status}");
    assert!(!diagnostics.to_ascii_lowercase().contains("bearer"));
    for secret in FAKE_SECRETS {
        assert!(!diagnostics.contains(secret), "diagnostics contained a secret");
    }
}

#[test]
fn say_reports_typed_overload_if_the_worker_closes_before_open() {
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // Arena exhaustion is detected by the decoder even before session.created.
    let server = FakeSkydive::start(Script { steps: vec![Step::Send(arena_overflow())], accept_text: false });
    let endpoint = server.endpoint();
    let session = Session::new(Box::new(move || Ok(call::deps(&endpoint).0)), Box::new(Interactive));
    let error = session.say("test".into()).unwrap_err();
    let data = error.data.unwrap();
    assert_eq!(data["type"], "UNAVAILABLE");
    assert_eq!(data["reason"], "SKYDIVE_CLIENT_OVERLOADED");
    let _ = session.end();
}
