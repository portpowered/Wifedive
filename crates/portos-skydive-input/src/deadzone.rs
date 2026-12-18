//! The pointer dead zone: which mouse movement is the user's own input (core spec §5.2).
//!
//! A hand resting on the mouse, or a sensor's jitter, moves the cursor a pixel or two, or not at all
//! (a `WM_MOUSEMOVE` with no change), many times a second. Each of those would bump the input epoch
//! and open a pending `pointer` stretch, so the agent's commands would end `interrupted` while nobody
//! is using the mouse. So pointer motion (movement with no button held) counts as real input only
//! when the cursor is at least the dead zone's radius from an **anchor**:
//!
//! - the anchor is where the cursor was when the pointer last went quiet: the position of the last
//!   mouse event that counted (a motion out of the zone, a button, the wheel), or where the cursor
//!   was when the hooks were installed;
//! - our own injected moves (and any other program's) move the anchor to where they put the cursor,
//!   and are still never real input;
//! - a move with no change is at distance 0, so it never counts.
//!
//! Buttons, the wheel, drags and keys always count, as before. A radius of 0 turns the dead zone off:
//! every motion counts. The radius is set in logical pixels and applied in physical pixels, scaled by
//! the display's DPI (the hook reports physical pixels). Plain Rust, tested on every system; the
//! monitor applies it on the hook thread, before the epoch is bumped, so jitter never reaches the
//! executor's reflex or the Guard.

use portos_skydive_media::BASE_DPI;

/// The dead zone's radius by default, in logical pixels (12 physical pixels at 144 dpi).
pub const DEFAULT_DEADZONE_PX: u32 = 8;

/// A cursor position in physical virtual-desktop pixels (`MSLLHOOKSTRUCT.pt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    #[must_use]
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// The square of the distance to `other`, without overflow.
    fn distance_sq(self, other: Self) -> u128 {
        let dx = u128::from(self.x.abs_diff(other.x));
        let dy = u128::from(self.y.abs_diff(other.y));
        dx * dx + dy * dy
    }
}

/// The dead zone on the hook thread: its radius and the anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeadZone {
    /// The radius in logical pixels; 0: off.
    logical: u32,
    /// The radius in physical pixels, at the last DPI set.
    radius: u32,
    anchor: Option<Point>,
}

impl DeadZone {
    /// A dead zone of `logical` pixels on a display of `dpi`.
    #[must_use]
    pub fn new(logical: u32, dpi: u32) -> Self {
        Self { logical, radius: physical(logical, dpi), anchor: None }
    }

    /// No dead zone: every motion counts.
    #[must_use]
    pub fn off() -> Self {
        Self::new(0, BASE_DPI)
    }

    /// The display's DPI changed (or is now known).
    pub fn set_dpi(&mut self, dpi: u32) {
        self.radius = physical(self.logical, dpi);
    }

    /// The radius in physical pixels.
    #[must_use]
    pub const fn radius(&self) -> u32 {
        self.radius
    }

    #[must_use]
    pub const fn anchor(&self) -> Option<Point> {
        self.anchor
    }

    /// Where the cursor is when the hooks start (`GetCursorPos`).
    pub const fn seed(&mut self, at: Point) {
        self.anchor = Some(at);
    }

    /// An injected mouse event (ours, or another program's) put the cursor at `at`. Never input.
    pub const fn injected(&mut self, at: Point) {
        self.anchor = Some(at);
    }

    /// A real mouse event with the cursor at `at`. `pointer_motion`: movement with no button held,
    /// the only kind the dead zone may ignore. True when it counts as the user's input; a motion
    /// that does not count leaves the anchor where it was.
    pub fn real(&mut self, at: Point, pointer_motion: bool) -> bool {
        if !pointer_motion || self.radius == 0 {
            self.anchor = Some(at);
            return true;
        }
        let Some(anchor) = self.anchor else {
            // Nothing to measure from yet: this is where the cursor rests.
            self.anchor = Some(at);
            return false;
        };
        let r = u128::from(self.radius);
        if anchor.distance_sq(at) < r * r {
            return false;
        }
        self.anchor = Some(at);
        true
    }
}

