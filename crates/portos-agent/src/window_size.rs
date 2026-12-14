//! The droid window's size, in logical pixels: what its grips, Ctrl+scroll
//! and Ctrl+= / Ctrl+- / Ctrl+0 ask for (`assets/resize.js`), clamped to
//! the limits below, and remembered across restarts (`window.json` in the
//! window's data folder). `portos-avatar` applies it; this module is the
//! arithmetic, so it is tested on every platform.
//!
//! Corners scale: the window keeps its shape (height to width), so the
//! character grows or shrinks with the same framing. The bottom edge
//! frames: the width (the character's scale) stays and the height shows
//! more or less of the body. A character pack's `frame.framing` narrows the
//! shapes the window may take (`aspect:` from the page) to those between
//! its chin and where its figure ends.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// The window's first size, and what Ctrl+0 goes back to: the droid's
/// portrait window since it first shipped.
pub const DEFAULT: Size = Size { width: 360.0, height: 480.0 };
/// The narrowest window: the window's buttons still fit across it, the
/// subtitles beside the call button, and a character's face is still readable.
pub const MIN_WIDTH: f64 = 240.0;
/// The widest: two and a half times the default, so the droid stays a
/// companion beside your work rather than a window over it.
pub const MAX_WIDTH: f64 = 900.0;
/// The shortest: the top strip, the pill, a two-row subtitle and the call
/// controls still fit without overlapping, and a VRM character in the
/// default width can be cropped to its head (its chin is 0.62 of the width
/// down, 223 px).
pub const MIN_HEIGHT: f64 = 200.0;
/// The tallest; never taller than the monitor either.
pub const MAX_HEIGHT: f64 = 1600.0;
/// The shapes (height over width) any character allows; a pack's framing
/// narrows them.
pub const RATIO_MIN: f64 = 0.5;
pub const RATIO_MAX: f64 = 2.5;
/// Ctrl+= and Ctrl+- scale by this much.
pub const ZOOM_STEP: f64 = 1.1;
/// Where the size is kept, in the window's data folder.
pub const STATE_FILE: &str = "window.json";

/// A size in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

impl Size {
    fn valid(self) -> bool {
        self.width.is_finite() && self.height.is_finite() && self.width > 0.0 && self.height > 0.0
    }

    fn ratio(self) -> f64 {
        self.height / self.width
    }

    fn rounded(self) -> Size {
        Size { width: self.width.round(), height: self.height.round() }
    }
}

/// The limits for the window on its monitor, with the character's shapes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub max_width: f64,
    pub max_height: f64,
    pub ratio_min: f64,
    pub ratio_max: f64,
}

impl Bounds {
    /// The limits on a monitor of `screen` logical pixels (none known: the
    /// limits alone).
    #[must_use]
    pub fn new(screen: Option<Size>) -> Bounds {
        let screen = screen.filter(|s| s.valid());
        Bounds {
            max_width: screen.map_or(MAX_WIDTH, |s| MAX_WIDTH.min(s.width)),
            max_height: screen.map_or(MAX_HEIGHT, |s| MAX_HEIGHT.min(s.height)),
            ratio_min: RATIO_MIN,
            ratio_max: RATIO_MAX,
        }
    }

    /// With the shapes a character allows, within [`RATIO_MIN`] to
    /// [`RATIO_MAX`]; `None`, or a range that is not one, allows them all.
    #[must_use]
    pub fn with_ratios(self, ratios: Option<(f64, f64)>) -> Bounds {
        let (lo, hi) = ratios
            .filter(|(lo, hi)| lo.is_finite() && hi.is_finite() && lo <= hi)
            .map_or((RATIO_MIN, RATIO_MAX), |(lo, hi)| (lo.clamp(RATIO_MIN, RATIO_MAX), hi.clamp(RATIO_MIN, RATIO_MAX)));
        Bounds { ratio_min: lo, ratio_max: hi, ..self }
    }

    fn width(&self, w: f64) -> f64 {
        between(w, MIN_WIDTH, self.max_width)
    }

