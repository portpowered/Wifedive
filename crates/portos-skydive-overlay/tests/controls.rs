#![allow(clippy::unwrap_used)]
use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use portos_skydive_overlay::window::{Overlay, Rect, WindowSurface, WindowTeardown};
use portos_skydive_overlay::{BitmapFont, Command, Glyphs, Ink, Mask, Point, Pt, Rgba};

const RECT: Rect = Rect { left: -640, top: 100, width: 640, height: 360 };

#[derive(Default)]
struct State {
    cursor: Option<(i32, i32)>,
    target: Option<(u64, Rect)>,
    clicked: Option<u64>,
    raised: u32,
    visible: bool,
    pixels: Option<Rgba>,
    labels: Vec<String>,
}

#[derive(Clone, Default)]
struct Surface(Rc<RefCell<State>>);

impl Glyphs for Surface {
    fn render(&mut self, text: &str, size: f32) -> Mask {
        self.0.borrow_mut().labels.push(text.to_owned());
        BitmapFont.render(text, size)
    }
}

impl WindowSurface for Surface {
    fn hwnd(&self) -> usize {
        0
    }
    fn update(&mut self, _: Rect, pixels: &Rgba, valid: &dyn Fn() -> bool) -> io::Result<()> {
        assert!(valid());
        self.0.borrow_mut().pixels = Some(pixels.clone());
        Ok(())
    }
    fn set_visible(&mut self, visible: bool) -> io::Result<()> {
        self.0.borrow_mut().visible = visible;
        Ok(())
    }
    fn teardown(&self) -> WindowTeardown {
        Arc::new(|_| true)
    }
    fn cursor_position(&self) -> Option<(i32, i32)> {
        self.0.borrow().cursor
    }
    fn take_close_click(&mut self) -> Option<u64> {
        self.0.borrow_mut().clicked.take()
    }
    fn raise_close_button(&mut self) -> io::Result<()> {
        self.0.borrow_mut().raised += 1;
        Ok(())
    }
    fn close_button(&mut self, target: Option<(u64, Rect, &Rgba)>, _: &dyn Fn() -> bool) -> io::Result<()> {
        self.0.borrow_mut().target = target.map(|(id, rect, pixels)| {
            assert!(pixels.data().iter().any(|p| *p != 0));
            (id, rect)
        });
        Ok(())
    }
}

#[test]
fn review_marks_the_point_counts_down_and_survives_annotation_clear() {
    let view = Surface::default();
    let mut overlay = Overlay::new(view.clone(), view.clone(), RECT).unwrap();
    let painted = overlay.painted_review();
    let at = Point::new(300.0, 50.0);
    let end = Duration::from_secs(2);
    overlay.show_review(1, "Send the email", Some(at), Duration::ZERO, end, || true).unwrap();
    assert_eq!(painted.load(Ordering::Acquire), 1);
    assert_eq!(view.0.borrow().labels, ["About to: Send the email", "Press Tab to go ahead now"]);
    let pixels = || view.0.borrow().pixels.clone().unwrap();
    let full = pixels();
    assert_eq!(full.pixel(300, 50), [71, 224, 187, 255]);
    assert_eq!(full.pixel(440, 150), [71, 224, 187, 255]);
    overlay.draw(&Command::Clear, end / 2).unwrap();
    let half = pixels();
    assert_eq!(half.pixel(440, 150), [65, 78, 94, 255]);
    assert_eq!(half.pixel(140, 150), [71, 224, 187, 255]);
    assert_eq!(painted.load(Ordering::Acquire), 1);
    overlay.animate(end).unwrap();
    assert!(!view.0.borrow().visible && painted.load(Ordering::Acquire) == 0);
    overlay.show_review(2, "Next", None, end, end * 2, || true).unwrap();
    assert_eq!(painted.load(Ordering::Acquire), 2);
    overlay.hide_review(|| true).unwrap();
    assert!(!view.0.borrow().visible && painted.load(Ordering::Acquire) == 0);
}

#[test]
fn only_the_hovered_group_has_a_close_button_and_a_click_removes_just_it() {
    let view = Surface::default();
    let mut overlay = Overlay::new(view.clone(), BitmapFont, RECT).unwrap();
    let mut stroke = |y| {
        let points = [Pt::Abs(Point::new(50.0, y)), Pt::Abs(Point::new(120.0, y))];
        let ink = Ink { tool: "pen", points: &points, ..Ink::default() };
        overlay.draw(&Command::Ink(ink), Duration::ZERO).unwrap().unwrap()
    };
    let first = stroke(50.0);
    let other = stroke(180.0);
    assert!(view.0.borrow().target.is_none());
    view.0.borrow_mut().cursor = Some((-580, 150));
    overlay.animate(Duration::ZERO).unwrap();
    let (id, rect) = view.0.borrow().target.unwrap();
    assert_eq!(id, first.get());
    view.0.borrow_mut().cursor = Some((rect.left + 15, rect.top + 10));
    overlay.animate(Duration::ZERO).unwrap();
    assert_eq!(view.0.borrow().target.unwrap().0, id);
    view.0.borrow_mut().clicked = Some(id);
    overlay.animate(Duration::ZERO).unwrap();
    assert!(overlay.scene().group_bounds(first).is_none());
    assert!(overlay.scene().group_bounds(other).is_some());
    assert!(view.0.borrow().target.is_none());
    view.0.borrow_mut().cursor = Some((-580, 280));
    overlay.animate(Duration::ZERO).unwrap();
    assert_eq!(view.0.borrow().target.unwrap().0, other.get());
    view.0.borrow_mut().cursor = None;
    overlay.animate(Duration::ZERO).unwrap();
    assert!(view.0.borrow().target.is_none());
}

