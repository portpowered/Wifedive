//! G1: the ink commands of the golden recordings, replayed with a checkpoint after every command.
//! The recordings are private: each test that needs them skips with one line when they are absent.
//!
//! The fixture adapter is strict (`support::golden_ink`): a field it would drop, a point that does
//! not parse or a mistyped value fails. Each recording's command and group counts are written
//! here, not taken from the adapter, so a command it skipped fails the count. Each command that
//! must draw (a pen, the eraser, `text1` with text, `bg down`) must open a group with bounds, and
//! each group that shows ink must change the pixels when it lands. The angle, the highlighter dot
//! and each selection step have their own checkpoint ([`Check`]). Before each
//! `annotations.clear`, what was drawn since the last one must still show, so a later clear cannot
//! hide an earlier failure.
#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

mod support;

use portos_skydive_overlay::raster::MAX_SIDE;
use portos_skydive_overlay::{Counters, Pt, Rgba, Scene, render};
use support::{ANGLE_AT, Owned, golden_ink};

/// A box of overlay pixels `[x0, x1) × [y0, y1)`.
type Box = (u32, u32, u32, u32);

/// What one command must do, beyond the checks every command gets.
#[derive(Debug, Clone, Copy)]
enum Check {
    /// Opens a group whose bounds hold this point, with ink on it (the highlighter dot).
    DrawsAt(u32, u32),
    /// The angle pointer shows around [`ANGLE_AT`].
    Pointer,
    /// The selection outline shows along the edge of this box, where nothing showed before.
    Outline(Box),
    /// Takes a copy of this size and changes no pixel.
    Copied(u32, u32),
    /// Changes no pixel and opens no group.
    Unchanged,
    /// The outline leaves the edge of the first box and shows along the second.
    Moved(Box, Box),
}

/// A recording's counts, written down independently of the adapter, and its checkpoints.
struct Expect<'a> {
    commands: usize,
    groups: usize,
    checks: &'a [(usize, Check)],
}

/// A command that must draw, whatever came before it.
fn must_draw(c: &Owned) -> bool {
    let Owned::Ink(i) = c else { return false };
    let has_point = !i.points.is_empty();
    match (i.tool.as_str(), i.gesture.as_deref()) {
        (t, None) if t.starts_with("pen") || t == "eraser" || t == "erase" => has_point,
        ("text1", None) => has_point && i.text.as_deref().is_some_and(|t| !t.is_empty()),
        // A `bg down` with no point draws a dot where the last move left the highlighter.
        ("bg", Some("down")) => true,
        _ => false,
    }
}

fn is_eraser(c: &Owned) -> bool {
    matches!(c, Owned::Ink(i) if i.tool == "eraser" || i.tool == "erase")
}

/// The command's family, a fixed word: diagnostics never carry a value from the recording.
const fn kind(c: &Owned) -> &'static str {
    match c {
        Owned::Ink(_) => "ink",
        Owned::Angle(..) => "angle",
        Owned::Clear => "clear",
    }
}

/// A buffer holding every absolute point of the commands and the pointer, with a margin.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // saturating float to int, then clamped
fn buffer_for(cmds: &[Owned]) -> Rgba {
    const MARGIN: f32 = 64.0;
    let (mut w, mut h) = (ANGLE_AT.x + MARGIN, ANGLE_AT.y + MARGIN);
    for c in cmds {
        if let Owned::Ink(i) = c {
            for p in &i.points {
                if let Pt::Abs(p) = p {
                    (w, h) = (w.max(p.x + MARGIN), h.max(p.y + MARGIN));
                }
            }
        }
    }
    let side = |v: f32| (v.max(1.0) as u32).min(MAX_SIDE);
    Rgba::new(side(w), side(h)).unwrap()
}

fn has_ink(img: &Rgba) -> bool {
    img.data().as_chunks::<4>().0.iter().any(|p| p[3] > 0)
}

