//! Wire Task 18 against the real Skydive server: a 10 s session made as the worker makes one
//! (`deps::session_deps` with the default settings and the primary display granted, captured and encoded by
//! the real lane; the real input hooks). It only sends the screen: the executor is swapped for one
//! on a `FakeSink` and the session watch for none, so nothing the model asks reaches the real
//! mouse or keyboard. Every frame's STIME
//! must be its capture mark (I8), and the server must send no `error`.
//!
//! **It sends this computer's real screen to the server**, so it is run by hand only, by the
//! owner of the screen and the sign-in. Needs Windows, a display and a GPU H.264 encoder, the
//! network, and a Codex sign-in (`$CODEX_HOME/auth.json` or `~/.codex/auth.json`) whose account
//! may use Skydive. Returns at once unless `PORTOS_SKYDIVE_LIVE=1`:
//!
//! ```text
//! PORTOS_SKYDIVE_LIVE=1 cargo test -p portos-skydive --test live_capture -- --ignored --nocapture
//! ```
//!
//! What to look for: the test passes; `marks N matched STIME of M frames` with N = M less the
//! stale frames (frames of a display already replaced go out without a mark); `server errors 0`;
//! the printed drop rate (frames the link could not take, over all frames) and the capture to
//! link latencies. It prints types, counts, the drop rate and latencies only (never a token,
//! header, account id, session id or the server's close reason), and checks, before it prints,
//! that neither its output nor the log holds the token, the account id or the session id the
//! server sent (I13).

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::significant_drop_tightening)]