/// Draws a 4 px pen line through `points` and returns its group.
fn pen(overlay: &mut Overlay<Surface, BitmapFont>, points: &[(f32, f32)]) -> u64 {
    let points: Vec<Pt> = points.iter().map(|&(x, y)| Pt::Abs(Point::new(x, y))).collect();
    let ink = Ink { tool: "pen", points: &points, size: Some(4.0), ..Ink::default() };
    overlay.draw(&Command::Ink(ink), Duration::ZERO).unwrap().unwrap().get()
}

/// The × a group with these bounds shows: 22 px, centred on their top-right corner.
fn corner(right: i32, top: i32) -> Rect {
    Rect { left: RECT.left + right - 11, top: RECT.top + top - 11, width: 22, height: 22 }
}

#[test]
fn hovering_a_drawing_shows_its_close_button_at_the_top_right_corner() {
    let view = Surface::default();
    let mut overlay = Overlay::new(view.clone(), BitmapFont, RECT).unwrap();
    // A box drawn as one stroke, 4 px wide: its bounds are (97.5, 97.5)–(202.5, 182.5).
    let boxed = pen(&mut overlay, &[(100.0, 100.0), (200.0, 100.0), (200.0, 180.0), (100.0, 180.0), (100.0, 100.0)]);
    let mut hover = |x, y| {
        view.0.borrow_mut().cursor = Some((RECT.left + x, RECT.top + y));
        overlay.animate(Duration::ZERO).unwrap();
        view.0.borrow().target
    };
    // Inside the box, far from any ink: the box's ×, at its top-right corner (rounded up).
    assert_eq!(hover(180, 160), Some((boxed, corner(203, 98))));
    // A little outside its bounds still counts; further out nothing shows.
    assert_eq!(hover(208, 160).map(|t| t.0), Some(boxed));
    assert_eq!(hover(220, 160), None);
    // From the drawing onto its ×, even where the × reaches past the margin: it stays.
    assert_eq!(hover(180, 160).map(|t| t.0), Some(boxed));
    assert_eq!(hover(212, 88), Some((boxed, corner(203, 98))));
    assert_eq!(hover(230, 60), None);
    // A line drawn inside the box is part of the same drawing: one × closes both.
    let inner = pen(&mut overlay, &[(130.0, 130.0), (160.0, 130.0)]);
    assert_eq!(inner, boxed);
    view.0.borrow_mut().cursor = Some((RECT.left + 150, RECT.top + 131));
    overlay.animate(Duration::ZERO).unwrap();
    assert_eq!(view.0.borrow().target, Some((boxed, corner(203, 98))));
    view.0.borrow_mut().clicked = Some(boxed);
    overlay.animate(Duration::ZERO).unwrap();
    assert_eq!(overlay.scene().groups(), Vec::new());
}

/// Two drawings whose bounds overlap: a drawing of two strokes far apart, joined by a third that a
/// cut then took, and a short line in the empty corner between them, too far from either to join.
#[test]
fn where_drawings_overlap_the_inked_then_the_smaller_one_shows_its_close_button() {
    let view = Surface::default();
    let mut overlay = Overlay::new(view.clone(), BitmapFont, RECT).unwrap();
    let wide = pen(&mut overlay, &[(100.0, 100.0), (150.0, 100.0)]);
    assert_eq!(pen(&mut overlay, &[(150.0, 100.0), (250.0, 200.0)]), wide);
    assert_eq!(pen(&mut overlay, &[(250.0, 200.0), (250.0, 300.0)]), wide);
    let mut select = |gesture, coords: &[(f32, f32)]| {
        let points = coords.iter().map(|&(x, y)| Pt::Abs(Point::new(x, y))).collect::<Vec<_>>();
        overlay.draw(&Command::Ink(Ink { tool: "selection", points: &points, gesture, ..Ink::default() }), Duration::ZERO).unwrap()
    };
    select(None, &[(145.0, 95.0), (255.0, 95.0), (255.0, 205.0), (145.0, 205.0), (145.0, 95.0)]);
    select(Some("cut"), &[]);
    let short = pen(&mut overlay, &[(110.0, 280.0), (140.0, 280.0)]);
    assert_ne!(short, wide);
    assert_eq!(overlay.scene().groups().len(), 2);
    let mut hover = |x, y| {
        view.0.borrow_mut().cursor = Some((RECT.left + x, RECT.top + y));
        overlay.animate(Duration::ZERO).unwrap();
        view.0.borrow().target.map(|t| t.0)
    };
    // Off the ink, inside both: the smaller one's ×. On ink: that ink's drawing.
    assert_eq!(hover(125, 288), Some(short));
    assert_eq!(hover(125, 280), Some(short));
    assert_eq!(hover(250, 290), Some(wide));
    assert_eq!(hover(200, 250), Some(wide));
    // The shown × stays while the cursor is within its drawing; once it leaves, the smaller wins
    // again. A click on the short line's ×: it goes, the other stays.
    assert_eq!(hover(125, 288), Some(wide));
    assert_eq!(hover(400, 50), None);
    assert_eq!(hover(125, 288), Some(short));
    view.0.borrow_mut().clicked = Some(short);
    assert_eq!(hover(125, 288), Some(wide));
    let left: Vec<u64> = overlay.scene().groups().iter().map(|(id, _)| id.get()).collect();
    assert_eq!(left, [wide]);
}

