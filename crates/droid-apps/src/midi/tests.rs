use droid_devices::moves::Motion;
use droid_devices::{Bounds, MoveCmd, Moved, Robot, RobotError, Speaker};
use droid_moves::line::Limits;
use droid_moves::{Controls, builtins};
use droid_sound::mixer::LEAD;
use droid_sound::sing::Word;

use super::*;
use crate::bench::Bench;

const PANEL: Scale = Scale { width: 1024, height: 576 };

fn book() -> Book {
    let mut book = Book::new(builtins(&Limits::from(&Bounds::default()), true));
    book.set_pan_tilts(true);
    book
}

fn with(state: State) -> Bench<Midi> {
    Bench::new(PANEL, Midi::new(PANEL, Arc::new(Mutex::new(book())), Ok(state)))
}

fn midi() -> Bench<Midi> {
    with(State::default())
}

/// A kick on the first and third beat, a snare on the others.
fn beat(b: &mut Bench<Midi>) {
    for (pad, steps) in [("1 Kick", ["step 1", "step 9"]), ("2 Snare", ["step 5", "step 13"])] {
        b.click(pad);
        for step in steps {
            b.click(step);
        }
    }
    b.run_ms(1000);
}

const MS: usize = 48;

/// When something begins to sound after at least 30 ms of near silence, in milliseconds from sample `from`.
#[allow(clippy::cast_precision_loss)]
fn onsets(sound: &[i16], from: usize) -> Vec<f64> {
    let (mut quiet, mut found) = (usize::MAX, Vec::new());
    for (i, s) in sound.iter().enumerate().skip(from) {
        if s.unsigned_abs() < 200 {
            quiet = quiet.saturating_add(1);
        } else {
            if quiet > 30 * MS {
                found.push((i - from) as f64 / MS as f64);
            }
            quiet = 0;
        }
    }
    found
}

/// Something begins `times` milliseconds after the first of them, within 2 ms, and nothing else does.
#[track_caller]
fn assert_onsets(found: &[f64], times: &[f64]) {
    assert_eq!(found.len(), times.len(), "{found:?}");
    for (one, time) in found.iter().zip(times) {
        assert!((one - found[0] - time).abs() < 2.0, "{found:?} and not {times:?}");
    }
}

fn silent(sound: &[i16]) -> bool {
    sound.iter().all(|s| s.unsigned_abs() < 10)
}

/// The place of the next sample that sounds at `ms` from now or later.
fn end(b: &Bench<Midi>) -> usize {
    b.sound().len()
}

#[test]
fn a_held_pad_repeats_until_it_is_released() {
    let mut b = midi();
    b.click("REPEAT");
    b.press("1 Kick");
    b.run_ms(2000);
    b.release();
    let released = end(&b);
    b.run_ms(1000);
    let sound = b.sound();
    let found = onsets(&sound, 0);
    assert_onsets(&found, &[0.0, 600.0, 1200.0, 1800.0]);
    assert!((98.0..=102.0).contains(&found[0]), "about 100 ms after the click: {found:?}");
    assert!(silent(&sound[released + 130 * MS..]));
    assert_eq!(b.app.playing(), None);
}

#[test]
fn a_nod_goes_on_while_a_pattern_plays() {
    let mut b = midi();
    beat(&mut b);
    let from = end(&b);
    b.click("HOLD");
    b.click("5 ~nod");
    b.click("PLAY");
    // Eight beats of 600 ms.
    b.run_ms(4800);
    let moves = b.timed_moves();
    assert_eq!(moves.iter().map(|(_, what)| what.as_str()).collect::<Vec<_>>(), ["nod"; 4]);
    let found = onsets(&b.sound(), from);
    assert_onsets(&found, &[0.0, 600.0, 1200.0, 1800.0, 2400.0, 3000.0, 3600.0, 4200.0]);
    // The nods are on the beat of the drums.
    #[allow(clippy::cast_precision_loss)]
    let beats: Vec<f64> = moves.iter().map(|(at, _)| at.as_secs_f64() * 1000.0 - from as f64 / MS as f64).collect();
    for (nod, beat) in beats.iter().zip(found.iter().step_by(2)) {
        assert!((nod - beat).abs() <= 20.0, "{beats:?} beside {found:?}");
    }
    b.click("5 ~nod");
    b.run_ms(3000);
    assert_eq!(b.moves().len(), 4, "a second click lets go");
    assert_eq!(b.app.playing().as_deref(), Some("Pattern A"));
}

