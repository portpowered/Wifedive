use super::*;

#[test]
fn an_expired_input_does_not_focus_or_register_a_press_for_cleanup() {
    let backend = WindowsBackend::default();
    let expired = Instant::now();
    // A null handle would fail the first Win32 lookup with NotFound.
    // The deadline must prevent even that lookup.
    for step in [
        Step::Button { button: win::Button::Left, down: true },
        Step::Key { key: keys::virtual_key("shift").unwrap(), down: true },
        Step::Click { at: None, button: win::Button::Left, count: 1 },
    ] {
        let result = send(&backend, WindowHandle(0), &step, expired);
        assert_eq!(result.unwrap_err().kind, BackendErrorKind::Failed);
    }
    assert!(backend.with_state(|s| s.buttons.is_empty() && s.keys.is_empty()));
}

#[test]
fn captures_fit_the_limit_and_keep_their_shape() {
    assert_eq!(fit(800, 600), (800, 600));
    assert_eq!(fit(2560, 1600), (1280, 800));
    assert_eq!(fit(3840, 1080), (1280, 360));
    assert_eq!(fit(1000, 2000), (400, 800));
    assert_eq!(fit(100_000, 1), (1280, 1));
}

#[test]
fn a_busy_capture_fits_inline_and_keeps_its_shape() {
    // Noise barely compresses: 1280×800 of it is ~3 MB as PNG.
    let mut seed = 0x2545_f491_u32;
    let rgb = (0..1280 * 800 * 3)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed.to_le_bytes()[0]
        })
        .collect();
    let (w, h, image) = encode(&Pixels { width: 1280, height: 800, rgb });
    assert_eq!(crate::encode::image_mime(&image), "image/jpeg");
    assert!(crate::encode::base64(&image).len() <= crate::MAX_INLINE_MEDIA);
    assert!((320..=1280).contains(&w) && (h * 1280).abs_diff(w * 800) <= 1280 * 2, "{w}x{h} keeps the aspect ratio");
    // A plain window is not shrunk.
    let plain = Pixels { width: 1280, height: 800, rgb: vec![200; 1280 * 800 * 3] };
    let (w, h, _) = encode(&plain);
    assert_eq!((w, h), (1280, 800));
}

#[test]
fn downscaling_averages_blocks() {
    // 4×2 → 2×1: each target pixel averages a 2×2 block.
    let rgb: Vec<u8> =
        [[0, 0, 0], [100, 100, 100], [10, 20, 30], [30, 40, 50], [100, 100, 100], [200, 200, 200], [50, 60, 70], [70, 80, 90]].concat();
    let p = Pixels { width: 4, height: 2, rgb };
    assert_eq!(downscale(&p, 2, 1), vec![100, 100, 100, 40, 50, 60]);
    assert_eq!(downscale(&p, 4, 2), p.rgb);
}

#[test]
fn capture_pixels_map_to_the_centre_of_their_screen_block() {
    let c = Capture { epoch: 1, left: -1920, top: 100, span: (2560, 1600), scaled: (1280, 800) };
    assert_eq!(c.to_screen(0, 0), (-1919, 101));
    assert_eq!(c.to_screen(1279, 799), (-1920 + 2559, 100 + 1599));
    let same = Capture { span: (640, 480), scaled: (640, 480), ..c };
    assert_eq!(same.to_screen(10, 20), (-1910, 120));
    // A DPI-scaled window's 2/3-size image spans its whole frame.
    let dpi = Capture { span: (938, 619), scaled: (625, 412), ..c };
    assert_eq!(dpi.to_screen(312, 370), (-1920 + 469, 100 + 556));
}

