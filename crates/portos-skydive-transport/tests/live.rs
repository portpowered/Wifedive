//! M1 against the real Skydive server: the go/no-go for str0m.
//!
//! Needs the network and a Codex sign-in (`$CODEX_HOME/auth.json` or
//! `~/.codex/auth.json`) whose account may use Skydive. Opens one real
//! session and closes it. Returns at once unless `PORTOS_SKYDIVE_LIVE=1`.
//! Run by hand:
//!
//! ```text
//! PORTOS_SKYDIVE_LIVE=1 cargo test -p portos-skydive-transport --test live -- --ignored --nocapture
//! ```
//!
//! Prints timings, counters and event types only, and asserts that what it
//! printed (and logged) holds no token, account id or session id.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Write;
use std::sync::{Arc, Mutex};

use portos_skydive_transport::connect::{M1Options, run_m1};
use portos_skydive_transport::str0m_transport::Str0mConfig;
use portos_skydive_transport::{AuthFile, CredentialSource, Profile, SignallingClient};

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
#[ignore = "opens a real Skydive session: needs the network and a Codex sign-in"]
async fn a_real_session_is_established_and_closed() {
    if std::env::var("PORTOS_SKYDIVE_LIVE").as_deref() != Ok("1") {
        eprintln!("skipped: set PORTOS_SKYDIVE_LIVE=1 to open a real session");
        return;
    }
    let logs = Capture::default();
    let writer = logs.clone();
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::new("info")).with_writer(move || writer.clone()).init();

    let profile = Profile::macos_recorded().unwrap();
    let init = profile.first_run_init(profile.template_init().history.number);
    let config = Str0mConfig::from_profile(&profile);
    let credentials = AuthFile::discover().unwrap();
    let client = SignallingClient::new(profile).unwrap();
    let report = run_m1(&client, &credentials, config, &init, M1Options::default()).await.unwrap();

    let mut out = String::new();
    let mut line = |text: String| {
        println!("{text}");
        out.push_str(&text);
        out.push('\n');
    };
    line(format!("timings: {}", report.timings));
    line(format!("all stamps: {:?}", report.timings));
    line(format!("offer -> answer: {:?}", report.offer_to_answer));
    line(format!("answer -> connected: {:?}", report.answer_to_connected));
    line(format!("answer -> data channel open: {:?}", report.answer_to_data_channel_open));
    line(format!("data channel open -> session.created: {:?}", report.data_channel_open_to_session_created));
    line(format!("session.close -> session.closed: {:?}", report.close_to_closed));
    line(format!("server events: {:?}", report.server_events));
    line(format!("outcome reason: {:?}", report.error.as_ref().map(portos_skydive_transport::SkydiveError::reason)));
    let stage =
        report.error.as_ref().and_then(|e| e.to_rpc_error().data.and_then(|d| d.get("stage").and_then(|v| v.as_str().map(str::to_owned))));
    line(format!("failed stage: {stage:?}"));
    line(format!("answer shape: {:?}", report.answer_shape));
    line(format!("stats: {:?}", report.stats));

    let creds = credentials.current().unwrap();
    let everything = format!("{out}\n{}", String::from_utf8_lossy(&logs.0.lock().unwrap()));
    for (name, secret) in [("token", creds.access_token.expose()), ("account id", creds.account_id.expose())] {
        assert!(!everything.contains(secret), "the {name} leaked into the output");
    }
    // The session id the server gave, if it gave one (real ones start `rtc_u`), and the auth scheme.
    if let Some(id) = &report.session_id {
        assert!(!everything.contains(id.expose()), "the session id leaked into the output");
    }
    assert!(!everything.contains("Bearer"), "a header leaked into the output");
    assert!(
        report.session_established(),
        "{:?} {:?}",
        report.error.as_ref().map(portos_skydive_transport::SkydiveError::reason),
        report.closed
    );
    assert!(report.session_id.is_some(), "an established session's id was scanned for");
}
