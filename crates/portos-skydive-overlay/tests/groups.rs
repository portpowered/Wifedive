//! G1: ink groups: ink drawn in about the same place is one group, closable on its own, with
//! stable ids and bounds; a label written over a label replaces it.
#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;

use portos_skydive_overlay::scene::MAX_STROKES;
use portos_skydive_overlay::{Bounds, GroupId, Point, Rgba, Scene, render};
use support::{Owned, ink};

/// Applies the commands and returns the groups they drew into, in order.
fn apply_all(scene: &mut Scene, cmds: &[Owned]) -> Vec<GroupId> {
    cmds.iter().filter_map(|c| scene.apply(&c.as_command()).unwrap_or_else(|e| panic!("{c:?}: {e}"))).collect()
}

fn image(scene: &Scene) -> Rgba {
    let mut img = Rgba::new(120, 80).unwrap();
    render(scene, &mut img);
    img
}

#[test]
fn highlighter_strokes_use_the_resolved_opacity_on_the_offscreen_surface() {
    let mut scene = Scene::default();
    let points = &["10,20", "30,40"];
    for (cmd, visible) in [
        (ink("bg", points).gesture("down").color("#ff000000").done(), false),
        (ink("bg", points).gesture("move").done(), false),
        (ink("bg", points).gesture("stroke").color("#ff000001").done(), false),
        (ink("bg", points).gesture("stroke").color("red").done(), true),
    ] {
        let id = scene.apply(&cmd.as_command()).unwrap().unwrap();
        assert_eq!(scene.is_ink_stroke(id), visible);
        assert_eq!(image(&scene).data().iter().any(|&byte| byte != 0), visible);
    }
}

/// Apart enough that [`drawing`]s at this spacing are separate groups.
const APART: f32 = 200.0;

/// One drawing of five overlapping commands (with a `lift` that draws nothing), `dx` to the right,
/// with explicit colours and absolute points so dropping another drawing changes nothing of its
/// style or position.
fn drawing(dx: f32) -> Vec<Owned> {
    let p = |x: f32, y: f32| format!("{},{y}", x + dx);
    vec![
        ink("pen", &[p(10.0, 40.0).as_str(), p(110.0, 40.0).as_str()]).color("blue").size(6.0).done(),
        ink("bg", &[p(20.0, 30.0).as_str(), p(100.0, 50.0).as_str()]).gesture("down").color("yellow").size(20.0).done(),
        ink("bg", &[]).gesture("lift").done(),
        ink("text1", &[p(30.0, 10.0).as_str()]).color("black").text("Close me").done(),
        ink("eraser", &[p(60.0, 20.0).as_str(), p(60.0, 60.0).as_str()]).size(10.0).done(),
        ink("pen4", &[p(15.0, 70.0).as_str(), p(105.0, 20.0).as_str()]).color("#ff8800").size(3.0).done(),
    ]
}

fn wide(scene: &Scene) -> Rgba {
    let mut img = Rgba::new(520, 80).unwrap();
    render(scene, &mut img);
    img
}

#[test]
fn removing_one_group_leaves_the_others_pixel_identical() {
    let drawings: Vec<Vec<Owned>> = (0..3u8).map(|i| drawing(f32::from(i) * APART)).collect();
    for k in 0..drawings.len() {
        let mut full = Scene::default();
        let mut ids = Vec::new();
        for d in &drawings {
            let drew: BTreeSet<GroupId> = apply_all(&mut full, d).into_iter().collect();
            assert_eq!(drew.len(), 1, "one group for one drawing's overlapping commands: {d:?}");
            ids.extend(drew);
        }
        assert_eq!(full.groups().len(), drawings.len());
        assert!(full.remove_group(ids[k]));
        assert!(!full.remove_group(ids[k]), "already closed");

        let mut without = Scene::default();
        for (_, d) in drawings.iter().enumerate().filter(|(i, _)| *i != k) {
            apply_all(&mut without, d);
        }
        assert!(wide(&full) == wide(&without), "removing drawing {k} changed the rest");
        assert_eq!(full.groups().len(), drawings.len() - 1);
    }
}

