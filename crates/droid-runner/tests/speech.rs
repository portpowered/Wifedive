//! What the model writes is said aloud: with a tone for a voice, a scripted model and a simulated
//! robot. No voice model, no robot and no account.

#![allow(clippy::unwrap_used, clippy::panic, clippy::cast_precision_loss)]

mod support;

use std::time::{Duration, Instant};

use droid_devices::RobotError;
use droid_model::Key;
use droid_runner::apps::{Tab, TabButton, place};
use droid_runner::panel::{Field, Panel, PanelButton};
use droid_runner::serve::folder::EventKind;
use portos_cloud::agent_runs::{DesiredState, ExitReason, RunStatus};
use portos_testkit::droid::ToneVoice;
use support::{Plan, Rig, SECOND, middle, until};

#[test]
fn what_the_model_writes_is_said_once_in_order_and_noted() {
    let rig = Rig::working(&Plan::default());
    assert!(rig.model.told()[0].contains("You have a voice") && !rig.model.told()[0].contains("cannot speak"));
    rig.writes("Hi! I'm in the kitchen 👋");
    rig.writes("🎉");
    rig.writes("Bye.");
    until("three sentences", || rig.said(&["Hi!", "I'm in the kitchen", "Bye."]));
    rig.pass_until("the events", || rig.wrote(EventKind::AgentMessage, "Said aloud: Bye."));
    assert!(rig.wrote(EventKind::AgentMessage, "Said aloud: Hi! I'm in the kitchen"));
    assert_eq!(rig.voice.asked().len(), 3, "nothing is asked of the voice for a symbol");
}

#[test]
fn an_agent_that_ends_the_session_says_goodbye_first() {
    let mut rig = Rig::working(&Plan::default());
    rig.voice.stick(true);
    rig.writes("Good night. Sleep well.");
    until("the voice to be at work", || rig.voice.asked() == ["Good night."]);
    rig.clicks(PanelButton::EndSession);
    rig.clicks(PanelButton::EndSession);
    rig.pass(SECOND * 5);
    assert!(!rig.over(), "it has not said it yet");
    rig.voice.stick(false);
    until("both sentences", || rig.said(&["Good night.", "Sleep well."]));
    rig.ends(ExitReason::UserStopped);
}

#[test]
fn an_agent_that_cannot_get_its_goodbye_out_ends_the_session_all_the_same() {
    let mut rig = Rig::working(&Plan::default());
    rig.voice.stick(true);
    rig.writes("Good night.");
    until("the voice to be at work", || rig.voice.asked() == ["Good night."]);
    rig.clicks(PanelButton::EndSession);
    rig.clicks(PanelButton::EndSession);
    rig.pass(SECOND * 21);
    rig.ends(ExitReason::UserStopped);
    assert!(rig.said(&[]));
}

/// Another run would carry on, and know nothing of the end.
#[test]
fn a_key_that_runs_out_during_the_goodbye_does_not_keep_the_session_open() {
    let mut rig = Rig::working(&Plan { keys: SECOND * 300, ..Plan::default() });
    rig.voice.stick(true);
    // To just before the run is renewed at the latest, never at rest.
    for _ in 0..175 {
        rig.clicks(PanelButton::Stop);
        rig.pass(SECOND);
    }
    rig.writes("Good night.");
    until("the voice to be at work", || rig.voice.asked() == ["Good night."]);
    rig.clicks(PanelButton::EndSession);
    rig.clicks(PanelButton::EndSession);
    rig.ends(ExitReason::UserStopped);
}

#[test]
fn speech_waits_for_another_sound() {
    let rig = Rig::working(&Plan::default());
    assert!(rig.model.enter(middle(PanelButton::Field(Field::Notes)), "C5 E5 G5"));
    until("the notes", || rig.device.played().len() == 1);
    rig.writes("Hello.");
    until("the words after the notes", || rig.device.played().len() == 2);
    assert_eq!(rig.device.played()[1], ToneVoice::tone("Hello."));
}

/// How loud a tone of `hz` is in each 50 ms of `sound`.
fn loudness(sound: &[i16], hz: f64) -> Vec<f64> {
    let window = |w: &[i16]| {
        let (mut re, mut im) = (0.0, 0.0);
        for (i, &x) in w.iter().enumerate() {
            let (sin, cos) = (std::f64::consts::TAU * hz * i as f64 / 48_000.0).sin_cos();
            (re, im) = (re + f64::from(x) * cos, im + f64::from(x) * sin);
        }
        2.0 * f64::hypot(re, im) / w.len() as f64
    };
    sound.as_chunks::<2400>().0.iter().map(|w| window(w)).collect()
}

