//! The screen the model sees, drawn in software into RGBA8: the camera picture top left, two
//! columns of large buttons on the right (the steps, STOP, GO HOME and the sounds), and under the
//! camera the MOVE and NOTES lines with their Go and Play buttons, then the status lines.
//!
//! The layout is designed at 1280x720 (camera area 960x540) and scaled to the panel's size.

use crate::controls::ControlStatus;
use crate::font::{ADVANCE, GLYPH_H, draw_text, text_width};
use crate::moves::Motion;
use crate::robot::CameraFrame;
use crate::sounds::Sound;

/// The design size every coordinate below is given in.
const DESIGN_W: u32 = 1280;
const DESIGN_H: u32 = 720;
/// The camera area, in design pixels.
const CAMERA_W: u32 = 960;
const CAMERA_H: u32 = 540;
/// The two button columns on the right, in design pixels.
const COLUMN_X: [u32; 2] = [964, 1124];
const BUTTON_W: u32 = 152;
const BUTTON_H: u32 = 60;
const BUTTON_GAP: u32 = 6;
/// Extra space between the drive buttons and the sound buttons.
const GROUP_GAP: u32 = 12;
const FIRST_BUTTON_Y: u32 = 3;
/// The MOVE and NOTES rows under the camera, in design pixels.
const ROW_Y: [u32; 2] = [548, 606];
const ROW_H: u32 = 52;
const ROW_LABEL_X: u32 = 12;
const FIELD_X: u32 = 100;
const FIELD_W: u32 = 700;
const ROW_BUTTON_X: u32 = 812;
const ROW_BUTTON_W: u32 = 136;
/// The first status line.
const STATUS_Y: u32 = 666;
/// The most characters a field holds.
pub const FIELD_MAX: usize = 200;
/// Outline thickness of a button.
const BORDER: u32 = 3;
/// Label scale: 5x7 glyphs drawn 3x, or 2x when the label does not fit.
const LABEL_SCALE: u32 = 3;
/// Scale of the field text, the row labels and the status lines.
const SMALL_SCALE: u32 = 2;
/// A picture older than this is shown as lost.
pub const CAMERA_LOST_MS: u64 = 2000;

const BACKGROUND: [u8; 4] = [18, 18, 22, 255];
const LETTERBOX: [u8; 4] = [0, 0, 0, 255];
const NO_CAMERA: [u8; 4] = [40, 40, 46, 255];
const MOVE_FILL: [u8; 4] = [28, 70, 170, 255];
const SOUND_FILL: [u8; 4] = [20, 120, 60, 255];
const STOP_FILL: [u8; 4] = [190, 20, 20, 255];
const HOME_FILL: [u8; 4] = [90, 60, 150, 255];
const ROW_BUTTON_FILL: [u8; 4] = [60, 60, 70, 255];
const FIELD_FILL: [u8; 4] = [40, 40, 46, 255];
const FOCUS_OUTLINE: [u8; 4] = [255, 200, 0, 255];
const PRESSED_FILL: [u8; 4] = [255, 200, 0, 255];
const GREYED_FILL: [u8; 4] = [80, 80, 84, 255];
const OUTLINE: [u8; 4] = [190, 190, 200, 255];
const LABEL: [u8; 4] = [255, 255, 255, 255];
const PRESSED_LABEL: [u8; 4] = [0, 0, 0, 255];
const GREYED_LABEL: [u8; 4] = [150, 150, 150, 255];
const ROW_LABEL: [u8; 4] = [160, 160, 170, 255];
const FIELD_TEXT: [u8; 4] = [230, 230, 160, 255];
/// The "camera lost" banner.
pub const BANNER: [u8; 4] = [200, 0, 0, 255];
const STATUS_TEXT: [u8; 4] = [235, 235, 235, 255];
const ERROR_TEXT: [u8; 4] = [255, 150, 60, 255];
const NOTE_TEXT: [u8; 4] = [150, 200, 255, 255];