#[test]
fn groups_list_their_bounds() {
    let mut scene = Scene::default();
    let pen = apply_all(&mut scene, &[ink("pen", &["10,20", "30,40"]).size(4.0).done()])[0];
    let text = apply_all(&mut scene, &[ink("text1", &["150,5"]).size(8.0).text("ab").done()])[0];
    // A pen stroke's bounds reach half a pixel past its radius, where its anti-aliasing ends.
    assert_eq!(scene.group_bounds(pen), Some(Bounds { min: Point::new(7.5, 17.5), max: Point::new(32.5, 42.5) }));
    // Two 6×8 cells at size 8.
    assert_eq!(scene.group_bounds(text), Some(Bounds { min: Point::new(150.0, 5.0), max: Point::new(162.0, 13.0) }));
    let listed: Vec<GroupId> = scene.groups().into_iter().map(|(g, _)| g).collect();
    assert_eq!(listed, [pen, text], "oldest first");
}

#[test]
fn commands_that_draw_nothing_open_no_group() {
    let mut scene = Scene::default();
    for c in [
        ink("bg", &[]).gesture("on").done(),
        ink("text1", &["5,5"]).done(),
        ink("selection", &["0,0", "9,9"]).done(),
        ink("selection", &[]).gesture("copy").done(),
        Owned::Angle(Point::new(5.0, 5.0), 30.0),
        Owned::Clear,
    ] {
        assert_eq!(scene.apply(&c.as_command()), Ok(None), "{c:?}");
    }
    assert_eq!(scene.groups(), Vec::new());
}

/// `bg down` and each `bg move` while down are commands of their own, but one line: one group,
/// closed together.
#[test]
fn a_highlighter_gesture_is_one_group() {
    let mut scene = Scene::default();
    let ids = apply_all(
        &mut scene,
        &[
            ink("bg", &["10,20", "40,20"]).gesture("down").color("yellow").size(16.0).done(),
            ink("bg", &["80,50"]).gesture("move").done(),
            ink("bg", &[]).gesture("lift").done(),
        ],
    );
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0], ids[1]);
    assert!(scene.remove_group(ids[0]));
    assert!(image(&scene).data().iter().all(|&b| b == 0), "the whole gesture went");
}

#[test]
fn removing_a_groups_last_stroke_removes_its_bounds() {
    let mut scene = Scene::default();
    let g = apply_all(&mut scene, &[ink("pen", &["10,10", "50,10"]).done()])[0];
    // Fill to the stroke bound: the group's only stroke is the oldest, so it goes first.
    for i in 0..MAX_STROKES - 1 {
        apply_all(&mut scene, &[ink("pen", &[&format!("{},70", i % 100)]).done()]);
    }
    assert!(scene.group_bounds(g).is_some(), "still there at the bound");
    apply_all(&mut scene, &[ink("pen", &["1,70"]).done()]);
    assert_eq!(scene.group_bounds(g), None);
    assert!(scene.groups().iter().all(|(id, _)| *id != g));
    assert!(!scene.remove_group(g));
}

/// Bounds follow the renderer's geometry: a sub-pixel stroke is drawn 1 px wide, and text sits at
/// its origin rounded to whole pixels. Every inked pixel's centre is inside its group's bounds.
#[test]
fn bounds_cover_every_rendered_pixel() {
    for c in [
        ink("pen", &["20.3,20.7", "60.2,40.1"]).size(0.3).done(),
        ink("pen", &["30,30"]).size(0.1).done(),
        ink("text1", &["10.6,5.4"]).text("Hg").size(8.0).done(),
        ink("text1", &["70.5,50.5"]).text("x").done(),
    ] {
        let mut scene = Scene::default();
        let id = apply_all(&mut scene, std::slice::from_ref(&c))[0];
        let b = scene.group_bounds(id).unwrap();
        let img = image(&scene);
        let mut inked = 0;
        for y in 0..img.height() {
            for x in 0..img.width() {
                if img.pixel(x, y)[3] > 0 {
                    inked += 1;
                    #[allow(clippy::cast_precision_loss)]
                    let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
                    assert!(b.min.x <= cx && cx <= b.max.x && b.min.y <= cy && cy <= b.max.y, "{c:?}: {x},{y} outside {b:?}");
                }
            }
        }
        assert!(inked > 0, "{c:?} drew");
    }
}

