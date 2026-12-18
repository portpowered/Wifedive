//! G1: the selection copies, cuts and pastes the composited ink, clipped to its outline.
#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

mod support;

use portos_skydive_overlay::scene::{FRAME_WORK, ROW_WORK};
use portos_skydive_overlay::{InkError, Rgba, Scene, render};
use support::{Owned, ink, snapshot};

const W: u32 = 120;
const H: u32 = 80;

fn draw(cmds: &[Owned]) -> (Scene, Rgba) {
    let mut scene = Scene::default();
    for c in cmds {
        scene.apply(&c.as_command()).unwrap_or_else(|e| panic!("{c:?}: {e}"));
    }
    let mut img = Rgba::new(W, H).unwrap();
    render(&scene, &mut img);
    (scene, img)
}

/// Pixels of `a` and `b` in `x0..x1 × y0..y1` match, `b` read `dx`, `dy` further on. Blocks stay
/// 3 px inside an outline, which the paste moves and draws over the copy's edge.
fn same_block(a: &Rgba, b: &Rgba, (x0, y0, x1, y1): (u32, u32, u32, u32), (dx, dy): (u32, u32)) {
    for y in y0..y1 {
        for x in x0..x1 {
            assert_eq!(a.pixel(x, y), b.pixel(x + dx, y + dy), "at {x},{y} (+{dx},{dy})");
        }
    }
}

fn zigzag() -> Owned {
    ink("pen", &["12,40", "20,14", "28,40", "36,14"]).color("green").size(3.0).done()
}

#[test]
fn selection_copy_and_paste() {
    let (scene, img) = draw(&[
        zigzag(),
        ink("selection", &["6,8", "42,46"]).done(),
        ink("selection", &[]).gesture("copy").done(),
        ink("selection", &["52,8"]).gesture("paste").done(),
    ]);
    assert!(scene.clipboard_size().is_some());
    assert_eq!(scene.stroke_count(), 2, "the stroke and the pasted copy");
    same_block(&img, &img, (9, 11, 39, 43), (46, 0));
    snapshot("selection-copy-paste", &img);
}

#[test]
fn selection_cut_removes_the_ink() {
    let (scene, img) = draw(&[
        ink("pen", &["12,20", "30,20"]).done(),
        ink("pen2", &["70,20", "90,20"]).done(),
        ink("selection", &["6,8", "42,46"]).gesture("outline").done(),
        ink("selection", &[]).gesture("cut").done(),
    ]);
    assert_eq!(scene.stroke_count(), 1, "the stroke wholly inside goes; no cut item is needed");
    assert_eq!(img.pixel(20, 20), [0; 4]);
    assert_eq!(img.pixel(80, 20)[3], 255);
}

/// Two pastes of one copy land where each point says: the copy's source never moves.
#[test]
fn repeated_paste_uses_the_copys_own_origin() {
    let (_, img) = draw(&[
        zigzag(),
        ink("selection", &["6,8", "42,46"]).done(),
        ink("selection", &[]).gesture("copy").done(),
        ink("selection", &["50,8"]).gesture("paste").done(),
        ink("selection", &["84,36"]).gesture("paste").done(),
    ]);
    let (_, want) = draw(&[zigzag()]);
    same_block(&want, &img, (9, 11, 37, 43), (44, 0));
    // The second paste is offset (78, 28) from the source, not from the first paste.
    same_block(&want, &img, (9, 11, 39, 43), (78, 28));
}

/// A stroke crossing the outline: a cut clears only the part inside it, and the copy holds only
/// that part.
#[test]
fn a_cut_takes_only_the_part_of_a_stroke_inside_the_outline() {
    let line = ink("pen", &["10,20", "70,20"]).color("blue").size(6.0).done();
    let (_, before) = draw(std::slice::from_ref(&line));
    let (scene, img) = draw(&[
        line,
        ink("selection", &["0,0", "40,40"]).done(),
        ink("selection", &[]).gesture("cut").done(),
        ink("selection", &["0,50"]).gesture("paste").done(),
    ]);
    for y in 0..40 {
        for x in 0..W {
            let want = if x < 40 { [0; 4] } else { before.pixel(x, y) };
            assert_eq!(img.pixel(x, y), want, "at {x},{y}: cleared inside, untouched outside");
        }
    }
    // The paste, 50 px down, has the inside part and nothing past the outline's edge.
    same_block(&before, &img, (3, 3, 37, 30), (0, 50));
    assert_eq!(img.pixel(55, 70), [0; 4], "the outside part was not copied");
    assert_eq!(scene.groups().len(), 2, "the cut stroke keeps its group for what is left; the paste is new");
}

