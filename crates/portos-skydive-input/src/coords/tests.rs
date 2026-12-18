use super::*;
use portos_skydive_media::{CONTEXT_SIZE, INSPECT_SIZE};

/// xorshift64*: a seeded generator, so the property loops are reproducible with no new
/// dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + i64::try_from(self.next() % u64::try_from(hi - lo + 1).unwrap_or(1)).unwrap_or(0)
    }

    #[allow(clippy::cast_precision_loss)]
    fn unit(&mut self) -> f64 {
        // 53 random bits.
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn display(&mut self) -> DisplayRect {
        let dpi = [96, 120, 144, 168, 192][usize::try_from(self.range(0, 4)).unwrap_or(0)];
        DisplayRect::new(
            i32::try_from(self.range(-5000, 5000)).unwrap_or(0),
            i32::try_from(self.range(-3000, 3000)).unwrap_or(0),
            u32::try_from(self.range(320, 7680)).unwrap_or(320),
            u32::try_from(self.range(240, 4320)).unwrap_or(240),
            dpi,
        )
    }
}

fn rect(w: u32, h: u32) -> DisplayRect {
    DisplayRect::new(0, 0, w, h, 96)
}

fn at(m: &Mapper, x: f64, y: f64) -> Result<(i32, i32), OutOfBounds> {
    m.to_screen(Picture::Context, x, y).map(|p| (p.x, p.y))
}

/// The mapper of a `display` at `dpi` for the pictures the media crate fits to it, at epoch 1.
fn mapper_for(origin: (i32, i32), display: (u32, u32), dpi: u32) -> Mapper {
    let rect = DisplayRect::new(origin.0, origin.1, display.0, display.1, dpi);
    let picture = |kind| Letterbox::new(Size::new(display.0, display.1), kind, rect.scale(), Epoch(1));
    Mapper::from_letterboxes(rect, picture(FrameKind::Context), picture(FrameKind::Inspect)).unwrap()
}

/// Every picture pixel lands inside the monitor within one display pixel of where it was looked
/// at: the picture is all content (no bars), and every pixel of it is mapped.
fn check_every_pixel(m: &Mapper, which: Picture) {
    let lb = *m.letterbox(which);
    let picture = m.picture_size(which);
    assert_eq!((lb.content.width(), lb.content.height()), (picture.width, picture.height), "no bars");
    let mon = *m.display();
    let (mut hit, mut bar) = (0u32, 0u32);
    for py in 0..picture.height {
        for px in 0..picture.width {
            let (x, y) = (f64::from(px), f64::from(py));
            let in_content = px >= lb.content.left && px < lb.content.right && py >= lb.content.top && py < lb.content.bottom;
            match m.to_screen(which, x, y) {
                Ok(p) => {
                    assert!(in_content && mon.contains(p), "({px}, {py}) -> {p:?} on {mon:?}");
                    let (qx, qy) = m.screen_to_picture(which, p).unwrap();
                    assert!((qx - x).abs() <= lb.scale_x() && (qy - y).abs() <= lb.scale_y(), "({px}, {py}) -> {p:?} -> ({qx}, {qy})");
                    hit += 1;
                }
                Err(OutOfBounds::Letterbox { .. }) => {
                    assert!(!in_content, "({px}, {py}) is in the content but was rejected");
                    bar += 1;
                }
                Err(e) => panic!("unexpected {e:?}"),
            }
        }
    }
    assert_eq!(hit, lb.content.width() * lb.content.height());
    assert_eq!(hit + bar, picture.width * picture.height);
}

#[test]
fn every_pixel_of_a_1024_by_576_picture_over_1920_by_1080_maps_inside_the_monitor() {
    let m = mapper_for((0, 0), (1920, 1080), 96);
    assert_eq!(m.picture_size(Picture::Context), Size::new(1024, 576));
    check_every_pixel(&m, Picture::Context);
    assert_eq!(at(&m, 512.0, 288.0), Ok((960, 540)));
    assert_eq!(at(&m, 0.0, 0.0), Ok((0, 0)));
    assert_eq!(at(&m, 1023.0, 575.0), Ok((1918, 1078)));
}

#[test]
fn the_inspect_picture_1504_by_846_over_1920_by_1080() {
    let m = mapper_for((0, 0), (1920, 1080), 96);
    assert_eq!(m.picture_size(Picture::Inspect), Size::new(1504, 846));
    check_every_pixel(&m, Picture::Inspect);
    assert_eq!(m.to_screen(Picture::Inspect, 752.0, 423.0), Ok(ScreenPx { x: 960, y: 540 }));
    // The same display pixel is a different picture point in each picture.
    assert_eq!(m.to_screen(Picture::Context, 512.0, 288.0), Ok(ScreenPx { x: 960, y: 540 }));
    assert_eq!(m.to_screen(Picture::Context, 688.0, 387.0).map(|p| p.x), Ok(1290));
    assert!(m.to_screen(Picture::Inspect, 1504.0, 100.0).is_err());
}

