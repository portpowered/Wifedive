//! W9, the coordinate mapper: picture pixels (context and inspect frames), relative desktop points
//! and screen pixels, converted through the media crate's picture transform (windows plan §5.2,
//! §7.1). Pure; compiles and is tested on every system.
//!
//! The granted display fills the whole picture: the media crate fits each picture's size to the
//! display (`geom::picture_size`: aspect kept, even sides), so there are no bars and the sizes
//! follow the display ([`Mapper::picture_size`]). A picture point outside the picture is not on
//! the display: it fails as [`OutOfBounds`], and no input is sent. One [`Mapper`] belongs to one coordinate
//! epoch (the display rectangle at the time its frames were captured), so a command is always
//! mapped with the transform of the frame the model looked at.
//!
//! Screen pixels are physical pixels of the virtual desktop (the process is per-monitor DPI aware),
//! so a second monitor to the left or above has negative coordinates. "Desktop points" are
//! device-independent units (96 per inch); a display's scale factor is its DPI over 96.

use std::fmt;

use portos_skydive_media::geom::Letterbox;
use portos_skydive_media::{BASE_DPI, Epoch, FrameKind, Size};

/// `SendInput`'s absolute coordinates: 0 to 65,535 across the (virtual) desktop (`MOUSEINPUT`).
const ABSOLUTE_SPAN: i64 = 65_536;
const ABSOLUTE_MAX: i32 = 65_535;
/// A pixel's centre, from its top-left corner.
const PIXEL_CENTRE: f64 = 0.5;

/// A physical pixel of the virtual desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScreenPx {
    pub x: i32,
    pub y: i32,
}

/// A relative move in desktop points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DesktopDelta {
    pub dx: f64,
    pub dy: f64,
}

/// Which picture a point is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picture {
    Context,
    Inspect,
}

/// A point that is not on the display.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OutOfBounds {
    /// Outside the picture (the picture has no bars: all of it is the display).
    Letterbox { x: f64, y: f64 },
    /// One axis of a move is outside the display.
    Axis { axis: char, value: f64 },
    /// A screen pixel outside the display.
    Screen(ScreenPx),
    /// Not a finite number.
    NotFinite,
}

impl fmt::Display for OutOfBounds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Letterbox { x, y } => write!(f, "({x}, {y}) is outside the picture"),
            Self::Axis { axis, value } => write!(f, "{axis} = {value} is outside the picture"),
            Self::Screen(p) => write!(f, "({}, {}) is outside the display", p.x, p.y),
            Self::NotFinite => f.write_str("the coordinate is not a number"),
        }
    }
}

impl std::error::Error for OutOfBounds {}

/// A display, in physical pixels of the virtual desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DisplayRect {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    /// Effective DPI (96 is 100 %, 144 is 150 %, 192 is 200 %).
    pub dpi: u32,
}

impl DisplayRect {
    #[must_use]
    pub const fn new(left: i32, top: i32, width: u32, height: u32, dpi: u32) -> Self {
        Self { left, top, width, height, dpi }
    }

    /// Whether the pixel is on this display.
    #[must_use]
    pub fn contains(&self, p: ScreenPx) -> bool {
        let (x, y) = (i64::from(p.x) - i64::from(self.left), i64::from(p.y) - i64::from(self.top));
        (0..i64::from(self.width)).contains(&x) && (0..i64::from(self.height)).contains(&y)
    }

    /// Index on the display-local 8 by 8 observation grid.
    #[must_use]
    pub fn observation_tile(&self, p: ScreenPx) -> Option<u8> {
        const GRID: i64 = 8;
        if !self.contains(p) {
            return None;
        }
        let column = (i64::from(p.x) - i64::from(self.left)) * GRID / i64::from(self.width);
        let row = (i64::from(p.y) - i64::from(self.top)) * GRID / i64::from(self.height);
        u8::try_from(row * GRID + column).ok()
    }

    /// Physical pixels per desktop point.
    #[must_use]
    pub fn scale(&self) -> f64 {
        f64::from(self.dpi.max(1)) / f64::from(BASE_DPI)
    }

