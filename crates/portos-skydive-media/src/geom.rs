//! The picture's size and the transform from the display to it. The picture
//! keeps the display's aspect ratio (no bars, no crop, no display-mode
//! change) and is sized as the Mac app sizes its Skydive-V1 capture (as the
//! recordings show):
//!
//! 1. **Base** (`edge:1024`, downscale only): the longest side 1024, the
//!    other truncated and floored to even. A display whose longest side is at
//!    most 1024 pixels is taken 1:1 (even-floored) and nothing below runs.
//! 2. **Budget shrink:** if the base needs more than the budget of 32×32
//!    blocks (768 for context), the grid solver fits the display into the
//!    budget instead.
//! 3. **Point floor:** if either side is below `floor` × the display's size
//!    in points (0.41 for context; points are DIPs, pixels / DPI scale), the
//!    floor, even-rounded, becomes a candidate; the grid solver fits it to
//!    its own block count (at most the budget), and the result replaces the
//!    base when it is at least as large on both sides.
//!
//! Every size is even (NV12 chroma is 2×2), at most 255 blocks a side (the
//! grid solver's range) and 4,096 blocks. Examples (context): 1920×1080 → 1024×576, 2560×1440 →
//! 1056×594, 3840×2160 → 1152×648, 1280×1024 → 960×768, the recorded Mac's
//! 3456×2234 (1728×1117 points) → 1024×660.
//!
//! [`Letterbox`] (the name stays: the coordinate mapper, W9, consumes it) is
//! the exact transform the GPU scaler applies, so the mapper can invert it to
//! the pixel. Its content rectangle is the whole picture and its offsets are
//! 0. The scaler maps the display's edges onto the picture's edges, so each
//! axis has its own exact scale `picture / display`; even rounding makes them
//! differ by under 2 px over the whole picture. Coordinates are continuous:
//! pixel `i` covers `[i, i + 1)`, its centre is `i + 0.5`.

use crate::{Epoch, FrameKind, Size};

/// A rectangle in picture pixels: left, top, right and bottom (exclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl Rect {
    #[must_use]
    pub fn width(&self) -> u32 {
        self.right - self.left
    }

    #[must_use]
    pub fn height(&self) -> u32 {
        self.bottom - self.top
    }
}

/// A pixel's centre, from its top-left corner.
const PIXEL_CENTRE: f64 = 0.5;

/// The side of one block of the encoder's size budget.
pub const BLOCK: u32 = 32;
/// The most 32×32 blocks a picture may have (the reference's hard cap).
pub const MAX_BLOCKS: u32 = 4096;
/// The most 32-pixel blocks along one side: the grid solver tries 1..=255
/// across and at most 255 down.
pub const MAX_SIDE_BLOCKS: u32 = 255;
/// The base picture's longest side (`edge:1024`, downscale only).
pub const EDGE: u32 = 1024;

/// How far a picture kind may grow beyond the base: the point floor and the
/// block budget.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Budget {
    /// The fraction of the display's size in points each side should reach.
    pub floor: f64,
    /// The most 32×32 blocks.
    pub blocks: u32,
    /// The most 32-pixel blocks along either side.
    pub side_blocks: u32,
}

/// The context picture's budget (reproduced by the recordings).
pub const CONTEXT_BUDGET: Budget = Budget { floor: 0.41, blocks: 768, side_blocks: MAX_SIDE_BLOCKS };

/// The inspect still's budget: 0.78 ×
/// points and 2,048 blocks, through the same steps as the context picture.
/// It reproduces the recorded Mac's 1376×890 (H.264 level 3.2, which the
/// real server took in `real-server-highres-143`). 2,048 blocks allow up to
/// 8,192 macroblocks, so a 4K display at 100 % or 150 % gets a 1920×1080
/// still: level 4.0, above the offer's 3.1 and above anything recorded.
///
/// **Status: provisional until the owner's G3 run (Task 38, Open question
/// 15).** `live_g3_inspect` (`crates/portos-skydive/tests/g3_calibrate.rs`)
/// runs `image-inspection` live, three times, on the primary display, and
/// reports confirmed acceptance or an undecided result. Run it at 100 %, 150 %
/// and 200 % on a 1080p and a 4K display. Its date and result go in this comment.
/// If independent evidence confirms a server rejection above level 3.2, use
/// [`INSPECT_BUDGET_LEVEL_32`].
pub const INSPECT_BUDGET: Budget = Budget { floor: 0.78, blocks: 2048, side_blocks: MAX_SIDE_BLOCKS };

