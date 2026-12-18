//! G1: the work budget. A render makes at most [`FRAME_WORK`] per-pixel operations (coverage
//! evaluations and composited pixels), counted the same way every time: a command whose own ink
//! would take more is refused, older ink is dropped to make room for new, segments outside the
//! buffer cost nothing, and the gap between two parts of a stroke on one row is never walked.
#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

mod support;

use portos_skydive_overlay::raster::MAX_SIDE;
use portos_skydive_overlay::scene::{FRAME_WORK, POINTER_WORK, ROW_WORK};
use portos_skydive_overlay::{Counters, InkError, Point, Rgba, Scene, Tool, render};
use support::{Owned, ink};

fn apply(scene: &mut Scene, c: &Owned) {
    scene.apply(&c.as_command()).unwrap_or_else(|e| panic!("{c:?}: {e}"));
}

/// The review's case: a 1,000-segment stroke 1,024 px wide, zigzagging across a 1080p frame.
#[test]
fn a_stroke_too_costly_for_a_frame_is_refused_and_draws_nothing() {
    let corners = ["0,0", "1920,1080", "0,1080", "1920,0"];
    let pts: Vec<&str> = (0..=1000).map(|i| corners[i % corners.len()]).collect();
    let mut scene = Scene::default();
    let c = ink("pen", &pts).size(1024.0).done();
    assert_eq!(scene.apply(&c.as_command()), Err(InkError::TooMuchInk));
    assert!(scene.is_empty());
    assert_eq!(scene.last_point(Tool::Pen(1)), None, "the refused stroke moved no pen");
    assert_eq!(scene.counters(), Counters { applied: 0, refused: 1, dropped: 0 });
    assert_eq!(scene.work(), 0);
}

#[test]
fn old_ink_is_dropped_to_keep_the_frame_within_budget() {
    let mut scene = Scene::default();
    for i in 0..300 {
        let y = format!("{}", i % 1080);
        apply(&mut scene, &ink("pen", &[&format!("10,{y}"), &format!("1910,{y}")]).size(100.0).done());
        assert!(scene.work() <= FRAME_WORK, "stroke {i}: {}", scene.work());
    }
    assert!(scene.counters().dropped > 0, "the budget dropped the oldest strokes");
    assert_eq!(scene.counters().refused, 0, "each stroke alone fits");
    let mut img = Rgba::new(1920, 1080).unwrap();
    let work = render(&scene, &mut img);
    assert!(work <= scene.work(), "work {work} within the estimate {}", scene.work());
}

/// The count is deterministic, and no buffer, however large, makes a render exceed the estimate.
#[test]
fn render_work_is_deterministic_and_within_the_estimate() {
    let mut scene = Scene::default();
    for c in [
        ink("pen", &["10,10", "300,200", "40,190"]).size(12.0).done(),
        ink("bg", &["20,100"]).gesture("down").done(),
        ink("bg", &["280,120"]).gesture("move").done(),
        ink("text1", &["50,50"]).text("Budget").size(24.0).done(),
        ink("eraser", &["100,0", "100,220"]).done(),
        ink("selection", &["0,0", "160,120"]).done(),
        ink("selection", &[]).gesture("cut").done(),
        ink("selection", &["150,100"]).gesture("paste").done(),
        Owned::Angle(Point::new(200.0, 60.0), 135.0),
    ] {
        apply(&mut scene, &c);
    }
    let mut counts = Vec::new();
    for (w, h) in [(320, 240), (320, 240), (4000, 3000), (16, 16), (0, 0)] {
        let mut img = Rgba::new(w, h).unwrap();
        counts.push(render(&scene, &mut img));
    }
    assert_eq!(counts[0], counts[1], "the same buffer, the same count");
    assert!(counts.iter().all(|&c| c <= scene.work()), "{counts:?} within {}", scene.work());
    assert!(counts[2] >= counts[0] && counts[3] < counts[0] && counts[4] == 0, "{counts:?}");
    assert!(scene.work() <= FRAME_WORK);
}

