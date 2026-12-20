//! The screen the model sees: the camera picture on the left, a column of large buttons on the
//! right and a status line along the bottom, drawn in software into RGBA8.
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
/// The button column, in design pixels.
const COLUMN_X: u32 = 975;
const BUTTON_W: u32 = 290;
const BUTTON_H: u32 = 60;
const BUTTON_GAP: u32 = 6;
/// Extra space between the drive buttons and the sound buttons.
const GROUP_GAP: u32 = 12;
const FIRST_BUTTON_Y: u32 = 3;
/// Outline thickness of a button.
const BORDER: u32 = 3;
/// Label scale: 5x7 glyphs drawn 3x.
const LABEL_SCALE: u32 = 3;
/// A picture older than this is shown as lost.
pub const CAMERA_LOST_MS: u64 = 2000;

const BACKGROUND: [u8; 4] = [18, 18, 22, 255];
const LETTERBOX: [u8; 4] = [0, 0, 0, 255];
const NO_CAMERA: [u8; 4] = [40, 40, 46, 255];
const MOVE_FILL: [u8; 4] = [28, 70, 170, 255];
const SOUND_FILL: [u8; 4] = [20, 120, 60, 255];
const PRESSED_FILL: [u8; 4] = [255, 200, 0, 255];
const GREYED_FILL: [u8; 4] = [80, 80, 84, 255];
const OUTLINE: [u8; 4] = [190, 190, 200, 255];
const LABEL: [u8; 4] = [255, 255, 255, 255];
const PRESSED_LABEL: [u8; 4] = [0, 0, 0, 255];
const GREYED_LABEL: [u8; 4] = [150, 150, 150, 255];
/// The "camera lost" banner.
pub const BANNER: [u8; 4] = [200, 0, 0, 255];
const STATUS_TEXT: [u8; 4] = [235, 235, 235, 255];
const ERROR_TEXT: [u8; 4] = [255, 150, 60, 255];
const NOTE_TEXT: [u8; 4] = [150, 200, 255, 255];

/// A button on the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelButton {
    Move(Motion),
    Sound(Sound),
}

impl PanelButton {
    /// Every button, top to bottom.
    pub const ALL: [PanelButton; 8] = [
        PanelButton::Move(Motion::Forward),
        PanelButton::Move(Motion::Back),
        PanelButton::Move(Motion::TurnLeft),
        PanelButton::Move(Motion::TurnRight),
        PanelButton::Move(Motion::TurnAround),
        PanelButton::Sound(Sound::Happy),
        PanelButton::Sound(Sound::Sad),
        PanelButton::Sound(Sound::Alarm),
    ];

    /// The button's label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            PanelButton::Move(m) => m.label(),
            PanelButton::Sound(s) => s.label(),
        }
    }

    /// Its rectangle in design pixels.
    fn design_rect(self) -> (u32, u32, u32, u32) {
        let index = PanelButton::ALL.iter().position(|b| *b == self).unwrap_or(0);
        let index = u32::try_from(index).unwrap_or(0);
        let group = if matches!(self, PanelButton::Sound(_)) { GROUP_GAP } else { 0 };
        (COLUMN_X, FIRST_BUTTON_Y + index * (BUTTON_H + BUTTON_GAP) + group, BUTTON_W, BUTTON_H)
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
}

/// The status line: `move #N running · last done #M`, with `idle` when no move runs and `none`
/// when no move has finished yet.
#[must_use]
pub fn status_line(s: &ControlStatus) -> String {
    let running = s.running.map_or_else(|| "idle".to_owned(), |n| format!("move #{n} running"));
    let done = s.last_done.map_or_else(|| "none".to_owned(), |m| format!("#{m}"));
    format!("{running} · last done {done}")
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

    /// The button under (`x`, `y`), if any.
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
            self.draw_button(&mut canvas, b, state);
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
        };
        let border = self.sx(BORDER).max(1);
        c.fill(x, y, w, h, OUTLINE);
        c.fill(x + border, y + border, w.saturating_sub(2 * border), h.saturating_sub(2 * border), fill);
        c.text_centered((x, y, w, h), self.text_scale(LABEL_SCALE), label, b.label());
    }

    fn draw_status(self, c: &mut Canvas<'_>, state: &PanelState) {
        let scale = self.text_scale(3);
        let line_h = (GLYPH_H + 4) * scale;
        let x = self.sx(16);
        let mut y = self.sy(CAMERA_H + 16);
        let camera = match state.camera_age_ms {
            Some(age) => format!("camera {age} ms"),
            None => "no camera".to_owned(),
        };
        c.text(x, y, scale, STATUS_TEXT, &format!("{} · {camera}", status_line(&state.status)));
        if let Some(error) = &state.status.last_error {
            y += line_h;
            c.text(x, y, scale, ERROR_TEXT, &format!("error: {error}"));
        }
        if let Some(note) = &state.note {
            y += line_h;
            c.text(x, y, scale, NOTE_TEXT, note);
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
                assert!(r.2 >= 120 && r.3 >= 60, "{b:?} is {r:?} on {panel:?}");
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
        for (x, y) in [(10, 10), (480, 270), (640, 700), (1279, 719), (970, 300)] {
            assert_eq!(panel.hit(x, y), None, "({x}, {y})");
        }
        // The gap between two buttons.
        let a = panel.button_rect(PanelButton::Move(Motion::Forward));
        assert_eq!(panel.hit(a.0 + 10, a.1 + a.3), None);
    }

    #[test]
    fn buttons_do_not_overlap_and_stay_in_the_column() {
        let panel = Panel::default();
        let rects: Vec<_> = PanelButton::ALL.iter().map(|b| panel.button_rect(*b)).collect();
        for pair in rects.windows(2) {
            assert!(pair[0].1 + pair[0].3 <= pair[1].1, "{pair:?}");
        }
        for r in &rects {
            assert!(r.0 >= 960 && r.0 + r.2 <= 1280 && r.1 + r.3 <= 540, "{r:?}");
        }
    }

    #[test]
    fn status_line_names_the_running_and_the_last_done_move() {
        let s = |running, last_done| ControlStatus { running, last_done, ..ControlStatus::default() };
        assert_eq!(status_line(&s(None, None)), "idle · last done none");
        assert_eq!(status_line(&s(Some(12), Some(11))), "move #12 running · last done #11");
        assert_eq!(status_line(&s(None, Some(3))), "idle · last done #3");
        assert_eq!(status_line(&s(Some(1), None)), "move #1 running · last done none");
    }

    #[test]
    fn labels_are_drawn_inside_their_buttons() {
        let panel = Panel::default();
        let mut out = Vec::new();
        panel.draw(&mut out, None, &PanelState::default());
        assert_eq!(out.len(), 1280 * 720 * 4);
        for b in PanelButton::ALL {
            let r = panel.button_rect(b);
            let label_px = count_in(&out, 1280, r, LABEL);
            // 3x3 squares: at least a few strokes per character.
            assert!(label_px >= 9 * 8 * b.label().len().min(4), "{b:?}: {label_px} label pixels");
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
