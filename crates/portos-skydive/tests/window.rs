//! Owner-run on Windows. Captures a monitor pixel locally and opens the ink window.
//! Set both `PORTOS_SKYDIVE_LIVE=1` and `PORTOS_SKYDIVE_DESKTOP=1` to run this ignored test.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::cast_precision_loss)]

use std::thread;
use std::time::{Duration, Instant};

use portos_computer_use::grant::ScreenPoint;
use portos_skydive::desktop_edges::OsProbe;
use portos_skydive::overlay_window::{WindowsOverlay, open_window};
use portos_skydive_media::DesktopPixelProbe;
use portos_skydive_overlay::window::Rect;
use portos_skydive_overlay::{Command, Ink, Point, Pt};
use portos_skydive_session::edge::grant::WindowProbe;

#[test]
#[ignore = "opens an overlay and captures the desktop; owner only"]
fn ink_window_is_click_through_never_activates_and_is_captured() {
    if std::env::var("PORTOS_SKYDIVE_LIVE").as_deref() != Ok("1") || std::env::var("PORTOS_SKYDIVE_DESKTOP").as_deref() != Ok("1") {
        return;
    }
    portos_windows_desktop::make_dpi_aware();
    let probe = OsProbe;
    let display = probe.displays().into_iter().find(|d| d.primary).expect("a primary display").bounds;
    let rect = Rect { left: display.x, top: display.y, width: display.width, height: display.height };
    let (x, y) = (rect.width / 2, rect.height / 2);
    let centre = ScreenPoint { x: rect.left + i32::try_from(x).unwrap(), y: rect.top + i32::try_from(y).unwrap() };
    let under = probe.window_at(centre).expect("an underlying window at the centre").window_id;
    let foreground = || probe.foreground().map(|w| w.window_id);
    let before = foreground();

    let mut capture = DesktopPixelProbe::primary().unwrap();
    let background = wait_for_pixel(&mut capture, x, y, |p| !red(p));
    let mut overlay = open_window(rect).unwrap();
    overlay.set_display(1, rect).unwrap();
    stroke(&mut overlay, rect, "red");
    wait_for_pixel(&mut capture, x, y, red);
    assert!(u64::try_from(overlay.hwnd()).unwrap() != under.0, "the underlying window has a different HWND");
    assert!(probe.window_at(centre).is_some_and(|w| w.window_id == under), "WindowFromPoint must reach the underlying window");
    assert!(foreground() == before, "showing ink changed the foreground window");

    let (color, updated): (_, fn([u8; 4]) -> bool) = if green(background) { ("#0000ff", blue) } else { ("#00ff00", green) };
    stroke(&mut overlay, rect, color);
    wait_for_pixel(&mut capture, x, y, updated);
    assert!(foreground() == before, "updating ink changed the foreground window");

    overlay.set_display(2, rect).unwrap(); // A DPI-only change can keep the same physical rectangle.
    assert!(overlay.scene().is_empty(), "old-epoch ink remained");
    wait_for_pixel(&mut capture, x, y, |p| !updated(p));
    assert!(foreground() == before, "hiding ink changed the foreground window");
}

fn stroke(overlay: &mut WindowsOverlay, rect: Rect, color: &str) {
    let y = (rect.height / 2) as f32;
    let points = [Pt::Abs(Point::new(rect.width as f32 / 4.0, y)), Pt::Abs(Point::new(rect.width as f32 * 0.75, y))];
    let cmd = Command::Ink(Ink { tool: "pen", points: &points, color: Some(color), size: Some(14.0), ..Ink::default() });
    assert!(overlay.draw(&cmd, Duration::ZERO).unwrap().is_some());
}

fn wait_for_pixel(capture: &mut DesktopPixelProbe, x: u32, y: u32, want: impl Fn([u8; 4]) -> bool) -> [u8; 4] {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(pixel) = capture.fresh_pixel(x, y).unwrap().filter(|p| want(*p)) {
            return pixel;
        }
        assert!(Instant::now() < deadline, "the expected colour did not appear in Windows Graphics Capture");
        thread::yield_now();
    }
}

fn red([b, g, r, _]: [u8; 4]) -> bool {
    r > 220 && g < 70 && b < 70
}

fn green([b, g, r, _]: [u8; 4]) -> bool {
    g > 220 && r < 70 && b < 70
}

fn blue([b, g, r, _]: [u8; 4]) -> bool {
    b > 220 && g < 70 && r < 70
}