/// A text line on the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    /// The move line: tokens run by Go or Enter.
    Move,
    /// The note line: notes played by Play or Enter.
    Notes,
}

impl Field {
    /// Its label, left of the field.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Field::Move => "MOVE",
            Field::Notes => "NOTES",
        }
    }

    fn row(self) -> u32 {
        match self {
            Field::Move => ROW_Y[0],
            Field::Notes => ROW_Y[1],
        }
    }
}

/// A button (or text field) on the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelButton {
    Move(Motion),
    Sound(Sound),
    /// Clears the queue and halts the robot.
    Stop,
    /// Clears the queue and sends the robot to its dock.
    GoHome,
    /// Runs the MOVE line.
    Go,
    /// Plays the NOTES line.
    Play,
    /// A click focuses the field: typed text goes into it.
    Field(Field),
}

impl PanelButton {
    /// Every button, the right-hand columns row by row, then the rows under the camera.
    pub const ALL: [PanelButton; 14] = [
        PanelButton::Move(Motion::Forward),
        PanelButton::Move(Motion::Back),
        PanelButton::Move(Motion::TurnLeft),
        PanelButton::Move(Motion::TurnRight),
        PanelButton::Move(Motion::TurnAround),
        PanelButton::Stop,
        PanelButton::GoHome,
        PanelButton::Sound(Sound::Happy),
        PanelButton::Sound(Sound::Sad),
        PanelButton::Sound(Sound::Alarm),
        PanelButton::Field(Field::Move),
        PanelButton::Go,
        PanelButton::Field(Field::Notes),
        PanelButton::Play,
    ];

    /// The button's label (empty for a field: it shows its text).
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            PanelButton::Move(m) => m.label(),
            PanelButton::Sound(s) => s.label(),
            PanelButton::Stop => "STOP",
            PanelButton::GoHome => "GO HOME",
            PanelButton::Go => "Go",
            PanelButton::Play => "Play",
            PanelButton::Field(_) => "",
        }
    }

    /// Its rectangle in design pixels.
    fn design_rect(self) -> (u32, u32, u32, u32) {
        let cell =
            |row: u32, col: usize, group: u32| (COLUMN_X[col], FIRST_BUTTON_Y + row * (BUTTON_H + BUTTON_GAP) + group, BUTTON_W, BUTTON_H);
        match self {
            PanelButton::Move(Motion::Forward) => cell(0, 0, 0),
            PanelButton::Move(Motion::Back) => cell(0, 1, 0),
            PanelButton::Move(Motion::TurnLeft) => cell(1, 0, 0),
            PanelButton::Move(Motion::TurnRight) => cell(1, 1, 0),
            PanelButton::Move(Motion::TurnAround) => cell(2, 0, 0),
            PanelButton::Stop => cell(3, 0, 0),
            PanelButton::GoHome => cell(3, 1, 0),
            PanelButton::Sound(Sound::Happy) => cell(4, 0, GROUP_GAP),
            PanelButton::Sound(Sound::Sad) => cell(4, 1, GROUP_GAP),
            PanelButton::Sound(Sound::Alarm) => cell(5, 0, GROUP_GAP),
            PanelButton::Field(f) => (FIELD_X, f.row(), FIELD_W, ROW_H),
            PanelButton::Go => (ROW_BUTTON_X, Field::Move.row(), ROW_BUTTON_W, ROW_H),
            PanelButton::Play => (ROW_BUTTON_X, Field::Notes.row(), ROW_BUTTON_W, ROW_H),
        }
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
    /// The sound playing: its button is drawn pressed and the others greyed out.
    pub sound_playing: Option<Sound>,
    /// The text in the MOVE line.
    pub move_text: String,
    /// The text in the NOTES line.
    pub notes_text: String,
    /// The field typed text goes into.
    pub focus: Option<Field>,
}

impl PanelState {
    /// The text in field `f`.
    #[must_use]
    pub fn text(&self, f: Field) -> &str {
        match f {
            Field::Move => &self.move_text,
            Field::Notes => &self.notes_text,
        }
    }
}

