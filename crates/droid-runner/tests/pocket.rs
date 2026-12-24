//! The voice as a program: started once a sentence, stopped at once, and given nothing it could leak.
//! `portos-fake-voice` stands in for `pocket-tts`, but for the one test that is asked for.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use droid_runner::serve::pocket::PocketVoice;
use droid_runner::serve::speech::Voice as _;
use portos_testkit::droid::fake_voice_folder;

const LIMIT: Duration = Duration::from_secs(30);

fn rig() -> (tempfile::TempDir, PathBuf, PocketVoice) {
    let home = tempfile::tempdir().unwrap();
    let work = home.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let voice = PocketVoice::new(fake_voice_folder(home.path()).unwrap(), &work).unwrap();
    (home, work, voice)
}

#[test]
fn a_sentence_becomes_sound_and_nothing_of_it_is_left() {
    let (_home, work, voice) = rig();
    for text in ["Hello.", "--help me, it says", "Größe \"5\" $HOME"] {
        let sound = voice.say(text, &|| false).unwrap();
        assert_eq!(sound.len(), text.chars().count() * 240, "5 ms a character at 48 kHz: {text}");
        assert!(sound.iter().any(|s| *s > 3000) && sound.iter().any(|s| *s < -3000));
        assert!(!work.join("speech.wav").exists());
    }
    let told: serde_json::Value = serde_json::from_slice(&std::fs::read(work.join("voice.json")).unwrap()).unwrap();
    let env: Vec<&str> = told["env"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert!(env.contains(&"HF_HUB_OFFLINE") && !env.contains(&"PATH"), "it gets no variable of the run's: {env:?}");
}

#[test]
fn what_goes_wrong_is_said_without_the_text() {
    let (_home, _work, voice) = rig();
    for (text, why) in [("crash secretword", "failed"), ("garbage secretword", "not its sound")] {
        let e = voice.say(text, &|| false).unwrap_err();
        assert!(e.contains(why) && !e.contains("secretword"), "{e}");
    }
    assert!(voice.say("Hello.", &|| false).is_ok(), "the next sentence is said");
    let e = PocketVoice::new(tempfile::tempdir().unwrap().path().into(), &std::env::temp_dir()).err().unwrap();
    assert!(e.contains("has no pocket-tts"), "{e}");
}

#[test]
fn a_voice_that_is_stopped_leaves_no_program_behind() {
    let (_home, work, voice) = rig();
    let pid = work.join("voice.pid");
    let from = Instant::now();
    assert!(voice.say("hang", &|| pid.exists() || from.elapsed() > LIMIT).is_err());
    assert!(from.elapsed() < LIMIT, "it never started");
    gone(&pid);
}

#[test]
fn a_voice_that_takes_too_long_is_ended() {
    let (_home, work, voice) = rig();
    let from = Instant::now();
    let e = voice.with_limit(Duration::from_secs(2)).say("hang secretword", &|| false).unwrap_err();
    assert!(e.contains("took longer") && !e.contains("secretword"), "{e}");
    assert!(from.elapsed() < LIMIT);
    gone(&work.join("voice.pid"));
}

/// The program that wrote its number in `file` has ended. It is waited for before `say` returns, so its
/// number is free again.
fn gone(file: &std::path::Path) {
    let pid = std::fs::read_to_string(file).unwrap();
    if cfg!(target_os = "linux") {
        assert!(!std::path::Path::new("/proc").join(pid).exists(), "it still runs");
    }
}

#[test]
#[ignore = "the real Pocket TTS: PORTOS_POCKET_TTS=<its folder> (docs/development/TESTING.md)"]
fn the_real_voice_speaks() {
    let folder = std::env::var_os("PORTOS_POCKET_TTS").expect("PORTOS_POCKET_TTS names the voice's folder");
    let work = tempfile::tempdir().unwrap();
    let voice = PocketVoice::new(folder.into(), work.path()).unwrap();
    for (text, seconds) in [("Hi.", 0.2..3.0), ("I'm in the kitchen, and the floor is clean.", 1.5..8.0)] {
        let from = Instant::now();
        let sound = voice.say(text, &|| false).unwrap();
        let length = Duration::from_millis(u64::try_from(sound.len()).unwrap() / 48);
        println!("{text:?}: {length:?} of sound in {:?}", from.elapsed());
        assert!(seconds.contains(&length.as_secs_f32()), "{length:?}");
        assert!(sound.iter().any(|s| s.unsigned_abs() > 1000), "it is silent");
    }
}
