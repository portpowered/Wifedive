//! The frame of the screen the model sees, drawn in software into RGBA8: the camera picture top left;
//! on the right the drive buttons (the steps, End session where the host can, STOP, GO HOME; a pan-tilt
//! camera has the tilts in place of forward and back, and no GO HOME); the status lines along the
//! bottom. What is between them belongs to the open tab ([`crate::apps`]), which draws itself.
//!
//! The layout is designed at 1280x720 (camera area 832x468, 16:9) and scaled to the panel's size,
//! after `docs/superpowers/specs/skydive-part2/*.svg`.

use droid_apps::canvas::{Canvas, Color, Rect, contains};
use droid_apps::look::{ERROR_TEXT, HOME_FILL, LABEL, MOVE_FILL, PRESSED_FILL, PRESSED_LABEL, ROW_BUTTON_FILL, STOP_FILL, Scale, narrow};
use droid_devices::Direction;

use crate::apps::Tab;
use crate::controls::ControlStatus;
use crate::font::GLYPH_H;
use crate::moves::Motion;
use crate::robot::CameraFrame;
use crate::sounds::Sound;

/// The camera area, in design pixels.
const CAMERA_W: u32 = 832;
const CAMERA_H: u32 = 468;
/// The camera area while another tab than the device's is open: where the macros are otherwise.
const SMALL_CAMERA: Rect = (848, 214, 424, 230);
/// The two button columns on the right, in design pixels.
const COLUMN_X: [u32; 2] = [848, 1064];
const BUTTON_W: u32 = 208;
const BUTTON_H: u32 = 44;
/// The drive buttons' rows.
const DRIVE_Y: u32 = 8;
const ROW_STEP: u32 = 50;
/// How far a click on a tilt button tilts, in degrees.
pub const TILT_DEG: u32 = 20;
/// The status lines: their left edge, and the top of the first.
const STATUS_X: u32 = 12;
const STATUS_Y: u32 = 662;
/// The top of the first on a panel with tabs, under the clock and the volume there.
const STATUS_Y_TABS: u32 = 684;
/// A picture older than this is shown as lost.
pub const CAMERA_LOST_MS: u64 = 2000;

const BACKGROUND: Color = [18, 18, 22, 255];
const LETTERBOX: Color = [0, 0, 0, 255];
const NO_CAMERA: Color = [40, 40, 46, 255];
/// The "camera lost" banner.
pub const BANNER: Color = [200, 0, 0, 255];
const STATUS_TEXT: Color = [235, 235, 235, 255];
const NOTE_TEXT: Color = [150, 200, 255, 255];

/// A button of the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelButton {
    Move(Motion),
    /// Tilts a pan-tilt camera up by [`TILT_DEG`]: in the place of Forward.
    TiltUp,
    /// Tilts it down: in the place of Back.
    TiltDown,
    /// A built-in sound by key (1 to 3): plays the built-in macro of that name. Not drawn; the
    /// sounds are buttons on the macro row.
    Sound(Sound),
    /// Clears the queue and halts the robot.
    Stop,
    /// Clears the queue and sends the robot to its dock.
    GoHome,
    /// Ends the session: a second click does it. Shown only where the host can end one.
    EndSession,
}

impl PanelButton {
    /// The way this button turns a pan-tilt camera.
    #[must_use]
    pub fn way(self) -> Option<Direction> {
        Some(match self {
            PanelButton::Move(Motion::TurnLeft) => Direction::Left,
            PanelButton::Move(Motion::TurnRight) => Direction::Right,
            PanelButton::TiltUp => Direction::Up,
            PanelButton::TiltDown => Direction::Down,
            _ => return None,
        })
    }

    /// Every button, the right-hand columns row by row.
    pub const ALL: [PanelButton; 11] = [
        PanelButton::Move(Motion::Forward),
        PanelButton::Move(Motion::Back),
        PanelButton::TiltUp,
        PanelButton::TiltDown,
        PanelButton::Move(Motion::TurnLeft),
        PanelButton::Move(Motion::TurnRight),
        PanelButton::Move(Motion::TurnAround),
        PanelButton::EndSession,
        PanelButton::Stop,
        PanelButton::GoHome,
        // Only a key; listed so every action has a place.
        PanelButton::Sound(Sound::Happy),
    ];

