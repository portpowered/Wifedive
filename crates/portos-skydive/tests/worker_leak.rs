//! I13 and no leaked threads, for the call library: with the worker's own filter at
//! `RUST_LOG=trace`, a call through `worker::Session` (say, status, end) prints no token, account
//! id, session id or ICE credential in its log, its status or its report, and once it has ended no
//! thread of it is left. One test in this binary: the thread count is the process's.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Write;
use std::sync::{Arc, Mutex};

use portos_skydive::worker::{self, Desktop, Session};
use portos_testkit::skydive::{FAKE_SECRETS, FAKE_SESSION_ID, FakeServer, PeerScript, Reply};
use serde_json::json;
use tracing_subscriber::util::SubscriberInitExt;

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
use call::LIMIT;

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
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

fn ice_credentials(sdp: &str) -> Vec<String> {
    let found: Vec<String> = sdp
        .lines()
        .filter_map(|l| l.trim().strip_prefix("a=ice-ufrag:").or_else(|| l.trim().strip_prefix("a=ice-pwd:")))
        .map(str::to_owned)
        .collect();
    assert!(found.len() >= 2 && found.iter().all(|v| v.len() >= 4), "no ICE credentials found");
    found
}

#[test]
fn a_traced_call_leaks_no_secret_and_no_thread() {
    let capture = Capture::default();
    let writer = capture.clone();
    let spec = portos_skydive_transport::log::spec_from(None, Some("trace".into()));
    portos_skydive_transport::log::subscriber(&spec, move || writer.clone()).try_init().unwrap();

    let profile = portos_skydive_transport::Profile::macos_recorded().unwrap();
    let init = profile.first_run_init(7);
    let history = profile.session_body(&init)["history"].clone();
    let created = json!({"type": "session.created", "event_id": "event_abcdefghijklmnopqrstu", "session": {
        "id": FAKE_SESSION_ID, "state_revision": 0, "window_index": 0, "history": history, "computer": {"platform": "windows"}}});
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let server =
        runtime.block_on(FakeServer::start(vec![Reply::Answer(PeerScript { session_created: Some(created), ..PeerScript::default() })]));
    let url = server.url.clone();
    let session = Session::new(
        Box::new(move || {
            let mut deps = call::deps(&url).0;
            deps.init = init.clone();
            Ok(deps)
        }),
        Box::new(Interactive),
    );

    session.say("hi".into()).unwrap();
    let open = session.status();
    let report = session.end().expect("a call was running");
    let idle = session.status();
    drop(session);
    assert_eq!(worker::unjoined_threads(), 0, "every thread of the call was joined");

    let output = String::from_utf8_lossy(&capture.0.lock().unwrap()).into_owned();
    let everything = format!("{output}\n{open:?}\n{}\n{idle:?}\n{}\n{report:?}", open.to_json(), idle.to_json());
    assert_eq!(output.matches("skydive session ended: ").count(), 1, "one end line in {} bytes of log", output.len());
    let posted: serde_json::Value = serde_json::from_slice(&server.requests()[0].body).unwrap();
    let mut ice = ice_credentials(posted["transport"]["sdp"].as_str().unwrap());
    ice.extend(ice_credentials(&server.peers.lock().unwrap()[0].answer));
    for secret in FAKE_SECRETS.into_iter().chain(["Bearer"]).chain(ice.iter().map(String::as_str)) {
        assert!(!everything.contains(secret), "a secret leaked: {}", &secret[..secret.len().min(3)]);
    }
    drop(server);
    runtime.shutdown_timeout(LIMIT);
}