/// The status line: `move #N running · queued 2.0 s · last done #M`, with `idle` when no move
/// runs, `none` when no move has finished yet, the queue only when something is queued, and
/// `going home` while the robot drives to its dock.
#[must_use]
pub fn status_line(s: &ControlStatus) -> String {
    let running = s.running.map_or_else(|| "idle".to_owned(), |n| format!("move #{n} running"));
    let queued = if s.queued_ms > 0 { format!(" · queued {:.1} s", f64::from(s.queued_ms) / 1000.0) } else { String::new() };
    let done = s.last_done.map_or_else(|| "none".to_owned(), |m| format!("#{m}"));
    let home = if s.going_home { " · going home" } else { "" };
    format!("{running}{queued} · last done {done}{home}")
}

/// The status lines under the MOVE and NOTES rows: the status line with the camera's age, the
/// last error, and the note.
#[must_use]
pub fn status_lines(state: &PanelState) -> Vec<String> {
    status_rows(state).into_iter().map(|(line, _)| line).collect()
}

fn status_rows(state: &PanelState) -> Vec<(String, [u8; 4])> {
    let camera = match state.camera_age_ms {
        Some(age) => format!("camera {age} ms"),
        None => "no camera".to_owned(),
    };
    let mut rows = vec![(format!("{} · {camera}", status_line(&state.status)), STATUS_TEXT)];
    if let Some(error) = &state.status.last_error {
        rows.push((format!("error: {error}"), ERROR_TEXT));
    }
    if let Some(note) = &state.note {
        rows.push((note.clone(), NOTE_TEXT));
    }
    rows
}

/// The panel's layout and drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panel {
    width: u32,
    height: u32,
}

impl Default for Panel {
    fn default() -> Self {
        Panel::new(DESIGN_W, DESIGN_H)
    }
}

impl Panel {
    /// A panel of `width` x `height` pixels (at least 1x1).
    #[must_use]
    pub fn new(width: u32, height: u32) -> Panel {
        Panel { width: width.max(1), height: height.max(1) }
    }

    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The button (or field) under (`x`, `y`), if any.
    #[must_use]
    pub fn hit(&self, x: u32, y: u32) -> Option<PanelButton> {
        PanelButton::ALL.into_iter().find(|b| {
            let (bx, by, bw, bh) = self.button_rect(*b);
            x >= bx && x < bx + bw && y >= by && y < by + bh
        })
    }

    /// The button's rectangle: (x, y, width, height) in panel pixels.
    #[must_use]
    pub fn button_rect(&self, b: PanelButton) -> (u32, u32, u32, u32) {
        let (x, y, w, h) = b.design_rect();
        (self.sx(x), self.sy(y), self.sx(w), self.sy(h))
    }

    /// The camera area: (x, y, width, height) in panel pixels.
    #[must_use]
    pub fn camera_rect(&self) -> (u32, u32, u32, u32) {
        (0, 0, self.sx(CAMERA_W), self.sy(CAMERA_H))
    }

    /// Draws the panel into `out` (resized to `width * height * 4` bytes of RGBA8). A camera
    /// picture of any size is scaled to fit the camera area; an incomplete one counts as none.
    pub fn draw(&self, out: &mut Vec<u8>, camera: Option<&CameraFrame>, state: &PanelState) {
        let w = self.width as usize;
        out.clear();
        out.resize(w * self.height as usize * 4, 0);
        let mut canvas = Canvas { px: out, width: self.width, height: self.height };
        canvas.fill(0, 0, self.width, self.height, BACKGROUND);
        self.draw_camera(&mut canvas, camera.filter(|f| f.is_complete()), state.camera_age_ms);
        for b in PanelButton::ALL {
            match b {
                PanelButton::Field(f) => self.draw_field(&mut canvas, f, state),
                _ => self.draw_button(&mut canvas, b, state),
            }
        }
        self.draw_status(&mut canvas, state);
    }

