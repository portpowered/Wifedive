//! A run whose droid holds a macro: what counts as work, what ends the hold, and what is written of it.
#![allow(clippy::unwrap_used, clippy::panic, clippy::disallowed_methods)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use droid_apps::bench::{Bench, spot};
use droid_apps::macros::Macros;
use droid_devices::{Bounds, RobotError};
use droid_moves::builtins;
use droid_moves::line::Limits;
use droid_runner::apps::{ACTIVE, Tab};
use droid_runner::macros::Book;
use droid_runner::panel::{Panel, PanelButton};
use droid_runner::serve::folder::EventKind;
use portos_cloud::agent_runs::{DesiredState, ExitReason, TaskStatus};
use portos_testkit::droid::Fault;

use support::{MINUTE, Plan, Rig, SECOND, until};

/// The run of a camera, with its first task.
fn camera(plan: &Plan) -> Rig {
    let rig = Rig::start(plan, |rig| {
        rig.device.drives(false);
        rig.port_os.ask("t1", "keep nodding");
    });
    rig.ready();
    until("the task", || rig.told("keep nodding"));
    rig
}

/// Clicks Hold and then `name`, on the camera's tab.
fn holds(rig: &Rig, name: &str) {
    let before = tilts(rig);
    let scale = Panel::new(1024, 576).scale();
    let book = Book::new(builtins(&Limits::from(&Bounds::default()), true));
    let bench = Bench::new(scale, Macros::new(scale, true, Arc::new(Mutex::new(book))));
    for button in ["Hold", &format!("macro {name}")] {
        assert!(rig.model.click(spot(bench.place(button).unwrap())));
    }
    until("the first pass", || tilts(rig) > before);
}

fn tilts(rig: &Rig) -> usize {
    rig.device.count("tilt")
}

/// The end of all: it sings to its own music while it nods.
#[test]
fn a_droid_sings_to_its_pattern_while_it_nods_and_each_of_them_is_ended_by_itself() {
    let rig = Rig::start(&Plan::default(), |rig| {
        rig.device.drives(false);
        rig.keeps_a_melody();
        rig.port_os.ask("t1", "nod and sing");
    });
    rig.ready();
    until("the task", || rig.told("nod and sing"));
    holds(&rig, "nod");
    rig.opens(Tab::Midi);
    rig.clicks_on(Tab::Midi, "PLAY");
    rig.clicks_on(Tab::Midi, "SING");
    let word = |c: char| c.to_string().repeat(40);
    let line = format!("{}, {} - {}!", word('a'), word('b'), word('c'));
    rig.writes(&line);
    let sung = || rig.device.streamed().iter().filter(|s| **s != 0).count();
    until("the voice", || sung() > 0);
    let before = tilts(&rig);
    until("the nod to go on", || tilts(&rig) > before);
    rig.pass_until("the whole line", || rig.wrote(EventKind::AgentMessage, &format!("Said aloud: {}", line.replace(" -", ""))));
    assert_eq!(rig.voice.asked().len(), 3, "each word by itself");
    assert!((120..=230).contains(&(sung() / 3 / 48)), "each as long as its note, but for its quiet ends: {}", sung() / 3 / 48);

    // Held macro, pattern, voice: the last one ends, and the others go on.
    rig.writes(&format!("{} ", word('d')).repeat(7));
    let before = sung();
    until("the voice", || sung() > before);
    let scale = Panel::new(1024, 576).scale();
    let (x, y, w, h) = scale.rect(ACTIVE);
    // The first of the strip is this wide while it is alone; of three, each is a third of the tabs.
    assert!(rig.model.click((x + w * 17 / 10, y + h / 2)));
    let d = format!("Said aloud: {}", word('d'));
    rig.pass_until("what was sung", || rig.wrote(EventKind::AgentMessage, &d));
    assert!(!rig.events().iter().any(|e| e.summary.matches(&word('d')).count() == 7), "it ends within the line");
    let before = tilts(&rig);
    until("the nod to go on", || tilts(&rig) > before);
    rig.writes(&word('e'));
    let before = sung();
    until("the voice, as the pattern still plays", || sung() > before);
}

