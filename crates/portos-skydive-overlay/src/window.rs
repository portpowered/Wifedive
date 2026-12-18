//! The overlay's window specification and the scene it presents.

use crate::{Bounds, GroupId, Point, Scene};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

/// The Win32 extended styles and display affinity, also inspectable without opening a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowSpec {
    pub rect: Rect,
    pub extended_style: u32,
    pub display_affinity: u32,
}

// WDA_NONE keeps ink visible in screen capture.
const INK_DISPLAY_AFFINITY: u32 = 0;
// WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW
const OVERLAY_STYLE: u32 = 0x0808_00a8;

impl WindowSpec {
    #[must_use]
    pub const fn new(rect: Rect) -> Self {
        Self { rect, extended_style: OVERLAY_STYLE, display_affinity: INK_DISPLAY_AFFINITY }
    }
}

/// Geometry-only hit test for a separate hover close control. The overlay stays click-through.
/// The caller supplies the close box for each visible group, in overlay-local pixels.
pub fn group_at_close_box<G>(scene: &Scene<G>, point: Point, close_box: impl Fn(Bounds) -> Option<Bounds>) -> Option<GroupId>
where
    G: crate::Glyphs,
{
    scene.groups().into_iter().rev().find_map(|(id, bounds)| {
        let b = close_box(bounds)?;
        (point.x >= b.min.x && point.x < b.max.x && point.y >= b.min.y && point.y < b.max.y).then_some(id)
    })
}

pub use live::{Overlay, WindowSurface, WindowTeardown};

mod hover;
mod live;
