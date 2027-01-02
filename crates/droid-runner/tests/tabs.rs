//! The droid's tabs, clicked and typed on as a model does: a whole run on fakes.

#![allow(clippy::unwrap_used)]

mod support;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use droid_apps::bench::spot;
use droid_apps::home::Sent;
use droid_model::Key;
use droid_own::{Answer, Asks, Built, Maker, Order, Question, Site};
use droid_runner::apps::{ACTIVE, QUIETER, Tab};
use droid_runner::moves::Motion;
use droid_runner::panel::{Panel, PanelButton};
use droid_runner::serve::folder::EventKind;
use portos_cloud::agent_runs::{DesiredState, ExitReason, RunCallError, RunStatus};
use support::{COUNTER, MINUTE, Plan, Rig, SECOND, middle, place, until};

fn types(rig: &Rig, text: &str) {
    assert!(rig.model.text(text), "no call to type in");
}

/// The notebook in the agent's folder.
fn notebook(rig: &Rig) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(rig.path().join("notebook/notebook.json")).ok()?).ok()
}

fn has(rig: &Rig, words: &str) -> bool {
    notebook(rig).is_some_and(|b| b.to_string().contains(words))
}

/// Waits until the music has started, and says how much of it was played by then.
fn sounds(rig: &Rig, after: usize) -> usize {
    until("the music to sound", || rig.device.streamed().len() > after);
    rig.device.streamed().len()
}

/// Waits until the music is silent: well before a held note would end by itself.
fn falls_silent(rig: &Rig) {
    let since = std::time::Instant::now();
    let mut last = (rig.device.streamed().len(), since);
    while last.1.elapsed() < std::time::Duration::from_millis(300) {
        assert!(since.elapsed() < std::time::Duration::from_millis(2500), "the note goes on");
        let now = rig.device.streamed().len();
        if now != last.0 {
            last = (now, std::time::Instant::now());
        }
        std::thread::sleep(std::time::Duration::from_millis(5)); // a poll interval inside a deadline loop
    }
}

#[test]
fn a_droid_is_told_of_its_tabs_and_stops_the_robot_from_each() {
    let rig = Rig::working(&Plan::default());
    assert!(rig.model.told()[0].contains("The panel has tabs"));
    for tab in [Tab::Midi, Tab::Notes, Tab::Me, Tab::Drive] {
        for esc in [false, true] {
            rig.opens(tab);
            let (moves, stops) = (rig.moves(), rig.device.count("stop"));
            assert!(rig.model.click(middle(PanelButton::Move(Motion::Forward))));
            until("the robot to be told to move", || rig.moves() > moves);
            if esc {
                assert!(rig.model.key(Key::ESCAPE, true) && rig.model.key(Key::ESCAPE, false));
            } else {
                rig.clicks(PanelButton::Stop);
            }
            until("the robot to be stopped", || rig.device.count("stop") > stops);
        }
    }
}

#[test]
fn an_app_that_is_off_has_no_tab_is_not_spoken_of_and_keeps_its_file() {
    // What it finds and what it leaves: a file that a run with the app on would set aside.
    let files = |rig: &Rig| [pads(rig), rig.path().join("notebook/notebook.json")];
    let mut rig = Rig::start(&Plan { apps: Some(&["NOTES", "THEREMIN"]), ..Plan::default() }, |rig| {
        for file in files(rig) {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        }
        std::fs::write(pads(rig), "{ damaged").unwrap();
        rig.port_os.ask("t1", "write a note");
    });
    rig.ready();
    let told = rig.model.told()[0].clone();
    assert!(told.contains("Notes: your own notebook") && told.contains("Me: your name") && !told.contains("MIDI"), "{told}");
    rig.opens(Tab::Notes);
    types(&rig, "no music today");
    rig.pass_until("the notebook to be written", || has(&rig, "no music today"));
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    let [midi, notes] = files(&rig).map(|file| std::fs::read(file).unwrap());
    assert_eq!(midi, b"{ damaged");
    assert!(!rig.wrote(EventKind::Error, "pads and patterns"));
    let unknown: Vec<_> = rig.recorded("logs").into_iter().filter(|line| line["name"] == "THEREMIN").collect();
    assert!(unknown.len() == 1 && unknown[0]["level"] == "warn", "one line for the app that there is none of: {unknown:?}");

    let mut rig = rig.next_with(Plan { apps: Some(&[]), ..Plan::default() }, |rig| rig.port_os.ask("t2", "look around"));
    rig.ready();
    let told = rig.model.told()[0].clone();
    assert!(told.contains("The panel has tabs") && !told.contains("MIDI") && !told.contains("notebook"), "{told}");
    rig.opens(Tab::Me);
    rig.pass(support::SECOND * 25);
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    assert_eq!(files(&rig).map(|file| std::fs::read(file).unwrap()), [midi, notes]);
}

