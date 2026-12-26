//! The controller as a Skydive host: the panel is the surface the model sees, its input sink
//! presses the panel's buttons and types into its MOVE and NOTES lines and the macro writer, and
//! every move, sound and input goes on the timeline. Macros (spec 3.4) live in a [`Book`]: the
//! built-in sounds and letters, the session's own, and the owner's shared ones.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use droid_apps::canvas::Canvas;
use droid_apps::notebook::Notebook;
use droid_apps::piano::saved_sound;
use droid_devices::Direction;
use serde_json::json;
use skydive::{Button, Frame, Frames, InputError, InputSink, Key};

use crate::apps::{Apps, Found, Pressed, Tab, TabButton};
use crate::controls::{Controls, Resolver};
use crate::gestures::gestures;
use crate::keys::{key_action, key_holds};
use crate::letters::font;
use crate::line::{Item, Limits, compile_token};
use crate::macros::{Book, Filter, Kind, MAX_MOVES_MS, MAX_NAME, Macro, MacroError, Snapshot};
use crate::moves::{Motion, Steps};
use crate::panel::writer::{TEXT_MAX, Writer};
use crate::panel::{FIELD_MAX, Field, MacroButton, MacroRow, Panel, PanelButton, PanelState, TILT_DEG};
use crate::robot::RobotError;
pub use crate::robot::{Parts, STATIONARY_GUIDE};
use crate::sounds::{SAMPLE_RATE, builtin_sounds, notes};
use crate::timeline::Timeline;

/// How often the panel is drawn.
const PAINT_EVERY: Duration = Duration::from_millis(33);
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

/// The built-in macros for a robot with these limits: the sounds (happy, sad, alarm, twinkle), the
/// gestures (nod, shake...) of a pan-tilt camera or a vacuum, and the letter font (A to Z, 0 to 9, gap).
#[must_use]
pub fn builtins(limits: &Limits, pan_tilts: bool) -> Vec<Macro> {
    let mut all = builtin_sounds();
    all.extend(gestures(pan_tilts));
    all.extend(font(limits));
    all
}

/// The panel's text lines, the macro row's filter, page and modes, and the open writer.
#[derive(Default)]
struct Ui {
    move_text: String,
    notes_text: String,
    focus: Option<Field>,
    filter: Filter,
    page: usize,
    edit: bool,
    writer: Option<Writer>,
    /// New was clicked once over an unsaved draft.
    new_armed: bool,
    /// End session was clicked once.
    end_armed: bool,
}

impl Ui {
    /// The text of field `f`, if it is shown.
    fn text_mut(&mut self, f: Field) -> Option<&mut String> {
        match f {
            Field::Move => Some(&mut self.move_text),
            Field::Notes => Some(&mut self.notes_text),
            Field::Name => self.writer.as_mut().map(|w| &mut w.name),
            Field::Text => self.writer.as_mut().map(|w| &mut w.text),
        }
    }
}