impl Default for DeadZone {
    fn default() -> Self {
        Self::new(DEFAULT_DEADZONE_PX, BASE_DPI)
    }
}

/// `logical` pixels on a display of `dpi`, rounded to the nearest physical pixel; at least one
/// pixel when `logical` is not 0, so a dead zone that is on stays on.
fn physical(logical: u32, dpi: u32) -> u32 {
    if logical == 0 {
        return 0;
    }
    let dpi = if dpi == 0 { BASE_DPI } else { dpi };
    let base = u64::from(BASE_DPI);
    let scaled = (u64::from(logical) * u64::from(dpi) + base / 2) / base;
    u32::try_from(scaled).unwrap_or(u32::MAX).max(1)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
mod tests {
    use super::*;

    const DPI_150: u32 = 144;

    fn zone(logical: u32) -> DeadZone {
        let mut z = DeadZone::new(logical, BASE_DPI);
        z.seed(Point::new(500, 500));
        z
    }

    #[test]
    fn the_radius_is_logical_pixels_scaled_by_the_dpi() {
        assert_eq!(DeadZone::new(DEFAULT_DEADZONE_PX, DPI_150).radius(), 12, "8 logical px at 144 dpi");
        assert_eq!(DeadZone::new(DEFAULT_DEADZONE_PX, BASE_DPI).radius(), 8);
        assert_eq!(DeadZone::new(8, 192).radius(), 16);
        assert_eq!(DeadZone::new(0, DPI_150).radius(), 0, "0 is off at any DPI");
        assert_eq!(DeadZone::new(1, 0).radius(), 1, "an unknown DPI is the base one");
        let mut z = DeadZone::new(8, BASE_DPI);
        z.set_dpi(DPI_150);
        assert_eq!(z.radius(), 12);
    }

    #[test]
    fn jitter_of_one_to_three_pixels_for_seconds_never_counts() {
        let mut z = zone(DEFAULT_DEADZONE_PX);
        // 1 kHz for five seconds: a resting hand.
        for i in 0..5_000i32 {
            let d = 1 + i % 3;
            let (dx, dy) = [(d, 0), (0, -d), (-d, d), (d, -d)][usize::try_from(i % 4).unwrap()];
            assert!(!z.real(Point::new(500 + dx, 500 + dy), true), "step {i}");
        }
        assert_eq!(z.anchor(), Some(Point::new(500, 500)), "jitter leaves the anchor at rest");
    }

    #[test]
    fn a_move_with_no_change_never_counts() {
        let mut z = zone(DEFAULT_DEADZONE_PX);
        for _ in 0..1_000 {
            assert!(!z.real(Point::new(500, 500), true));
        }
        let mut one = zone(1);
        assert!(!one.real(Point::new(500, 500), true), "even a 1 px zone ignores a zero-delta move");
    }

    #[test]
    fn a_real_move_counts_and_moves_the_anchor() {
        let mut z = zone(DEFAULT_DEADZONE_PX);
        assert!(z.real(Point::new(520, 500), true), "20 px");
        assert_eq!(z.anchor(), Some(Point::new(520, 500)));
        assert!(!z.real(Point::new(523, 501), true), "jitter after it does not");
        assert!(z.real(Point::new(528, 500), true), "exactly the radius from the anchor counts");
        // A slow drift adds up: each step is under the radius, the sum is not.
        let mut drift = zone(DEFAULT_DEADZONE_PX);
        let counted: Vec<bool> = (1..=8).map(|x| drift.real(Point::new(500 + x, 500), true)).collect();
        assert_eq!(counted, [false, false, false, false, false, false, false, true]);
    }

    #[test]
    fn our_injected_moves_shift_the_anchor_and_are_never_input() {
        let mut z = zone(DEFAULT_DEADZONE_PX);
        z.injected(Point::new(900, 300));
        assert_eq!(z.anchor(), Some(Point::new(900, 300)));
        assert!(!z.real(Point::new(902, 300), true), "2 px of jitter after our own move does not count");
        assert!(!z.real(Point::new(900, 298), true));
        assert!(z.real(Point::new(500, 500), true), "the user pulling the mouse back does");
    }

    #[test]
    fn buttons_the_wheel_and_drags_always_count_and_move_the_anchor() {
        let mut z = zone(DEFAULT_DEADZONE_PX);
        assert!(z.real(Point::new(500, 500), false), "a click where the cursor rests");
        assert!(z.real(Point::new(501, 500), false), "a 1 px drag step");
        assert_eq!(z.anchor(), Some(Point::new(501, 500)));
    }

    #[test]
    fn a_zero_radius_is_todays_behaviour_every_motion_counts() {
        let mut z = DeadZone::off();
        assert!(z.real(Point::new(0, 0), true), "even with no anchor");
        assert!(z.real(Point::new(0, 0), true), "even with no change");
        assert!(z.real(Point::new(1, 0), true));
        let mut zero = zone(0);
        assert!(zero.real(Point::new(500, 500), true));
    }

    #[test]
    fn without_a_known_position_the_first_motion_is_where_the_cursor_rests() {
        let mut z = DeadZone::new(DEFAULT_DEADZONE_PX, BASE_DPI);
        assert!(!z.real(Point::new(10, 10), true));
        assert!(!z.real(Point::new(12, 11), true));
        assert!(z.real(Point::new(30, 10), true));
    }

    #[test]
    fn extreme_coordinates_do_not_overflow() {
        let mut z = DeadZone::new(u32::MAX, u32::MAX);
        z.seed(Point::new(i32::MIN, i32::MIN));
        assert_eq!(z.radius(), u32::MAX, "the radius saturates");
        assert!(!z.real(Point::new(0, i32::MIN), true), "2^31 away is inside");
        assert!(z.real(Point::new(i32::MAX, i32::MAX), true), "corner to corner is outside, measured exactly");
    }

    /// xorshift64*: seeded, so the property is reproducible with no new dependency.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn range(&mut self, lo: i32, hi: i32) -> i32 {
            let span = u64::from(hi.abs_diff(lo)) + 1;
            lo + (self.next() % span) as i32
        }
    }

    #[test]
    fn property_jitter_inside_the_radius_never_counts() {
        for seed in 1..=200u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let dpi = [96, 120, 144, 168, 192][usize::try_from(rng.range(0, 4)).unwrap()];
            let logical = u32::try_from(rng.range(2, 16)).unwrap();
            let mut z = DeadZone::new(logical, dpi);
            // Any amplitude below the radius, measured from where the cursor rests.
            let amplitude = rng.range(0, i32::try_from(z.radius()).unwrap() - 1);
            let mut rest = Point::new(rng.range(-3_000, 6_000), rng.range(-2_000, 4_000));
            z.seed(rest);
            for step in 0..2_000 {
                if rng.range(0, 99) == 0 {
                    // Our own move somewhere else: the cursor rests there now.
                    rest = Point::new(rng.range(-3_000, 6_000), rng.range(-2_000, 4_000));
                    z.injected(rest);
                }
                let (dx, dy) = loop {
                    let (dx, dy) = (rng.range(-amplitude, amplitude), rng.range(-amplitude, amplitude));
                    if i64::from(dx * dx + dy * dy) <= i64::from(amplitude * amplitude) {
                        break (dx, dy);
                    }
                };
                let at = Point::new(rest.x + dx, rest.y + dy);
                assert!(!z.real(at, true), "seed {seed} step {step}: {at:?} from {rest:?}, radius {}", z.radius());
            }
        }
    }
}