    /// The words on it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            PanelButton::Move(m) => m.label(),
            PanelButton::TiltUp => "Tilt up",
            PanelButton::TiltDown => "Tilt down",
            PanelButton::Sound(s) => s.label(),
            PanelButton::Stop => "STOP",
            PanelButton::GoHome => "GO HOME",
            PanelButton::EndSession => "End session",
        }
    }

    /// Its rectangle in design pixels (a key-only sound has none).
    fn design_rect(self) -> Option<Rect> {
        let cell = |row: u32, col: usize| (COLUMN_X[col], DRIVE_Y + row * ROW_STEP, BUTTON_W, BUTTON_H);
        Some(match self {
            PanelButton::Move(Motion::Forward) | PanelButton::TiltUp => cell(0, 0),
            PanelButton::Move(Motion::Back) | PanelButton::TiltDown => cell(0, 1),
            PanelButton::Move(Motion::TurnLeft) => cell(1, 0),
            PanelButton::Move(Motion::TurnRight) => cell(1, 1),
            PanelButton::Move(Motion::TurnAround) => cell(2, 0),
            PanelButton::EndSession => cell(2, 1),
            PanelButton::Stop => cell(3, 0),
            PanelButton::GoHome => cell(3, 1),
            PanelButton::Sound(_) => return None,
        })
    }
}

/// What the panel shows besides the camera.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PanelState {
    pub status: ControlStatus,
    /// How old the camera picture is, in milliseconds.
    pub camera_age_ms: Option<u64>,
    /// A line of text for the model (for example what the agent said last).
    pub note: Option<String>,
    /// Whole seconds until a run with a time limit (`--seconds`) ends, so the model can go home in
    /// time; `None` without a limit.
    pub time_left_s: Option<u64>,
    /// The End session button: `None` when it is not shown, else whether it was clicked once.
    pub end: Option<bool>,
    /// The open tab, on a panel that has tabs.
    pub tab: Option<Tab>,
}

impl PanelState {
    /// Whether the panel shows all there is for the device: not while another tab is open.
    #[must_use]
    pub fn on_device(&self) -> bool {
        self.tab.is_none_or(Tab::is_device)
    }

    /// The buttons drawn (and clickable) in this state.
    #[must_use]
    pub fn visible(&self) -> Vec<PanelButton> {
        PanelButton::ALL.into_iter().filter(|b| self.shows(*b)).collect()
    }

    fn shows(&self, b: PanelButton) -> bool {
        match b {
            PanelButton::Sound(_) => false,
            PanelButton::Move(Motion::TurnLeft | Motion::TurnRight | Motion::TurnAround) | PanelButton::Stop => true,
            PanelButton::Move(Motion::Forward | Motion::Back) | PanelButton::GoHome => !self.status.pan_tilts,
            PanelButton::TiltUp | PanelButton::TiltDown => self.status.pan_tilts,
            PanelButton::EndSession => self.end.is_some(),
        }
    }

    /// The words drawn on `b`: "Click again to end" for End session once it was clicked.
    #[must_use]
    pub fn label(&self, b: PanelButton) -> &'static str {
        match b {
            PanelButton::EndSession if self.end == Some(true) => "Click again to end",
            b => b.label(),
        }
    }
}

/// The status line: `move #N running · queued 2.0 s · last done #M`, with `idle` when no move
/// runs, `none` when no move has finished yet, the queue only when something is queued, and
/// `going home` while the robot drives to its dock. A stationary run starts with
/// `stationary (camera only)`.
#[must_use]
pub fn status_line(s: &ControlStatus) -> String {
    let mode = if s.stationary { "stationary (camera only) · " } else { "" };
    let running = s.running.map_or_else(|| "idle".to_owned(), |n| format!("move #{n} running"));
    let queued = if s.queued_ms > 0 { format!(" · queued {:.1} s", f64::from(s.queued_ms) / 1000.0) } else { String::new() };
    let done = s.last_done.map_or_else(|| "none".to_owned(), |m| format!("#{m}"));
    let home = if s.going_home { " · going home" } else { "" };
    format!("{mode}{running}{queued} · last done {done}{home}")
}

/// The status lines along the bottom: the status line with the camera's age, the last error,
/// and the note.
#[must_use]
pub fn status_lines(state: &PanelState) -> Vec<String> {
    status_rows(state).into_iter().map(|(line, _)| line).collect()
}

