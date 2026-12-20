//! Holding changes composed too early to show a click or key press (`video_hold_early_changes`):
//! the server's pointer move a few ms before a click no longer takes the slot the click's answer
//! needs.

use super::*;

/// A click as the server makes it: a move onto the target at `at`, the click `press_ns` later, and
/// the app's answer `answer` refreshes after the composite the pointer is drawn on (none: nothing
/// visible), over `answer_frames` composites. The compositor samples the cursor `sample_ns` before
/// it composes.
#[derive(Debug, Clone, Copy)]
struct Click {
    at: u64,
    press_ns: u64,
    answer: Option<u64>,
    answer_frames: u64,
    pointer: Pointer,
    sample_ns: u64,
}

impl Click {
    fn new(at: u64, press_ns: u64, answer: Option<u64>) -> Self {
        Self { at, press_ns, answer, answer_frames: 1, pointer: Pointer::Next, sample_ns: 0 }
    }
}

/// The first composite at or after `at` on the 60 Hz grid of [`run_click`].
fn composite_at_or_after(at: u64, t: u64) -> u64 {
    2 * MS + (at - 2 * MS).div_ceil(t) * t
}

/// The stamp Desktop Duplication gives a picture where only the pointer moved: the move's.
const OFF_GRID_NS: u64 = 300_000;

/// A 60 Hz display whose grid the pacer learned from half a second of changes, still until the
/// click (with `avatar`, our avatar redrawing on every composite), then `click`. The pacer knows
/// the display mode's refresh, as the pipeline tells it. With
/// `hint_at_move` the pacer hears the press at the move (what a hint from the executor that a
/// click follows would give) instead of when it is injected. Returns the sim, the composite the
/// pointer was drawn on (its picture's stamp is off the grid with [`Pointer::OffGrid`]) and the
/// answer's.
fn run_click(pacing: Pacing, avatar: bool, click: Click, hint_at_move: bool) -> (Sim, u64, Option<u64>) {
    let t = hz(60.0);
    let mut sim = Sim::new(pacing);
    sim.pacer.classify(avatar);
    sim.pacer.nominal_refresh(Some(t));
    let drawn = composite_at_or_after(click.at + if click.pointer == Pointer::Late { click.sample_ns } else { 0 }, t);
    let answer = click.answer.map(|n| drawn + n * t);
    for n in 0..2 * SECOND / t {
        let c = 2 * MS + n * t;
        if click.pointer == Pointer::OffGrid && c == drawn {
            sim.deliver(click.at + OFF_GRID_NS, c + LAG, avatar.then_some(false));
            continue;
        }
        let app = c < SECOND / 2 || c == drawn || answer.is_some_and(|a| (a..a + click.answer_frames * t).contains(&c));
        if avatar {
            sim.read(c, !app);
        } else if app {
            sim.change(c);
        }
    }
    sim.step(click.at);
    sim.input(if hint_at_move { click.at } else { click.at + click.press_ns });
    sim.run(2 * SECOND);
    check(&sim, pacing, Some(t));
    (sim, drawn, answer)
}

/// From the arrival of the picture composed at `composed` to the frame that showed it.
fn slot_wait(sim: &Sim, composed: u64) -> u64 {
    let shown = sim.sent.iter().find(|s| s.send.source.0 >= composed).unwrap_or_else(|| panic!("{composed} never shown"));
    shown.at.since(MonoTime(composed + LAG))
}

