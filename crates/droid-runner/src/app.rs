//! The controller as a Skydive host: the panel is the surface the model sees, its input sink
//! presses the panel's buttons and hands the rest to the open tab ([`Apps`]), and every move, sound
//! and input goes on the timeline. Macros (spec 3.4) live in a [`Book`]: the built-in sounds and
//! letters, the session's own, and the owner's shared ones.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use droid_apps::canvas::{Canvas, Rect};
use droid_apps::home::Marks;
use droid_apps::macros::Macros;
use droid_apps::midi::State;
use droid_apps::notebook::Notebook;
use droid_apps::{Host, Input, Report};
use droid_devices::Direction;
use droid_moves::builtins;
use droid_sound::sing::Word;
use droid_sound::{Desk, Voices};
use serde_json::{Value, json};
use skydive::{Button, Frame, Frames, InputError, InputSink, Key};

use crate::apps::{Active, Apps, Given, Tab, Under};
use crate::controls::{Controls, Resolver, SystemClock};
use crate::keys::{key_action, key_holds};
use crate::macros::{Book, Filter};
use crate::moves::{Motion, Steps};
use crate::panel::{Panel, PanelButton, PanelState, TILT_DEG};
use crate::robot::RobotError;
pub use crate::robot::{Parts, STATIONARY_GUIDE};
use crate::timeline::Timeline;

/// How often the panel is drawn.
const PAINT_EVERY: Duration = Duration::from_millis(33);
/// How long the end waits for the speaker to take a sound that was clicked just before it. A container has 8 s to leave.
const LAST_SOUND: Duration = Duration::from_secs(2);
/// Why the music ends then.
const ENDING: &str = "the run is ending";
const VK_BACKSPACE: u16 = 0x08;
const VK_ENTER: u16 = 0x0D;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;

/// Where macros are kept: the session's own file (read, and written on every change) and the
/// owner's shared file (read only). Without either, macros last for the run only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MacroFiles {
    /// `<session dir>/macros.json`.
    pub own: Option<PathBuf>,
    /// `--macros <file>`.
    pub shared: Option<PathBuf>,
}

/// A tilt of `degrees`, positive up, as move-line text, for Rec.
fn tilt_token(degrees: f64) -> String {
    format!("{}{}", if degrees > 0.0 { 'U' } else { 'D' }, degrees.abs().round())
}

/// A drive button's step of `steps` as move-line text, for Rec.
fn step_token(m: Motion, steps: Steps) -> String {
    // To a millionth, so float noise goes (the default turn is 29.999... degrees from radians) and
    // a set 12.34 degrees stays 12.34; `{}` drops the trailing zeros.
    let drive = (steps.drive_m * 1e6).round() / 1e6;
    let turn = (steps.turn_deg * 1e6).round() / 1e6;
    match m {
        Motion::Forward => format!("F{drive}"),
        Motion::Back => format!("B{drive}"),
        Motion::TurnLeft => format!("L{turn}"),
        Motion::TurnRight => format!("R{turn}"),
        Motion::TurnAround => "L180".to_owned(),
    }
}

/// Sees each panel picture as it is handed to the call: width, height, RGBA rows.
type FrameTap = Box<dyn FnMut(u32, u32, &[u8]) + Send>;
/// Called when End session was clicked twice.
type EndHook = Arc<dyn Fn() + Send + Sync>;

/// What the run writes down, and the note under the status line.
struct Trace {
    timeline: Arc<Timeline>,
    controls: Arc<Controls>,
    inputs: AtomicU64,
    note: Mutex<Option<String>>,
}

impl Trace {
    /// Notes an input on the timeline; any input counts as an action (a line keeps driving).
    fn input_by(&self, by: &str, what: String) {
        self.controls.action();
        let seq = self.inputs.fetch_add(1, Ordering::Relaxed) + 1;
        self.timeline.row("input", json!({ "seq": seq, "by": by, "what": what }));
    }
}

impl Report for Trace {
    fn note(&self, line: String) {
        *lock(&self.note) = Some(line);
    }
    fn input(&self, what: String) {
        self.input_by("model", what);
    }
    fn row(&self, kind: &str, what: Value) {
        self.timeline.row(kind, what);
    }
}

struct Shared {
    parts: Parts,
    controls: Arc<Controls>,
    panel: Panel,
    frames: Frames,
    timeline: Arc<Timeline>,
    trace: Arc<Trace>,
    book: Arc<Mutex<Book>>,
    /// When the run's time limit ends it, if it has one.
    ends: Mutex<Option<Instant>>,
    /// End session was clicked once.
    end_armed: AtomicBool,
    /// Moves finished whose effect has not been seen on camera yet: `(seq, done)`.
    unseen: Arc<Mutex<Vec<(u64, Instant)>>>,
    stop: AtomicBool,
    /// [`App::halt`] has run.
    halted: AtomicBool,
    painted: AtomicU64,
    frame_tap: Mutex<Option<FrameTap>>,
    end_hook: Mutex<Option<EndHook>>,
    apps: Mutex<Apps>,
}