#[test]
fn a_pattern_keeps_its_time_however_late_the_ticks_come_and_on_another_tab() {
    let mut b = midi();
    beat(&mut b);
    b.click("3 Hat");
    for step in 1..=16 {
        b.click(&format!("step {step}"));
    }
    b.run_ms(1000);
    for swing in 0..3 {
        let from = end(&b);
        b.click("PLAY");
        b.input(Input::Close);
        // 20, 40, 60 ms and so on between ticks: the panel promises 50 at most.
        for turn in 0..600 {
            b.turn([true, false, true, false, false, true, true][turn % 7]);
        }
        b.click("PLAY");
        let found = onsets(&b.sound(), from);
        assert!(found.len() > 40, "{found:?}");
        for (i, at) in found.iter().enumerate() {
            let place = ((at - found[0]) / 150.0).round();
            let late = if place % 2.0 == 0.0 { 0.0 } else { 7.5 * f64::from(swing) };
            assert!((at - found[0] - place * 150.0 - late).abs() < 2.0, "{i} of {found:?}");
        }
        b.click("SWING +");
        b.run_ms(1000);
    }
}

#[test]
fn a_new_tempo_goes_on_from_where_the_pattern_is() {
    let mut b = midi();
    beat(&mut b);
    let from = end(&b);
    b.click("PLAY");
    b.run_ms(1000);
    for _ in 0..4 {
        b.click("TEMPO +");
    }
    b.run_ms(3000);
    let found = onsets(&b.sound(), from);
    let between: Vec<f64> = found.windows(2).map(|w| w[1] - w[0]).collect();
    assert!((between[0] - 600.0).abs() < 2.0 && between[1] > 500.0 && between[1] < 600.0, "{between:?}");
    assert!(between[2..].iter().all(|gap| (gap - 500.0).abs() < 2.0), "120 BPM from there: {between:?}");
}

#[test]
fn what_is_played_while_rec_is_on_comes_again_at_the_nearest_step() {
    let mut b = midi();
    b.click("PLAY");
    b.click("REC");
    // 100 ms until it begins, then 3.3 steps.
    b.run_ms(100 + 495);
    b.press("1 Kick");
    b.release();
    b.run_ms(4 * 150);
    b.press("E4");
    b.run_ms(310);
    b.release();
    let hits = &b.app.state.patterns[0].hits;
    assert_eq!(hits[..], [Hit::Pad { step: 4, pad: 1 }, Hit::Note { step: 8, note: 64, steps: 2, strength: 100 }]);
    b.click("REPEAT");
    b.click("3 Hat");
    b.click("RATE -");
    b.click("RATE -");
    b.press("3 Hat");
    b.run_ms(3000);
    b.release();
    let hats = b.app.state.patterns[0].hits.iter().filter(|h| matches!(h, Hit::Pad { pad: 3, .. })).count();
    assert_eq!(hats, 16, "each time a repeated pad sounds");
}

#[test]
fn a_pad_that_repeats_is_recorded_as_often_as_it_sounds() {
    for held in (200..1000).step_by(20) {
        let mut b = midi();
        for button in ["PLAY", "REC", "REPEAT", "3 Hat", "RATE -", "RATE -"] {
            b.click(button);
        }
        b.press("3 Hat");
        b.run_ms(held);
        b.release();
        // The pattern would play what was recorded in its next bar.
        b.click("PLAY");
        b.run_ms(500);
        let sounded = onsets(&b.sound(), 0).len();
        assert_eq!(b.app.state.patterns[0].hits.len(), sounded, "held for {held} ms");
    }
}

/// The droid of the bench: a robot that does all it is told at once, and writes down what.
struct Told {
    camera: bool,
    log: Mutex<Vec<&'static str>>,
}

impl Told {
    fn note(&self, what: &'static str) {
        self.log.lock().unwrap().push(what);
    }
    fn log(&self) -> Vec<&'static str> {
        self.log.lock().unwrap().clone()
    }
}

impl Robot for Told {
    fn bounds(&self) -> Bounds {
        Bounds::default()
    }
    fn start_session(&self) -> Result<(), RobotError> {
        self.note("start");
        Ok(())
    }
    fn move_and_wait(&self, seq: u64, m: MoveCmd) -> Result<Moved, RobotError> {
        self.note("step");
        let turned_deg = (m.omega * f64::from(m.duration_ms) / 1000.0).to_degrees();
        Ok(Moved { seq, distance_m: 0.0, turned_deg, tilted_deg: 0.0, pose: None })
    }
    fn send_move(&self, _: u64, _: MoveCmd) -> Result<(), RobotError> {
        self.note("move");
        Ok(())
    }
    fn tilt(&self, seq: u64, degrees: f64) -> Result<Moved, RobotError> {
        self.note(if degrees > 0.0 { "up" } else { "down" });
        Ok(Moved { seq, distance_m: 0.0, turned_deg: 0.0, tilted_deg: degrees, pose: None })
    }
    fn stop(&self) -> Result<(), RobotError> {
        self.note("stop");
        Ok(())
    }
    fn go_home(&self) -> Result<(), RobotError> {
        self.note("home");
        Ok(())
    }
    fn docked(&self) -> Result<Option<bool>, RobotError> {
        Ok(Some(false))
    }
    fn end_session(&self) -> Result<(), RobotError> {
        Ok(())
    }
    fn pan_tilts(&self) -> bool {
        self.camera
    }
}