#[test]
fn a_droid_whose_owner_allows_it_reaches_the_home_and_its_people() {
    let rig = Rig::working(&Plan { apps: Some(&["MESSAGES", "DEVICES"]), ..Plan::default() });
    let guide = rig.model.told().join(" ");
    assert!(guide.contains("Messages: WhatsApp") && guide.contains("Devices: what your owner has"), "{guide}");

    // Both lists come while the other tab is open too.
    rig.opens(Tab::Messages);
    rig.opens(Tab::Devices);
    until("the lamp to be there and asked how it is", || {
        rig.clicks_on(Tab::Devices, "Lamp");
        rig.street.asked() > 0
    });
    // Not at once, as a second click on the list. Once it is told, a click does nothing until it answers.
    until("the lamp to be told", || {
        rig.clicks_on(Tab::Devices, "Turn on");
        !rig.street.told().is_empty()
    });
    assert_eq!(rig.street.told(), ["lamp power/turn-on {}"]);
    rig.street.answer(Sent::Taken);
    rig.clicks_on(Tab::Devices, "Pin");

    rig.opens(Tab::Messages);
    rig.clicks_on(Tab::Messages, "Anna");
    types(&rig, "The lamp is on.");
    rig.clicks_on(Tab::Messages, "SEND");
    // Each takes the first click back: were it not so, the next SEND would send.
    for beside in [middle(PanelButton::Move(Motion::TurnLeft)), spot(Panel::new(1024, 576).scale().rect(QUIETER))] {
        assert!(rig.model.click(beside));
        rig.clicks_on(Tab::Messages, "SEND");
        assert_eq!(rig.street.written(), []);
    }
    rig.clicks_on(Tab::Messages, "SEND");
    until("the message", || rig.street.written() == [("anna's".to_owned(), "The lamp is on.".to_owned(), None)]);
    rig.street.answer(Sent::Taken);
    let kept = |app: &str| std::fs::read_to_string(rig.path().join(format!("apps/{app}/state.json"))).unwrap_or_default();
    rig.pass_until("both to be kept", || kept("devices").contains("lamp") && kept("messages").contains("anna's"));
}

#[test]
fn opening_another_tab_lets_go_of_the_move_that_is_held() {
    let rig = Rig::working(&Plan::default());
    assert!(rig.model.key(Key::ARROW_LEFT, true));
    until("the robot to keep turning", || rig.moves() > 2);
    rig.opens(Tab::Notes);
    until("the robot to stand", || !rig.device.sim().moving());
    let moves = rig.moves();
    std::thread::sleep(std::time::Duration::from_millis(300)); // nothing is to happen in this time
    assert!(rig.moves() <= moves + 1 && !rig.device.sim().moving(), "it does not turn on");
}

