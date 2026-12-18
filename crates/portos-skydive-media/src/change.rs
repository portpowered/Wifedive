//! Bounded source evidence. Only a tile mask and an exact fixture transition leave capture.
pub const WIDTH: usize = 64;
pub const HEIGHT: usize = 32;
// One bit per tile. Thresholds are documented in the CLI response latency guide.
const GRID: usize = 8;
const TILE_WIDTH: usize = WIDTH / GRID;
const TILE_HEIGHT: usize = HEIGHT / GRID;
const LUMA_DELTA: u8 = 24;
const PATCH_SAMPLES: u8 = 4;
pub type Luma = [[u8; WIDTH]; HEIGHT];

#[derive(Clone, Copy, Debug, Default)]
pub struct Change {
    pub source_ns: u64,
    pub epoch: u32,
    pub fresh: bool,
    pub baseline: bool,
    pub tiles: u64,
    pub marker: bool,
    pub dropped: u64,
}

#[derive(Default)]
pub struct Detector {
    previous: Option<(u64, u32, Luma, bool)>,
}

impl Detector {
    /// Compare the 8×8 regions of the GPU reduction. Require a substantial patch
    /// (four of 32 samples differing by at least 24 limited-range luma levels).
    pub fn observe(&mut self, source_ns: u64, epoch: u32, image: Luma, armed: bool, toggled: bool) -> Change {
        let mut result = Change { source_ns, epoch, fresh: true, ..Change::default() };
        if let Some((last, old, ref before, was_armed)) = self.previous {
            if old > epoch || (old == epoch && last >= source_ns) {
                result.fresh = false;
                return result;
            }
            if old == epoch {
                result.baseline = true;
                result.marker = was_armed && toggled;
                // While the control is armed only its exact transition
                // qualifies, even if the browser scrolls in several steps.
                if was_armed || armed {
                    self.previous = Some((source_ns, epoch, image, armed));
                    return result;
                }
                let mut counts = [0_u8; GRID * GRID];
                for (y, (a, b)) in image.iter().zip(before).enumerate() {
                    for (x, (v, w)) in a.iter().zip(b).enumerate() {
                        if v.abs_diff(*w) >= LUMA_DELTA {
                            counts[y / TILE_HEIGHT * GRID + x / TILE_WIDTH] += 1;
                        }
                    }
                }
                for (i, count) in counts.into_iter().enumerate() {
                    if count >= PATCH_SAMPLES {
                        result.tiles |= 1 << i;
                    }
                }
            }
        }
        self.previous = Some((source_ns, epoch, image, armed));
        result
    }
}
