//! G2 against the real Skydive server: the M2 driver (`worker::Session`, synthetic video, the
//! executor on a `FakeSink`) says "press the letter a" and waits for the model to press it.
//!
//! Needs the network and a Codex sign-in (`$CODEX_HOME/auth.json` or `~/.codex/auth.json`) whose
//! account may use Skydive, as the transport's live smoke does. Returns at once unless
//! `PORTOS_SKYDIVE_LIVE=1`. Run by hand:
//!
//! ```text
//! PORTOS_SKYDIVE_LIVE=1 cargo test -p portos-skydive --test live_m2 -- --ignored --nocapture
//! ```
//!
//! Prints types, counts and latencies only (never a token, header value, account id or session
//! id), and asserts that what it printed and logged holds none of them (I13).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use portos_skydive::worker::{self, Desktop, Session};
use portos_skydive_core::metrics::{EDGES_MS, Histogram};
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::wire::types::ResultStatus;
use portos_skydive_input::fake::{SinkEvent, SinkLog};
use portos_skydive_session::edge::MediaLane;
use portos_skydive_session::session::{SessionDeps, SessionReport};
use portos_skydive_transport::str0m_transport::Str0mConfig;
use portos_skydive_transport::{AuthFile, CredentialSource, Profile};
use tracing_subscriber::util::SubscriberInitExt;

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;

/// How long the model has to press the key, and the result to go out.
const MODEL_LIMIT: Duration = Duration::from_secs(90);
/// How often the waits look again (a poll interval inside a deadline loop).
const POLL: Duration = Duration::from_millis(20);
/// The A key's virtual-key code.
const VK_A: u16 = 0x41;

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

/// Whether the sink typed or pressed `a`.
fn pressed_a(log: &SinkLog) -> bool {
    log.input_events().iter().any(|e| match e {
        SinkEvent::Char(c, _) => c.eq_ignore_ascii_case(&'a'),
        SinkEvent::Key(k, true) => k.vk == VK_A,
        SinkEvent::Text(t) => t.eq_ignore_ascii_case("a"),
        _ => false,
    })
}

/// The bucket edge (ms) at `rank` (0-based) of `h`, or `"> last edge"` for the last bucket.
fn bucket_at(h: &Histogram, rank: u64) -> String {
    let mut seen = 0;
    for (i, n) in h.buckets.iter().enumerate() {
        seen += u64::from(*n);
        if seen > rank {
            return EDGES_MS.get(i).map_or_else(|| format!("> {} ms", EDGES_MS[EDGES_MS.len() - 1]), |e| format!("<= {e} ms"));
        }
    }
    "none".into()
}

fn median(h: &Histogram) -> String {
    if h.count() == 0 { "none".into() } else { bucket_at(h, (h.count() - 1) / 2) }
}

fn max(h: &Histogram) -> String {
    if h.count() == 0 { "none".into() } else { bucket_at(h, h.count() - 1) }
}

fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(POLL);
    }
    true
}

