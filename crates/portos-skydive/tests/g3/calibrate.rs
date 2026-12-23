//! Task 38's live calibration runs (Windows): the inspect run on the golden inspect page, and the
//! scroll probe and model run on the golden scroll page. Each page is served from loopback and
//! opened in the default browser on the primary display. A model run is a session on the real
//! server and the real desktop (`deps::session_deps`, primary display, real input, hooks and
//! display grant, no microphone) given one typed prompt. The probe runs no model: the executor
//! scrolls the page with real `SendInput`.
//!
//! Prints timings, counts, sizes, levels and check ids only. Before it prints or writes anything,
//! a model run scans its diagnostic trace, output and captured log for the token, the account id,
//! the session id the server gave, any `rtc_` value and `Bearer` (I13).

use std::fmt::Write as _;
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use portos_skydive::ledger_file::HeldFile;
use portos_skydive::{DisplayChoice, SkydiveConfig, deps};
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_input::SendInputSink;
use portos_skydive_input::command::{Command, Coord};
use portos_skydive_input::coords::{DisplayRect, Mapper, Picture, ScreenPx};
use portos_skydive_input::edge::{CoordEpoch, Execute, InputEpoch, Outcome};
use portos_skydive_input::executor::{Config, Executor, FixedMap};
use portos_skydive_session::edge::transport::tap;
use portos_skydive_session::edge::veto::VetoSink;
use portos_skydive_session::session::{Session, SessionReport, unjoined_threads};
use portos_skydive_transport::{AuthFile, CredentialSource};
use portos_testkit::app_log::AppLogServer;
use portos_windows_desktop::WindowHandle;
use serde_json::Value;

use super::desk::{POLL, SETUP, assert_on_primary, focus, keys_down, logs, session_open, wait_until};
use super::golden_live::{IMAGE_INSPECTION, failed};
use super::inspect::{self, Challenge, TrialResult};
use super::scroll::{self, Geometry, ModelScroll, Moved};
use super::{Recorder, TAP_CAP};

/// A model run ends this long after its prompt at the latest.
pub const MODEL_LIMIT: Duration = Duration::from_secs(90);
/// After what a run waits for, it goes on this long (late results).
const AFTER: Duration = Duration::from_secs(5);
/// After an inspect's result, how long the model has to type the code.
const ANSWER_LIMIT: Duration = Duration::from_secs(20);
/// A probe scroll's time to settle on the page.
const SETTLE_LIMIT: Duration = Duration::from_secs(5);
/// A scroll far up, back to the page's top (in steps of the executor's wheel chunk).
const TOP_DY: f64 = 60_000.0;
/// The page's position counts as settled once it has not changed for this long.
const QUIET: Duration = Duration::from_millis(600);

/// A golden page: its loopback server and its browser window.
pub struct Page {
    pub server: AppLogServer,
    pub window: WindowHandle,
    title: String,
}

fn titled(title: &str) -> Vec<portos_windows_desktop::TopWindow> {
    portos_windows_desktop::top_level_windows().unwrap_or_default().into_iter().filter(|w| w.title.contains(title)).collect()
}

/// Serves `page` on loopback, opens it in the default browser and finds its window (titled
/// `title`), in front, on the primary display. No window of that title may be open before.
pub fn open_page(page: impl Into<Arc<[u8]>>, title: &str) -> Page {
    let _ = logs();
    portos_windows_desktop::make_dpi_aware();
    assert!(titled(title).is_empty(), "close the {title} tab from an earlier run first");
    let server = AppLogServer::start(page).unwrap();
    portos_windows_desktop::open_url(None, server.url()).unwrap();
    wait_until("the browser to load the page", SETUP, || server.page_served() > 0);
    let mut found = None;
    wait_until(&format!("a window titled {title}"), SETUP, || {
        found = titled(title).first().map(|w| w.handle);
        found.is_some()
    });
    let page = Page { server, window: found.unwrap(), title: title.to_owned() };
    page.front();
    page
}

pub fn open_inspect_page(trial: usize) -> Page {
    let random = RandomState::new();
    let [a, b, c, d, e, f, ..] = random.hash_one(trial).to_le_bytes();
    open_page(inspect::page(trial, [a, b, c, d, e, f]).into_bytes(), &format!("{} {trial}", inspect::TITLE))
}

