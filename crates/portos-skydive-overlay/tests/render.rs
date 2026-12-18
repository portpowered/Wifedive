//! G1: the renderer against snapshot PNGs, and a property test that it never panics or writes
//! outside the buffer.
#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::time::Duration;

use portos_skydive_overlay::scene::FRAME_WORK;
use portos_skydive_overlay::{Color, InkError, Point, Pt, Rgba, Scene, render};
use support::{Owned, OwnedInk, ink, snapshot};

fn draw(w: u32, h: u32, cmds: &[Owned]) -> (Scene, Rgba) {
    let mut scene = Scene::default();
    for c in cmds {
        scene.apply(&c.as_command()).unwrap_or_else(|e| panic!("{c:?}: {e}"));
    }
    let mut img = Rgba::new(w, h).unwrap();
    render(&scene, &mut img);
    (scene, img)
}

#[test]
fn one_pen_stroke() {
    let (_, img) = draw(96, 64, &[ink("pen", &["10,50", "40,15", "85,45"]).color("red").size(4.0).done()]);
    assert_eq!(img.pixel(40, 15), [255, 0, 0, 255], "the corner is fully covered");
    assert_eq!(img.pixel(2, 2), [0; 4]);
    snapshot("pen", &img);
}

#[test]
fn pen2_beside_pen_keeps_separate_colours() {
    let (_, img) = draw(
        96,
        64,
        &[
            ink("pen", &["10,16", "86,16"]).color("red").size(4.0).done(),
            ink("pen2", &["10,32", "86,32"]).color("#0000ff").size(4.0).done(),
            // Neither names a colour now: each pen keeps its own.
            ink("pen", &["10,48", "50,48"]).done(),
            ink("pen2", &["50,48", "86,48"]).done(),
        ],
    );
    assert_eq!(img.pixel(30, 16), [255, 0, 0, 255]);
    assert_eq!(img.pixel(30, 32), [0, 0, 255, 255]);
    assert_eq!(img.pixel(30, 48), [255, 0, 0, 255]);
    assert_eq!(img.pixel(70, 48), [0, 0, 255, 255]);
    snapshot("pen2-beside-pen", &img);
}

#[test]
fn bg_highlighter_goes_under_a_pen() {
    let (_, img) = draw(
        96,
        64,
        &[
            ink("pen", &["10,32", "86,32"]).color("blue").size(4.0).done(),
            // Drawn after the pen, but under it.
            ink("bg", &["10,30"]).gesture("down").color("yellow").size(24.0).done(),
            ink("bg", &["86,34"]).gesture("move").done(),
            ink("bg", &[]).gesture("lift").done(),
        ],
    );
    assert_eq!(img.pixel(48, 32), [0, 0, 255, 255], "the pen stays on top");
    let hl = img.pixel(48, 22);
    assert!(hl[3] > 60 && hl[3] < 120 && hl[2] == 0 && hl[0] == hl[3], "translucent yellow: {hl:?}");
    snapshot("bg-under-pen", &img);
}

#[test]
fn a_stroke_through_points_is_a_smooth_curve() {
    // Five points on a circle 45° apart: the line follows the circle, not the chords between them.
    let on = |deg: f32, r: f32| {
        let a = deg.to_radians();
        format!("{},{}", 60.0 + r * a.cos(), 60.0 + r * a.sin())
    };
    let pts: Vec<String> = [0.0, 45.0, 90.0, 135.0, 180.0].iter().map(|d| on(*d, 40.0)).collect();
    let pts: Vec<&str> = pts.iter().map(String::as_str).collect();
    let (_, img) = draw(128, 112, &[ink("pen", &pts).color("black").size(2.0).done()]);
    // Halfway between two points: the arc (r = 40) is covered, the chord (r ≈ 37) is not.
    assert!(img.pixel(75, 96)[3] > 200, "on the arc: {:?}", img.pixel(75, 96));
    assert_eq!(img.pixel(74, 94)[3], 0, "the chord is not drawn");
    snapshot("pen-curve", &img);
}

