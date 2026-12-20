//! The pacer bench: simulated 60 Hz calls at 30 fps, the wait from a picture's arrival to its
//! encode for each pacing variant, on typing, busy and move-then-click screens.

use super::*;

/// avg, p50, p90, p99 and max of `waits`, in ms.
fn spread(waits: &[u64]) -> [f64; 5] {
    let mut w = waits.to_vec();
    w.sort_unstable();
    let ms = |ns: u64| ns as f64 / 1e6;
    let at = |p: f64| ms(w[((w.len() - 1) as f64 * p).round() as usize]);
    [w.iter().map(|&n| ms(n)).sum::<f64>() / w.len() as f64, at(0.5), at(0.9), at(0.99), ms(w[w.len() - 1])]
}

/// A call's screen for [`call_screen`]: `avatar` redrawing on every composite, `busy` with long runs
/// of changes, `moves` with each click preceded by the server's move onto its target, its pointer
/// reaching the pictures as `pointer` says.
#[derive(Debug, Clone, Copy)]
struct Screen {
    avatar: bool,
    busy: bool,
    moves: bool,
    pointer: Pointer,
}

/// The composites (by index on a 60 Hz grid) the app changes on in the background: short bursts
/// (typing, a hover, a caret), and with `busy` also long runs (scrolling, a page animating, a video).
fn background(rng: &mut Rng, t: u64, end: u64, busy: bool) -> std::collections::BTreeSet<u64> {
    let mut app = std::collections::BTreeSet::new();
    let mut n = 0;
    while n * t < end {
        let run = if busy && rng.chance(2) {
            rng.range(20, 90)
        } else if rng.chance(8) {
            rng.range(1, 6)
        } else {
            0
        };
        app.extend(n..n + run);
        n += 1;
    }
    app
}

/// A click or key press every 0.3 to 1.5 s. Without `moves` the app answers one to three refreshes
/// later. With `moves` each is a click 0 to 5 ms after a move onto its target, as the server does:
/// the pointer is drawn on the first composite after the move, and the app answers two or three
/// refreshes after that (the recordings: two). [`Pointer::Late`]: the cursor is sampled 0 to 8 ms
/// before the composite; [`Pointer::OffGrid`]: its picture is stamped at the move (returned with
/// the composite it arrives with). Returns the composition time of each click's answer (with
/// `moves`) and the off-grid pointer pictures.
fn clicks(
    sim: &mut Sim,
    rng: &mut Rng,
    app: &mut std::collections::BTreeSet<u64>,
    t: u64,
    end: u64,
    screen: Screen,
) -> (Vec<u64>, Vec<(u64, u64)>) {
    let (mut answers, mut off_grid) = (Vec::new(), Vec::new());
    let mut at = rng.range(100 * MS, 300 * MS);
    while at < end {
        // The first composite after `at`.
        let next = (at - 2 * MS) / t + 1;
        if screen.moves {
            let sample = if screen.pointer == Pointer::Late { rng.range(0, 8 * MS) } else { 0 };
            let drawn = (at + sample - 2 * MS) / t + 1;
            sim.step(at);
            sim.input(at + rng.range(0, 5 * MS));
            if screen.pointer == Pointer::OffGrid {
                off_grid.push((at + 300_000, drawn));
            } else {
                app.insert(drawn);
            }
            let answer = drawn + 2 + rng.range(0, 1);
            app.extend((answer..).take(usize::try_from(rng.range(1, 3)).unwrap_or(1)));
            answers.push(2 * MS + answer * t);
        } else {
            sim.input(at);
            for k in 0..rng.range(1, 4) {
                app.insert(next + rng.range(0, 2) + k);
            }
        }
        at += rng.range(300 * MS, 1_500 * MS);
    }
    (answers, off_grid)
}

