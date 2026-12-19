use super::*;

const PRIMARY: MonitorRect = MonitorRect { left: 0, top: 0, width: 1920, height: 1080, dpi: 96 };

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> WindowRect {
    WindowRect { left, top, right, bottom }
}

/// The tiles in columns `cols` and rows `rows`.
fn cells(cols: std::ops::Range<u32>, rows: std::ops::Range<u32>) -> u64 {
    rows.flat_map(|r| cols.clone().map(move |c| 1u64 << (r * 8 + c))).fold(0, |m, b| m | b)
}

#[test]
fn a_window_inside_one_column_covers_the_tiles_it_touches_with_a_sample_of_margin() {
    // Tiles are 240 × 135 px. x 520..680 stays in column 2 even widened by 30 px; y 150..230,
    // widened by 34 px, reaches into rows 0 and 1.
    assert_eq!(tiles_covering(rect(520, 150, 680, 230), PRIMARY), cells(2..3, 0..2));
    // Any part of a tile counts: x 470..1030 and y 266..434 touch columns 1–4 and rows 1–3.
    assert_eq!(tiles_covering(rect(500, 300, 1000, 400), PRIMARY), cells(1..5, 1..4));
    // The whole monitor is every tile.
    assert_eq!(tiles_covering(rect(0, 0, 1920, 1080), PRIMARY), u64::MAX);
}

#[test]
fn monitors_elsewhere_on_the_virtual_desktop_are_offset_by_their_origin() {
    let left = MonitorRect { left: -1920, ..PRIMARY };
    assert_eq!(tiles_covering(rect(-1400, 150, -1240, 230), left), cells(2..3, 0..2));
    // A 1440p monitor right of the primary and 300 px higher (tiles of 320 × 180 px).
    let right = MonitorRect { left: 1920, top: -300, width: 2560, height: 1440, dpi: 96 };
    let window = rect(1920 + 1300, -300 + 700, 1920 + 1400, -300 + 760);
    assert_eq!(tiles_covering(window, right), cells(3..5, 3..5));
    // The same window seen from the primary monitor is not on it.
    assert_eq!(tiles_covering(window, PRIMARY), 0);
}

#[test]
fn a_window_partly_off_the_monitor_covers_only_what_is_on_it() {
    assert_eq!(tiles_covering(rect(-100, -50, 100, 50), PRIMARY), cells(0..1, 0..1));
    assert_eq!(tiles_covering(rect(1800, 1000, 2100, 1200), PRIMARY), cells(7..8, 7..8));
    // Off it by at least the margin: nothing.
    assert_eq!(tiles_covering(rect(1950, 100, 2200, 300), PRIMARY), 0);
}

#[test]
fn scaling_maps_the_same_physical_window_to_the_same_tiles() {
    // Both rects are physical pixels (the worker is per-monitor DPI aware): at 200 % the window is
    // twice as many pixels on a monitor twice as many pixels wide, and covers the same tiles.
    let hidpi = MonitorRect { left: 0, top: 0, width: 3840, height: 2160, dpi: 192 };
    let at_100 = tiles_covering(rect(520, 150, 680, 230), PRIMARY);
    assert_eq!(tiles_covering(rect(1040, 300, 1360, 460), hidpi), at_100);
    // The DPI itself plays no part.
    assert_eq!(tiles_covering(rect(520, 150, 680, 230), MonitorRect { dpi: 144, ..PRIMARY }), at_100);
}

#[test]
fn a_hidden_minimized_or_unknown_avatar_masks_nothing() {
    assert_eq!(Avatar::default().tiles(PRIMARY), 0);
    assert_eq!(Avatar::new([]).tiles(PRIMARY), 0);
    // Empty rects are dropped.
    assert_eq!(Avatar::new([rect(10, 10, 10, 50), rect(10, 50, 60, 40)]), Avatar::default());
    // Windows parks a minimized window at (-32000, -32000).
    assert_eq!(Avatar::new([rect(-32000, -32000, -31840, -31973)]).tiles(PRIMARY), 0);
    // An empty monitor (none described yet) has no tiles.
    assert_eq!(tiles_covering(rect(0, 0, 100, 100), MonitorRect { width: 0, ..PRIMARY }), 0);
}

#[test]
fn several_windows_are_masked_together_up_to_the_limit() {
    let a = rect(-100, -50, 100, 50);
    let b = rect(1800, 1000, 2100, 1200);
    assert_eq!(Avatar::new([a, b]).tiles(PRIMARY), cells(0..1, 0..1) | cells(7..8, 7..8));
    let many = Avatar::new([a; AVATAR_WINDOWS].into_iter().chain([b]));
    assert_eq!(many.tiles(PRIMARY), cells(0..1, 0..1), "only the first {AVATAR_WINDOWS} windows are kept");
    let cell = AvatarCell::default();
    cell.set(Avatar::new([b]));
    assert_eq!(cell.get().tiles(PRIMARY), cells(7..8, 7..8));
}

/// A flat picture with the samples of tile (`col`, `row`) brightened by `delta`.
fn with_tile(mut img: Luma, col: usize, row: usize, delta: u8) -> Luma {
    for line in &mut img[row * TILE_HEIGHT..(row + 1) * TILE_HEIGHT] {
        for v in &mut line[col * TILE_WIDTH..(col + 1) * TILE_WIDTH] {
            *v = v.saturating_add(delta);
        }
    }
    img
}