/// What the log says of holds.
fn told(rig: &Rig) -> Vec<String> {
    let events = rig.events().into_iter().filter(|e| e.kind == EventKind::DeviceCommand);
    events.map(|e| e.summary).filter(|s| s.contains("repeated") || s.contains("step-ptz")).collect()
}

#[test]
fn a_hold_is_work_until_it_is_let_go_on_any_tab_and_two_lines_in_the_log() {
    let mut rig = camera(&Plan::default());
    holds(&rig, "nod");
    rig.pass(MINUTE * 12);
    assert!(!rig.over(), "it is not quiet for 10 minutes");
    until("the second pass", || tilts(&rig) >= 3);
    rig.opens(Tab::Midi);
    assert!(rig.model.click(spot(Panel::new(1024, 576).scale().rect(ACTIVE))));
    rig.pass_until("the end", || told(&rig).len() == 2);
    let sent = tilts(&rig);
    assert_eq!(sent % 2, 0, "the pass was finished");
    let ended = format!("nod was repeated {} times, with {sent} commands that worked: released", sent / 2);
    assert_eq!(told(&rig), ["nod is repeated every 2 s", &ended]);

    rig.pass(SECOND * 20);
    rig.port_os.want(DesiredState::Ended);
    rig.ends(ExitReason::UserStopped);
    assert_eq!(rig.saved().unwrap().state.tasks[0].status, TaskStatus::Done);
}

#[test]
fn a_change_of_container_waits_for_the_pass_and_the_next_run_is_told() {
    let mut rig = playing_until_the_keys_run_out().next(|rig| rig.port_os.ask("t1", "keep nodding"));
    rig.ready();
    let first = rig.model.told()[0].clone();
    assert!(first.contains("about to run out. Until then nod was being repeated\n"), "{first}");
    assert!(first.contains(": Music played until the run ended: Pattern A"), "{first}");
    rig.port_os.want(DesiredState::Ended);
    rig.ends(ExitReason::UserStopped);
}

#[test]
fn a_droid_whose_midi_is_off_now_is_not_told_of_the_music_before() {
    let plan = Plan { apps: Some(&["NOTES"]), ..Plan::default() };
    let mut rig = playing_until_the_keys_run_out().next_with(plan, |rig| rig.port_os.ask("t1", "keep nodding"));
    rig.ready();
    let first = rig.model.told()[0].clone();
    assert!(first.contains("Until then nod was being repeated") && !first.contains("Pattern") && !first.contains("Music"), "{first}");
    rig.port_os.want(DesiredState::Ended);
    rig.ends(ExitReason::UserStopped);
}

/// A run that nodded to a pattern until it was renewed.
fn playing_until_the_keys_run_out() -> Rig {
    let mut rig = camera(&Plan { keys: MINUTE * 14, ..Plan::default() });
    rig.device.stream();
    holds(&rig, "nod");
    rig.opens(Tab::Midi);
    rig.clicks_on(Tab::Midi, "PLAY");
    rig.pass(MINUTE * 11 + SECOND * 50);
    assert!(!rig.over(), "a hold is no quiet moment");
    while !rig.over() {
        rig.step(Duration::from_millis(100));
        // The camera is simulated in real time.
        std::thread::sleep(Duration::from_millis(5));
    }
    rig.ends(ExitReason::Renew);
    assert_eq!(tilts(&rig) % 2, 0, "the pass was finished");
    assert!(told(&rig)[1].ends_with(": the session moves to a new container"), "{:?}", told(&rig));
    rig
}