    fn height(&self, width: f64, h: f64) -> f64 {
        between(h, MIN_HEIGHT.max(width * self.ratio_min), self.max_height.min(width * self.ratio_max))
    }
}

/// `v` within `lo..=hi`; when they cross (a small monitor), `hi`.
fn between(v: f64, lo: f64, hi: f64) -> f64 {
    if lo > hi { hi } else { v.clamp(lo, hi) }
}

/// Which point of the window stays where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// The bottom-right grip and the bottom edge.
    TopLeft,
    /// The bottom-left grip.
    TopRight,
    /// Ctrl+scroll and the keyboard: the character's head stays put.
    TopCentre,
}

/// What the page asks of the window (`assets/resize.js`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Request {
    /// A corner grip: this size (its shape is the one the drag began with),
    /// the other top corner staying.
    Scale(Size, Anchor),
    /// The bottom edge: this height, at the same width.
    Frame(f64),
    /// Ctrl+scroll or a pinch: scale by this factor.
    Zoom(f64),
    /// Ctrl+=.
    ZoomIn,
    /// Ctrl+-.
    ZoomOut,
    /// Ctrl+0: [`DEFAULT`].
    Reset,
    /// A drag or scroll ended: remember the size.
    End,
    /// The character's shapes (`frame.framing`); `None`: any.
    Ratios(Option<(f64, f64)>),
}

impl Request {
    /// `size:se:<w>:<h>`, `size:sw:<w>:<h>`, `size:s:<h>`, `size:end`,
    /// `zoom:in`, `zoom:out`, `zoom:reset`, `zoom:<factor>`,
    /// `aspect:<min>:<max>` or `aspect:`.
    #[must_use]
    pub fn parse(message: &str) -> Option<Request> {
        let num = |s: &str| s.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0);
        let parts: Vec<&str> = message.split(':').collect();
        match parts.as_slice() {
            ["size", corner @ ("se" | "sw"), w, h] => {
                let anchor = if *corner == "se" { Anchor::TopLeft } else { Anchor::TopRight };
                Some(Request::Scale(Size { width: num(w)?, height: num(h)? }, anchor))
            }
            ["size", "s", h] => Some(Request::Frame(num(h)?)),
            ["size", "end"] => Some(Request::End),
            ["zoom", "in"] => Some(Request::ZoomIn),
            ["zoom", "out"] => Some(Request::ZoomOut),
            ["zoom", "reset"] => Some(Request::Reset),
            ["zoom", f] => Some(Request::Zoom(num(f)?)),
            ["aspect", ""] => Some(Request::Ratios(None)),
            ["aspect", lo, hi] => Some(Request::Ratios(Some((num(lo)?, num(hi)?)))),
            _ => None,
        }
    }

    /// Whether the size it leaves is remembered at once (a drag or a
    /// scroll is remembered when it ends).
    #[must_use]
    pub fn saves(self) -> bool {
        matches!(self, Request::ZoomIn | Request::ZoomOut | Request::Reset | Request::End)
    }
}

/// The window scaled to about `want`, keeping `want`'s shape where the
/// limits allow, then held within them.
#[must_use]
pub fn scale(want: Size, b: &Bounds) -> Size {
    if !want.valid() {
        return restore(None, b);
    }
    let r = want.ratio();
    let lo = MIN_WIDTH.max(MIN_HEIGHT / r);
    let hi = b.max_width.min(b.max_height / r);
    let w = between(want.width, lo, hi);
    fit(Size { width: w, height: w * r }, b)
}

/// The window at `height`, its width (the character's scale) kept.
#[must_use]
pub fn frame(current: Size, height: f64, b: &Bounds) -> Size {
    fit(Size { width: current.width, height }, b)
}

/// `s` held within the limits: the width first, then the height for it.
#[must_use]
pub fn fit(s: Size, b: &Bounds) -> Size {
    let width = b.width(s.width);
    Size { width, height: b.height(width, s.height) }.rounded()
}

