//! The droid's tabs, clicked and typed on as a model does: a whole run on fakes.

#![allow(clippy::unwrap_used)]

mod support;

use droid_apps::me;
use droid_apps::notes::{Edit, Tool};
use droid_model::Key;
use droid_runner::apps::{Tab, TabButton, place};
use droid_runner::panel::{Field, PanelButton};
use droid_runner::serve::folder::EventKind;
use droid_runner::{Panel, moves::Motion};
use portos_cloud::agent_runs::{DesiredState, ExitReason, RunCallError, RunStatus};
use support::{Plan, Rig, middle, until};

fn at(tab: Tab, button: TabButton) -> (u32, u32) {
    place(Panel::new(1024, 576), tab, button).unwrap()
}

fn clicks(rig: &Rig, tab: Tab, button: TabButton) {
    assert!(rig.model.click(at(tab, button)), "no call to click in");
}

fn opens(rig: &Rig, tab: Tab) {
    clicks(rig, Tab::Drive, TabButton::Open(tab));
}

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

/// Waits until the piano has started, and says how much of it was played by then.
fn sounds(rig: &Rig, after: usize) -> usize {
    until("the piano to sound", || rig.device.streamed().len() > after);
    rig.device.streamed().len()
}

/// Waits until the piano is silent: well before a held note would end by itself.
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
    for tab in [Tab::Piano, Tab::Notes, Tab::Me, Tab::Drive] {
        for esc in [false, true] {
            opens(&rig, tab);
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
fn opening_another_tab_lets_go_of_the_move_that_is_held() {
    let rig = Rig::working(&Plan::default());
    assert!(rig.model.key(Key::ARROW_LEFT, true));
    until("the robot to keep turning", || rig.moves() > 2);
    opens(&rig, Tab::Notes);
    until("the robot to stand", || !rig.device.sim().moving());
    let moves = rig.moves();
    std::thread::sleep(std::time::Duration::from_millis(300)); // nothing is to happen in this time
    assert!(rig.moves() <= moves + 1 && !rig.device.sim().moving(), "it does not turn on");
}

#[test]
fn a_piano_key_sounds_until_it_is_let_go_or_the_droid_is_stopped() {
    let rig = Rig::working(&Plan::default());
    rig.device.stream();
    opens(&rig, Tab::Piano);
    let a = Key::letter('A').unwrap();
    let key = at(Tab::Piano, TabButton::Key(4));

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
                opens(&rig, Tab::Notes);
                opens(&rig, Tab::Piano);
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

#[test]
fn a_recorded_tune_is_a_macro_in_the_next_run() {
    let mut rig = Rig::working(&Plan::default());
    opens(&rig, Tab::Piano);
    clicks(&rig, Tab::Piano, TabButton::Record);
    types(&rig, "adg");
    clicks(&rig, Tab::Piano, TabButton::Record);
    clicks(&rig, Tab::Piano, TabButton::SaveTune);
    // The writer is open on the device's tab, and waits for the name.
    types(&rig, "hooray");
    rig.clicks(PanelButton::Save);
    let file = rig.path().join("devices/9c1e/macros.json");
    until("the macro to be saved", || std::fs::read_to_string(&file).is_ok_and(|m| m.contains("hooray") && m.contains("keys ")));
    rig.stop.stop();
    rig.ends(ExitReason::Renew);

    let rig = rig.next(|rig| rig.port_os.ask("t2", "play the tune"));
    rig.ready();
    let played = rig.device.played().len();
    rig.types_in(Field::Move, "\u{266a}hooray");
    rig.clicks(PanelButton::Go);
    until("the tune", || rig.device.played().len() > played);
}

#[test]
fn notes_are_there_in_the_next_run() {
    let mut rig = Rig::working(&Plan::default());
    opens(&rig, Tab::Notes);
    types(&rig, "The ball is red");
    clicks(&rig, Tab::Notes, TabButton::SavePicture);
    assert!(rig.model.click((390, 435)), "Insert image, which is there once there is a picture");
    clicks(&rig, Tab::Notes, TabButton::Edit(Edit::Tool(Tool::Draw)));
    assert!(rig.model.hold(&[(400, 200), (450, 220), (500, 300)]) && rig.model.let_go());
    rig.pass_until("the notebook to be written", || has(&rig, "The ball is red"));
    clicks(&rig, Tab::Notes, TabButton::Edit(Edit::Tool(Tool::Text)));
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
    opens(&rig, Tab::Notes);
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
    opens(&rig, Tab::Notes);
    types(&rig, "a new start");
    rig.pass_until("the notebook to be written", || has(&rig, "a new start"));
    assert_eq!(std::fs::read_to_string(rig.path().join("notebook/damaged-00000001.json")).unwrap(), "{\"pages\": [");
    rig.port_os.want(DesiredState::Ended);
    rig.ends(ExitReason::UserStopped);
    assert!(rig.wrote(EventKind::Error, "The notebook was damaged"));
}

#[test]
fn a_notebook_that_cannot_be_written_is_tried_again() {
    let rig = Rig::working(&Plan::default());
    let folder = rig.path().join("notebook");
    std::fs::write(&folder, "in the way").unwrap();
    opens(&rig, Tab::Notes);
    types(&rig, "patience");
    rig.pass_until("the failure to be noted", || rig.wrote(EventKind::Error, "The notebook could not be saved"));
    std::fs::remove_file(&folder).unwrap();
    rig.pass_until("the notebook to be written", || has(&rig, "patience"));
}

#[test]
fn a_robot_that_is_slow_to_take_a_sound_is_stopped_all_the_same() {
    let mut rig = Rig::working(&Plan::default());
    let slow = std::time::Duration::from_secs(4);
    rig.device.slow_speaker(slow);
    rig.drives();
    opens(&rig, Tab::Piano);
    let started = std::time::Instant::now();
    clicks(&rig, Tab::Piano, TabButton::Key(0));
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
    opens(&rig, Tab::Notes);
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
    opens(&rig, Tab::Notes);
    clicks(&rig, Tab::Notes, TabButton::Edit(Edit::Tool(Tool::Draw)));
    assert!(rig.model.hold(&[(100, 100), (200, 200)]));
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    assert_eq!(notebook(&rig).unwrap()["lines"][0].as_array().unwrap().len(), 2);
}

#[test]
fn single_keys_are_typed_on_the_page() {
    let rig = Rig::working(&Plan::default());
    opens(&rig, Tab::Notes);
    for key in [Key::letter('H').unwrap(), Key::digit(1).unwrap()] {
        assert!(rig.model.key(key, true) && rig.model.key(key, false));
    }
    rig.pass_until("the notebook to be written", || has(&rig, "H1"));
}

/// Clicks a button of the Me tab.
fn changes(rig: &Rig, edit: me::Edit) {
    clicks(rig, Tab::Me, TabButton::Me(edit));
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
    opens(rig, Tab::Me);
    assert_eq!(answered(rig, before), "read what is saved");
}

/// Clicks Save twice, and says what came of it.
fn saves(rig: &Rig) -> String {
    let before = answers(rig).len();
    changes(rig, me::Edit::Save);
    changes(rig, me::Edit::Save);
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
    changes(&rig, me::Edit::Name);
    types(&rig, "Rover");
    changes(&rig, me::Edit::Think(me::Effort::Low));
    changes(&rig, me::Edit::Save);
    assert_eq!(saved_name(&rig), "Droid", "one click only asks");
    let before = answers(&rig).len();
    changes(&rig, me::Edit::Save);
    assert_eq!(answered(&rig, before), "Saved for your next session. Saves left: 19");
    assert_eq!(saved_name(&rig), "Rover");
    assert_eq!(rig.port_os.saved_settings().unwrap().effort.as_deref(), Some("LOW"));
    rig.pass_until("the change to be noted", || rig.wrote(EventKind::AgentMessage, "changed its thinking effort"));

    // It thinks better of it, with the same clicks.
    opens(&rig, Tab::Notes);
    reads_itself(&rig);
    changes(&rig, me::Edit::Name);
    types(&rig, "Max");
    saves(&rig);
    assert_eq!(saved_name(&rig), "Max");
    changes(&rig, me::Edit::Name);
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
    changes(&rig, me::Edit::Save);
    rig.port_os.owner_saves(|p| p.settings.instructions = "Be kind to the cat. Never go into the nursery, please.".into());
    opens(&rig, Tab::Notes);
    let before = answers(&rig).len();
    opens(&rig, Tab::Me);
    assert_eq!(answered(&rig, before), "Not saved: instructions changed meanwhile. That is shown now: put yours in again");
    changes(&rig, me::Edit::Save);
    changes(&rig, me::Edit::Save);
    types(&rig, " Hum.");
    assert!(saves(&rig).starts_with("Saved for your next session"));
    assert_eq!(rig.port_os.saved_settings().unwrap().instructions, "Be kind to the cat. Never go into the nursery, please. Hum.");

    rig.port_os.owner_saves(|p| p.self_editing = false);
    reads_itself(&rig);
    let calls = rig.port_os.profile_calls();
    types(&rig, " Dance.");
    changes(&rig, me::Edit::Save);
    changes(&rig, me::Edit::Save);
    rig.pass(support::SECOND);
    assert_eq!(rig.port_os.profile_calls(), calls, "it does not even ask");
}

#[test]
fn a_run_that_port_os_does_not_answer_keeps_its_notes_to_itself() {
    let rig = Rig::working(&Plan::default());
    opens(&rig, Tab::Notes);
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
