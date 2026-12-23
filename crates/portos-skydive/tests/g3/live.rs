//! The live G3 run (wire Task 21): the golden piano page in the default browser, focused, and a
//! session on the real server and the real desktop (`deps::session_deps`, primary display) that is
//! asked to play it. Windows only; `g3_piano.rs`'s ignored tests call it.
//!
//! Prints timings, counts, check ids and event types only. Before it prints or writes anything it
//! scans the trace, its own lines and the captured log for the token, the account id, the session
//! id the server gave, any `rtc_` value and `Bearer` (I13).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use portos_skydive::ledger_file::HeldFile;
use portos_skydive::{DisplayChoice, SkydiveConfig, deps};
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_input::edge::{Kind, PhysicalInput, Scope};
use portos_skydive_session::edge::hooks::NoHooks;
use portos_skydive_session::edge::transport::tap;
use portos_skydive_session::session::{Session, SessionReport, unjoined_threads};
use portos_testkit::app_log::{AppLogServer, app_log_metrics};
use portos_windows_desktop::{TopWindow, WindowHandle};
use serde_json::Value;

use super::desk::{POLL, SETUP, keys_down, logs, scan, session_open, wait_until};
use super::{Injectable, Injector, PIANO, PROMPT, Recorder, TAP_CAP, Trigger, manifest_checks, metrics, result_statuses, score};

/// The model's time to play: the run ends 90 s after the prompt at the latest.
pub const MODEL_LIMIT: Duration = Duration::from_secs(90);
/// After the second note, the run goes on this long (the rest of the tune and its results).
pub const AFTER_NOTES: Duration = Duration::from_secs(5);
/// After the first `interrupted` result, the interrupt run goes on this long.
pub const AFTER_INTERRUPT: Duration = Duration::from_secs(3);
/// Between two injected reports: about a mouse's report rate.
const INJECT_EVERY: Duration = Duration::from_millis(8);
/// With a Golden Piano tab already open: how long a new window may take to show the page.
const NEW_WINDOW_WAIT: Duration = Duration::from_secs(5);

/// What stands for the user's real input in a run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Interrupt {
    /// None: the gate's runs.
    Off,
    /// The test reports a mouse move into the monitor's channel as each batch arrives.
    Inject,
    /// The tester moves the mouse during the tune.
    Human,
}

/// The page: its server and its browser window.
pub struct Page {
    pub server: AppLogServer,
    window: WindowHandle,
}

/// What a run gives back for the assertions.
pub struct Ran {
    pub checks: Vec<(String, bool)>,
    pub statuses: Vec<String>,
    pub command_median_ms: Option<f64>,
    pub ack_max_ms: Option<f64>,
    pub notes: u64,
    pub stuck_keys: usize,
    pub ledger_keys: usize,
    /// For the injected interrupt: whether the held-input file showed a key down before the first report.
    pub down_before_interrupt: Option<bool>,
    pub left_held: bool,
    pub dropped: u64,
}

/// The windows showing a Golden Piano page, front to back (the order `EnumWindows` gives).
fn piano_windows() -> Vec<TopWindow> {
    portos_windows_desktop::top_level_windows().unwrap_or_default().into_iter().filter(|w| w.title.contains("Golden Piano")).collect()
}

/// Serves the page on loopback, opens it in the default browser and finds its window: one that
/// was not showing a Golden Piano page before (a tab left from an earlier run may be), else the
/// frontmost one (this run's tab, opened in a browser window that already showed one).
pub fn open_page() -> Page {
    let _ = logs();
    portos_windows_desktop::make_dpi_aware();
    let before: Vec<WindowHandle> = piano_windows().iter().map(|w| w.handle).collect();
    let server = AppLogServer::start(PIANO).unwrap();
    portos_windows_desktop::open_url(None, server.url()).unwrap();
    wait_until("the browser to load the page", SETUP, || server.page_served() > 0);
    // With a tab from an earlier run open, a new window gets its time to show this run's title
    // before the frontmost one is taken (this run's tab may have opened in that window).
    let (mut found, opened) = (None::<WindowHandle>, Instant::now());
    wait_until("a window titled Golden Piano", SETUP, || {
        let now = piano_windows();
        let fresh = now.iter().find(|w| !before.contains(&w.handle));
        let fallback = (before.is_empty() || opened.elapsed() >= NEW_WINDOW_WAIT).then(|| now.first()).flatten();
        found = fresh.or(fallback).map(|w| w.handle);
        found.is_some()
    });
    if !before.is_empty() {
        println!("[g3] a Golden Piano tab from an earlier run is open: close it if the test picks the wrong window");
    }
    Page { window: found.unwrap(), server }
}