#[test]
fn a_key_sounds_until_it_is_let_go_or_the_droid_is_stopped() {
    let rig = Rig::working(&Plan::default());
    rig.device.stream();
    rig.opens(Tab::Midi);
    let a = Key::letter('A').unwrap();
    let key = place(Tab::Midi, "E4");

    assert!(rig.model.hold(&[key]));
    let played = sounds(&rig, 0);
    assert!(rig.model.key(a, true));
    sounds(&rig, played);
    assert!(rig.model.let_go());
    sounds(&rig, rig.device.streamed().len() + 48_000 / 2);
    assert!(rig.model.key(a, false));
    falls_silent(&rig);

    for end in ["stop", "tab", "camera", "person"] {
        let played = rig.device.streamed().len();
        assert!(rig.model.hold(&[key]));
        sounds(&rig, played);
        match end {
            "stop" => assert!(rig.model.key(Key::ESCAPE, true) && rig.model.key(Key::ESCAPE, false)),
            "camera" => {
                rig.device.freeze();
                rig.pass_until("the camera to be missed", || rig.device.opened().0 > 1);
            }
            "tab" => {
                rig.opens(Tab::Notes);
                rig.opens(Tab::Midi);
            }
            _ => {
                rig.port_os.want(DesiredState::Paused);
                rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
            }
        }
        falls_silent(&rig);
        assert!(rig.model.let_go());
    }
}

fn pads(rig: &Rig) -> PathBuf {
    rig.path().join("apps/midi/state.json")
}

/// Whether the file of the MIDI tab has something at that step.
fn has_step(rig: &Rig, step: usize) -> bool {
    std::fs::read_to_string(pads(rig)).is_ok_and(|text| {
        let kept: serde_json::Value = serde_json::from_str(&text).unwrap();
        kept["patterns"][0]["hits"].as_array().unwrap().iter().any(|hit| hit["step"] == step)
    })
}

#[test]
fn a_pattern_goes_on_while_the_picture_freezes_and_ends_when_the_camera_is_given_up() {
    let rig = Rig::working(&Plan::default());
    rig.device.stream();
    rig.opens(Tab::Midi);
    for step in ["step 1", "step 5", "step 9", "step 13"] {
        rig.clicks_on(Tab::Midi, step);
    }
    rig.clicks_on(Tab::Midi, "PLAY");
    sounds(&rig, 0);

    rig.device.freeze();
    rig.pass_until("the picture to be missed", || rig.wrote(EventKind::Error, "waiting for it to come back"));
    rig.cannot_drive();
    // More than a beat, and nothing starts the pattern again.
    sounds(&rig, rig.device.streamed().len() + 48_000 / 2);
    let reported = rig.port_os.reported();
    for _ in 0..40 {
        rig.step(std::time::Duration::from_millis(100));
    }
    assert!(rig.port_os.reported() - reported >= 12, "a person who takes over must not wait for it to end");
    rig.device.thaw();
    rig.pass(SECOND * 2);
    sounds(&rig, rig.device.streamed().len() + 48_000 / 2);
    assert_eq!(rig.device.opened(), (1, 0));

    rig.device.freeze();
    rig.pass_until("the camera to be opened again", || rig.device.opened().0 == 2);
    falls_silent(&rig);
}

#[test]
fn a_camera_that_is_open_again_makes_no_sound_before_it_shows_a_picture() {
    let rig = Rig::working(&Plan::default());
    rig.device.stream();
    rig.opens(Tab::Midi);
    rig.clicks_on(Tab::Midi, "step 1");
    rig.device.open_dark();
    rig.device.end_camera();
    rig.pass_until("the camera to be opened again", || rig.device.opened().0 == 2);
    rig.pass(SECOND);

    let before = rig.device.streamed().len();
    rig.clicks_on(Tab::Midi, "PLAY");
    rig.writes("Jingle bells!");
    rig.pass(SECOND * 3);
    assert_eq!(rig.device.streamed().len(), before);
    assert!(rig.voice.asked().is_empty() && !rig.wrote(EventKind::AgentMessage, "Jingle bells!"), "nobody can have heard it");

    rig.device.thaw();
    rig.pass(SECOND);
    rig.writes("Here I am.");
    until("the words", || rig.voice.asked() == ["Here I am."]);
    rig.clicks_on(Tab::Midi, "PLAY");
    sounds(&rig, before + 48_000 / 2);
}