fn status_rows(state: &PanelState) -> Vec<(String, Color)> {
    let camera = match state.camera_age_ms {
        Some(age) => format!("camera {age} ms"),
        None => "no camera".to_owned(),
    };
    let left = state.time_left_s.map_or_else(String::new, |s| format!(" · {}:{:02} left", s / 60, s % 60));
    let mut rows = vec![(format!("{} · {camera}{left}", status_line(&state.status)), STATUS_TEXT)];
    if let Some(error) = &state.status.last_error {
        rows.push((format!("error: {error}"), ERROR_TEXT));
    }
    if let Some(note) = &state.note {
        rows.push((note.clone(), NOTE_TEXT));
    }
    rows
}

/// The frame's layout and drawing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Panel {
    scale: Scale,
}

impl Panel {
    /// A panel of `width` x `height` pixels (at least 1x1).
    #[must_use]
    pub fn new(width: u32, height: u32) -> Panel {
        Panel { scale: Scale { width: width.max(1), height: height.max(1) } }
    }

    #[must_use]
    pub fn width(&self) -> u32 {
        self.scale.width
    }

    #[must_use]
    pub fn height(&self) -> u32 {
        self.scale.height
    }

    #[must_use]
    pub fn scale(&self) -> Scale {
        self.scale
    }

    /// The button shown in `state` under (`x`, `y`), if any.
    #[must_use]
    pub fn hit(&self, x: u32, y: u32, state: &PanelState) -> Option<PanelButton> {
        state.visible().into_iter().find(|b| contains(self.button_rect(*b), (x, y)))
    }

    /// The button's rectangle in panel pixels; empty for a key-only sound.
    #[must_use]
    pub fn button_rect(&self, b: PanelButton) -> Rect {
        self.scale.rect(b.design_rect().unwrap_or_default())
    }

    /// The camera area in panel pixels.
    #[must_use]
    pub fn camera_rect(&self) -> Rect {
        self.scale.rect((0, 0, CAMERA_W, CAMERA_H))
    }

    /// Draws the frame into `out` (resized to `width * height * 4` bytes of RGBA8). A camera
    /// picture of any size is scaled to fit the camera area; an incomplete one counts as none.
    pub fn draw(&self, out: &mut Vec<u8>, camera: Option<&CameraFrame>, state: &PanelState) {
        let Scale { width, height } = self.scale;
        out.clear();
        out.resize(width as usize * height as usize * 4, 0);
        let mut canvas = Canvas::new(out, width);
        canvas.fill((0, 0, width, height), BACKGROUND);
        let area = if state.on_device() { self.camera_rect() } else { self.scale.rect(SMALL_CAMERA) };
        self.draw_camera(&mut canvas, area, camera.filter(|f| f.is_complete()), state.camera_age_ms);
        for b in state.visible() {
            self.scale.button(&mut canvas, self.button_rect(b), state.label(b), colors(b, state));
        }
        self.draw_status(&mut canvas, state);
    }

    fn draw_camera(self, c: &mut Canvas<'_>, area: Rect, camera: Option<&CameraFrame>, age_ms: Option<u64>) {
        let (ax, ay, aw, ah) = area;
        let text_scale = self.scale.text(if area == self.camera_rect() { 4 } else { 3 });
        let Some(frame) = camera else {
            c.fill(area, NO_CAMERA);
            c.label(area, text_scale, LABEL, "waiting for camera");
            return;
        };
        c.fill(area, LETTERBOX);
        if aw == 0 || ah == 0 {
            return;
        }
        // Fit keeping the aspect ratio: the limiting side fills the area.
        let (fw, fh) = (u64::from(frame.width), u64::from(frame.height));
        let (dw, dh) = if u64::from(aw) * fh <= u64::from(ah) * fw {
            (u64::from(aw), (u64::from(aw) * fh / fw).max(1))
        } else {
            ((u64::from(ah) * fw / fh).max(1), u64::from(ah))
        };
        let (dw, dh) = (narrow(dw), narrow(dh));
        let (dx, dy) = (ax + (aw - dw) / 2, ay + (ah - dh) / 2);
        for y in 0..dh {
            let sy = narrow(u64::from(y) * fh / u64::from(dh)) as usize;
            for x in 0..dw {
                let sx = narrow(u64::from(x) * fw / u64::from(dw)) as usize;
                let si = (sy * frame.width as usize + sx) * 4;
                let mut rgba = [0; 4];
                rgba.copy_from_slice(&frame.rgba[si..si + 4]);
                rgba[3] = 255;
                c.put(dx + x, dy + y, rgba);
            }
        }
        if age_ms.is_some_and(|age| age > CAMERA_LOST_MS) {
            let bh = self.scale.y(80);
            let by = ay + ah.saturating_sub(bh) / 2;
            c.fill((ax, by, aw, bh), BANNER);
            c.label((ax, by, aw, bh), text_scale, LABEL, "CAMERA LOST");
        }
    }

