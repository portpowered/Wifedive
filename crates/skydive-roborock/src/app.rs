//! The controller as a Skydive host: the panel is the surface the model sees, its input sink
//! presses the panel's buttons and types into its MOVE and NOTES lines, and every move, sound and
//! input goes on the timeline.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::json;
use skydive::{Button, Frame, Frames, InputError, InputSink, Key};

use crate::controls::{Controls, Resolver};
use crate::keys::{key_action, key_holds};
use crate::line::Item;
use crate::moves::Motion;
use crate::panel::{FIELD_MAX, Field, Panel, PanelButton, PanelState};
use crate::robot::{Camera, Robot, RobotError, Speaker};
use crate::sounds::{SAMPLE_RATE, Sound, notes, pcm};
use crate::timeline::Timeline;

/// How often the panel is drawn.
const PAINT_EVERY: Duration = Duration::from_millis(33);
const VK_BACKSPACE: u16 = 0x08;
const VK_ENTER: u16 = 0x0D;
const VK_SPACE: u16 = 0x20;

/// The built-in sounds by name for `♪name` in a move line (`♪happy`, `♪sad`, `♪alarm`); no
/// macros yet.
struct BuiltInSounds;

impl Resolver for BuiltInSounds {
    fn moves(&self, name: &str, _scale: f64) -> Result<Vec<Item>, String> {
        Err(format!("no macro named {name}"))
    }

    fn sound(&self, name: &str) -> Result<Vec<i16>, String> {
        Sound::ALL.into_iter().find(|s| s.label().eq_ignore_ascii_case(name)).map(pcm).ok_or_else(|| format!("no sound named {name}"))
    }
}

/// The MOVE and NOTES lines and which has focus.
#[derive(Default)]
struct Fields {
    move_text: String,
    notes_text: String,
    focus: Option<Field>,
}

impl Fields {
    fn text_mut(&mut self, f: Field) -> &mut String {
        match f {
            Field::Move => &mut self.move_text,
            Field::Notes => &mut self.notes_text,
        }
    }
}

/// The robot the panel drives: its moves, camera and speaker.
#[derive(Clone)]
pub struct Parts {
    pub robot: Arc<dyn Robot>,
    pub camera: Arc<dyn Camera>,
    pub speaker: Arc<dyn Speaker>,
}

struct Shared {
    parts: Parts,
    controls: Controls,
    panel: Panel,
    frames: Frames,
    timeline: Arc<Timeline>,
    /// The sound playing, and until when.
    sound: Mutex<Option<(Sound, Instant)>>,
    note: Mutex<Option<String>>,
    fields: Mutex<Fields>,
    inputs: AtomicU64,
    /// Moves finished whose effect has not been seen on camera yet: `(seq, done)`.
    unseen: Arc<Mutex<Vec<(u64, Instant)>>>,
    stop: AtomicBool,
    painted: AtomicU64,
}

/// The running controller.
pub struct App {
    shared: Arc<Shared>,
    painter: Mutex<Option<JoinHandle<()>>>,
}