#[test]
fn a_pattern_plays_on_any_tab_until_it_is_ended_and_is_there_in_the_next_run() {
    let mut rig = Rig::working(&Plan::default());
    rig.device.stream();
    rig.opens(Tab::Midi);
    for step in ["step 1", "step 9"] {
        rig.clicks_on(Tab::Midi, step);
    }
    for end in ["strip", "stop", "person"] {
        let played = rig.device.streamed().len();
        rig.clicks_on(Tab::Midi, "PLAY");
        rig.opens(Tab::Notes);
        // Two beats are 1.2 s apart: it goes on while the notebook is open.
        sounds(&rig, played + 48_000 * 2);
        match end {
            "strip" => assert!(rig.model.click(spot(Panel::new(1024, 576).scale().rect(ACTIVE)))),
            "stop" => assert!(rig.model.key(Key::ESCAPE, true) && rig.model.key(Key::ESCAPE, false)),
            _ => {
                rig.port_os.want(DesiredState::Paused);
                rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
            }
        }
        falls_silent(&rig);
        rig.opens(Tab::Midi);
    }
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    assert!(has_step(&rig, 1) && has_step(&rig, 9));

    let rig = rig.next(|rig| rig.port_os.ask("t2", "play it again"));
    rig.ready();
    rig.device.stream();
    rig.opens(Tab::Midi);
    let played = rig.device.streamed().len();
    rig.clicks_on(Tab::Midi, "PLAY");
    sounds(&rig, played + 48_000 * 2);
}

/// The loudest sample of a pattern that begins now.
fn plays_as_loud_as(rig: &mut Rig) -> u16 {
    let from = rig.device.streamed().len();
    rig.clicks_on(Tab::Midi, "PLAY");
    sounds(rig, from + 48_000);
    rig.clicks_on(Tab::Midi, "PLAY");
    falls_silent(rig);
    rig.device.streamed()[from..].iter().map(|x| x.unsigned_abs()).max().unwrap()
}

#[test]
fn the_droid_turns_its_volume_down_and_the_next_run_is_as_quiet() {
    let mut rig = Rig::working(&Plan::default());
    rig.device.stream();
    rig.opens(Tab::Midi);
    rig.clicks_on(Tab::Midi, "step 1");
    let loud = plays_as_loud_as(&mut rig);
    for _ in 0..5 {
        assert!(rig.model.click(spot(Panel::new(1024, 576).scale().rect(QUIETER))));
    }
    let half = plays_as_loud_as(&mut rig);
    assert!(half.abs_diff(loud / 2) <= 2, "{half} of {loud}");

    rig.device.end_camera();
    rig.pass_until("the camera to be opened again", || rig.device.opened().0 == 2);
    rig.pass(support::SECOND * 2);
    rig.opens(Tab::Drive);
    rig.drives();
    rig.opens(Tab::Midi);
    let reopened = plays_as_loud_as(&mut rig);
    assert!(reopened.abs_diff(half) <= 2, "{reopened} after {half}");
    rig.stop.stop();
    rig.ends(ExitReason::Renew);

    let mut rig = rig.next(|rig| rig.port_os.ask("t2", "play it again"));
    rig.ready();
    rig.device.stream();
    rig.opens(Tab::Midi);
    let again = plays_as_loud_as(&mut rig);
    assert!(again.abs_diff(half) <= 2, "{again} after {half}");
}

