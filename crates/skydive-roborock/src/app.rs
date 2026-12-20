//! The controller as a Skydive host: the panel is the surface the model sees, its input sink
//! presses the panel's buttons, and every move, sound and input goes on the timeline.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::json;
use skydive::{Button, Frame, Frames, InputError, InputSink, Key};

use crate::controls::Controls;
use crate::keys::{key_action, key_holds};
use crate::moves::Motion;
use crate::panel::{Panel, PanelButton, PanelState};
use crate::robot::{Camera, Robot, RobotError, Speaker};
use crate::sounds::{SAMPLE_RATE, Sound, pcm};
use crate::timeline::Timeline;

/// How often the panel is drawn.
const PAINT_EVERY: Duration = Duration::from_millis(33);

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

    /// Presses and releases: one step, or one sound.
    pub fn click(&self, b: PanelButton) {
        self.shared.press(b, "script");
        self.shared.release(b, "script");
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
    fn input_row(&self, by: &str, what: String) {
        let seq = self.inputs.fetch_add(1, Ordering::Relaxed) + 1;
        self.timeline.row("input", json!({ "seq": seq, "by": by, "what": what }));
    }

    fn press(&self, b: PanelButton, by: &str) {
        self.input_row(by, format!("press {}", b.label()));
        match b {
            PanelButton::Move(m) => self.controls.press(m),
            PanelButton::Sound(s) => self.play(s),
        }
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
        let state = PanelState {
            status: s.controls.status(),
            camera_age_ms: camera
                .as_ref()
                .map(|f| u64::try_from(now.saturating_duration_since(f.captured).as_millis()).unwrap_or(u64::MAX)),
            note: s.note.lock().unwrap_or_else(PoisonError::into_inner).clone(),
            sound_playing: sound,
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
/// up, the arrow keys hold moves, other mapped keys (and the digits 1–3 typed) click.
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
                self.shared.input_row("model", format!("click at {},{} (no button)", self.pointer.0, self.pointer.1));
                return Ok(());
            };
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

/// What the model is told the panel is, before the owner's own instructions.
pub const PANEL_GUIDE: &str = "You are driving a robot vacuum through its camera. The screen shows the camera picture and a row \
of buttons: Forward, Back, Turn left, Turn right, Turn around, and three sounds (Happy, Sad, Alarm). Click a move button for one \
step (about 30 cm, or 30 degrees for a turn). Press and hold a move button, or hold an arrow key, to keep moving; the robot \
stops within one step of letting go. Keys 1, 2 and 3 play the sounds. Only one move runs at a time: the status line under the \
picture says which move is running and which finished last. Wait for a move to finish before judging where you are.";