/// The running controller.
pub struct App {
    shared: Arc<Shared>,
    painter: Mutex<Option<JoinHandle<()>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl App {
    /// Starts remote control, the controls, and the painter drawing the panel into `frames`,
    /// with the built-in macros only (nothing is written).
    ///
    /// # Errors
    /// The robot refused to start remote control.
    pub fn start(parts: Parts, frames: Frames, panel: Panel, timeline: Arc<Timeline>) -> Result<App, RobotError> {
        App::start_with(parts, frames, panel, timeline, &MacroFiles::default())
    }

    /// [`App::start`] with the session's and the owner's macro files. A file that cannot be read
    /// is shown on the panel and noted on the timeline; the run goes on without it.
    ///
    /// # Errors
    /// The robot refused to start remote control.
    pub fn start_with(parts: Parts, frames: Frames, panel: Panel, timeline: Arc<Timeline>, files: &MacroFiles) -> Result<App, RobotError> {
        parts.robot.start_session()?;
        timeline.row("session", json!({ "what": parts.robot.start_note() }));
        let controls = Arc::new(Controls::start(Arc::clone(&parts.robot)));
        let limits = controls.limits();
        let pan_tilts = parts.robot.pan_tilts();
        let (mut book, problems) = Book::load(builtins(&limits, pan_tilts), files.own.as_deref(), files.shared.as_deref());
        book.set_limits(limits);
        book.set_pan_tilts(pan_tilts);
        for p in &problems {
            timeline.row("macros", json!({ "problem": p }));
        }
        let book = Arc::new(Mutex::new(book));
        controls.set_resolver(Arc::clone(&book) as Arc<dyn Resolver>);
        // The macros and the queue play through one desk, so that each knows when the other does.
        let desk = Arc::new(Desk::new(Arc::clone(&parts.speaker)));
        controls.set_speaker(Arc::clone(&desk) as _);
        let macros = Macros::new(panel.scale(), pan_tilts, Arc::clone(&book));
        let unseen = Arc::new(Mutex::new(Vec::new()));
        let rec = macros.recorder();
        {
            let (timeline, unseen, rec) = (Arc::clone(&timeline), Arc::clone(&unseen), rec);
            controls.on_move(move |m| {
                timeline.moved(&m);
                if m.result.is_ok() {
                    lock(&unseen).push((m.seq, m.done));
                    if let (Some(motion), Some(tokens)) = (m.motion, lock(&rec).as_mut()) {
                        tokens.push(step_token(motion, m.steps));
                    }
                    if m.held
                        && let (Ok(moved), Some(tokens)) = (&m.result, lock(&rec).as_mut())
                        && moved.tilted_deg.abs() >= 1.0
                    {
                        tokens.push(tilt_token(moved.tilted_deg));
                    }
                }
            });
        }
        let trace = Arc::new(Trace {
            timeline: Arc::clone(&timeline),
            controls: Arc::clone(&controls),
            inputs: AtomicU64::new(0),
            note: Mutex::new(problems.first().map(|p| format!("macros: {p}"))),
        });
        let host = Host {
            clock: Arc::new(SystemClock::default()),
            sound: desk,
            moves: Arc::clone(&controls) as _,
            camera: Arc::clone(&parts.camera),
            report: Arc::clone(&trace) as _,
        };
        let shared = Arc::new(Shared {
            parts,
            controls,
            panel,
            frames,
            timeline,
            trace,
            book,
            ends: Mutex::new(None),
            end_armed: AtomicBool::new(false),
            unseen,
            stop: AtomicBool::new(false),
            halted: AtomicBool::new(false),
            painted: AtomicU64::new(0),
            frame_tap: Mutex::new(None),
            end_hook: Mutex::new(None),
            apps: Mutex::new(Apps::new(panel.scale(), pan_tilts, host, macros)),
        });
        let painter = {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("skydive-panel".into())
                .spawn(move || paint(&shared))
                .map_err(|e| RobotError::Unavailable(format!("panel thread: {e}")))?
        };
        Ok(App { shared, painter: Mutex::new(Some(painter)) })
    }

    /// The input sink for the call: the model's clicks and keys press the panel's buttons.
    #[must_use]
    pub fn input(&self) -> PanelInput {
        PanelInput { shared: Arc::clone(&self.shared), pointer: (0, 0), down: false, mouse: None, keys: Vec::new() }
    }

    #[must_use]
    pub fn controls(&self) -> &Controls {
        &self.shared.controls
    }

    #[must_use]
    pub fn panel(&self) -> &Panel {
        &self.shared.panel
    }

    #[must_use]
    pub fn timeline(&self) -> &Arc<Timeline> {
        &self.shared.timeline
    }

    /// The macro book (hold the guard briefly: the queue looks macros up in it).
    pub fn book(&self) -> MutexGuard<'_, Book> {
        lock(&self.shared.book)
    }