#[test]
fn pads_that_are_damaged_are_set_aside_and_newer_ones_left_alone() {
    for (text, note) in [("{\"version\": 1, \"pads\": [", "were damaged"), ("{\"version\": 2, \"songs\": []}", "could not be read")] {
        let mut rig = Rig::start(&Plan::default(), |rig| {
            std::fs::create_dir_all(pads(rig).parent().unwrap()).unwrap();
            std::fs::write(pads(rig), text).unwrap();
            rig.port_os.ask("t1", "play a beat");
        });
        rig.ready();
        rig.opens(Tab::Midi);
        rig.clicks_on(Tab::Midi, "step 5");
        rig.pass(support::SECOND * 25);
        rig.stop.stop();
        rig.ends(ExitReason::Renew);
        assert!(rig.wrote(EventKind::Error, &format!("The pads and patterns {note}")));
        let aside = pads(&rig).with_file_name("damaged-00000001.json");
        if note == "were damaged" {
            assert!(has_step(&rig, 5));
            assert_eq!(std::fs::read_to_string(aside).unwrap(), text);
        } else {
            assert_eq!(std::fs::read_to_string(pads(&rig)).unwrap(), text);
            assert!(!aside.exists());
        }
    }
}

#[test]
fn notes_are_there_in_the_next_run() {
    let mut rig = Rig::working(&Plan::default());
    rig.opens(Tab::Notes);
    types(&rig, "The ball is red");
    rig.clicks_on(Tab::Notes, "Save picture");
    assert!(rig.model.click((390, 435)), "Insert image, which is there once there is a picture");
    rig.clicks_on(Tab::Notes, "Draw");
    assert!(rig.model.hold(&[(400, 200), (450, 220), (500, 300)]) && rig.model.let_go());
    rig.pass_until("the notebook to be written", || has(&rig, "The ball is red"));
    rig.clicks_on(Tab::Notes, "Text");
    types(&rig, " and round");
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    let kept = notebook(&rig).unwrap();
    assert!(kept["lines"][0].as_array().unwrap().len() > 1 && kept["pins"].as_array().unwrap().len() == 1, "{kept}");
    assert!(has(&rig, "The ball is red and round"), "what was written last is kept too: {kept}");
    let pictures = || {
        std::fs::read_dir(rig.path().join("notebook"))
            .unwrap()
            .filter(|f| f.as_ref().unwrap().path().extension() == Some("png".as_ref()))
            .count()
    };
    assert_eq!(pictures(), 1);

    let rig = rig.next(|rig| rig.port_os.ask("t2", "read your notes"));
    rig.ready();
    rig.opens(Tab::Notes);
    types(&rig, "!");
    rig.pass_until("the notebook to be written", || has(&rig, "The ball is red and round!"));
    let now = notebook(&rig).unwrap();
    assert_eq!((&now["lines"], &now["pins"]), (&kept["lines"], &kept["pins"]));
}

#[test]
fn a_damaged_notebook_is_set_aside() {
    let mut rig = Rig::start(&Plan::default(), |rig| {
        std::fs::create_dir(rig.path().join("notebook")).unwrap();
        std::fs::write(rig.path().join("notebook/notebook.json"), "{\"pages\": [").unwrap();
        rig.port_os.ask("t1", "write a note");
    });
    rig.ready();
    rig.opens(Tab::Notes);
    types(&rig, "a new start");
    rig.pass_until("the notebook to be written", || has(&rig, "a new start"));
    assert_eq!(std::fs::read_to_string(rig.path().join("notebook/damaged-00000001.json")).unwrap(), "{\"pages\": [");
    rig.port_os.want(DesiredState::Ended);
    rig.ends(ExitReason::UserStopped);
    assert!(rig.wrote(EventKind::Error, "The notebook was damaged"));
}

#[test]
fn what_cannot_be_written_is_tried_again() {
    let rig = Rig::working(&Plan::default());
    let folders = ["notebook", "apps"].map(|name| rig.path().join(name));
    for folder in &folders {
        std::fs::write(folder, "in the way").unwrap();
    }
    rig.opens(Tab::Notes);
    types(&rig, "patience");
    rig.opens(Tab::Midi);
    rig.clicks_on(Tab::Midi, "step 7");
    for what in ["The notebook", "The pads and patterns"] {
        rig.pass_until("the failure to be noted", || rig.wrote(EventKind::Error, &format!("{what} could not be saved")));
    }
    for folder in &folders {
        std::fs::remove_file(folder).unwrap();
    }
    rig.pass_until("both to be written", || has(&rig, "patience") && has_step(&rig, 7));
}