/// What the eraser took out stays out of a copy.
#[test]
fn a_copy_keeps_the_eraser_gap() {
    let (scene, img) = draw(&[
        ink("pen", &["10,20", "50,20"]).color("black").size(8.0).done(),
        ink("eraser", &["30,10", "30,30"]).size(10.0).done(),
        ink("selection", &["4,4", "56,36"]).done(),
        ink("selection", &[]).gesture("copy").done(),
        ink("selection", &["4,44"]).gesture("paste").done(),
    ]);
    assert_eq!(img.pixel(30, 20), [0; 4], "the gap");
    assert_eq!(img.pixel(30, 60), [0; 4], "the gap, pasted");
    assert_eq!(img.pixel(15, 60), [0, 0, 0, 255], "the ink, pasted");
    same_block(&img, &img, (8, 8, 52, 32), (0, 40));
    assert_eq!(scene.clipboard_size(), Some((50, 10)), "the copy is the ink inside the outline: the stroke's box");
}

/// A concave outline: a stroke under its notch is not taken.
#[test]
fn a_concave_outline_cuts_inside_its_notch_only() {
    let notch = ["0,0", "60,0", "60,60", "40,60", "40,20", "20,20", "20,60", "0,60"];
    let (_, img) = draw(&[
        ink("pen", &["10,40", "50,40"]).color("red").size(4.0).done(),
        ink("selection", &notch).done(),
        ink("selection", &[]).gesture("cut").done(),
    ]);
    assert_eq!(img.pixel(10, 40), [0; 4], "in the left arm: cut");
    assert_eq!(img.pixel(30, 40), [255, 0, 0, 255], "in the notch: kept");
    assert_eq!(img.pixel(50, 40), [0; 4], "in the right arm: cut");
}

fn apply_all(scene: &mut Scene, cmds: &[Owned]) {
    for c in cmds {
        scene.apply(&c.as_command()).unwrap_or_else(|e| panic!("{c:?}: {e}"));
    }
}

/// A cut through more than a copy keeps (4096 × 2160 > `MAX_CLIP_PIXELS`) takes only the part the
/// copy keeps: ink past it stays where it was, and a paste in place puts back what was taken.
#[test]
fn an_oversized_cut_leaves_the_ink_the_copy_cannot_keep() {
    let mut scene = Scene::default();
    apply_all(
        &mut scene,
        &[
            ink("pen", &["2,2"]).size(4.0).done(),
            ink("pen2", &["4094,2158"]).size(4.0).done(),
            ink("selection", &["0,0", "4096,2160"]).done(),
            ink("selection", &[]).gesture("cut").done(),
        ],
    );
    assert_eq!(scene.clipboard_size(), Some((4096, 2048)), "the copy keeps the top 2048 rows");
    let mut img = Rgba::new(4096, 2160).unwrap();
    render(&scene, &mut img);
    assert_eq!(img.pixel(2, 2)[3], 0, "the kept part is cut");
    assert_eq!(img.pixel(4094, 2158)[3], 255, "ink past the copy survives the cut");
    apply_all(&mut scene, &[ink("selection", &[]).gesture("paste").done()]);
    render(&scene, &mut img);
    assert_eq!((img.pixel(2, 2)[3], img.pixel(4094, 2158)[3]), (255, 255), "the paste puts back what the cut took");
}

