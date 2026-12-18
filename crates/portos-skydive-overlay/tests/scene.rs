//! G1: the scene's behaviour: `@speed` on a virtual clock, relative points, bounds and refusals.
#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::time::Duration;

use portos_skydive_overlay::scene::{FRAME, MAX_POINTS, MAX_STROKES};
use portos_skydive_overlay::{Command, Counters, Ink, InkError, Point, Rgba, Scene, Tool, render};
use support::{Owned, ink};

fn apply(scene: &mut Scene, c: Owned) {
    scene.apply(&c.as_command()).unwrap_or_else(|e| panic!("{c:?}: {e}"));
}

/// Columns of row `y` with any ink.
fn inked(img: &Rgba, y: u32) -> u32 {
    let n = (0..img.width()).filter(|&x| img.pixel(x, y)[3] > 0).count();
    u32::try_from(n).unwrap()
}

#[test]
fn speed_reveals_half_the_stroke_at_half_the_time() {
    let mut scene = Scene::default();
    scene.advance(Duration::from_secs(10));
    // 200 px at 100 px/s: two seconds.
    apply(&mut scene, ink("pen", &["10,10", "210,10"]).size(2.0).speed(100.0).done());
    let mut img = Rgba::new(220, 20).unwrap();
    assert_eq!(scene.next_due(), Some(Duration::from_secs(10) + FRAME));

    scene.advance(Duration::from_secs(11));
    render(&scene, &mut img);
    let half = inked(&img, 10);
    assert!(img.pixel(100, 10)[3] > 0 && img.pixel(120, 10)[3] == 0, "revealed to x = 110");
    assert_eq!(scene.next_due(), Some(Duration::from_secs(11) + FRAME));

    // Near the end, the next frame is the end itself.
    scene.advance(Duration::from_millis(11_990));
    assert_eq!(scene.next_due(), Some(Duration::from_secs(12)));

    scene.advance(Duration::from_secs(12));
    render(&scene, &mut img);
    let full = inked(&img, 10);
    assert_eq!(scene.next_due(), None, "nothing animates once it is drawn");
    // Each count includes the two round caps (2 px in all at width 2).
    assert!((half - 3).abs_diff((full - 3) / 2) <= 1, "half {half}, full {full}");
}

#[test]
fn the_clock_never_runs_backwards() {
    let mut scene = Scene::default();
    scene.advance(Duration::from_secs(5));
    scene.advance(Duration::from_secs(1));
    assert_eq!(scene.now(), Duration::from_secs(5));
}

#[test]
fn relative_points_accumulate_per_tool() {
    let mut scene = Scene::default();
    apply(&mut scene, ink("pen", &["10,10", "20,10"]).done());
    apply(&mut scene, ink("pen", &["+10,0", "+10,0"]).done());
    assert_eq!(scene.last_point(Tool::Pen(1)), Some(Point::new(40.0, 10.0)));
    // The relative command continues the line: 2 points, then 20,10 → 30,10 → 40,10.
    assert_eq!(scene.point_count(), 5);
    // pen2 has its own last point: none yet, so it starts from the origin.
    apply(&mut scene, ink("pen2", &["+5,5", "-1,+2"]).done());
    assert_eq!(scene.last_point(Tool::Pen(2)), Some(Point::new(4.0, 7.0)));
    assert_eq!(scene.last_point(Tool::Pen(1)), Some(Point::new(40.0, 10.0)));
    // An absolute point starts a new line.
    apply(&mut scene, ink("pen", &["100,100", "+1,1"]).done());
    assert_eq!(scene.last_point(Tool::Pen(1)), Some(Point::new(101.0, 101.0)));
    assert_eq!(scene.point_count(), 5 + 2 + 2);
}

#[test]
fn the_scene_keeps_at_most_4096_strokes() {
    let mut scene = Scene::default();
    for i in 0..=MAX_STROKES {
        apply(&mut scene, ink("pen", &[&format!("{},1", i % 100)]).done());
    }
    assert_eq!(scene.stroke_count(), MAX_STROKES);
    assert_eq!(scene.counters().dropped, 1);
}

#[test]
fn the_scene_keeps_at_most_262144_points() {
    let mut scene = Scene::default();
    // 1 px strokes back and forth over 2 px: cheap enough that the point bound binds before the
    // work budget does.
    let points: Vec<String> = (0..1000).map(|i| format!("{},0", i % 2)).collect();
    let points: Vec<&str> = points.iter().map(String::as_str).collect();
    for _ in 0..300 {
        apply(&mut scene, ink("pen3", &points).size(1.0).done());
    }
    assert!(scene.point_count() <= MAX_POINTS);
    assert_eq!(scene.stroke_count(), MAX_POINTS / 1000);
    assert_eq!(scene.counters().dropped, 300 - (MAX_POINTS / 1000) as u64);
}