    /// What the panel shows now, but the camera's age.
    #[must_use]
    pub fn state(&self) -> PanelState {
        self.shared.state(None)
    }

    /// How this device is used, the same for every run of its kind: the robot's own note, then
    /// [`controls_guide`].
    #[must_use]
    pub fn device_guide(&self) -> String {
        device_guide(self.shared.parts.robot.first_note(), self.shared.controls.steps(), self.pan_tilts())
    }

    /// Whether the device is a pan-tilt camera, not a robot that drives.
    #[must_use]
    pub fn pan_tilts(&self) -> bool {
        self.shared.parts.robot.pan_tilts()
    }

    /// What the model is told the panel is, before the owner's own instructions: see
    /// [`panel_guide`], after the robot's own note: a stationary run says first that the robot will
    /// not move, a pan-tilt camera that turns pan it.
    #[must_use]
    pub fn guide(&self) -> String {
        let steps = self.shared.controls.steps();
        let guide = panel_guide(&self.book(), steps, self.shared.parts.robot.pan_tilts());
        match self.shared.parts.robot.first_note() {
            Some(note) => format!("{note}{guide}"),
            None => guide,
        }
    }

    /// Sees every panel picture handed to the call from now on, the same pixels (`--view`). Runs on
    /// the painter: return quickly.
    pub fn on_frame(&self, tap: impl FnMut(u32, u32, &[u8]) + Send + 'static) {
        *self.shared.frame_tap.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(tap));
    }

    /// Shows the End session button, and calls `hook` when it was clicked twice in a row. Without a hook
    /// there is no such button.
    pub fn on_end(&self, hook: impl Fn() + Send + Sync + 'static) {
        *lock(&self.shared.end_hook) = Some(Arc::new(hook));
    }

    /// Forgets a first click on End session: the next one is a first one again.
    pub fn disarm_end(&self) {
        self.shared.end_armed.store(false, Ordering::Release);
    }

    /// Gives the panel its other tabs: MIDI, the notebook, and what the droid is told. All of them
    /// sound on `speaker`, the one of the panel's parts.
    pub fn offer_apps(&self, speaker: Arc<dyn Voices>, given: Given) {
        self.shared.apps().offer(speaker, given);
    }

    /// What the droid is told about its tabs.
    #[must_use]
    pub fn tabs_guide(&self) -> String {
        self.shared.apps().guide()
    }

    /// Ends all music, and lets go of the keys; `why` is shown to the droid.
    pub fn hush(&self, why: &str) {
        self.shared.apps().stop(why);
    }

    /// The music that plays by itself, if any.
    #[must_use]
    pub fn playing(&self) -> Option<String> {
        self.shared.apps().playing()
    }

    /// Whether what the droid writes now is to be sung. Then the line has begun, and [`App::sing`] brings its words.
    #[must_use]
    pub fn begin_song(&self) -> bool {
        self.shared.apps().begin_song()
    }

    /// Sings the line that has begun, if it has not ended.
    pub fn sing(&self, words: Vec<Word>) {
        self.shared.apps().sing(words);
    }

    /// Whether a line is made or sung.
    #[must_use]
    pub fn singing(&self) -> bool {
        self.shared.apps().singing()
    }

    /// Ends the line; how many words of it were sung.
    pub fn end_song(&self) -> usize {
        let mut apps = self.shared.apps();
        apps.end(Active::Voice);
        apps.sung()
    }

    /// The pads and patterns of the MIDI tab, if they have changed since the last time.
    #[must_use]
    pub fn midi_changes(&self) -> Option<State> {
        self.shared.apps().midi_changes()
    }

    /// Whether they could be written, as for the notebook.
    #[must_use]
    pub fn midi_stored(&self, ok: bool) -> bool {
        self.shared.apps().midi_stored(ok)
    }

    /// The notebook, if it has changed since the last time.
    #[must_use]
    pub fn notebook_changes(&self) -> Option<Notebook> {
        self.shared.apps().notebook_changes()
    }

    /// Whether the notebook could be written where it is kept; the droid is shown when it could not.
    /// `true` for the first failure in a row.
    pub fn notebook_stored(&self, ok: bool) -> bool {
        self.shared.apps().notebook_stored(ok)
    }

    /// How loud the droid is, in percent, if that has changed since the last time.
    #[must_use]
    pub fn volume_changes(&self) -> Option<u32> {
        self.shared.apps().volume_changes()
    }

    /// What the tab of the messages or of the devices keeps, if it has changed since the last time.
    #[must_use]
    pub fn marks_changes(&self, tab: Tab) -> Option<Marks> {
        self.shared.apps().marks_changes(tab)
    }

    /// What of the droid's own apps is to be written now; `all` also what they keep and what failed the last time.
    #[must_use]
    pub fn own_changes(&self, all: bool) -> Vec<droid_own::Change> {
        self.shared.apps().own_changes(all)
    }

    /// It could not be written where it is kept: [`App::own_changes`] tells it again.
    pub fn own_unwritten(&self, change: droid_own::Change) {
        self.shared.apps().own_unwritten(change);
    }

    /// Whether an app is being made for the droid.
    #[must_use]
    pub fn making(&self) -> bool {
        self.shared.apps().making()
    }

    /// It could not be written where it is kept: [`App::marks_changes`] tells it again.
    pub fn marks_unsaved(&self, tab: Tab) {
        self.shared.apps().marks_unsaved(tab);
    }

    /// The volume could not be written where it is kept: [`App::volume_changes`] tells it again.
    pub fn volume_unsaved(&self) {
        self.shared.apps().volume_unsaved();
    }

    /// Panels drawn so far.
    #[must_use]
    pub fn painted(&self) -> u64 {
        self.shared.painted.load(Ordering::Relaxed)
    }

    /// A line shown under the status line (`None` clears it).
    pub fn set_note(&self, note: Option<String>) {
        *lock(&self.shared.trace.note) = note;
    }

    /// When the run's time limit ends it: the status line then shows the time left (`None` hides it).
    pub fn set_ends(&self, at: Option<Instant>) {
        *lock(&self.shared.ends) = at;
    }

    /// Presses a button (a move button stays held until [`App::release`]).
    pub fn press(&self, b: PanelButton) {
        self.shared.press(b, "script");
    }

    pub fn release(&self, b: PanelButton) {
        self.shared.release(b, "script");
    }

    /// Presses and releases: one step, one sound, STOP or GO HOME.
    pub fn click(&self, b: PanelButton) {
        self.shared.click(b, "script");
    }

    /// Where the button of that name is, on the open tab or on the strip, if it is there.
    #[must_use]
    pub fn place(&self, name: &str) -> Option<Rect> {
        let hits = self.shared.apps().draw(&mut Canvas::new(&mut [], 0));
        hits.into_iter().find(|(_, b)| !matches!(b, Under::Tab(_)) && b.name() == name).map(|(r, _)| r)
    }

    /// Runs a move line, as if typed into MOVE (a bad token shows on the status line).
    pub fn run_line(&self, text: &str) {
        self.shared.run_line(text, "script");
    }

    /// Halts the robot for the end of the run, as soon as the run is told to stop: clears the
    /// queue, takes no new move from the model or a script, and sends `stop-session` (noted on the
    /// timeline) unless the robot was sent home. Remote control stays on until [`App::stop`]. A
    /// stationary run sends nothing and notes that. Twice is fine.
    pub fn halt(&self) {
        if self.shared.halted.swap(true, Ordering::AcqRel) {
            return;
        }
        let s = &self.shared;
        s.controls.release_all();
        if s.parts.robot.stationary() {
            s.controls.stop_for_good().ok();
            s.timeline.row("session", json!({ "what": "stationary: nothing to stop" }));
            s.apps().stop(ENDING);
            return;
        }
        match s.controls.stop_for_good() {
            Ok(true) => s.timeline.row("session", json!({ "what": "robot stopped" })),
            Ok(false) => s.timeline.row("session", json!({ "what": "robot going home: no stop sent" })),
            Err(e) => {
                tracing::warn!(error = %e, "the robot did not take the stop");
                s.timeline.row("session", json!({ "what": "robot stop failed", "error": e.to_string() }));
            }
        }
        s.apps().stop(ENDING);
    }

    /// Stops: halts the robot ([`App::halt`]: the queue cleared, `stop-session`), waits for a
    /// running move's reply, ends remote control (a stationary run never started it) and stops the
    /// painter. Twice is fine.
    pub fn stop(&self) {
        if self.shared.stop.swap(true, Ordering::AcqRel) {
            return;
        }
        self.halt();
        let s = &self.shared;
        s.apps().finish(LAST_SOUND);
        s.controls.shutdown();
        if s.parts.robot.stationary() {
            s.timeline.row("session", json!({ "what": "stationary: remote control was never started" }));
        } else {
            match s.parts.robot.end_session() {
                Ok(()) => s.timeline.row("session", json!({ "what": "remote control ended" })),
                Err(e) => s.timeline.row("session", json!({ "what": "remote control end failed", "error": e.to_string() })),
            }
        }
        let painter = lock(&self.painter).take();
        if let Some(p) = painter
            && p.join().is_err()
        {
            tracing::error!("the panel thread panicked");
        }
        s.timeline.flush();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Shared {
    fn apps(&self) -> MutexGuard<'_, Apps> {
        lock(&self.apps)
    }

    /// What the frame shows.
    fn state(&self, camera_age_ms: Option<u64>) -> PanelState {
        // Before the locks below: an app takes them while the tabs are locked.
        let tab = self.apps().open();
        PanelState {
            status: self.controls.status(),
            camera_age_ms,
            note: lock(&self.trace.note).clone(),
            time_left_s: lock(&self.ends).map(|at| at.saturating_duration_since(Instant::now()).as_secs()),
            end: lock(&self.end_hook).is_some().then(|| self.end_armed.load(Ordering::Acquire)),
            tab,
        }
    }

    fn press(&self, b: PanelButton, by: &str) {
        self.press_as(b, by, true);
    }

    /// A press and its release. A move button's step is taken at once, so the step is never
    /// repeated as a hold however late this thread runs between the two.
    fn click(&self, b: PanelButton, by: &str) {
        self.press_as(b, by, false);
        self.release(b, by);
    }

    /// What `b` stands for on this device: the up and down arrows tilt a pan-tilt camera.
    fn fitting(&self, b: PanelButton) -> PanelButton {
        match b {
            PanelButton::Move(Motion::Forward) if self.parts.robot.pan_tilts() => PanelButton::TiltUp,
            PanelButton::Move(Motion::Back) if self.parts.robot.pan_tilts() => PanelButton::TiltDown,
            b => b,
        }
    }

    /// The way `b` turns this device for as long as it is held, if it does: a pan-tilt camera's.
    fn turns(&self, b: PanelButton) -> Option<Direction> {
        b.way().filter(|way| self.parts.robot.turns_on(*way))
    }

    /// One step of a button that moves the device.
    fn step(&self, b: PanelButton, by: &str) {
        match b {
            PanelButton::Move(m) => self.controls.click(m),
            PanelButton::TiltUp => self.run_line(&format!("U{TILT_DEG}"), by),
            PanelButton::TiltDown => self.run_line(&format!("D{TILT_DEG}"), by),
            _ => {}
        }
    }

    /// A press; a move button stays held when `hold` (a click's step is one step).
    fn press_as(&self, b: PanelButton, by: &str, hold: bool) {
        let b = self.fitting(b);
        // A first click on something else that waits for a second one is forgotten.
        self.apps().disarm();
        if b != PanelButton::EndSession {
            self.end_armed.store(false, Ordering::Release);
        }
        self.trace.input_by(by, format!("press {}", b.label()));
        match b {
            PanelButton::Move(_) | PanelButton::TiltUp | PanelButton::TiltDown => match (b, self.turns(b)) {
                (_, Some(way)) if hold => self.controls.press_turn(way),
                (PanelButton::Move(m), None) if hold => self.controls.press(m),
                _ => self.step(b, by),
            },
            PanelButton::Sound(s) => self.apps().play_macro(&s.label().to_ascii_lowercase()),
            PanelButton::Stop => {
                self.controls.stop();
                self.apps().stop("STOP");
            }
            PanelButton::GoHome => self.controls.go_home(),
            PanelButton::EndSession => self.end_session(),
        }
    }

    /// End session: the first click asks, the second tells the host.
    fn end_session(&self) {
        let Some(hook) = lock(&self.end_hook).clone() else { return };
        let confirmed = self.end_armed.fetch_xor(true, Ordering::AcqRel);
        if confirmed {
            hook();
        }
    }

    fn run_line(&self, text: &str, by: &str) {
        self.trace.input_by(by, format!("line {text}"));
        let ran = self.apps().run_line(text, by);
        // A script has no panel that shows why.
        if by == "script"
            && let Err(why) = ran
        {
            tracing::warn!(error = %why, "a move line was refused");
        }
    }

    fn release(&self, b: PanelButton, by: &str) {
        let b = self.fitting(b);
        let turns = self.turns(b);
        if turns.is_none() && !matches!(b, PanelButton::Move(_)) {
            return;
        }
        self.trace.input_by(by, format!("release {}", b.label()));
        match (turns, b) {
            // A tap is one step.
            (Some(way), _) if self.controls.release_turn(way) => self.step(b, by),
            (None, PanelButton::Move(m)) => self.controls.release(m),
            _ => {}
        }
    }
}