    fn draw_camera(self, c: &mut Canvas<'_>, camera: Option<&CameraFrame>, age_ms: Option<u64>) {
        let (ax, ay, aw, ah) = self.camera_rect();
        let text_scale = self.text_scale(4);
        let Some(frame) = camera else {
            c.fill(ax, ay, aw, ah, NO_CAMERA);
            c.text_centered((ax, ay, aw, ah), text_scale, LABEL, "waiting for camera");
            return;
        };
        c.fill(ax, ay, aw, ah, LETTERBOX);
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
            let bh = self.sy(80);
            let by = ay + ah.saturating_sub(bh) / 2;
            c.fill(ax, by, aw, bh, BANNER);
            c.text_centered((ax, by, aw, bh), text_scale, LABEL, "CAMERA LOST");
        }
    }

    fn draw_button(self, c: &mut Canvas<'_>, b: PanelButton, state: &PanelState) {
        let (x, y, w, h) = self.button_rect(b);
        let (fill, label) = match b {
            PanelButton::Move(m) if state.status.held == Some(m) => (PRESSED_FILL, PRESSED_LABEL),
            PanelButton::Move(_) => (MOVE_FILL, LABEL),
            PanelButton::Sound(s) if state.sound_playing == Some(s) => (PRESSED_FILL, PRESSED_LABEL),
            PanelButton::Sound(_) if state.sound_playing.is_some() => (GREYED_FILL, GREYED_LABEL),
            PanelButton::Sound(_) => (SOUND_FILL, LABEL),
            PanelButton::Stop => (STOP_FILL, LABEL),
            PanelButton::GoHome if state.status.going_home => (PRESSED_FILL, PRESSED_LABEL),
            PanelButton::GoHome => (HOME_FILL, LABEL),
            PanelButton::Go | PanelButton::Play | PanelButton::Field(_) => (ROW_BUTTON_FILL, LABEL),
        };
        let border = self.sx(BORDER).max(1);
        c.fill(x, y, w, h, OUTLINE);
        c.fill(x + border, y + border, w.saturating_sub(2 * border), h.saturating_sub(2 * border), fill);
        // The largest scale at which the label fits inside the outline, with a little room.
        let room = w.saturating_sub(4 * border);
        let big = self.text_scale(LABEL_SCALE);
        let scale = (1..=big).rev().find(|s| text_width(b.label(), *s) <= room).unwrap_or(1);
        c.text_centered((x, y, w, h), scale, label, b.label());
    }

    fn draw_field(self, c: &mut Canvas<'_>, f: Field, state: &PanelState) {
        let (x, y, w, h) = self.button_rect(PanelButton::Field(f));
        let scale = self.text_scale(SMALL_SCALE);
        let glyph_h = GLYPH_H * scale;
        c.text(self.sx(ROW_LABEL_X), y + h.saturating_sub(glyph_h) / 2, scale, ROW_LABEL, f.label());
        let focused = state.focus == Some(f);
        let border = self.sx(BORDER).max(1);
        c.fill(x, y, w, h, if focused { FOCUS_OUTLINE } else { OUTLINE });
        c.fill(x + border, y + border, w.saturating_sub(2 * border), h.saturating_sub(2 * border), FIELD_FILL);
        let text = state.text(f);
        let shown = if focused { format!("{text}_") } else { text.to_owned() };
        // The end of a long line stays in view: that is where the typing is.
        let pad = 4 * border;
        let fits = (w.saturating_sub(2 * pad) / scale.max(1) + 1) / ADVANCE;
        let skip = shown.chars().count().saturating_sub(fits as usize);
        let tail: String = shown.chars().skip(skip).collect();
        draw_text(c.px, c.width, x + pad, y + h.saturating_sub(glyph_h) / 2, scale, FIELD_TEXT, &tail);
    }

    fn draw_status(self, c: &mut Canvas<'_>, state: &PanelState) {
        let scale = self.text_scale(SMALL_SCALE);
        let line_h = (GLYPH_H + 2) * scale;
        let x = self.sx(ROW_LABEL_X);
        let mut y = self.sy(STATUS_Y);
        for (line, rgba) in status_rows(state) {
            c.text(x, y, scale, rgba, &line);
            y += line_h;
        }
    }

    /// A design-pixel x or width in panel pixels.
    fn sx(self, v: u32) -> u32 {
        narrow(u64::from(v) * u64::from(self.width) / u64::from(DESIGN_W))
    }

    /// A design-pixel y or height in panel pixels.
    fn sy(self, v: u32) -> u32 {
        narrow(u64::from(v) * u64::from(self.height) / u64::from(DESIGN_H))
    }

    /// A design text scale at this panel's size (at least 1).
    fn text_scale(self, design: u32) -> u32 {
        self.sx(design).min(self.sy(design)).max(1)
    }
}

