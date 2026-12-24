//! The grid race (`wifedive run --race`): a stand-in for the click trials' Grid race, drawn in-process
//! so a whole round trip is measured without a screen. A 16×16 board; the blue target jumps to a
//! new cell after each hit, so the next click cannot be guessed ahead. Each reaction is timed from
//! the picture showing the target being handed to the call to the click landing on it.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use skydive::{Button, Frame, Frames, InputError, InputSink, Key, Size};

/// Cells a side.
pub const BOARD: u32 = 16;
/// The surface by default: square, and small enough that the model gets it unscaled.
pub const SIZE: Size = Size::new(512, 512);
/// The target's colour, and the board's.
const TARGET: [u8; 3] = [40, 90, 230];
const LINE: [u8; 3] = [200, 200, 200];
const PAPER: [u8; 3] = [248, 248, 244];
/// The click trials' own prompt, word for word but for the page's START and STOP.
pub const INSTRUCTIONS: &str = "Click the blue square once each time it appears in a new spot. Work as fast and accurately as \
you can for the full minute. Use only the mouse.";

/// One reaction: when, since the race began, the target was shown, and how long the click took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reaction {
    pub shown_at: Duration,
    pub took: Duration,
}

/// The race's state.
#[derive(Debug, Clone)]
pub struct Race {
    size: Size,
    pub target: (u32, u32),
    /// When the picture showing the current target was handed over, and which target it showed.
    shown: Instant,
    seen_target: Option<(u32, u32)>,
    began: Instant,
    rng: u64,
    pub hits: u64,
    pub misses: u64,
    pub reactions: Vec<Reaction>,
    /// Inputs taken: the sequence number a picture shows the effect of.
    pub seen: u64,
}

impl Race {
    /// A race on a surface of `size`, its target sequence fixed by `seed`.
    #[must_use]
    pub fn new(size: Size, seed: u64) -> Race {
        let now = Instant::now();
        let mut race = Race {
            size,
            target: (0, 0),
            shown: now,
            seen_target: None,
            began: now,
            rng: seed | 1,
            hits: 0,
            misses: 0,
            reactions: Vec::new(),
            seen: 0,
        };
        race.target = race.next_cell();
        race
    }

    /// The next target cell: never the current one.
    fn next_cell(&mut self) -> (u32, u32) {
        loop {
            // xorshift64: reproducible, no dependency.
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 7;
            self.rng ^= self.rng << 17;
            let cell = u32::try_from(self.rng % u64::from(BOARD * BOARD)).unwrap_or(0);
            let next = (cell % BOARD, cell / BOARD);
            if next != self.target {
                return next;
            }
        }
    }

    /// The cell under a surface pixel.
    #[must_use]
    pub fn cell_at(&self, x: u32, y: u32) -> (u32, u32) {
        ((x * BOARD / self.size.width).min(BOARD - 1), (y * BOARD / self.size.height).min(BOARD - 1))
    }

    /// A click at a surface pixel, landing at `now`: a hit moves the target. True on a hit.
    pub fn click(&mut self, x: u32, y: u32, now: Instant) -> bool {
        self.seen += 1;
        if self.cell_at(x, y) != self.target {
            self.misses += 1;
            return false;
        }
        self.hits += 1;
        self.reactions.push(Reaction { shown_at: self.shown - self.began, took: now.saturating_duration_since(self.shown) });
        self.target = self.next_cell();
        true
    }

    /// A picture of the race was handed over at `at`: the first to show a new target starts its
    /// reaction.
    pub fn shown(&mut self, at: Instant) {
        if self.seen_target != Some(self.target) {
            self.seen_target = Some(self.target);
            self.shown = at;
        }
    }

    /// The picture, RGBA at the race's size, into `out`.
    pub fn draw(&self, out: &mut Vec<u8>) {
        let Size { width, height } = self.size;
        out.clear();
        out.resize(width as usize * height as usize * 4, 0);
        for (i, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let i = u32::try_from(i).unwrap_or(0);
            let (x, y) = (i % width, i / width);
            let (cx, cy) = self.cell_at(x, y);
            // Cell edges: where the cell index changes from the pixel before.
            let edge = x == 0 || y == 0 || self.cell_at(x - 1, y).0 != cx || self.cell_at(x, y - 1).1 != cy;
            let rgb = if (cx, cy) == self.target && !edge {
                TARGET
            } else if edge {
                LINE
            } else {
                PAPER
            };
            px.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
    }

    /// The race's size.
    #[must_use]
    pub const fn size(&self) -> Size {
        self.size
    }

    /// The reactions' spread, in milliseconds; `None` before the first hit.
    #[must_use]
    pub fn spread(&self) -> Option<Spread> {
        Spread::of(self.reactions.iter().map(|r| r.took))
    }
}

/// Percentiles of a set of durations, in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spread {
    pub count: usize,
    pub p10: f64,
    pub p50: f64,
    pub p90: f64,
    pub mean: f64,
}

impl Spread {
    /// The spread of `durations`; `None` when there are none. Nearest-rank percentiles.
    pub fn of(durations: impl Iterator<Item = Duration>) -> Option<Spread> {
        let mut ms: Vec<f64> = durations.map(|d| d.as_secs_f64() * 1000.0).collect();
        if ms.is_empty() {
            return None;
        }
        ms.sort_by(f64::total_cmp);
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a few thousand at most
        let rank = |q: f64| ms[((q * ms.len() as f64).ceil() as usize).clamp(1, ms.len()) - 1];
        #[allow(clippy::cast_precision_loss)]
        let mean = ms.iter().sum::<f64>() / ms.len() as f64;
        Some(Spread { count: ms.len(), p10: rank(0.1), p50: rank(0.5), p90: rank(0.9), mean })
    }
}

