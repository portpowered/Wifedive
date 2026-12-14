use super::*;

const SCREEN: Size = Size { width: 1920.0, height: 1080.0 };

fn size(width: f64, height: f64) -> Size {
    Size { width, height }
}

fn bounds() -> Bounds {
    Bounds::new(Some(SCREEN))
}

#[test]
fn the_messages() {
    let cases = [
        ("size:se:400:533", Some(Request::Scale(size(400.0, 533.0), Anchor::TopLeft))),
        ("size:sw:300.5:400.25", Some(Request::Scale(size(300.5, 400.25), Anchor::TopRight))),
        ("size:s:600", Some(Request::Frame(600.0))),
        ("size:end", Some(Request::End)),
        ("zoom:in", Some(Request::ZoomIn)),
        ("zoom:out", Some(Request::ZoomOut)),
        ("zoom:reset", Some(Request::Reset)),
        ("zoom:1.05", Some(Request::Zoom(1.05))),
        ("aspect:0.86:1.82", Some(Request::Ratios(Some((0.86, 1.82))))),
        ("aspect:", Some(Request::Ratios(None))),
        ("size:ne:1:1", None),
        ("size:se:400", None),
        ("size:se:-4:10", None),
        ("size:s:NaN", None),
        ("size:s:inf", None),
        ("zoom:0", None),
        ("zoom:", None),
        ("aspect:1", None),
        ("drag", None),
    ];
    for (message, want) in cases {
        assert_eq!(Request::parse(message), want, "{message}");
    }
    assert!(Request::ZoomIn.saves() && Request::Reset.saves() && Request::End.saves());
    assert!(!Request::Zoom(1.1).saves() && !Request::Frame(500.0).saves(), "a drag or scroll saves when it ends");
}

#[test]
fn corners_keep_the_shape() {
    let b = bounds();
    for want in [size(480.0, 640.0), size(270.0, 360.0), size(500.0, 1000.0)] {
        let got = scale(want, &b);
        assert_eq!(got, want, "within the limits it is what was asked");
    }
    // Past the limits it stops at them, still the same shape.
    let big = scale(size(1800.0, 2400.0), &b);
    assert_eq!(big, size(810.0, 1080.0), "as tall as the monitor");
    let small = scale(size(90.0, 120.0), &b);
    assert_eq!(small, size(240.0, 320.0), "the narrowest");
    let wide = scale(size(1600.0, 1000.0), &b);
    assert_eq!(wide, size(900.0, 563.0), "the widest");
    let short = scale(size(300.0, 150.0), &b);
    assert_eq!(short, size(400.0, 200.0), "the shortest, as wide as that shape needs");
}

#[test]
fn the_bottom_edge_frames_at_the_same_width() {
    let b = bounds();
    let now = size(360.0, 480.0);
    assert_eq!(frame(now, 600.0, &b), size(360.0, 600.0));
    assert_eq!(frame(now, 300.0, &b), size(360.0, 300.0));
    assert_eq!(frame(now, 100.0, &b), size(360.0, MIN_HEIGHT), "no shorter than the shortest");
    assert_eq!(frame(now, 5000.0, &b), size(360.0, 900.0), "no taller than 2.5 times the width");
    // A character's shapes: from its chin to where it ends.
    let claudia = b.with_ratios(Some((0.86, 1.82)));
    assert_eq!(frame(now, 100.0, &claudia), size(360.0, 310.0), "the face stays in view");
    assert_eq!(frame(now, 5000.0, &claudia), size(360.0, 655.0), "down to where the figure ends");
    assert_eq!(frame(size(800.0, 900.0), 5000.0, &claudia), size(800.0, 1080.0), "and no taller than the monitor");
    // A VRM character (avatar.js): down to its chin, its head alone.
    let vrm = b.with_ratios(Some((0.62, 2.5)));
    assert_eq!(frame(now, 100.0, &vrm), size(360.0, 223.0), "the head in the default width");
    assert_eq!(frame(size(480.0, 600.0), 100.0, &vrm), size(480.0, 298.0), "wider, the head is larger");
    assert_eq!(frame(size(240.0, 320.0), 100.0, &vrm), size(240.0, MIN_HEIGHT), "the narrowest stops at the shortest");
}

#[test]
fn ratios_stay_within_any_characters() {
    let b = bounds();
    assert_eq!(b.with_ratios(Some((0.1, 9.0))), Bounds { ratio_min: RATIO_MIN, ratio_max: RATIO_MAX, ..b });
    assert_eq!(b.with_ratios(Some((2.0, 1.0))), b, "not a range");
    assert_eq!(b.with_ratios(Some((f64::NAN, 1.0))), b);
    assert_eq!(b.with_ratios(None), b);
    // A character with less to show takes the window in to its shapes.
    let head = b.with_ratios(Some((0.8, 1.0)));
    assert_eq!(apply(Request::Ratios(Some((0.8, 1.0))), size(360.0, 480.0), &head), Some((size(360.0, 360.0), Anchor::TopLeft)));
}