/// The tab on the queue of moves that a droid has.
fn on_a_robot(camera: bool) -> (Bench<Midi>, Arc<Controls>, Arc<Told>) {
    let mut moves = Book::new(builtins(&Limits::from(&Bounds::default()), camera));
    moves.set_pan_tilts(camera);
    let moves = Arc::new(Mutex::new(moves));
    let mut b = Bench::new(PANEL, Midi::new(PANEL, Arc::clone(&moves), Ok(State::default())));
    let robot = Arc::new(Told { camera, log: Mutex::default() });
    let controls = b.queue_for(Arc::clone(&robot) as _, moves);
    (b, controls, robot)
}

/// A pattern with nothing but a shake at its first step.
fn shaking(b: &mut Bench<Midi>) {
    for button in ["6 ~shake", "step 1", "PLAY"] {
        b.click(button);
    }
}

#[test]
fn a_pattern_with_a_move_ends_after_five_minutes_without_a_click_as_well() {
    let (mut b, controls, robot) = on_a_robot(false);
    shaking(&mut b);
    b.run_ms(299_900);
    assert!(b.app.playing().is_some());
    assert!(robot.log().len() > 200, "it moves every bar");
    assert!(controls.idle() >= Duration::from_millis(299_900), "{:?}", controls.idle());
    b.run_ms(200);
    assert_eq!((b.app.playing(), b.app.ended()), (None, Some("Pattern A ended: no click or key for 5 minutes")));
}

#[test]
fn a_pattern_leaves_a_trip_home_and_a_held_button_alone() {
    let (mut b, controls, robot) = on_a_robot(false);
    shaking(&mut b);
    b.run_ms(3000);
    controls.go_home();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !robot.log().contains(&"home") {
        assert!(Instant::now() < deadline, "it is not sent home");
        std::thread::yield_now();
    }
    b.run_ms(10_000);
    assert_eq!(robot.log().last(), Some(&"home"), "{:?}", robot.log());
    assert!(controls.status().going_home && b.app.playing().is_some());

    // The robot of this test makes a step at once, so a held button sends them back to back.
    controls.press(Motion::Forward);
    let steps = robot.log().len();
    for _ in 0..5 {
        b.run_ms(1000);
        assert_eq!(controls.status().held, Some(Motion::Forward));
    }
    // Before it is let go, since that stops the robot.
    let since = robot.log().split_off(steps);
    assert!(since.iter().all(|what| ["start", "step"].contains(what)), "{since:?}");
    controls.release(Motion::Forward);
}

#[test]
fn the_hold_of_another_tab_is_not_taken_for_its_own() {
    // The same move too, held from the camera's tab: what the name does not tell.
    for name in ["shake", "nod"] {
        let (mut b, controls, _) = on_a_robot(true);
        b.click("HOLD");
        b.click("5 ~nod");
        b.run_ms(1000);
        assert!(b.app.moving.is_some());
        let items = vec![Item::Macro { name: name.into(), scale: 1.0 }];
        let id = b.host.moves.hold(name, items, Duration::from_secs(2), None).unwrap();
        b.run_ms(20);
        assert!(b.app.moving.is_none(), "the pad is not lit any more");
        b.click("TEMPO +");
        b.run_ms(5000);
        let held = controls.status().holding.unwrap();
        assert_eq!((held.id, held.name.as_str(), held.releasing), (id, name, false));
        // A click on the pad holds the move for this tab again, and does not let go of the other's.
        b.click("5 ~nod");
        let held = controls.status().holding.unwrap();
        assert!(held.id > id && held.name == "nod" && !held.releasing);
        b.run_ms(20);
        assert!(b.app.moving.is_some());
    }
}