#[test]
#[ignore = "opens a real Skydive session: needs the network and a Codex sign-in"]
fn live_the_model_presses_a() {
    if std::env::var("PORTOS_SKYDIVE_LIVE").as_deref() != Ok("1") {
        eprintln!("skipped: set PORTOS_SKYDIVE_LIVE=1 to open a real session");
        return;
    }
    let logs = Capture::default();
    let writer = logs.clone();
    let spec = portos_skydive_transport::log::spec_from(None, Some("info".into()));
    portos_skydive_transport::log::subscriber(&spec, move || writer.clone()).try_init().unwrap();

    let credentials = Arc::new(AuthFile::discover().unwrap());
    let profile = Profile::macos_recorded().unwrap();
    let (input, log) = call::fake_input();
    let deps = SessionDeps {
        overlay: None,
        output: portos_skydive_session::session::OutputOptions::default(),
        init: profile.first_run_init(profile.template_init().history.number),
        store: portos_skydive_session::edge::StoreStart::memory(),
        media: Box::new(MediaLane::synthetic(profile.screen)),
        transport: Str0mConfig::from_profile(&profile),
        profile,
        credentials: Arc::clone(&credentials) as Arc<dyn CredentialSource>,
        quiet: QuietPeriods::default(),
        slow_action_threshold_ms: portos_skydive_session::latency::DEFAULT_SLOW_ACTION_MS,
        hooks: Box::new(portos_skydive_session::edge::hooks::NoHooks),
        desktop: Box::new(portos_skydive_session::edge::desktop::NoDesktop),
        input,
        audio: None,
    };
    let deps = Mutex::new(Some(deps));
    let session = Session::new(Box::new(move || Ok(deps.lock().unwrap().take().expect("one call"))), Box::new(Interactive));

    let started = Instant::now();
    let said = session.say("press the letter a".into());
    let succeeded = || session.status().session.map_or(0, |s| s.transport.results_succeeded);
    let pressed = said.is_ok() && wait_until(MODEL_LIMIT, || pressed_a(&log));
    let pressed_after = started.elapsed();
    // Its `computer.command.results`, `succeeded`, goes on the link on a tick after the press.
    let answered = pressed && wait_until(MODEL_LIMIT, || succeeded() >= 1);
    let report = session.end();
    drop(session);

    let report = report.expect("a call was running");
    let mut lines = vec![
        format!("say: {:?}", said.as_ref().map_err(|e| e.code)),
        format!("pressed a: {pressed} after {pressed_after:?}; succeeded result sent: {answered}"),
        format!("sink event types: {:?}", log.input_events().iter().map(event_type).collect::<Vec<_>>()),
    ];
    let succeeded = summary(&report, &mut lines);
    let out = lines.join("\n");
    println!("{out}");
    assert_eq!(worker::unjoined_threads(), 0, "every thread of the call was joined");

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
    assert!(said.is_ok() && pressed && answered, "the model pressed a and its result went out");
    assert!(succeeded >= 1, "a command succeeded");
    assert!(report.session_id.is_some(), "an established session's id was scanned for");
}

fn event_type(e: &SinkEvent) -> &'static str {
    match e {
        SinkEvent::Move(_) => "move",
        SinkEvent::Button(..) => "button",
        SinkEvent::Wheel(..) => "wheel",
        SinkEvent::Key(..) => "key",
        SinkEvent::Char(..) => "char",
        SinkEvent::Text(_) => "text",
        SinkEvent::Pause(_) => "pause",
    }
}

/// The report's types, counts and latencies, as lines; the commands that succeeded.
fn summary(report: &SessionReport, lines: &mut Vec<String>) -> u64 {
    let t = report.transport;
    lines.push(format!("close: {:?}", report.close_reason));
    lines.push(format!(
        "texts sent {} (succeeded results {}), history frames sent {} (missing {}), after close {}",
        t.texts_sent, t.results_succeeded, t.frames_sent, t.frames_missing, t.after_close
    ));
    lines.push(format!("video frames sent {}, dropped {}", report.media.frames_sent, report.media.frames_dropped));
    let Some(lr) = &report.loop_report else {
        lines.push("the loop panicked".into());
        return 0;
    };
    let m = lr.schedule.metrics();
    let statuses = [ResultStatus::Succeeded, ResultStatus::Failed, ResultStatus::Skipped, ResultStatus::Interrupted];
    let by: Vec<(&str, u64)> = statuses.iter().map(|s| (s.as_str(), m.results.by_status(*s))).collect();
    lines.push(format!("results by status: {by:?}"));
    lines.push(format!("memory acks: {}, rejections: {:?}, inputs by source: {:?}", m.memory_acks, m.rejections, m.inputs));
    lines.push(format!("command -> result: median {}, over {} commands", median(&m.command_latency), m.command_latency.count()));
    lines.push(format!("memory ack: max {}, over {} acks", max(&m.ack_latency), m.ack_latency.count()));
    lines.push(format!("ticks {}, late {}, overruns {}", lr.stats.ticks, lr.stats.late_ticks, m.overruns));
    m.results.by_status(ResultStatus::Succeeded)
}