#[test]
fn steps_are_planned_in_screen_coordinates_before_anything_is_sent() {
    let c = Capture { epoch: 1, left: 50, top: 60, span: (200, 100), scaled: (100, 50) };
    let click = Step::plan(Input::Click { at: Some(Point { x: 10, y: 5 }), button: Button::Right, count: 2 }, &c);
    assert_eq!(click, Ok(Step::Click { at: Some((71, 71)), button: win::Button::Right, count: 2 }));
    let moved = Step::plan(Input::MovePointer { to: Point { x: 99, y: 49 }, dragging: true }, &c);
    assert_eq!(moved.map(|s| s.point()), Ok(Some((249, 159))));
    let keys = Step::plan(Input::PressKeys(vec!["ctrl+a".into(), "Backspace".into()]), &c);
    assert!(matches!(&keys, Ok(Step::Keys(k)) if k.len() == 2 && k[0].len() == 2), "{keys:?}");
    assert!(keys.is_ok_and(|k| k.point().is_none()));
    assert!(Step::plan(Input::KeyUp("shift".into()), &c).is_ok_and(|s| s.is_release()));
    let unknown = Step::plan(Input::PressKeys(vec!["ctrl+hyper".into()]), &c);
    assert!(matches!(unknown, Err(e) if e.kind == BackendErrorKind::Unsupported && e.message.contains("hyper")));
}

#[test]
fn epochs_change_with_geometry_and_displays() {
    let frame = ScreenRect { left: 0, top: 0, width: 800, height: 600 };
    let screen = ScreenRect { left: 0, top: 0, width: 1920, height: 1080 };
    assert_eq!(epoch(frame, screen, (800, 600)), epoch(frame, screen, (800, 600)));
    assert_ne!(epoch(frame, screen, (800, 600)), epoch(ScreenRect { left: 1, ..frame }, screen, (800, 600)));
    assert_ne!(epoch(frame, screen, (800, 600)), epoch(frame, ScreenRect { width: 3840, ..screen }, (800, 600)));
}

#[test]
fn an_older_observation_cannot_click_with_a_new_jpeg_scale() {
    let frame = ScreenRect { left: 10, top: 20, width: 1280, height: 800 };
    let screen = ScreenRect { left: 0, top: 0, width: 1920, height: 1080 };
    let first = Capture::new(frame, screen, (1280, 800));
    let second = Capture::new(frame, screen, (640, 400));
    let click = |capture: Capture| ValidatedAction {
        window: WindowRef { window_id: "w1".into(), app_id: "app".into(), title: String::new(), epoch: capture.epoch },
        input: Input::Click { at: Some(Point { x: 100, y: 50 }), button: Button::Left, count: 1 },
    };
    assert_eq!(first.plan(frame, screen, click(first)).unwrap().point(), Some((110, 70)));
    assert_eq!(second.plan(frame, screen, click(second)).unwrap().point(), Some((211, 121)));
    // A drag goes on in the picture it began in, though the window moved.
    let elsewhere = ScreenRect { left: 500, ..frame };
    let drag = ValidatedAction { input: Input::MovePointer { to: Point { x: 100, y: 50 }, dragging: true }, ..click(first) };
    assert_eq!(first.plan(elsewhere, screen, drag).unwrap().point(), Some((110, 70)));
    assert!(first.plan(elsewhere, screen, click(first)).is_err());
    let error = crate::backend_error(second.plan(frame, screen, click(first)).unwrap_err());
    assert_eq!(error.code, crate::error_codes::CONFLICT);
    assert_eq!(error.data.unwrap()["reason"], "STALE_OBSERVATION");
}

/// Against this machine's real desktop: lists applications and windows
/// and observes one. Reads only; sends no input.
#[tokio::test]
#[ignore = "owner only: captures a real window"]
async fn lists_and_observes_a_real_window() {
    if std::env::var("PORTOS_SKYDIVE_LIVE").as_deref() != Ok("1") {
        return;
    }
    let backend = WindowsBackend::new();
    if !backend.interactive_session_available() {
        return;
    }
    let apps = backend.applications().await;
    assert!(apps.is_ok(), "{apps:?}");
    for app in apps.unwrap_or_default() {
        let windows = backend.windows(&app.app_id).await.unwrap_or_default();
        let Some(w) = windows.first() else { continue };
        // The same window keeps its ID.
        let again = backend.windows(&app.app_id).await.unwrap_or_default();
        assert!(again.iter().any(|x| x.window_id == w.window_id), "{w:?} {again:?}");
        if let Ok(obs) = backend.observe(&w.window_id).await {
            assert!(obs.width > 0 && obs.width <= MAX_WIDTH && obs.height <= MAX_HEIGHT);
            assert_eq!(crate::encode::image_mime(&obs.image), "image/jpeg");
            assert_eq!(obs.window.as_ref().map(|x| &x.window_id), Some(&w.window_id));
            return;
        }
    }
}
