#![allow(clippy::unwrap_used)]

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use portos_skydive_overlay::reveal;
use portos_skydive_overlay::scene::FRAME;
use portos_skydive_overlay::window::{Overlay, Rect, WindowSpec, WindowSurface, WindowTeardown, group_at_close_box};
use portos_skydive_overlay::{BitmapFont, Bounds, Command, Ink, Point, Pt, Rgba, Scene};

#[test]
fn layered_window_spec_is_click_through_topmost_and_captured() {
    let monitor = Rect { left: -1920, top: 40, width: 1920, height: 1080 };
    let spec = WindowSpec::new(monitor);
    // WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW
    assert_eq!(spec.extended_style, 0x0008_0000 | 0x0000_0020 | 0x0000_0008 | 0x0800_0000 | 0x0000_0080);
    assert_eq!(spec.display_affinity, 0); // WDA_NONE
    assert_eq!(spec.rect, monitor);
}

#[test]
fn close_box_lookup_does_not_hit_the_ink_itself() {
    let mut scene = Scene::new(BitmapFont);
    let ink =
        Command::Ink(Ink { tool: "pen", points: &[Pt::Abs(Point::new(50.0, 50.0)), Pt::Abs(Point::new(90.0, 50.0))], ..Ink::default() });
    let id = scene.apply(&ink).unwrap().unwrap();
    let close_box = |b: Bounds| Some(Bounds { min: b.max, max: b.max.offset(Point::new(10.0, 10.0)) });
    let bounds = scene.group_bounds(id).unwrap();
    assert_eq!(group_at_close_box(&scene, bounds.max, close_box), Some(id));
    assert_eq!(group_at_close_box(&scene, Point::new(70.0, 50.0), close_box), None);
}

/// A window that only counts its updates, with the desktop's "Show animations" as given.
struct Counting {
    animations: bool,
    updates: Arc<AtomicUsize>,
}

impl WindowSurface for Counting {
    fn hwnd(&self) -> usize {
        0
    }
    fn update(&mut self, _: Rect, _: &Rgba, _: &dyn Fn() -> bool) -> io::Result<()> {
        self.updates.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn set_visible(&mut self, _: bool) -> io::Result<()> {
        Ok(())
    }
    fn teardown(&self) -> WindowTeardown {
        Arc::new(|_| true)
    }
    fn cursor_position(&self) -> Option<(i32, i32)> {
        None
    }
    fn animations(&self) -> bool {
        self.animations
    }
}

fn label(overlay: &mut Overlay<Counting, BitmapFont>) {
    let text = Command::Ink(Ink { tool: "text1", points: &[Pt::Abs(Point::new(10.0, 10.0))], text: Some("Hello"), ..Ink::default() });
    overlay.set_text_reveal(144);
    overlay.draw(&text, Duration::ZERO).unwrap();
}

#[test]
fn a_label_writes_in_on_the_frame_interval_then_stops_repainting() {
    let rect = Rect { left: 0, top: 0, width: 64, height: 32 };
    let updates = Arc::new(AtomicUsize::new(0));
    let mut overlay = Overlay::new(Counting { animations: true, updates: Arc::clone(&updates) }, BitmapFont, rect).unwrap();
    label(&mut overlay);
    let mut now = Duration::ZERO;
    while let Some(due) = overlay.scene().next_due() {
        assert!(due <= now + FRAME, "a frame at most every {FRAME:?}");
        now = due;
        overlay.animate(now).unwrap();
        assert!(now <= reveal::MAX_TIME, "it finished in time");
    }
    let painted = updates.load(Ordering::Relaxed);
    overlay.animate(now + FRAME).unwrap();
    overlay.animate(now + reveal::MAX_TIME).unwrap();
    assert_eq!(updates.load(Ordering::Relaxed), painted, "no repaint once the label finished");
}

#[test]
fn without_desktop_animations_a_label_shows_at_once() {
    let rect = Rect { left: 0, top: 0, width: 64, height: 32 };
    let mut overlay = Overlay::new(Counting { animations: false, updates: Arc::default() }, BitmapFont, rect).unwrap();
    label(&mut overlay);
    assert_eq!(overlay.scene().next_due(), None);
}