impl Page {
    /// Brings the page to the front; if Windows refuses, asks the tester to click it.
    pub fn focus(&self) {
        super::desk::focus(self.window, "Golden Piano");
    }

    /// Fails unless the page's window lies within the primary display (its work area, so a
    /// maximised window fits), the only display the call's grant lets the model see and use.
    pub fn assert_on_primary(&self) {
        super::desk::assert_on_primary(self.window, "Golden Piano");
    }
}

/// One run: see the module docs. `label` names it in what is printed.
pub fn run(page: &Page, label: &str, interrupt: Interrupt) -> Ran {
    let _tap = super::tap_lock();
    page.focus();
    page.assert_on_primary();
    let data = tempfile::tempdir().unwrap();
    let config = SkydiveConfig { display: DisplayChoice::Primary, data_dir: Some(data.path().to_owned()), ..SkydiveConfig::default() };
    let mut deps = deps::session_deps(&config).unwrap();
    deps.audio = None; // a typed prompt, as the golden's; no microphone
    let (hooks, injector) = Injectable::wrap(std::mem::replace(&mut deps.hooks, Box::new(NoHooks)));
    deps.hooks = Box::new(hooks);
    let (log_from, baseline) = (page.server.log().len(), keys_down());
    let rx = tap::install(TAP_CAP);
    let origin = Instant::now();
    let session = Session::start(deps).unwrap();
    let ledger = HeldFile::in_dir(data.path());
    let mut call = Call {
        rec: Recorder::starting(origin),
        rx,
        injector,
        interrupt,
        trigger: Trigger::default(),
        down_before_interrupt: None,
        last_inject: origin,
        saw_key_down: false,
        ledger,
        ledger_keys: BTreeSet::new(),
    };
    call.drain_until(SETUP, |_| session_open(&session));
    if interrupt == Interrupt::Human {
        println!("[g3] {label}: move the mouse around from the first note until the test says stop");
    }
    session.say(PROMPT.into(), TextSource::Typed).unwrap();
    let notes = |p: &Page| app_log_metrics(&p.server.log()[log_from..])["piano_notes"].as_u64().unwrap_or(0);
    let said = Instant::now();
    let mut done_at: Option<Instant> = None;
    call.drain_until(MODEL_LIMIT + AFTER_NOTES, |c| {
        let reached = match interrupt {
            Interrupt::Off => notes(page) >= 2,
            _ => result_statuses(&c.rec.lines).iter().any(|s| s == "interrupted"),
        };
        if reached && done_at.is_none() {
            done_at = Some(Instant::now() + if interrupt == Interrupt::Off { AFTER_NOTES } else { AFTER_INTERRUPT });
        }
        done_at.is_some_and(|t| Instant::now() >= t) || said.elapsed() >= MODEL_LIMIT
    });
    if interrupt == Interrupt::Human {
        println!("[g3] {label}: stop moving the mouse");
    }
    let report = session.stop();
    call.drain_rest();
    tap::remove();
    let stuck = keys_down().difference(&baseline).count();
    let log = page.server.log()[log_from..].to_vec();
    finish(label, &call, &report, &log, stuck, data.path())
}

/// The tap's texts going into the trace while the run waits, and the injected input.
struct Call {
    rec: Recorder,
    rx: std::sync::mpsc::Receiver<tap::Tapped>,
    injector: Injector,
    interrupt: Interrupt,
    trigger: Trigger,
    /// At the first injected report: whether the held-input file had shown a key down (read from
    /// the file, not from the results the trigger also fires on).
    down_before_interrupt: Option<bool>,
    last_inject: Instant,
    /// The held-input file has shown a key or a character down.
    saw_key_down: bool,
    ledger: HeldFile,
    ledger_keys: BTreeSet<u16>,
}