/// Draws the panel about 30 times a second until stopped.
fn paint(s: &Shared) {
    let (w, h) = (s.panel.width(), s.panel.height());
    let mut buf = Vec::new();
    let mut next = Instant::now();
    while !s.stop.load(Ordering::Acquire) {
        let camera = s.parts.camera.latest();
        let now = Instant::now();
        if let Some(frame) = &camera {
            lock(&s.unseen).retain(|&(seq, done)| {
                if frame.captured > done {
                    let after = u64::try_from(frame.captured.duration_since(done).as_millis()).unwrap_or(u64::MAX);
                    s.timeline.row("visible", json!({ "seq": seq, "after_ms": after }));
                    false
                } else {
                    true
                }
            });
        }
        let age = camera.as_ref().map(|f| u64::try_from(now.saturating_duration_since(f.captured).as_millis()).unwrap_or(u64::MAX));
        s.apps().tick();
        let state = s.state(age);
        s.panel.draw(&mut buf, camera.as_ref(), &state);
        s.apps().draw(&mut Canvas::new(&mut buf, w));
        let seen = s.controls.acknowledged().unwrap_or(0);
        s.frames.push_seen(Frame::Rgba { width: w, height: h, stride: w as usize * 4, pixels: &buf }, now, seen);
        if let Some(tap) = s.frame_tap.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            tap(w, h, &buf);
        }
        s.painted.fetch_add(1, Ordering::Relaxed);
        // Frame pacing (not a wait for state).
        next += PAINT_EVERY;
        let now = Instant::now();
        if next < now {
            next = now;
        }
        std::thread::sleep(next - now);
    }
}

