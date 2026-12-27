//! The grid race (`wifedive run --race`): a stand-in for the click trials' Grid race, drawn in-process
//! so a whole round trip is measured without a screen. A 16×16 board; the blue target jumps to a
//! new cell after each hit, so the next click cannot be guessed ahead. Each reaction is timed from
//! the picture showing the target being handed to the call to the click landing on it.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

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

/// The timing test (`--hold-test`): what is held back after a hit, drawn at random hit by hit, to
/// see whether when the new picture reaches the server decides how many steps it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// The new picture and the results go as soon as they can: the race as it always is.
    Nothing,
    /// The board keeps showing the old target for this long.
    Picture(Duration),
    /// The new picture goes as the pointer lands on the target; the move's result, and so the
    /// click and its result, wait this long. Landing on the target is the hit, clicked or not.
    Result(Duration),
}

impl Hold {
    /// The arms of the test, each as often as the others.
    pub const ARMS: [Hold; 5] = [
        Hold::Nothing,
        Hold::Picture(Duration::from_millis(20)),
        Hold::Picture(Duration::from_millis(40)),
        Hold::Picture(Duration::from_millis(80)),
        Hold::Result(Duration::from_millis(40)),
    ];

    /// Holds the picture for `ms` milliseconds; 0 holds nothing.
    #[must_use]
    pub const fn picture_ms(ms: u64) -> Hold {
        if ms == 0 { Hold::Nothing } else { Hold::Picture(Duration::from_millis(ms)) }
    }

    /// Its name in the report, and how long it holds.
    #[must_use]
    pub const fn named(self) -> (&'static str, Duration) {
        match self {
            Hold::Nothing => ("nothing", Duration::ZERO),
            Hold::Picture(d) => ("picture", d),
            Hold::Result(d) => ("result", d),
        }
    }
}

/// One hit of the timing test. Times are milliseconds since the Unix epoch on this computer's clock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeldHit {
    pub hold: Hold,
    /// The input sequence number the picture of its new target carries.
    pub seen: u64,
    /// When the pointer landed on the target, and when the hit was taken.
    pub pointer_at: f64,
    pub hit_at: f64,
    /// When the picture of the new target was handed to the call, and when it was encoded to be sent.
    pub shown_at: Option<f64>,
    pub sent_at: Option<f64>,
    /// When the click was done, so its result could go.
    pub done_at: Option<f64>,
}

/// The timing test's state: the arms still to come in this round, and the hits so far.
#[derive(Debug, Clone)]
struct HoldTest {
    rng: u64,
    arms: Vec<Hold>,
    round: Vec<Hold>,
    hits: Vec<HeldHit>,
}

impl HoldTest {
    /// The next hit's arm. Each round has every arm once, in random order.
    fn arm(&mut self) -> Hold {
        if self.round.is_empty() {
            self.round.clone_from(&self.arms);
        }
        let at = usize::try_from(xorshift(&mut self.rng) % self.round.len() as u64).unwrap_or(0);
        self.round.swap_remove(at)
    }
}