#[test]
fn a_mapper_needs_letterboxes_of_its_own_display_and_one_epoch() {
    let display = DisplayRect::new(0, 0, 1920, 1080, 96);
    let lb = |w, h, e| Letterbox::new(Size::new(w, h), FrameKind::Context, 1.0, Epoch(e));
    assert!(Mapper::from_letterboxes(display, lb(1920, 1080, 1), lb(1920, 1080, 1)).is_some());
    assert!(Mapper::from_letterboxes(display, lb(1280, 720, 1), lb(1920, 1080, 1)).is_none(), "context of another size");
    assert!(Mapper::from_letterboxes(display, lb(1920, 1080, 1), lb(1920, 1081, 1)).is_none(), "inspect of another size");
    assert!(Mapper::from_letterboxes(display, lb(1920, 1080, 1), lb(1920, 1080, 2)).is_none(), "two epochs");
    assert!(Mapper::from_letterboxes(DisplayRect::new(0, 0, 0, 0, 96), lb(0, 0, 1), lb(0, 0, 1)).is_none());
}

#[test]
fn a_1728_by_1117_display_gets_the_mac_recordings_sizes() {
    // The recorded Mac: 3456x2234 pixels at 2x (1728x1117 points).
    let m = mapper_for((0, 0), (3456, 2234), 192);
    assert_eq!(m.picture_size(Picture::Context), CONTEXT_SIZE);
    assert_eq!(m.picture_size(Picture::Inspect), INSPECT_SIZE);
    check_every_pixel(&m, Picture::Context);
    let m = mapper_for((0, 0), (1728, 1117), 96);
    assert_eq!(m.picture_size(Picture::Context), CONTEXT_SIZE);
    check_every_pixel(&m, Picture::Context);
}

#[test]
fn the_media_crates_pictures_map_through_new() {
    for display in [rect(1920, 1080), rect(1080, 1920), rect(2048, 1320), rect(1728, 1117)] {
        let m = Mapper::new(display).unwrap();
        check_every_pixel(&m, Picture::Context);
        check_every_pixel(&m, Picture::Inspect);
        let p = m.to_screen(Picture::Inspect, 1.0, 1.0).unwrap();
        assert!(display.contains(p));
    }
}

#[test]
fn a_point_outside_the_picture_is_never_clamped() {
    // The context picture of 1920x1080 is 1024x576.
    let m = Mapper::new(rect(1920, 1080)).unwrap();
    for (x, y) in [(-1.0, 300.0), (300.0, -1.0), (1024.0, 300.0), (300.0, 576.0), (500.0, 650.0), (1e9, 1e9)] {
        assert!(matches!(at(&m, x, y), Err(OutOfBounds::Letterbox { .. })), "({x}, {y})");
    }
    assert!(at(&m, 1023.9, 575.9).is_ok(), "the last pixel is on the display");
    assert!(matches!(m.y_to_screen(Picture::Context, 576.0), Err(OutOfBounds::Axis { axis: 'y', .. })));
    assert!(matches!(m.x_to_screen(Picture::Context, -0.5), Err(OutOfBounds::Axis { axis: 'x', .. })));
    assert_eq!(at(&m, f64::NAN, 100.0), Err(OutOfBounds::NotFinite));
    assert_eq!(m.x_to_screen(Picture::Inspect, f64::INFINITY), Err(OutOfBounds::NotFinite));
    assert!(Mapper::new(rect(0, 1080)).is_none());
}

#[test]
fn a_monitor_with_a_negative_origin_keeps_its_origin() {
    // 2560x1440 at 150 % has a 1024x576 context picture: 2.5 screen pixels a picture pixel.
    let left = DisplayRect::new(-2560, -120, 2560, 1440, 144);
    let m = Mapper::new(left).unwrap();
    assert_eq!(m.picture_size(Picture::Context), Size::new(1024, 576));
    assert_eq!(m.to_screen(Picture::Context, 512.0, 288.0), Ok(ScreenPx { x: -1280, y: 600 }));
    let p = m.to_screen(Picture::Context, 0.0, 288.0).unwrap();
    assert_eq!(p.x, -2560);
    assert!(left.contains(p) && !left.contains(ScreenPx { x: 0, y: 0 }));
    assert_eq!(m.screen_to_picture(Picture::Context, ScreenPx { x: 0, y: 0 }), None);
    let primary = DisplayRect::new(0, 0, 1920, 1080, 96);
    let all = [primary, left];
    assert_eq!(display_containing(&all, ScreenPx { x: -5, y: 0 }), Some(&left));
    assert_eq!(display_containing(&all, ScreenPx { x: 5000, y: 0 }), None);
    let v = virtual_bounds(&all).unwrap();
    assert_eq!((v.left, v.top, v.width, v.height), (-2560, -120, 4480, 1440));
    assert_eq!(virtual_bounds(&[]), None);
}