#[test]
fn whenever_the_tempo_rate_or_swing_changes_the_nod_is_on_the_beat_of_the_drums() {
    for turned in [&["TEMPO +"][..], &["TEMPO -"], &["RATE -"], &["SWING +", "TEMPO +", "TEMPO +"]] {
        for moment in (0..1200).step_by(60) {
            let mut b = midi();
            b.click("1 Kick");
            for step in ["step 1", "step 5", "step 9", "step 13"] {
                b.click(step);
            }
            b.click("PLAY");
            b.click("HOLD");
            b.click("5 ~nod");
            b.run_ms(1000 + moment);
            for knob in turned {
                b.click(knob);
            }
            let changed = b.host.clock.now();
            b.run_ms(4000);
            let kicks = onsets(&b.sound(), 0);
            let nods: Vec<f64> = b.timed_moves().into_iter().map(|(at, _)| at.as_secs_f64() * 1000.0).collect();
            let since = nods.iter().filter(|at| **at >= changed.as_secs_f64() * 1000.0);
            // The bench looks for a nod that is due every 20 ms.
            let off = |nod: f64| kicks.iter().map(|kick| nod - kick).find(|late| (-2.0..22.0).contains(late)).is_none();
            let lost: Vec<_> = since.clone().filter(|at| off(**at)).collect();
            assert!(since.count() >= 2 && lost.is_empty(), "{turned:?} at {moment} ms: {lost:?} beside {kicks:?}");
        }
    }
}

#[test]
fn a_pad_that_repeats_is_on_the_beat_after_a_change_too() {
    // What is planned already is heard as it was: 250 ms, and the ticks are 20 ms apart.
    for (rate, change, planned) in [("RATE -", "RATE +", 280), ("SWING -", "TEMPO +", 240)] {
        for moment in (0..600).step_by(20) {
            let mut b = midi();
            b.click("3 Hat");
            b.click(rate);
            b.click(rate);
            b.click("HOLD");
            b.click("3 Hat");
            b.run_ms(1000 + moment);
            b.click(change);
            b.click(change);
            let changed = end(&b) + (planned - 80) * MS;
            // Another one that begins right after the change.
            b.click("2 Snare");
            b.run_ms(4000);
            // At the very beginning is one that sounds already.
            let found: Vec<f64> = onsets(&b.sound(), changed).into_iter().filter(|at| *at > 1.0).collect();
            assert!(found.len() > 4 && found.windows(2).all(|two| two[1] - two[0] > 520.0), "{change} at {moment} ms: {found:?}");
        }
    }
}

#[test]
fn a_melody_is_typed_in_step_by_step_and_corrected_with_the_steps() {
    let mut b = midi();
    b.click("REC");
    b.text("ag");
    b.click("LENGTH +");
    b.text("k");
    b.click("C#3");
    let note = |step, note, steps| Hit::Note { step, note, steps, strength: 100 };
    assert_eq!(b.app.state.patterns[0].hits, [note(1, 60, 1), note(2, 67, 1), note(3, 72, 2), note(5, 49, 2)]);
    b.click("step 2");
    b.click("step 9");
    b.click("1 Kick");
    b.click("REC");
    b.click("REC");
    b.click("OCT +");
    b.input(Input::Key('A', true));
    b.input(Input::Key('A', false));
    let hits = [note(3, 72, 2), note(5, 49, 2), note(9, 49, 2), Hit::Pad { step: 7, pad: 1 }, note(1, 72, 2)];
    assert_eq!(b.app.state.patterns[0].hits, hits);
}

#[test]
fn a_key_sounds_at_its_pitch_until_it_is_let_go() {
    let mut b = midi();
    let crossings = |s: &[i16]| s.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
    for (key, hz) in [("A3", 220), ("A4", 440)] {
        b.press(key);
        b.run_ms(1000);
        let sound = b.sound();
        assert!(crossings(&sound[sound.len() - 24_000..]).abs_diff(hz) <= 2, "{key}");
        b.release();
        let released = end(&b);
        b.run_ms(300);
        assert!(silent(&b.sound()[released + 20 * MS..]));
    }
    for over in [Input::Close, Input::Stop, Input::Key('A', false)] {
        b.input(Input::Key('A', true));
        b.run_ms(500);
        assert!(!silent(&b.sound()[end(&b) - 960..]));
        b.input(over);
        b.run_ms(100);
        assert!(silent(&b.sound()[end(&b) - 960..]), "{over:?}");
    }
}

#[test]
fn release_all_ends_every_note_hold_and_pattern() {
    let mut b = midi();
    beat(&mut b);
    b.click("HOLD");
    for name in ["PLAY", "5 ~nod", "3 Hat"] {
        b.click(name);
    }
    b.input(Input::Key('A', true));
    b.run_ms(1000);
    assert!(b.host.moves.status().holding.is_some());
    b.click("RELEASE ALL");
    let released = end(&b);
    b.run_ms(3000);
    assert!(silent(&b.sound()[released..]));
    assert_eq!((b.app.playing(), b.host.moves.status().holding), (None, None));
}