/// The size to start at: the remembered one, if any, within the limits of
/// the monitor the window opens on; else [`DEFAULT`].
#[must_use]
pub fn restore(saved: Option<Size>, b: &Bounds) -> Size {
    fit(saved.filter(|s| s.valid()).unwrap_or(DEFAULT), b)
}

/// The window's new size for `request`, from `current`, and the point that
/// stays; `None` for requests that do not resize it.
#[must_use]
pub fn apply(request: Request, current: Size, b: &Bounds) -> Option<(Size, Anchor)> {
    let zoom = |f: f64| (scale(Size { width: current.width * f, height: current.height * f }, b), Anchor::TopCentre);
    match request {
        Request::Scale(want, anchor) => Some((scale(want, b), anchor)),
        Request::Frame(h) => Some((frame(current, h, b), Anchor::TopLeft)),
        Request::Zoom(f) => Some(zoom(f)),
        Request::ZoomIn => Some(zoom(ZOOM_STEP)),
        Request::ZoomOut => Some(zoom(1.0 / ZOOM_STEP)),
        Request::Reset => Some((fit(DEFAULT, b), Anchor::TopCentre)),
        // New shapes: the height comes within them, the width stays.
        Request::Ratios(_) => Some((fit(current, b), Anchor::TopLeft)),
        Request::End => None,
    }
}

/// Where the window's top-left goes when it changes from `old` to `new`
/// with `anchor` staying, from `at` (all logical pixels).
#[must_use]
pub fn moved(at: (f64, f64), old: Size, new: Size, anchor: Anchor) -> (f64, f64) {
    match anchor {
        Anchor::TopLeft => at,
        Anchor::TopRight => (at.0 + old.width - new.width, at.1),
        Anchor::TopCentre => (at.0 + ((old.width - new.width) / 2.0).round(), at.1),
    }
}

/// The remembered size in `dir`, if there is a readable one.
#[must_use]
pub fn load(dir: &Path) -> Option<Size> {
    let text = std::fs::read_to_string(dir.join(STATE_FILE)).ok()?;
    serde_json::from_str::<Size>(&text).ok().filter(|s| s.valid())
}

/// Remembers `size` in `dir`, keeping the spot saved there.
///
/// # Errors
/// The folder cannot be written.
pub fn save(dir: &Path, size: Size) -> std::io::Result<()> {
    update(dir, |state| {
        state.insert("width".into(), size.width.into());
        state.insert("height".into(), size.height.into());
    })
}

/// Where you left the window (its top-left, in physical screen pixels;
/// `window_place`), if you have moved it.
#[must_use]
pub fn load_position(dir: &Path) -> Option<(i32, i32)> {
    #[derive(Deserialize)]
    struct At {
        x: i32,
        y: i32,
    }
    let text = std::fs::read_to_string(dir.join(STATE_FILE)).ok()?;
    serde_json::from_str::<At>(&text).ok().map(|a| (a.x, a.y))
}

/// Remembers where you left the window, keeping the size saved there.
///
/// # Errors
/// The folder cannot be written.
pub fn save_position(dir: &Path, (x, y): (i32, i32)) -> std::io::Result<()> {
    update(dir, |state| {
        state.insert("x".into(), x.into());
        state.insert("y".into(), y.into());
    })
}

/// Whether the window has ever opened with `dir` (its state file is there).
#[must_use]
pub fn opened_before(dir: &Path) -> bool {
    dir.join(STATE_FILE).exists()
}

/// Changes the saved state (an object; one that is not, or none, starts
/// empty), written beside it, then moved into place, so a crash leaves
/// the old one.
fn update(dir: &Path, change: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>)) -> std::io::Result<()> {
    let mut state = std::fs::read_to_string(dir.join(STATE_FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| match v {
            serde_json::Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();
    change(&mut state);
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{STATE_FILE}.new"));
    std::fs::write(&tmp, serde_json::to_vec(&state).map_err(std::io::Error::other)?)?;
    std::fs::rename(&tmp, dir.join(STATE_FILE))
}

#[cfg(test)]
mod tests;