#[test]
fn a_translucent_line_drawn_in_several_commands_is_one_even_colour() {
    let (scene, img) = draw(
        120,
        64,
        &[
            // The highlighter down, then two moves: three commands, one line, joined at x = 40 and 70.
            ink("bg", &["10,20"]).gesture("down").color("yellow").size(20.0).done(),
            ink("bg", &["40,20"]).gesture("move").done(),
            ink("bg", &["70,20", "100,20"]).gesture("move").done(),
            ink("bg", &[]).gesture("lift").done(),
            // A held, half-transparent pen: one line too, joined at x = 40.
            ink("pen", &["10,52", "40,52"]).gesture("hold").color("#ff000080").size(8.0).done(),
            ink("pen", &["70,52"]).gesture("lift").done(),
        ],
    );
    // Five commands, one drawing: the pen line is near the highlighter's.
    assert_eq!(scene.groups().len(), 1);
    // Where two commands' round ends overlap the colour is exactly as strong as where one command
    // alone covers the pixel: in the middle of the band and at its anti-aliased edge.
    for (y, edge, xs) in [(20, 9, [10, 39, 40, 41, 70, 85]), (29, 30, [10, 39, 40, 41, 70, 85]), (52, 48, [10, 25, 39, 40, 41, 62])] {
        let single = img.pixel(55, y);
        assert!(single[3] > 0, "row {y} is drawn");
        for x in xs {
            assert_eq!(img.pixel(x, y), single, "({x}, {y}) is as strong as one stroke");
        }
        assert_eq!(img.pixel(40, edge), img.pixel(55, edge), "the edge at the join, row {edge}");
    }
}

#[test]
fn eraser_clears_what_is_under_it() {
    let (_, img) = draw(
        96,
        64,
        &[
            ink("pen", &["8,32", "88,32"]).color("black").size(10.0).done(),
            ink("eraser", &["48,10", "48,54"]).size(16.0).done(),
            // Drawn after the eraser: not erased.
            ink("pen3", &["44,44", "52,44"]).color("red").size(3.0).done(),
        ],
    );
    assert_eq!(img.pixel(48, 32), [0; 4]);
    assert_eq!(img.pixel(20, 32), [0, 0, 0, 255]);
    assert_eq!(img.pixel(48, 44), [255, 0, 0, 255]);
    snapshot("eraser", &img);
}

#[test]
fn text1() {
    let (_, img) = draw(
        200,
        44,
        &[
            ink("text1", &["4,4"]).color("black").text("text1 Hello: 0123 ~").done(),
            ink("text1", &["4,20"]).color("red").size(16.0).text("Client Sim OK \u{2192}").done(),
        ],
    );
    snapshot("text1", &img);
}

#[test]
fn text1_default_size_is_11_9() {
    let (_, img) = draw(40, 40, &[ink("text1", &["0,0"]).text("H").done()]);
    let rows = (0..40).filter(|&y| (0..40).any(|x| img.pixel(x, y)[3] > 0)).count();
    assert!((10..=12).contains(&rows), "11.9 px a line: 7 font rows of ~1.49 px, got {rows}");
}

#[test]
fn angle_pointer() {
    let (_, img) = draw(96, 64, &[Owned::Angle(Point::new(48.0, 12.0), 15.0)]);
    assert_eq!(img.pixel(48, 28)[3], 255, "the body is below the tip");
    snapshot("angle", &img);
}

/// The server's effective `ink` palette (plan §2.2, `session.created.computer.drawing`), written
/// out here rather than taken from the parser, so a name the parser lacks fails.
const PALETTE: [&str; 12] =
    ["black", "blue", "cyan", "gray", "green", "orange", "primary", "purple", "red", "secondary", "white", "yellow"];

#[test]
fn every_palette_colour_parses() {
    for name in PALETTE {
        assert!(Color::parse(name).is_some(), "{name}");
    }
    assert_eq!(Color::parse("primary"), Some(Color::rgb(0, 0, 0)));
    assert_eq!(Color::parse("Secondary"), Some(Color { r: 0x3C, g: 0x3C, b: 0x43, a: 0x99 }));
}

#[test]
fn every_palette_colour_and_a_hex() {
    let names: Vec<&str> = PALETTE.into_iter().chain(["#7f3fbf"]).collect();
    let cmds: Vec<Owned> = names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let y = 6 + i * 6;
            ink("pen", &[&format!("8,{y}"), &format!("88,{y}")]).color(n).size(4.0).done()
        })
        .collect();
    let (_, img) = draw(96, 96, &cmds);
    snapshot("colours", &img);
}