#[test]
fn a_robot_that_is_slow_to_take_a_sound_is_stopped_all_the_same() {
    let mut rig = Rig::working(&Plan::default());
    let slow = std::time::Duration::from_secs(4);
    rig.device.slow_speaker(slow);
    rig.drives();
    rig.opens(Tab::Midi);
    let started = std::time::Instant::now();
    rig.clicks_on(Tab::Midi, "C4");
    let stops = rig.device.count("stop");
    rig.port_os.want(DesiredState::Paused);
    rig.pass_until("the robot to be stopped", || rig.device.count("stop") > stops);
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    assert!(started.elapsed() < slow, "nothing waited for the speaker");
}

#[test]
fn a_run_that_was_replaced_leaves_the_notebook_to_the_next() {
    let mut rig = Rig::working(&Plan::default());
    rig.opens(Tab::Notes);
    types(&rig, "kept");
    rig.pass_until("the notebook to be written", || has(&rig, "kept"));
    let file = rig.path().join("notebook/notebook.json");
    std::fs::write(&file, "the next run's").unwrap();
    types(&rig, " and lost");
    rig.port_os.failing(Some(RunCallError::Replaced));
    rig.ends(ExitReason::InternalError);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "the next run's");
}

#[test]
fn a_hurried_end_keeps_the_line_that_is_being_drawn() {
    let mut rig = Rig::working(&Plan::default());
    rig.opens(Tab::Notes);
    rig.clicks_on(Tab::Notes, "Draw");
    assert!(rig.model.hold(&[(100, 100), (200, 200)]));
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    assert_eq!(notebook(&rig).unwrap()["lines"][0].as_array().unwrap().len(), 2);
}

#[test]
fn single_keys_are_typed_on_the_page() {
    let rig = Rig::working(&Plan::default());
    rig.opens(Tab::Notes);
    for key in [Key::letter('H').unwrap(), Key::digit(1).unwrap()] {
        assert!(rig.model.key(key, true) && rig.model.key(key, false));
    }
    rig.pass_until("the notebook to be written", || has(&rig, "H1"));
}

/// Clicks a button of the Me tab.
fn changes(rig: &Rig, button: &str) {
    rig.clicks_on(Tab::Me, button);
}

/// What came of the calls the Me tab made, in order.
fn answers(rig: &Rig) -> Vec<String> {
    let trace = rig.recorded("traces");
    trace.iter().filter(|r| r["kind"] == "me").map(|r| r["what"].as_str().unwrap().to_owned()).collect()
}

/// Waits until the page has the answer to its last call, after `before` others.
fn answered(rig: &Rig, before: usize) -> String {
    rig.pass_until("the answer to be in the trace", || answers(rig).len() > before);
    answers(rig).pop().unwrap()
}

/// Opens the Me tab and waits until it knows what is saved.
fn reads_itself(rig: &Rig) {
    let before = answers(rig).len();
    rig.opens(Tab::Me);
    assert_eq!(answered(rig, before), "read what is saved");
}

/// Clicks Save twice, and says what came of it.
fn saves(rig: &Rig) -> String {
    let before = answers(rig).len();
    changes(rig, "Save");
    changes(rig, "Save");
    answered(rig, before)
}

fn saved_name(rig: &Rig) -> String {
    rig.port_os.saved_settings().unwrap().name
}