/// A copy of part of text at a fractional origin (drawn from x = 11) through an outline starting at
/// x = 12 pastes exactly the pixels the text showed there.
#[test]
fn a_copy_of_part_of_fractional_text_pastes_its_exact_pixels() {
    let text = ink("text1", &["10.5,20"]).text("Hello").size(24.0).done();
    let (_, want) = draw(std::slice::from_ref(&text));
    let (_, img) = draw(&[
        text,
        ink("selection", &["12,10", "60,40"]).done(),
        ink("selection", &[]).gesture("copy").done(),
        ink("selection", &["12,44"]).gesture("paste").done(),
    ]);
    assert!((15..57).any(|x| (13..37).any(|y| want.pixel(x, y)[3] > 0)), "the block holds text");
    same_block(&want, &img, (15, 13, 57, 37), (0, 34));
}

/// The work of one outline alone.
fn outline_work(pts: &[&str]) -> u64 {
    let mut probe = Scene::default();
    apply_all(&mut probe, &[ink("selection", pts).done()]);
    probe.work() - ROW_WORK
}

/// A paste admitted beside its own outline keeps its group, even when the outline it replaces
/// costs so much that the two together would not fit.
#[test]
fn a_paste_over_a_costly_outline_keeps_its_group() {
    let mut scene = Scene::default();
    apply_all(
        &mut scene,
        &[
            ink("pen", &["1000,1000"]).size(1990.0).done(),
            ink("selection", &["0,0", "2000,2000"]).done(),
            ink("selection", &[]).gesture("copy").done(),
        ],
    );
    let (w, h) = scene.clipboard_size().unwrap();
    let paste = u64::from(w) * u64::from(h);
    let small = outline_work(&["0,0", "2000,2000"]);
    let room = FRAME_WORK - ROW_WORK - (1 << 13);
    // A zigzag outline whose work leaves room for the paste beside the small outline only.
    let mut costly = None;
    let mut amp = 1000.0f64;
    while costly.is_none() && amp < 1e7 {
        let pts: Vec<String> = (0..64).map(|i| format!("{},{}", if i % 2 == 0 { 0.0 } else { amp.round() }, i * 4)).collect();
        let pts: Vec<&str> = pts.iter().map(String::as_str).collect();
        let work = outline_work(&pts);
        if work + paste > room && work <= room && small + paste <= room {
            costly = Some(pts.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        }
        amp *= 1.05;
    }
    let costly = costly.expect("an outline in the window");
    let costly: Vec<&str> = costly.iter().map(String::as_str).collect();
    apply_all(&mut scene, &[ink("selection", &costly).done()]);
    let id = scene.apply(&ink("selection", &["100,2100"]).gesture("paste").done().as_command()).unwrap().expect("the paste is a group");
    assert!(scene.group_bounds(id).is_some(), "the group the paste returned is still there");
    let mut img = Rgba::new(2200, 4200).unwrap();
    render(&scene, &mut img);
    assert_eq!(img.pixel(1100, 3100)[3], 255, "the pasted disc shows");
}

/// The review's case: an oversized cut whose cut item would push the scene over the budget would
/// drop the oldest ink, a dot below the copy's 2048 rows that no paste could put back. The cut is
/// refused before anything changes, the copy included.
#[test]
fn an_oversized_cut_that_would_drop_older_ink_is_refused() {
    let mut scene = Scene::default();
    apply_all(&mut scene, &[ink("pen", &["100,2110"]).size(4.0).done()]);
    let dot = scene.groups()[0].0;
    for y in ["400", "1000", "1600"] {
        apply_all(&mut scene, &[ink("pen2", &[&format!("0,{y}"), &format!("4096,{y}")]).size(1024.0).done()]);
    }
    apply_all(&mut scene, &[ink("selection", &["0,0", "4096,2160"]).done()]);
    assert_eq!((scene.stroke_count(), scene.counters().dropped), (4, 0), "everything fits before the cut");
    let cut = ink("selection", &[]).gesture("cut").done();
    assert_eq!(scene.apply(&cut.as_command()), Err(InkError::TooMuchInk));
    assert_eq!((scene.stroke_count(), scene.counters().dropped), (4, 0), "no ink was dropped or cut");
    assert!(scene.group_bounds(dot).is_some(), "the old dot is still there");
    assert_eq!(scene.clipboard_size(), None, "the refused cut copied nothing");
}