/// The model's input on the panel: a left click on a button presses it until the button comes
/// up, the arrow keys hold moves, other mapped keys (and the digits 1–3 typed) click. Everything else
/// is for the open tab. While a line of the device's tab has the focus, typed text, Enter, Backspace
/// and Space go into it. Esc is STOP, always.
pub struct PanelInput {
    shared: Arc<Shared>,
    pointer: (u32, u32),
    /// The left button is down.
    down: bool,
    /// The move or tilt button the mouse holds down.
    mouse: Option<PanelButton>,
    /// Keys down that hold a move.
    keys: Vec<u16>,
}

impl PanelInput {
    /// A click on a tab, or on a button of the open one.
    fn press_tab(&mut self, what: Under) {
        let s = Arc::clone(&self.shared);
        s.end_armed.store(false, Ordering::Release);
        let name = match &what {
            // The buttons of the device's tab need no more than their names.
            Under::Button(name) => s.apps().beside().map_or_else(|| name.clone(), |tab| format!("{} {name}", tab.label())),
            other => other.name(),
        };
        s.trace.input(format!("press {name}"));
        if !matches!(what, Under::Button(_)) {
            s.apps().disarm();
        }
        let switched = match what {
            Under::Tab(tab) => s.apps().switch(tab),
            Under::Button(_) => {
                s.apps().input(Input::Down(self.pointer));
                false
            }
            Under::Active(what) => {
                s.apps().end(what);
                false
            }
            Under::Quieter | Under::Louder => {
                s.apps().turn_volume(what == Under::Louder);
                false
            }
        };
        if switched {
            // What the tab before held is let go.
            for held in std::mem::take(&mut self.keys).into_iter().filter_map(key_action) {
                s.release(held, "model");
            }
            s.controls.release_all();
        }
    }