#[test]
fn a_cut_of_a_groups_only_stroke_removes_its_bounds() {
    let mut scene = Scene::default();
    let g = apply_all(&mut scene, &[ink("pen", &["10,10", "20,20"]).done()])[0];
    apply_all(&mut scene, &[ink("selection", &["0,0", "40,40"]).done(), ink("selection", &[]).gesture("cut").done()]);
    assert_eq!(scene.group_bounds(g), None);
    // The paste is a new group of its own.
    let pasted = apply_all(&mut scene, &[ink("selection", &["60,60"]).gesture("paste").done()]);
    assert!(pasted.len() == 1 && pasted[0] != g);
}

#[test]
fn ids_are_never_reused() {
    let mut scene = Scene::default();
    let mut seen = Vec::new();
    seen.extend(apply_all(&mut scene, &[ink("pen", &["10,10"]).done(), ink("pen2", &["110,10"]).done()]));
    assert!(scene.remove_group(seen[1]));
    seen.extend(apply_all(&mut scene, &[ink("pen", &["210,10"]).done()]));
    // A highlighter whose group was closed mid-gesture continues in a new group.
    let down = apply_all(&mut scene, &[ink("bg", &["310,10"]).gesture("down").done()]);
    assert!(scene.remove_group(down[0]));
    seen.extend(&down);
    seen.extend(apply_all(&mut scene, &[ink("bg", &["410,10"]).gesture("move").done()]));
    apply_all(&mut scene, &[Owned::Clear]);
    seen.extend(apply_all(&mut scene, &[ink("pen", &["4,4"]).done(), ink("text1", &["105,5"]).text("x").done()]));
    let ids: Vec<u64> = seen.iter().map(|g| g.get()).collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "strictly increasing, so never reused: {ids:?}");
}

/// The lines of a note `size` px high and `step` px apart, the first at `(x, y)`.
fn note(x: u32, y: u32, step: u32, lines: &[&str]) -> Vec<Owned> {
    (0u32..).zip(lines).map(|(i, line)| ink("text1", &[format!("{x},{}", y + i * step).as_str()]).size(12.0).text(line).done()).collect()
}

fn scene_of(cmds: &[Owned]) -> (Scene, Vec<GroupId>) {
    let mut scene = Scene::default();
    let ids = apply_all(&mut scene, cmds);
    (scene, ids)
}

/// A note written a line at a time (lines 18 px apart, a blank line before the last), with an
/// underline, is one drawing; a label across the screen is another. One × closes the note whole.
#[test]
fn a_note_is_one_group_and_ink_far_away_another() {
    let mut cmds = note(20, 10, 18, &["one", "two", "three"]);
    cmds.extend(note(20, 64, 18, &["after a gap"]));
    cmds.push(ink("pen", &["20,80", "100,80"]).size(2.0).done());
    let far = ink("text1", &["300,20"]).size(12.0).text("elsewhere").done();
    cmds.push(far.clone());
    let (mut scene, ids) = scene_of(&cmds);
    let (note_id, far_id) = (ids[0], ids[ids.len() - 1]);
    assert!(ids[..ids.len() - 1].iter().all(|id| *id == note_id), "the note is one group: {ids:?}");
    assert!(far_id > note_id);
    assert_eq!(scene.groups().len(), 2);
    assert!(scene.remove_group(note_id));
    let (only_far, _) = scene_of(&[far]);
    assert!(wide(&scene) == wide(&only_far), "closing the note left only the far label");
}