/// The fallback from wire Open question 14: the same floor with 1,280 blocks,
/// so no still is above H.264 level 3.2. Source: level 3.2's largest frame
/// is 5,120 macroblocks of 16×16 (H.264 Table A-1, [`crate::nal::level_for`]).
/// Each side is capped at floor(sqrt(8 × 5,120)) = 202 macroblocks, or 101
/// blocks of 32×32. It keeps the Mac's 1376×890 (1,204
/// blocks); a 4K display at 100 % or 150 % gets 1504×846 instead of 1920×1080.
pub const INSPECT_BUDGET_LEVEL_32: Budget = Budget { floor: 0.78, blocks: 1280, side_blocks: 101 };

/// The context picture for a `display_w`×`display_h` display (physical
/// pixels) at `dpi_scale` physical pixels per point (1.0 at 96 DPI).
#[must_use]
pub fn fit_size(display_w: u32, display_h: u32, dpi_scale: f64) -> (u32, u32) {
    fit(display_w, display_h, dpi_scale, CONTEXT_BUDGET)
}

/// The inspect still for a `display_w`×`display_h` display at `dpi_scale`.
/// See [`INSPECT_BUDGET`]: the bound is unconfirmed until G3.
#[must_use]
pub fn inspect_size(display_w: u32, display_h: u32, dpi_scale: f64) -> (u32, u32) {
    fit(display_w, display_h, dpi_scale, INSPECT_BUDGET)
}

/// The picture of `kind` for `display` at `dpi_scale`.
#[must_use]
pub fn picture_size(display: Size, kind: FrameKind, dpi_scale: f64) -> Size {
    let (w, h) = match kind {
        FrameKind::Context => fit_size(display.width, display.height, dpi_scale),
        FrameKind::Inspect => inspect_size(display.width, display.height, dpi_scale),
    };
    Size::new(w, h)
}

/// The steps in the module comment, for one budget.
#[must_use]
pub fn fit(display_w: u32, display_h: u32, dpi_scale: f64, budget: Budget) -> (u32, u32) {
    let native = (u64::from(display_w), u64::from(display_h));
    if native.0 < 2 || native.1 < 2 {
        return (2, 2);
    }
    let long = native.0.max(native.1);
    let edge = u64::from(EDGE.min(budget.side_blocks.clamp(1, MAX_SIDE_BLOCKS) * BLOCK));
    if long <= edge {
        return (to32(even_floor(native.0)), to32(even_floor(native.1)));
    }
    let base = (even_floor(native.0 * edge / long), even_floor(native.1 * edge / long));
    let limit = u64::from(budget.blocks.clamp(1, MAX_BLOCKS));
    let (w, h) =
        if blocks(base) > limit { grid(native, limit, budget.side_blocks) } else { raise_to_floor(base, native, dpi_scale, budget, limit) };
    (to32(w), to32(h))
}

/// Step 3: the point floor, fitted to the block grid; kept only if it is at
/// least the base on both sides.
fn raise_to_floor(base: (u64, u64), native: (u64, u64), dpi_scale: f64, budget: Budget, limit: u64) -> (u64, u64) {
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.0 { dpi_scale } else { 1.0 };
    #[allow(clippy::cast_precision_loss)] // display sizes are far below 2^52
    let target = |n: u64| budget.floor * (n as f64) / scale;
    let (tw, th) = (target(native.0), target(native.1));
    #[allow(clippy::cast_precision_loss)]
    if base.0 as f64 >= tw && base.1 as f64 >= th {
        return base;
    }
    let candidate = (even_round(tw, native.0), even_round(th, native.1));
    let fitted = grid(native, blocks(candidate).min(limit), budget.side_blocks);
    if fitted.0 >= base.0 && fitted.1 >= base.1 { fitted } else { base }
}