#[test]
fn stop_and_five_minutes_without_a_click_end_the_music_and_say_so() {
    let mut b = midi();
    beat(&mut b);
    b.click("PLAY");
    b.input(Input::Stop);
    let stopped = end(&b);
    b.run_ms(1000);
    assert!(silent(&b.sound()[stopped..]));
    assert_eq!(b.app.ended(), Some("Pattern A ended: STOP"));
    b.click("HOLD");
    b.click("1 Kick");
    assert_eq!((b.app.playing().as_deref(), b.app.ended()), (Some("Kick"), None));
    b.run_ms(299_900);
    assert!(b.app.playing().is_some());
    b.run_ms(200);
    assert_eq!((b.app.playing(), b.app.ended()), (None, Some("Kick ended: no click or key for 5 minutes")));
}

#[test]
fn what_is_made_is_kept_and_plays_in_the_next_session() {
    let mut b = midi();
    assert_eq!(b.app.changes(), None);
    beat(&mut b);
    b.click("PATTERN");
    b.click("BANK A");
    for _ in 0..3 {
        b.click("PITCH -");
    }
    b.click("SOUND +");
    let kept = b.app.changes().unwrap();
    assert!(b.app.changes().is_none(), "asked for once");
    assert!(b.app.stored(false) && !b.app.stored(false), "said once");
    assert_eq!(b.app.changes().as_ref(), Some(&kept), "one that could not be written is asked for again");
    b.app.stored(true);
    assert!(!b.app.unsaved);

    let mut next = with(State::read(&kept.write()).unwrap());
    assert_eq!((next.app.state.pads[9].pitch, &next.app.state.pads[9].plays), (-3, &Plays::Sound("rim".into())));
    next.click("PLAY");
    next.run_ms(2000);
    assert_onsets(&onsets(&next.sound(), 0), &[0.0, 600.0, 1200.0, 1800.0]);

    // One that could not be read is not written over.
    let mut lost = Bench::new(PANEL, Midi::new(PANEL, Arc::new(Mutex::new(book())), Err("it is newer".into())));
    assert_eq!(lost.note(), "it is newer");
    beat(&mut lost);
    assert!(lost.app.changes().is_none() && lost.app.unsaved);
}

#[test]
fn a_pad_plays_what_is_saved_and_says_what_is_missing() {
    let mut saved = book();
    saved.save(Macro::sound("tune", "keys 0:C4:250 300:E4:500"), false).unwrap();
    saved.save(Macro::sound("kick", "C6"), false).unwrap();
    let mut state = State::default();
    state.pads[1].plays = Plays::Sound("tune".into());
    state.pads[2].plays = Plays::Moves("wave".into());
    let mut b = Bench::new(PANEL, Midi::new(PANEL, Arc::new(Mutex::new(saved)), Ok(state)));
    b.click("2 \u{266a}tune");
    b.run_ms(1000);
    assert_onsets(&onsets(&b.sound(), 0), &[0.0, 300.0]);
    assert!(b.place("1 \u{266a}kick").is_some(), "a saved sound comes before the drum of its name");
    b.click("3 ~wave");
    b.click("6 ~shake");
    assert_eq!((b.note().as_str(), b.moves()), ("~wave is missing on this device", vec!["shake".to_owned()]));
    for _ in 0..40 {
        b.click("SOUND -");
    }
    for name in ["1 \u{266a}kick", "2 \u{266a}tune", "6 Snare"] {
        assert!(b.place(name).is_some(), "{name}: {:?}", b.names());
    }
}

#[test]
fn a_move_in_the_pattern_waits_for_none_before_it() {
    let mut b = midi();
    b.click("6 ~shake");
    b.click("step 1");
    b.click("PLAY");
    b.run_ms(2500);
    assert_eq!(b.moves()[1..], ["W0.1 shake", "W0.24 shake"], "each on its beat, planned before it");
    b.click("HOLD");
    b.click("5 ~nod");
    b.run_ms(4800);
    assert!(b.moves()[3..].iter().all(|m| m == "nod"), "a hold is not broken off by them: {:?}", b.moves());
}

/// A speaker that takes whole sounds only.
#[derive(Default)]
struct Whole(Mutex<Vec<Vec<i16>>>);
impl Speaker for Whole {
    fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
        self.0.lock().unwrap().push(pcm.to_vec());
        Ok(())
    }
}

