//! G2, the M2 gate: a whole session in one process, on the library alone (no CLI, daemon or
//! plugin route). `worker::Session` calls the fake Skydive server on loopback with synthetic video
//! and its executor on a `FakeSink`; the server's `press_a` script types nothing of its own: it
//! answers the text with a memory update, a `computer.press "a"` stamped with the STIME of the
//! newest frame another has followed, and a second update, then waits for the result. Then it
//! asks for the memory history, which the store builds into frames and the transport edge sends
//! from the frame pool.
//!
//! Checked: one `succeeded` result for the one command, in its own message and followed by its
//! telemetry (I3); a `memory.updated` for each update, committed at `base + 1` (I6); every frame's
//! STIME is the NTP time of the capture mark the loop got for it (I8); the sink typed `a`; every
//! history page arrived, in order, each frame sent once from the pool; `session.close` is the last
//! thing sent (I1); no secret in the log, status or report (I13); no thread left. One test in this
//! binary: the thread count is the process's.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::sync::mpsc::{RecvTimeoutError, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use portos_skydive::worker::{self, Desktop, Session};
use portos_skydive_core::input::InputKind;
use portos_skydive_core::wire::archive::archive_pages;
use portos_skydive_core::wire::history::decode_frame;
use portos_skydive_input::fake::SinkEvent;
use portos_skydive_input::sink::KeyPhase;
use portos_skydive_session::edge::{MediaCtx, MediaStart};
use portos_skydive_session::rings::{InRing, Policy, Stamped};
use portos_skydive_session::session::SessionReport;
use portos_skydive_transport::profile::Size;
use portos_testkit::skydive::{FAKE_SECRETS, FakeSkydive, Script};
use serde_json::{Value, json};
use tracing_subscriber::util::SubscriberInitExt;

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
use call::LIMIT;

/// The tap's ring and link: far more marks and frames than a few seconds at 30 fps, so it never
/// refuses one.
const TAP_CAP: usize = 4096;
/// How often the tap and the waits look again (a poll interval inside a deadline loop).
const POLL: Duration = Duration::from_millis(2);
/// `session.created`'s revision, then one per committed update.
const REV: u64 = portos_skydive_transport::profile::FIRST_RUN_REVISION;
/// Frames the server must have before the call ends: I8 is checked on all of them.
const FRAMES: usize = 15;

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

/// The capture marks the loop got: frame seq to NTP ms.
type Marks = Arc<Mutex<HashMap<u64, u64>>>;

/// A media lane that records each capture mark on its way to the loop, unchanged. Its thread
/// starts the real lane, forwards its ring and its frames, and joins it once the session stops it.
///
/// The frames pass through the tap too, so that it keeps the real lane's order: the lane tells the
/// loop a frame's mark before it sends the next frame, and the fake server stamps `press_a` with a
/// frame another has followed. Forwarding the marks on a thread of its own, the tap could let the
/// next frame out while the mark was still in its ring, and on a loaded runner the press reached
/// the loop first and was skipped as `stale_context`.
struct Tap {
    inner: Box<dyn MediaStart>,
    marks: Marks,
}

impl MediaStart for Tap {
    fn sizes(&self) -> (Size, Size) {
        self.inner.sizes()
    }

    fn start(self: Box<Self>, ctx: MediaCtx) -> std::io::Result<JoinHandle<()>> {
        let Self { inner, marks } = *self;
        let (real, link) = (ctx.marks.clone(), ctx.link.clone());
        let (tap, mut rx) = InRing::new(TAP_CAP, 0, Policy::Fail, Arc::clone(&ctx.time));
        let (tap_link, frames) = sync_channel(TAP_CAP);
        let lane = inner.start(MediaCtx { marks: tap, link: tap_link, ..ctx })?;
        thread::Builder::new().name("m2-tap".into()).spawn(move || {
            let mut held = VecDeque::new();
            loop {
                let ended = lane.is_finished();
                // The frames first: every mark the lane told before sending one of them is in the
                // ring by now, and reaches the loop before the frame goes on.
                match frames.recv_timeout(POLL) {
                    Ok(frame) => held.push_back(frame),
                    Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {}
                }
                held.extend(frames.try_iter());
                while let Some(Stamped { stamp, item, .. }) = rx.try_next() {
                    if let InputKind::CaptureMark(m) = &item {
                        assert!(marks.lock().unwrap().insert(m.seq.0, m.ntp.0).is_none(), "one mark per frame: {m:?}");
                    }
                    let _ = real.send_at(stamp, item); // the loop may be gone
                }
                while let Some(frame) = held.pop_front() {
                    match link.try_send(frame) {
                        Ok(()) => {}
                        // Kept, in order, until the link has room: the next turn tries again.
                        Err(TrySendError::Full(frame)) => {
                            held.push_front(frame);
                            break;
                        }
                        Err(TrySendError::Disconnected(_)) => held.clear(), // the call is gone
                    }
                }
                if ended {
                    break;
                }
            }
            lane.join().unwrap();
        })
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(POLL);
    }
}

fn of_type<'a>(received: &'a [Value], type_: &str) -> Vec<&'a Value> {
    received.iter().filter(|m| m["type"] == type_).collect()
}

/// The history frames received so far, as `(page, chunk_index, chunk_count)`.
fn history(fake: &FakeSkydive) -> Vec<(u64, u32, u32)> {
    fake.seen().binaries.iter().map(|f| decode_frame(f).unwrap()).map(|h| (h.page, h.chunk_index, h.chunk_count)).collect()
}