#[test]
fn a_droid_names_itself_and_is_told_from_the_next_session_on() {
    let mut rig = Rig::working(&Plan::default());
    let first = rig.model.told()[0].clone();
    assert!(first.contains("You have no name yet") && !first.contains("Your name is"), "{first}");
    reads_itself(&rig);
    changes(&rig, "Name");
    types(&rig, "Rover");
    changes(&rig, "Low");
    changes(&rig, "Save");
    assert_eq!(saved_name(&rig), "Droid", "one click only asks");
    let before = answers(&rig).len();
    changes(&rig, "Save");
    assert_eq!(answered(&rig, before), "Saved for your next session. Saves left: 19");
    assert_eq!(saved_name(&rig), "Rover");
    assert_eq!(rig.port_os.saved_settings().unwrap().effort.as_deref(), Some("LOW"));
    rig.pass_until("the change to be noted", || rig.wrote(EventKind::AgentMessage, "changed its thinking effort"));

    // It thinks better of it, with the same clicks.
    rig.opens(Tab::Notes);
    reads_itself(&rig);
    changes(&rig, "Name");
    types(&rig, "Max");
    saves(&rig);
    assert_eq!(saved_name(&rig), "Max");
    changes(&rig, "Name");
    types(&rig, "Rover");
    saves(&rig);

    // A new call in this run: it has a name now, and thinks as before.
    rig.model.drop_call("lost");
    rig.pass_until("another call", || rig.model.calls() == 2);
    let again = rig.model.told()[0].clone();
    assert!(again.contains("Your name is Rover.") && !again.contains("You have no name yet"), "{again}");
    assert_eq!(rig.model.effort(), None);
    rig.stop.stop();
    rig.ends(ExitReason::Renew);

    let rig = Rig::working(&Plan { name: "Rover", ..Plan::default() });
    let told = &rig.model.told()[0];
    assert!(told.contains("Your name is Rover.\n\nThe owner's standing instructions:\nBe kind to the cat."), "{told}");
    assert!(!told.contains("You have no name yet"), "{told}");
}

#[test]
fn what_the_owner_forbids_or_changed_meanwhile_is_not_written_over() {
    let rig = Rig::working(&Plan { name: "Rover", ..Plan::default() });
    reads_itself(&rig);
    types(&rig, " Sing.");
    rig.port_os.owner_saves(|p| p.settings.name = "Pip".into());
    assert_eq!(saves(&rig), "Not saved: changed meanwhile: name. Look, then Save again");
    assert_eq!((saved_name(&rig).as_str(), rig.port_os.saved_settings().unwrap().instructions.as_str()), ("Pip", "Be kind to the cat."));
    assert!(saves(&rig).starts_with("Saved for your next session"));
    assert_eq!(rig.port_os.saved_settings().unwrap().instructions, "Be kind to the cat. Sing.");
    assert_eq!(saved_name(&rig), "Pip", "the owner's change is kept");

    // A draft of the same text, seen as the tab is opened again.
    types(&rig, " Dance.");
    changes(&rig, "Save");
    rig.port_os.owner_saves(|p| p.settings.instructions = "Be kind to the cat. Never go into the nursery, please.".into());
    rig.opens(Tab::Notes);
    let before = answers(&rig).len();
    rig.opens(Tab::Me);
    assert_eq!(answered(&rig, before), "Not saved: instructions changed meanwhile. That is shown now: put yours in again");
    changes(&rig, "Save");
    changes(&rig, "Save");
    types(&rig, " Hum.");
    assert!(saves(&rig).starts_with("Saved for your next session"));
    assert_eq!(rig.port_os.saved_settings().unwrap().instructions, "Be kind to the cat. Never go into the nursery, please. Hum.");

    rig.port_os.owner_saves(|p| p.self_editing = false);
    reads_itself(&rig);
    let calls = rig.port_os.profile_calls();
    types(&rig, " Dance.");
    changes(&rig, "Save");
    changes(&rig, "Save");
    rig.pass(support::SECOND);
    assert_eq!(rig.port_os.profile_calls(), calls, "it does not even ask");
}

