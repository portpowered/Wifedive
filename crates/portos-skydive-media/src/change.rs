//! Bounded source evidence. Only a tile mask and an exact fixture transition leave capture.
//!
//! Our own avatar window (the droid) animates all through a call. Its tiles are left out of the
//! comparison ([`Avatar::tiles`], [`Detector::observe_masked`]) so its redraws are never taken for
//! the screen changing; its pixels are still captured and sent like any others.
use std::sync::{Mutex, PoisonError};

use crate::MonitorRect;

pub const WIDTH: usize = 64;
pub const HEIGHT: usize = 32;
// One bit per tile. Thresholds are documented in the CLI response latency guide.
const GRID: usize = 8;
const TILE_WIDTH: usize = WIDTH / GRID;
const TILE_HEIGHT: usize = HEIGHT / GRID;
const LUMA_DELTA: u8 = 24;
const PATCH_SAMPLES: u8 = 4;
pub type Luma = [[u8; WIDTH]; HEIGHT];

#[allow(clippy::struct_excessive_bools)] // independent facts of one reading, not a mode
#[derive(Clone, Copy, Debug, Default)]
pub struct Change {
    pub source_ns: u64,
    pub epoch: u32,
    pub fresh: bool,
    pub baseline: bool,
    /// Changed tiles, the avatar's left out.
    pub tiles: u64,
    pub marker: bool,
    pub dropped: u64,
    /// Tiles left out of the comparison because the avatar's window covers them.
    pub masked: u8,
    /// Something changed under the avatar's window and nothing else changed at all (not one
    /// sample outside its tiles moved by a single luma level): the avatar redrew, the screen
    /// did not change.
    pub avatar_only: bool,
}

/// A window's visible rectangle on the virtual desktop, in the pixels of [`MonitorRect`]
/// (physical, in a per-monitor DPI aware process such as the worker); `right` and `bottom` are
/// exclusive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// The most windows of the avatar left out of change detection.
pub const AVATAR_WINDOWS: usize = 4;

/// Where our own avatar's visible windows are: none when unknown, hidden or minimized.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Avatar {
    rects: [Option<WindowRect>; AVATAR_WINDOWS],
}

impl Avatar {
    /// The first [`AVATAR_WINDOWS`] of `rects` that are not empty.
    pub fn new(rects: impl IntoIterator<Item = WindowRect>) -> Self {
        let mut avatar = Self::default();
        let visible = rects.into_iter().filter(|r| r.right > r.left && r.bottom > r.top);
        for (slot, rect) in avatar.rects.iter_mut().zip(visible) {
            *slot = Some(rect);
        }
        avatar
    }

    /// The tiles of `monitor`'s 8×8 grid the windows cover, any part of a tile counting as all of
    /// it. Each window is widened by one luma sample on every side first: the GPU reduction may
    /// blend a pixel just outside a tile into its edge samples.
    #[must_use]
    pub fn tiles(&self, monitor: MonitorRect) -> u64 {
        self.rects.iter().flatten().fold(0, |mask, &rect| mask | tiles_covering(rect, monitor))
    }
}

/// The tiles of `monitor`'s grid that `rect` (widened by one luma sample) covers; none when it is
/// off the monitor.
#[must_use]
pub fn tiles_covering(rect: WindowRect, monitor: MonitorRect) -> u64 {
    let (w, h) = (i64::from(monitor.width), i64::from(monitor.height));
    let (Ok(samples_x), Ok(samples_y), Ok(grid)) = (i64::try_from(WIDTH), i64::try_from(HEIGHT), i64::try_from(GRID)) else { return 0 };
    if w == 0 || h == 0 || rect.right <= rect.left || rect.bottom <= rect.top {
        return 0;
    }
    // One luma sample, in pixels, rounded up.
    let (pad_x, pad_y) = ((w + samples_x - 1) / samples_x, (h + samples_y - 1) / samples_y);
    let left = (i64::from(rect.left) - i64::from(monitor.left) - pad_x).clamp(0, w);
    let right = (i64::from(rect.right) - i64::from(monitor.left) + pad_x).clamp(0, w);
    let top = (i64::from(rect.top) - i64::from(monitor.top) - pad_y).clamp(0, h);
    let bottom = (i64::from(rect.bottom) - i64::from(monitor.top) + pad_y).clamp(0, h);
    if left >= right || top >= bottom {
        return 0;
    }
    // Floor of the first tile, ceiling of the last (exclusive).
    let (c0, c1) = (left * grid / w, (right * grid + w - 1) / w);
    let (r0, r1) = (top * grid / h, (bottom * grid + h - 1) / h);
    let row = (1u64 << (c1 - c0)) - 1;
    (r0..r1).fold(0, |mask, r| mask | row << (c0 + r * grid))
}

/// The avatar's windows as the edge last saw them, for the capture thread. The edge looks a few
/// times a second ([`AvatarCell::set`]); the capture thread reads a copy once a step.
#[derive(Debug, Default)]
pub struct AvatarCell(Mutex<Avatar>);

impl AvatarCell {
    pub fn set(&self, avatar: Avatar) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = avatar;
    }

    #[must_use]
    pub fn get(&self) -> Avatar {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Default)]
pub struct Detector {
    previous: Option<(u64, u32, Luma, bool)>,
}

impl Detector {
    /// Compare the 8×8 regions of the GPU reduction. Require a substantial patch
    /// (four of 32 samples differing by at least 24 limited-range luma levels).
    pub fn observe(&mut self, source_ns: u64, epoch: u32, image: Luma, armed: bool, toggled: bool) -> Change {
        self.observe_masked(source_ns, epoch, image, armed, toggled, 0)
    }

    /// [`Self::observe`], the tiles in `exclude` (the avatar's) left out of the mask.
    pub fn observe_masked(&mut self, source_ns: u64, epoch: u32, image: Luma, armed: bool, toggled: bool, exclude: u64) -> Change {
        let mut result = Change { source_ns, epoch, fresh: true, ..Change::default() };
        if let Some((last, old, ref before, was_armed)) = self.previous {
            if old > epoch || (old == epoch && last >= source_ns) {
                result.fresh = false;
                return result;
            }
            if old == epoch {
                result.baseline = true;
                result.marker = was_armed && toggled;
                result.masked = u8::try_from(exclude.count_ones()).unwrap_or(u8::MAX);
                // While the control is armed only its exact transition
                // qualifies, even if the browser scrolls in several steps.
                if was_armed || armed {
                    self.previous = Some((source_ns, epoch, image, armed));
                    return result;
                }
                let mut counts = [0_u8; GRID * GRID];
                // Tiles with any sample that moved at all.
                let mut touched = 0_u64;
                for (y, (a, b)) in image.iter().zip(before).enumerate() {
                    for (x, (v, w)) in a.iter().zip(b).enumerate() {
                        let delta = v.abs_diff(*w);
                        if delta == 0 {
                            continue;
                        }
                        let tile = y / TILE_HEIGHT * GRID + x / TILE_WIDTH;
                        touched |= 1 << tile;
                        if delta >= LUMA_DELTA {
                            counts[tile] += 1;
                        }
                    }
                }
                for (i, count) in counts.into_iter().enumerate() {
                    if count >= PATCH_SAMPLES {
                        result.tiles |= 1 << i;
                    }
                }
                result.tiles &= !exclude;
                result.avatar_only = touched & exclude != 0 && touched & !exclude == 0;
            }
        }
        self.previous = Some((source_ns, epoch, image, armed));
        result
    }
}

#[cfg(test)]
mod tests;