/// Clicks at 48 phases against the grid and the steady slots, each 0 to 5 ms after its move,
/// answered `answer` refreshes after the pointer's composite, the pointer reaching the pictures as
/// `pointer` says ([`Pointer::Late`]: sampled 0 to 8 ms before the composite): the click (whether
/// the pointer's picture arrived before the press, so the pacer could not hold it) and its
/// answer's slot wait.
fn clicks_at_phases(pacing: Pacing, avatar: bool, answer: u64, hint_at_move: bool, pointer: Pointer) -> Vec<(Click, bool, u64)> {
    (0..48u64)
        .map(|k| {
            let at = SECOND + k * 1_400_000 + 300_000;
            let click = Click { pointer, sample_ns: (k * 5 % 9) * MS, ..Click::new(at, (k * 7 % 6) * MS, Some(answer)) };
            let (sim, drawn, answered) = run_click(pacing, avatar, click, hint_at_move);
            let before_press = drawn + LAG < click.at + click.press_ns;
            (click, before_press, slot_wait(&sim, answered.unwrap_or_default()))
        })
        .collect()
}
fn mean_ms(waits: impl Iterator<Item = u64>) -> f64 {
    let w: Vec<u64> = waits.collect();
    w.iter().sum::<u64>() as f64 / w.len().max(1) as f64 / 1e6
}

#[test]
fn a_clicks_answer_finds_the_slot_the_pointer_move_would_have_taken() {
    let off = Pacing { hold_early_changes: false, ..Pacing::default() };
    let mut report = String::new();
    for (avatar, pointer) in [false, true].into_iter().flat_map(|a| [Pointer::Next, Pointer::Late, Pointer::OffGrid].map(|p| (a, p))) {
        let on = clicks_at_phases(Pacing::default(), avatar, 2, false, pointer);
        let without = clicks_at_phases(off, avatar, 2, false, pointer);
        let (avg_on, avg_off) = (mean_ms(on.iter().map(|c| c.2)), mean_ms(without.iter().map(|c| c.2)));
        let missed = on.iter().filter(|c| c.1).count();
        let _ = writeln!(
            report,
            "avatar {avatar}, pointer {pointer:?}: answer's slot wait {avg_on:.2} ms with the rule, {avg_off:.2} ms without ({missed}/48 moves before the press)"
        );
        // With the avatar shown, the answer waits for its reading (`READ`, at most
        // `CLASSIFY_WAIT_NS`), never for the slot; a pointer picture that arrived before the press
        // was out of reach.
        let reading = if avatar { READ.min(CLASSIFY_WAIT_NS) } else { 0 };
        for (click, before_press, wait) in &on {
            assert!(*before_press || *wait <= reading.max(LOCK_SLEW_NS), "{click:?}: the answer waited {wait} ns with the rule\n{report}");
        }
        assert!(avg_on <= reading as f64 / 1e6 + 1.0, "{report}");
        assert!(avg_off >= 5.0 && avg_off > avg_on + 4.0, "{report}");
    }
    eprintln!("{report}");
}

#[test]
fn an_answer_a_refresh_after_the_pointer_also_goes_out_on_arrival() {
    // The pointer drawn after the press: the composite after it is the first that can show the
    // click.
    let on: Vec<_> = clicks_at_phases(Pacing::default(), false, 1, false, Pointer::Next)
        .into_iter()
        .filter(|(c, ..)| composite_at_or_after(c.at, hz(60.0)) >= c.at + c.press_ns)
        .collect();
    assert!(on.len() > 30);
    // At most the lock's margin when the frame before the move was less than a slot before.
    assert!(on.iter().all(|c| c.2 <= LOCK_SLEW_NS), "{on:?}");
    let off = clicks_at_phases(Pacing { hold_early_changes: false, ..Pacing::default() }, false, 1, false, Pointer::Next);
    let off = mean_ms(off.iter().map(|c| c.2));
    eprintln!("answer a refresh after the pointer: {off:.2} ms without the rule");
    assert!(off >= 5.0, "without the rule the answer waits for the slot the pointer took: {off:.2} ms");
}