/// xorshift64: reproducible, no dependency.
const fn xorshift(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// Now, in milliseconds since the Unix epoch: only for the report, to set beside the server's
/// stamps. Nothing waits on it.
#[must_use]
pub fn wall_ms() -> f64 {
    skydive::sessions::wall_now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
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
    /// The target the board shows and the `seen` its picture carries: behind `target` and `seen`
    /// while a picture is held.
    drawn: ((u32, u32), u64),
    test: Option<HoldTest>,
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
            drawn: ((0, 0), 0),
            test: None,
        };
        race.target = race.next_cell();
        race.reveal();
        race
    }

    /// Runs the timing test in this race over `arms` (at least one): `seed` fixes their order.
    pub fn hold_test(&mut self, seed: u64, arms: &[Hold]) {
        // Spread the seed's bits, so runs numbered 1, 2, 3 do not start alike.
        let rng = seed.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        self.test = Some(HoldTest { rng, arms: arms.to_vec(), round: Vec::new(), hits: Vec::new() });
    }

    /// The timing test's hits; none in a race without it.
    #[must_use]
    pub fn held_hits(&self) -> &[HeldHit] {
        self.test.as_ref().map_or(&[], |t| &t.hits)
    }

    /// The board shows the current target from now on.
    const fn reveal(&mut self) {
        self.drawn = (self.target, self.seen);
    }

    /// The picture up to input `seen` was encoded to be sent at `at`.
    pub fn picture_sent(&mut self, seen: u64, at: f64) {
        if let Some(t) = &mut self.test {
            for h in t.hits.iter_mut().rev().take_while(|h| h.sent_at.is_none()).filter(|h| h.seen <= seen) {
                h.sent_at = Some(at);
            }
        }
    }

    /// The next target cell: never the current one.
    fn next_cell(&mut self) -> (u32, u32) {
        loop {
            let cell = u32::try_from(xorshift(&mut self.rng) % u64::from(BOARD * BOARD)).unwrap_or(0);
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
            if self.drawn.0 == self.target {
                self.reveal(); // the next picture is after this click; a held one stays held
            }
            return false;
        }
        self.hits += 1;
        self.reactions.push(Reaction { shown_at: self.shown - self.began, took: now.saturating_duration_since(self.shown) });
        self.target = self.next_cell();
        if self.test.is_none() {
            self.reveal();
        }
        true
    }

    /// A picture of the race was handed over at `at`: the first to show a new target starts its
    /// reaction.
    pub fn shown(&mut self, at: Instant) {
        let (target, seen) = self.drawn;
        if self.seen_target != Some(target) {
            self.seen_target = Some(target);
            self.shown = at;
            if let Some(h) = self.test.as_mut().and_then(|t| t.hits.iter_mut().rev().find(|h| h.seen <= seen)) {
                h.shown_at.get_or_insert_with(wall_ms);
            }
        }
    }

    /// The picture, RGBA at the race's size, into `out`. Rows of a cell are alike but for its top
    /// edge, so each is worked out once and copied: a hit's picture must not wait for its drawing.
    pub fn draw(&self, out: &mut Vec<u8>) {
        let Size { width, height } = self.size;
        let stride = width as usize * 4;
        let rgba = |[r, g, b]: [u8; 3]| [r, g, b, 255];
        out.clear();
        out.reserve(stride * height as usize);
        let mut above = None;
        for y in 0..height {
            let row = self.cell_at(0, y).1;
            if above != Some(row) {
                out.extend(rgba(LINE).iter().copied().cycle().take(stride));
            } else if y >= 2 && self.cell_at(0, y - 2).1 == row {
                out.extend_from_within(out.len() - stride..);
            } else {
                // The first row under a cell's top edge.
                let mut left = None;
                for x in 0..width {
                    let column = self.cell_at(x, y).0;
                    let edge = left != Some(column);
                    out.extend_from_slice(&rgba(if edge {
                        LINE
                    } else if (column, row) == self.drawn.0 {
                        TARGET
                    } else {
                        PAPER
                    }));
                    left = Some(column);
                }
            }
            above = Some(row);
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
    frames.push_seen(Frame::Rgba { width, height, stride: width as usize * 4, pixels }, at, r.drawn.1);
    r.shown(at);
}

/// The race's input: a left click at the pointer. A hit draws the next target at once, unless the
/// timing test holds it.
pub struct RaceInput {
    race: Shared,
    frames: Frames,
    at: (u32, u32),
    pixels: Vec<u8>,
    /// The timing test: when the pointer last moved, the arm drawn for the hit it may make, and
    /// whether that hit was already taken as the pointer landed ([`Hold::Result`]).
    moved_at: f64,
    arm: Option<Hold>,
    taken: bool,
}

impl RaceInput {
    #[must_use]
    pub fn new(race: Shared, frames: Frames) -> RaceInput {
        RaceInput { race, frames, at: (0, 0), pixels: Vec::new(), moved_at: 0.0, arm: None, taken: false }
    }

    /// Takes a click at the pointer; on a hit the new target's picture goes now, or when its arm says.
    fn hit(&mut self, hold: Option<Hold>) -> bool {
        let mut r = self.race.lock().unwrap_or_else(PoisonError::into_inner);
        if !r.click(self.at.0, self.at.1, Instant::now()) {
            return false;
        }
        let seen = r.seen;
        if let (Some(hold), Some(t)) = (hold, &mut r.test) {
            let (pointer_at, hit_at) = (self.moved_at, wall_ms());
            t.hits.push(HeldHit { hold, seen, pointer_at, hit_at, shown_at: None, sent_at: None, done_at: None });
        }
        if let Some(Hold::Picture(wait)) = hold {
            drop(r);
            let (race, frames) = (Arc::clone(&self.race), self.frames.clone());
            // Its own thread: the click's result must not wait for the picture. It ends by itself
            // within the hold.
            std::thread::spawn(move || {
                std::thread::sleep(wait); // the hold under test
                race.lock().unwrap_or_else(PoisonError::into_inner).reveal();
                present(&race, &frames, &mut Vec::new());
            });
        } else {
            r.reveal();
            drop(r);
            present(&self.race, &self.frames, &mut self.pixels);
        }
        true
    }
}

impl InputSink for RaceInput {
    fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError> {
        self.at = (x, y);
        self.taken = false;
        let on_target = {
            let mut r = self.race.lock().unwrap_or_else(PoisonError::into_inner);
            let on_target = r.cell_at(x, y) == r.target;
            if on_target && self.arm.is_none() {
                self.arm = r.test.as_mut().map(HoldTest::arm);
            }
            on_target
        };
        self.moved_at = wall_ms();
        if on_target && let Some(hold @ Hold::Result(wait)) = self.arm {
            self.arm = None;
            self.taken = self.hit(Some(hold));
            std::thread::sleep(wait); // the hold under test: the engine's input thread waits, so the results do
        }
        Ok(())
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), InputError> {
        if button != Button::Left {
            return Ok(());
        }
        if down {
            if !std::mem::take(&mut self.taken) {
                // A click with no move before it (the pointer was already there) is not held. A miss
                // keeps the arm for the next hit.
                if self.hit(self.arm) {
                    self.arm = None;
                }
            }
        } else if let Some(h) = self.race.lock().unwrap_or_else(PoisonError::into_inner).test.as_mut().and_then(|t| t.hits.last_mut()) {
            h.done_at.get_or_insert_with(wall_ms);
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

    /// A race with the timing test, its input, and the pictures' handle.
    fn tested(seed: u64) -> (Shared, RaceInput, Frames) {
        let mut race = Race::new(SIZE, 7);
        race.hold_test(seed, &Hold::ARMS);
        let shared: Shared = Arc::new(Mutex::new(race));
        let (_surface, frames) = skydive::surface(SIZE);
        (Arc::clone(&shared), RaceInput::new(shared, frames.clone()), frames)
    }

    fn arms(seed: u64, n: usize) -> Vec<Hold> {
        let (shared, ..) = tested(seed);
        let mut r = shared.lock().unwrap();
        let t = r.test.as_mut().unwrap();
        (0..n).map(|_| t.arm()).collect()
    }

    #[test]
    fn every_round_of_the_timing_test_has_every_arm_once() {
        let order = arms(1, 50);
        for round in order.chunks(Hold::ARMS.len()) {
            assert!(Hold::ARMS.iter().all(|a| round.contains(a)), "{round:?}");
        }
        assert_eq!(order, arms(1, 50), "a seed fixes the order");
        assert_ne!(order, arms(2, 50));
    }

    #[test]
    fn a_held_picture_shows_late_and_a_held_result_shows_first() {
        let (shared, mut input, frames) = tested(3);
        for _ in 0..Hold::ARMS.len() * 2 {
            let (target, before) = {
                let r = shared.lock().unwrap();
                (r.target, r.held_hits().len())
            };
            let (x, y) = centre(target);
            input.pointer(x, y).unwrap();
            input.button(Button::Left, true).unwrap();
            input.button(Button::Left, false).unwrap();
            // Every arm is one hit, whoever took it.
            let (hits, seen) = {
                let r = shared.lock().unwrap();
                assert_eq!((r.held_hits().len(), r.misses), (before + 1, 0));
                (r.hits, r.seen)
            };
            assert_eq!(hits, before as u64 + 1);
            let deadline = Instant::now() + Duration::from_secs(10);
            while frames.latest_seen() < seen {
                assert!(Instant::now() < deadline, "the new target was never shown");
                std::thread::sleep(Duration::from_millis(1)); // a poll interval inside a deadline loop
            }
        }
        let r = shared.lock().unwrap();
        for h in r.held_hits() {
            let (shown, done) = (h.shown_at.unwrap(), h.done_at.unwrap());
            #[allow(clippy::cast_precision_loss)] // under a second
            let hold = h.hold.named().1.as_millis() as f64;
            match h.hold {
                Hold::Nothing => assert!(h.hit_at <= shown && shown <= done, "{h:?}"),
                Hold::Picture(_) => assert!(shown - h.hit_at >= hold - 2.0, "{h:?}"),
                Hold::Result(_) => assert!(done - shown >= hold - 2.0, "the picture goes first: {h:?}"),
            }
        }
    }

    #[test]
    fn a_miss_keeps_the_arm_for_the_next_hit() {
        let (shared, mut input, _) = tested(5);
        for n in 1..=Hold::ARMS.len() {
            let target = shared.lock().unwrap().target;
            let (x, y) = centre(target);
            input.pointer(x, y).unwrap();
            // A held result is a hit already; with any other arm, click beside the target first.
            if shared.lock().unwrap().held_hits().len() < n {
                let (off_x, off_y) = centre(((target.0 + 1) % BOARD, target.1));
                input.pointer(off_x, off_y).unwrap();
                input.button(Button::Left, true).unwrap();
                input.pointer(x, y).unwrap();
                input.button(Button::Left, true).unwrap();
            }
        }
        let r = shared.lock().unwrap();
        assert!(r.misses > 0);
        let used: Vec<Hold> = r.held_hits().iter().map(|h| h.hold).collect();
        assert_eq!(used.len(), Hold::ARMS.len());
        assert!(Hold::ARMS.iter().all(|a| used.contains(a)), "{used:?}");
    }

    #[test]
    fn a_held_picture_still_shows_the_old_target_as_no_news() {
        let (shared, _, frames) = tested(1);
        let mut r = shared.lock().unwrap();
        let old = r.target;
        let (x, y) = centre(old);
        assert!(r.click(x, y, Instant::now()));
        assert_eq!((r.drawn, r.seen), ((old, 0), 1), "until it is revealed");
        assert!(!r.click(x, y, Instant::now()), "the old target is a miss");
        assert_eq!(r.drawn, (old, 0));
        drop(r);
        present(&shared, &frames, &mut Vec::new());
        assert_eq!(frames.latest_seen(), 0);
        shared.lock().unwrap().reveal();
        present(&shared, &frames, &mut Vec::new());
        assert_eq!(frames.latest_seen(), 2);
    }

    #[test]
    fn the_picture_is_the_same_pixel_by_pixel_at_any_size() {
        for size in [SIZE, Size::new(64, 64), Size::new(100, 74), Size::new(1024, 576)] {
            let race = Race::new(size, 11);
            let mut px = Vec::new();
            race.draw(&mut px);
            assert_eq!(px.len(), size.width as usize * size.height as usize * 4);
            for (i, got) in px.as_chunks::<4>().0.iter().enumerate() {
                let i = u32::try_from(i).unwrap();
                let (x, y) = (i % size.width, i / size.width);
                let (cx, cy) = race.cell_at(x, y);
                let edge = x == 0 || y == 0 || race.cell_at(x - 1, y).0 != cx || race.cell_at(x, y - 1).1 != cy;
                let [r, g, b] = if edge {
                    LINE
                } else if (cx, cy) == race.target {
                    TARGET
                } else {
                    PAPER
                };
                assert_eq!(*got, [r, g, b, 255], "{x},{y} of {size:?}");
            }
        }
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