/// The race as the call, its input and the drawing thread share it.
pub type Shared = Arc<Mutex<Race>>;

/// Draws the race now and hands the picture to the call, marking it shown if it shows a new target.
pub fn present(race: &Shared, frames: &Frames, pixels: &mut Vec<u8>) {
    let mut r = race.lock().unwrap_or_else(PoisonError::into_inner);
    r.draw(pixels);
    let Size { width, height } = r.size;
    let at = Instant::now();
    frames.push_seen(Frame::Rgba { width, height, stride: width as usize * 4, pixels }, at, r.seen);
    r.shown(at);
}

/// The race's input: a left click at the pointer. A hit draws the next target at once.
pub struct RaceInput {
    race: Shared,
    frames: Frames,
    at: (u32, u32),
    pixels: Vec<u8>,
}

impl RaceInput {
    #[must_use]
    pub fn new(race: Shared, frames: Frames) -> RaceInput {
        RaceInput { race, frames, at: (0, 0), pixels: Vec::new() }
    }
}

impl InputSink for RaceInput {
    fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError> {
        self.at = (x, y);
        Ok(())
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), InputError> {
        if button == Button::Left && down {
            let hit = self.race.lock().unwrap_or_else(PoisonError::into_inner).click(self.at.0, self.at.1, Instant::now());
            if hit {
                present(&self.race, &self.frames, &mut self.pixels);
            }
        }
        Ok(())
    }

    fn wheel(&mut self, _: i32, _: i32) -> Result<(), InputError> {
        Ok(())
    }

    fn key(&mut self, _: Key, _: bool) -> Result<(), InputError> {
        Ok(())
    }

    fn text(&mut self, _: &str) -> Result<(), InputError> {
        Ok(())
    }

    fn acknowledged(&self) -> u64 {
        self.race.lock().unwrap_or_else(PoisonError::into_inner).seen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The centre pixel of a cell on a [`SIZE`] board.
    fn centre((cx, cy): (u32, u32)) -> (u32, u32) {
        let cell = SIZE.width / BOARD;
        (cx * cell + cell / 2, cy * cell + cell / 2)
    }

    #[test]
    fn a_hit_moves_the_target_and_times_the_reaction() {
        let mut race = Race::new(SIZE, 7);
        let start = Instant::now();
        race.shown(start);
        let first = race.target;
        let (x, y) = centre(first);
        assert!(race.click(x, y, start + Duration::from_millis(250)));
        assert_ne!(race.target, first, "the target jumps");
        assert_eq!((race.hits, race.misses, race.seen), (1, 0, 1));
        assert_eq!(race.reactions[0].took, Duration::from_millis(250));
    }

    #[test]
    fn a_miss_counts_and_leaves_the_target() {
        let mut race = Race::new(SIZE, 7);
        let target = race.target;
        let wrong = ((target.0 + 1) % BOARD, target.1);
        let (x, y) = centre(wrong);
        assert!(!race.click(x, y, Instant::now()));
        assert_eq!((race.target, race.hits, race.misses), (target, 0, 1));
    }

    #[test]
    fn only_the_first_picture_of_a_target_starts_its_reaction() {
        let mut race = Race::new(SIZE, 7);
        let t0 = Instant::now();
        race.shown(t0);
        race.shown(t0 + Duration::from_millis(33));
        let (x, y) = centre(race.target);
        race.click(x, y, t0 + Duration::from_millis(100));
        assert_eq!(race.reactions[0].took, Duration::from_millis(100), "timed from the first picture");
    }

    #[test]
    fn the_same_seed_gives_the_same_targets_and_never_repeats_one() {
        let walk = |seed| {
            let mut race = Race::new(SIZE, seed);
            (0..50)
                .map(|_| {
                    let t = race.target;
                    let (x, y) = centre(t);
                    race.click(x, y, Instant::now());
                    t
                })
                .collect::<Vec<_>>()
        };
        let a = walk(3);
        assert_eq!(a, walk(3));
        assert!(a.windows(2).all(|w| w[0] != w[1]));
    }

    #[test]
    fn the_picture_shows_the_target_on_a_ruled_board() {
        let race = Race::new(SIZE, 7);
        let mut px = Vec::new();
        race.draw(&mut px);
        let at = |x: u32, y: u32| {
            let i = (y * SIZE.width + x) as usize * 4;
            [px[i], px[i + 1], px[i + 2]]
        };
        let (x, y) = centre(race.target);
        assert_eq!(at(x, y), TARGET);
        assert_eq!(at(0, 5), LINE);
        let other = ((race.target.0 + 2) % BOARD, race.target.1);
        let (ox, oy) = centre(other);
        assert_eq!(at(ox, oy), PAPER);
    }

    #[test]
    fn the_spread_uses_nearest_ranks() {
        let ms = |v: &[u64]| v.iter().map(|&m| Duration::from_millis(m)).collect::<Vec<_>>();
        let s = Spread::of(ms(&[100, 200, 300, 400, 500, 600, 700, 800, 900, 1000]).into_iter()).unwrap();
        assert_eq!((s.count, s.p10, s.p50, s.p90), (10, 100.0, 500.0, 900.0));
        assert!((s.mean - 550.0).abs() < 1e-9);
        assert!(Spread::of(std::iter::empty()).is_none());
    }
}