#[test]
fn a_click_with_no_visible_change_sends_the_pointer_no_later_than_the_hold() {
    // With the avatar shown, its redraws (read still) do not answer the click either.
    for (hold_ms, avatar) in [50, 100, 250].into_iter().flat_map(|h| [(h, false), (h, true)]) {
        let pacing = actions(hold_ms, 0);
        let hold = u64::from(hold_ms) * MS;
        for k in 0..12 {
            let click = Click::new(SECOND + k * 5 * MS + 300_000, 3 * MS, None);
            let (sim, pointer, _) = run_click(pacing, avatar, click, false);
            let press = click.at + click.press_ns;
            let shown = sim.sent.iter().find(|s| s.send.source.0 >= pointer).copied().unwrap_or_else(|| panic!("never shown"));
            let last = sim.sent.iter().rev().find(|s| s.at.0 < click.at).map_or(0, |s| s.at.0);
            // Out by the hold after the press, and by the hold past the steady slot.
            assert!(shown.at.0 <= press + hold + LOCK_SLEW_NS, "{hold_ms} ms, {k}: {}", shown.at.0 - press);
            assert!(shown.at.0 <= last + pacing.base_gap_ns() + hold + LOCK_SLEW_NS, "{hold_ms} ms, {k}");
            if pointer + LAG >= press {
                assert!(shown.at.0 > pointer + LAG, "{hold_ms} ms, {k}: the pointer took the slot");
            }
        }
    }
}

/// The rule's cost: an app that answers on the very composite after the press (inside a refresh)
/// and then stays still is held like the pointer, up to the hold.
#[test]
fn an_answer_on_the_next_composite_with_nothing_after_waits_at_most_the_hold() {
    let pacing = Pacing::default();
    let hold = u64::from(pacing.hold_steady_ms) * MS;
    let t = hz(60.0);
    let (mut sim, _) = still_after_60(pacing);
    let press = SECOND + 7 * MS;
    let answer = composite_at_or_after(press, t);
    sim.input(press);
    sim.change(answer);
    sim.run(2 * SECOND);
    check(&sim, pacing, Some(t));
    let wait = slot_wait(&sim, answer);
    assert!(wait > 0 && answer + LAG + wait <= press + hold + LOCK_SLEW_NS, "{wait}");
    // A picture after it releases it at once.
    let (mut sim, _) = still_after_60(pacing);
    sim.input(press);
    sim.change(answer);
    sim.change(answer + t);
    sim.run(2 * SECOND);
    assert!(slot_wait(&sim, answer + t) <= LOCK_SLEW_NS);
}

#[test]
fn a_run_of_presses_keeps_the_frames_coming() {
    let pacing = Pacing::default();
    let t = hz(60.0);
    let (mut sim, _) = still_after_60(pacing);
    // Typing faster than the display: a key every 8 ms for half a second, a change on every
    // composite.
    let mut at = SECOND + MS;
    while at < SECOND + SECOND / 2 {
        sim.input(at);
        at += 8 * MS;
    }
    grid(&mut sim, t, 2 * MS, 1, SECOND, SECOND + SECOND / 2);
    sim.run(2 * SECOND);
    check(&sim, pacing, Some(t));
    let typing: Vec<_> = sim.sent.iter().filter(|s| (SECOND + 50 * MS..SECOND + SECOND / 2).contains(&s.at.0)).collect();
    // Never two slots in a row lost: a picture composed just before a key is held for the next.
    assert!(typing.windows(2).all(|w| w[1].at.since(w[0].at) <= 2 * pacing.base_gap_ns() + LOCK_SLEW_NS), "{typing:?}");
}

/// Whether the executor should tell the pacer a click follows when it injects the move: the press
/// heard at the move (an oracle) against the press heard when it is injected, over the phases.
#[test]
fn hearing_the_click_at_the_move_would_catch_only_the_moves_that_beat_the_press() {
    let mut report = String::new();
    for avatar in [false, true] {
        for answer in [2, 3] {
            let press = clicks_at_phases(Pacing::default(), avatar, answer, false, Pointer::Next);
            let oracle = clicks_at_phases(Pacing::default(), avatar, answer, true, Pointer::Next);
            let (p, o) = (mean_ms(press.iter().map(|c| c.2)), mean_ms(oracle.iter().map(|c| c.2)));
            let missed = press.iter().filter(|c| c.1).count();
            let missed_wait = mean_ms(press.iter().filter(|c| c.1).map(|c| c.2));
            let _ = writeln!(
                report,
                "avatar {avatar}, answer {answer} refreshes after the pointer: {p:.2} ms at the press, {o:.2} ms at the move; \
                 {missed}/48 pointer pictures came before the press (they wait {missed_wait:.2} ms)"
            );
            assert!(p <= o + 2.0, "{report}");
        }
    }
    eprintln!("{report}");
}