#[test]
fn zoom_and_reset() {
    let b = bounds();
    let now = size(360.0, 480.0);
    let (bigger, anchor) = apply(Request::ZoomIn, now, &b).unwrap();
    assert_eq!((bigger, anchor), (size(396.0, 528.0), Anchor::TopCentre));
    let (smaller, _) = apply(Request::ZoomOut, bigger, &b).unwrap();
    assert_eq!(smaller, now, "out undoes in");
    assert_eq!(apply(Request::Zoom(2.0), now, &b).unwrap().0, size(720.0, 960.0));
    assert_eq!(apply(Request::Reset, size(700.0, 500.0), &b).unwrap().0, DEFAULT);
    assert_eq!(apply(Request::Scale(size(480.0, 640.0), Anchor::TopRight), now, &b).unwrap(), (size(480.0, 640.0), Anchor::TopRight));
    assert_eq!(apply(Request::End, now, &b), None);
    // Zooming in step by step stops at the monitor, the shape kept.
    let mut s = now;
    for _ in 0..40 {
        s = apply(Request::ZoomIn, s, &b).unwrap().0;
    }
    assert_eq!(s.height, 1080.0, "{s:?}");
    assert!((s.width - 810.0).abs() <= 2.0, "{s:?}");
}

#[test]
fn the_anchor_says_what_stays() {
    let (old, new) = (size(360.0, 480.0), size(480.0, 640.0));
    assert_eq!(moved((100.0, 50.0), old, new, Anchor::TopLeft), (100.0, 50.0));
    assert_eq!(moved((100.0, 50.0), old, new, Anchor::TopRight), (-20.0, 50.0), "the right edge stays at 460");
    assert_eq!(moved((100.0, 50.0), old, new, Anchor::TopCentre), (40.0, 50.0), "the middle stays at 280");
}

#[test]
fn restored_on_the_monitor_it_opens_on() {
    let b = bounds();
    assert_eq!(restore(None, &b), DEFAULT);
    assert_eq!(restore(Some(size(500.0, 700.0)), &b), size(500.0, 700.0));
    // Saved on a bigger monitor: within this one.
    let laptop = Bounds::new(Some(size(1280.0, 720.0)));
    assert_eq!(restore(Some(size(900.0, 1400.0)), &laptop), size(900.0, 720.0));
    assert_eq!(restore(Some(size(f64::NAN, 400.0)), &b), DEFAULT, "a size that is not one");
    // A tiny monitor: as large as it is.
    let tiny = Bounds::new(Some(size(200.0, 150.0)));
    assert_eq!(restore(None, &tiny), size(200.0, 150.0));
    // No monitor known: the limits alone.
    assert_eq!(Bounds::new(None).max_height, MAX_HEIGHT);
}

#[test]
fn the_size_is_remembered() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("webview");
    assert_eq!(load(&folder), None, "nothing yet");
    save(&folder, size(420.0, 610.0)).unwrap();
    assert_eq!(load(&folder), Some(size(420.0, 610.0)));
    save(&folder, size(300.0, 400.0)).unwrap();
    assert_eq!(load(&folder), Some(size(300.0, 400.0)), "the last one");
    assert!(!folder.join(format!("{STATE_FILE}.new")).exists());
    for bad in ["not json", r#"{"width": -1, "height": 400}"#, r#"{"width": 300}"#] {
        std::fs::write(folder.join(STATE_FILE), bad).unwrap();
        assert_eq!(load(&folder), None, "{bad}");
    }
}

#[test]
fn the_spot_is_remembered_beside_the_size() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("webview");
    assert!(!opened_before(&folder), "the first open");
    assert_eq!(load_position(&folder), None, "not moved yet");
    save(&folder, size(381.0, 382.0)).unwrap();
    assert!(opened_before(&folder));
    assert_eq!(load_position(&folder), None, "a size is not a spot");
    save_position(&folder, (-1200, 300)).unwrap();
    assert_eq!(load_position(&folder), Some((-1200, 300)));
    assert_eq!(load(&folder), Some(size(381.0, 382.0)), "the size stays");
    save(&folder, size(420.0, 610.0)).unwrap();
    assert_eq!(load_position(&folder), Some((-1200, 300)), "the spot stays");
    // A size saved before spots were kept is read as it was.
    std::fs::write(folder.join(STATE_FILE), r#"{"width":381.0,"height":382.0}"#).unwrap();
    assert_eq!((load(&folder), load_position(&folder)), (Some(size(381.0, 382.0)), None));
    std::fs::write(folder.join(STATE_FILE), "not json").unwrap();
    save_position(&folder, (10, 20)).unwrap();
    assert_eq!((load(&folder), load_position(&folder)), (None, Some((10, 20))), "a broken file starts over");
}