/// The most characters field `f` holds.
fn field_max(f: Field) -> usize {
    match f {
        Field::Move | Field::Notes => FIELD_MAX,
        Field::Name => MAX_NAME,
        Field::Text => TEXT_MAX,
    }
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

/// What Rec has recorded so far, while it is on.
type Recording = Arc<Mutex<Option<Vec<String>>>>;
/// Sees each panel picture as it is handed to the call: width, height, RGBA rows.
type FrameTap = Box<dyn FnMut(u32, u32, &[u8]) + Send>;
/// Takes a line entered into MOVE that is not about moving: `None` when it is one after all, else
/// what to tell the model.
type LineHook = Arc<dyn Fn(&str) -> Option<Result<String, String>> + Send + Sync>;
/// Called when End session was clicked twice.
type EndHook = Arc<dyn Fn() + Send + Sync>;

struct Shared {
    parts: Parts,
    controls: Controls,
    panel: Panel,
    frames: Frames,
    timeline: Arc<Timeline>,
    book: Arc<Mutex<Book>>,
    /// The sound macro playing, and until when.
    sound: Mutex<Option<(String, Instant)>>,
    note: Mutex<Option<String>>,
    /// When the run's time limit ends it, if it has one.
    ends: Mutex<Option<Instant>>,
    ui: Mutex<Ui>,
    rec: Recording,
    inputs: AtomicU64,
    /// Moves finished whose effect has not been seen on camera yet: `(seq, done)`.
    unseen: Arc<Mutex<Vec<(u64, Instant)>>>,
    stop: AtomicBool,
    /// [`App::halt`] has run.
    halted: AtomicBool,
    painted: AtomicU64,
    frame_tap: Mutex<Option<FrameTap>>,
    line_hook: Mutex<Option<LineHook>>,
    end_hook: Mutex<Option<EndHook>>,
    /// The tabs, where the host offers them.
    apps: Mutex<Option<Apps>>,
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
        let controls = Controls::start(Arc::clone(&parts.robot));
        let limits = controls.limits();
        let (mut book, problems) = Book::load(builtins(&limits, parts.robot.pan_tilts()), files.own.as_deref(), files.shared.as_deref());
        book.set_limits(limits);
        for p in &problems {
            timeline.row("macros", json!({ "problem": p }));
        }
        let book = Arc::new(Mutex::new(book));
        controls.set_resolver(Arc::clone(&book) as Arc<dyn Resolver>);
        controls.set_speaker(Arc::clone(&parts.speaker));
        let unseen = Arc::new(Mutex::new(Vec::new()));
        let rec: Recording = Arc::new(Mutex::new(None));
        {
            let (timeline, unseen, rec) = (Arc::clone(&timeline), Arc::clone(&unseen), Arc::clone(&rec));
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
        let shared = Arc::new(Shared {
            parts,
            controls,
            panel,
            frames,
            timeline,
            book,
            sound: Mutex::new(None),
            note: Mutex::new(problems.first().map(|p| format!("macros: {p}"))),
            ends: Mutex::new(None),
            ui: Mutex::new(Ui::default()),
            rec,
            inputs: AtomicU64::new(0),
            unseen,
            stop: AtomicBool::new(false),
            halted: AtomicBool::new(false),
            painted: AtomicU64::new(0),
            frame_tap: Mutex::new(None),
            line_hook: Mutex::new(None),
            end_hook: Mutex::new(None),
            apps: Mutex::new(None),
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

    /// Offers every line entered into MOVE to `hook` first: it may take the line and say how that
    /// went, which the panel shows, or answer `None` to have it driven as a move line.
    pub fn on_line(&self, hook: impl Fn(&str) -> Option<Result<String, String>> + Send + Sync + 'static) {
        *lock(&self.shared.line_hook) = Some(Arc::new(hook));
    }

    /// Shows the End session button, and calls `hook` when it was clicked twice in a row. Without a hook
    /// there is no such button.
    pub fn on_end(&self, hook: impl Fn() + Send + Sync + 'static) {
        *lock(&self.shared.end_hook) = Some(Arc::new(hook));
    }

    /// Forgets a first click on End session: the next one is a first one again.
    pub fn disarm_end(&self) {
        self.shared.ui().end_armed = false;
    }

    /// Gives the panel its tabs: the device, the piano, and the notebook in `found`.
    pub fn offer_apps(&self, found: Found) {
        let s = &self.shared;
        *lock(&s.apps) = Some(Apps::new(s.panel, !self.pan_tilts(), Arc::clone(&s.parts.speaker), found));
    }

    /// Ends every sound of the piano and lets go of its keys.
    pub fn hush(&self) {
        self.shared.hush();
    }

    /// The notebook, if it has changed since the last time.
    #[must_use]
    pub fn notebook_changes(&self) -> Option<Notebook> {
        lock(&self.shared.apps).as_mut()?.changes()
    }

    /// Whether the notebook could be written where it is kept; the droid is shown when it could not.
    /// `true` for the first failure in a row.
    pub fn notebook_stored(&self, ok: bool) -> bool {
        lock(&self.shared.apps).as_mut().is_some_and(|apps| apps.stored(ok))
    }

    /// Panels drawn so far.
    #[must_use]
    pub fn painted(&self) -> u64 {
        self.shared.painted.load(Ordering::Relaxed)
    }

    /// A line shown under the status line (`None` clears it).
    pub fn set_note(&self, note: Option<String>) {
        *lock(&self.shared.note) = note;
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

    /// Presses and releases: one step, one sound, STOP, GO HOME, Go or Play.
    pub fn click(&self, b: PanelButton) {
        self.shared.click(b, "script");
    }

    /// Runs a move line, as if typed into MOVE (a bad token shows on the status line).
    pub fn run_line(&self, text: &str) {
        self.shared.run_line(text, "script");
    }

    /// The text in field `f` (empty for a writer field while the writer is closed).
    #[must_use]
    pub fn field_text(&self, f: Field) -> String {
        lock(&self.shared.ui).text_mut(f).map_or_else(String::new, |t| t.clone())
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
            s.hush();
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
        s.hush();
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
    /// Notes an input on the timeline; any input counts as an action (a line keeps driving).
    fn input_row(&self, by: &str, what: String) {
        self.controls.action();
        let seq = self.inputs.fetch_add(1, Ordering::Relaxed) + 1;
        self.timeline.row("input", json!({ "seq": seq, "by": by, "what": what }));
    }

    /// The open tab, on a panel that has tabs.
    fn tab(&self) -> Option<Tab> {
        lock(&self.apps).as_ref().map(Apps::open)
    }

    /// The open tab when it is not the device's.
    fn other_tab(&self) -> Option<Tab> {
        self.tab().filter(|t| !t.is_device())
    }

    fn hush(&self) {
        if let Some(apps) = lock(&self.apps).as_mut() {
            apps.hush();
        }
    }

    /// The tab's button under `p`, if any.
    fn tab_button(&self, p: (u32, u32)) -> Option<TabButton> {
        lock(&self.apps).as_ref()?.hit(p)
    }

    /// Forgets first clicks that wait for a second one, but the one on `b`.
    fn disarm(&self, b: Option<PanelButton>) {
        let mut ui = self.ui();
        if b != Some(PanelButton::MacroNew) {
            ui.new_armed = false;
        }
        if b != Some(PanelButton::EndSession) {
            ui.end_armed = false;
        }
        if let Some(w) = ui.writer.as_mut() {
            if b != Some(PanelButton::Delete) {
                w.delete_armed = false;
            }
            if b != Some(PanelButton::Save) {
                w.replace_armed = None;
            }
        }
    }

    /// Presses a button of a tab or of the bar.
    fn press_tab(&self, b: TabButton, by: &str) {
        self.disarm(None);
        self.input_row(by, format!("press {}", b.label()));
        let camera = (b == TabButton::SavePicture).then(|| self.parts.camera.latest()).flatten();
        let pressed = lock(&self.apps).as_mut().map(|apps| apps.press(b, camera.as_ref()));
        match pressed {
            Some(Pressed::Switched) => self.left_tab(),
            Some(Pressed::Tune(text)) => self.name_tune(text),
            Some(Pressed::Done) | None => {}
        }
    }

    /// Lets go of what the tab before held.
    fn left_tab(&self) {
        self.controls.release_all();
        self.ui().focus = None;
    }

    /// Opens a recorded tune in the writer, which is on the device's tab.
    fn name_tune(&self, text: String) {
        {
            let mut ui = self.ui();
            if ui.writer.as_ref().is_some_and(Writer::unsaved) {
                drop(ui);
                if let Some(apps) = lock(&self.apps).as_mut() {
                    apps.say("Save or cancel the open macro first");
                }
                return;
            }
            let mut writer = Writer { text, ..Writer::new(Kind::Sound) };
            writer.check(&self.book());
            ui.writer = Some(writer);
        }
        if let Some(apps) = lock(&self.apps).as_mut() {
            apps.back_to_device();
        }
        self.left_tab();
        self.ui().focus = Some(Field::Name);
        self.set_note("your tune: name it and Save".to_owned());
    }

    fn ui(&self) -> MutexGuard<'_, Ui> {
        lock(&self.ui)
    }

    fn book(&self) -> MutexGuard<'_, Book> {
        lock(&self.book)
    }

    fn set_note(&self, note: String) {
        *lock(&self.note) = Some(note);
    }

    /// Adds move-line tokens to the recording, while Rec is on.
    fn record(&self, tokens: &str) {
        if let Some(r) = lock(&self.rec).as_mut() {
            r.extend(tokens.split_whitespace().map(str::to_owned));
        }
    }

    /// What the panel shows (locks: the UI, then the book, then the leaves).
    fn state(&self, camera_age_ms: Option<u64>) -> PanelState {
        let now = Instant::now();
        let sound = {
            let mut sound = lock(&self.sound);
            if sound.as_ref().is_some_and(|(_, until)| *until <= now) {
                *sound = None;
            }
            sound.as_ref().map(|(s, _)| s.clone())
        };
        let mut ui = self.ui();
        let book = self.book();
        let page = book.page(ui.filter, ui.page);
        ui.page = page.page;
        let buttons = page
            .items
            .iter()
            .filter_map(|n| book.get(n).map(|m| MacroButton { name: m.name.clone(), kind: m.kind, pinned: book.is_pinned(&m.name) }))
            .collect();
        let macros = MacroRow { buttons, filter: ui.filter, page_label: page.label(), edit: ui.edit, rec: lock(&self.rec).is_some() };
        let writer = ui.writer.as_ref().map(|w| w.view(&book));
        PanelState {
            status: self.controls.status(),
            camera_age_ms,
            note: lock(&self.note).clone(),
            time_left_s: lock(&self.ends).map(|at| at.saturating_duration_since(now).as_secs()),
            sound_playing: sound,
            move_text: ui.move_text.clone(),
            notes_text: ui.notes_text.clone(),
            focus: ui.focus,
            macros,
            writer,
            end: lock(&self.end_hook).is_some().then_some(ui.end_armed),
            tab: self.tab(),
        }
    }

    /// What a press is called on the timeline: the button's label, or the macro's name.
    fn press_label(&self, b: PanelButton) -> String {
        match b {
            PanelButton::Macro(i) => {
                let ui = self.ui();
                let book = self.book();
                book.page(ui.filter, ui.page).items.get(i).map_or_else(|| format!("macro slot {}", i + 1), |n| format!("macro {n}"))
            }
            PanelButton::Filter(f) => format!("filter {}", f.label()),
            PanelButton::Tab(k) => format!("tab {}", k.label()),
            b => b.label().to_owned(),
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
            PanelButton::TiltUp => _ = self.run_line(&format!("U{TILT_DEG}"), by),
            PanelButton::TiltDown => _ = self.run_line(&format!("D{TILT_DEG}"), by),
            _ => {}
        }
    }

    /// A press; a move button stays held when `hold` (a click's step is one step).
    fn press_as(&self, b: PanelButton, by: &str, hold: bool) {
        let b = self.fitting(b);
        // A first click on Delete, Save, New or End session waits for a second one; any other press forgets it.
        self.disarm(Some(b));
        match b {
            PanelButton::Field(f) => {
                self.input_row(by, format!("focus {}", f.label()));
                let mut ui = self.ui();
                if ui.text_mut(f).is_some() {
                    ui.focus = Some(f);
                }
                return;
            }
            PanelButton::Go => return self.enter(Field::Move, by),
            PanelButton::Play => return self.enter(Field::Notes, by),
            _ => {}
        }
        self.input_row(by, format!("press {}", self.press_label(b)));
        match b {
            PanelButton::Move(_) | PanelButton::TiltUp | PanelButton::TiltDown => match (b, self.turns(b)) {
                (_, Some(way)) if hold => self.controls.press_turn(way),
                (PanelButton::Move(m), None) if hold => self.controls.press(m),
                _ => self.step(b, by),
            },
            PanelButton::Sound(s) => self.play_macro(&s.label().to_ascii_lowercase()),
            PanelButton::Stop => {
                self.controls.stop();
                self.hush();
            }
            PanelButton::GoHome => self.controls.go_home(),
            PanelButton::EndSession => self.end_session(),
            PanelButton::MacroNew => {
                let mut ui = self.ui();
                // An unsaved draft is dropped only on a second click.
                if ui.writer.as_ref().is_some_and(Writer::unsaved) && !ui.new_armed {
                    ui.new_armed = true;
                    drop(ui);
                    self.set_note("New: the open draft is not saved; click New again to drop it".to_owned());
                    return;
                }
                let kind = if ui.filter == Filter::Sounds { Kind::Sound } else { Kind::Moves };
                ui.writer = Some(Writer::new(kind));
                ui.focus = Some(Field::Text);
                ui.edit = false;
                ui.new_armed = false;
            }
            PanelButton::MacroEdit => {
                let mut ui = self.ui();
                ui.edit = !ui.edit;
            }
            PanelButton::MacroRec => self.toggle_rec(),
            PanelButton::Filter(f) => {
                let mut ui = self.ui();
                ui.filter = f;
                ui.page = 0;
            }
            PanelButton::PagePrev => {
                let mut ui = self.ui();
                ui.page = ui.page.saturating_sub(1);
            }
            PanelButton::PageNext => {
                let mut ui = self.ui();
                let page = self.book().page(ui.filter, ui.page);
                ui.page = (page.page + 1).min(page.pages - 1);
            }
            PanelButton::Macro(i) => self.macro_clicked(i),
            PanelButton::Tab(k) => {
                let mut ui = self.ui();
                let book = self.book();
                if let Some(w) = ui.writer.as_mut() {
                    w.kind = k;
                    w.check(&book);
                }
            }
            PanelButton::Preview => self.check_writer(),
            PanelButton::Try => self.try_writer(),
            PanelButton::Save => self.save_writer(),
            PanelButton::Cancel => {
                let mut ui = self.ui();
                ui.writer = None;
                ui.focus = None;
            }
            PanelButton::Delete => self.delete_writer(),
            PanelButton::Pin => self.pin_writer(),
            PanelButton::Go | PanelButton::Play | PanelButton::Field(_) => {}
        }
    }

    /// End session: the first click asks, the second tells the host.
    fn end_session(&self) {
        let Some(hook) = lock(&self.end_hook).clone() else { return };
        let confirmed = {
            let mut ui = self.ui();
            ui.end_armed = !ui.end_armed;
            !ui.end_armed
        };
        if confirmed {
            hook();
        }
    }

    /// A macro button: plays it, or in edit mode opens it in the writer.
    fn macro_clicked(&self, i: usize) {
        let name = {
            let mut ui = self.ui();
            let book = self.book();
            let Some(name) = book.page(ui.filter, ui.page).items.get(i).cloned() else {
                return;
            };
            if ui.edit {
                if let Some(m) = book.get(&name) {
                    ui.writer = Some(Writer::open(m, book.is_own(&name), &book));
                    ui.focus = Some(Field::Text);
                }
                ui.edit = false;
                return;
            }
            name
        };
        self.play_macro(&name);
    }

    /// Plays macro `name`: a sound at once, moves through the queue (after what is queued).
    fn play_macro(&self, name: &str) {
        let kind = self.book().get(name).map(|m| m.kind);
        match kind {
            None => self.set_note(format!("{name} is missing")),
            Some(Kind::Sound) => {
                self.record(&format!("\u{266a}{name}"));
                let samples = self.book().sound(name);
                self.play_samples(name, samples);
            }
            Some(Kind::Moves) => {
                self.record(&format!("@{name}"));
                if let Err(e) = self.queue_macro(name, 1.0) {
                    tracing::debug!(error = %e, "macro refused");
                }
            }
        }
    }

    /// Queues move macro `name` at `scale`, played on its own: up to its own cap (60 s, or 120 s
    /// for a word built from other macros), not a line's 6 s.
    fn queue_macro(&self, name: &str, scale: f64) -> Result<(), String> {
        let cap = self.book().get(name).map_or(MAX_MOVES_MS, Macro::cap_ms);
        self.controls.run_macro_within(vec![Item::Macro { name: name.to_owned(), scale }], cap)
    }

    /// Rec: starts recording, or stops and opens what was recorded in the writer.
    fn toggle_rec(&self) {
        let recorded = {
            let mut rec = lock(&self.rec);
            let Some(tokens) = rec.take() else {
                *rec = Some(Vec::new());
                drop(rec);
                self.set_note("recording: drive, then click Rec again".to_owned());
                return;
            };
            tokens
        };
        if recorded.is_empty() {
            self.set_note("Rec: nothing was recorded".to_owned());
            return;
        }
        let mut ui = self.ui();
        let book = self.book();
        ui.writer = Some(Writer::recorded(&recorded, &book));
        ui.focus = Some(Field::Name);
        drop(book);
        drop(ui);
        self.set_note("recorded: name it and Save".to_owned());
    }

    /// Preview: checks the writer's text and draws it.
    fn check_writer(&self) {
        let mut ui = self.ui();
        let book = self.book();
        if let Some(w) = ui.writer.as_mut() {
            w.check(&book);
        }
    }

    /// Try on robot: plays the writer's text without saving it.
    fn try_writer(&self) {
        let Some((kind, name, text)) = self.ui().writer.as_ref().map(|w| (w.kind, w.draft_name().to_owned(), w.text.clone())) else {
            return;
        };
        self.check_writer();
        match kind {
            Kind::Moves => {
                let cap = Macro::moves(&name, &text, &[]).cap_ms();
                let items = self.book().expand(&text);
                let queued = items.map_err(|e| e.to_string()).and_then(|items| self.controls.run_macro_within(items, cap));
                if let Err(e) = queued
                    && let Some(w) = self.ui().writer.as_mut()
                {
                    w.summary = e;
                    w.ok = false;
                }
            }
            Kind::Sound => self.play_samples(&name, saved_sound(&text)),
        }
    }

    /// Writes the macros file after a change, outside the UI and book locks; a failure is shown
    /// (the change holds for this run).
    fn write_macros(&self, snapshot: Option<Snapshot>, what: &str) {
        if let Some(Err(e)) = snapshot.map(Snapshot::write) {
            self.timeline.row("macros", json!({ "problem": e.to_string() }));
            self.set_note(format!("{what} for this run only: {e}"));
        }
    }

    /// Save: stores the open macro (a name taken asks first) and closes the writer.
    fn save_writer(&self) {
        let mut ui = self.ui();
        let mut book = self.book();
        let Some(w) = ui.writer.as_mut() else {
            return;
        };
        let name = w.name.trim().to_owned();
        let m = match w.kind {
            Kind::Moves => match book.draft_moves(&name, &w.text) {
                Ok(m) => m,
                Err(e) => {
                    w.check(&book);
                    w.summary = e.to_string();
                    return;
                }
            },
            Kind::Sound => Macro::sound(&name, w.text.trim()),
        };
        // A name taken (the open macro's own included) is replaced only on a second Save.
        let replace = w.replace_armed.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(&name));
        match book.save_staged(m, replace) {
            Ok(saved) => {
                let (pinned, pin_snapshot) = if w.pin && !book.is_pinned(&name) {
                    match book.pin_staged(&name, true) {
                        Ok(s) => (None, s),
                        Err(e) => (Some(e), None),
                    }
                } else {
                    (None, None)
                };
                ui.writer = None;
                ui.focus = None;
                drop(book);
                drop(ui);
                self.timeline.row("macro", json!({ "saved": name }));
                self.set_note(match pinned {
                    Some(e) => format!("saved {name}, not pinned: {e}"),
                    None => format!("saved {name}"),
                });
                // The pin's snapshot is newer and holds the save too.
                self.write_macros(pin_snapshot.or(saved), &format!("saved {name}"));
            }
            Err(e) => {
                w.check(&book);
                if matches!(e, MacroError::Exists(_)) {
                    w.replace_armed = Some(name);
                }
                w.summary = e.to_string();
                w.ok = false;
            }
        }
    }

    /// Delete: the first click asks, the second deletes the open saved macro.
    fn delete_writer(&self) {
        let mut ui = self.ui();
        let mut book = self.book();
        let Some(w) = ui.writer.as_mut() else {
            return;
        };
        let Some(name) = w.editing.clone().filter(|n| book.is_own(n)) else {
            return;
        };
        if !w.delete_armed {
            w.delete_armed = true;
            return;
        }
        match book.delete_staged(&name) {
            Ok((users, snapshot)) => {
                ui.writer = None;
                ui.focus = None;
                drop(book);
                drop(ui);
                self.timeline.row("macro", json!({ "deleted": name, "used_by": users }));
                self.set_note(if users.is_empty() {
                    format!("deleted {name}")
                } else {
                    format!("deleted {name} · {} played it and now say {name} is missing", users.join(", "))
                });
                self.write_macros(snapshot, &format!("deleted {name}"));
            }
            Err(e) => {
                w.delete_armed = false;
                w.summary = e.to_string();
                w.ok = false;
            }
        }
    }

    /// Pin: pins or unpins the open macro (a draft, once it is saved).
    fn pin_writer(&self) {
        let mut ui = self.ui();
        let mut book = self.book();
        let Some(w) = ui.writer.as_mut() else {
            return;
        };
        let name = w.name.trim().to_owned();
        if book.get(&name).is_none() {
            w.pin = !w.pin;
            return;
        }
        let on = !book.is_pinned(&name);
        match book.pin_staged(&name, on) {
            Ok(snapshot) => {
                drop(book);
                drop(ui);
                self.write_macros(snapshot, if on { "pinned" } else { "unpinned" });
            }
            Err(e) => {
                w.summary = e.to_string();
                w.ok = false;
            }
        }
    }

    /// Runs the MOVE line or plays the NOTES line: Go, Play, or Enter in the field. A line that
    /// runs is cleared; a refused one stays to be fixed. Enter in the writer is Preview.
    fn enter(&self, f: Field, by: &str) {
        if f.in_writer() {
            return self.check_writer();
        }
        let Some(text) = self.ui().text_mut(f).map(|t| t.trim().to_owned()) else {
            return;
        };
        let ok = match f {
            Field::Move => self.run_line(&text, by),
            _ => self.play_notes(&text, by),
        };
        if ok && let Some(t) = self.ui().text_mut(f) {
            t.clear();
        }
    }

    fn run_line(&self, text: &str, by: &str) -> bool {
        self.input_row(by, format!("line {text}"));
        let hook = lock(&self.line_hook).clone();
        if let Some(taken) = hook.and_then(|hook| hook(text)) {
            return match taken {
                Ok(told) => {
                    self.controls.forget_refused();
                    self.set_note(told);
                    true
                }
                Err(why) => {
                    self.refused(by, "line", &why);
                    self.set_note(why);
                    false
                }
            };
        }
        // A line of one `@name` (or `@name*0.5`) is a macro played on its own (spec 3.6): it may
        // queue up to the macro's own cap, not a line's 6 s.
        if let Some((name, scale)) = self.lone_macro(text) {
            return match self.queue_macro(&name, scale) {
                Ok(()) => {
                    self.record(text);
                    true
                }
                Err(e) => {
                    self.refused(by, "macro", &e);
                    false
                }
            };
        }
        match self.controls.run_line(text) {
            Ok(()) => {
                self.record(text);
                true
            }
            Err(e) => {
                self.refused(by, "move line", &e.to_string());
                false
            }
        }
    }

    /// Notes a refused line on the timeline. A script has no panel to show it on, so it is also
    /// a warning there.
    fn refused(&self, by: &str, what: &str, why: &str) {
        self.timeline.row("refused", json!({ "by": by, "what": what, "why": why }));
        if by == "script" {
            tracing::warn!(error = %why, "{what} refused");
        } else {
            tracing::debug!(error = %why, "{what} refused");
        }
    }

    /// The move macro and scale of a line that is one `@name[*scale]` token and nothing else.
    fn lone_macro(&self, text: &str) -> Option<(String, f64)> {
        let mut tokens = text.split_whitespace();
        let (Some(tok), None) = (tokens.next(), tokens.next()) else {
            return None;
        };
        let book = self.book();
        let items = compile_token(tok, &book.limits()).ok()?;
        let [Item::Macro { name, scale }] = items.as_slice() else {
            return None;
        };
        book.get(name).filter(|m| m.kind == Kind::Moves).map(|m| (m.name.clone(), *scale))
    }

    fn play_notes(&self, text: &str, by: &str) -> bool {
        self.input_row(by, format!("notes {text}"));
        let played = notes(text).and_then(|samples| self.parts.speaker.play(&samples).map_err(|e| e.to_string()));
        self.timeline.row("sound", json!({ "notes": text, "ok": played.is_ok() }));
        match played {
            Ok(()) => true,
            Err(e) => {
                self.set_note(format!("NOTES: {e}"));
                false
            }
        }
    }

    /// Edits the focused field: typed text, Enter, Backspace. False when no field has focus.
    fn type_into(&self, text: &str, by: &str) -> bool {
        let Some(f) = self.ui().focus else {
            return false;
        };
        for c in text.chars() {
            match c {
                '\n' | '\r' => self.enter(f, by),
                c if c == '\u{8}' || !c.is_control() => {
                    let mut ui = self.ui();
                    if let Some(w) = ui.writer.as_mut() {
                        w.disarm();
                    }
                    let Some(field) = ui.text_mut(f) else {
                        return true;
                    };
                    if c == '\u{8}' {
                        field.pop();
                    } else if field.chars().count() < field_max(f) {
                        field.push(c);
                    }
                }
                _ => {}
            }
        }
        true
    }

    /// Types on another tab than the device's.
    fn write_on_tab(&self, text: &str) {
        self.input_row("model", format!("type {} characters on the {} tab", text.chars().count(), self.tab().map_or("", Tab::label)));
        if let Some(apps) = lock(&self.apps).as_mut() {
            apps.write(text);
        }
    }

    fn release(&self, b: PanelButton, by: &str) {
        let b = self.fitting(b);
        let turns = self.turns(b);
        if turns.is_none() && !matches!(b, PanelButton::Move(_)) {
            return;
        }
        self.input_row(by, format!("release {}", b.label()));
        match (turns, b) {
            // A tap is one step.
            (Some(way), _) if self.controls.release_turn(way) => self.step(b, by),
            (None, PanelButton::Move(m)) => self.controls.release(m),
            _ => {}
        }
    }

    /// Plays a sound's samples now (refused while another plays) and shows it playing.
    fn play_samples(&self, name: &str, samples: Result<Vec<i16>, String>) {
        let result = samples.and_then(|s| self.parts.speaker.play(&s).map(|()| s.len()).map_err(|e| e.to_string()));
        let ok = result.is_ok();
        match result {
            Ok(len) => {
                let len = Duration::from_millis(u64::try_from(len).unwrap_or(0) * 1000 / u64::from(SAMPLE_RATE));
                *lock(&self.sound) = Some((name.to_owned(), Instant::now() + len));
            }
            Err(e) => self.set_note(format!("{name}: {e}")),
        }
        self.timeline.row("sound", json!({ "sound": name, "ok": ok }));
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
        let state = s.state(age);
        s.panel.draw(&mut buf, camera.as_ref(), &state);
        if let Some(apps) = lock(&s.apps).as_mut() {
            apps.check();
            apps.draw(&mut Canvas::new(&mut buf, w));
        }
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
/// up, the arrow keys hold moves, other mapped keys (and the digits 1–3 typed) click. A click on
/// a text line (MOVE, NOTES, the writer's name and text) focuses it: typed text then goes into it,
/// Enter runs it (Preview in the writer) and Backspace deletes; a click on anything else but Go,
/// Play and the writer's buttons takes the focus away. Esc is STOP, always.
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
    /// A key on another tab than the device's, but Esc and the arrows, which do the same on each.
    fn tab_key(&self, vk: u16, down: bool) {
        let letter;
        let typed = match vk {
            VK_ENTER => "\n",
            VK_BACKSPACE => "\u{8}",
            VK_SPACE => " ",
            _ => {
                let Some(c) = char::from_u32(u32::from(vk)).filter(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) else { return };
                if self.shared.tab() == Some(Tab::Piano) {
                    if lock(&self.shared.apps).as_mut().is_some_and(|apps| apps.letter(c, down)) {
                        self.shared.controls.action();
                    }
                    return;
                }
                letter = c.to_string();
                &letter
            }
        };
        if down {
            self.shared.write_on_tab(typed);
        }
    }
}

impl InputSink for PanelInput {
    fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError> {
        self.pointer = (x, y);
        if self.down
            && let Some(apps) = lock(&self.shared.apps).as_mut()
        {
            apps.pointer_move((x, y));
        }
        Ok(())
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), InputError> {
        if button != Button::Left {
            return Ok(());
        }
        self.down = down;
        if down {
            if let Some(b) = self.shared.tab_button(self.pointer) {
                if let Some(held) = self.mouse.take() {
                    self.shared.release(held, "model");
                }
                if matches!(b, TabButton::Open(_) | TabButton::SaveTune) {
                    for held in std::mem::take(&mut self.keys).into_iter().filter_map(key_action) {
                        self.shared.release(held, "model");
                    }
                }
                self.shared.press_tab(b, "model");
                return Ok(());
            }
            let state = self.shared.state(None);
            let Some(b) = self.shared.panel.hit(self.pointer.0, self.pointer.1, &state) else {
                {
                    let mut ui = self.shared.ui();
                    ui.focus = None;
                    ui.end_armed = false;
                }
                let on_page = lock(&self.shared.apps).as_mut().is_some_and(|apps| apps.pointer_down(self.pointer));
                let what = if on_page { "on the page" } else { "no button" };
                self.shared.input_row("model", format!("click at {},{} ({what})", self.pointer.0, self.pointer.1));
                return Ok(());
            };
            let keeps_focus = matches!(
                b,
                PanelButton::Field(_)
                    | PanelButton::Go
                    | PanelButton::Play
                    | PanelButton::Tab(_)
                    | PanelButton::Preview
                    | PanelButton::Try
                    | PanelButton::Save
                    | PanelButton::Delete
                    | PanelButton::Pin
            );
            if !keeps_focus {
                self.shared.ui().focus = None;
            }
            if let Some(held) = self.mouse.take() {
                self.shared.release(held, "model");
            }
            self.shared.press(b, "model");
            if matches!(b, PanelButton::Move(_) | PanelButton::TiltUp | PanelButton::TiltDown) {
                self.mouse = Some(b);
            }
        } else {
            if let Some(held) = self.mouse.take() {
                self.shared.release(held, "model");
            }
            if let Some(apps) = lock(&self.shared.apps).as_mut() {
                apps.pointer_up();
            }
        }
        Ok(())
    }

    fn wheel(&mut self, _dx: i32, _dy: i32) -> Result<(), InputError> {
        Ok(())
    }

    fn key(&mut self, key: Key, down: bool) -> Result<(), InputError> {
        let vk = key.vk();
        if self.shared.ui().focus.is_some() && matches!(vk, VK_ENTER | VK_BACKSPACE | VK_SPACE) {
            if down {
                let typed = match vk {
                    VK_ENTER => "\n",
                    VK_BACKSPACE => "\u{8}",
                    _ => " ",
                };
                self.shared.type_into(typed, "model");
            }
            return Ok(());
        }
        if self.shared.other_tab().is_some() && !key_holds(vk) && vk != VK_ESCAPE {
            self.tab_key(vk, down);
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
        if self.shared.other_tab().is_some() {
            self.shared.write_on_tab(text);
            return Ok(());
        }
        if self.shared.type_into(text, "model") {
            return Ok(());
        }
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
            let limits = Limits { max_velocity: 0.3, max_omega: 0.8, min_ms: 500, max_ms: 5000, step_ms: 500 };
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
        let limits = Limits::from(&droid_devices::Bounds::default());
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