/// The grid solver: the largest scale of `native` whose picture fits
/// `budget` blocks as `i` blocks across by `budget / i` down, with both sides
/// bounded by `side_blocks`. The picture is that scale of the display, even-rounded.
fn grid(native: (u64, u64), budget: u64, side_blocks: u32) -> (u64, u64) {
    let block = u64::from(BLOCK);
    // The best scale as a fraction num / den, compared exactly.
    let mut best = (0u64, 1u64);
    let max_side = u64::from(side_blocks.clamp(1, MAX_SIDE_BLOCKS));
    for i in 1..=max_side {
        let across = (i * block, native.0);
        let down = ((budget / i).min(max_side) * block, native.1);
        let f = if across.0 * down.1 <= down.0 * across.1 { across } else { down };
        if f.0 * best.1 > best.0 * f.1 {
            best = f;
        }
    }
    let side = |n: u64| {
        // 2·round(n·f / 2), half away from zero, capped at the display.
        let half = (n * best.0 + best.1) / (2 * best.1);
        (half.min(n / 2) * 2).max(2)
    };
    (side(native.0), side(native.1))
}

fn blocks((w, h): (u64, u64)) -> u64 {
    let block = u64::from(BLOCK);
    w.div_ceil(block) * h.div_ceil(block)
}

fn even_floor(v: u64) -> u64 {
    (v & !1).max(2)
}

/// 2·round(v / 2), half away from zero, capped at `native` (even-floored).
fn even_round(v: f64, native: u64) -> u64 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // non-negative, below the display size
    let half = (v / 2.0).round().max(1.0) as u64;
    (half.min(native / 2) * 2).max(2)
}

fn to32(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX - 1)
}

/// The transform from display pixels to picture pixels for one picture kind
/// and one display geometry (`epoch` changes when the display does).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Letterbox {
    /// The captured display, in its physical pixels.
    pub display: Size,
    /// The encoded picture, fitted to the display ([`picture_size`]).
    pub picture: Size,
    /// Where the display lands in the picture: all of it.
    pub content: Rect,
    pub epoch: Epoch,
}

impl Letterbox {
    /// The transform for `kind`'s picture of `display` at `dpi_scale`: the
    /// picture size is fitted to the display, so there are no bars.
    #[must_use]
    pub fn new(display: Size, kind: FrameKind, dpi_scale: f64, epoch: Epoch) -> Self {
        let picture = picture_size(display, kind, dpi_scale);
        Self { display, picture, content: Rect { left: 0, top: 0, right: picture.width, bottom: picture.height }, epoch }
    }

    /// Picture pixels per display pixel, horizontally.
    #[must_use]
    pub fn scale_x(&self) -> f64 {
        f64::from(self.content.width()) / f64::from(self.display.width.max(1))
    }

    /// Picture pixels per display pixel, vertically.
    #[must_use]
    pub fn scale_y(&self) -> f64 {
        f64::from(self.content.height()) / f64::from(self.display.height.max(1))
    }

    /// Left bar width in picture pixels (always 0: the picture is fitted).
    #[must_use]
    pub fn offset_x(&self) -> u32 {
        self.content.left
    }

    /// Top bar height in picture pixels (always 0: the picture is fitted).
    #[must_use]
    pub fn offset_y(&self) -> u32 {
        self.content.top
    }

    /// A display point (continuous display pixels) in picture pixels.
    #[must_use]
    pub fn to_picture(&self, x: f64, y: f64) -> (f64, f64) {
        (f64::from(self.content.left) + x * self.scale_x(), f64::from(self.content.top) + y * self.scale_y())
    }

    /// A picture point back on the display, or `None` if it is outside the picture.
    #[must_use]
    pub fn to_display(&self, px: f64, py: f64) -> Option<(f64, f64)> {
        let c = self.content;
        let inside = px >= f64::from(c.left) && px < f64::from(c.right) && py >= f64::from(c.top) && py < f64::from(c.bottom);
        inside.then(|| ((px - f64::from(c.left)) / self.scale_x(), (py - f64::from(c.top)) / self.scale_y()))
    }