#[test]
fn holding_early_changes_keeps_the_invariants_over_random_runs() {
    let mut rng = Rng(5150);
    for _ in 0..200 {
        let variable = rng.chance(20);
        let t = rng.range(hz(240.0), hz(30.0));
        let hold = [0, 50, 100, 250][usize::try_from(rng.range(0, 3)).unwrap_or(0)];
        let max = [30, 30, 60, 120][usize::try_from(rng.range(0, 3)).unwrap_or(0)];
        let pacing = Pacing {
            max_fps: max,
            hold_early_changes: rng.chance(80),
            ..actions(hold, [0, 0, 100][usize::try_from(rng.range(0, 2)).unwrap_or(0)])
        };
        let classify = rng.chance(50);
        let mut sim = Sim::new(pacing);
        sim.pacer.classify(classify);
        sim.pacer.nominal_refresh(Some(if variable { hz(144.0) } else { t }));
        let end = 3 * SECOND;
        // Clicks after moves, a few answered at once, later or never.
        let mut app = std::collections::BTreeSet::new();
        let mut at = rng.range(0, 50 * MS);
        while at < end {
            sim.step(at);
            sim.input(at + rng.range(0, 5 * MS));
            app.insert(at + rng.range(0, t));
            if rng.chance(80) {
                app.insert(at + rng.range(0, 6) * t);
            }
            at += rng.range(5 * MS, 300 * MS);
        }
        let busy = rng.range(0, 40);
        let mut c = rng.range(0, t);
        while c < end {
            let changed = rng.chance(busy) || app.range(c.saturating_sub(t)..=c).next().is_some();
            if classify {
                sim.read(c, !changed);
            } else if changed {
                sim.change(c);
            }
            c += if variable { rng.range(hz(144.0), hz(40.0)) } else { t * rng.range(1, 2) };
        }
        sim.run(end + SECOND);
        check(&sim, pacing, (!variable).then_some(t));
    }
}

/// Desktop Duplication stamps a picture where only the pointer moved at the move, off the refresh
/// grid. One such stamp neither moves the learned grid nor turns the hold off for the click.
#[test]
fn one_off_grid_pointer_stamp_keeps_the_grid_and_the_hold() {
    let t = hz(60.0);
    let mut r = Refresh::default();
    let mut c = 2 * MS;
    for _ in 0..30 {
        r.observe(MonoTime(c), MonoTime(c + LAG));
        c += t;
    }
    assert!(r.stable());
    let (period, next) = (r.period, r.next_composite(MonoTime(c)));
    // A pointer stamped a third of the way to the next composite, arriving with it, then that
    // composite and the ones after.
    r.observe(MonoTime(c - t + t / 3), MonoTime(c + LAG));
    assert!(r.stable() && r.period == period && r.next_composite(MonoTime(c)) == next, "{r:?}");
    for _ in 0..4 {
        r.observe(MonoTime(c), MonoTime(c + LAG));
        c += t;
    }
    assert!(r.stable() && r.period.abs_diff(period) <= period / STABLE_DIVISOR, "{r:?}");
    // Three in a row are a new rate (or a variable one): the estimate starts over as before.
    let last = c - t;
    for off in [t / 3, 3 * t / 5, 7 * t / 5] {
        r.observe(MonoTime(last + off), MonoTime(last + off + LAG));
    }
    assert!(!r.stable(), "{r:?}");
    // In the pacer, after a quiet half second: the grid is still known after the click, and the
    // hold held (the answer, three composites long, went out as it arrived, after the pointer's
    // picture had waited for it).
    for k in 0..12 {
        let click = Click { pointer: Pointer::OffGrid, answer_frames: 3, ..Click::new(SECOND + k * 1_400_000 + 300_000, 3 * MS, Some(2)) };
        let (sim, drawn, answer) = run_click(Pacing::default(), false, click, false);
        assert!(sim.pacer.refresh_ns().is_some_and(|p| p.abs_diff(t) <= t / STABLE_DIVISOR), "{k}");
        let answer = answer.unwrap_or_default();
        if drawn + LAG >= click.at + click.press_ns {
            let first = sim.sent.iter().find(|s| s.send.source.0 > click.at).map(|s| s.send.source.0);
            assert_eq!(first, Some(answer), "{k}: the pointer's picture took the slot");
        }
        assert!(slot_wait(&sim, answer) <= LOCK_SLEW_NS, "{k}");
    }
}