#[test]
fn a_run_that_port_os_does_not_answer_keeps_its_notes_to_itself() {
    let rig = Rig::working(&Plan::default());
    rig.opens(Tab::Notes);
    types(&rig, "before");
    rig.pass_until("the notebook to be written", || has(&rig, "before"));
    rig.port_os.failing(Some(RunCallError::Unavailable("scripted".into())));
    rig.pass(support::SECOND * 6);
    types(&rig, " after");
    rig.pass(support::SECOND * 25);
    assert!(!has(&rig, "after"), "another run may have the notebook");
    rig.port_os.failing(None);
    rig.pass_until("the notebook to be written", || has(&rig, "before after"));
}

/// Makes nothing until the test says what.
#[derive(Default)]
struct Waits(Mutex<Vec<(Order, Site)>>);

impl Asks for Waits {
    fn ask(&self, _: Question) -> droid_apps::home::Reply<Answer> {
        std::sync::mpsc::channel().1
    }
}

impl Maker for Waits {
    fn make(&self, order: Order, site: Site) {
        self.0.lock().unwrap().push((order, site));
    }
}

/// The tab takes no click for a moment after its page has changed, by the panel's clock, which is the real one.
fn settles() {
    std::thread::sleep(std::time::Duration::from_millis(700));
}

fn orders(rig: &Rig, text: &str) {
    rig.opens(Tab::Own);
    settles();
    rig.clicks_on(Tab::Own, "New app");
    settles();
    types(rig, text);
    rig.clicks_on(Tab::Own, "Build");
}

#[test]
fn an_app_the_droid_had_made_is_kept_with_what_it_saved() {
    const ON: Option<&[&str]> = Some(&["OWN"]);
    let maker = Arc::new(Waits::default());
    let mut rig = Rig::working(&Plan { apps: ON, maker: Some(Arc::clone(&maker) as _), ..Plan::default() });
    assert!(rig.model.told()[0].contains("My apps: apps that are made for you"));
    orders(&rig, "count my clicks");
    rig.pass_until("the order", || !maker.0.lock().unwrap().is_empty());
    // It waits for it, however long that is.
    rig.pass(MINUTE * 11);
    assert!(!rig.over());
    let (order, site) = maker.0.lock().unwrap().pop().unwrap();
    assert_eq!((order.request.as_str(), order.present), ("count my clicks", None));
    site.done(Ok(Built { name: "Counter".into(), source: COUNTER.into() }));
    let app = rig.path().join("apps/own/0001-counter");
    rig.pass_until("the app to be written", || app.join("0001.json").exists());
    // It has opened by itself.
    rig.pass_until("a click to be kept", || {
        rig.clicks_on(Tab::Own, "More");
        app.join("data.json").exists()
    });
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    let clicks: u32 = std::fs::read_to_string(app.join("data.json")).unwrap().parse().unwrap();

    let mut rig = rig.next_with(Plan { apps: ON, ..Plan::default() }, |rig| rig.port_os.ask("t2", "count on"));
    rig.ready();
    rig.opens(Tab::Own);
    settles();
    rig.clicks_on(Tab::Own, "Counter");
    let more = || std::fs::read_to_string(app.join("data.json")).is_ok_and(|n| n.parse::<u32>().unwrap() > clicks);
    rig.pass_until("the count to go on", || {
        rig.clicks_on(Tab::Own, "More");
        more()
    });
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
}

#[test]
fn what_was_not_finished_is_told_to_the_next_run_and_without_the_owners_word_there_is_no_such_tab() {
    let maker = Arc::new(Waits::default());
    let mut rig = Rig::working(&Plan { apps: Some(&["OWN"]), maker: Some(Arc::clone(&maker) as _), ..Plan::default() });
    orders(&rig, "a clock");
    rig.pass_until("the order", || !maker.0.lock().unwrap().is_empty());
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    assert!(rig.wrote(EventKind::StatusChanged, "was not finished: ask for it again"));
    let mut rig = rig.next(|rig| rig.port_os.ask("t2", "look around"));
    rig.ready();
    assert!(!rig.model.told()[0].contains("My apps"));
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
}
