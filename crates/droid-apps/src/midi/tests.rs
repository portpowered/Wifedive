use droid_devices::{Bounds, RobotError, Speaker};
use droid_moves::builtins;
use droid_moves::line::Limits;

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
    b.run_ms(2400);
    b.release();
    let hats = b.app.state.patterns[0].hits.iter().filter(|h| matches!(h, Hit::Pad { pad: 3, .. })).count();
    assert!((15..=16).contains(&hats), "each time a repeated pad sounds: {hats}");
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
    let mut b = midi();
    b.click("BANK A");
    b.click("6 ~look-around");
    let hits = b.app.draw(&mut Canvas::new(&mut [], 0));
    assert_eq!(hits.len(), 7 + 8 + 16 + 16 + 2 + 25);
    for ((x, y, w, h), name) in &hits {
        assert!(*w >= 24 && *h >= 32 && x + w <= 669 && y + h <= 523, "{name}");
        assert_eq!(b.names().iter().filter(|n| *n == name).count(), 1, "{name}");
        let (cx, cy) = crate::bench::spot((*x, *y, *w, *h));
        let top = under((cx, cy), |c| b.app.draw(c)).unwrap();
        assert_eq!(top, *name);
    }
}