#[test]
fn relative_moves_in_picture_pixels_and_in_desktop_points() {
    let m = Mapper::new(rect(2048, 1320)).unwrap();
    assert_eq!(m.delta_to_screen(Picture::Context, 10.0, -5.0), (20.0, -10.0));
    for (dpi, factor) in [(96, 1.0), (144, 1.5), (192, 2.0)] {
        let d = DisplayRect::new(0, 0, 1920, 1080, dpi);
        let px = desktop_delta_to_screen(DesktopDelta { dx: 10.0, dy: -4.0 }, &d);
        assert!((px.0 - 10.0 * factor).abs() < 1e-9 && (px.1 + 4.0 * factor).abs() < 1e-9, "dpi {dpi}");
        let back = screen_to_desktop(px, &d);
        assert!((back.dx - 10.0).abs() < 1e-9 && (back.dy + 4.0).abs() < 1e-9);
    }
}

#[test]
fn property_every_mapped_point_is_on_the_monitor_and_screen_pixels_round_trip() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for _ in 0..20_000 {
        let d = rng.display();
        let m = Mapper::new(d).unwrap();
        for picture in [Picture::Context, Picture::Inspect] {
            let size = m.picture_size(picture);
            let (x, y) = (rng.unit() * f64::from(size.width), rng.unit() * f64::from(size.height));
            if let Ok(p) = m.to_screen(picture, x, y) {
                assert!(d.contains(p), "{d:?} {picture:?} ({x}, {y}) -> {p:?}");
            }
        }
        let p = ScreenPx {
            x: d.left + i32::try_from(rng.range(0, i64::from(d.width) - 1)).unwrap_or(0),
            y: d.top + i32::try_from(rng.range(0, i64::from(d.height) - 1)).unwrap_or(0),
        };
        for picture in [Picture::Context, Picture::Inspect] {
            let (x, y) = m.screen_to_picture(picture, p).unwrap();
            assert_eq!(m.to_screen(picture, x, y), Ok(p), "{d:?} {p:?} via ({x}, {y})");
        }
        assert_eq!(m.screen_to_picture(Picture::Context, ScreenPx { x: d.left - 1, y: p.y }), None);
    }
}

#[test]
fn display_clamp_stays_on_the_display() {
    let d = DisplayRect::new(-100, 50, 200, 100, 96);
    assert_eq!(d.clamp(ScreenPx { x: -500, y: 0 }), ScreenPx { x: -100, y: 50 });
    assert_eq!(d.clamp(ScreenPx { x: 500, y: 500 }), ScreenPx { x: 99, y: 149 });
    assert_eq!(d.clamp(ScreenPx { x: 0, y: 100 }), ScreenPx { x: 0, y: 100 });
}

#[test]
fn property_absolute_coordinates_land_on_the_same_pixel() {
    // Windows turns an absolute coordinate n back into floor(n * extent / 65536).
    let mut rng = Rng(7);
    for _ in 0..200 {
        let desktop = DisplayRect::new(
            i32::try_from(rng.range(-8000, 0)).unwrap_or(0),
            i32::try_from(rng.range(-4000, 0)).unwrap_or(0),
            u32::try_from(rng.range(640, 15_360)).unwrap_or(640),
            u32::try_from(rng.range(480, 4320)).unwrap_or(480),
            96,
        );
        for _ in 0..200 {
            let p = ScreenPx {
                x: desktop.left + i32::try_from(rng.range(0, i64::from(desktop.width) - 1)).unwrap_or(0),
                y: desktop.top + i32::try_from(rng.range(0, i64::from(desktop.height) - 1)).unwrap_or(0),
            };
            let (ax, ay) = to_absolute(p, &desktop);
            assert!((0..=65_535).contains(&ax) && (0..=65_535).contains(&ay));
            let back = |n: i32, extent: u32| i64::from(n) * i64::from(extent) / 65_536;
            assert_eq!(back(ax, desktop.width), i64::from(p.x - desktop.left), "{desktop:?} {p:?}");
            assert_eq!(back(ay, desktop.height), i64::from(p.y - desktop.top), "{desktop:?} {p:?}");
        }
    }
    let desktop = DisplayRect::new(0, 0, 1920, 1080, 96);
    assert_eq!(to_absolute(ScreenPx { x: -50, y: 5000 }, &desktop), (0, to_absolute(ScreenPx { x: 0, y: 1079 }, &desktop).1));
}