/// 30 s of a call's screen on a 60 Hz display ([`Screen`], [`background`], [`clicks`]). Returns
/// the slot wait (arrival to the encoder) of every sent frame that carried a change, as the
/// trace's `arrived_to_encoder_us` has it, and for each input, how long its answer (without
/// `moves`: the first picture the app changed after it) waited from its arrival to the frame that
/// showed it.
fn call_screen(pacing: Pacing, screen: Screen, seed: u64) -> (Vec<u64>, Vec<u64>) {
    let t = hz(60.0);
    let mut rng = Rng(seed);
    let mut sim = Sim::new(pacing);
    sim.pacer.classify(screen.avatar);
    sim.pacer.nominal_refresh(Some(t));
    let end = 30 * SECOND;
    let mut app = background(&mut rng, t, end, screen.busy);
    let (answers, off_grid) = clicks(&mut sim, &mut rng, &mut app, t, end, screen);
    for n in 0..end / t {
        let c = 2 * MS + n * t;
        if let Some(&(stamp, _)) = off_grid.iter().find(|o| o.1 == n) {
            // Desktop Duplication's stamp for a picture where the pointer moved, the app or not.
            sim.deliver(stamp, c + LAG, screen.avatar.then_some(false));
        } else if screen.avatar {
            sim.read(c, !app.contains(&n));
        } else if app.contains(&n) {
            sim.change(c);
        }
    }
    sim.run(end + SECOND);
    check(&sim, pacing, Some(t));
    // Skipping the first second while the grid is learned.
    let arrival = |composed: MonoTime| sim.delivered.iter().find(|d| d.0 == composed).map(|d| d.1);
    let shown = |composed: MonoTime| sim.sent.iter().find(|s| s.send.source >= composed).map(|s| s.at);
    let changes = sim
        .sent
        .iter()
        .filter(|s| s.at.0 > SECOND && s.send.reason.carries_change())
        .filter_map(|s| arrival(s.send.source).map(|a| s.at.since(a)))
        .collect();
    let firsts: Vec<MonoTime> = if screen.moves {
        answers.iter().filter(|&&a| a > SECOND).map(|&a| MonoTime(a)).collect()
    } else {
        let first = |input: &MonoTime| sim.delivered.iter().find(|d| d.0 >= *input && !sim.still.contains(&d.0)).map(|d| d.0);
        sim.injected.iter().filter(|i| i.0 > SECOND).filter_map(first).collect()
    };
    let actions = firsts.into_iter().filter_map(|c| Some(shown(c)?.since(arrival(c)?))).collect();
    (changes, actions)
}

fn row(report: &mut String, name: &str, waits: &[u64]) -> [f64; 5] {
    let s = spread(waits);
    let _ = writeln!(report, "  {name:<56} {:6.2} {:6.2} {:6.2} {:6.2} {:6.2}  ({})", s[0], s[1], s[2], s[3], s[4], waits.len());
    s
}