/// A move noted just before a press can be taken after it (both noted between two of the capture
/// thread's steps): its pointer's picture is still held for the press.
#[test]
fn a_move_heard_after_its_press_still_holds_its_pointer() {
    let pacing = Pacing::default();
    let (mut sim, t) = still_after_60(pacing);
    let press = SECOND + 7 * MS;
    sim.run(press);
    sim.pacer.input(MonoTime(press));
    sim.moves.push((MonoTime(press - 2 * MS), sim.pacer.pointer_span()));
    sim.pacer.input_move(MonoTime(press - 2 * MS));
    sim.presses.push(MonoTime(press));
    sim.injected.extend([MonoTime(press - 2 * MS), MonoTime(press)]);
    let drawn = composite_at_or_after(press, t);
    sim.change(drawn);
    sim.change(drawn + 2 * t);
    sim.run(2 * SECOND);
    check(&sim, pacing, Some(t));
    let first = sim.sent.iter().find(|s| s.send.source.0 >= drawn).map(|s| s.send.source.0);
    assert_eq!(first, Some(drawn + 2 * t), "the pointer's picture took the slot");
    assert!(slot_wait(&sim, drawn + 2 * t) <= LOCK_SLEW_NS);
}

/// A quiet screen: an off-grid pointer stamp after a gap too long to fold is not made the grid's
/// phase, so the answer's on-grid composites after it keep the grid stable.
#[test]
fn an_off_grid_stamp_after_a_quiet_gap_is_not_the_grids_phase() {
    let t = hz(60.0);
    let mut r = Refresh::default();
    let mut c = 2 * MS;
    for _ in 0..30 {
        r.observe(MonoTime(c), MonoTime(c + LAG));
        c += t;
    }
    let (period, delay) = (r.period, r.arrival_delay());
    // Half a second quiet, a pointer stamped a third of the way between composites, arriving with
    // the next, then the answer over three composites.
    c += 30 * t;
    r.observe(MonoTime(c - t + t / 3), MonoTime(c + LAG));
    assert!(r.stable() && r.arrival_delay() == delay && r.next_composite(MonoTime(c - MS)) == Some(MonoTime(c)), "{r:?}");
    for _ in 0..3 {
        r.observe(MonoTime(c), MonoTime(c + LAG));
        c += t;
    }
    assert!(r.stable() && r.period.abs_diff(period) <= period / STABLE_DIVISOR && r.arrival_delay() == delay, "{r:?}");
}

/// A move onto where the pointer already is draws nothing, and the executor notes it as a step: the
/// click's answer, the first change after it, goes out as it arrives. Noted as a move, it is
/// taken for the pointer's picture and held.
#[test]
fn a_move_that_draws_nothing_does_not_hold_the_answer() {
    let pacing = Pacing::default();
    for moved in [false, true] {
        let (mut sim, t) = still_after_60(pacing);
        let at = SECOND + 5 * MS;
        if moved {
            sim.step(at);
        } else {
            sim.plain_step(at);
        }
        sim.input(at + 3 * MS);
        let answer = composite_at_or_after(at + 3 * MS, t) + t;
        sim.change(answer);
        sim.run(2 * SECOND);
        check(&sim, pacing, Some(t));
        let wait = slot_wait(&sim, answer);
        if moved {
            assert!(wait > 2 * t, "taken for the pointer: {wait}");
        } else {
            assert!(wait <= LOCK_SLEW_NS, "{wait}");
        }
    }
}

