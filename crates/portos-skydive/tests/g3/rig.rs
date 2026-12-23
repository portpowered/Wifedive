//! A live desktop call for wire Task 24c (Windows): the real server, the real desktop of the
//! primary display (`deps::session_deps`), its real input and hooks (wrapped so the test can also
//! report input into the monitor's channel, [`super::Injectable`]), and the synthesised voice up
//! ([`super::voice`], silent until it speaks). While the test waits, the rig drains the
//! transport's tap into a golden-format trace ([`super::Recorder`]), notes which window was in
//! front at each command result ([`super::barge::Sample`]), watches the held-input file and,
//! when asked, reports a mouse move while the held-input file shows input down
//! ([`super::Trigger::fire_held`]: a command is then mid-way through on the desktop).
//!
//! Held input is let go on every way out: [`Rig::finish`] stops the call; a failed assertion drops
//! the rig, and the session handle's drop ends the call the same way; a panic on a session thread
//! releases through the session's panic hook (wire Task 19). The tap is removed on drop too.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::MutexGuard;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use portos_skydive::ledger_file::HeldFile;
use portos_skydive::{DisplayChoice, SkydiveConfig, deps};
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_input::edge::{Kind, PhysicalInput, Scope};
use portos_skydive_session::edge::hooks::NoHooks;
use portos_skydive_session::edge::transport::tap;
use portos_skydive_session::session::{Session, SessionHandle, SessionReport, SessionStatus, unjoined_threads};
use portos_windows_desktop::WindowHandle;
use serde_json::Value;

use super::barge::{Front, Sample};
use super::desk::{POLL, SETUP, is_calculator, keys_down, scan, session_open};
use super::voice::{Mouth, voice};
use super::{Injectable, Injector, Recorder, TAP_CAP, Trigger};

/// Between two injected reports: about a mouse's report rate.
const INJECT_EVERY: Duration = Duration::from_millis(8);

/// The tap, installed while this is held and removed when it goes.
struct Tap {
    rx: Receiver<tap::Tapped>,
    _lock: MutexGuard<'static, ()>,
}

impl Drop for Tap {
    fn drop(&mut self) {
        tap::remove();
    }
}

/// A live call on the desktop. Its fields drop in order: the session first (it lets go of what
/// it holds), then the tap.
pub struct Rig {
    session: Option<SessionHandle>,
    tap: Tap,
    pub mouth: Mouth,
    pub rec: Recorder,
    pub samples: Vec<Sample>,
    notepad: Option<u32>,
    /// When set, only this window of the Notepad counts as it ([`Rig::strict_notepad`]).
    notepad_main: Option<WindowHandle>,
    injector: Injector,
    pub trigger: Trigger,
    inject: bool,
    /// The first and last injected report, trace time.
    pub injected: Option<(f64, f64)>,
    /// At the first injected report: whether the held-input file had shown something down.
    pub held_before_inject: Option<bool>,
    saw_held: bool,
    last_inject: Instant,
    ledger: HeldFile,
    baseline: BTreeSet<u8>,
    data: tempfile::TempDir,
}

/// What a finished call gives back.
pub struct Finished {
    pub trace: Vec<Value>,
    pub samples: Vec<Sample>,
    pub injected: Option<(f64, f64)>,
    pub held_before_inject: Option<bool>,
    /// Keys down now that were up before the call.
    pub stuck: usize,
    pub left_held: bool,
    pub dropped: u64,
    pub report: SessionReport,
}

impl Rig {
    /// Starts a call, `notepad` the pid of the test's Notepad (for [`Front`]); `inject`: report a
    /// mouse move while the held-input file shows input down. Returns once the session is open.
    pub fn start(notepad: Option<u32>, inject: bool) -> Self {
        let lock = super::tap_lock();
        let _ = super::desk::logs();
        let data = tempfile::tempdir().unwrap();
        let config = SkydiveConfig { display: DisplayChoice::Primary, data_dir: Some(data.path().to_owned()), ..SkydiveConfig::default() };
        let mut deps = deps::session_deps(&config).unwrap();
        let (live, mouth) = voice();
        deps.audio = Some(Box::new(live));
        let (hooks, injector) = Injectable::wrap(std::mem::replace(&mut deps.hooks, Box::new(NoHooks)));
        deps.hooks = Box::new(hooks);
        let baseline = keys_down();
        let tap = Tap { rx: tap::install(TAP_CAP), _lock: lock };
        let origin = Instant::now();
        let mut rig = Self {
            session: Some(Session::start(deps).unwrap()),
            tap,
            mouth,
            rec: Recorder::starting(origin),
            samples: Vec::new(),
            notepad,
            notepad_main: None,
            injector,
            trigger: Trigger::default(),
            inject,
            injected: None,
            held_before_inject: None,
            saw_held: false,
            last_inject: origin,
            ledger: HeldFile::in_dir(data.path()),
            baseline,
            data,
        };
        let opened = rig.pump_until(SETUP, |r| session_open(r.session()));
        assert!(opened, "the session did not open within {SETUP:?}");
        rig
    }

    pub fn session(&self) -> &SessionHandle {
        self.session.as_ref().expect("the call is running")
    }

    pub fn status(&self) -> SessionStatus {
        self.session().status()
    }

    /// `at` as trace time (ms from the call's start, as `dt_ms`).
    pub fn ms(&self, at: Instant) -> f64 {
        self.rec.ms(at)
    }