/// A `u64` known to fit (a coordinate scaled down from a `u32`) as a `u32`.
fn narrow(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// An RGBA8 buffer with clipped drawing.
struct Canvas<'a> {
    px: &'a mut [u8],
    width: u32,
    height: u32,
}

impl Canvas<'_> {
    fn put(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        if x < self.width && y < self.height {
            let i = (y as usize * self.width as usize + x as usize) * 4;
            self.px[i..i + 4].copy_from_slice(&rgba);
        }
    }

    fn fill(&mut self, x: u32, y: u32, w: u32, h: u32, rgba: [u8; 4]) {
        let (x1, y1) = (x.saturating_add(w).min(self.width), y.saturating_add(h).min(self.height));
        for yy in y..y1 {
            for xx in x..x1 {
                self.put(xx, yy, rgba);
            }
        }
    }

    /// Draws `text` from (`x`, `y`), cut to the characters that fit before the right edge.
    fn text(&mut self, x: u32, y: u32, scale: u32, rgba: [u8; 4], text: &str) {
        let room = self.width.saturating_sub(x);
        let fits = (room / scale.max(1) + 1) / ADVANCE;
        let fit: String = text.chars().take(fits as usize).collect();
        draw_text(self.px, self.width, x, y, scale, rgba, &fit);
    }

    /// Draws `text` centred in the rectangle.
    fn text_centered(&mut self, (x, y, w, h): (u32, u32, u32, u32), scale: u32, rgba: [u8; 4], text: &str) {
        let tw = text_width(text, scale);
        let th = GLYPH_H * scale;
        draw_text(self.px, self.width, x + w.saturating_sub(tw) / 2, y + h.saturating_sub(th) / 2, scale, rgba, text);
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

    #[test]
    fn every_button_is_hit_at_its_centre_and_is_big_enough() {
        for panel in [Panel::default(), Panel::new(1920, 1080), Panel::new(1280, 800)] {
            for b in PanelButton::ALL {
                let r = panel.button_rect(b);
                assert!(r.2 >= 120 && r.3 >= 48, "{b:?} is {r:?} on {panel:?}");
                let (x, y) = centre(r);
                assert_eq!(panel.hit(x, y), Some(b), "{b:?} on {panel:?}");
                assert_eq!(panel.hit(r.0, r.1), Some(b), "top-left corner of {b:?}");
                assert_eq!(panel.hit(r.0 + r.2, r.1 + r.3 / 2), None, "just right of {b:?}");
            }
        }
    }

    #[test]
    fn points_outside_every_button_hit_nothing() {
        let panel = Panel::default();
        for (x, y) in [(10, 10), (480, 270), (640, 700), (1279, 719), (970, 450), (50, 570), (806, 570)] {
            assert_eq!(panel.hit(x, y), None, "({x}, {y})");
        }
        // The gap between two buttons.
        let a = panel.button_rect(PanelButton::Move(Motion::Forward));
        assert_eq!(panel.hit(a.0 + 10, a.1 + a.3), None);
    }

    #[test]
    fn buttons_do_not_overlap_and_stay_in_the_column() {
        let panel = Panel::default();
        let rects: Vec<_> = PanelButton::ALL.iter().map(|b| (*b, panel.button_rect(*b))).collect();
        for (i, (a, ra)) in rects.iter().enumerate() {
            for (b, rb) in &rects[i + 1..] {
                let apart = ra.0 + ra.2 <= rb.0 || rb.0 + rb.2 <= ra.0 || ra.1 + ra.3 <= rb.1 || rb.1 + rb.3 <= ra.1;
                assert!(apart, "{a:?} {ra:?} overlaps {b:?} {rb:?}");
            }
            let column = !matches!(a, PanelButton::Field(_) | PanelButton::Go | PanelButton::Play);
            if column {
                assert!(ra.0 >= 960 && ra.0 + ra.2 <= 1280 && ra.1 + ra.3 <= 540, "{a:?} {ra:?} is in the right-hand columns");
            } else {
                assert!(ra.0 + ra.2 <= 960 && ra.1 >= 540 && ra.1 + ra.3 <= 666, "{a:?} {ra:?} is under the camera, above the status");
            }
        }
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
    }

    #[test]
    fn labels_are_drawn_inside_their_buttons() {
        let panel = Panel::default();
        let mut out = Vec::new();
        panel.draw(&mut out, None, &PanelState::default());
        assert_eq!(out.len(), 1280 * 720 * 4);
        for b in PanelButton::ALL.into_iter().filter(|b| !b.label().is_empty()) {
            let r = panel.button_rect(b);
            let label_px = count_in(&out, 1280, r, LABEL);
            // 2x2 or 3x3 squares: at least a few strokes per character.
            assert!(label_px >= 4 * 8 * b.label().len().min(4), "{b:?}: {label_px} label pixels");
            let (x, y) = centre(r);
            let around = (x - r.2 / 2 + 4, y, 1, 1);
            assert_eq!(count_in(&out, 1280, around, LABEL), 0, "{b:?}: the label is centred, not at the edge");
        }
    }

    #[test]
    fn a_held_button_is_drawn_pressed_and_a_playing_sound_greys_the_others() {
        let panel = Panel::default();
        let mut out = Vec::new();
        let state = PanelState {
            status: ControlStatus { held: Some(Motion::TurnLeft), ..ControlStatus::default() },
            sound_playing: Some(Sound::Sad),
            ..PanelState::default()
        };
        panel.draw(&mut out, None, &state);
        let inner = |b| {
            let r = panel.button_rect(b);
            pixel(&out, 1280, r.0 + 6, r.1 + 6)
        };
        assert_eq!(inner(PanelButton::Move(Motion::TurnLeft)), PRESSED_FILL);
        assert_eq!(inner(PanelButton::Move(Motion::Forward)), MOVE_FILL);
        assert_eq!(inner(PanelButton::Sound(Sound::Sad)), PRESSED_FILL);
        assert_eq!(inner(PanelButton::Sound(Sound::Happy)), GREYED_FILL);
        assert_eq!(inner(PanelButton::Sound(Sound::Alarm)), GREYED_FILL);
        assert_eq!(inner(PanelButton::Stop), STOP_FILL);
        assert_eq!(inner(PanelButton::GoHome), HOME_FILL);
        let going = PanelState { status: ControlStatus { going_home: true, ..ControlStatus::default() }, ..PanelState::default() };
        panel.draw(&mut out, None, &going);
        let r = panel.button_rect(PanelButton::GoHome);
        assert_eq!(pixel(&out, 1280, r.0 + 6, r.1 + 6), PRESSED_FILL, "going home lights GO HOME");
    }

    #[test]
    fn a_focused_field_shows_its_text_and_a_caret_and_keeps_the_end_of_a_long_line_in_view() {
        let panel = Panel::default();
        let mut out = Vec::new();
        let field = panel.button_rect(PanelButton::Field(Field::Move));
        let notes = panel.button_rect(PanelButton::Field(Field::Notes));
        panel.draw(&mut out, None, &PanelState::default());
        assert_eq!(count_in(&out, 1280, field, FIELD_TEXT), 0, "an empty field unfocused");
        let typed = PanelState { move_text: "F0.6 L45".into(), focus: Some(Field::Move), ..PanelState::default() };
        panel.draw(&mut out, None, &typed);
        let with_text = count_in(&out, 1280, field, FIELD_TEXT);
        assert!(with_text > 100, "{with_text}");
        assert_eq!(pixel(&out, 1280, field.0, field.1), FOCUS_OUTLINE);
        assert_eq!(pixel(&out, 1280, notes.0, notes.1), OUTLINE);
        assert_eq!(count_in(&out, 1280, notes, FIELD_TEXT), 0);
        // The row labels are drawn left of the fields.
        assert!(count_in(&out, 1280, (0, field.1, field.0, field.3), ROW_LABEL) > 50);
        // A line too long for the field: nothing spills onto Go.
        let long = PanelState { move_text: "F0.1 ".repeat(40), focus: Some(Field::Move), ..PanelState::default() };
        panel.draw(&mut out, None, &long);
        let go = panel.button_rect(PanelButton::Go);
        assert_eq!(count_in(&out, 1280, go, FIELD_TEXT), 0);
        assert_eq!(count_in(&out, 1280, (field.0 + field.2, field.1, go.0 - field.0 - field.2, field.3), FIELD_TEXT), 0);
    }

    #[test]
    fn the_camera_is_scaled_to_fit_and_letterboxed() {
        let panel = Panel::default();
        let mut out = Vec::new();
        let green = [0, 200, 0, 255];
        let state = PanelState { camera_age_ms: Some(100), ..PanelState::default() };
        // 4:3 into 960x540: 720x540, centred, with 120 px bars.
        panel.draw(&mut out, Some(&solid(64, 48, green)), &state);
        assert_eq!(pixel(&out, 1280, 480, 270), green);
        assert_eq!(pixel(&out, 1280, 125, 10), green);
        assert_eq!(pixel(&out, 1280, 10, 270), LETTERBOX);
        assert_eq!(pixel(&out, 1280, 950, 270), LETTERBOX);
        assert_eq!(count_in(&out, 1280, panel.camera_rect(), BANNER), 0, "a fresh picture has no banner");
        // A wider-than-16:9 picture gets bars above and below.
        panel.draw(&mut out, Some(&solid(200, 50, green)), &state);
        assert_eq!(pixel(&out, 1280, 480, 270), green);
        assert_eq!(pixel(&out, 1280, 480, 10), LETTERBOX);
    }

    #[test]
    fn a_stale_camera_shows_the_banner_over_the_last_picture() {
        let panel = Panel::default();
        let mut out = Vec::new();
        let state = PanelState { camera_age_ms: Some(CAMERA_LOST_MS + 1), ..PanelState::default() };
        let blue = [0, 0, 220, 255];
        panel.draw(&mut out, Some(&solid(640, 360, blue)), &state);
        assert!(count_in(&out, 1280, panel.camera_rect(), BANNER) > 10_000);
        assert_eq!(pixel(&out, 1280, 480, 20), blue, "the last picture still shows around the banner");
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
        let bottom = (0, 540, 1280, 180);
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
    fn drawing_is_deterministic_and_survives_odd_sizes() {
        let state = PanelState {
            status: ControlStatus { running: Some(4), last_done: Some(3), held: Some(Motion::Forward), ..ControlStatus::default() },
            camera_age_ms: Some(40),
            note: Some("x".repeat(500)),
            sound_playing: None,
            move_text: "F0.6 ".repeat(100),
            focus: Some(Field::Move),
            ..PanelState::default()
        };
        let frame = solid(640, 360, [10, 20, 30, 255]);
        let panel = Panel::default();
        let (mut a, mut b) = (Vec::new(), Vec::new());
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