    fn draw_status(self, c: &mut Canvas<'_>, state: &PanelState) {
        let text = self.scale.small_text();
        let x = self.scale.x(STATUS_X);
        let mut y = self.scale.y(if state.tab.is_some() { STATUS_Y_TABS } else { STATUS_Y });
        for (line, color) in status_rows(state) {
            c.text_within((x, y), self.scale.width.saturating_sub(x), text, color, &line);
            y += (GLYPH_H + 1) * text;
        }
    }
}

/// How `b` is filled, and the colour of its words.
fn colors(b: PanelButton, state: &PanelState) -> (Color, Color) {
    match b {
        PanelButton::Move(m) if state.status.held == Some(m) => (PRESSED_FILL, PRESSED_LABEL),
        b if state.status.turning.is_some_and(|way| b.way() == Some(way)) => (PRESSED_FILL, PRESSED_LABEL),
        PanelButton::Move(_) | PanelButton::TiltUp | PanelButton::TiltDown => (MOVE_FILL, LABEL),
        PanelButton::Stop => (STOP_FILL, LABEL),
        PanelButton::GoHome if state.status.going_home => (PRESSED_FILL, PRESSED_LABEL),
        PanelButton::GoHome => (HOME_FILL, LABEL),
        PanelButton::EndSession if state.end == Some(true) => (STOP_FILL, LABEL),
        PanelButton::EndSession | PanelButton::Sound(_) => (ROW_BUTTON_FILL, LABEL),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use super::*;

    fn centre(r: (u32, u32, u32, u32)) -> (u32, u32) {
        (r.0 + r.2 / 2, r.1 + r.3 / 2)
    }

    fn pixel(out: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let i = (y as usize * width as usize + x as usize) * 4;
        [out[i], out[i + 1], out[i + 2], out[i + 3]]
    }

    fn count_in(out: &[u8], width: u32, r: (u32, u32, u32, u32), rgba: [u8; 4]) -> usize {
        let mut n = 0;
        for y in r.1..r.1 + r.3 {
            for x in r.0..r.0 + r.2 {
                n += usize::from(pixel(out, width, x, y) == rgba);
            }
        }
        n
    }

    fn solid(w: u32, h: u32, rgba: [u8; 4]) -> CameraFrame {
        CameraFrame { rgba: Arc::new(rgba.repeat((w * h) as usize)), width: w, height: h, captured: Instant::now() }
    }

    /// A vacuum, a camera, and one whose session can be ended.
    fn states() -> [PanelState; 3] {
        let status = ControlStatus { pan_tilts: true, ..ControlStatus::default() };
        [
            PanelState::default(),
            PanelState { status, end: Some(false), ..PanelState::default() },
            PanelState { end: Some(true), ..PanelState::default() },
        ]
    }

    #[test]
    fn every_button_is_hit_at_its_centre_and_is_big_enough() {
        for panel in [Panel::default(), Panel::new(1920, 1080), Panel::new(1280, 800)] {
            for state in states() {
                for b in state.visible() {
                    let r = panel.button_rect(b);
                    let (dw, dh) = (r.2 * 1280 / panel.width(), r.3 * 720 / panel.height());
                    assert!(dw >= 79 && dh >= 27, "{b:?} is {r:?} on {panel:?}");
                    let (x, y) = centre(r);
                    assert_eq!(panel.hit(x, y, &state), Some(b), "{b:?} on {panel:?}");
                    assert_eq!(panel.hit(r.0, r.1, &state), Some(b), "top-left corner of {b:?}");
                    assert_eq!(panel.hit(r.0 + r.2, r.1 + r.3 / 2, &state), None, "just right of {b:?}");
                }
            }
        }
    }

    #[test]
    fn a_pan_tilt_camera_has_tilts_in_place_of_what_it_cannot_do() {
        let [robot, camera, _] =
            states().map(|state| state.visible().into_iter().filter(|b| *b != PanelButton::EndSession).collect::<Vec<_>>());
        let only = |a: &[PanelButton], b: &[PanelButton]| a.iter().filter(|x| !b.contains(x)).copied().collect::<Vec<_>>();
        assert_eq!(only(&camera, &robot), [PanelButton::TiltUp, PanelButton::TiltDown]);
        assert_eq!(only(&robot, &camera), [PanelButton::Move(Motion::Forward), PanelButton::Move(Motion::Back), PanelButton::GoHome]);
    }

    #[test]
    fn points_outside_every_button_hit_nothing() {
        let panel = Panel::default();
        let state = PanelState::default();
        for (x, y) in [(10, 10), (416, 234), (640, 700), (1279, 719), (840, 100), (50, 500), (714, 500), (1000, 520), (1100, 130)] {
            assert_eq!(panel.hit(x, y, &state), None, "({x}, {y})");
        }
        // The gap between two buttons.
        let a = panel.button_rect(PanelButton::Move(Motion::Forward));
        assert_eq!(panel.hit(a.0 + 10, a.1 + a.3, &state), None);
    }

    #[test]
    fn status_line_names_the_running_and_the_last_done_move() {
        let s = |running, last_done| ControlStatus { running, last_done, ..ControlStatus::default() };
        assert_eq!(status_line(&s(None, None)), "idle · last done none");
        assert_eq!(status_line(&s(Some(12), Some(11))), "move #12 running · last done #11");
        assert_eq!(status_line(&s(None, Some(3))), "idle · last done #3");
        assert_eq!(status_line(&s(Some(1), None)), "move #1 running · last done none");
        let queued = ControlStatus { running: Some(14), last_done: Some(13), queued_ms: 2000, ..ControlStatus::default() };
        assert_eq!(status_line(&queued), "move #14 running · queued 2.0 s · last done #13");
        let home = ControlStatus { going_home: true, ..ControlStatus::default() };
        assert_eq!(status_line(&home), "idle · last done none · going home");
        let still = ControlStatus { stationary: true, ..ControlStatus::default() };
        assert_eq!(status_line(&still), "stationary (camera only) · idle · last done none");
    }

    #[test]
    fn labels_are_drawn_inside_their_buttons() {
        let panel = Panel::default();
        let mut out = Vec::new();
        for state in states() {
            panel.draw(&mut out, None, &state);
            assert_eq!(out.len(), 1280 * 720 * 4);
            for b in state.visible() {
                let r = panel.button_rect(b);
                let label = state.label(b);
                let label_px = count_in(&out, 1280, r, LABEL);
                assert!(label_px >= 4 * 4 * label.chars().count().min(4), "{b:?}: {label_px} label pixels");
                let (x, y) = centre(r);
                let around = (x - r.2 / 2 + 4, y, 1, 1);
                assert_eq!(count_in(&out, 1280, around, LABEL), 0, "{b:?}: the label is centred, not at the edge");
            }
        }
    }

    #[test]
    fn what_goes_on_lights_its_button() {
        let panel = Panel::default();
        let mut out = Vec::new();
        let mut fill = |state: &PanelState, b| {
            panel.draw(&mut out, None, state);
            let r = panel.button_rect(b);
            pixel(&out, 1280, r.0 + 6, r.1 + 6)
        };
        let still = PanelState::default();
        assert_eq!(fill(&still, PanelButton::Stop), STOP_FILL);
        assert_eq!(fill(&still, PanelButton::GoHome), HOME_FILL);
        let held = ControlStatus { held: Some(Motion::TurnLeft), going_home: true, ..ControlStatus::default() };
        let state = PanelState { status: held, end: Some(false), ..still };
        assert_eq!(fill(&state, PanelButton::Move(Motion::TurnLeft)), PRESSED_FILL);
        assert_eq!(fill(&state, PanelButton::Move(Motion::Forward)), MOVE_FILL);
        assert_eq!(fill(&state, PanelButton::GoHome), PRESSED_FILL);
        assert_eq!((fill(&state, PanelButton::EndSession), state.label(PanelButton::EndSession)), (ROW_BUTTON_FILL, "End session"));
        let asked = PanelState { end: Some(true), ..state };
        assert_eq!((fill(&asked, PanelButton::EndSession), asked.label(PanelButton::EndSession)), (STOP_FILL, "Click again to end"));
    }

    #[test]
    fn the_camera_is_scaled_to_fit_and_letterboxed() {
        let panel = Panel::default();
        let mut out = Vec::new();
        let green = [0, 200, 0, 255];
        let state = PanelState { camera_age_ms: Some(100), ..PanelState::default() };
        // 4:3 into 832x468: 624x468, centred, with 104 px bars.
        panel.draw(&mut out, Some(&solid(64, 48, green)), &state);
        assert_eq!(pixel(&out, 1280, 416, 234), green);
        assert_eq!(pixel(&out, 1280, 110, 10), green);
        assert_eq!(pixel(&out, 1280, 10, 234), LETTERBOX);
        assert_eq!(pixel(&out, 1280, 822, 234), LETTERBOX);
        assert_eq!(count_in(&out, 1280, panel.camera_rect(), BANNER), 0, "a fresh picture has no banner");
        // A wider-than-16:9 picture gets bars above and below.
        panel.draw(&mut out, Some(&solid(200, 50, green)), &state);
        assert_eq!(pixel(&out, 1280, 416, 234), green);
        assert_eq!(pixel(&out, 1280, 416, 10), LETTERBOX);
    }

    #[test]
    fn a_stale_camera_shows_the_banner_over_the_last_picture() {
        let panel = Panel::default();
        let mut out = Vec::new();
        let state = PanelState { camera_age_ms: Some(CAMERA_LOST_MS + 1), ..PanelState::default() };
        let blue = [0, 0, 220, 255];
        panel.draw(&mut out, Some(&solid(640, 360, blue)), &state);
        assert!(count_in(&out, 1280, panel.camera_rect(), BANNER) > 10_000);
        assert_eq!(pixel(&out, 1280, 416, 20), blue, "the last picture still shows around the banner");
    }

    #[test]
    fn a_broken_frame_draws_as_no_camera() {
        let panel = Panel::default();
        let mut out = Vec::new();
        let broken = CameraFrame { rgba: Arc::new(vec![0; 10]), width: 640, height: 360, captured: Instant::now() };
        panel.draw(&mut out, Some(&broken), &PanelState::default());
        assert_eq!(pixel(&out, 1280, 5, 5), NO_CAMERA);
    }

    #[test]
    fn the_status_line_is_drawn_along_the_bottom() {
        let panel = Panel::default();
        let mut out = Vec::new();
        panel.draw(&mut out, None, &PanelState::default());
        let bottom = (0, STATUS_Y, 1280, 720 - STATUS_Y);
        assert!(count_in(&out, 1280, bottom, STATUS_TEXT) > 500);
        assert_eq!(count_in(&out, 1280, bottom, ERROR_TEXT), 0);
        let state = PanelState {
            status: ControlStatus { last_error: Some("another move is in progress".into()), ..ControlStatus::default() },
            note: Some("hello".into()),
            ..PanelState::default()
        };
        panel.draw(&mut out, None, &state);
        assert!(count_in(&out, 1280, bottom, ERROR_TEXT) > 100);
        assert!(count_in(&out, 1280, bottom, NOTE_TEXT) > 50);
    }

    #[test]
    fn the_status_line_shows_the_time_left_only_with_a_limit() {
        let state = |time_left_s| PanelState { camera_age_ms: Some(40), time_left_s, ..PanelState::default() };
        let line = |s: &PanelState| status_lines(s)[0].clone();
        assert!(line(&state(Some(125))).ends_with("camera 40 ms · 2:05 left"), "{}", line(&state(Some(125))));
        assert!(line(&state(Some(0))).ends_with("· 0:00 left"));
        assert!(!line(&state(None)).contains("left"));
    }

    #[test]
    fn drawing_is_deterministic_and_survives_odd_sizes() {
        let state = PanelState {
            status: ControlStatus { running: Some(4), last_done: Some(3), held: Some(Motion::Forward), ..ControlStatus::default() },
            camera_age_ms: Some(40),
            note: Some("x".repeat(500)),
            ..PanelState::default()
        };
        let frame = solid(640, 360, [10, 20, 30, 255]);
        let panel = Panel::default();
        let (mut a, mut b) = (Vec::new(), Vec::new());
        for state in [state, PanelState { tab: Some(Tab::Notes), ..PanelState::default() }] {
            panel.draw(&mut a, Some(&frame), &state);
            panel.draw(&mut b, Some(&frame), &state);
            assert_eq!(a, b);
            for (w, h) in [(1, 1), (7, 3), (320, 180), (3000, 100)] {
                let p = Panel::new(w, h);
                p.draw(&mut a, Some(&frame), &state);
                assert_eq!(a.len(), (w * h * 4) as usize);
            }
        }
    }
}