#[test]
fn the_close_button_stays_on_the_display_and_ignores_a_stale_click() {
    let view = Surface::default();
    let mut overlay = Overlay::new(view.clone(), BitmapFont, RECT).unwrap();
    // A line along the display's top-right edge: its corner is off the display.
    let edge = pen(&mut overlay, &[(600.0, 2.0), (638.0, 2.0)]);
    view.0.borrow_mut().cursor = Some((RECT.left + 620, RECT.top + 3));
    overlay.animate(Duration::ZERO).unwrap();
    let shown = Rect { left: RECT.left + 640 - 22, top: RECT.top, width: 22, height: 22 };
    assert_eq!(view.0.borrow().target, Some((edge, shown)));
    // Presenting more ink raises the ink window: the × is put back above it.
    let raised = view.0.borrow().raised;
    pen(&mut overlay, &[(400.0, 300.0), (420.0, 300.0)]);
    assert_eq!(view.0.borrow().raised, raised + 1);
    // A click for a group whose × is not showing removes nothing.
    view.0.borrow_mut().clicked = Some(edge + 1);
    overlay.animate(Duration::ZERO).unwrap();
    assert_eq!(overlay.scene().groups().len(), 2);
}

#[test]
fn labels_and_pastes_show_their_close_button_over_their_box() {
    let view = Surface::default();
    let mut overlay = Overlay::new(view.clone(), BitmapFont, RECT).unwrap();
    let mut apply = |tool: &str, gesture, coords: &[(f32, f32)]| {
        let points = coords.iter().map(|&(x, y)| Pt::Abs(Point::new(x, y))).collect::<Vec<_>>();
        let ink = Ink { tool, points: &points, gesture, text: Some("A    A"), size: Some(24.0), ..Ink::default() };
        overlay.draw(&Command::Ink(ink), Duration::ZERO).unwrap()
    };
    let label = apply("text1", None, &[(20.0, 20.0)]).unwrap();
    apply("selection", None, &[(10.0, 10.0), (140.0, 60.0)]);
    apply("selection", Some("copy"), &[]);
    let paste = apply("selection", Some("paste"), &[(10.0, 110.0)]).unwrap();
    for (y, id) in [(30, label), (130, paste)] {
        // Between the letters (transparent pixels) and on a letter alike.
        for x in [70, 21] {
            view.0.borrow_mut().cursor = Some((RECT.left + x, RECT.top + y));
            overlay.animate(Duration::ZERO).unwrap();
            assert_eq!(view.0.borrow().target.unwrap().0, id.get(), "({x}, {y})");
        }
    }
}

#[test]
fn spotlight_is_visible_without_ink_and_survives_annotation_clear() {
    let view = Surface::default();
    let mut overlay = Overlay::new(view.clone(), view.clone(), RECT).unwrap();
    let pixels = || view.0.borrow().pixels.clone().unwrap();
    overlay.spotlight(Some(""), || true).unwrap();
    let empty = pixels();
    assert!(view.0.borrow().visible && empty.data().iter().any(|b| *b != 0));
    overlay.spotlight(Some("Notepad"), || true).unwrap();
    let edited = pixels();
    assert!(edited.data() != empty.data());
    assert!(view.0.borrow().labels.last().is_some_and(|s| s == "Notepad"));
    overlay.draw(&Command::Clear, Duration::ZERO).unwrap();
    assert!(pixels().data() == edited.data());
    overlay.spotlight(Some("No results"), || true).unwrap();
    assert!(pixels().data() != edited.data());
    assert!(overlay.scene().is_empty());
    overlay.spotlight(None, || true).unwrap();
    assert!(!view.0.borrow().visible);
}