#[test]
fn the_avatars_tiles_never_count_and_a_reading_without_a_changed_tile_is_still() {
    let flat = [[100; WIDTH]; HEIGHT];
    let avatar = 1u64 << 63;
    let mut d = Detector::default();
    let first = d.observe_masked(10, 0, flat, false, false, avatar);
    assert!(!first.baseline && !first.still, "nothing to compare with yet");

    // The avatar redraws: its one tile is left out, so no tile changed.
    let redraw = with_tile(flat, 7, 7, 60);
    let c = d.observe_masked(20, 0, redraw, false, false, avatar);
    assert_eq!((c.tiles, c.masked, c.still), (0, 1, true));

    // The app changes too: its tile counts and the picture is not still.
    let both = with_tile(with_tile(flat, 7, 7, 30), 0, 0, 60);
    let c = d.observe_masked(30, 0, both, false, false, avatar);
    assert_eq!((c.tiles, c.still), (1, false));

    // A change too small for a tile (one sample, one level) outside the avatar is below what the
    // detector can tell from noise: still.
    let mut subtle = with_tile(flat, 7, 7, 10);
    subtle[0][0] = 101;
    d.observe_masked(40, 0, flat, false, false, avatar);
    let c = d.observe_masked(50, 0, subtle, false, false, avatar);
    assert_eq!((c.tiles, c.still), (0, true));

    // Nothing changed at all (capture delivered a picture anyway): still.
    let c = d.observe_masked(60, 0, subtle, false, false, avatar);
    assert!(c.still);

    // A gap (an older or repeated picture) says nothing.
    assert!(!d.observe_masked(60, 0, subtle, false, false, avatar).still);

    // Without an avatar the same redraw is an ordinary change.
    let mut d = Detector::default();
    d.observe(10, 0, flat, false, false);
    let c = d.observe(20, 0, redraw, false, false);
    assert_eq!((c.tiles, c.masked, c.still), (avatar, 0, false));

    // While the fixture is armed nothing is still: only its marker counts.
    let mut d = Detector::default();
    d.observe_masked(10, 0, flat, true, false, avatar);
    assert!(!d.observe_masked(20, 0, flat, true, false, avatar).still);
}

/// splitmix64, so the noise is the same on every run.
fn noise(seed: &mut u64) -> u64 {
    *seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *seed;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A desktop of flat panels and text-like stripes, the avatar in the bottom-right 3 × 3 tiles.
fn desktop() -> Luma {
    let mut img = [[0; WIDTH]; HEIGHT];
    for (y, row) in img.iter_mut().enumerate() {
        for (x, v) in row.iter_mut().enumerate() {
            *v = if (y / 3 + x / 5) % 4 == 0 { 40 } else { 180 + u8::try_from((x + y) % 7).unwrap_or(0) };
        }
    }
    img
}

/// What a real reading of an unchanged screen looks like next to the last one: the avatar's
/// tiles redrawn (`frame` animates them), about a third of the other samples off by one or two
/// luma levels (the scaler's rounding, dithering, video), the samples just outside the avatar's
/// tiles off by up to 12 (its edge blended in by the scaler's filter), and the cursor's sample off
/// by 20.
fn noisy(base: &Luma, frame: u8, seed: &mut u64, avatar: u64) -> Luma {
    let mut img = *base;
    for (y, row) in img.iter_mut().enumerate() {
        for (x, v) in row.iter_mut().enumerate() {
            let tile = y / TILE_HEIGHT * GRID + x / TILE_WIDTH;
            let r = noise(seed);
            if avatar & (1 << tile) != 0 {
                *v = 60 + frame.wrapping_mul(37) % 150 + u8::try_from(r % 20).unwrap_or(0);
            } else if r.is_multiple_of(3) {
                let step = u8::try_from(1 + (r >> 8) % 2).unwrap_or(1);
                *v = if (r >> 16).is_multiple_of(2) { v.saturating_add(step) } else { v.saturating_sub(step) };
            }
        }
    }
    // Columns 39 and 40 and rows 19 and 20: one sample either side of the mask's edge.
    for row in &mut img[19..21] {
        for v in &mut row[39..] {
            *v = v.saturating_add(u8::try_from(noise(seed) % 13).unwrap_or(0));
        }
    }
    for row in &mut img[20..] {
        for v in &mut row[39..41] {
            *v = v.saturating_add(u8::try_from(noise(seed) % 13).unwrap_or(0));
        }
    }
    img[6][10] = img[6][10].saturating_add(20);
    img
}

#[test]
fn a_reading_with_small_noise_outside_the_avatar_and_no_changed_tile_is_still() {
    // The avatar covers the bottom-right 3 × 3 tiles (9 masked, as in a real call).
    let avatar = cells(5..8, 5..8);
    let base = desktop();
    let mut seed = 7;
    let mut d = Detector::default();
    d.observe_masked(0, 0, noisy(&base, 0, &mut seed, avatar), false, false, avatar);
    for frame in 1..=60u8 {
        let c = d.observe_masked(u64::from(frame) * 16_666_667, 0, noisy(&base, frame, &mut seed, avatar), false, false, avatar);
        assert_eq!((c.tiles, c.masked), (0, 9), "frame {frame}");
        assert!(c.still, "frame {frame}: nothing outside the avatar changed by a tile");
    }
    // The app opens a menu in tile (1, 1): a real change, whatever the noise.
    let mut menu = noisy(&base, 61, &mut seed, avatar);
    for row in &mut menu[4..8] {
        row[8..16].fill(235);
    }
    let c = d.observe_masked(61 * 16_666_667, 0, menu, false, false, avatar);
    assert_eq!(c.tiles, cells(1..2, 1..2));
    assert!(!c.still);
}
