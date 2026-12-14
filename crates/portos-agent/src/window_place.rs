//! Where the droid window opens: where its page (the window's inside,
//! without the system's frame) goes, in physical screen pixels:
//!
//! - The first time it ever opens (setup, with no `window.json` yet), in
//!   the middle of the main monitor's work area, where you are looking.
//! - After that, in the work area's bottom-right corner, [`MARGIN`] in from
//!   its edges: beside your work, clear of the taskbar.
//! - Once you have moved it (its top strip), where you left it, as long as
//!   a monitor still shows that spot, moved in so all of it is on that
//!   monitor. A spot no monitor shows (one unplugged since) is forgotten for
//!   the corner.
//!
//! `portos-avatar` finds the monitors and keeps the spot in `window.json`
//! (beside the size, `window_size`); this module is the arithmetic, so it is
//! tested on every platform.

/// A rectangle in physical screen pixels (virtual-desktop coordinates).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    /// Whether the point is inside.
    #[must_use]
    pub fn contains(&self, (x, y): (i32, i32)) -> bool {
        x >= self.left && y >= self.top && x < self.left + self.width && y < self.top + self.height
    }
}

/// How far in from the work area's edges the bottom-right corner is, in
/// logical pixels.
pub const MARGIN: f64 = 16.0;

/// Where it opens without a spot of yours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// The first time ever: the middle of the work area.
    Centre,
    /// Every time after: the bottom-right corner.
    Corner,
}

/// The window's top-left for a window of `size` (physical pixels) in
/// `area`, the work area of a monitor with `scale` (its DPI scale).
#[must_use]
pub fn place(size: (i32, i32), area: Rect, start: Start, scale: f64) -> (i32, i32) {
    let at = match start {
        Start::Centre => (area.left + (area.width - size.0) / 2, area.top + (area.height - size.1) / 2),
        Start::Corner => {
            #[allow(clippy::cast_possible_truncation)] // a few pixels
            let margin = (MARGIN * if scale.is_finite() && scale > 0.0 { scale } else { 1.0 }).round() as i32;
            (area.left + area.width - size.0 - margin, area.top + area.height - size.1 - margin)
        }
    };
    within(at, size, area)
}

/// `at` moved in so a window of `size` there is inside `area`; a window
/// larger than `area` keeps its top-left corner on it.
#[must_use]
pub fn within(at: (i32, i32), size: (i32, i32), area: Rect) -> (i32, i32) {
    let axis = |v: i32, len: i32, lo: i32, span: i32| v.min(lo + span - len).max(lo);
    (axis(at.0, size.0, area.left, area.width), axis(at.1, size.1, area.top, area.height))
}

/// The middle of a window of `size` at `at`: the point whose monitor the
/// window is on.
#[must_use]
pub fn middle(at: (i32, i32), size: (i32, i32)) -> (i32, i32) {
    (at.0 + size.0 / 2, at.1 + size.1 / 2)
}

#[cfg(test)]
mod tests;
