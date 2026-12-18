//! I13: with the worker's own filter (`log::subscriber`) and `RUST_LOG=trace`,
//! a whole M1 run against the fake server prints no token, account id,
//! session id or ICE credential, and logs the one `skydive connect:` timing
//! line. str0m at debug or trace (and `is` at debug) print STUN usernames and
//! the ICE credentials: the filter holds them at info whatever the spec says,
//! which is why `skydive-connect --trace` (no cap) warns to keep its output
//! out of reports.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Write;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};

use portos_skydive_transport::connect::{M1Options, run_m1};
use portos_skydive_transport::str0m_transport::Str0mConfig;
use portos_skydive_transport::{FakeCredentials, Profile, SignallingClient};
use portos_testkit::skydive::{FAKE_SECRETS, FakeServer, PeerScript as Script, Reply};
use serde_json::json;
use tracing_subscriber::util::SubscriberInitExt;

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

#[tokio::test(flavor = "multi_thread")]
async fn a_traced_run_leaks_no_secret() {
    let capture = Capture::default();
    let writer = capture.clone();
    // `RUST_LOG=trace`, what a user sets to see everything, through the worker's own filter,
    // installed as the worker installs it (`try_init`, which also bridges the `log` crate).
    let spec = portos_skydive_transport::log::spec_from(None, Some("trace".into()));
    portos_skydive_transport::log::subscriber(&spec, move || writer.clone()).try_init().unwrap();

    let profile = Profile::macos_recorded().unwrap();
    let init = profile.first_run_init(7);
    let history = profile.session_body(&init)["history"].clone();
    let created = json!({"type": "session.created", "event_id": "event_abcdefghijklmnopqrstu", "session": {
        "id": "sess_fake", "state_revision": 0, "window_index": 0, "history": history, "computer": {"platform": "macos"}}});
    let server = FakeServer::start(vec![Reply::Answer(Script { session_created: Some(created), ..Script::default() })]).await;
    let mut client_profile = profile.clone();
    client_profile.endpoint.clone_from(&server.url);
    let client = SignallingClient::new(client_profile).unwrap();
    let mut config = Str0mConfig::from_profile(&profile);
    config.host = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let options = M1Options { linger: std::time::Duration::from_millis(100), ..M1Options::default() };
    let report = run_m1(&client, &FakeCredentials::dummy(), config, &init, options).await.unwrap();
    assert!(report.session_established(), "{report:?}");

    let output = String::from_utf8_lossy(&capture.0.lock().unwrap()).into_owned();
    let everything = format!("{output}\n{report:?}");
    assert!(output.contains("skydive connect: post="), "no timing line in {} bytes of log", output.len());
    assert_eq!(output.matches("skydive connect:").count(), 1);
    // The filter let the verbose levels through: a debug or trace line from a target the cap does
    // not hold, so the scan below ran over a really traced run.
    let verbose: Vec<&str> = output
        .lines()
        .filter_map(|l| l.split_once(" DEBUG ").or_else(|| l.split_once(" TRACE ")).map(|(_, rest)| rest))
        .filter_map(|rest| rest.split_once(':').map(|(target, _)| target.trim()))
        .filter(|target| !portos_skydive_transport::log::is_capped(target))
        .collect();
    assert!(!verbose.is_empty(), "no debug or trace line from an uncapped target in {} bytes of log", output.len());
    // The ICE credentials of both sides: the offer's, read back from what was posted, and the
    // answer's, from the fake server's peer.
    let posted: serde_json::Value = serde_json::from_slice(&server.requests()[0].body).unwrap();
    let offer = posted["transport"]["sdp"].as_str().unwrap().to_owned();
    let answer = server.peers.lock().unwrap()[0].answer.clone();
    let mut ice = Vec::new();
    for (side, sdp) in [("offer", &offer), ("answer", &answer)] {
        let found: Vec<String> = sdp
            .lines()
            .filter_map(|l| l.trim().strip_prefix("a=ice-ufrag:").or_else(|| l.trim().strip_prefix("a=ice-pwd:")))
            .map(str::to_owned)
            .collect();
        assert!(found.len() >= 2 && found.iter().all(|v| v.len() >= 4), "no ICE credentials found in the {side}");
        ice.extend(found);
    }
    for secret in FAKE_SECRETS.into_iter().chain(["Bearer"]).chain(ice.iter().map(String::as_str)) {
        assert!(!everything.contains(secret), "a secret leaked: {}", &secret[..secret.len().min(3)]);
    }
}