    fn release_mouse(&mut self) {
        if let Some(held) = self.mouse.take() {
            self.shared.release(held, "model");
        }
    }

    /// Types on another tab than the device's; `count` letters, for the timeline.
    fn typed_on(&self, tab: Tab, count: usize) {
        self.shared.trace.input(format!("type {count} characters on the {} tab", tab.label()));
    }
}

/// What a key types, if it types.
fn letter(vk: u16) -> Option<char> {
    match vk {
        VK_ENTER => Some('\n'),
        VK_BACKSPACE => Some('\u{8}'),
        VK_SPACE => Some(' '),
        _ => char::from_u32(u32::from(vk)).filter(|c| c.is_ascii_uppercase() || c.is_ascii_digit()),
    }
}

impl InputSink for PanelInput {
    fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError> {
        self.pointer = (x, y);
        if self.down {
            self.shared.apps().input(Input::Drag((x, y)));
        }
        Ok(())
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), InputError> {
        if button != Button::Left {
            return Ok(());
        }
        self.down = down;
        self.release_mouse();
        let (x, y) = self.pointer;
        if !down {
            self.shared.apps().input(Input::Up);
            return Ok(());
        }
        let under = self.shared.apps().under((x, y));
        if let Some(what) = under {
            self.press_tab(what);
            return Ok(());
        }
        let button = self.shared.panel.hit(x, y, &self.shared.state(None));
        // A click beside its lines takes the focus from them, also one on a button of the panel.
        if button.is_none() || self.shared.apps().beside().is_none() {
            self.shared.apps().input(Input::Down((x, y)));
        }
        let Some(b) = button else {
            self.shared.end_armed.store(false, Ordering::Release);
            self.shared.trace.input(format!("click at {x},{y} (no button)"));
            return Ok(());
        };
        self.shared.press(b, "model");
        if matches!(b, PanelButton::Move(_) | PanelButton::TiltUp | PanelButton::TiltDown) {
            self.mouse = Some(b);
        }
        Ok(())
    }

    fn wheel(&mut self, _dx: i32, _dy: i32) -> Result<(), InputError> {
        Ok(())
    }