    /// The display pixel under picture pixel `(px, py)` (its centre mapped
    /// back and floored), or `None` if that pixel is outside the picture.
    #[must_use]
    pub fn display_pixel(&self, px: u32, py: u32) -> Option<(u32, u32)> {
        let (x, y) = self.to_display(f64::from(px) + PIXEL_CENTRE, f64::from(py) + PIXEL_CENTRE)?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // non-negative, below the display size
        let clamp = |v: f64, max: u32| (v.floor() as u32).min(max.saturating_sub(1));
        Some((clamp(x, self.display.width), clamp(y, self.display.height)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMON: [(u32, u32, f64); 12] = [
        (1920, 1080, 1.0),
        (2560, 1440, 1.0),
        (3840, 2160, 1.0),
        (3840, 2160, 1.5),
        (1366, 768, 1.0),
        (1280, 1024, 1.0),
        (1080, 1920, 1.0),
        (3456, 2234, 2.0),
        (1728, 1117, 1.0),
        (3440, 1440, 1.0),
        (2560, 1600, 1.25),
        (800, 600, 1.0),
    ];

    #[test]
    fn context_sizes_match_the_reference() {
        let cases = [
            // The five the recordings analysis gives.
            ((1728, 1117, 1.0), (1024, 660)),
            ((3456, 2234, 2.0), (1024, 660)),
            ((1920, 1080, 1.0), (1024, 576)),
            ((2560, 1440, 1.0), (1056, 594)),
            ((3840, 2160, 1.0), (1152, 648)),
            ((1280, 1024, 1.0), (960, 768)),
            // More displays, as the Mac app sizes them.
            ((3024, 1964, 2.0), (1024, 664)),
            ((2880, 1800, 2.0), (1024, 640)),
            ((4480, 2520, 2.0), (1024, 576)),
            ((5120, 2880, 2.0), (1056, 594)),
            ((2560, 1600, 1.0), (1056, 660)),
            ((3440, 1440, 1.0), (1344, 562)),
            ((1024, 768, 1.0), (1024, 768)),
            ((800, 600, 1.0), (800, 600)),
            // Windows: high-DPI displays stay at the base; portrait is the transpose.
            ((2560, 1440, 1.5), (1024, 576)),
            // 4K at 150 % is 2560×1440 points: the floor raises it, as on a 5K iMac.
            ((3840, 2160, 1.5), (1056, 594)),
            ((1366, 768, 1.0), (1024, 574)),
            ((1080, 1920, 1.0), (576, 1024)),
        ];
        for ((w, h, scale), expected) in cases {
            assert_eq!(fit_size(w, h, scale), expected, "{w}x{h} @{scale}");
            assert_eq!(picture_size(Size::new(w, h), FrameKind::Context, scale), Size::new(expected.0, expected.1));
        }
    }

    #[test]
    fn inspect_stills_reproduce_the_mac_and_grow_on_large_displays() {
        // The recorded Mac's stills (unconfirmed bound; G3 `image-inspection` decides).
        assert_eq!(inspect_size(3456, 2234, 2.0), (1376, 890));
        assert_eq!(inspect_size(1920, 1080, 1.0), (1504, 846));
        // 4K at 1×: the floor wants 2995×1685; 2,048 blocks hold 1920×1080 (level 4.0).
        assert_eq!(inspect_size(3840, 2160, 1.0), (1920, 1080));
        assert_eq!(crate::nal::level_for(Size::new(1920, 1080), crate::CONTEXT_FPS), 40);
        assert_eq!(inspect_size(800, 600, 1.0), (800, 600));
        assert_eq!(picture_size(Size::new(3456, 2234), FrameKind::Inspect, 2.0), Size::new(1376, 890));
    }

    /// The six displays the owner's G3 inspect run covers (Task 38): which ones put a still
    /// above level 3.2 now, and that the Open question 14 fallback keeps every one at 3.2 or below.
    #[test]
    fn the_g3_displays_and_the_level_32_fallback() {
        let level = |(w, h): (u32, u32)| crate::nal::level_for(Size::new(w, h), crate::CONTEXT_FPS);
        let cases = [
            // (display, scale): still now, still with the fallback.
            ((1920, 1080, 1.0), (1504, 846), (1504, 846)),
            ((1920, 1080, 1.5), (1024, 576), (1024, 576)),
            ((1920, 1080, 2.0), (1024, 576), (1024, 576)),
            ((3840, 2160, 1.0), (1920, 1080), (1504, 846)),
            ((3840, 2160, 1.5), (1920, 1080), (1504, 846)),
            ((3840, 2160, 2.0), (1504, 846), (1504, 846)),
        ];
        for ((w, h, scale), now, fallback) in cases {
            assert_eq!(inspect_size(w, h, scale), now, "{w}x{h} @{scale}");
            assert_eq!(fit(w, h, scale, INSPECT_BUDGET_LEVEL_32), fallback, "{w}x{h} @{scale}: fallback");
        }
        assert_eq!(level((1504, 846)), 32);
        assert_eq!(level((1024, 576)), 31);
        assert_eq!(level((1920, 1080)), 40);
        assert_eq!(fit(3456, 2234, 2.0, INSPECT_BUDGET_LEVEL_32), (1376, 890), "the Mac's still is kept");
        for (w, h, expected) in [(5120, 320, (3232, 202)), (320, 5120, (202, 3232))] {
            let still = fit(w, h, 1.0, INSPECT_BUDGET_LEVEL_32);
            assert_eq!(still, expected, "the per-side cap preserves the 16:1 aspect ratio");
            assert_eq!(level(still), 32);
        }
        let odd = [(5120, 1440, 1.0), (7680, 4320, 1.0), (5120, 2880, 1.0), (3440, 1440, 1.0), (2560, 1600, 1.0)];
        for (w, h, scale) in COMMON.into_iter().chain(odd) {
            let still = fit(w, h, scale, INSPECT_BUDGET_LEVEL_32);
            assert!(level(still) <= 32, "{w}x{h} @{scale} -> {still:?}: level {}", level(still));
        }
        assert_eq!(INSPECT_BUDGET_LEVEL_32.blocks * BLOCK * BLOCK, 5_120 * 16 * 16, "level 3.2's MaxFS, in 32x32 blocks");
        assert!((INSPECT_BUDGET_LEVEL_32.floor - INSPECT_BUDGET.floor).abs() < f64::EPSILON, "only the budget changes");
    }

    #[test]
    fn sizes_are_even_shaped_like_the_display_and_inside_the_caps() {
        let odd = [(1, 1, 1.0), (7, 3, 1.0), (3000, 2, 1.0), (2, 3000, 1.0), (1023, 767, 1.0), (5120, 1440, 1.0), (7680, 4320, 1.0)];
        for (dw, dh, scale) in COMMON.into_iter().chain(odd) {
            for (budget, (w, h)) in [(CONTEXT_BUDGET, fit_size(dw, dh, scale)), (INSPECT_BUDGET, inspect_size(dw, dh, scale))] {
                assert_eq!((w % 2, h % 2), (0, 0), "{dw}x{dh} -> {w}x{h}");
                assert!(w >= 2 && h >= 2);
                assert!(w <= dw.max(2) && h <= dh.max(2), "{dw}x{dh} -> {w}x{h}: never upscaled");
                let (bw, bh) = (w.div_ceil(BLOCK), h.div_ceil(BLOCK));
                assert!(bw <= MAX_SIDE_BLOCKS && bh <= MAX_SIDE_BLOCKS && bw * bh <= MAX_BLOCKS);
                if dw.max(dh) > EDGE {
                    assert!(bw * bh <= budget.blocks.max(1024), "{dw}x{dh} -> {w}x{h}: {} blocks", bw * bh);
                }
                if dw >= 64 && dh >= 64 {
                    // Within 1 % of the display's shape.
                    let shape = (f64::from(w) / f64::from(h)) / (f64::from(dw) / f64::from(dh));
                    assert!((shape - 1.0).abs() < 0.01, "{dw}x{dh} -> {w}x{h}");
                }
            }
        }
        assert_eq!(fit_size(0, 0, 1.0), (2, 2));
        assert_eq!(fit_size(1920, 1080, 0.0), (1024, 576), "a bad scale counts as 1");
        assert_eq!(fit_size(1920, 1080, f64::NAN), (1024, 576));
    }

    #[test]
    fn the_grid_solver_fills_the_block_budget() {
        assert_eq!(grid((1280, 1024), 768, MAX_SIDE_BLOCKS), (960, 768));
        assert_eq!(grid((2560, 1440), 627, MAX_SIDE_BLOCKS), (1056, 594));
        assert_eq!(grid((3456, 2234), 1204, MAX_SIDE_BLOCKS), (1376, 890));
        assert_eq!(blocks((1024, 660)), 32 * 21);
        assert_eq!(even_round(1049.6, 2560), 1050);
        assert_eq!(even_round(5000.0, 1001), 1000, "capped at the display");
    }

    #[test]
    fn the_transform_has_no_bars_and_inverts_to_the_pixel() {
        for (dw, dh, scale) in COMMON {
            for kind in [FrameKind::Context, FrameKind::Inspect] {
                let display = Size::new(dw, dh);
                let t = Letterbox::new(display, kind, scale, Epoch(3));
                let picture = t.picture;
                assert_eq!(picture, picture_size(display, kind, scale));
                assert_eq!((t.offset_x(), t.offset_y()), (0, 0));
                assert_eq!(t.content, Rect { left: 0, top: 0, right: picture.width, bottom: picture.height });
                // Uniform: one scale for both axes would move the short side's far edge by under 2 picture pixels.
                let drift = (t.scale_x() - t.scale_y()).abs() * f64::from(dw.min(dh));
                assert!(drift < 2.0, "{display:?} -> {picture:?}: {drift}");
                // Corners land on the picture's edges.
                assert_eq!(t.to_picture(0.0, 0.0), (0.0, 0.0));
                let (r, b) = t.to_picture(f64::from(dw), f64::from(dh));
                assert!((r - f64::from(picture.width)).abs() < 1e-9 && (b - f64::from(picture.height)).abs() < 1e-9);
                assert_eq!(t.to_display(0.0, 0.0), Some((0.0, 0.0)), "{display:?}: no bar at the top left");
                let (x, y) = t.display_pixel(0, 0).unwrap();
                assert!(f64::from(x) <= 1.0 / t.scale_x() && f64::from(y) <= 1.0 / t.scale_y(), "{display:?}: ({x}, {y})");
                let (x, y) = t.display_pixel(picture.width - 1, picture.height - 1).unwrap();
                assert!(x + 3 >= dw && y + 3 >= dh, "{display:?}: the bottom right is the display's ({x}, {y})");
                assert_eq!(t.display_pixel(picture.width, 0), None, "outside the picture");
                assert_eq!(t.display_pixel(0, picture.height), None, "outside the picture");
                // Every picture pixel maps back to a display pixel whose centre maps into it.
                for (px, py) in [(0, 0), (picture.width - 1, picture.height - 1), (picture.width / 2, picture.height / 2)] {
                    let (dx, dy) = t.display_pixel(px, py).unwrap();
                    let (qx, qy) = t.to_picture(f64::from(dx) + 0.5, f64::from(dy) + 0.5);
                    assert!((qx - f64::from(px) - 0.5).abs() <= t.scale_x().max(1.0), "{display:?} {px} -> {dx} -> {qx}");
                    assert!((qy - f64::from(py) - 0.5).abs() <= t.scale_y().max(1.0), "{display:?} {py} -> {dy} -> {qy}");
                }
            }
        }
        let t = Letterbox::new(Size::new(1920, 1080), FrameKind::Context, 1.0, Epoch(1));
        assert_eq!(t.picture, Size::new(1024, 576));
        assert!((t.scale_x() - t.scale_y()).abs() < 1e-12);
        assert_eq!(t.to_display(512.0, 288.0), Some((960.0, 540.0)));
        assert_eq!(t.display_pixel(1023, 575), Some((1919, 1079)));
        assert_eq!(t.epoch, Epoch(1));
    }
}