use std::collections::HashMap;
use std::io::Write;
use std::sync::mpsc::{TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use portos_skydive::{DisplayChoice, SkydiveConfig};
use portos_skydive::{deps, worker};
use portos_skydive_core::input::InputKind;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::InputEpoch;
use portos_skydive_input::executor::{Config, FixedMap};
use portos_skydive_input::fake::FakeSink;
use portos_skydive_media::clock::MonoTime;
use portos_skydive_media::nal;
use portos_skydive_media::stime::Stime;
use portos_skydive_session::edge::desktop::NoDesktop;
use portos_skydive_session::edge::input::SinkLane;
use portos_skydive_session::edge::{MediaCtx, MediaStart};
use portos_skydive_session::rings::{InRing, Policy, Stamped};
use portos_skydive_session::session::{Session, SessionReport};
use portos_skydive_transport::CredentialSource;
use portos_skydive_transport::profile::Size;
use portos_skydive_transport::transport::Outbound;
use tracing_subscriber::util::SubscriberInitExt;

/// How long the session runs once open.
const RUN: Duration = Duration::from_secs(10);
/// How long the real connect may take.
const CONNECT_LIMIT: Duration = Duration::from_secs(30);
/// How often the waits and the tap look again (a poll interval inside a deadline loop).
const POLL: Duration = Duration::from_millis(1);
/// The tap's own link and ring: deep enough that the tap never drops what the lane sent.
const TAP_LINK: usize = 64;
const TAP_RING: usize = 4096;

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

/// What the tap saw go from the lane to the link and the loop.
#[derive(Debug, Default)]
struct Seen {
    /// Each frame's STIME: capture time (µs) to NTP ms.
    frames: HashMap<u64, u64>,
    frames_without_stime: u64,
    /// Each mark: capture time (µs) and NTP ms.
    marks: Vec<(u64, u64)>,
    display_epochs: u64,
    /// Capture to the link's queue, in µs.
    latencies_us: Vec<u64>,
    /// Frames the real link was too full to take from the tap.
    tap_drops: u64,
}

/// The real lane, with its frames and marks recorded on their way, unchanged.
struct Tap {
    inner: Box<dyn MediaStart>,
    seen: Arc<Mutex<Seen>>,
}

impl MediaStart for Tap {
    fn sizes(&self) -> (Size, Size) {
        self.inner.sizes()
    }

    fn start(self: Box<Self>, ctx: MediaCtx) -> std::io::Result<JoinHandle<()>> {
        let Self { inner, seen } = *self;
        let (real_link, real_marks) = (ctx.link.clone(), ctx.marks.clone());
        let (link, link_rx) = sync_channel(TAP_LINK);
        let (marks, mut ring) = InRing::new(TAP_RING, 0, Policy::Fail, Arc::clone(&ctx.time));
        let lane = inner.start(MediaCtx { link, marks, ..ctx })?;
        thread::Builder::new().name("live-tap".into()).spawn(move || {
            loop {
                let ended = lane.is_finished();
                while let Ok(out) = link_rx.try_recv() {
                    let mut s = seen.lock().unwrap();
                    if let Outbound::ObservedVideo { annex_b, .. } = &out {
                        match nal::nal_units(annex_b).find_map(Stime::parse_nal) {
                            Some(st) => {
                                s.frames.insert(st.capture_us, st.ntp_ms().0);
                                let now = portos_skydive_session::clock::now().as_us();
                                s.latencies_us.push(now.saturating_sub(st.capture_us));
                            }
                            None => s.frames_without_stime += 1,
                        }
                    }
                    if let Err(TrySendError::Full(_)) = real_link.try_send(out) {
                        s.tap_drops += 1;
                    }
                }
                while let Some(Stamped { stamp, item, .. }) = ring.try_next() {
                    let mut s = seen.lock().unwrap();
                    match &item {
                        InputKind::CaptureMark(m) => s.marks.push((MonoTime(m.mono.0).as_us(), m.ntp.0)),
                        InputKind::DisplayEpoch(_) => s.display_epochs += 1,
                        _ => {}
                    }
                    let _ = real_marks.send_at(stamp, item); // the loop may be gone
                }
                if ended {
                    break;
                }
                thread::sleep(POLL);
            }
            lane.join().unwrap();
        })
    }
}

#[test]
#[ignore = "sends this computer's real screen to the real Skydive server: run by hand"]
fn live_the_real_screen_goes_out_with_its_marks() {
    if std::env::var("PORTOS_SKYDIVE_LIVE").as_deref() != Ok("1") {
        eprintln!("skipped: set PORTOS_SKYDIVE_LIVE=1 to send the real screen to a real session");
        return;
    }
    let logs = Capture::default();
    let writer = logs.clone();
    let spec = portos_skydive_transport::log::spec_from(None, Some("info".into()));
    portos_skydive_transport::log::subscriber(&spec, move || writer.clone()).try_init().unwrap();
    let _ = portos_windows_desktop::make_dpi_aware(); // as the worker does first

    // As the worker: its settings (the default ones, the real server) with the primary display granted, as the
    // screen step's tick does: without a grant a call is refused (DISPLAY_GRANT_REQUIRED).
    let granted = SkydiveConfig { display: DisplayChoice::Primary, ..SkydiveConfig::default() };
    let mut deps = deps::session_deps(&granted).expect("the primary display is captured");
    // The screen only: the model's commands go to a fake desktop, never the real one.
    let (sink, _) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap()));
    deps.input = Box::new(SinkLane { sink, maps, epoch: InputEpoch::new(), config: Config::default() });
    deps.desktop = Box::new(NoDesktop);
    let credentials = Arc::clone(&deps.credentials);
    let seen = Arc::new(Mutex::new(Seen::default()));
    deps.media = Box::new(Tap { inner: deps.media, seen: Arc::clone(&seen) });

    let session = Session::start(deps).expect("the session starts");
    let deadline = Instant::now() + CONNECT_LIMIT;
    while session.status().phase != Phase::Open && !session.status().ended && Instant::now() < deadline {
        thread::sleep(POLL);
    }
    let opened = session.status().phase == Phase::Open;
    let until = Instant::now() + RUN;
    while opened && !session.status().ended && Instant::now() < until {
        thread::sleep(POLL);
    }
    let report = session.stop();

    let seen = std::mem::take(&mut *seen.lock().unwrap());
    let out = summary(&report, &seen).join("\n");
    // Checked before anything is printed.
    let session_id = report.loop_report.as_ref().and_then(|l| l.schedule.session()).map(|s| s.session_id.as_str().to_owned());
    let everything = format!("{out}\n{}", String::from_utf8_lossy(&logs.0.lock().unwrap()));
    assert_no_secret(&everything, credentials.as_ref(), session_id.as_deref());
    println!("{out}");
    assert_eq!(worker::unjoined_threads(), 0, "every thread of the call was joined");

    assert!(opened, "the session opened");
    assert!(session_id.is_some(), "the server named the session");
    let lr = report.loop_report.as_ref().expect("the loop ended normally");
    assert_eq!(lr.counters.server_errors, 0, "the server sent no error");
    assert_eq!(report.close_reason, Some(CloseReason::UserStop), "the test ended the call, not the server");
    assert!(!seen.marks.is_empty(), "frames went out");
    assert_eq!(seen.frames_without_stime, 0, "every frame carries an STIME");
    for (us, ntp) in &seen.marks {
        assert_eq!(seen.frames.get(us), Some(ntp), "I8: the frame captured at this mark's time carries its NTP time");
    }
    let stale = usize::try_from(report.media.stale_frames).unwrap();
    assert_eq!(seen.marks.len() + stale, seen.frames.len(), "a mark for every frame sent but the stale ones, and no other");
}

