//! `text1` labels write themselves in ([`portos_skydive_overlay::reveal`]): left to right, line by
//! line, behind a soft edge, on a rounded background that grows with the text; on the scene's own
//! clock, so every frame here is exact. A finished label draws exactly as one drawn at once, and
//! the scene stops asking for frames. With animations off a label shows at once.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

mod support;

use std::time::Duration;

use portos_skydive_overlay::reveal::{self, MAX_TIME, MIN_TIME};
use portos_skydive_overlay::{BitmapFont, Glyphs, Rgba, Scene, render};
use support::{Owned, ink, snapshot};

const W: u32 = 200;
const H: u32 = 64;
const SIZE: f64 = 16.0;
const RATE: f64 = reveal::RATE;

fn label(text: &str) -> Owned {
    ink("text1", &["6,6"]).color("black").size(SIZE).text(text).done()
}

fn white_bg() -> Owned {
    ink("bg", &[]).gesture("on").color("white").done()
}

fn scene(rate: Option<f64>, cmds: &[Owned]) -> Scene {
    let mut scene = Scene::new(BitmapFont);
    scene.set_text_reveal(rate);
    for c in cmds {
        scene.apply(&c.as_command()).unwrap_or_else(|e| panic!("{c:?}: {e}"));
    }
    scene
}

fn image(scene: &Scene) -> Rgba {
    let mut img = Rgba::new(W, H).unwrap();
    render(scene, &mut img);
    img
}

/// The label drawn with no animation.
fn at_once(cmds: &[Owned]) -> Rgba {
    image(&scene(None, cmds))
}

/// Every frame the scene asks for, from the label's start to its end: (time, image).
fn frames(scene: &mut Scene) -> Vec<(Duration, Rgba)> {
    let mut out = vec![(scene.now(), image(scene))];
    while let Some(due) = scene.next_due() {
        assert!(out.len() < 1000, "the label never finished");
        scene.advance(due);
        out.push((due, image(scene)));
    }
    out
}

fn alpha(img: &Rgba, x: u32, y: u32) -> u8 {
    img.pixel(x, y)[3]
}

/// The columns with anything drawn, in rows `rows`.
fn columns(img: &Rgba, rows: std::ops::Range<u32>) -> Vec<u32> {
    (0..W).filter(|&x| rows.clone().any(|y| alpha(img, x, y) > 0)).collect()
}

/// The rightmost column with a glyph pixel (darker than the white background) in rows `rows`.
fn ink_right(img: &Rgba, rows: std::ops::Range<u32>) -> Option<u32> {
    (0..W).rev().find(|&x| rows.clone().any(|y| img.pixel(x, y)[0] < u8::MAX && alpha(img, x, y) == u8::MAX))
}

#[test]
fn a_label_writes_in_left_to_right_and_ends_exactly_as_drawn_at_once() {
    let cmds = [label("Hello, written in")];
    let mut s = scene(Some(RATE), &cmds);
    let all = frames(&mut s);
    let (first, last) = (&all[0].1, &all[all.len() - 1].1);
    assert!(first.data().iter().all(|&v| v == 0), "nothing shows at t = 0");
    let mid = &all[all.len() / 2].1;
    let (shown, whole) = (columns(mid, 0..H).len(), columns(last, 0..H).len());
    assert!(shown > 0 && shown < whole, "half way some columns show: {shown} of {whole}");
    assert_eq!(last, &at_once(&cmds), "the end frame is the label drawn at once");
    assert_eq!(s.next_due(), None, "no frame is due once it finished");
    for pair in all.windows(2) {
        let (a, b) = (&pair[0].1, &pair[1].1);
        assert!(a.data().iter().zip(b.data()).all(|(x, y)| x <= y), "a pixel never fades while writing in");
        assert!(columns(a, 0..H).len() <= columns(b, 0..H).len(), "the written columns only grow");
    }
    let took = all[all.len() - 1].0;
    assert!((MIN_TIME..=MAX_TIME).contains(&took), "{took:?}");
}

#[test]
fn the_edge_is_soft() {
    let mut s = scene(Some(RATE), &[label("HHHHHHHHHHHH")]);
    let all = frames(&mut s);
    let partial = all.iter().any(|(_, img)| img.data().chunks(4).any(|p| p[3] > 0 && p[3] < u8::MAX / 2));
    assert!(partial, "some frame shows a glyph pixel part-way in");
}