    /// Types `text` into the call; when it was sent (taken before the send, so the input's own
    /// `input.text.append` is never earlier in the trace than the time this gives).
    pub fn say(&self, text: &str) -> Instant {
        let at = Instant::now();
        self.session().say(text.to_owned(), TextSource::Typed).unwrap();
        at
    }

    /// From now on only `window`, the Notepad's main window, counts as the Notepad: its Save As
    /// or Open dialog, though of the same process, is "anything else" (wire Task 23).
    pub fn strict_notepad(&mut self, window: WindowHandle) {
        self.notepad_main = Some(window);
    }

    /// What is in front now (the test's Notepad, Calculator or anything else).
    pub fn front_now(&self) -> Front {
        front(self.notepad, self.notepad_main)
    }

    /// Reports a mouse move into the monitor's channel now, as real input does: the running
    /// command ends `interrupted` at its next step and the queued ones do not run (wire Task 23's
    /// guard, before it stops the call). False when the hooks are not running or the channel is full.
    pub fn interrupt(&self) -> bool {
        self.injector.inject(PhysicalInput { scope: Scope::Pointer, kind: Kind::Motion, at: Instant::now() })
    }

    /// Drains the tap and steps the injected input until `done` holds (true) or `limit` passes
    /// (false).
    pub fn pump_until(&mut self, limit: Duration, mut done: impl FnMut(&Self) -> bool) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            if done(self) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            if let Ok(t) = self.tap.rx.recv_timeout(POLL) {
                self.take(t);
            }
            while let Ok(t) = self.tap.rx.try_recv() {
                self.take(t);
            }
            self.step();
        }
    }

    fn take(&mut self, t: tap::Tapped) {
        self.rec.push(t);
        let Some(l) = self.rec.lines.last() else { return };
        if l["signal"] == "client_out" && l["type"] == "computer.command.results" {
            let at = l["dt_ms"].as_f64().unwrap_or(0.0);
            self.samples.push((at, front(self.notepad, self.notepad_main)));
        }
        self.trigger.line(l);
    }

    /// Notes the held-input file, and reports a mouse move while it shows input down (when asked).
    fn step(&mut self) {
        let held = self.ledger.read().is_some_and(|h| !h.is_empty());
        self.saw_held |= held;
        self.trigger.held(held);
        let now = Instant::now();
        if self.inject && self.trigger.fire_held() && now.duration_since(self.last_inject) >= INJECT_EVERY {
            self.last_inject = now;
            self.held_before_inject.get_or_insert(self.saw_held);
            let at = self.ms(now);
            self.injected = Some(self.injected.map_or((at, at), |(first, _)| (first, at)));
            let _ = self.injector.inject(PhysicalInput { scope: Scope::Pointer, kind: Kind::Motion, at: now });
        }
    }

    /// Stops the call and takes in the rest of the tap.
    pub fn finish(mut self) -> Finished {
        let report = self.session.take().map_or_else(SessionReport::default, SessionHandle::stop);
        while let Ok(t) = self.tap.rx.try_recv() {
            self.take(t);
        }
        let stuck = keys_down().difference(&self.baseline).count();
        let left_held = HeldFile::in_dir(self.data.path()).read().is_some_and(|h| !h.is_empty());
        assert_eq!(unjoined_threads(), 0, "every thread of the call was joined");
        Finished {
            trace: std::mem::take(&mut self.rec.lines),
            samples: std::mem::take(&mut self.samples),
            injected: self.injected,
            held_before_inject: self.held_before_inject,
            stuck,
            left_held,
            dropped: tap::dropped(),
            report,
        }
    }
}

/// What is in front now: the Notepad is its process's window, or with `main` that window only.
fn front(notepad: Option<u32>, main: Option<WindowHandle>) -> Front {
    let handle = portos_windows_desktop::foreground();
    let w = handle.and_then(portos_windows_desktop::window_info);
    let is_notepad = |pid: u32| main.map_or(Some(pid) == notepad, |m| handle == Some(m));
    match w {
        Some(w) if is_notepad(w.pid) => Front::Notepad,
        Some(w) if is_calculator(&w) => Front::Calculator,
        _ => Front::Other,
    }
}

impl Finished {
    /// The trace in the golden format.
    pub fn jsonl(&self) -> String {
        super::jsonl(&self.trace)
    }

    /// Ends the run's record: asserts no audio came down (the server is uplink-only: a change on
    /// its side shows here), scans `out`, the trace and the log for secrets, writes the trace
    /// under the target's temporary directory and prints `out`.
    pub fn close(&self, label: &str, out: &str) {
        let (link, audio) = (&self.report.link, self.report.audio.as_ref());
        let down = (link.rtp_packets_received, link.audio_packets_received, audio.map_or(0, |a| a.counts.received));
        let out = format!(
            "{out}\n[barge] {label}: downlink RTP {} audio {} lane {}; uplink audio packets {}; tap dropped {}",
            down.0, down.1, down.2, link.audio_packets_sent, self.dropped
        );
        let jsonl = self.jsonl();
        scan(&self.report, &format!("{out}\n{jsonl}"));
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("barge-in-{}-{label}", std::process::id()));
        let written = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join("client-trace.jsonl"), &jsonl));
        println!("{out}\n[barge] {label}: trace written: {}", written.is_ok());
        assert_eq!(down, (0, 0, 0), "audio came down: the server is no longer uplink-only");
        assert_eq!(self.dropped, 0, "the tap dropped none of the call's texts");
    }
}