/// I13: neither the output nor the log holds the token, the account id or the session id the
/// server sent (real ones start `rtc_u`).
fn assert_no_secret(everything: &str, credentials: &dyn CredentialSource, session_id: Option<&str>) {
    let creds = credentials.current().unwrap();
    for (name, secret) in [("token", creds.access_token.expose()), ("account id", creds.account_id.expose())] {
        assert!(!everything.contains(secret), "the {name} leaked into the output");
    }
    if let Some(id) = session_id {
        assert!(!everything.contains(id), "the session id leaked into the output");
    }
    for marker in ["rtc_u", "sess_", "Bearer"] {
        assert!(!everything.contains(marker), "a {marker} value leaked into the output");
    }
}

/// Types, counts, the drop rate and latencies, as lines; never an id.
fn summary(report: &SessionReport, seen: &Seen) -> Vec<String> {
    let m = report.media;
    let all = m.frames_sent + m.frames_dropped;
    #[allow(clippy::cast_precision_loss)] // counts of a 10 s call
    let rate = if all == 0 { 0.0 } else { m.frames_dropped as f64 * 100.0 / all as f64 };
    let mut lat = seen.latencies_us.clone();
    lat.sort_unstable();
    let at = |q: usize| {
        lat.get((lat.len().saturating_sub(1)) * q / 100).map_or_else(|| "none".into(), |us| format!("{}.{} ms", us / 1000, us % 1000 / 100))
    };
    let t = report.timings;
    let mut lines = vec![
        // Its kind only: the server's own reason is its text, not printed.
        format!("close: {}", close_kind(report.close_reason.as_ref())),
        format!(
            "connect: post sent {:?}, answer {:?}, ice {:?}, dtls {:?}, sctp {:?}",
            t.post_sent, t.answer_body, t.ice_connected, t.dtls_connected, t.sctp_up
        ),
        format!("frames sent {}, dropped {}, drop rate {rate:.2}%", m.frames_sent, m.frames_dropped),
        format!(
            "marks {} matched STIME of {} frames; stale frames {}, frames without STIME {}",
            seen.marks.len(),
            seen.frames.len(),
            m.stale_frames,
            seen.frames_without_stime
        ),
        format!(
            "display epochs {} (lane {}), restarts {}, inspects queued {}",
            seen.display_epochs, m.display_epochs, m.restarts, m.inspects_sent
        ),
        format!("capture to link: median {}, p95 {}, max {}; tap drops {}", at(50), at(95), at(100), seen.tap_drops),
    ];
    match &report.loop_report {
        Some(lr) => {
            lines.push(format!("server errors {}", lr.counters.server_errors));
            lines.push(format!("ticks {}, late {}", lr.stats.ticks, lr.stats.late_ticks));
            lines.push(format!("inputs by source: {:?}", lr.schedule.metrics().inputs));
        }
        None => lines.push("the loop panicked".into()),
    }
    lines
}

fn close_kind(reason: Option<&CloseReason>) -> &'static str {
    match reason {
        None => "none",
        Some(CloseReason::UserStop) => "user stop",
        Some(CloseReason::Hangup) => "hangup",
        Some(CloseReason::ProtocolError) => "protocol error",
        Some(CloseReason::ClientOverloaded(_)) => "client overloaded",
        Some(CloseReason::StoreUnreadable) => "store unreadable",
        Some(CloseReason::ConnectionLost | CloseReason::TransportOverflow(_)) => "connection lost",
        Some(CloseReason::HandshakeTimeout(_)) => "handshake timeout",
        Some(CloseReason::Server(_)) => "server closed",
    }
}