#[test]
fn lines_are_written_one_after_the_other() {
    let cmds = [label("first line\nsecond")];
    let line = BitmapFont.render("first line\nsecond", SIZE as f32).lines();
    let (one, two) = (6 + line[0].top..6 + line[0].bottom, 6 + line[1].top..6 + line[1].bottom);
    let whole = at_once(&cmds);
    let mut s = scene(Some(RATE), &cmds);
    let mut second_started = false;
    for (t, img) in frames(&mut s) {
        if !columns(&img, two.clone()).is_empty() {
            second_started = true;
            let first_done = (0..W).all(|x| one.clone().all(|y| img.pixel(x, y) == whole.pixel(x, y)));
            assert!(first_done, "{t:?}: the second line started before the first was whole");
        }
    }
    assert!(second_started);
}

#[test]
fn the_background_grows_with_the_text_and_is_rounded() {
    let cmds = [white_bg(), label("HHHHHHHHHHHH")];
    let mask = BitmapFont.render("HHHHHHHHHHHH", SIZE as f32);
    let pad = reveal::pad(&mask);
    // Ahead of the last inked column by at most: the padding, the soft edge, and a letter's gap.
    let slack = pad + (SIZE as f32 * reveal::FEATHER).ceil() as u32 + 3;
    let rows = 0..H;
    let mut s = scene(Some(RATE), &cmds);
    let all = frames(&mut s);
    let start = columns(&all[0].1, rows.clone());
    assert!(!start.is_empty() && start.len() as u32 <= 2 * pad + 1, "it starts as a small rounded nub: {start:?}");
    let mut last_right = 0;
    for (t, img) in &all[1..] {
        let bg_right = *columns(img, rows.clone()).last().unwrap();
        assert!(bg_right >= last_right, "{t:?}: the background only grows");
        last_right = bg_right;
        if let Some(text) = ink_right(img, rows.clone()) {
            assert!(bg_right <= text + slack, "{t:?}: the background at {bg_right} runs ahead of the text at {text}");
        }
    }
    let end = &all[all.len() - 1].1;
    assert_eq!(end, &at_once(&cmds));
    // Rounded: the plate's corner pixel is not fully covered, the middle of its edge is.
    let (left, top) = (6 - pad, 6 - pad);
    assert!(alpha(end, left, top) < u8::MAX, "the corner is cut round");
    assert_eq!(alpha(end, left, 6 + mask.height() / 2), u8::MAX, "the side is straight");
}

#[test]
fn a_mid_reveal_frame_matches_its_snapshot() {
    let yellow = ink("bg", &[]).gesture("on").color("yellow").done();
    let mut s =
        scene(Some(RATE), &[yellow, label("Written in"), ink("text1", &["6,30"]).color("red").size(SIZE).text("two\nlines").done()]);
    s.advance(Duration::from_millis(30));
    snapshot("text1-reveal-mid", &image(&s));
}

#[test]
fn with_animations_off_a_label_shows_at_once() {
    let cmds = [white_bg(), label("Hello")];
    let s = scene(None, &cmds);
    assert_eq!(s.next_due(), None);
    let default = {
        let mut d = Scene::new(BitmapFont);
        for c in &cmds {
            d.apply(&c.as_command()).unwrap();
        }
        image(&d)
    };
    assert_eq!(image(&s), default, "a scene animates labels only when told to");
}

#[test]
fn the_default_time_is_kept_within_its_bounds_and_a_speed_is_honoured() {
    let end = |cmd: Owned| frames(&mut scene(Some(RATE), &[cmd])).last().unwrap().0;
    let near = |a: Duration, b: Duration| a.abs_diff(b) <= Duration::from_micros(1);
    assert!(near(end(label("a")), MIN_TIME), "a short label still takes the least time");
    let long = "W".repeat(60);
    assert!(near(end(label(&long)), MAX_TIME), "a long one no more than the most");
    let mask = BitmapFont.render("speed", SIZE as f32);
    let took = end(ink("text1", &["6,6"]).size(SIZE).text("speed").speed(50.0).done());
    let want = Duration::from_secs_f64(reveal::length(&mask) / 50.0);
    assert!(took.abs_diff(want) <= Duration::from_millis(1), "its own speed: {took:?} vs {want:?}");
}

#[test]
fn a_label_replaced_mid_reveal_leaves_only_the_new_one() {
    let mut s = scene(Some(RATE), &[white_bg(), label("the first label")]);
    let bounds = s.groups();
    s.advance(Duration::from_millis(60));
    assert_eq!(s.groups(), bounds, "a label's bounds are the whole label from the start");
    s.apply(&label("replaced").as_command()).unwrap();
    assert_eq!(s.stroke_count(), 1, "the first label is gone");
    let last = frames(&mut s).pop().unwrap().1;
    assert_eq!(last, at_once(&[white_bg(), label("replaced")]), "nothing of the first is left");
    assert_eq!(s.next_due(), None);
}
