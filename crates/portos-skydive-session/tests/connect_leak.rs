//! I13: with the worker's own filter (`log::subscriber`) at `RUST_LOG=trace`, a whole session through
//! the driver (connect, open, say, stop) logs its one `skydive connect:` timing line and its end, and
//! neither the log nor the status and report print a token, an account id, the session id or an
//! ICE credential of either side.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_session::edge::MediaLane;
use portos_skydive_session::session::{Session, SessionDeps};
use portos_skydive_transport::{FakeCredentials, Profile};
use portos_testkit::skydive::{FAKE_SECRETS, FAKE_SESSION_ID, FakeServer, PeerScript, Reply};
use serde_json::json;
use tracing_subscriber::util::SubscriberInitExt;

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

/// The ICE credentials in `sdp`.
fn ice_credentials(side: &str, sdp: &str) -> Vec<String> {
    let found: Vec<String> = sdp
        .lines()
        .filter_map(|l| l.trim().strip_prefix("a=ice-ufrag:").or_else(|| l.trim().strip_prefix("a=ice-pwd:")))
        .map(str::to_owned)
        .collect();
    assert!(found.len() >= 2 && found.iter().all(|v| v.len() >= 4), "no ICE credentials found in the {side}");
    found
}

#[test]
fn a_traced_session_leaks_no_secret() {
    let capture = Capture::default();
    let writer = capture.clone();
    // `RUST_LOG=trace` through the worker's own filter, installed as the worker installs it.
    let spec = portos_skydive_transport::log::spec_from(None, Some("trace".into()));
    portos_skydive_transport::log::subscriber(&spec, move || writer.clone()).try_init().unwrap();

    let mut profile = Profile::macos_recorded().unwrap();
    let init = profile.first_run_init(7);
    let history = profile.session_body(&init)["history"].clone();
    let created = json!({"type": "session.created", "event_id": "event_abcdefghijklmnopqrstu", "session": {
        "id": FAKE_SESSION_ID, "state_revision": 0, "window_index": 0, "history": history, "computer": {"platform": "windows"}}});
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let server =
        runtime.block_on(FakeServer::start(vec![Reply::Answer(PeerScript { session_created: Some(created), ..PeerScript::default() })]));
    profile.endpoint.clone_from(&server.url);
    let deps = SessionDeps {
        overlay: Some(Box::<portos_skydive_session::edge::overlay::FakeOverlay>::default()),
        output: portos_skydive_session::session::OutputOptions::default(),
        transport: call::transport(&profile),
        input: call::fake_input().0,
        media: Box::new(MediaLane::synthetic(profile.screen)),
        profile,
        credentials: Arc::new(FakeCredentials::dummy()),
        init,
        store: portos_skydive_session::edge::StoreStart::memory(),
        quiet: QuietPeriods::default(),
        slow_action_threshold_ms: portos_skydive_session::latency::DEFAULT_SLOW_ACTION_MS,
        hooks: Box::new(portos_skydive_session::edge::hooks::NoHooks),
        desktop: Box::new(portos_skydive_session::edge::desktop::NoDesktop),
        audio: None,
    };

    let session = Session::start(deps).unwrap();
    let deadline = Instant::now() + LIMIT;
    while session.status().phase != Phase::Open {
        assert!(Instant::now() < deadline && !session.status().ended, "the session did not open: {:?}", session.status());
        std::thread::sleep(Duration::from_millis(2)); // a poll interval inside a deadline loop
    }
    session.say("hi".into(), TextSource::Typed).unwrap();
    let status = session.status();
    let report = session.stop();
    assert_eq!(report.close_reason, Some(CloseReason::UserStop), "{report:?}");
    let session_id = report.session_id.as_ref().map(portos_skydive_transport::credentials::Secret::expose);
    assert_eq!(session_id, Some(FAKE_SESSION_ID), "the report keeps the id, for a leak scan");

    let output = String::from_utf8_lossy(&capture.0.lock().unwrap()).into_owned();
    let everything = format!("{output}\n{status:?}\n{report:?}");
    assert_eq!(output.matches("skydive connect: post=").count(), 1, "one timing line in {} bytes of log", output.len());
    assert_eq!(output.matches("skydive session ended: ").count(), 1, "one end line in {} bytes of log", output.len());
    // The filter let the verbose levels through, so the scan ran over a really traced run.
    let verbose = output
        .lines()
        .filter_map(|l| l.split_once(" DEBUG ").or_else(|| l.split_once(" TRACE ")).map(|(_, rest)| rest))
        .filter_map(|rest| rest.split_once(':').map(|(target, _)| target.trim()))
        .any(|target| !portos_skydive_transport::log::is_capped(target));
    assert!(verbose, "no debug or trace line from an uncapped target in {} bytes of log", output.len());

    let posted: serde_json::Value = serde_json::from_slice(&server.requests()[0].body).unwrap();
    let mut ice = ice_credentials("offer", posted["transport"]["sdp"].as_str().unwrap());
    ice.extend(ice_credentials("answer", &server.peers.lock().unwrap()[0].answer));
    for secret in FAKE_SECRETS.into_iter().chain(["Bearer"]).chain(ice.iter().map(String::as_str)) {
        assert!(!everything.contains(secret), "a secret leaked: {}", &secret[..secret.len().min(3)]);
    }
    drop(server);
    runtime.shutdown_timeout(LIMIT);
}