#[test]
fn annotations_clear_leaves_a_fully_transparent_buffer() {
    let (scene, img) = draw(
        96,
        64,
        &[
            ink("pen", &["10,10", "80,50"]).done(),
            ink("bg", &["20,20"]).gesture("down").done(),
            ink("text1", &["5,5"]).text("hi").done(),
            ink("selection", &["0,0", "50,50"]).done(),
            ink("selection", &[]).gesture("copy").done(),
            Owned::Angle(Point::new(30.0, 30.0), 90.0),
            Owned::Clear,
        ],
    );
    assert!(scene.is_empty());
    assert!(img.data().iter().all(|&b| b == 0));
    snapshot("clear", &img);
}

// ---------------------------------------------------------------------------------------------
// Property: never panics, never writes outside the buffer
// ---------------------------------------------------------------------------------------------

/// xorshift64*: deterministic, seeded per case.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    #[allow(clippy::cast_precision_loss)]
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * (self.below(1 << 24) as f32 / (1u64 << 24) as f32)
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        let i = usize::try_from(self.below(xs.len() as u64)).unwrap();
        xs[i]
    }
}

const TOOLS: [&str; 11] = ["text1", "bg", "pen", "pen2", "pen5", "pen7", "selection", "eraser", "erase", "pen", "pen"];
const GESTURES: [&str; 9] = ["on", "off", "move", "down", "lift", "outline", "copy", "cut", "paste"];
const COLOURS: [&str; 5] = ["red", "#00ff0080", "yellow", "black", "#fff"];

/// How a case's commands are made.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Coordinates near the buffer, relative points and speeds included.
    Near,
    /// Coordinates and sizes far outside the buffer.
    Wild,
    /// Through the core decoder, including relative points and speed.
    Wire,
}

/// A random command the decoder accepts, with absolute points shifted by `shift`.
fn command(rng: &mut Rng, shift: f32, mode: Mode) -> Owned {
    let wild = mode == Mode::Wild;
    match rng.below(20) {
        0 => return Owned::Clear,
        1 => {
            return Owned::Angle(
                Point::new(rng.range(-20.0, 70.0) + shift, rng.range(-20.0, 70.0) + shift),
                f64::from(rng.range(-720.0, 720.0)),
            );
        }
        _ => {}
    }
    let tool = rng.pick(&TOOLS);
    let gesture = match tool {
        "bg" => Some(rng.pick(&GESTURES[..5])),
        "selection" => Some(rng.pick(&["stroke", "outline", "copy", "cut", "paste"])),
        "text1" => None,
        _ => Some(rng.pick(&["stroke", "hold", "lift"])),
    };
    let n = rng.below(7);
    let points = (0..n)
        .map(|_| {
            let (lim, rel) = match mode {
                Mode::Wild => (1.0e7, 0),
                Mode::Wire | Mode::Near => (70.0, rng.below(3)),
            };
            let p = Point::new(rng.range(-lim / 3.0, lim), rng.range(-lim / 3.0, lim));
            if rel == 0 {
                Pt::Abs(Point::new(if mode == Mode::Wire { p.x.abs() } else { p.x } + shift, p.y + shift))
            } else {
                Pt::Rel(Point::new(p.x / 4.0, p.y / 4.0))
            }
        })
        .collect();
    let size = (rng.below(3) > 0).then(|| f64::from(if wild { rng.range(0.001, 3000.0) } else { rng.range(0.3, 30.0) }));
    let speed = (rng.below(4) == 0).then(|| f64::from(rng.range(0.5, 400.0)));
    let text = (tool == "text1")
        .then(|| ["Hi!", "a\nb \u{00e9}", "", "Wrote red \u{2192} RED"][usize::try_from(rng.below(4)).unwrap()].to_string());
    Owned::Ink(OwnedInk {
        tool: tool.into(),
        gesture: gesture.map(String::from),
        points,
        color: (rng.below(2) == 0).then(|| rng.pick(&COLOURS).to_string()),
        size,
        text,
        speed,
    })
}