#[test]
fn a_change_of_container_does_not_wait_past_the_last_minute() {
    let mut rig = camera(&Plan { keys: MINUTE * 14, ..Plan::default() });
    rig.model.thinking(true);
    rig.pass(MINUTE * 11 + SECOND * 50);
    // Four seconds in real time; the run's clock is far quicker.
    holds(&rig, "excited");
    rig.pass(SECOND * 90);
    assert!(rig.over());
    rig.ends(ExitReason::Renew);
}

#[test]
fn a_person_who_takes_over_and_a_task_called_off_end_a_hold() {
    let rig = camera(&Plan::default());
    holds(&rig, "nod");
    rig.port_os.call_off("t1");
    rig.pass_until("the end", || told(&rig).len() == 2);
    assert!(told(&rig)[1].ends_with(": the task was called off"), "{:?}", told(&rig));

    // Hold is on already: this click turns it off, and the next one on.
    let hold = support::place(Tab::Camera, "Hold");
    assert!(rig.model.click(hold));
    holds(&rig, "nod");
    rig.port_os.want(DesiredState::Paused);
    rig.pass_until("the end", || told(&rig).len() == 4);
    assert!(told(&rig)[3].ends_with(": a person has taken over"), "{:?}", told(&rig));
}

/// The reports of ten seconds.
fn reports(rig: &Rig) -> usize {
    let before = rig.port_os.reported();
    for _ in 0..100 {
        rig.step(Duration::from_millis(100));
    }
    rig.port_os.reported() - before
}

#[test]
fn it_reports_often_only_while_something_moves() {
    let rig = camera(&Plan::default());
    assert!(reports(&rig) <= 6, "it has done nothing yet");
    holds(&rig, "nod");
    assert!(reports(&rig) >= 30, "it nods");
    rig.port_os.call_off("t1");
    rig.pass_until("the end", || told(&rig).len() == 2);
    // The last step may still be on its way.
    until("few reports after a hold", || reports(&rig) <= 6);

    let rig = Rig::working(&Plan::default());
    rig.drives();
    until("the robot to stand", || !rig.device.sim().moving());
    until("few reports after a move that ended by itself", || reports(&rig) <= 6);

    // A real vacuum never says that it has arrived.
    rig.device.hides_its_dock();
    rig.clicks(PanelButton::GoHome);
    until("the robot to be sent home", || rig.device.count("home") == 1);
    assert!(reports(&rig) >= 30, "it goes home");
    rig.pass(MINUTE * 3);
    assert!(reports(&rig) <= 6, "it is home by now");
}

#[test]
fn a_person_who_takes_over_ends_a_hold_within_half_a_second() {
    let rig = camera(&Plan::default());
    rig.pass(SECOND * 5);
    let reported = rig.port_os.reported();
    rig.pass(SECOND * 4);
    assert!(rig.port_os.reported() - reported <= 3, "every two seconds while it does nothing");
    holds(&rig, "nod");
    rig.pass(SECOND);
    let stops = rig.device.count("stop");
    rig.port_os.want(DesiredState::Paused);
    rig.pass(SECOND / 2);
    until("the stop", || rig.device.count("stop") > stops);
    rig.pass_until("the end", || told(&rig).len() == 2);
    assert!(told(&rig)[1].ends_with(": a person has taken over"), "{:?}", told(&rig));
}

#[test]
fn a_command_that_fails_ends_a_hold_and_has_a_line_of_its_own() {
    let rig = camera(&Plan::default());
    holds(&rig, "nod");
    rig.device.fault(Some(Fault::Refuse(RobotError::Unavailable("scripted".into()))));
    rig.pass_until("the end", || told(&rig).len() == 3);
    let lines = told(&rig);
    assert_eq!(lines[1], "step-ptz was refused");
    assert!(lines[2].contains("scripted"), "{lines:?}");
    let sent = tilts(&rig);
    rig.device.fault(None);
    std::thread::sleep(Duration::from_millis(2500)); // longer than a beat: nothing is to come
    assert_eq!(tilts(&rig), sent, "it is not tried again");
}