impl App {
    /// Starts remote control, the controls, and the painter drawing the panel into `frames`.
    ///
    /// # Errors
    /// The robot refused to start remote control.
    pub fn start(parts: Parts, frames: Frames, panel: Panel, timeline: Arc<Timeline>) -> Result<App, RobotError> {
        parts.robot.start_session()?;
        timeline.row("session", json!({ "what": "remote control started" }));
        let controls = Controls::start(Arc::clone(&parts.robot));
        controls.set_resolver(Arc::new(BuiltInSounds));
        controls.set_speaker(Arc::clone(&parts.speaker));
        let unseen = Arc::new(Mutex::new(Vec::new()));
        {
            let (timeline, unseen) = (Arc::clone(&timeline), Arc::clone(&unseen));
            controls.on_move(move |m| {
                timeline.moved(&m);
                if m.result.is_ok() {
                    unseen.lock().unwrap_or_else(PoisonError::into_inner).push((m.seq, m.done));
                }
            });
        }
        let shared = Arc::new(Shared {
            parts,
            controls,
            panel,
            frames,
            timeline,
            sound: Mutex::new(None),
            note: Mutex::new(None),
            fields: Mutex::new(Fields::default()),
            inputs: AtomicU64::new(0),
            unseen,
            stop: AtomicBool::new(false),
            painted: AtomicU64::new(0),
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
        PanelInput { shared: Arc::clone(&self.shared), pointer: (0, 0), mouse: None, keys: Vec::new() }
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

    /// Panels drawn so far.
    #[must_use]
    pub fn painted(&self) -> u64 {
        self.shared.painted.load(Ordering::Relaxed)
    }

    /// A line shown under the status line (`None` clears it).
    pub fn set_note(&self, note: Option<String>) {
        *self.shared.note.lock().unwrap_or_else(PoisonError::into_inner) = note;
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
        self.shared.press(b, "script");
        self.shared.release(b, "script");
    }

    /// Runs a move line, as if typed into MOVE (a bad token shows on the status line).
    pub fn run_line(&self, text: &str) {
        self.shared.run_line(text, "script");
    }

    /// The text in field `f`.
    #[must_use]
    pub fn field_text(&self, f: Field) -> String {
        self.shared.fields().text_mut(f).clone()
    }

    /// Stops: releases everything (no new move is sent), waits for a running move, ends remote
    /// control and stops the painter. Twice is fine.
    pub fn stop(&self) {
        if self.shared.stop.swap(true, Ordering::AcqRel) {
            return;
        }
        let s = &self.shared;
        s.controls.release_all();
        s.controls.shutdown();
        match s.parts.robot.end_session() {
            Ok(()) => s.timeline.row("session", json!({ "what": "remote control ended" })),
            Err(e) => s.timeline.row("session", json!({ "what": "remote control end failed", "error": e.to_string() })),
        }
        let painter = self.painter.lock().unwrap_or_else(PoisonError::into_inner).take();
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

    fn fields(&self) -> std::sync::MutexGuard<'_, Fields> {
        self.fields.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn press(&self, b: PanelButton, by: &str) {
        match b {
            PanelButton::Field(f) => {
                self.input_row(by, format!("focus {}", f.label()));
                self.fields().focus = Some(f);
                return;
            }
            PanelButton::Go => return self.enter(Field::Move, by),
            PanelButton::Play => return self.enter(Field::Notes, by),
            _ => {}
        }
        self.input_row(by, format!("press {}", b.label()));
        match b {
            PanelButton::Move(m) => self.controls.press(m),
            PanelButton::Sound(s) => self.play(s),
            PanelButton::Stop => self.controls.stop(),
            PanelButton::GoHome => self.controls.go_home(),
            PanelButton::Go | PanelButton::Play | PanelButton::Field(_) => {}
        }
    }

    /// Runs the MOVE line or plays the NOTES line: Go, Play, or Enter in the field. A line that
    /// runs is cleared; a refused one stays to be fixed.
    fn enter(&self, f: Field, by: &str) {
        let text = self.fields().text_mut(f).trim().to_owned();
        let ok = match f {
            Field::Move => self.run_line(&text, by),
            Field::Notes => self.play_notes(&text, by),
        };
        if ok {
            self.fields().text_mut(f).clear();
        }
    }

    fn run_line(&self, text: &str, by: &str) -> bool {
        self.input_row(by, format!("line {text}"));
        match self.controls.run_line(text) {
            Ok(()) => true,
            Err(e) => {
                tracing::debug!(error = %e, "move line refused");
                false
            }
        }
    }

    fn play_notes(&self, text: &str, by: &str) -> bool {
        self.input_row(by, format!("notes {text}"));
        let played = notes(text).and_then(|samples| self.parts.speaker.play(&samples).map_err(|e| e.to_string()));
        self.timeline.row("sound", json!({ "notes": text, "ok": played.is_ok() }));
        match played {
            Ok(()) => true,
            Err(e) => {
                *self.note.lock().unwrap_or_else(PoisonError::into_inner) = Some(format!("NOTES: {e}"));
                false
            }
        }
    }

    /// Edits the focused field: typed text, Enter, Backspace. False when no field has focus.
    fn type_into(&self, text: &str, by: &str) -> bool {
        let Some(f) = self.fields().focus else {
            return false;
        };
        for c in text.chars() {
            match c {
                '\n' | '\r' => self.enter(f, by),
                '\u{8}' => {
                    self.fields().text_mut(f).pop();
                }
                c if !c.is_control() => {
                    let mut fields = self.fields();
                    let field = fields.text_mut(f);
                    if field.chars().count() < FIELD_MAX {
                        field.push(c);
                    }
                }
                _ => {}
            }
        }
        true
    }

    fn release(&self, b: PanelButton, by: &str) {
        if let PanelButton::Move(m) = b {
            self.input_row(by, format!("release {}", b.label()));
            self.controls.release(m);
        }
    }

    fn play(&self, s: Sound) {
        let samples = pcm(s);
        let result = self.parts.speaker.play(&samples);
        let ok = result.is_ok();
        match result {
            Ok(()) => {
                let len = Duration::from_millis(u64::try_from(samples.len()).unwrap_or(0) * 1000 / u64::from(SAMPLE_RATE));
                *self.sound.lock().unwrap_or_else(PoisonError::into_inner) = Some((s, Instant::now() + len));
            }
            Err(e) => *self.note.lock().unwrap_or_else(PoisonError::into_inner) = Some(format!("{}: {e}", s.label())),
        }
        self.timeline.row("sound", json!({ "sound": s.label(), "ok": ok }));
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
            s.unseen.lock().unwrap_or_else(PoisonError::into_inner).retain(|&(seq, done)| {
                if frame.captured > done {
                    let after = u64::try_from(frame.captured.duration_since(done).as_millis()).unwrap_or(u64::MAX);
                    s.timeline.row("visible", json!({ "seq": seq, "after_ms": after }));
                    false
                } else {
                    true
                }
            });
        }
        let sound = {
            let mut sound = s.sound.lock().unwrap_or_else(PoisonError::into_inner);
            if sound.is_some_and(|(_, until)| until <= now) {
                *sound = None;
            }
            sound.map(|(s, _)| s)
        };
        let (move_text, notes_text, focus) = {
            let fields = s.fields();
            (fields.move_text.clone(), fields.notes_text.clone(), fields.focus)
        };
        let state = PanelState {
            status: s.controls.status(),
            camera_age_ms: camera
                .as_ref()
                .map(|f| u64::try_from(now.saturating_duration_since(f.captured).as_millis()).unwrap_or(u64::MAX)),
            note: s.note.lock().unwrap_or_else(PoisonError::into_inner).clone(),
            sound_playing: sound,
            move_text,
            notes_text,
            focus,
        };
        s.panel.draw(&mut buf, camera.as_ref(), &state);
        let seen = s.controls.acknowledged().unwrap_or(0);
        s.frames.push_seen(Frame::Rgba { width: w, height: h, stride: w as usize * 4, pixels: &buf }, now, seen);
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
/// MOVE or NOTES focuses it: typed text then goes into it, Enter runs it and Backspace deletes; a
/// click on anything else but Go and Play takes the focus away. Esc is STOP, always.
pub struct PanelInput {
    shared: Arc<Shared>,
    pointer: (u32, u32),
    /// The move button the mouse holds down.
    mouse: Option<Motion>,
    /// Keys down that hold a move.
    keys: Vec<u16>,
}

impl InputSink for PanelInput {
    fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError> {
        self.pointer = (x, y);
        Ok(())
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), InputError> {
        if button != Button::Left {
            return Ok(());
        }
        if down {
            let Some(b) = self.shared.panel.hit(self.pointer.0, self.pointer.1) else {
                self.shared.fields().focus = None;
                self.shared.input_row("model", format!("click at {},{} (no button)", self.pointer.0, self.pointer.1));
                return Ok(());
            };
            if !matches!(b, PanelButton::Field(_) | PanelButton::Go | PanelButton::Play) {
                self.shared.fields().focus = None;
            }
            if let Some(held) = self.mouse.take() {
                self.shared.release(PanelButton::Move(held), "model");
            }
            self.shared.press(b, "model");
            if let PanelButton::Move(m) = b {
                self.mouse = Some(m);
            }
        } else if let Some(m) = self.mouse.take() {
            self.shared.release(PanelButton::Move(m), "model");
        }
        Ok(())
    }

    fn wheel(&mut self, _dx: i32, _dy: i32) -> Result<(), InputError> {
        Ok(())
    }

    fn key(&mut self, key: Key, down: bool) -> Result<(), InputError> {
        let vk = key.vk();
        if self.shared.fields().focus.is_some() && matches!(vk, VK_ENTER | VK_BACKSPACE | VK_SPACE) {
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
            self.shared.press(b, "model");
            self.shared.release(b, "model");
        }
        Ok(())
    }

    fn text(&mut self, text: &str) -> Result<(), InputError> {
        if self.shared.type_into(text, "model") {
            return Ok(());
        }
        for c in text.chars() {
            if c.is_ascii_digit()
                && let Some(b) = key_action(u16::from(c as u8))
            {
                self.shared.press(b, "model");
                self.shared.release(b, "model");
            }
        }
        Ok(())
    }

    fn acknowledged(&self) -> u64 {
        self.shared.controls.acknowledged().unwrap_or(0)
    }
}

/// What the model is told the panel is, before the owner's own instructions (under 600
/// characters).
pub const PANEL_GUIDE: &str = "You drive a robot vacuum through its camera. Buttons: Forward/Back (30 cm), Turn left/right \
(30 deg), Turn around, STOP, GO HOME, sounds; hold one (or an arrow key) to keep going. For exact moves click MOVE, type tokens, \
press Enter: F0.6 forward 0.6 m, B0.3 back, L45/R90 turn degrees, AL0.5/AR0.5 quarter arc of radius 0.5 m, M0.2,0,0.5 raw \
move (m/s, rad/s, s), W2 wait 2 s. At most 12 tokens and 6 s queued. NOTES plays notes like C5 E5 G5 /fast. The status line \
shows the move running, what is queued and errors. Esc is STOP. STOP when unsure.";

/// [`PANEL_GUIDE`] with the button step sizes the run uses.
#[must_use]
pub fn panel_guide(steps: crate::moves::Steps) -> String {
    let cm = (steps.drive_m * 100.0).round();
    let deg = steps.turn_deg.round();
    PANEL_GUIDE.replacen("(30 cm)", &format!("({cm} cm)"), 1).replacen("(30 deg)", &format!("({deg} deg)"), 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moves::Steps;

    #[test]
    fn the_guide_names_the_step_sizes() {
        assert_eq!(panel_guide(Steps::default()), PANEL_GUIDE);
        let g = panel_guide(Steps { drive_m: 0.5, turn_deg: 45.0 });
        assert!(g.contains("Forward/Back (50 cm)") && g.contains("(45 deg)") && !g.contains("30 cm"), "{g}");
    }
}