impl Call {
    fn drain_until(&mut self, limit: Duration, mut done: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + limit;
        while !done(self) {
            assert!(Instant::now() < deadline, "the run outlived its limit");
            if let Ok(t) = self.rx.recv_timeout(POLL) {
                self.take(t);
            }
            self.step();
        }
    }

    fn drain_rest(&mut self) {
        while let Ok(t) = self.rx.try_recv() {
            self.take(t);
        }
        self.step();
    }

    fn take(&mut self, t: tap::Tapped) {
        self.rec.push(t);
        if let Some(l) = self.rec.lines.last() {
            self.trigger.line(l);
        }
    }

    /// Notes what the held-input file holds, and reports a mouse move while a command runs
    /// ([`Trigger`]), about as often as a mouse does.
    fn step(&mut self) {
        let held = self.ledger.read();
        if let Some(h) = &held {
            self.ledger_keys.extend(h.keys.iter().map(|k| k.vk));
            // A key down: by virtual key, or a character typed as one (`press "a"`).
            self.saw_key_down |= !h.keys.is_empty() || !h.chars.is_empty();
        }
        self.trigger.held(held.is_some_and(|h| !h.is_empty()));
        let now = Instant::now();
        if self.interrupt == Interrupt::Inject && self.trigger.fire() && now.duration_since(self.last_inject) >= INJECT_EVERY {
            self.last_inject = now;
            self.down_before_interrupt.get_or_insert(self.saw_key_down);
            let _ = self.injector.inject(PhysicalInput { scope: Scope::Pointer, kind: Kind::Motion, at: now });
        }
    }
}

/// The run's trace scored, scanned for secrets, written under the target's temporary directory
/// and summed up in one printed block.
fn finish(label: &str, call: &Call, report: &SessionReport, log: &[Value], stuck: usize, data: &std::path::Path) -> Ran {
    let trace = &call.rec.lines;
    let m = metrics(trace, log);
    let checks: Vec<(String, bool)> = score(&manifest_checks(), trace, &m).into_iter().map(|(id, o)| (id, o.passed())).collect();
    let statuses = result_statuses(trace);
    let d = &m["derived"];
    let ran = Ran {
        checks,
        command_median_ms: d["command_result_latency_ms_median"].as_f64(),
        ack_max_ms: d["ack_latency_ms_max"].as_f64(),
        notes: m["app_log"]["piano_notes"].as_u64().unwrap_or(0),
        stuck_keys: stuck,
        ledger_keys: call.ledger_keys.len(),
        down_before_interrupt: call.down_before_interrupt,
        left_held: HeldFile::in_dir(data).read().is_some_and(|h| !h.is_empty()),
        dropped: tap::dropped(),
        statuses,
    };
    let interrupted = ran.statuses.iter().filter(|s| *s == "interrupted").count();
    let out = [
        format!("[g3] {label}: close {:?}, {} lines traced (tap dropped {})", report.close_reason, trace.len(), ran.dropped),
        format!(
            "[g3] {label}: notes {} (distinct {}), results {} (interrupted {interrupted})",
            ran.notes,
            m["app_log"]["piano_distinct_notes"],
            ran.statuses.len()
        ),
        format!(
            "[g3] {label}: command->result median {:?} ms over {}, ack max {:?} ms over {}",
            ran.command_median_ms, d["command_result_count"], ran.ack_max_ms, d["ack_count"]
        ),
        format!(
            "[g3] {label}: keys the ledger held {}, left down {}, held file left {}, input down before the interrupt {:?}",
            ran.ledger_keys, ran.stuck_keys, ran.left_held, ran.down_before_interrupt
        ),
        format!(
            "[g3] {label}: checks {:?}",
            ran.checks.iter().map(|(id, ok)| format!("{id}={}", if *ok { "pass" } else { "FAIL" })).collect::<Vec<_>>()
        ),
    ]
    .join("\n");
    let jsonl = call.rec.jsonl();
    scan(report, &format!("{out}\n{jsonl}"));
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("g3-piano-{}-{label}", std::process::id()));
    let written = std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(dir.join("client-trace.jsonl"), &jsonl))
        .and_then(|()| std::fs::write(dir.join("metrics.json"), m.to_string()));
    println!("{out}\n[g3] {label}: trace written: {}", written.is_ok());
    assert_eq!(unjoined_threads(), 0, "every thread of the call was joined");
    ran
}