/// A segment far outside the buffer is clipped before it is rasterised.
#[test]
fn segments_outside_the_buffer_cost_nothing() {
    let mut scene = Scene::default();
    // (A leading `-` would make a point relative, so the far ends are on the positive side.)
    apply(&mut scene, &ink("pen", &["0,10", "500000,10"]).size(4.0).done());
    apply(&mut scene, &ink("pen", &["50,5000", "50,6000"]).size(4.0).done());
    let mut img = Rgba::new(100, 20).unwrap();
    let work = render(&scene, &mut img);
    // Evaluated and composited over at most 9 rows of the 100 px, and the row buffer once.
    assert!(work <= 2 * 100 * 9 + 100, "only the visible part is computed: {work}");
    assert_eq!(img.pixel(50, 10)[3], 255);
}

/// The review's case: one-pixel U-shaped strokes whose two arms touch each row 1,900 px apart. A
/// render composites only the pixels the arms touched, not the gap between them, so its count
/// stays within the estimate (walking the gap would be about 2 million a stroke).
#[test]
fn u_shaped_strokes_never_walk_the_gap_between_their_arms() {
    let mut scene = Scene::default();
    for i in 0..120 {
        let (l, r) = (format!("{i},0"), format!("{},0", 1919 - i));
        let (lb, rb) = (format!("{i},1079"), format!("{},1079", 1919 - i));
        apply(&mut scene, &ink("pen", &[&l, &lb, &rb, &r]).size(1.0).done());
    }
    assert_eq!(scene.counters().dropped, 0);
    let mut img = Rgba::new(1920, 1080).unwrap();
    let work = render(&scene, &mut img);
    assert!(work <= scene.work() && scene.work() <= FRAME_WORK, "work {work}, estimate {}", scene.work());
    assert!(work < 120 * 1080 * 1900, "work {work}");
    assert!(img.pixel(0, 500)[3] > 0 && img.pixel(1919, 500)[3] > 0, "both arms show");
    assert_eq!(img.pixel(960, 500)[3], 0, "the gap stays clear");
}

/// One U-shaped one-pixel stroke, its count worked out by hand. The pen's radius is ½ px, so each
/// segment reaches 1½ px (the ½ px ramp and a pixel of slack): on a row it covers, a vertical arm
/// at x = 100.5 evaluates pixels 99 to 102 (4), and the join along y = 200.5 from x = 100.5 to
/// 300.5 evaluates pixels 99 to 302 (204).
///
/// - The arms cover rows 99 to 201 (centres 99.5 to 201.5, within 1½ px of 100.5 to 200.5): 103
///   rows of 4 evaluations each, so 412 each.
/// - The join covers rows 199 to 201 (centres within 1½ px of 200.5): 3 rows of 204 = 612.
/// - Compositing goes over the union of each row's touched intervals: 8 pixels on the 100 rows
///   with only the arms, 204 on the 3 rows with the join (the arms are inside it): 800 + 612.
/// - The row buffer, allocated once: the buffer's 400 columns.
///
/// Walking the gap between the arms (columns 99 to 302 on every row) would be 103 × 204 = 21,012.
#[test]
fn a_u_shaped_stroke_counts_exactly_its_arms_join_and_row_buffer() {
    let mut scene = Scene::default();
    apply(&mut scene, &ink("pen", &["100.5,100.5", "100.5,200.5", "300.5,200.5", "300.5,100.5"]).size(1.0).done());
    let mut img = Rgba::new(400, 300).unwrap();
    let (arm, join) = (103 * 4, 3 * 204);
    let composited = 100 * 8 + 3 * 204;
    assert_eq!(render(&scene, &mut img), 2 * arm + join + composited + 400);
}

/// The row buffer's reserve holds the widest buffer.
#[test]
fn the_row_reserve_holds_the_widest_buffer() {
    assert!(ROW_WORK >= u64::from(MAX_SIDE));
}

/// The pointer's reserve holds at every angle.
#[test]
fn the_pointer_fits_its_reserve_at_any_angle() {
    for deg in (0..360).step_by(5) {
        let mut scene = Scene::default();
        apply(&mut scene, &Owned::Angle(Point::new(60.0, 60.0), f64::from(deg)));
        let mut img = Rgba::new(120, 120).unwrap();
        let work = render(&scene, &mut img);
        assert!(work > 0 && work <= POINTER_WORK, "{deg}°: {work}");
    }
}
