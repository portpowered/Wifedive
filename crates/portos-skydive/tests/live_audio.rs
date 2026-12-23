//! Voice against the real Skydive server (wire Task 24b): spoken requests go up from a WAV replay
//! (Windows speech synthesis, made at run time).
//!
//! **The server is uplink-only.** Skydive sends no audio back (the reference recordings and the
//! wifedive notes: the model does not speak; it acts). What the user said reaches the client as a
//! `memory.update` holding a task with `source: "spoken_summary"`, which the client acknowledges
//! (`memory.updated`). There is no barge-in event either: a voice barge-in is spoken input arriving
//! that way while a task runs. So:
//!
//! - `live_audio_spoken_question`: a spoken question; asserts a `spoken_summary` memory update
//!   comes, and prints the time from the end of the speech to it.
//! - `live_audio_barge_in`: a spoken request for a long task; once its commands are running, a
//!   second spoken request. Asserts the spoken update; prints what the server did with the running
//!   task (a `computer.stop`, more batches). Desktop-driving barge-in variants are Task 24c's.
//!
//! Both assert that no audio came down (the link's RTP from any SSRC, the audio track, the down
//! lane): the expected state, checked so a change on the server's side is noticed.
//!
//! Needs the network and a Codex sign-in (`$CODEX_HOME/auth.json` or `~/.codex/auth.json`), as
//! `live_m2` does. Returns at once unless `PORTOS_SKYDIVE_LIVE_AUDIO=1`. Run by hand:
//!
//! ```text
//! PORTOS_SKYDIVE_LIVE_AUDIO=1 cargo test -p portos-skydive --test live_audio -- --ignored --nocapture --test-threads 1
//! ```
//!
//! Prints timings and counts only (never a token, header value, account id or session id) and
//! asserts that what it printed and logged holds none of them, the session id the server gave
//! included (I13).
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use g3::voice::{Mouth, speech, voice};
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_input::fake::SinkLog;
use portos_skydive_session::edge::MediaLane;
use portos_skydive_session::edge::transport::ServerCounts;
use portos_skydive_session::session::{Session, SessionDeps, SessionHandle, unjoined_threads};
use portos_skydive_transport::str0m_transport::Str0mConfig;
use portos_skydive_transport::{AuthFile, CredentialSource, Profile};
use tracing_subscriber::util::SubscriberInitExt;

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
mod g3;

/// A poll interval inside the deadline loops.
const POLL: Duration = Duration::from_millis(10);
const OPEN_LIMIT: Duration = Duration::from_secs(30);
/// From the end of the speech to the server's spoken update.
const HEARD_LIMIT: Duration = Duration::from_secs(30);
/// From the first request to its first command batch.
const TASK_LIMIT: Duration = Duration::from_secs(90);
/// After the second request: how long the server's reaction is watched.
const WATCH: Duration = Duration::from_secs(20);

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

/// A live call with the voice up; the session opened.
struct Call {
    session: SessionHandle,
    mouth: Mouth,
    credentials: Arc<AuthFile>,
    sink: SinkLog,
    lines: Vec<String>,
}

fn call() -> Call {
    let credentials = Arc::new(AuthFile::discover().unwrap());
    let profile = Profile::macos_recorded().unwrap();
    let (live, mouth) = voice();
    let (input, sink) = call::fake_input();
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
        input,
        hooks: Box::new(portos_skydive_session::edge::hooks::NoHooks),
        desktop: Box::new(portos_skydive_session::edge::desktop::NoDesktop),
        audio: Some(Box::new(live)),
    };
    let session = Session::start(deps).unwrap();
    let deadline = Instant::now() + OPEN_LIMIT;
    while session.status().phase != Phase::Open {
        let s = session.status();
        assert!(Instant::now() < deadline && !s.ended, "the session did not open: {:?} {:?}", s.phase, s.reason);
        std::thread::sleep(POLL);
    }
    Call { session, mouth, credentials, sink, lines: Vec::new() }
}

impl Call {
    /// Speaks `clip`; when the speech ends (it started to go out, plus its length).
    fn say(&self, clip: Vec<f32>) -> Instant {
        self.mouth.speak(clip).1
    }

    fn server(&self) -> ServerCounts {
        self.session.status().transport.server
    }