/// The strokes of a handwritten word ("Hi": two stems, a bar, a stem and a dot) are one group; the
/// next word, a few letters away, is another.
#[test]
fn strokes_of_a_handwritten_word_are_one_group() {
    let word = |dx: u32| {
        let p = |x: u32, y: u32| format!("{},{y}", x + dx);
        [[(10, 10), (10, 40)], [(30, 10), (30, 40)], [(10, 25), (30, 25)], [(45, 20), (45, 40)], [(45, 12), (45, 12)]]
            .map(|[a, b]| ink("pen", &[p(a.0, a.1).as_str(), p(b.0, b.1).as_str()]).size(4.0).done())
    };
    let mut cmds = word(0).to_vec();
    cmds.extend(word(150));
    let (scene, ids) = scene_of(&cmds);
    assert!(ids[..5].iter().all(|id| *id == ids[0]) && ids[5..].iter().all(|id| *id == ids[5]), "{ids:?}");
    assert_ne!(ids[0], ids[5]);
    assert_eq!(scene.groups().len(), 2);
}

/// Ink that reaches two drawings joins them: one group, under the older one's id.
#[test]
fn ink_that_bridges_two_groups_merges_them_into_the_oldest() {
    let (mut scene, ids) = scene_of(&[ink("pen", &["10,10", "40,10"]).done(), ink("pen", &["110,10", "140,10"]).done()]);
    assert_ne!(ids[0], ids[1]);
    let bridge = apply_all(&mut scene, &[ink("pen", &["40,10", "110,10"]).done()]);
    assert_eq!(bridge, [ids[0]]);
    assert_eq!(scene.groups().iter().map(|(id, _)| *id).collect::<Vec<_>>(), [ids[0]]);
    assert!(!scene.remove_group(ids[1]), "the merged id is gone");
    assert!(scene.remove_group(ids[0]));
    assert!(scene.is_empty());
}

/// A label written over a label replaces it, as a person wipes a line to write a new one in its
/// place: on the same line, or half a line off. The next line down is not over it.
#[test]
fn a_label_written_over_a_label_replaces_it() {
    let new = ink("text1", &["20,20"]).size(12.0).text("new").done();
    let (alone, _) = scene_of(std::slice::from_ref(&new));
    for old_at in ["20,20", "14,20", "20,26", "20,14"] {
        let old = ink("text1", &[old_at]).size(12.0).text("an old line").done();
        let (scene, ids) = scene_of(&[old.clone(), new.clone()]);
        assert_eq!(scene.stroke_count(), 1, "{old_at}: the old label went");
        assert!(image(&scene) == image(&alone), "{old_at}: only the new label shows");
        assert_eq!(scene.group_bounds(ids[0]), None, "{old_at}: the old label's group went with it");
        assert_eq!(scene.groups().len(), 1);
    }
    // A line below (18 px on, at 12 px a line) keeps the old one: both show, as one note.
    let (scene, ids) = scene_of(&[ink("text1", &["20,38"]).size(12.0).text("an old line").done(), new]);
    assert_eq!(scene.stroke_count(), 2);
    assert_eq!(ids[0], ids[1]);
}

/// Strokes on or beside a label annotate it (a strike-through, an underline, a highlight under
/// it), and a label written over a stroke keeps the stroke: only text replaces text.
#[test]
fn ink_on_or_beside_a_label_keeps_it() {
    let (scene, ids) = scene_of(&[
        ink("text1", &["20,20"]).size(12.0).text("keep me").done(),
        ink("pen", &["15,26", "100,26"]).size(2.0).done(),
        ink("pen", &["20,34", "80,34"]).size(2.0).done(),
        ink("bg", &["20,26", "100,26"]).gesture("down").size(14.0).done(),
        ink("pen", &["200,26", "260,26"]).size(2.0).done(),
        ink("text1", &["200,20"]).size(12.0).text("over it").done(),
    ]);
    assert_eq!(scene.stroke_count(), 6, "nothing replaced");
    assert!(ids[..4].iter().all(|id| *id == ids[0]) && ids[4] == ids[5] && ids[0] != ids[4], "{ids:?}");
}