#[test]
fn undrawable_commands_are_counted_and_change_nothing() {
    let mut scene = Scene::default();
    let bad = [
        (ink("selection", &[]).gesture("copy").done(), InkError::MissingSelection),
        (ink("selection", &[]).gesture("cut").done(), InkError::MissingSelection),
        (ink("selection", &["10,10"]).gesture("paste").done(), InkError::EmptyClipboard),
        (ink("pen8", &["1,1"]).done(), InkError::UnknownTool),
        (ink("pen", &["1,1"]).color("chartreuse").done(), InkError::BadColor),
        (ink("pen", &["1,1"]).gesture("copy").done(), InkError::GestureNotForTool),
        (ink("bg", &[]).gesture("wave").done(), InkError::UnknownGesture),
        (ink("pen", &["1,1"]).size(0.0).done(), InkError::BadSize),
        (ink("eraser", &["1,1"]).size(f64::NAN).done(), InkError::BadSize),
        (ink("pen", &["1,1"]).speed(-1.0).done(), InkError::BadSpeed),
        (Owned::Angle(Point::new(1.0, 1.0), f64::INFINITY), InkError::BadAngle),
    ];
    for (c, want) in &bad {
        assert_eq!(scene.apply(&c.as_command()), Err(*want), "{c:?}");
    }
    assert!(scene.is_empty());
    assert_eq!(scene.last_point(Tool::Pen(1)), None, "a refused command moves no pen");
    assert_eq!(scene.counters(), Counters { applied: 0, refused: bad.len() as u64, dropped: 0 });
}

#[test]
fn non_finite_points_are_skipped() {
    let mut scene = Scene::default();
    let pts = [portos_skydive_overlay::Pt::Abs(Point::new(f32::NAN, 1.0)), portos_skydive_overlay::Pt::Abs(Point::new(3.0, 4.0))];
    let cmd = Command::Ink(Ink { tool: "pen", points: &pts, ..Ink::default() });
    assert!(scene.apply(&cmd).unwrap().is_some());
    assert_eq!(scene.point_count(), 1);
}

#[test]
fn clear_empties_the_scene_but_keeps_the_counters() {
    let mut scene = Scene::default();
    apply(&mut scene, ink("pen", &["1,1", "5,5"]).color("blue").done());
    apply(&mut scene, ink("bg", &[]).gesture("on").done());
    apply(&mut scene, Owned::Clear);
    assert!(scene.is_empty());
    assert_eq!((scene.stroke_count(), scene.point_count()), (0, 0));
    assert_eq!(scene.last_point(Tool::Pen(1)), None);
    assert_eq!(scene.counters().applied, 3);
}

#[test]
fn hold_connects_absolute_strokes_until_lift() {
    for tool in ["pen", "eraser"] {
        let mut scene = Scene::default();
        if tool == "eraser" {
            apply(&mut scene, ink("pen", &["5,10", "95,10"]).size(8.0).done());
        }
        for (gesture, at) in [("hold", "10,10"), ("stroke", "30,10"), ("stroke", "50,10"), ("lift", "70,10"), ("stroke", "90,10")] {
            apply(&mut scene, ink(tool, &[at]).gesture(gesture).size(4.0).done());
        }
        let mut img = Rgba::new(100, 20).unwrap();
        render(&scene, &mut img);
        for x in [20, 40, 60] {
            assert_eq!(img.pixel(x, 10)[3] > 0, tool == "pen");
        }
        assert_eq!(img.pixel(80, 10)[3] > 0, tool == "eraser");
    }
}

#[test]
fn labels_retain_their_own_background_through_off_erasure_and_close() {
    let mut scene = Scene::default();
    // Labels far enough apart to be drawings of their own.
    let mut image = Rgba::new(200, 32).unwrap();
    let mut label = |x: &str, bg: &str, fg: &str| {
        let style = if bg == "off" { ink("bg", &[]).gesture("off") } else { ink("bg", &[]).gesture("on").color(bg) };
        apply(&mut scene, style.done());
        scene.apply(&ink("text1", &[x]).size(16.0).text("AA").color(fg).done().as_command()).unwrap().unwrap()
    };
    let first = label("5,5", "white", "black");
    let second = label("85,5", "black", "white");
    label("165,5", "off", "black");
    render(&scene, &mut image);
    let black = [0, 0, 0, 255];
    let white = [255; 4];
    for (x, fg, bg) in [(5, black, white), (85, white, black), (165, black, [0; 4])] {
        assert_eq!(image.pixel(x, 5), bg);
        assert!((x..x + 12).any(|col| image.pixel(col, 5) == fg));
    }
    apply(&mut scene, ink("eraser", &["10,5"]).size(14.0).done());
    render(&scene, &mut image);
    assert_eq!(image.pixel(5, 5), [0; 4]);
    assert_eq!(image.pixel(10, 5), [0; 4]);
    assert!(scene.remove_group(second));
    render(&scene, &mut image);
    assert!((85..109).all(|x| (5..21).all(|y| image.pixel(x, y) == [0; 4])));
    assert!(scene.group_bounds(first).is_some());
    assert_eq!(image.pixel(27, 19), white);
}