#[test]
fn a_speaker_that_takes_whole_sounds_gets_the_pattern_as_a_song() {
    let speaker = Arc::new(Whole::default());
    let mut b = midi();
    beat(&mut b);
    b.host.sound = Arc::new(droid_sound::Desk::new(Arc::clone(&speaker) as _));
    b.click("PLAY");
    let deadline = Instant::now() + Duration::from_secs(10);
    while b.app.player.asking() {
        assert!(Instant::now() < deadline, "the sound is not taken");
        b.run_ms(20);
        std::thread::yield_now();
    }
    assert_eq!(b.app.playing().as_deref(), Some("Pattern A"));
    let played = speaker.0.lock().unwrap();
    // Four bars of 2.4 s fit into 10 s.
    let times: Vec<f64> = (0..16).map(|i| f64::from(i) * 600.0).collect();
    assert_onsets(&onsets(&played[0], 0), &times);
    assert!(played.len() == 1 && played[0].len() <= 480_000);
}

#[test]
fn every_button_is_large_enough_and_on_top_where_it_is_clicked() {
    let mut b = singer();
    b.click("BANK A");
    b.click("6 ~look-around");
    let hits = b.app.draw(&mut Canvas::new(&mut [], 0));
    assert_eq!(hits.len(), 8 + 8 + 16 + 16 + 2 + 25);
    for ((x, y, w, h), name) in &hits {
        assert!(*w >= 24 && *h >= 32 && x + w <= 669 && y + h <= 523, "{name}");
        assert_eq!(b.names().iter().filter(|n| *n == name).count(), 1, "{name}");
        let (cx, cy) = crate::bench::spot((*x, *y, *w, *h));
        let top = under((cx, cy), |c| b.app.draw(c)).unwrap();
        assert_eq!(top, *name);
    }
}

/// A droid with a voice, whose pattern plays C4, E4 and G4, each three steps long on its beat. The music itself is
/// turned all the way down, so that only the voice is heard.
fn singer() -> Bench<Midi> {
    let mut state = State::default();
    state.master = 0;
    for (step, note) in [(1, 60), (5, 64), (9, 67)] {
        state.patterns[0].put(Hit::Note { step, note, steps: 3, strength: 100 });
    }
    // The lower note of a chord is not sung.
    state.patterns[0].put(Hit::Note { step: 5, note: 60, steps: 4, strength: 100 });
    let mut b = Bench::new(PANEL, Midi::new(PANEL, Arc::new(Mutex::new(book())), Ok(state)).with_voice(true));
    b.run_ms(20);
    b
}

/// Words of a voice that buzzes at 120 Hz.
fn words(count: usize) -> Vec<Word> {
    let said: Vec<i16> = (0..200 * MS).map(|i| if i % 400 < 40 { 8000 } else { -800 }).collect();
    vec![Word::new(&said); count]
}

#[test]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // places in a sound of seconds
fn a_line_is_sung_from_the_next_bar_on_a_word_a_note_and_round_again() {
    let mut b = singer();
    b.click("SING");
    assert!(!b.app.begin_song(), "nothing plays: it is spoken");
    b.click("PLAY");
    b.run_ms(400);
    assert!(b.app.begin_song() && b.app.singing());
    b.run_ms(1000);
    b.app.sing(words(5));
    b.run_ms(4300);
    assert!(b.app.singing());
    b.run_ms(1000);
    assert!(!b.app.singing() && b.app.playing().is_some(), "it is through, and the music goes on");
    assert_eq!(b.app.sung(), 5);
    let sound = b.sound();
    let found = onsets(&sound, 0);
    assert_onsets(&found, &[0.0, 600.0, 1200.0, 2400.0, 3000.0]);
    // PLAY was clicked at 20 ms, the first bar began 100 ms later, and a sound is on the tape 80 ms before it is heard.
    assert!((found[0] - 2520.0).abs() < 85.0, "{found:?}");
    for (begin, note) in found.iter().zip([48, 52, 55, 48, 52]) {
        let word = &sound[(begin * 48.0) as usize..][..450 * MS];
        assert!(word[440 * MS..].iter().any(|s| *s != 0), "as long as the note");
        assert!(silent(&sound[(begin * 48.0) as usize + 451 * MS..][..100 * MS]));
        // An octave below the keys.
        let wave = 48_000.0 / (440.0 * (f64::from(note - 69) / 12.0).exp2());
        let middle = &word[150 * MS..350 * MS];
        let unlike =
            |wave: f64| -> i64 { middle.iter().zip(&middle[wave.round() as usize..]).map(|(a, b)| i64::from(a.abs_diff(*b))).sum() };
        assert!([0.5, 0.94, 1.06, 1.5].iter().all(|other| unlike(wave) * 2 < unlike(wave * other)), "not on {note}");
    }
}