/// Gives every tool an absolute last point, so relative points never start from the (unshifted)
/// origin.
fn prime(scene: &mut Scene, shift: f32) {
    let at = format!("{},{}", 5.0 + shift, 5.0 + shift);
    for tool in ["text1", "pen", "pen2", "pen5", "pen7", "eraser", "selection"] {
        scene.apply(&ink(tool, &[&at]).done().as_command()).unwrap();
    }
    scene.apply(&ink("bg", &[&at]).gesture("move").done().as_command()).unwrap();
}

/// Applies the case's commands with absolute points shifted by `shift` and renders at the end.
/// The render's work is checked against the scene's estimate and the frame budget.
fn run_case(seed: u64, shift: f32, mode: Mode, w: u32, h: u32) -> Rgba {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut scene = Scene::default();
    prime(&mut scene, shift);
    let n = rng.below(30);
    for i in 0..n {
        let mut c = command(&mut rng, shift, mode);
        if mode == Mode::Wire {
            c = support::wire::through_decoder(&c);
        }
        match scene.apply(&c.as_command()) {
            Ok(_) | Err(InkError::TooMuchInk | InkError::MissingSelection | InkError::EmptyClipboard) => {}
            Err(e) => panic!("seed {seed} command {i} {c:?}: {e}"),
        }
        if matches!(c, Owned::Clear) {
            prime(&mut scene, shift);
        }
        scene.advance(Duration::from_millis(rng.below(400) * i));
    }
    let mut img = Rgba::new(w, h).unwrap();
    let work = render(&scene, &mut img);
    assert!(work <= scene.work() && scene.work() <= FRAME_WORK, "seed {seed}: work {work}, estimate {}", scene.work());
    img
}

fn premultiplied(img: &Rgba) -> bool {
    img.data().as_chunks::<4>().0.iter().all(|[r, g, b, a]| r <= a && g <= a && b <= a)
}

#[test]
fn render_never_panics_and_stays_in_the_buffer() {
    for seed in 0..300u64 {
        let (w, h) = (u32::try_from(seed % 41).unwrap(), u32::try_from((seed * 7) % 37).unwrap());
        let img = run_case(seed, 0.0, if seed % 3 == 0 { Mode::Wild } else { Mode::Near }, w, h);
        assert_eq!(img.data().len(), w as usize * h as usize * 4);
        assert!(premultiplied(&img), "seed {seed}");
    }
}

/// The same scene rendered into a buffer with a margin `M` on every side, shifted by `M`, has the
/// small render as its centre and nothing else: clipping wrote no pixel twice, wrapped no row, and
/// dropped nothing inside the buffer.
#[test]
fn clipping_matches_a_larger_buffer() {
    clipping_case(Mode::Near);
}

/// The same, with every command sent through the core's decoder first.
#[test]
fn clipping_matches_a_larger_buffer_through_the_decoder() {
    clipping_case(Mode::Wire);
}

fn clipping_case(mode: Mode) {
    const M: u32 = 64;
    #[allow(clippy::cast_precision_loss)]
    let shift = M as f32;
    for seed in 0..120u64 {
        let (w, h) = (16 + u32::try_from(seed % 33).unwrap(), 12 + u32::try_from((seed * 5) % 29).unwrap());
        let small = run_case(seed, 0.0, mode, w, h);
        let big = run_case(seed, shift, mode, w + 2 * M, h + 2 * M);
        for y in 0..h {
            for x in 0..w {
                let (a, b) = (small.pixel(x, y), big.pixel(x + M, y + M));
                assert!(a.iter().zip(&b).all(|(p, q)| p.abs_diff(*q) <= 3), "seed {seed} at {x},{y}: {a:?} vs {b:?}");
            }
        }
    }
}

/// A snapshot mismatch directory is made fresh: a candidate already there is skipped, never reused.
#[test]
fn a_mismatch_directory_is_never_reused() {
    let base = support::fresh_dir(std::path::Path::new(env!("CARGO_TARGET_TMPDIR")), &format!("fresh-dir-test-{}", std::process::id()));
    std::fs::create_dir(base.join("run-0")).unwrap();
    assert_eq!(support::fresh_dir(&base, "run"), base.join("run-1"));
    assert_eq!(support::fresh_dir(&base, "run"), base.join("run-2"));
    std::fs::remove_dir_all(&base).unwrap();
}