    /// The nearest pixel of this display to `p`.
    #[must_use]
    pub fn clamp(&self, p: ScreenPx) -> ScreenPx {
        let max_x = i64::from(self.left) + i64::from(self.width.max(1)) - 1;
        let max_y = i64::from(self.top) + i64::from(self.height.max(1)) - 1;
        ScreenPx {
            x: i32::try_from(i64::from(p.x).clamp(i64::from(self.left), max_x)).unwrap_or(self.left),
            y: i32::try_from(i64::from(p.y).clamp(i64::from(self.top), max_y)).unwrap_or(self.top),
        }
    }
}

/// The display containing `p`, if any.
#[must_use]
pub fn display_containing(displays: &[DisplayRect], p: ScreenPx) -> Option<&DisplayRect> {
    displays.iter().find(|d| d.contains(p))
}

/// The smallest rectangle holding every display: the virtual desktop `SendInput`'s absolute
/// coordinates span. `None` for no displays.
#[must_use]
pub fn virtual_bounds(displays: &[DisplayRect]) -> Option<DisplayRect> {
    let first = displays.first()?;
    let (mut l, mut t) = (i64::from(first.left), i64::from(first.top));
    let (mut r, mut b) = (l + i64::from(first.width), t + i64::from(first.height));
    for d in displays {
        l = l.min(i64::from(d.left));
        t = t.min(i64::from(d.top));
        r = r.max(i64::from(d.left) + i64::from(d.width));
        b = b.max(i64::from(d.top) + i64::from(d.height));
    }
    Some(DisplayRect {
        left: i32::try_from(l).ok()?,
        top: i32::try_from(t).ok()?,
        width: u32::try_from(r - l).ok()?,
        height: u32::try_from(b - t).ok()?,
        dpi: first.dpi,
    })
}

/// A screen pixel as `SendInput`'s absolute coordinates (0..=65535 across `desktop`), chosen so
/// that Windows' own conversion back lands on the same pixel. `p` is clamped to the desktop.
#[must_use]
pub fn to_absolute(p: ScreenPx, desktop: &DisplayRect) -> (i32, i32) {
    let axis = |v: i32, origin: i32, extent: u32| -> i32 {
        let extent = i64::from(extent.max(1));
        let off = (i64::from(v) - i64::from(origin)).clamp(0, extent - 1);
        // The smallest n with floor(n * extent / 65536) == off.
        let n = (off * ABSOLUTE_SPAN + extent - 1) / extent;
        i32::try_from(n.min(i64::from(ABSOLUTE_MAX))).unwrap_or(ABSOLUTE_MAX)
    };
    (axis(p.x, desktop.left, desktop.width), axis(p.y, desktop.top, desktop.height))
}

/// A relative move in desktop points as screen pixels (fractional): points times the display's
/// scale factor.
#[must_use]
pub fn desktop_delta_to_screen(delta: DesktopDelta, display: &DisplayRect) -> (f64, f64) {
    (delta.dx * display.scale(), delta.dy * display.scale())
}

/// Screen pixels as desktop points.
#[must_use]
pub fn screen_to_desktop(px: (f64, f64), display: &DisplayRect) -> DesktopDelta {
    DesktopDelta { dx: px.0 / display.scale(), dy: px.1 / display.scale() }
}

/// Everything one coordinate epoch needs: the display (its origin and DPI) and the media crate's
/// transform of each picture. The picture geometry lives in `portos_skydive_media::geom`, the one
/// implementation ([`Letterbox`], now without bars); this type only adds the monitor origin and the
/// rounding to a screen pixel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mapper {
    display: DisplayRect,
    context: Letterbox,
    inspect: Letterbox,
}

impl Mapper {
    /// The transform of `display` for the pictures the media crate fits to it at its DPI. `None`
    /// for an empty display.
    #[must_use]
    pub fn new(display: DisplayRect) -> Option<Self> {
        let size = Size::new(display.width, display.height);
        if size.width == 0 || size.height == 0 {
            return None;
        }
        let picture = |kind| Letterbox::new(size, kind, display.scale(), Epoch(0));
        Some(Self { display, context: picture(FrameKind::Context), inspect: picture(FrameKind::Inspect) })
    }

    /// The transform the media pipeline published for one epoch. `display` gives the monitor
    /// origin and DPI. `None` unless both transforms are of this display (same size) and of the
    /// same epoch, so a point can never land off the monitor.
    #[must_use]
    pub fn from_letterboxes(display: DisplayRect, context: Letterbox, inspect: Letterbox) -> Option<Self> {
        let size = Size::new(display.width, display.height);
        (context.display == size && inspect.display == size && context.epoch == inspect.epoch && size.width > 0 && size.height > 0)
            .then_some(Self { display, context, inspect })
    }