/// Whether any pixel within 3 px of the edge of `b` shows ink.
fn edge_ink(img: &Rgba, (x0, y0, x1, y1): Box) -> bool {
    const BAND: u32 = 3;
    let inner = |x: u32, y: u32| x > x0 + BAND && x + BAND < x1 && y > y0 + BAND && y + BAND < y1;
    (y0 - BAND..y1 + BAND).any(|y| (x0 - BAND..x1 + BAND).any(|x| !inner(x, y) && img.pixel(x, y)[3] > 0))
}

/// Runs one checkpoint after command `n`.
fn check(at: &str, want: Check, scene: &Scene, id: Option<portos_skydive_overlay::GroupId>, img: &Rgba, before: &Rgba) {
    match want {
        Check::DrawsAt(x, y) => {
            let b = id.and_then(|id| scene.group_bounds(id)).unwrap_or_else(|| panic!("{at}: no group with bounds"));
            #[allow(clippy::cast_precision_loss)] // small pixel coordinates
            let (fx, fy) = (x as f32, y as f32);
            assert!(b.min.x <= fx && fx <= b.max.x && b.min.y <= fy && fy <= b.max.y, "{at}: {b:?} misses {x},{y}");
            assert!(img.pixel(x, y)[3] > 0, "{at}: no ink at {x},{y}");
        }
        Check::Pointer => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a fixed point well inside the buffer
            let (cx, cy) = (ANGLE_AT.x as u32, ANGLE_AT.y as u32);
            let near = |img: &Rgba| (cy - 40..cy + 40).any(|y| (cx - 40..cx + 40).any(|x| img.pixel(x, y)[3] > 0));
            assert!(near(img) && img != before, "{at}: no pointer around {cx},{cy}");
        }
        Check::Outline(b) => assert!(!edge_ink(before, b) && edge_ink(img, b), "{at}: no outline along {b:?}"),
        Check::Copied(w, h) => {
            assert_eq!(scene.clipboard_size(), Some((w, h)), "{at}: the copy");
            assert!(img == before, "{at}: the copy changed pixels");
        }
        Check::Unchanged => assert!(id.is_none() && img == before, "{at}: changed the pixels"),
        Check::Moved(from, to) => assert!(edge_ink(before, from) && !edge_ink(img, from) && edge_ink(img, to), "{at}: outline not moved"),
    }
}

fn replay(scenario: &str, recording: &str, want: &Expect<'_>) {
    let Some(cmds) = golden_ink(scenario, recording) else { return };
    replay_cmds(&format!("{scenario}/{recording}"), &cmds, want);
}

/// Replays `cmds` (named `name` in failures) with every checkpoint. A failure names the command's
/// index and family and what went wrong, never a value from the command.
fn replay_cmds(name: &str, cmds: &[Owned], want: &Expect<'_>) {
    assert_eq!(cmds.len(), want.commands, "{name}: ink commands");
    let mut scene = Scene::default();
    let mut img = buffer_for(cmds);
    let mut before = img.clone();
    let (mut drawn, mut since_clear, mut checked) = (0, 0, 0);
    for (n, c) in cmds.iter().enumerate() {
        let at = format!("{name} command {n} ({})", kind(c));
        if matches!(c, Owned::Clear) && since_clear > 0 {
            assert!(has_ink(&before), "{at}: the ink drawn since the last clear no longer shows");
        }
        let id = scene.apply(&c.as_command()).unwrap_or_else(|e| panic!("{at}: {e}"));
        render(&scene, &mut img);
        if must_draw(c) {
            let id = id.unwrap_or_else(|| panic!("{at}: drew nothing"));
            assert!(scene.group_bounds(id).is_some(), "{at}: no bounds");
        }
        if let Some(id) = id {
            drawn += 1;
            since_clear += usize::from(!is_eraser(c));
            assert!(img != before, "{at}: group {} changed no pixel", id.get());
        }
        for &(_, w) in want.checks.iter().filter(|(i, _)| *i == n) {
            check(&at, w, &scene, id, &img, &before);
            checked += 1;
        }
        if matches!(c, Owned::Clear) {
            assert!(!has_ink(&img), "{at}: the clear left ink");
            since_clear = 0;
        }
        std::mem::swap(&mut img, &mut before);
    }
    assert_eq!(checked, want.checks.len(), "{name}: every checkpoint ran");
    let n = cmds.len() as u64;
    assert_eq!(scene.counters(), Counters { applied: n, refused: 0, dropped: 0 }, "{name}");
    assert_eq!(drawn, want.groups, "{name}: groups");
}