/// The tone that is said ([`ToneVoice`]), and the E4 of the piano.
const SAID_HZ: f64 = 480.0;
const E4_HZ: f64 = 329.63;
const LOUD: f64 = 2500.0;

/// Holds E4 on the piano of a device that takes sound as it comes, until it sounds.
fn holds_a_key(rig: &Rig) {
    rig.device.stream();
    let on_piano = |button| place(Panel::new(1024, 576), Tab::Piano, button).unwrap();
    assert!(rig.model.click(place(Panel::new(1024, 576), Tab::Drive, TabButton::Open(Tab::Piano)).unwrap()));
    assert!(rig.model.hold(&[on_piano(TabButton::Key(4))]));
    until("the key to sound", || loudness(&rig.device.streamed(), E4_HZ).len() > 3);
}

/// Waits until nothing more is played; all that was.
fn all_of_it(rig: &Rig) -> Vec<i16> {
    let deadline = Instant::now() + support::DEADLINE;
    let mut last = (rig.device.streamed().len(), Instant::now());
    while last.1.elapsed() < Duration::from_millis(300) {
        assert!(Instant::now() < deadline, "it never ends");
        let now = rig.device.streamed().len();
        if now != last.0 {
            last = (now, Instant::now());
        }
        std::thread::sleep(Duration::from_millis(5)); // a poll interval inside a deadline loop
    }
    rig.device.streamed()
}

#[test]
fn a_sentence_is_said_while_the_piano_plays_which_is_quieter_meanwhile() {
    let mut rig = Rig::working(&Plan::default());
    holds_a_key(&rig);
    // 200 ms each.
    rig.writes("I am playing the piano for you right now. Can you hear the two of us at one time??");
    until("both sentences", || loudness(&rig.device.streamed(), SAID_HZ).iter().filter(|&&l| l > LOUD).count() >= 7);
    let before = rig.device.streamed().len();
    until("the key to go on", || rig.device.streamed().len() > before + 24_000);
    assert!(rig.model.key(Key::ESCAPE, true) && rig.model.key(Key::ESCAPE, false));
    let heard = all_of_it(&rig);
    assert!(rig.device.played().is_empty(), "nothing goes past the mixer");

    let (said, key) = (loudness(&heard, SAID_HZ), loudness(&heard, E4_HZ));
    assert!(said.iter().all(|&l| l < 6500.0), "one sentence after the other: {said:?}");
    let speech: Vec<usize> = (0..said.len()).filter(|&i| said[i] > LOUD).collect();
    assert!((7..=10).contains(&speech.len()), "{said:?}");
    // Once the key is all the way down.
    let (alone, beside) = (key[1], key[speech[2]]);
    assert!((0.4..0.65).contains(&(beside / alone)), "{beside} beside speech, {alone} alone");
    let after = key[speech[speech.len() - 1] + 3];
    assert!((0.85..1.15).contains(&(after / alone)), "{after} after speech, {alone} alone");

    rig.port_os.want(DesiredState::Ended);
    rig.ends(ExitReason::UserStopped);
    let speaker: Vec<_> = rig.recorded("traces").into_iter().filter(|row| row["kind"] == "speaker").collect();
    assert_eq!(speaker.len(), 1, "how the sound went out is noted once: {speaker:?}");
    assert_eq!(speaker[0]["frames"], heard.len() / 960);
    assert!(speaker[0]["late_frames"].is_u64() && speaker[0]["longest_stall_ms"].as_u64() > Some(0));
}

#[test]
fn a_person_who_takes_over_ends_the_piano_and_not_the_sentence() {
    let rig = Rig::working(&Plan::default());
    holds_a_key(&rig);
    let sentence =
        "This is one long sentence, and it is said to its end, whatever happens to the piano and whoever has the droid in the meantime.";
    rig.writes(sentence);
    until("the sentence to begin", || loudness(&rig.device.streamed(), SAID_HZ).iter().any(|&l| l > LOUD));
    rig.port_os.want(DesiredState::Paused);
    rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
    let heard = all_of_it(&rig);
    let said = loudness(&heard, SAID_HZ).iter().filter(|&&l| l > LOUD).count();
    let long = sentence.len() / 10;
    assert!((long - 1..=long + 1).contains(&said), "{said} of {long}");
    assert!(heard.len() < 48_000 * 7 / 2, "the key is let go well before it would end by itself");
}