/// While the refresh grid is not learned, a move's pointer is looked for within two of the display
/// mode's refreshes, not two of the slowest: an answer three refreshes after a move that drew
/// nothing goes out as it arrives.
#[test]
fn without_a_learned_grid_the_pointer_span_is_the_display_modes() {
    let pacing = Pacing::default();
    let t = hz(60.0);
    for nominal in [Some(t), None] {
        let mut sim = Sim::new(pacing);
        sim.pacer.nominal_refresh(nominal);
        sim.change(10 * MS);
        sim.change(23 * MS);
        let at = 300 * MS;
        sim.step(at);
        sim.input(at + 3 * MS);
        let answer = at + 3 * t;
        sim.change(answer);
        sim.run(at);
        assert_eq!(sim.pacer.refresh_ns(), None, "no grid learned");
        sim.run(SECOND);
        check(&sim, pacing, None);
        let wait = slot_wait(&sim, answer);
        if nominal.is_some() {
            assert!(wait <= LOCK_SLEW_NS, "{wait}");
        } else {
            assert!(wait > 2 * t, "taken for the pointer: {wait}");
        }
    }
}

/// Real stamps jitter, and the period learned from them is a little off (here the display really
/// runs at 59.94 Hz against a grid learned at 60 Hz): across a quiet gap of 2 or 4 s (the model
/// thinking) the answer's composites are not set aside as off the grid. At 4 s the drift alone
/// is past a fixed 1/8 refresh.
#[test]
fn a_long_quiet_gap_with_jitter_and_a_period_error_keeps_the_answers_composites() {
    let (t, real) = (hz(60.0), hz(59.94));
    for (seed, amplitude, quiet) in [(7, MS / 2, 120), (11, MS / 10, 120), (13, MS / 2, 240), (17, MS / 10, 240)] {
        let mut rng = Rng(seed);
        let mut jittered = |c: u64| c + rng.range(0, 2 * amplitude) - amplitude;
        let mut r = Refresh::default();
        let mut c = 100 * MS;
        for _ in 0..60 {
            let s = jittered(c);
            r.observe(MonoTime(s), MonoTime(s + LAG));
            c += t;
        }
        // With little jitter the grid is stable, and its phase is what is judged.
        assert!(amplitude > MS / 4 || r.stable(), "{r:?}");
        let last = c - t;
        for n in 0..3 {
            let s = jittered(last + (quiet + n) * real);
            r.observe(MonoTime(s), MonoTime(s + LAG));
            assert_eq!(r.last(), Some(MonoTime(s)), "±{amplitude} ns after {quiet} refreshes, composite {n} set aside: {r:?}");
        }
    }
}

/// Desktop Duplication's picture where only the pointer moved: a change for the hold, but its
/// stamp (the move's) never teaches the refresh grid, however far off the composites it is.
#[test]
fn a_pointer_only_picture_is_a_change_but_never_teaches_the_grid() {
    let pacing = Pacing::default();
    let (mut sim, t) = still_after_60(pacing);
    let (last, period) = (sim.pacer.refresh.last(), sim.pacer.refresh_ns());
    let at = SECOND + 5 * MS;
    sim.step(at);
    sim.input(at + 3 * MS);
    let drawn = composite_at_or_after(at + 3 * MS, t);
    sim.deliver(at + OFF_GRID_NS, drawn + LAG, None);
    sim.pointer_only.push(MonoTime(at + OFF_GRID_NS));
    let answer = drawn + 2 * t;
    for n in 0..3 {
        sim.change(answer + n * t);
    }
    sim.run(drawn + LAG + 1);
    assert_eq!(sim.pacer.refresh.last(), last, "the pointer's stamp taught the grid");
    sim.run(2 * SECOND);
    check(&sim, pacing, Some(t));
    assert_eq!(sim.pacer.refresh_ns(), period);
    let first = sim.sent.iter().find(|s| s.send.source.0 > at).map(|s| s.send.source.0);
    assert_eq!(first, Some(answer), "the pointer's picture took the slot");
    assert!(slot_wait(&sim, answer) <= LOCK_SLEW_NS);
}