    fn key(&mut self, key: Key, down: bool) -> Result<(), InputError> {
        let vk = key.vk();
        let (beside, typing) = {
            let apps = self.shared.apps();
            (apps.beside(), apps.typing())
        };
        if let Some(tab) = beside
            && !key_holds(vk)
            && vk != VK_ESCAPE
        {
            if let Some(c) = letter(vk) {
                if down {
                    self.typed_on(tab, 1);
                }
                self.shared.apps().input(Input::Key(c, down));
            }
            return Ok(());
        }
        if typing && matches!(vk, VK_ENTER | VK_BACKSPACE | VK_SPACE) {
            if let Some(c) = letter(vk) {
                self.shared.apps().input(Input::Key(c, down));
            }
            return Ok(());
        }
        let Some(b) = key_action(vk) else {
            return Ok(());
        };
        if key_holds(vk) {
            if down && !self.keys.contains(&vk) {
                self.keys.push(vk);
                self.shared.press(b, "model");
            } else if !down {
                self.keys.retain(|&k| k != vk);
                self.shared.release(b, "model");
            }
        } else if down {
            self.shared.click(b, "model");
        }
        Ok(())
    }

    fn text(&mut self, text: &str) -> Result<(), InputError> {
        let mut apps = self.shared.apps();
        if let Some(tab) = apps.beside() {
            self.typed_on(tab, text.chars().count());
        }
        if apps.beside().is_some() || apps.typing() {
            apps.input(Input::Text(text));
            return Ok(());
        }
        drop(apps);
        for c in text.chars() {
            if c.is_ascii_digit()
                && let Some(b) = key_action(u16::from(c as u8))
            {
                self.shared.click(b, "model");
            }
        }
        Ok(())
    }

    fn acknowledged(&self) -> u64 {
        self.shared.controls.acknowledged().unwrap_or(0)
    }
}

/// What the model is told the panel is, before the owner's own instructions: [`controls_guide`], then
/// [`macros_note`], in under 600 characters.
#[must_use]
pub fn panel_guide(book: &Book, steps: Steps, pan_tilts: bool) -> String {
    let guide = controls_guide(steps, pan_tilts);
    let room = 599usize.saturating_sub(guide.len() + 1);
    format!("{guide} {}", macros_note(book, room))
}

/// `first_note` (see [`crate::robot::Robot::first_note`]) and the [`controls_guide`].
#[must_use]
pub fn device_guide(first_note: Option<&str>, steps: Steps, pan_tilts: bool) -> String {
    format!("{}{}", first_note.unwrap_or_default(), controls_guide(steps, pan_tilts))
}

/// How the panel is used: the buttons with the step sizes the run uses (`steps`, as the controls drive
/// them), the move line and the writer. For a pan-tilt camera, the buttons and moves it has. The same
/// for every run of a kind of device.
#[must_use]
pub fn controls_guide(steps: Steps, pan_tilts: bool) -> String {
    let turn = steps.turn_deg.round();
    let head = if pan_tilts {
        format!(
            "Buttons: Tilt up/down {TILT_DEG} deg, Turn left/right {turn} deg, Turn around, STOP; arrow keys do the same. \
Hold one to turn smoothly until you let go. Click MOVE, type, Enter: L45/R90 turn deg, U20/D20 tilt deg, W2 wait s, @name macro, \u{266a}name sound; 12 tokens. NOTES: C5 E5 G5 /fast. "
        )
    } else {
        format!(
            "You drive a robot vacuum through its camera. Buttons: Forward/Back {} cm, Turn left/right {} deg, \
Turn around, STOP, GO HOME; hold one (or an arrow key) to repeat. Click MOVE, type, Enter: F0.6 forward m, B0.3 back, L45/R90 \
turn deg, AL0.5/AR0.5 quarter arc radius m, M0.2,0,0.5 raw (m/s, rad/s, s), W2 wait s, @name macro, \u{266a}name sound; 12 \
tokens, 6 s. NOTES: C5 E5 G5 /fast. ",
            (steps.drive_m * 100.0).round(),
            turn
        )
    };
    format!(
        "{head}Macros: click to play; New opens the writer: type, Preview, look, fix, Save; more under the filters and < >. \
Esc is STOP. STOP when unsure."
    )
}

/// The macros there are now: the pinned ones by name, how many others, and the built-in gestures by
/// name, pinned or not. The gestures are left out, and then long pinned names cut from the end, so that
/// the note is at most `room` bytes where it can be.
#[must_use]
pub fn macros_note(book: &Book, room: usize) -> String {
    let pinned: Vec<&str> = book.pinned().iter().map(String::as_str).collect();
    let others = book.page(Filter::All, 0).total.saturating_sub(pinned.len());
    let letters = book.page(Filter::Letters, 0).total;
    let mut shown = pinned.len();
    loop {
        let names = if shown == 0 { "none".to_owned() } else { pinned[..shown].join(", ") };
        let cut = pinned.len() - shown;
        let more = if cut > 0 { format!(" +{cut}") } else { String::new() };
        let note = format!("Pinned macros: {names}{more}; {others} more and {letters} letters.");
        if note.len() <= room || shown == 0 {
            let with_gestures = format!("{note}{}", gestures_note(book));
            return if with_gestures.len() <= room { with_gestures } else { note };
        }
        shown -= 1;
    }
}