impl Page {
    /// Brings the page to the front and checks it is on the primary display.
    pub fn front(&self) {
        focus(self.window, &self.title);
        assert_on_primary(self.window, &self.title);
    }
}

/// The primary display (physical pixels, its DPI).
pub fn primary() -> DisplayRect {
    portos_windows_desktop::make_dpi_aware();
    *portos_skydive_input::displays().first().expect("a primary display")
}

/// What a model run gives back.
pub struct Called {
    pub trace: Vec<Value>,
    pub report: SessionReport,
    /// The page's log during the run.
    pub log: Vec<Value>,
    pub stuck_keys: usize,
    pub left_held: bool,
    pub dropped: u64,
}

struct RemoveTap;

impl Drop for RemoveTap {
    fn drop(&mut self) {
        tap::remove();
    }
}

fn now_ms() -> u64 {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

/// One model run on `page`: `prompt` typed, the tap drained into a trace until `done(trace, log)`
/// holds or [`MODEL_LIMIT`] passes.
pub fn call(page: &Page, prompt: &str, inspect_video: bool, mut done: impl FnMut(&[Value], &[Value]) -> bool) -> Called {
    let _tap = super::tap_lock();
    page.front();
    let data = tempfile::tempdir().unwrap();
    let config = SkydiveConfig { display: DisplayChoice::Primary, data_dir: Some(data.path().to_owned()), ..SkydiveConfig::default() };
    let mut deps = deps::session_deps(&config).unwrap_or_else(|_| panic!("calibration desktop setup failed"));
    deps.audio = None; // a typed prompt; no microphone
    deps.transport.video_written = inspect_video.then_some(tap::video_written);
    let baseline = keys_down();
    let rx = tap::install_calibration(TAP_CAP);
    let _remove_tap = RemoveTap;
    let mut rec = Recorder::starting(Instant::now());
    let session = Session::start(deps).unwrap_or_else(|_| panic!("calibration session could not start"));
    let drain = |rec: &mut Recorder| {
        if let Ok(t) = rx.recv_timeout(POLL) {
            rec.push(t);
        }
        while let Ok(t) = rx.try_recv() {
            rec.push(t);
        }
    };
    let deadline = Instant::now() + SETUP;
    while !session_open(&session) {
        assert!(Instant::now() < deadline, "the session did not open within {SETUP:?}");
        drain(&mut rec);
    }
    let (from, since) = (page.server.log().len(), now_ms());
    let during_run = || super::page_events_since(page.server.log(), from, since);
    session.say(prompt.to_owned(), TextSource::Typed).unwrap_or_else(|_| panic!("calibration prompt could not be sent"));
    let said = Instant::now();
    while said.elapsed() < MODEL_LIMIT && !session.status().ended && !done(&rec.lines, &during_run()) {
        drain(&mut rec);
    }
    let report = session.stop();
    while let Ok(t) = rx.try_recv() {
        rec.push(t);
    }
    let stuck_keys = keys_down().difference(&baseline).count();
    let left_held = HeldFile::in_dir(data.path()).read().is_some_and(|h| !h.is_empty());
    assert_eq!(unjoined_threads(), 0, "every thread of the call was joined");
    Called { trace: rec.lines, report, log: during_run(), stuck_keys, left_held, dropped: tap::dropped() }
}

impl Called {
    /// Writes the checked output and the numeric diagnostic trace to a unique target directory.
    pub fn close(&self, what: &str, label: &str, out: &str) {
        let creds =
            AuthFile::discover().and_then(|auth| auth.current()).unwrap_or_else(|_| panic!("could not load credentials for leak scan"));
        let id = self.report.session_id.as_ref().expect("missing session id for leak scan");
        let secrets = [creds.access_token.expose(), creds.account_id.expose(), id.expose()];
        let dir = tempfile::Builder::new().prefix(&format!("g3-{what}-{label}-")).tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let captured = logs().0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        super::calibration_output::emit(
            dir.path(),
            &mut std::io::stdout().lock(),
            out,
            self.report.close_reason,
            &self.trace,
            &captured,
            &secrets,
        )
        .expect("write calibration output");
        let _ = dir.keep();
    }
}

/// Whether [`AFTER`] has passed since `now_true` first held (`at` keeps when).
fn after(at: &mut Option<Instant>, now_true: bool) -> bool {
    if now_true && at.is_none() {
        *at = Some(Instant::now());
    }
    at.is_some_and(|t| t.elapsed() >= AFTER)
}

/// One inspect run on the inspect page, on `display`.
pub fn inspect_run(page: &Page, display: DisplayRect, label: &str) -> TrialResult {
    let expected = inspect::still_for(display.width, display.height, display.dpi);
    wait_until("the inspect page to report its challenge", SETUP, || Challenge::ready(&page.server.log()).is_some());
    let baseline = page.server.log();
    let challenge = Challenge::ready(&baseline).expect("page challenge was ready");
    let (mut typed, mut inspected) = (None, None::<Instant>);
    let ran = call(page, inspect::PROMPT, true, |trace, log| {
        let answered = inspect::answered(trace);
        if answered {
            inspected.get_or_insert_with(Instant::now);
        }
        after(&mut typed, answered && challenge.code_read(log)) || inspected.is_some_and(|t| t.elapsed() >= ANSWER_LIMIT)
    });
    let attempts = inspect::attempts(&ran.trace);
    let verdict = inspect::verdict(&attempts, expected.size, ran.dropped);
    let code_read = challenge.code_read(&ran.log);
    let scored = IMAGE_INSPECTION.score_with(&ran.trace, Some(expected.size));
    let failed = failed(&scored);
    let checks: Vec<String> = scored.iter().map(|(id, _, o)| format!("{id}={}", if o.passed() { "pass" } else { "FAIL" })).collect();
    let mut out = format!(
        "[inspect] {label}: {}x{} display at {} dpi, expected {}x{}, verdict {verdict:?}, code read {code_read}, dropped {}",
        display.width, display.height, display.dpi, expected.size.width, expected.size.height, ran.dropped
    );
    for (i, attempt) in attempts.iter().enumerate() {
        writeln!(
            out,
            "\n[inspect] {label}: command {}, outbound IDR {:?}, ack {}, result {}",
            i + 1,
            attempt.still,
            attempt.acknowledged,
            attempt.result_label()
        )
        .unwrap();
    }
    writeln!(out, "[inspect] {label}: keys left {}, held file {}, checks {checks:?}", ran.stuck_keys, ran.left_held).unwrap();
    ran.close("inspect", label, &out);
    let level = attempts.iter().filter_map(|a| a.still.map(|s| s.level)).min();
    TrialResult { level, code_read, verdict, failed, stuck_keys: ran.stuck_keys, left_held: ran.left_held, dropped: ran.dropped }
}

/// The display's geometry for the two readings of `dy`.
pub fn geometry(display: DisplayRect) -> Geometry {
    let mapper = Mapper::new(display).expect("a display with a size");
    Geometry { picture_per_screen: mapper.letterbox(Picture::Context).scale_x(), screen_per_point: display.scale() }
}

/// Waits until the page's position has stopped changing; its last position, if it moved past
/// `from` entries of its log.
fn settled(page: &Page, from: usize) -> Option<f64> {
    let deadline = Instant::now() + SETTLE_LIMIT;
    let (mut seen, mut since) = (from, Instant::now());
    while Instant::now() < deadline {
        let now = scroll::positions(&page.server.log()).len();
        if now != seen {
            (seen, since) = (now, Instant::now());
        } else if now > from && since.elapsed() >= QUIET {
            return scroll::position(&page.server.log());
        }
        std::thread::sleep(POLL);
    }
    None
}

/// The executor on the real desktop (real `SendInput`, the default config), its pointer on the
/// page's centre.
struct Driver {
    exec: Executor<VetoSink<SendInputSink>>,
    epoch: InputEpoch,
}

impl Driver {
    fn at_page(page: &Page, display: DisplayRect) -> Self {
        page.front();
        let mapper = Mapper::new(display).expect("a display with a size");
        let r = portos_windows_desktop::window_info(page.window).expect("the page's window").rect;
        let half = |v: u32| i32::try_from(v / 2).unwrap_or(0);
        let centre = ScreenPx { x: r.left + half(r.width), y: r.top + half(r.height) };
        let (px, py) = mapper.screen_to_picture(Picture::Context, centre).expect("the page's centre is on the primary display");
        let epoch = InputEpoch::new();
        let exec = Executor::new(VetoSink::new(SendInputSink::new()), Arc::new(FixedMap(mapper)), epoch.clone(), Config::default());
        let mut d = Self { exec, epoch };
        d.run("move", Command::Move { x: Coord::Absolute(px), y: Coord::Absolute(py) });
        d
    }

    fn run(&mut self, id: &str, cmd: Command) {
        let report = self.exec.execute(&Execute { id: id.to_owned(), cmd, epoch: CoordEpoch(0), input_epoch: self.epoch.get() });
        assert_eq!(report.outcome, Outcome::Succeeded, "{id}");
    }
}

/// Scrolls the page back to its top (a scroll far up), and waits for it to settle; its position.
pub fn to_top(page: &Page, display: DisplayRect) -> f64 {
    wait_until("the page's ready line", SETUP, || scroll::dpr(&page.server.log()).is_some());
    let from = scroll::positions(&page.server.log()).len();
    Driver::at_page(page, display).run("top", Command::Scroll { dx: 0.0, dy: TOP_DY });
    // If the page emits no new report, its last measured position must already be at the top.
    let top = settled(page, from).or_else(|| scroll::position(&page.server.log())).expect("page position was reported");
    assert!(top.abs() <= 1.0, "the page did not return to the top");
    top
}

/// The probe: the executor scrolls the page by each of [`scroll::PROBE_DY`], from its top; the
/// moves and the screen pixels per wheel unit.
pub fn scroll_probe(page: &Page, display: DisplayRect) -> (Vec<Moved>, Option<f64>) {
    let mut before = to_top(page, display);
    let dpr = scroll::dpr(&page.server.log()).expect("page reported DPR");
    let mut driver = Driver::at_page(page, display);
    let _tap_lock = super::tap_lock();
    let rx = tap::install_calibration(TAP_CAP);
    let _remove_tap = RemoveTap;
    let mut moves = Vec::new();
    for (n, dy) in scroll::PROBE_DY.into_iter().enumerate() {
        let from = scroll::positions(&page.server.log()).len();
        driver.run(&format!("scroll{n}"), Command::Scroll { dx: 0.0, dy });
        let after = settled(page, from).expect("the page settled after the scroll");
        let mut rec = Recorder::starting(Instant::now());
        for event in rx.try_iter() {
            rec.push(event);
        }
        moves.push(Moved { units: scroll::wheel_units(&rec.lines), css: after - before });
        before = after;
    }
    assert_eq!(tap::dropped(), 0, "no wheel observations dropped");
    let per_unit = scroll::px_per_unit(&moves, dpr);
    (moves, per_unit)
}

/// One model run on the scroll page, from its top: what the model meant and what the page did,
/// and the keys the page saw.
pub fn scroll_model_run(page: &Page, display: DisplayRect, label: &str) -> (ModelScroll, usize) {
    let top = to_top(page, display);
    let wheel_base = scroll::wheel_sequence(&page.server.log());
    let mut scrolled = None;
    let ran = call(page, scroll::PROMPT, false, |trace, log| {
        let reached = scroll::fresh_settled(trace, log, wheel_base).is_some_and(|sample| sample.reached);
        if !reached {
            scrolled = None;
        }
        after(&mut scrolled, reached && scroll::meant(trace).0 > 0)
    });
    let (_, meant_down) = scroll::meant(&ran.trace);
    let dpr = scroll::dpr(&page.server.log()).expect("page reported DPR");
    let target = scroll::target(&page.server.log()).expect("page reported target offset");
    let m = scroll::measure_model(&ran.trace, &ran.log, wheel_base, top, target, dpr);
    let keys = scroll::keys(&ran.log);
    let out = format!(
        "[scroll] {label}: scrolls {}, total dy down {meant_down}, first dy down {:?}, wheel units down {}, settled movement {:.1?} of {:.1} screen px, Section 4 reached {}, keys {keys}, dropped {}",
        m.scrolls, m.first_down, m.units_down, m.moved_screen, m.target_screen, m.reached, ran.dropped
    );
    ran.close("scroll", label, &out);
    assert_eq!((ran.stuck_keys, ran.left_held, ran.dropped), (0, false, 0), "no held keys or dropped observations");
    (m, keys)
}
