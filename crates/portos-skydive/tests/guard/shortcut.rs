use portos_skydive_input::chord::{Chord, shortcut};
use portos_skydive_input::classify::HookEvent::{KeyDown, KeyUp};
use portos_skydive_input::classify::{Classifier, HookEvent};

use super::*;

const CTRL: u8 = 0xa2;
const ALT: u8 = 0xa4;

fn feed(g: &mut Guarded, chord: &mut Chord, classifier: &mut Classifier, event: HookEvent) {
    let epoch = g.slot.lock().unwrap().as_ref().unwrap().1.epoch();
    let binding = (!classifier.holding()).then(|| shortcut("ctrl+alt+w").unwrap());
    chord.feed(event, binding, &epoch, |e| {
        if let Some((scope, kind)) = classifier.class(e) {
            g.input(scope, kind);
        } else {
            epoch.bump();
        }
    });
}

#[test]
fn a_shortcut_during_a_command_pauses_without_a_user_input_result() {
    let (sink, log, at, go) = paused_at(1);
    let mut g = rig(QuietPeriods::default(), sink, log);
    let mut chord = Chord::default();
    let mut classifier = Classifier::new();
    let epoch = g.slot.lock().unwrap().as_ref().unwrap().1.epoch();
    let base = epoch.get();
    g.batch(1, &[json!({"type":"computer.click","button":"left"})]);
    g.step_until("mouse button down", |_| at.try_recv().is_ok());
    feed(&mut g, &mut chord, &mut classifier, KeyDown(CTRL));
    go.send(()).unwrap();
    for _ in 0..3 {
        assert_eq!(scopes(&g.frame()), NONE);
        assert_eq!(g.results(), [] as [ResultStatus; 0], "the executor is paused");
        assert_eq!(epoch.get(), base);
        assert_eq!(g.log.input_events().len(), 1);
    }
    for event in [KeyDown(ALT), KeyDown(b'W'), KeyUp(b'W'), KeyUp(ALT), KeyUp(CTRL)] {
        feed(&mut g, &mut chord, &mut classifier, event);
        assert_eq!(scopes(&g.frame()), NONE);
    }
    g.step_until("same command succeeds", |g| !g.results().is_empty());
    assert_eq!(g.results(), [ResultStatus::Succeeded]);
    assert_eq!(epoch.get(), base);
    g.finish();
}

#[test]
fn a_modifier_held_across_frames_is_physical_once_another_key_rules_out_the_shortcut() {
    let mut g = plain(QuietPeriods::default());
    let mut chord = Chord::default();
    let mut classifier = Classifier::new();
    feed(&mut g, &mut chord, &mut classifier, KeyDown(CTRL));
    for _ in 0..3 {
        assert_eq!(scopes(&g.frame()), NONE, "the shortcut is still possible");
    }
    feed(&mut g, &mut chord, &mut classifier, KeyDown(b'A'));
    assert_eq!(scopes(&g.frame()), [NackScope::Keyboard], "NACK promptly, while Ctrl is held");
    feed(&mut g, &mut chord, &mut classifier, KeyUp(b'A'));
    assert_eq!(scopes(&g.frame()), [NackScope::Keyboard]);
    feed(&mut g, &mut chord, &mut classifier, KeyUp(CTRL));
    assert_eq!(scopes(&g.frame()), [NackScope::Keyboard]);
    assert_eq!(scopes(&g.frame()), NONE);
    g.finish();
}

#[test]
fn two_shortcut_presses_with_alt_held_leave_the_epoch_and_nacks_unchanged() {
    let mut g = plain(QuietPeriods::default());
    let mut chord = Chord::default();
    let mut classifier = Classifier::new();
    let epoch = g.slot.lock().unwrap().as_ref().unwrap().1.epoch();
    let base = epoch.get();
    for event in [
        KeyDown(ALT),
        KeyDown(CTRL),
        KeyDown(b'W'),
        KeyUp(b'W'),
        KeyUp(CTRL),
        KeyDown(CTRL),
        KeyDown(b'W'),
        KeyUp(b'W'),
        KeyUp(CTRL),
        KeyUp(ALT),
    ] {
        feed(&mut g, &mut chord, &mut classifier, event);
        assert_eq!(epoch.get(), base, "{event:?}");
        assert_eq!(scopes(&g.frame()), NONE, "{event:?}");
    }
    assert!(epoch.permits(base));
    g.finish();
}
