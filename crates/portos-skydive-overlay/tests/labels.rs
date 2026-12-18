//! `text1` labels in every colour the model can name, on every label background (`bg on`), at
//! every size, in both faces: the built-in bitmap face and Manrope, which the window draws with.
#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

mod support;

use portos_skydive_overlay::scene::MAX_TEXT_SIZE;
use portos_skydive_overlay::{BitmapFont, Color, Glyphs, Manrope, Rgba, Scene, render};
use support::{Owned, ink};

/// The server's effective `ink` palette (plan §2.2), the extra CSS names, and hex forms with and
/// without alpha.
const COLOURS: [&str; 20] = [
    "black",
    "blue",
    "cyan",
    "gray",
    "green",
    "orange",
    "primary",
    "purple",
    "red",
    "secondary",
    "white",
    "yellow",
    "pink",
    "grey",
    "magenta",
    "brown",
    "#f00",
    "#00ff00",
    "#0000ff80",
    "#3c3c4399",
];
const SIZE: f64 = 24.0;
const W: u32 = 64;
const H: u32 = 48;

fn draw<G: Glyphs>(glyphs: G, cmds: &[Owned]) -> Rgba {
    let mut scene = Scene::new(glyphs);
    for c in cmds {
        scene.apply(&c.as_command()).unwrap_or_else(|e| panic!("{c:?}: {e}"));
    }
    let mut img = Rgba::new(W, H).unwrap();
    render(&scene, &mut img);
    img
}

fn label(colour: &str, background: Option<&str>, size: f64) -> Vec<Owned> {
    let mut cmds = Vec::new();
    if let Some(bg) = background {
        cmds.push(ink("bg", &[]).gesture("on").color(bg).done());
    }
    cmds.push(ink("text1", &["4,4"]).color(colour).size(size).text("H").done());
    cmds
}

/// A fully covered glyph pixel and a background-only pixel inside the label, found by drawing
/// black on opaque white.
fn probe<G: Glyphs>(glyphs: G) -> ((u32, u32), (u32, u32)) {
    let img = draw(glyphs, &label("black", Some("white"), SIZE));
    let find = |want: [u8; 4]| (0..H).flat_map(|y| (0..W).map(move |x| (x, y))).find(|&(x, y)| img.pixel(x, y) == want);
    (find([0, 0, 0, 255]).expect("a fully covered pixel"), find([255; 4]).expect("a background pixel"))
}

fn premul(name: &str) -> [f32; 4] {
    Color::parse(name).unwrap_or_else(|| panic!("{name} parses")).premul(1.0)
}

fn over(src: [f32; 4], dst: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|i| src[i] + dst[i] * (1.0 - src[3]))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn assert_px(img: &Rgba, (x, y): (u32, u32), want: [f32; 4], what: &str) {
    let got = img.pixel(x, y);
    let want = want.map(|v| (v * 255.0).round() as u8);
    assert!(got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 1), "{what} at {x},{y}: got {got:?}, want {want:?}");
}

fn every_colour_on_every_background<G: Glyphs + Clone>(glyphs: &G, face: &str) {
    let (glyph, plate) = probe(glyphs.clone());
    for text in COLOURS {
        for background in std::iter::once(None).chain(COLOURS.iter().copied().map(Some)) {
            let img = draw(glyphs.clone(), &label(text, background, SIZE));
            let under = background.map_or([0.0; 4], premul);
            let what = format!("{face}: {text} on {background:?}");
            assert_px(&img, glyph, over(premul(text), under), &format!("{what}, glyph"));
            assert_px(&img, plate, under, &format!("{what}, background"));
        }
    }
}

#[test]
fn every_label_colour_draws_on_every_background_in_the_bitmap_face() {
    every_colour_on_every_background(&BitmapFont, "bitmap");
}

#[test]
fn every_label_colour_draws_on_every_background_in_manrope() {
    let manrope = Manrope::default();
    assert!(manrope.loaded());
    every_colour_on_every_background(&manrope, "manrope");
}

#[test]
fn a_label_background_lasts_until_bg_off() {
    let (glyph, plate) = probe(BitmapFont);
    let cmds = [
        ink("bg", &[]).gesture("on").color("cyan").done(),
        ink("text1", &["4,4"]).color("red").size(SIZE).text("H").done(),
        ink("bg", &[]).gesture("off").done(),
    ];
    let img = draw(BitmapFont, &cmds);
    assert_px(&img, plate, premul("cyan"), "the label drawn while on keeps its background");
    let mut later = cmds.to_vec();
    later.push(ink("text1", &["4,4"]).color("red").size(SIZE).text("H").done());
    let img = draw(BitmapFont, &later);
    assert_px(&img, glyph, premul("red"), "a label after off");
    assert_px(&img, plate, [0.0; 4], "written over the earlier label, it replaced it, background and all");
    let img = draw(BitmapFont, &[ink("bg", &[]).gesture("on").done(), ink("text1", &["4,4"]).size(SIZE).text("H").done()]);
    assert_px(&img, plate, premul("yellow"), "bg on with no colour is yellow");
    assert_px(&img, glyph, premul("black"), "text1 with no colour is black");
}

/// The rows the label's ink covers.
fn rows(img: &Rgba) -> u32 {
    let (w, h) = (img.width(), img.height());
    u32::try_from((0..h).filter(|&y| (0..w).any(|x| img.pixel(x, y)[3] > 0)).count()).unwrap()
}

fn sized<G: Glyphs>(glyphs: G, size: f64) -> Rgba {
    let mut scene = Scene::new(glyphs);
    scene.apply(&ink("text1", &["0,0"]).color("blue").size(size).text("H").done().as_command()).unwrap();
    let mut img = Rgba::new(800, 800).unwrap();
    render(&scene, &mut img);
    img
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn sizes_scale<G: Glyphs + Clone>(glyphs: &G, face: &str) {
    let mut last = 0;
    for size in [2.0, 6.0, 11.9, 16.0, 24.0, 48.0, 96.0, 200.0, 512.0] {
        let tall = rows(&sized(glyphs.clone(), size));
        assert!(tall > last || size < 6.0 && tall >= last, "{face}: size {size} is {tall} rows, not taller than {last}");
        assert!(f64::from(tall) <= size + 2.0, "{face}: size {size} is {tall} rows");
        if size >= 6.0 {
            assert!(f64::from(tall) >= size * 0.5, "{face}: size {size} is only {tall} rows");
        }
        last = tall;
    }
    let max = f64::from(MAX_TEXT_SIZE);
    assert_eq!(rows(&sized(glyphs.clone(), max * 2.0)), rows(&sized(glyphs.clone(), max)), "{face}: sizes past the cap clamp");
    for bad in [0.0, -4.0, f64::NAN, f64::INFINITY] {
        let mut scene = Scene::new(glyphs.clone());
        let refused = scene.apply(&ink("text1", &["0,0"]).size(bad).text("H").done().as_command());
        assert!(refused.is_err(), "{face}: size {bad} is refused, and the tool keeps its last size");
    }
}

#[test]
fn label_sizes_scale_and_clamp_in_both_faces() {
    sizes_scale(&BitmapFont, "bitmap");
    sizes_scale(&Manrope::default(), "manrope");
}