    /// When `done` first held, within `limit`: looked at once at least, so a zero `limit` still
    /// sees what has already come.
    fn until(&self, limit: Duration, done: impl Fn(&ServerCounts) -> bool) -> Option<Instant> {
        let deadline = Instant::now() + limit;
        loop {
            if done(&self.server()) {
                return Some(Instant::now());
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(POLL);
        }
    }

    fn note(&mut self, line: String) {
        println!("{line}");
        self.lines.push(line);
    }

    fn counts(&mut self) {
        let status = self.session.status();
        let (s, c) = (status.transport.server, status.audio.expect("the session has audio").counts);
        self.note(format!(
            "server: memory updates {} (spoken {}), command batches {} (with a stop {}); client: texts sent {}, \
             results succeeded {}, input events {}; audio: sent {} received {}",
            s.memory_updates,
            s.spoken_updates,
            s.command_batches,
            s.stop_batches,
            status.transport.texts_sent,
            status.transport.results_succeeded,
            self.sink.input_events().len(),
            c.sent,
            c.received
        ));
    }

    /// Ends the call: no audio came down, every thread joined, and nothing secret in what was
    /// printed or logged.
    fn end(mut self, logs: &Capture) {
        self.counts();
        let Self { session, credentials, mut lines, .. } = self;
        let report = session.stop();
        let (link, audio) = (report.link, report.audio.expect("the session had audio"));
        let line = format!(
            "downlink: RTP packets (any SSRC) {}, audio track {}, down lane {}; uplink audio packets {}",
            link.rtp_packets_received, link.audio_packets_received, audio.counts.received, link.audio_packets_sent
        );
        println!("{line}");
        lines.push(line);
        assert_eq!(unjoined_threads(), 0, "every thread of the call was joined");
        let creds = credentials.current().unwrap();
        let session_id = report.session_id.expect("the answer gave a session id");
        let everything = format!("{}\n{}", lines.join("\n"), String::from_utf8_lossy(&logs.0.lock().unwrap()));
        let secrets =
            [("token", creds.access_token.expose()), ("account id", creds.account_id.expose()), ("session id", session_id.expose())];
        for (name, secret) in secrets {
            assert!(!everything.contains(secret), "the {name} leaked into the output");
        }
        assert!(!everything.contains("Bearer"), "a header leaked into the output");
        // The server sends no audio (uplink-only): if that changes, this is where it shows.
        assert_eq!(
            (link.rtp_packets_received, link.audio_packets_received, audio.counts.received),
            (0, 0, 0),
            "audio came down: the server is no longer uplink-only"
        );
        assert!(link.audio_packets_sent > 0, "the voice went up");
    }
}

/// The log through the worker's filter; `None` (the test returns) unless the opt-in is set.
fn opt_in() -> Option<(Capture, tempfile::TempDir)> {
    if std::env::var("PORTOS_SKYDIVE_LIVE_AUDIO").as_deref() != Ok("1") {
        eprintln!("skipped: set PORTOS_SKYDIVE_LIVE_AUDIO=1 (opens a real session)");
        return None;
    }
    let logs = Capture::default();
    let writer = logs.clone();
    let spec = portos_skydive_transport::log::spec_from(None, Some("info".into()));
    portos_skydive_transport::log::subscriber(&spec, move || writer.clone()).try_init().unwrap();
    Some((logs, tempfile::tempdir().unwrap()))
}

/// Signed milliseconds from `from` to `to`.
fn ms(from: Instant, to: Instant) -> i128 {
    match to.checked_duration_since(from) {
        Some(d) => d.as_millis().cast_signed(),
        None => -from.duration_since(to).as_millis().cast_signed(),
    }
}

#[test]
#[ignore = "opens a real Skydive session: PORTOS_SKYDIVE_LIVE_AUDIO=1"]
fn live_audio_spoken_question() {
    let Some((logs, dir)) = opt_in() else { return };
    let question = speech(dir.path(), "question", "What is the capital of France?");
    let mut c = call();
    let before = c.server().spoken_updates;
    let spoken = c.say(question);
    let heard = c.until(spoken.saturating_duration_since(Instant::now()) + HEARD_LIMIT, |s| s.spoken_updates > before);
    let line = heard.map_or_else(|| "none".into(), |at| format!("{} ms", ms(spoken, at)));
    c.note(format!("speech end to the spoken memory update: {line}"));
    c.end(&logs);
    assert!(heard.is_some(), "no spoken_summary memory update within {HEARD_LIMIT:?} of the speech's end");
}

#[test]
#[ignore = "opens a real Skydive session: PORTOS_SKYDIVE_LIVE_AUDIO=1"]
fn live_audio_barge_in() {
    let Some((logs, dir)) = opt_in() else { return };
    let first = speech(dir.path(), "first", "Please type the whole alphabet, one letter at a time, pressing each key on its own.");
    let second = speech(dir.path(), "second", "Stop. Stop typing, and do nothing more.");
    let mut c = call();
    let first_end = c.say(first);
    let running = c.until(TASK_LIMIT, |s| s.command_batches > 0);
    let Some(running) = running else {
        c.note("the first request brought no command batch".into());
        c.end(&logs);
        panic!("no command batch within {TASK_LIMIT:?} of the first request (see the counts above)");
    };
    let at_cut_in = c.server();
    let events_before = c.sink.input_events().len();
    let second_end = c.say(second);
    let heard =
        c.until(second_end.saturating_duration_since(Instant::now()) + HEARD_LIMIT, |s| s.spoken_updates > at_cut_in.spoken_updates);
    let stop = c.until((second_end + WATCH).saturating_duration_since(Instant::now()), |s| s.stop_batches > at_cut_in.stop_batches);
    // Watch the rest of the window: does the task keep going?
    let watch_end = second_end + WATCH;
    while Instant::now() < watch_end {
        std::thread::sleep(POLL);
    }
    let after = c.server();
    let show = |at: Option<Instant>| at.map_or_else(|| "none".into(), |at| format!("{} ms", ms(second_end, at)));
    c.note(format!(
        "first request end to its first batch: {} ms; batches before the cut-in {}",
        ms(first_end, running),
        at_cut_in.command_batches
    ));
    c.note(format!("second request end to: its spoken memory update {}; a computer.stop {}", show(heard), show(stop)));
    c.note(format!(
        "within {WATCH:?} of the second request: command batches +{}, stops +{}, spoken updates +{}, input events +{}",
        after.command_batches - at_cut_in.command_batches,
        after.stop_batches - at_cut_in.stop_batches,
        after.spoken_updates - at_cut_in.spoken_updates,
        c.sink.input_events().len() - events_before
    ));
    c.end(&logs);
    // The one run so far (2026-12-16) also saw a `computer.stop` batch; printed above, not asserted.
    assert!(heard.is_some(), "the second request reached the server as a spoken memory update");
}