#[test]
fn ink_recording_141_draws_every_command() {
    replay(
        "ink",
        "real-server-audio-replay-141",
        &Expect { commands: 4, groups: 2, checks: &[(0, Check::Unchanged), (3, Check::Unchanged)] },
    );
}

#[test]
fn ink_recording_107_draws_every_command() {
    replay("ink", "live-voice-107", &Expect { commands: 3, groups: 1, checks: &[(0, Check::Unchanged), (2, Check::Unchanged)] });
}

#[test]
fn full_tool_calls_run1_draws_every_command() {
    replay("full-tool-calls", "local-full-run1", &Expect { commands: 5, groups: 2, checks: &[(1, Check::Unchanged), (4, Check::Pointer)] });
}

/// Every tool of the ink family: the pens, the highlighter's on, move, down (a dot at the move's
/// point), lift and off, the selection's outline, copy and cut (of nothing: the outline holds no
/// ink) and paste (which moves the outline), the eraser, the angle and the clear.
#[test]
fn model_ink_recording_156_draws_every_command() {
    const OUTLINE: Box = (200, 400, 300, 460);
    const PASTED: Box = (320, 420, 420, 480);
    let checks = [
        (8, Check::Unchanged),
        (9, Check::Unchanged),
        (10, Check::DrawsAt(400, 400)),
        (11, Check::Unchanged),
        (12, Check::Unchanged),
        (13, Check::Outline(OUTLINE)),
        (14, Check::Copied(0, 0)),
        (15, Check::Unchanged),
        (16, Check::Moved(OUTLINE, PASTED)),
        (19, Check::Pointer),
    ];
    let Some(mut cmds) = golden_ink("model-tools", "model-ink-desktop-156") else { return };
    assert_eq!(cmds.len(), 56);
    // The first eraser traverses blank space in the unmodified recording.
    cmds.insert(17, support::ink("pen", &["350,420"]).size(6.0).done());
    replay_cmds("model-tools/model-ink-desktop-156", &cmds, &Expect { commands: 57, groups: 41, checks: &checks });
}

/// The panic message of `f`, which must panic.
fn panic_message(f: impl FnOnce() + std::panic::UnwindSafe) -> String {
    let e = std::panic::catch_unwind(f).expect_err("it panics");
    e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| (*s).to_owned())).unwrap_or_default()
}

/// A client trace of one `ready` command.
fn trace(c: &serde_json::Value) -> String {
    serde_json::json!({"signal": "client_in", "type": "computer.commands", "data": {"updates": [{"op": "ready", "command": c}]}})
        .to_string()
}

/// The replay path (trace to adapter to scene) says what is wrong in a fixed category, with the
/// command's index, never a key or value from the command: a credential in a tool, an unknown
/// key or a point stays out of the test output.
#[test]
fn a_replay_failure_prints_no_key_or_value_from_the_command() {
    const SECRET: &str = "sk-fake-secret-0123456789";
    let cases = [
        (serde_json::json!({"type": "computer.ink", "tool": SECRET, "points": ["1,1"]}), "command 0 (ink): unknown ink tool"),
        (serde_json::json!({"type": "computer.ink", "tool": "pen", "points": ["1,1"], SECRET: SECRET}), "command 0: unknown field"),
        (serde_json::json!({"type": "computer.ink", "tool": "pen", "points": [SECRET]}), "command 0: malformed point 0"),
    ];
    for (c, want) in cases {
        let text = trace(&c);
        let msg = panic_message(move || {
            let cmds = support::trace_ink("fake-trace", &text);
            replay_cmds("fake-trace", &cmds, &Expect { commands: 1, groups: 1, checks: &[] });
        });
        let shown = msg.replace(SECRET, "<secret>");
        assert!(msg.contains(want) && !msg.contains(SECRET) && msg.contains("fake-trace"), "{want}: got {shown:?}");
    }
}