/// How each built-in gesture is played, or nothing when the book has none. One that a saved macro
/// replaced is not named.
fn gestures_note(book: &Book) -> String {
    let names: Vec<String> =
        book.filtered(Filter::Moves).into_iter().filter(|n| book.get(n).is_some_and(|m| m.builtin)).map(|n| format!("@{n}")).collect();
    if names.is_empty() { String::new() } else { format!(" Ready-made gestures for the MOVE line: {}.", names.join(", ")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The explore brief (`briefs/explore.txt`) names what the panel shows: the moves it suggests
    /// parse, and GO HOME and the time left are where it says they are.
    #[test]
    fn the_explore_brief_matches_the_panel() {
        let brief = include_str!("../../skydive-roborock/briefs/explore.txt");
        for line in ["F1.0", "F1.5", "L90", "R90", "B0.3"] {
            let limits = crate::line::Limits { max_velocity: 0.3, max_omega: 0.8, min_ms: 500, max_ms: 5000, step_ms: 500 };
            assert!(crate::line::parse_line(line, &limits).is_ok(), "{line} does not parse");
            assert!(brief.contains(line), "{line}");
        }
        assert!(brief.contains("GO HOME") && brief.contains("time left on the status line"), "{brief}");
        let left = crate::panel::status_lines(&PanelState { time_left_s: Some(50), ..PanelState::default() });
        assert!(left[0].ends_with("0:50 left"), "{left:?}");
        assert!(brief.len() < 1200, "{} characters", brief.len());
    }

    #[test]
    fn a_pan_tilt_cameras_guide_names_what_it_can_do() {
        let g = panel_guide(&Book::new(Vec::new()), Steps::default(), true);
        assert!(g.contains("Tilt up/down 20 deg, Turn left/right 30 deg") && g.contains("U20/D20"), "{g}");
        assert!(!["Forward", "vacuum", "GO HOME", "F0.6"].iter().any(|w| g.contains(w)), "{g}");
    }

    #[test]
    fn a_droid_is_told_of_the_gestures_whatever_it_has_pinned() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("macros.json");
        // The most and longest pins, and a macro of its own in the place of a gesture.
        let names: Vec<String> = (0..8).map(|i| format!("a-long-name-of-{i}")).collect();
        let own = names.iter().map(String::as_str).chain(["shake"]);
        let macros: Vec<_> = own.map(|n| json!({ "name": n, "kind": "moves", "text": "L5 R5" })).collect();
        std::fs::write(&path, json!({ "version": 1, "pinned": names, "macros": macros }).to_string()).unwrap();
        let limits = crate::line::Limits::from(&droid_devices::Bounds::default());
        for pan_tilts in [true, false] {
            let (book, problems) = Book::load(builtins(&limits, pan_tilts), Some(&path), None);
            assert!(problems.is_empty(), "{problems:?}");
            let note = macros_note(&book, 300);
            assert!(note.len() <= 300 && note.contains("a-long-name-of-7;"), "{} characters: {note}", note.len());
            assert!(note.contains("@nod"), "{note}");
            assert_eq!(note.contains("@thinking"), pan_tilts, "{note}");
            assert!(!note.contains("@shake") && !note.contains("@A,"), "{note}");
            assert!(!macros_note(&book, 250).contains("@nod"), "no room: the pins come first");
        }
    }

    #[test]
    fn the_guide_names_the_step_sizes() {
        let book = Book::new(Vec::new());
        let g = panel_guide(&book, Steps::default(), false);
        assert!(g.contains("Forward/Back 30 cm, Turn left/right 30 deg"), "{g}");
        let g = panel_guide(&book, Steps { drive_m: 0.5, turn_deg: 45.0 }, false);
        assert!(g.contains("Forward/Back 50 cm, Turn left/right 45 deg") && !g.contains("30 cm"), "{g}");
        assert!(g.len() < 600, "{} characters", g.len());
        assert_eq!((tilt_token(12.4), tilt_token(-33.0)), ("U12".to_owned(), "D33".to_owned()));
        assert_eq!(step_token(Motion::TurnLeft, Steps::default()), "L30");
        assert_eq!(step_token(Motion::Back, Steps { drive_m: 0.45, turn_deg: 45.0 }), "B0.45");
        assert_eq!(step_token(Motion::TurnRight, Steps { drive_m: 0.3, turn_deg: 12.34 }), "R12.34");
    }
}