#[test]
fn a_song_ends_when_it_is_told_to_or_has_no_music_and_the_next_one_begins_anew() {
    let mut b = singer();
    for ends in ["SING", "PLAY", "RELEASE ALL", "STOP", "PATTERN"] {
        if !b.app.sing {
            b.click("SING");
        }
        b.app.pattern = 0;
        b.click("PLAY");
        assert!(b.app.begin_song());
        b.app.sing(words(30));
        b.run_ms(2700);
        assert!(b.app.singing() && b.app.sung() > 0);
        match ends {
            "STOP" => b.input(Input::Stop),
            _ => b.click(ends),
        }
        b.run_ms(20);
        assert!(!b.app.singing(), "{ends}");
        let ended = end(&b);
        b.app.sing(words(30));
        b.run_ms(3000);
        assert!(silent(&b.sound()[ended + 30 * MS..]), "{ends}");
        if b.app.playing().is_some() {
            b.click("PLAY");
        }
    }
}

/// How little a sound is like itself a wave of `note` later: 0 for that note alone.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)] // a sound of seconds
fn unlike(sound: &[i16], note: i32) -> f64 {
    let wave = 48_000.0 / (440.0 * (f64::from(note - 69) / 12.0).exp2());
    let sum = |values: &mut dyn Iterator<Item = u32>| values.map(f64::from).sum::<f64>().max(1.0);
    sum(&mut sound.iter().zip(&sound[wave.round() as usize..]).map(|(a, b)| u32::from(a.abs_diff(*b))))
        / sum(&mut sound.iter().map(|s| u32::from(s.unsigned_abs())))
}

#[test]
fn a_line_stays_with_the_beat_when_that_changes_and_never_sings_two_words_at_once() {
    // Two bars of a voice that holds each note until the next. A knob turns while its first word sounds.
    for (knob, times) in [("TEMPO +", 12), ("TEMPO -", 6), ("SWING +", 10), ("RATE -", 2)] {
        let mut state = State::default();
        for (step, note) in [(1, 60), (10, 67)] {
            state.patterns[0].put(Hit::Note { step, note, steps: 16, strength: 100 });
        }
        state.master = 0;
        let mut b = Bench::new(PANEL, Midi::new(PANEL, Arc::new(Mutex::new(book())), Ok(state)).with_voice(true));
        b.run_ms(20);
        for button in ["SING", "PLAY"] {
            b.click(button);
        }
        assert!(b.app.begin_song());
        b.app.sing(words(4));
        while b.app.sung() == 0 {
            b.run_ms(20);
        }
        b.run_ms(400);
        for _ in 0..times {
            b.click(knob);
        }
        // From 150 ms after the beginning of each of the next words on: its own note and no other.
        for bar_note in [55, 48, 55] {
            let low = b.app.position.unwrap() < 9;
            while (b.app.position.unwrap() < 9) == low {
                b.run_ms(20);
            }
            b.run_ms(300);
            let sound = b.sound();
            let now = sound.len() - 80 * MS;
            let found = unlike(&sound[now - 150 * MS..now], bar_note);
            assert!(found < 0.2, "{knob}: {found} from {bar_note}");
        }
        assert_eq!((b.app.singing(), b.app.sung()), (true, 4), "{knob}");
        b.run_ms(3000);
        assert!(!b.app.singing() && b.app.playing().is_some(), "{knob}");
    }
}

#[test]
fn a_word_that_was_planned_and_not_sung_does_not_count() {
    // A person who takes over has the speaker hushed first, and then what plays ended.
    for taken_over in [false, true] {
        for after in (2000..3600).step_by(20) {
            let mut b = singer();
            b.click("SING");
            b.click("PLAY");
            assert!(b.app.begin_song());
            b.app.sing(words(30));
            b.run_ms(after);
            if taken_over {
                b.host.sound.hush();
                b.app.end(Some("a person has taken over"), &b.host);
            } else {
                b.click("SING");
            }
            b.run_ms(600);
            assert_eq!(onsets(&b.sound(), 0).len(), b.app.sung(), "after {after} ms, {taken_over}");
        }
    }
}