    #[must_use]
    pub fn display(&self) -> &DisplayRect {
        &self.display
    }

    #[must_use]
    pub fn letterbox(&self, picture: Picture) -> &Letterbox {
        match picture {
            Picture::Context => &self.context,
            Picture::Inspect => &self.inspect,
        }
    }

    /// The size in pixels of `picture` for this display.
    #[must_use]
    pub fn picture_size(&self, picture: Picture) -> Size {
        self.letterbox(picture).picture
    }

    /// The media epoch of the frames this mapper was built for.
    #[must_use]
    pub fn epoch(&self) -> Epoch {
        self.context.epoch
    }

    /// A display coordinate (continuous; pixel `i` covers `[i, i + 1)`) as a screen pixel index on
    /// one axis of the monitor: floored, clamped to the monitor's extent, plus its origin.
    fn screen_axis(v: f64, origin: i32, extent: u32) -> i32 {
        // Non-negative after the max, and the clamp keeps it below `extent`, so the cast neither
        // wraps nor loses more than the fraction the floor drops.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let i = v.floor().max(0.0) as u32;
        origin.saturating_add(i32::try_from(i.min(extent.saturating_sub(1))).unwrap_or(0))
    }

    /// A picture point as a screen pixel of the monitor. An integer picture point means the
    /// pixel's top-left corner, and the floor to a screen pixel leaves up to about half a picture
    /// pixel of top-left bias; that is accepted. A point outside the picture is out of bounds; it is
    /// never clamped.
    pub fn to_screen(&self, picture: Picture, x: f64, y: f64) -> Result<ScreenPx, OutOfBounds> {
        if !x.is_finite() || !y.is_finite() {
            return Err(OutOfBounds::NotFinite);
        }
        let (dx, dy) = self.letterbox(picture).to_display(x, y).ok_or(OutOfBounds::Letterbox { x, y })?;
        Ok(ScreenPx {
            x: Self::screen_axis(dx, self.display.left, self.display.width),
            y: Self::screen_axis(dy, self.display.top, self.display.height),
        })
    }

    /// One picture x as a screen x; out of bounds outside the picture.
    pub fn x_to_screen(&self, picture: Picture, x: f64) -> Result<i32, OutOfBounds> {
        if !x.is_finite() {
            return Err(OutOfBounds::NotFinite);
        }
        let lb = self.letterbox(picture);
        // Any row of the content will do for one axis.
        let (dx, _) = lb.to_display(x, f64::from(lb.content.top)).ok_or(OutOfBounds::Axis { axis: 'x', value: x })?;
        Ok(Self::screen_axis(dx, self.display.left, self.display.width))
    }

    /// One picture y as a screen y; out of bounds outside the picture.
    pub fn y_to_screen(&self, picture: Picture, y: f64) -> Result<i32, OutOfBounds> {
        if !y.is_finite() {
            return Err(OutOfBounds::NotFinite);
        }
        let lb = self.letterbox(picture);
        let (_, dy) = lb.to_display(f64::from(lb.content.left), y).ok_or(OutOfBounds::Axis { axis: 'y', value: y })?;
        Ok(Self::screen_axis(dy, self.display.top, self.display.height))
    }

    /// A screen pixel as the picture point of its centre. `None` off the display.
    #[must_use]
    pub fn screen_to_picture(&self, picture: Picture, p: ScreenPx) -> Option<(f64, f64)> {
        if !self.display.contains(p) {
            return None;
        }
        let (dx, dy) = (f64::from(p.x - self.display.left) + PIXEL_CENTRE, f64::from(p.y - self.display.top) + PIXEL_CENTRE);
        Some(self.letterbox(picture).to_picture(dx, dy))
    }

    /// A relative move in picture pixels as screen pixels (fractional).
    #[must_use]
    pub fn delta_to_screen(&self, picture: Picture, dx: f64, dy: f64) -> (f64, f64) {
        let lb = self.letterbox(picture);
        (dx / lb.scale_x(), dy / lb.scale_y())
    }
}

#[cfg(test)]
mod tests;
