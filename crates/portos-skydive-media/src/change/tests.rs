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
fn the_avatars_tiles_never_count_and_its_redraw_alone_is_avatar_only() {
    let flat = [[100; WIDTH]; HEIGHT];
    let avatar = 1u64 << 63;
    let mut d = Detector::default();
    assert!(!d.observe_masked(10, 0, flat, false, false, avatar).baseline);

    // The avatar redraws: its one tile is left out, so no tile changed.
    let redraw = with_tile(flat, 7, 7, 60);
    let c = d.observe_masked(20, 0, redraw, false, false, avatar);
    assert_eq!((c.tiles, c.masked, c.avatar_only), (0, 1, true));

    // The app changes too: its tile counts and the picture is not the avatar's alone.
    let both = with_tile(with_tile(flat, 7, 7, 30), 0, 0, 60);
    let c = d.observe_masked(30, 0, both, false, false, avatar);
    assert_eq!((c.tiles, c.avatar_only), (1, false));

    // A change too small for a tile (one sample, one level) outside the avatar still means the
    // screen changed.
    let mut subtle = with_tile(flat, 7, 7, 10);
    subtle[0][0] = 101;
    d.observe_masked(40, 0, flat, false, false, avatar);
    let c = d.observe_masked(50, 0, subtle, false, false, avatar);
    assert_eq!((c.tiles, c.avatar_only), (0, false));

    // Nothing changed at all: not the avatar's doing either.
    let c = d.observe_masked(60, 0, subtle, false, false, avatar);
    assert!(!c.avatar_only);

    // Without an avatar the same redraw is an ordinary change.
    let mut d = Detector::default();
    d.observe(10, 0, flat, false, false);
    let c = d.observe(20, 0, redraw, false, false);
    assert_eq!((c.tiles, c.masked, c.avatar_only), (avatar, 0, false));
}