#[test]
fn a_pad_that_repeats_is_recorded_as_it_sounds_while_a_line_is_sung_and_cut_off() {
    for taken_over in [false, true] {
        for after in (2100..2400).step_by(20) {
            let mut b = singer();
            for button in ["SING", "3 Hat", "RATE -", "RATE -", "REC", "HOLD", "PLAY", "3 Hat"] {
                b.click(button);
            }
            assert!(b.app.begin_song());
            b.app.sing(words(30));
            b.run_ms(after);
            // One each step, from the first on, up to what is on its way to the speaker.
            let sounded = whole((b.app.place(b.host.sound.now() + LEAD) - 1e-6).ceil());
            if taken_over {
                b.host.sound.hush();
                b.app.end(Some("a person has taken over"), &b.host);
            } else {
                b.click("SING");
                b.click("3 Hat");
            }
            let hats = b.app.state.patterns[0].hits.iter().filter(|h| matches!(h, Hit::Pad { .. })).count();
            assert_eq!(hats as u64, sounded, "after {after} ms, {taken_over}");
        }
    }
}

/// A tape that takes some sounds of keys and pads and some words, and refuses the next.
struct Refusing {
    tape: Arc<dyn droid_sound::Voices>,
    left: Mutex<(usize, usize)>,
}

impl Speaker for Refusing {
    fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
        self.tape.play(pcm)
    }
}

impl droid_sound::Voices for Refusing {
    fn mixes(&self) -> bool {
        true
    }
    fn connected(&self) -> bool {
        true
    }
    fn say(&self, pcm: &[i16]) -> Result<Duration, RobotError> {
        self.tape.say(pcm)
    }
    fn now(&self) -> Instant {
        self.tape.now()
    }
    fn press(&self, sound: Vec<i16>, key: Option<usize>, at: Instant) -> Result<Begun, RobotError> {
        let left = &mut self.left.lock().unwrap().0;
        *left = left.checked_sub(1).ok_or(RobotError::SoundBusy)?;
        self.tape.press(sound, key, at)
    }
    fn sing(&self, word: Vec<i16>, key: usize, at: Instant) -> Result<Begun, RobotError> {
        let left = &mut self.left.lock().unwrap().1;
        *left = left.checked_sub(1).ok_or(RobotError::SoundBusy)?;
        self.tape.sing(word, key, at)
    }
    fn release(&self, key: usize) {
        self.tape.release(key);
    }
    fn hush(&self) {
        self.tape.hush();
    }
    fn set_volume(&self, percent: u32) {
        self.tape.set_volume(percent);
    }
    fn broke_off(&self) -> bool {
        false
    }
}

#[test]
fn what_the_speaker_refuses_is_neither_counted_nor_recorded() {
    for takes in 0..4 {
        let mut b = singer();
        b.host.sound = Arc::new(Refusing { tape: Arc::clone(&b.host.sound), left: Mutex::new((usize::MAX, takes)) });
        b.click("SING");
        b.click("PLAY");
        assert!(b.app.begin_song());
        b.app.sing(words(30));
        b.run_ms(6000);
        assert!(!b.app.singing() && b.app.playing().is_none(), "the music ends with the first refusal");
        // The word before it may be planned still, and is not heard then.
        let heard = onsets(&b.sound(), 0).len();
        assert_eq!((b.app.sung(), heard <= takes), (heard, true), "{takes} taken");

        // The same for a pad that repeats: a hat each step of 150 ms.
        let mut b = midi();
        b.click("3 Hat");
        b.run_ms(1000);
        for button in ["RATE -", "RATE -", "REC", "HOLD", "PLAY"] {
            b.click(button);
        }
        let before = b.sound().len();
        b.host.sound = Arc::new(Refusing { tape: Arc::clone(&b.host.sound), left: Mutex::new((takes, 0)) });
        b.click("3 Hat");
        b.run_ms(3000);
        assert!(b.app.playing().is_none());
        let hats = b.app.state.patterns[0].hits.iter().filter(|h| matches!(h, Hit::Pad { .. })).count();
        assert_eq!(hats, onsets(&b.sound(), before).len(), "{takes} taken");
    }
}

#[test]
fn only_a_droid_with_a_voice_and_a_speaker_that_mixes_can_sing() {
    let mut b = midi();
    b.run_ms(20);
    assert!(!b.names().contains(&"SING".to_owned()) && !b.app.guide().contains("sing"));
    let mut b = singer();
    assert!(b.names().contains(&"SING".to_owned()) && b.app.guide().contains("PLAY and SING"));
    b.click("PLAY");
    assert!(!b.app.begin_song(), "SING is off");
    b.host.sound = Arc::new(droid_sound::Desk::new(Arc::new(Whole::default())));
    b.run_ms(20);
    assert!(!b.names().contains(&"SING".to_owned()));
}