/// The variants the pacer bench compares, by index: before, the slot held and the first picture's
/// reading skipped, the slot held only (the early-change rule off), `video_max_fps` 60, and the
/// default (the slot held and early changes held too).
fn bench_variants() -> [(&'static str, Pacing); 5] {
    let hold_only = Pacing { hold_early_changes: false, ..Pacing::default() };
    [
        ("before (30 fps)", pacing(30, 1)),
        ("hold + skip 100 ms", Pacing { hold_early_changes: false, ..actions(100, 100) }),
        ("hold only (skip off, early rule off)", hold_only),
        ("opt-in: video_max_fps 60", Pacing { max_fps: 60, ..hold_only }),
        ("default: hold + early-change rule", Pacing::default()),
    ]
}

/// One screen's rows of the bench: the spread of every changed frame's slot wait and of every
/// input's answer's, per variant.
fn bench_screen(report: &mut String, screen: Screen) -> (Vec<[f64; 5]>, Vec<[f64; 5]>) {
    let kind = if screen.moves {
        match screen.pointer {
            Pointer::Next => "move then click",
            Pointer::Late => "move then click, pointer sampled 0-8 ms early",
            Pointer::OffGrid => "move then click, pointer stamped off the grid",
        }
    } else if screen.busy {
        "busy"
    } else {
        "typing/clicking"
    };
    let _ = writeln!(report, "{kind} screen, avatar {}:", if screen.avatar { "shown" } else { "hidden" });
    let variants = bench_variants();
    let (mut all, mut near) = (Vec::new(), Vec::new());
    for (_, pacing) in variants {
        let (mut a, mut n) = (Vec::new(), Vec::new());
        for seed in 1..=5 {
            let (changes, actions) = call_screen(pacing, screen, seed);
            a.extend(changes);
            n.extend(actions);
        }
        all.push(a);
        near.push(n);
    }
    let s_all = variants.iter().zip(&all).map(|((name, _), w)| row(report, &format!("changed frames, {name}"), w)).collect();
    let answer = if screen.moves { "click's answer" } else { "input's first change" };
    let s_near = variants.iter().zip(&near).map(|((name, _), w)| row(report, &format!("{answer}, {name}"), w)).collect();
    (s_all, s_near)
}

/// The gain, offline: the slot wait of changed pictures on a 60 Hz call at the 30 fps default,
/// before (steady frames on their slots whatever the input, every picture waiting for its
/// reading), with the slot held and the first picture's reading skipped for 100 ms after input,
/// with the slot held only, and the default (the slot held, and changes too early to show a press
/// held for its answer), with and without our avatar on the screen; and with `video_max_fps`
/// raised to 60. The move-then-click screen is the recordings' pattern: the server's move onto
/// the target a few ms before each click.
#[test]
fn holding_the_slot_after_input_cuts_the_slot_wait_at_30_fps() {
    let mut report =
        String::from("arrived -> encode, 60 Hz display, 5 x 30 s, ms:                 avg    p50    p90    p99    max  (count)\n");
    let mut checks = Vec::new();
    let screens = [(false, false, Pointer::Next), (true, false, Pointer::Next), (false, true, Pointer::Next)];
    for (busy, moves, pointer) in screens.into_iter().chain([(false, true, Pointer::Late), (false, true, Pointer::OffGrid)]) {
        for avatar in [false, true] {
            let screen = Screen { avatar, busy, moves, pointer };
            let (all, near) = bench_screen(&mut report, screen);
            checks.push((all, near, screen));
        }
    }
    eprintln!("{report}");
    // Every run kept at least 1/30 s between frames (`check`). Indexes: `bench_variants`; avg,
    // p50, p90, p99, max.
    for (all, near, Screen { avatar, busy, moves, pointer }) in checks {
        // The hold cuts the wait of an input's first change, most on a screen that is otherwise
        // quiet, and every change waits no more than a refresh (and its reading) longer than
        // before at worst.
        assert!(near[2][0] < near[0][0], "{report}");
        if !busy && !avatar && !moves {
            assert!(near[1][0] < near[0][0] / 2.0, "{report}");
        }
        assert!(all[1][4] <= all[0][4] + 2.0 && all[2][4] <= all[0][4] + 2.0, "{report}");
        // A raised rate takes changes as they arrive, after at most their reading's 2 ms.
        assert!(near[3][0] <= 2.2 && all[3][2] <= 2.2, "{report}");
        // The early-change rule never costs an input's first change, and halves a click's answer's
        // wait after the server's pointer move. With the pointer sampled late the hold alone does
        // better and the rule gains less: an app change between the pointer and the answer takes
        // the slot either way.
        assert!(near[4][0] <= near[2][0] + 0.1 && all[4][4] <= all[0][4] + 2.0, "{report}");
        if moves && pointer == Pointer::Late {
            assert!(near[4][0] < near[2][0] - 1.0, "{report}");
        } else if moves {
            assert!(near[4][0] < near[2][0] / 2.0, "{report}");
        }
    }
}