#[test]
fn nothing_is_said_while_a_person_drives_and_what_waited_is_gone() {
    let rig = Rig::working(&Plan::default());
    rig.voice.stick(true);
    rig.writes("One. Two.");
    rig.writes("Three.");
    until("the voice to be at work", || rig.voice.asked() == ["One."]);
    rig.port_os.want(DesiredState::Paused);
    rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
    rig.voice.stick(false);
    rig.writes("Four.");
    rig.pass(SECOND * 3);
    rig.port_os.want(DesiredState::Running);
    rig.pass_until("the run to go on", || rig.port_os.status() == Some(RunStatus::Running));
    rig.writes("Five.");
    until("only what came after", || rig.said(&["Five."]));
}

#[test]
fn a_droid_that_writes_too_much_says_the_newest() {
    let rig = Rig::working(&Plan::default());
    rig.voice.stick(true);
    rig.writes("One.");
    until("the voice to be at work", || rig.voice.asked() == ["One."]);
    for text in ["Two.", "Three.", "Four.", "Five."] {
        rig.writes(text);
    }
    rig.voice.stick(false);
    until("the newest three", || rig.said(&["One.", "Three.", "Four.", "Five."]));

    rig.voice.stick(true);
    rig.writes("Six.");
    until("the voice to be at work", || rig.voice.asked().last().is_some_and(|t| t == "Six."));
    rig.writes("Seven.");
    rig.pass(SECOND * 31);
    rig.writes("Eight.");
    rig.voice.stick(false);
    until("nothing that waited too long", || rig.said(&["One.", "Three.", "Four.", "Five.", "Eight."]));
}

#[test]
fn a_text_the_speaker_stays_busy_for_is_not_said_late_and_is_no_failure() {
    let rig = Rig::working(&Plan::default());
    rig.device.no_speaker(Some(RobotError::SoundBusy));
    for (n, text) in ["One. Two.", "Three.", "Four.", "Five."].into_iter().enumerate() {
        // Half its time goes by with the voice, which does not give it more for the speaker.
        rig.voice.stick(true);
        rig.writes(text);
        until("the voice to be at work", || rig.voice.asked().len() == n + 1);
        rig.pass(SECOND * 16);
        rig.voice.stick(false);
        let sent = rig.device.refused_sounds();
        until("the speaker to be asked", || rig.device.refused_sounds() > sent);
        rig.pass(SECOND * 15);
    }
    // The speech thread still waits for the last one until it has looked at the time.
    rig.writes("Six.");
    until("the next text", || rig.voice.asked().last().is_some_and(|t| t == "Six."));
    rig.device.no_speaker(None);
    until("only the text that is still worth it", || rig.said(&["Six."]));
    assert!(!rig.events().iter().any(|e| e.summary.contains("could not speak")), "a busy speaker is no failure");
    assert_eq!(rig.voice.asked(), ["One.", "Three.", "Four.", "Five.", "Six."], "the rest of a dropped text is not made");
}

#[test]
fn a_voice_that_fails_is_noted_once_and_tried_again() {
    let rig = Rig::working(&Plan::default());
    rig.voice.broken(Some("the voice crashed"));
    rig.writes("One.");
    until("the first try", || rig.voice.asked().len() == 1);
    rig.voice.broken(None);
    rig.writes("Two.");
    until("the voice to be back", || rig.said(&["Two."]));
    rig.device.no_speaker(Some(RobotError::Unavailable("no speaker".into())));
    for n in 2..7 {
        rig.writes("Is this on?");
        until("another try", || rig.voice.asked().len() > n);
    }
    rig.writes("Still off?");
    until("the last refusal", || rig.device.refused_sounds() == 6);
    rig.device.no_speaker(None);
    rig.writes("Three.");
    until("the speaker to be back", || rig.said(&["Two.", "Three."]));
    rig.drives();
    let errors = || rig.events().iter().filter(|e| e.summary.contains("could not speak")).count();
    rig.pass_until("the events", || rig.wrote(EventKind::AgentMessage, "Said aloud: Three."));
    assert_eq!(errors(), 2, "one for each time it began to fail");
}

#[test]
fn a_run_ends_in_time_with_a_voice_that_hangs() {
    let mut rig = Rig::working(&Plan::default());
    rig.voice.stick(true);
    rig.writes("One. Two.");
    until("the voice to be at work", || rig.voice.asked().len() == 1);
    rig.port_os.want(DesiredState::Ended);
    rig.ends(ExitReason::UserStopped);
    assert_eq!(rig.device.played().len(), 0);
}

#[test]
fn a_droid_with_no_voice_is_told_so() {
    let rig = Rig::working(&Plan { speaks: false, ..Plan::default() });
    assert!(rig.model.told()[0].contains("You cannot speak"));
    assert!(!rig.model.write("Hello."), "nobody listens");
}