/// Recording 156's selection commands (outline, copy, cut, paste) over known ink inside the
/// outline: the cut clears it and the paste puts the same pixels down at the recorded point. (In
/// the recording itself the outline holds no ink, so there the cut has nothing to take.)
#[test]
fn model_ink_recording_156_selection_cuts_and_pastes_known_ink() {
    let Some(cmds) = golden_ink("model-tools", "model-ink-desktop-156") else { return };
    let sel = cmds.get(13..=16).unwrap();
    let gestures: Vec<Option<&str>> = sel
        .iter()
        .map(|c| match c {
            Owned::Ink(i) if i.tool == "selection" => i.gesture.as_deref(),
            _ => panic!("command 13 to 16 are the selection's"),
        })
        .collect();
    assert_eq!(gestures, [None, Some("copy"), Some("cut"), Some("paste")]);
    // The outline is the box (200,400)–(300,460); the paste point (320,420) moves it by (120,20).
    let (dx, dy) = (120, 20);
    let mut scene = Scene::default();
    let ink = support::ink("pen", &["220,430", "280,440"]).size(6.0).color("blue").done();
    scene.apply(&ink.as_command()).unwrap();
    let mut want = Rgba::new(640, 520).unwrap();
    render(&scene, &mut want);
    let block = (214..287, 424..447);
    let shows = |img: &Rgba, ox: u32, oy: u32| block.1.clone().any(|y| block.0.clone().any(|x| img.pixel(x + ox, y + oy)[3] > 0));
    assert!(shows(&want, 0, 0), "the known ink is drawn");
    let mut img = want.clone();
    for (c, step) in sel.iter().zip(["outline", "copy", "cut", "paste"]) {
        scene.apply(&c.as_command()).unwrap_or_else(|e| panic!("{step}: {e}"));
        render(&scene, &mut img);
        match step {
            "copy" => assert!(scene.clipboard_size().is_some_and(|(w, h)| w > 0 && h > 0), "the copy holds the ink"),
            "cut" => assert!(!shows(&img, 0, 0), "the cut cleared the ink"),
            "paste" => {
                assert!(!shows(&img, 0, 0), "the paste left the cut place clear");
                for y in block.1.clone() {
                    for x in block.0.clone() {
                        assert_eq!(img.pixel(x + dx, y + dy), want.pixel(x, y), "pasted at {x},{y} (+{dx},{dy})");
                    }
                }
            }
            _ => {}
        }
    }
}

/// The adapter refuses a fixture it would have to drop part of.
#[test]
#[should_panic(expected = "unknown field")]
fn a_fixture_field_the_adapter_does_not_carry_fails() {
    support::strict_command(&serde_json::json!({"type": "computer.ink", "tool": "pen", "points": ["1,1"], "opacity": 0.5}));
}

#[test]
#[should_panic(expected = "malformed point 0")]
fn a_fixture_point_that_does_not_parse_fails() {
    support::strict_command(&serde_json::json!({"type": "computer.ink", "tool": "pen", "points": ["1;1"]}));
}

#[test]
#[should_panic(expected = "`degrees` is not a number")]
fn a_fixture_angle_without_numeric_degrees_fails() {
    support::strict_command(&serde_json::json!({"type": "computer.angle", "degrees": "90"}));
}

#[test]
fn decoded_ink_replay_matches_snapshot() {
    let Some(cmds) = golden_ink("ink", "real-server-audio-replay-141") else { return };
    let mut scene = Scene::default();
    for cmd in cmds {
        let decoded = support::wire::through_decoder(&cmd);
        scene.apply(&decoded.as_command()).unwrap();
    }
    let mut image = Rgba::new(1024, 660).unwrap();
    render(&scene, &mut image);
    let pixels = image.data().as_chunks::<4>().0;
    assert!(pixels.contains(&[255; 4]) && pixels.contains(&[0, 0, 0, 255]));
    support::snapshot("ink-replay", &image);
}