#[test]
fn m2_a_session_presses_a_end_to_end() {
    let capture = Capture::default();
    let writer = capture.clone();
    let spec = portos_skydive_transport::log::spec_from(None, Some("debug".into()));
    portos_skydive_transport::log::subscriber(&spec, move || writer.clone()).try_init().unwrap();

    let fake = FakeSkydive::start(Script::press_a());
    let (mut deps, log) = call::deps(&fake.endpoint());
    let marks = Marks::default();
    deps.media = Box::new(Tap { inner: deps.media, marks: Arc::clone(&marks) });
    let deps = Mutex::new(Some(deps));
    let session = Session::new(Box::new(move || Ok(deps.lock().unwrap().take().expect("one call"))), Box::new(Interactive));

    session.say("press the letter a".into()).unwrap();
    wait_until("the script to finish", || {
        assert_eq!(fake.script_error(), None);
        fake.script_finished()
    });
    let pushed = REV + 2;
    fake.push(json!({"type": "memory.history.request", "event_id": "event_history", "origin_revision": pushed,
        "page_index": 0, "stream": "gzip-binary-v1"}));
    // Every page the two updates make, each ending with its last chunk.
    let updates = ["upd_before", "upd_after"].map(|id| {
        json!({"update_id": id, "base_revision": 0, "next_task_id": 1, "tasks": [], "delete_task_ids": [], "items": [], "files": [],
            "delete_file_ids": []})
        .to_string()
    });
    let pages = archive_pages(updates.iter().map(String::as_bytes)).len();
    wait_until("the history frames", || history(&fake).iter().filter(|(_, i, n)| i + 1 == *n).count() >= pages);
    wait_until("several frames", || fake.video_frames().len() >= FRAMES);
    let open = session.status();
    let report = session.end().expect("a call was running");
    wait_until("session.close at the server", || !of_type(&fake.received(), "session.close").is_empty());
    drop(session);
    assert_eq!(worker::unjoined_threads(), 0, "every thread of the call was joined");

    let received = fake.received();
    let types: Vec<&str> = received.iter().map(|m| m["type"].as_str().unwrap()).collect();
    check_messages(&received, &types);
    assert_eq!(report.transport.results_succeeded, 1);
    // The press ran on the sink.
    assert_eq!(log.input_events(), [SinkEvent::Char('a', KeyPhase::Tap)]);
    check_marks(&fake, &marks.lock().unwrap());
    check_history(&history(&fake), pages, &report);
    // I1: nothing after the close.
    assert_eq!(types.last(), Some(&"session.close"), "{types:?}");
    assert_eq!(report.transport.after_close, 0);
    // I13: no secret in the log, the status or the report.
    let output = String::from_utf8_lossy(&capture.0.lock().unwrap()).into_owned();
    let everything = format!("{output}\n{open:?}\n{}\n{report:?}", open.to_json());
    for secret in FAKE_SECRETS.into_iter().chain(["Bearer"]) {
        assert!(!everything.contains(secret), "a secret leaked: {}", &secret[..secret.len().min(3)]);
    }
}

/// I3 and I6, from what the server received.
fn check_messages(received: &[Value], types: &[&str]) {
    // I3: one result for the one command, succeeded, then its telemetry.
    let results = of_type(received, "computer.command.results");
    assert_eq!(results.len(), 1, "{types:?}");
    let r = &results[0]["results"];
    assert_eq!(r.as_array().map(Vec::len), Some(1), "one result per message: {r}");
    assert_eq!((&r[0]["command_id"], &r[0]["status"]), (&json!("cmd_press_a"), &json!("succeeded")), "{r}");
    let at = types.iter().position(|t| *t == "computer.command.results").unwrap();
    assert_eq!(types.get(at + 1), Some(&"telemetry.report"), "its telemetry follows the result: {types:?}");
    // I6: each update acknowledged, committed at base + 1, in order.
    let acks: Vec<(&Value, &Value, &Value)> =
        of_type(received, "memory.updated").iter().map(|m| (&m["update_id"], &m["outcome"], &m["revision"])).collect();
    assert_eq!(
        acks,
        [(&json!("upd_before"), &json!("committed"), &json!(REV + 1)), (&json!("upd_after"), &json!("committed"), &json!(REV + 2))]
    );
}

/// I8: every frame's STIME is its mark's NTP time, and the command was stamped with a capture time
/// the loop has a mark for.
fn check_marks(fake: &FakeSkydive, marks: &HashMap<u64, u64>) {
    let frames = fake.video_frames();
    assert!(frames.len() >= FRAMES, "{} frames", frames.len());
    let stamped = fake.seen().stamped;
    assert_eq!(stamped.len(), 1, "one batch stamped: {stamped:?}");
    assert!(marks.values().any(|t| *t == stamped[0]), "the command's capture time is a mark's");
    for f in &frames {
        assert_eq!(f.rtp_time % 3000, 0, "{f:?}");
        let mark = marks.get(&(f.rtp_time / 3000)).unwrap_or_else(|| panic!("no mark for {f:?}"));
        assert_eq!(f.stime, Some(*mark), "{f:?}");
    }
}

/// The history: every page, in order, each frame sent once from the pool.
fn check_history(got: &[(u64, u32, u32)], pages: usize, report: &SessionReport) {
    assert!(got.windows(2).all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1)), "frames in order: {got:?}");
    assert_eq!(got.last().map(|h| h.0 + 1), u64::try_from(pages).ok(), "every page: {got:?}");
    let sent = u64::try_from(got.len()).unwrap();
    assert_eq!((report.transport.frames_sent, report.transport.frames_missing), (sent, 0), "{:?}", report.transport);
    let lr = report.loop_report.as_ref().expect("the loop did not panic");
    assert_eq!(u64::from(lr.schedule.metrics().history_frames), sent);
}
