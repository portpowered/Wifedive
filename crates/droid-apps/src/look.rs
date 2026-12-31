//! How the panel's frame and the device's tab look. They are laid out for 1280x720, and drawn at the
//! size of the panel.

use crate::canvas::{Canvas, Color, Rect};
use crate::font;

const DESIGN_W: u32 = 1280;
const DESIGN_H: u32 = 720;
/// Outline thickness of a button.
const BORDER: u32 = 3;
/// Label scale: 5x7 glyphs drawn 3x, smaller when the label does not fit.
const LABEL_SCALE: u32 = 3;
/// Scale of what is typed and of the lines of text.
const SMALL_SCALE: u32 = 2;

pub const MOVE_FILL: Color = [28, 70, 170, 255];
pub const SOUND_FILL: Color = [20, 120, 60, 255];
pub const MACRO_FILL: Color = [40, 90, 120, 255];
pub const STOP_FILL: Color = [190, 20, 20, 255];
pub const HOME_FILL: Color = [90, 60, 150, 255];
pub const ROW_BUTTON_FILL: Color = [60, 60, 70, 255];
pub const FIELD_FILL: Color = [40, 40, 46, 255];
pub const PRESSED_FILL: Color = [255, 200, 0, 255];
pub const GREYED_FILL: Color = [80, 80, 84, 255];
pub const OUTLINE: Color = [190, 190, 200, 255];
pub const LABEL: Color = [255, 255, 255, 255];
pub const PRESSED_LABEL: Color = [0, 0, 0, 255];
pub const GREYED_LABEL: Color = [150, 150, 150, 255];
pub const ROW_LABEL: Color = [160, 160, 170, 255];
pub const ERROR_TEXT: Color = [255, 150, 60, 255];

/// The size of a panel, and what the design comes to on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scale {
    pub width: u32,
    pub height: u32,
}

impl Default for Scale {
    fn default() -> Scale {
        Scale { width: DESIGN_W, height: DESIGN_H }
    }
}

impl Scale {
    /// A design x or width in panel pixels.
    #[must_use]
    pub fn x(self, v: u32) -> u32 {
        narrow(u64::from(v) * u64::from(self.width) / u64::from(DESIGN_W))
    }

    /// A design y or height in panel pixels.
    #[must_use]
    pub fn y(self, v: u32) -> u32 {
        narrow(u64::from(v) * u64::from(self.height) / u64::from(DESIGN_H))
    }

    #[must_use]
    pub fn rect(self, (x, y, w, h): Rect) -> Rect {
        (self.x(x), self.y(y), self.x(w), self.y(h))
    }

    /// A design text scale at this panel's size (at least 1).
    #[must_use]
    pub fn text(self, design: u32) -> u32 {
        self.x(design).min(self.y(design)).max(1)
    }

    /// The scale of what is typed and of the lines of text.
    #[must_use]
    pub fn small_text(self) -> u32 {
        self.text(SMALL_SCALE)
    }

    #[must_use]
    pub fn border(self) -> u32 {
        self.x(BORDER).max(1)
    }

    /// An outlined box at `r`, in panel pixels.
    pub fn outlined(self, canvas: &mut Canvas<'_>, r: Rect, outline: Color, fill: Color) {
        let (x, y, w, h) = r;
        let border = self.border();
        canvas.fill(r, outline);
        canvas.fill((x + border, y + border, w.saturating_sub(2 * border), h.saturating_sub(2 * border)), fill);
    }

    /// A button at `r`, in panel pixels.
    pub fn button(self, canvas: &mut Canvas<'_>, r: Rect, text: &str, (fill, ink): (Color, Color)) {
        self.outlined(canvas, r, OUTLINE, fill);
        // Inside the outline, with a little room.
        let room = r.2.saturating_sub(4 * self.border());
        let scale = fitting(text, room, self.text(LABEL_SCALE));
        // A label too long even at the smallest scale is cut, never drawn past the outline.
        let fits = (room / scale + 1) / font::ADVANCE;
        let shown: String = text.chars().take(fits as usize).collect();
        canvas.label(r, scale, ink, &shown);
    }
}

/// The largest scale up to `most` at which `text` is no wider than `room`, or the smallest there is.
pub(crate) fn fitting(text: &str, room: u32, most: u32) -> u32 {
    (1..=most).rev().find(|s| font::text_width(text, *s) <= room).unwrap_or(1)
}

/// A `u64` known to fit (a coordinate scaled down from a `u32`) as a `u32`.
#[must_use]
pub fn narrow(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}
