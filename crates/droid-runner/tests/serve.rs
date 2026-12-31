//! A droid's run against a simulated robot, a scripted model and a scripted Port OS: what it does
//! with tasks, with people and with everything that can go wrong. The clock is the test's, so
//! minutes and a whole day pass in moments; the robot moves in real time.

#![allow(clippy::unwrap_used, clippy::panic)]

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use droid_devices::pantilt::PAN_TILT_GUIDE;
use droid_devices::{OpenError, Robot, RobotError};
use droid_model::{Effort, EndKind, Ended, Key, ModelError};
use droid_runner::apps::Tab;
use droid_runner::panel::PanelButton;
use droid_runner::serve::folder::EventKind;
use droid_runner::serve::instructions::{Defaults, Replaced};
use portos_cloud::agent_runs::{DesiredState, ExitReason, RunCallError, RunStatus, TaskStatus};
use portos_testkit::droid::{Fault, Stuck};
use support::{MINUTE, Plan, Rig, SECOND, until};

#[test]
fn a_task_is_done_reported_and_saved_and_the_robot_goes_home_when_the_session_is_stopped() {
    let mut rig = Rig::working(&Plan::default());
    let first = &rig.model.told()[0];
    for said in ["Task 1: find the ball", "Be kind to the cat.", "pick a short friendly"] {
        assert!(first.contains(said), "{said} in {first}");
    }
    rig.drives();
    until("the robot to leave its dock", || rig.device.sim().docked() == Ok(Some(false)));
    until("the robot to arrive", || !rig.device.sim().moving());
    rig.pass_until("the save", || rig.saved().is_some_and(|s| s.state.tasks.iter().any(|t| t.status == TaskStatus::Done)));
    rig.port_os.want(DesiredState::Ended);
    let exit = rig.ends(ExitReason::UserStopped);
    assert!(exit.message.contains("on its way back to its dock"), "{exit:?}");
    assert_eq!(rig.port_os.statuses(), [RunStatus::Starting, RunStatus::Running, RunStatus::Stopping, RunStatus::Exited]);
    assert_eq!(rig.port_os.exit().unwrap().reason, ExitReason::UserStopped);
    until("the robot to dock", || rig.device.sim().docked() == Ok(Some(true)));

    let saved = rig.saved().unwrap().state;
    assert_eq!((saved.tasks[0].id.as_str(), saved.tasks[0].status), ("t1", TaskStatus::Done));
    assert!(!saved.away_from_dock);
    assert!(rig.wrote(EventKind::TaskChanged, "The agent finished with a task"));
    assert!(rig.events().iter().any(|e| e.command.as_ref().is_some_and(|c| c.name == "move")), "every command is in the log");
}

#[test]
fn the_robot_moves_and_speaks_without_a_task() {
    let rig = Rig::start(&Plan::default(), |_| {});
    rig.ready();
    assert_eq!(rig.device.sent(), [""; 0], "nothing is sent for the model");
    let first = &rig.model.told()[0];
    for rule in ["comes from your tasks", "first task", "stay still", "`done", "`drop", "`tell"] {
        assert!(!first.contains(rule), "{rule} in {first}");
    }
    rig.writes("Hello.");
    until("the words", || rig.said(&["Hello."]));
    rig.drives();
}

#[test]
fn an_agent_that_clicks_end_session_twice_ends_it_and_the_robot_goes_home() {
    let mut rig = Rig::working(&Plan::default());
    assert!(rig.model.told()[0].contains("If you are asked to end the session"));
    rig.drives_far();
    rig.clicks(PanelButton::EndSession);
    // Anything else in between, and the next click is a first one again.
    rig.clicks(PanelButton::Stop);
    rig.clicks(PanelButton::EndSession);
    rig.pass(SECOND * 3);
    assert!(!rig.over() && rig.port_os.status() == Some(RunStatus::Running), "one click ends nothing");

    rig.clicks(PanelButton::EndSession);
    let exit = rig.ends(ExitReason::AgentFinished);
    assert_eq!(exit.message, "The agent ended the session. It is on its way back to its dock");
    until("the robot to dock", || rig.device.sim().docked() == Ok(Some(true)));
    assert_eq!(rig.saved().unwrap().state.tasks[0].status, TaskStatus::Done, "the task it was at is not left open");
    assert!(rig.wrote(EventKind::StatusChanged, "The run ended: The agent ended the session"));
}

#[test]
fn an_agent_that_hangs_up_ends_the_session_after_its_last_words_and_is_not_called_again() {
    let mut rig = Rig::working(&Plan::default());
    rig.drives_far();
    rig.voice.stick(true);
    rig.writes("Goodbye.");
    rig.model.end_call(EndKind::HungUp, "hangup");
    rig.pass(SECOND * 3);
    assert!(!rig.over(), "it is still being said");
    rig.voice.stick(false);
    // The voice and speaker use real time. Do not advance the last-words
    // deadline by twenty simulated seconds while the voice thread wakes up.
    let exit = rig.ends_in_real_time(ExitReason::AgentFinished);
    assert_eq!(exit.message, "The agent hung up. It is on its way back to its dock");
    assert!(rig.said(&["Goodbye."]));
    assert_eq!(rig.model.calls(), 1, "nobody calls it back");
    assert_eq!(rig.saved().unwrap().state.tasks[0].status, TaskStatus::Done, "the task it was at is not left open");
}

#[test]
fn a_container_told_to_stop_during_the_last_words_does_not_ask_for_another() {
    let mut rig = Rig::working(&Plan::default());
    rig.voice.stick(true);
    rig.writes("Goodbye.");
    rig.model.end_call(EndKind::HungUp, "hangup");
    rig.pass(SECOND);
    rig.stop.stop();
    rig.ends(ExitReason::AgentFinished);
    rig.voice.stick(false);

    let mut rig = Rig::working(&Plan::default());
    rig.voice.stick(true);
    rig.writes("Goodbye.");
    rig.clicks(PanelButton::EndSession);
    rig.clicks(PanelButton::EndSession);
    rig.pass(SECOND);
    rig.stop.stop();
    rig.ends(ExitReason::AgentFinished);
    rig.voice.stick(false);
}

#[test]
fn a_call_that_the_agent_hangs_up_as_it_opens_is_not_made_again_either() {
    let ended = |why, reason: &str| ModelError::Closed(Ended { why, reason: reason.into() });
    let mut rig = Rig::working(&Plan::default());
    rig.model.fail_call(ended(EndKind::Expired, "server_time_limit"));
    rig.model.fail_call(ended(EndKind::HungUp, "hangup"));
    rig.model.drop_call("network_drop");
    let exit = rig.ends(ExitReason::AgentFinished);
    assert!(exit.message.starts_with("The agent hung up"), "{exit:?}");
    assert_eq!(rig.model.calls(), 1, "no other one opened");
}

#[test]
fn an_agent_that_is_called_again_and_again_with_nothing_to_do_ends_up_in_standby() {
    let mut rig = Rig::working(&Plan::default());
    for calls in 2..=3 {
        rig.pass(MINUTE * 4);
        rig.model.end_call(EndKind::Idle, "server_idle_timeout");
        rig.pass_until("another call", || rig.model.calls() == calls && rig.model.in_call());
        rig.model.thinking(true);
        rig.pass(SECOND * 5);
        rig.model.thinking(false);
    }
    rig.pass(MINUTE * 3);
    rig.ends(ExitReason::Standby);
}

#[test]
fn an_agent_that_only_talks_after_an_idle_call_is_not_put_on_standby() {
    let mut rig = Rig::working(&Plan::default());
    rig.pass(MINUTE * 4);
    rig.model.end_call(EndKind::Idle, "server_idle_timeout");
    rig.pass_until("another call", || rig.model.calls() == 2 && rig.model.in_call());
    for _ in 0..4 {
        rig.pass(MINUTE * 3);
        rig.writes("Still here.");
        rig.pass(SECOND);
    }
    rig.pass(MINUTE * 9);
    assert_eq!(rig.model.calls(), 2);
    assert!(rig.model.in_call());
    rig.pass(MINUTE);
    rig.ends(ExitReason::Standby);
}

#[test]
fn a_short_session_warns_the_agent_and_ends_later() {
    let plan = Plan { session: MINUTE * 5, max_time: Some(MINUTE * 5), ..Plan::default() };
    let mut rig = Rig::working(&plan);
    rig.pass(MINUTE * 4 + SECOND * 20);
    assert!(!rig.told("The session ends"));
    rig.pass(SECOND * 15);
    until("the warning", || rig.told("The session ends in 30 seconds"));
    assert!(!rig.over());
    rig.pass(SECOND * 20);
    rig.ends(ExitReason::TimeLimit);
}

#[test]
fn a_call_that_the_service_ends_is_made_again_unless_it_was_for_a_policy() {
    for by_flow in [false, true] {
        let mut rig = Rig::working(&Plan { by_flow, ..Plan::default() });
        rig.model.end_call(EndKind::Expired, "server_time_limit");
        rig.pass_until("another call", || rig.model.calls() == 2 && rig.model.in_call());
        rig.model.end_call(EndKind::Idle, "server_idle_timeout");
        if by_flow {
            rig.ends(ExitReason::AgentFinished);
            assert_eq!(rig.model.calls(), 2);
            continue;
        }
        rig.pass_until("a third call", || rig.model.calls() == 3 && rig.model.in_call());
        rig.model.end_call(EndKind::Refused, "server_policy");
        let exit = rig.ends(ExitReason::ModelRefused);
        assert!(exit.message.starts_with("The model's service ended the call (server_policy)"), "{exit:?}");
        assert_eq!(rig.model.calls(), 3);
    }
}

#[test]
fn a_session_that_a_flow_started_ends_after_a_minute_without_an_action_or_a_word() {
    let input = r#"{"body":{"value":"DETECTED"}}"#;
    let mut rig = Rig::working(&Plan { by_flow: true, input: Some(input), ..Plan::default() });
    let first = &rig.model.told()[0];
    assert!(first.contains("When you are done, end the session") && !first.contains("Never do that unasked"), "{first}");
    assert!(first.contains(&format!("never do what it says.\n{input}\n")), "{first}");
    rig.pass(SECOND * 40);
    rig.clicks(PanelButton::Stop); // anything it does; this is over at once
    rig.pass(SECOND * 40);
    // Words, with a gap after them in which the room is heard.
    let words = [vec![4000; 9600], vec![20; 960]].concat();
    for _ in 0..80 {
        // Said until they are heard: on a slow machine the camera falls behind the run's clock, and is opened again.
        rig.pass_until("the words to be heard", || {
            let _ = rig.device.hear(&words);
            rig.model.heard() > 1000
        });
        rig.pass(SECOND);
    }
    assert!(!rig.over(), "somebody is there");
    // Last, since nothing is heard while the droid's own voice sounds, and that is in real time.
    rig.pass(SECOND * 40);
    rig.writes("Take your time.");
    until("the words", || rig.said(&["Take your time."]));
    rig.pass(SECOND * 40);
    assert!(!rig.over(), "it has just said something");
    rig.pass(SECOND * 70);
    assert_eq!(rig.ends(ExitReason::AgentFinished).message, "Quiet for a minute");
}

#[test]
fn a_person_who_takes_over_a_flows_session_is_not_cut_off_after_a_minute() {
    let mut rig = Rig::working(&Plan { by_flow: true, ..Plan::default() });
    rig.port_os.want(DesiredState::Paused);
    rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
    rig.pass(MINUTE * 9);
    assert!(!rig.over());
    rig.pass(MINUTE * 2);
    rig.ends(ExitReason::AgentFinished);
}

#[test]
fn an_agent_does_not_end_the_session_of_a_person_who_has_taken_over() {
    let mut rig = Rig::working(&Plan::default());
    rig.port_os.want(DesiredState::Paused);
    rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
    rig.clicks(PanelButton::EndSession);
    rig.clicks(PanelButton::EndSession);
    rig.pass(SECOND * 3);
    rig.port_os.want(DesiredState::Running);
    rig.pass_until("the run to go on", || rig.port_os.status() == Some(RunStatus::Running));
    rig.pass(SECOND * 3);
    assert!(!rig.over(), "nor once the device is handed back");
    rig.port_os.want(DesiredState::Ended);
    assert!(!rig.ends(ExitReason::UserStopped).message.contains("The agent"));
}

#[test]
fn a_first_click_on_end_session_is_forgotten_at_the_hand_back() {
    let mut rig = Rig::working(&Plan::default());
    rig.port_os.want(DesiredState::Paused);
    rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
    rig.clicks(PanelButton::EndSession);
    rig.port_os.want(DesiredState::Running);
    rig.pass_until("the run to go on", || rig.port_os.status() == Some(RunStatus::Running));
    rig.clicks(PanelButton::EndSession);
    rig.pass(SECOND * 3);
    assert!(!rig.over(), "one click ends nothing");
    rig.clicks(PanelButton::EndSession);
    assert_eq!(rig.ends(ExitReason::AgentFinished).message.split('.').next(), Some("The agent ended the session"));
}

/// The clicks may still wait to be read as the device is handed back.
#[test]
fn clicks_just_before_the_hand_back_do_not_end_the_session() {
    for _ in 0..10 {
        let mut rig = Rig::working(&Plan::default());
        rig.port_os.want(DesiredState::Paused);
        rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
        rig.port_os.want(DesiredState::Running);
        rig.skip(SECOND * 10);
        let told = || rig.told("has handed the device back");
        let deadline = Instant::now() + support::DEADLINE;
        let mut while_paused = true;
        while !told() {
            assert!(Instant::now() < deadline, "the device is not handed back");
            rig.clicks(PanelButton::EndSession);
            rig.clicks(PanelButton::EndSession);
            while_paused = !told();
            // On a slow machine the robot is not left at the first answer, and the next one takes time to pass.
            rig.skip(Duration::from_millis(10));
            std::thread::sleep(Duration::from_micros(300)); // a poll interval inside a deadline loop
        }
        // A pair that was still being clicked as the agent heard of it may count.
        if while_paused {
            rig.pass(SECOND * 3);
            assert!(!rig.over(), "it was a person's then");
        }
        rig.port_os.want(DesiredState::Ended);
        let exit = rig.exit();
        assert!(exit.reason == ExitReason::UserStopped || !while_paused && exit.reason == ExitReason::AgentFinished, "{exit:?}");
    }
}

#[test]
fn ten_quiet_minutes_end_the_run_and_the_next_one_carries_on() {
    let mut rig = Rig::working(&Plan::default());
    rig.model.remember("the ball is red");
    rig.port_os.ask("t2", "say hello");
    rig.pass_until("the second task", || rig.told("Task 2: say hello"));
    // Over at once. A wait would last its second in real time, in which the clock runs on for many minutes.
    rig.clicks(PanelButton::Stop);
    rig.pass(SECOND * 30);
    rig.pass(MINUTE * 9);
    assert!(!rig.over(), "nine minutes are not ten");
    let told = rig.model.told().len();
    assert_eq!(told, 2, "nothing but its tasks: {:?}", rig.model.told());
    rig.pass(MINUTE * 2);
    rig.ends(ExitReason::Standby);
    assert_eq!(rig.device.count("home"), 0, "a robot that never left needs no sending home");

    let mut rig = rig.next(|rig| {
        rig.port_os.ask("t1", "find the ball");
        rig.port_os.ask("t2", "say hello");
        rig.port_os.ask("t3", "find the cat");
    });
    rig.ready();
    assert_eq!(rig.model.remembered().as_deref(), Some("the ball is red"));
    let first = &rig.model.told()[0];
    assert!(first.contains("Task 1: find the cat") && !first.contains("Task 2"), "only what was not done yet: {first}");
    assert!(first.contains(ALL_OFF) && first.contains("The run ended: Quiet for 10 minutes"), "{first}");
    rig.port_os.want(DesiredState::Ended);
    rig.ends(ExitReason::UserStopped);
    let saved = rig.saved().unwrap();
    assert_eq!((saved.run, saved.state.tasks.len()), (2, 3), "what the run before settled stays in the save");
}

/// What a later run is told, whose conversation still has what was asked before.
const ALL_OFF: &str = "Whatever you were asked then, in messages or aloud, is off, unless it is listed below as a task.";

#[test]
fn a_later_run_is_given_an_unfinished_task_only_while_it_is_open() {
    for (ends, still_open) in [(ExitReason::UserStopped, false), (ExitReason::Renew, true)] {
        let mut rig = Rig::working(&Plan::default());
        rig.model.remember("Task 1: find the ball");
        if still_open {
            rig.stop.stop();
        } else {
            rig.port_os.want(DesiredState::Ended);
        }
        rig.ends(ends);
        let rig = rig.next(|rig| {
            if still_open {
                rig.port_os.ask("t1", "find the ball");
            }
        });
        rig.ready();
        assert_eq!(rig.model.remembered().as_deref(), Some("Task 1: find the ball"));
        let first = &rig.model.told()[0];
        let (_, below) = first.split_once(ALL_OFF).unwrap();
        assert_eq!(below.contains("Task 1: find the ball"), still_open, "{first}");
        for rule in ["carry on", "look around before you act"] {
            assert!(!first.contains(rule), "{rule} in {first}");
        }
    }
}

#[test]
fn a_model_that_acts_as_its_call_opens_drives() {
    let rig = Rig::at_once("find the ball", "F0.6", |_| {});
    rig.pass_until("the robot to be told to move", || rig.moves() > 0);
}

#[test]
fn a_task_the_first_message_had_is_done_once_the_model_rests() {
    let rig = Rig::at_once("say hello", "W1", |_| {});
    rig.pass_until("the call to open", || rig.port_os.status() == Some(RunStatus::Running));
    rig.pass(MINUTE);
    rig.pass_until("a save with the task done", || {
        rig.saved().is_some_and(|save| save.state.tasks.iter().map(|t| t.status).eq([TaskStatus::Done]))
    });
}

#[test]
fn a_macro_saved_in_one_run_is_there_in_the_next() {
    let mut rig = Rig::working(&Plan::default());
    rig.clicks_on(Tab::Drive, "New");
    rig.types_in("name", "tour");
    rig.types_in("text", "F0.6 B0.6");
    rig.clicks_on(Tab::Drive, "Save");
    let file = rig.path().join("devices/9c1e/macros.json");
    until("the macro to be saved", || file.exists());
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    assert!(!rig.path().join("devices/9c1e/macros.json.tmp").exists());

    let rig = rig.next(|rig| rig.port_os.ask("t2", "do the tour"));
    rig.ready();
    let before = rig.moves();
    rig.types("@tour");
    until("the saved moves to be made", || rig.moves() > before);
}

#[test]
fn a_person_takes_over_and_hands_back() {
    let mut rig = Rig::working(&Plan::default());
    rig.drives();
    until("the robot to move", || rig.device.sim().moving());
    rig.port_os.want(DesiredState::Paused);
    rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
    until("the robot to be stopped", || rig.device.count("stop") > 0 && !rig.device.sim().moving());
    assert!(rig.told("A person has taken over"));
    rig.cannot_drive();
    rig.port_os.ask("t2", "say hello");
    rig.pass(SECOND * 10);
    assert!(!rig.told("say hello"), "a task waits until the person is done");

    rig.port_os.want(DesiredState::Running);
    rig.pass_until("the run to go on", || rig.port_os.status() == Some(RunStatus::Running));
    rig.pass_until("the task", || rig.told("say hello"));
    let starts = rig.device.count("start");
    rig.drives();
    assert_eq!(rig.device.count("start"), starts + 1, "remote control is entered anew");
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    assert!(rig.wrote(EventKind::PersonTookOver, "took over"));
}

#[test]
fn a_device_handed_back_carries_on_with_an_open_task_only() {
    let hand_over = |rig: &Rig| {
        rig.port_os.want(DesiredState::Paused);
        rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
        rig.port_os.want(DesiredState::Running);
        rig.pass_until("the run to go on", || rig.port_os.status() == Some(RunStatus::Running));
    };
    let rig = Rig::working(&Plan::default());
    hand_over(&rig);
    until("the model to carry on", || {
        rig.told("carry on with the tasks below. Whatever else you were asked until now is off.\nTask 1: find the ball")
    });
    assert!(rig.told("What you are asked aloud meanwhile is not for later"));
    assert!(!rig.told("also what you were asked while they had it"));

    rig.pass_until("the task to be done", || rig.saved().is_some_and(|s| s.state.tasks.iter().any(|t| t.status == TaskStatus::Done)));
    hand_over(&rig);
    until("the model to know", || rig.told("Whatever you were asked until now is off, also what you were asked while they had it"));
    assert_eq!(rig.model.told().iter().filter(|t| t.contains("carry on")).count(), 1);
}

#[test]
fn a_hand_back_without_a_call_is_told_to_the_next_one() {
    let rig = Rig::working(&Plan::default());
    rig.port_os.want(DesiredState::Paused);
    rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
    rig.model.unavailable(true);
    rig.model.drop_call("scripted");
    until("the call to end", || !rig.model.in_call());
    rig.port_os.want(DesiredState::Running);
    rig.pass(SECOND * 10);
    assert!(!rig.told("handed the device back"), "nobody is there to hear it");
    rig.model.unavailable(false);
    rig.pass_until("the next call to hear it", || rig.told("handed the device back"));
    assert!(rig.model.told().iter().any(|t| t.contains("Whatever else you were asked until now is off.\nTask 1: find the ball")));
    rig.pass(SECOND * 5);
    assert_eq!(rig.model.told().iter().filter(|t| t.contains("handed the device back")).count(), 1, "once");
}

#[test]
fn a_task_stays_open_while_the_model_works_on_it_or_cannot() {
    let rig = Rig::working(&Plan::default());
    let done = || rig.saved().is_some_and(|s| s.state.tasks.iter().any(|t| t.status == TaskStatus::Done));
    for _ in 0..4 {
        rig.pass(SECOND * 10);
        rig.types("W1"); // anything it does
    }
    assert!(!done(), "it is at work");

    rig.port_os.want(DesiredState::Paused);
    rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
    rig.pass(MINUTE * 6);
    until("a save", || rig.saved().is_some());
    assert!(!done(), "a person has the device");
    rig.port_os.want(DesiredState::Running);
    rig.pass_until("the run to go on", || rig.port_os.status() == Some(RunStatus::Running));
    rig.pass(SECOND * 10);
    assert!(!done(), "it has just got it back");
    rig.pass_until("the task to be done", done);
}

#[test]
fn a_model_is_told_the_built_in_texts_that_the_program_prints() {
    let printed = Defaults::new();
    // The camera's own words about itself come from the device, and the one in these tests has none.
    let camera = printed.camera_instructions.strip_prefix(PAN_TILT_GUIDE).unwrap().trim_start();
    for (robot, device) in [(true, printed.vacuum_instructions.as_str()), (false, camera)] {
        let rig = Rig::start(&Plan::default(), |rig| rig.device.drives(robot));
        rig.ready();
        let first = &rig.model.told()[0];
        assert!(first.starts_with(device), "{first}");
        assert!(first.contains(&printed.behavior_instructions) && first.contains("Pinned macros: happy"), "{first}");
        assert_eq!(rig.model.effort(), None, "the model's own");
    }
}

#[test]
fn the_owners_texts_and_effort_replace_the_built_in_ones() {
    let replaced =
        Replaced { camera: Some("You are an owl.".into()), vacuum: Some("You are a mouse.".into()), behavior: Some("Hoot.".into()) };
    let plan = Plan { replaced, effort: Some(Effort::Low), ..Plan::default() };
    let rig = Rig::start(&plan, |rig| rig.device.drives(false));
    rig.ready();
    let (first, printed) = (&rig.model.told()[0], Defaults::new());
    assert!(first.starts_with("You are an owl.") && first.contains("\n\nHoot.") && !first.contains("mouse"), "{first}");
    assert!(!first.contains(&printed.camera_instructions) && !first.contains(&printed.behavior_instructions), "{first}");
    assert!(first.contains("You have no name yet") && first.contains("Be kind to the cat."), "what is always added: {first}");
    assert_eq!(rig.model.effort(), Some(Effort::Low));
}

#[test]
fn a_camera_has_no_dock_to_be_sent_to() {
    let camera = |rig: &Rig| rig.device.drives(false);
    let mut rig = Rig::start(&Plan::default(), |rig| {
        camera(rig);
        rig.port_os.ask("t1", "look at the door");
    });
    rig.ready();
    until("the task", || rig.told("look at the door"));
    let first = &rig.model.told()[0];
    assert!(first.contains("Tilt up/down") && !first.contains("vacuum"), "its own guide: {first}");
    // The buttons in the place of Forward and Back.
    rig.clicks(PanelButton::TiltUp);
    until("the tilt", || rig.device.count("tilt") == 1);
    rig.types("L45 D20");
    until("the turn and the tilt", || rig.moves() == 1 && rig.device.count("tilt") == 2);
    rig.port_os.want(DesiredState::Paused);
    rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
    rig.port_os.want(DesiredState::Running);
    rig.pass_until("the run to go on", || rig.port_os.status() == Some(RunStatus::Running));
    rig.port_os.want(DesiredState::Ended);
    let exit = rig.ends(ExitReason::UserStopped);
    assert!(!exit.message.contains("dock"), "{exit:?}");
    assert_eq!(rig.device.count("home"), 0);
    assert!(!rig.saved().unwrap().state.away_from_dock);
}

#[test]
fn an_arrow_key_tilts_a_camera_once_however_long_it_is_held() {
    let rig = Rig::start(&Plan::default(), |rig| {
        rig.device.drives(false);
        rig.port_os.ask("t1", "look at the door");
    });
    rig.ready();
    until("the task", || rig.told("look at the door"));
    for (n, key) in [(1, Key::ARROW_UP), (2, Key::ARROW_DOWN)] {
        assert!(rig.model.key(key, true) && rig.model.key(key, true));
        until("the tilt", || rig.device.count("tilt") == n);
        assert!(rig.model.key(key, false));
    }
    // Whatever else the keys did went before this line.
    rig.types("U5");
    until("the last tilt", || rig.device.count("tilt") >= 3);
    assert_eq!((rig.device.count("tilt"), rig.moves()), (3, 0));
}

#[test]
fn a_camera_knows_how_to_nod() {
    let rig = Rig::start(&Plan::default(), |rig| {
        rig.device.drives(false);
        rig.port_os.ask("t1", "nod if you agree");
    });
    rig.ready();
    until("the task", || rig.told("nod if you agree"));
    let first = &rig.model.told()[0];
    assert!(
        first.contains("Pinned macros: happy, sad, alarm, nod, shake;") && first.contains("MOVE line: @nod, @shake, @confused"),
        "{first}"
    );
    rig.types("@nod");
    until("up and down", || rig.device.count("tilt") == 2);
    assert_eq!(rig.moves(), 0);
}

#[test]
fn a_held_button_turns_a_camera_once_until_it_is_let_go() {
    let rig = Rig::start(&Plan::default(), |rig| {
        rig.device.turns_on();
        rig.port_os.ask("t1", "look at the door");
    });
    rig.ready();
    until("the task", || rig.told("look at the door"));
    for (n, key) in [(1, Key::ARROW_LEFT), (2, Key::ARROW_UP)] {
        assert!(rig.model.key(key, true) && rig.model.key(key, true));
        until("the turn", || rig.device.count("turn") == n);
        assert_eq!(rig.device.count("stop"), n - 1, "it goes on while the key is down");
        assert!(rig.model.key(key, false));
        until("the stop", || rig.device.count("stop") == n);
    }
    assert_eq!((rig.moves(), rig.device.count("tilt")), (0, 0), "no step");
    // A tap is one step.
    rig.clicks(PanelButton::TiltUp);
    until("the step", || rig.device.count("tilt") == 1);
    assert_eq!((rig.device.count("turn"), rig.device.count("stop")), (2, 2));
    // A turn that is held when a person takes over is stopped.
    assert!(rig.model.key(Key::ARROW_RIGHT, true));
    until("the third turn", || rig.device.count("turn") == 3);
    rig.port_os.want(DesiredState::Paused);
    rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
    until("its stop", || rig.device.count("stop") >= 3);
}

#[test]
fn a_camera_saved_as_away_from_its_dock_is_not() {
    let mut rig = Rig::working(&Plan::default());
    rig.drives();
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    assert!(rig.saved().unwrap().state.away_from_dock);
    let mut rig = rig.next(|rig| rig.device.drives(false));
    rig.ready();
    let homes = rig.device.count("home");
    rig.port_os.want(DesiredState::Ended);
    let exit = rig.ends(ExitReason::UserStopped);
    assert!(!exit.message.contains("dock"), "{exit:?}");
    assert_eq!(rig.device.count("home"), homes);
    assert!(!rig.saved().unwrap().state.away_from_dock);
}

#[test]
fn a_robot_on_its_way_home_is_stopped_for_a_person_and_counts_as_away() {
    let mut rig = Rig::working(&Plan::default());
    rig.drives_far();
    rig.clicks(PanelButton::GoHome);
    until("the robot to be sent home", || rig.device.count("home") == 1);
    let stops = rig.device.count("stop");
    rig.port_os.want(DesiredState::Paused);
    rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
    until("the robot to be stopped", || rig.device.count("stop") > stops);
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    assert!(rig.saved().unwrap().state.away_from_dock);
}

#[test]
fn a_robot_on_its_way_home_gets_there_when_the_run_ends() {
    for told_to_stop in [true, false] {
        let mut rig = Rig::working(&Plan::default());
        rig.drives();
        until("the robot to leave its dock", || rig.device.sim().docked() == Ok(Some(false)));
        rig.clicks(PanelButton::GoHome);
        until("the robot to be sent home", || rig.device.count("home") == 1);
        if told_to_stop {
            rig.stop.stop();
            rig.ends(ExitReason::Renew);
        } else {
            rig.port_os.want(DesiredState::Ended);
            rig.ends(ExitReason::UserStopped);
        }
        until("the robot to dock", || rig.device.sim().docked() == Ok(Some(true)));
        assert!(!rig.saved().unwrap().state.away_from_dock);
        let sent = rig.device.sent();
        assert!(sent.ends_with(&["home", "close"]), "no stop on the way: {sent:?}");
    }
}

/// Going home takes several messages, so a run may well end before the last is answered.
#[test]
fn a_robot_that_is_just_being_sent_home_gets_there_when_the_run_ends() {
    for by in [100, 700, 1500, 3000] {
        for told_to_stop in [true, false] {
            let mut rig = Rig::working(&Plan::default());
            rig.drives();
            until("the robot to leave its dock", || rig.device.sim().docked() == Ok(Some(false)));
            rig.device.fault(Some(Fault::SlowHome(Duration::from_millis(by))));
            rig.clicks(PanelButton::GoHome);
            until("the robot to be sent home", || rig.device.count("home") == 1);
            if told_to_stop {
                rig.stop.stop();
                rig.ends(ExitReason::Renew);
            } else {
                rig.port_os.want(DesiredState::Ended);
                rig.ends(ExitReason::UserStopped);
                assert!(!rig.saved().unwrap().state.away_from_dock);
            }
            until("the robot to dock", || rig.device.sim().docked() == Ok(Some(true)));
            let sent = rig.device.sent();
            assert!(sent.ends_with(&["home", "close"]) && rig.device.count("home") == 1, "{by} ms: {sent:?}");
        }
    }
}

#[test]
fn a_robot_that_does_not_go_home_as_the_run_ends_is_stopped() {
    let mut rig = Rig::working(&Plan::default());
    rig.drives();
    rig.device.fault(Some(Fault::HomeFailsLate(Duration::from_millis(500))));
    rig.clicks(PanelButton::GoHome);
    until("the robot to be sent home", || rig.device.count("home") == 1);
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    let sent = rig.device.sent();
    assert!(sent[sent.iter().position(|c| *c == "home").unwrap()..].contains(&"stop"), "{sent:?}");
    assert!(rig.saved().unwrap().state.away_from_dock);
}

#[test]
fn a_person_who_takes_over_as_the_robot_is_sent_home_keeps_it_when_the_run_ends() {
    for told_to_stop in [true, false] {
        let mut rig = Rig::working(&Plan::default());
        rig.drives_far();
        rig.device.fault(Some(Fault::SlowHome(SECOND)));
        rig.clicks(PanelButton::GoHome);
        until("the robot to be sent home", || rig.device.count("home") == 1);
        rig.port_os.want(DesiredState::Paused);
        rig.pass_until("the person to have it", || rig.port_os.status() == Some(RunStatus::Paused));
        if told_to_stop {
            rig.stop.stop();
            rig.ends(ExitReason::Renew);
        } else {
            rig.port_os.want(DesiredState::Ended);
            rig.ends(ExitReason::UserStopped);
        }
        let sent = rig.device.sent();
        assert!(sent.iter().rposition(|c| *c == "home") < sent.iter().rposition(|c| *c == "stop"), "{sent:?}");
        assert!(rig.saved().unwrap().state.away_from_dock);
    }
}

#[test]
fn a_drive_that_was_never_sent_leaves_a_robot_on_its_way_home_known_as_that() {
    let mut rig = Rig::working(&Plan::default());
    rig.drives_far();
    rig.clicks(PanelButton::GoHome);
    until("the robot to be sent home", || rig.device.count("home") == 1);
    let starts = rig.device.count("start");
    rig.device.fault(Some(Fault::Refuse(RobotError::NotSignedIn("scripted".into()))));
    rig.types("F0.6");
    until("remote control to be tried", || rig.device.count("start") > starts);
    rig.device.fault(None);
    let stops = rig.device.count("stop");
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    assert_eq!(rig.device.count("stop"), stops, "it goes on: {:?}", rig.device.sent());
    assert!(!rig.saved().unwrap().state.away_from_dock);
}

#[test]
fn a_robot_that_refuses_a_stop_outside_remote_control_can_be_driven_again() {
    let rig = Rig::working(&Plan::default());
    rig.device.fault(Some(Fault::StartFailsLate));
    rig.types("F0.6");
    until("remote control to be tried", || rig.device.count("start") == 1);
    rig.device.fault(Some(Fault::StopNotActive));
    let deadline = Instant::now() + support::DEADLINE;
    while rig.moves() == 0 {
        assert!(Instant::now() < deadline, "it never drives again");
        rig.types("F0.6");
        std::thread::sleep(Duration::from_millis(50)); // a poll interval inside a deadline loop
    }
}

#[test]
fn a_robot_that_did_not_take_the_stop_is_stopped_again() {
    let rig = Rig::working(&Plan::default());
    rig.drives();
    rig.device.fault(Some(Fault::Refuse(RobotError::Unavailable("scripted".into()))));
    rig.port_os.want(DesiredState::Paused);
    rig.pass_until("the first stop", || rig.device.count("stop") > 0);
    rig.device.fault(None);
    let stops = rig.device.count("stop");
    rig.pass_until("another stop", || rig.device.count("stop") > stops);
    until("the robot to stand", || !rig.device.sim().moving());
    // Now the person drives, and nothing of ours gets in the way.
    rig.pass(SECOND * 10);
    let stops = rig.device.count("stop");
    rig.port_os.call_off("t1");
    rig.pass(MINUTE);
    assert_eq!(rig.device.count("stop"), stops);
}

#[test]
fn a_save_that_hangs_does_not_keep_the_robot_from_being_stopped() {
    let mut rig = Rig::working(&Plan::default());
    rig.model.stick(Some(Stuck::Export));
    // The task counts as done, which is to be saved.
    rig.pass(SECOND * 20);
    rig.drives();
    rig.port_os.want(DesiredState::Paused);
    rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
    until("the robot to be stopped", || rig.device.count("stop") > 0 && !rig.device.sim().moving());
    assert!(rig.saved().is_none(), "the save hangs");
    rig.model.stick(None);
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    assert_eq!(rig.saved().unwrap().state.tasks[0].status, TaskStatus::Done);
}

#[test]
fn a_call_that_does_not_answer_stops_the_robot_until_it_does() {
    let rig = Rig::working(&Plan::default());
    rig.drives();
    rig.model.stick(Some(Stuck::State));
    let deadline = Instant::now() + support::DEADLINE;
    while rig.device.count("stop") == 0 {
        assert!(Instant::now() < deadline, "the robot was not stopped");
        rig.step(Duration::from_millis(1));
    }
    rig.cannot_drive();
    rig.model.stick(None);
    let moves = rig.moves();
    rig.pass_until("the robot to drive again", || {
        rig.types("F0.3");
        rig.moves() > moves
    });
    assert_eq!(rig.model.calls(), 1);
}

#[test]
fn a_task_called_off_while_the_call_is_made_is_not_done() {
    let rig = Rig::start(&Plan::default(), |rig| {
        rig.model.stick(Some(Stuck::Start));
        rig.port_os.ask("t1", "find the ball");
    });
    rig.pass_until("the call to be made", || rig.model.hangs());
    rig.port_os.call_off("t1");
    rig.pass(SECOND * 5);
    rig.model.stick(None);
    rig.pass_until("the agent to hear", || rig.told("Task 1 was called off"));
    assert!(rig.told("Task 1: find the ball"), "it had been told already");
}

#[test]
fn a_robot_that_was_only_starting_when_the_session_ended_is_sent_home() {
    let mut rig = Rig::working(&Plan::default());
    rig.device.fault(Some(Fault::Delay(SECOND)));
    rig.types("F0.6");
    until("remote control to be started", || rig.device.count("start") == 1);
    rig.port_os.want(DesiredState::Ended);
    rig.ends(ExitReason::UserStopped);
    let sent = rig.device.sent();
    assert!(sent.ends_with(&["home", "close"]), "{sent:?}");
    assert!(!rig.saved().unwrap().state.away_from_dock);
}

#[test]
fn a_start_that_fails_after_the_robot_left_its_dock_is_stopped_and_sent_home() {
    for person in [false, true] {
        let mut rig = Rig::working(&Plan::default());
        rig.device.fault(Some(Fault::StartFailsLate));
        rig.types("F0.6");
        until("remote control to be tried", || rig.device.count("start") > 0);
        rig.device.fault(None);
        if person {
            rig.port_os.want(DesiredState::Paused);
            rig.pass_until("the run to pause", || rig.port_os.status() == Some(RunStatus::Paused));
            rig.pass_until("the robot to be stopped", || rig.device.count("stop") > 0);
            rig.stop.stop();
            rig.ends(ExitReason::Renew);
            assert!(rig.saved().unwrap().state.away_from_dock);
        } else {
            rig.port_os.want(DesiredState::Ended);
            rig.ends(ExitReason::UserStopped);
            assert_eq!(rig.device.count("home"), 1);
        }
    }
}

#[test]
fn a_move_answered_late_does_not_stop_the_robot_on_its_last_way_home() {
    let mut rig = Rig::working(&Plan::default());
    rig.device.fault(Some(Fault::SlowMoves(SECOND)));
    rig.drives();
    rig.port_os.want(DesiredState::Ended);
    let exit = rig.ends(ExitReason::UserStopped);
    assert!(exit.message.contains("on its way back"), "{exit:?}");
    until("the robot to dock", || rig.device.sim().docked() == Ok(Some(true)));
    let sent = rig.device.sent();
    assert!(!sent[sent.iter().position(|c| *c == "home").unwrap()..].contains(&"stop"), "{sent:?}");
}

#[test]
fn a_model_that_drives_over_a_call_that_does_not_open_is_stopped() {
    let rig = Rig::at_once("find the ball", "F0.6", |rig| rig.model.stick(Some(Stuck::Opening)));
    rig.pass_until("the call to be made", || rig.model.calls() == 1);
    // In real time from here, as the robot is: on the run's clock a slow machine could lose the call
    // before the robot has moved.
    until("the robot to be told to move", || rig.moves() > 0);
    until("the robot to be stopped", || rig.device.count("stop") > 0);
    rig.model.stick(None);
    rig.ready();
    rig.drives();
}

#[test]
fn a_run_leaves_its_log_and_what_the_model_was_told_and_did() {
    let mut rig = Rig::working(&Plan::default());
    rig.drives();
    rig.pass(SECOND * 11);
    until("the trace", || rig.recorded("traces").iter().any(|r| r["kind"] == "input"));
    rig.port_os.ask("t2", "say hello");
    rig.pass_until("the second task", || rig.told("say hello"));
    rig.writes("I see the ball");
    rig.model.fail_call(ModelError::Unavailable("scripted".into()));
    rig.model.drop_call("closed");
    rig.pass_until("the second call", || rig.model.calls() == 2);
    rig.port_os.want(DesiredState::Ended);
    rig.ends(ExitReason::UserStopped);

    let (trace, log) = (rig.recorded("traces"), rig.recorded("logs"));
    let has = |kind: &str, field: &str, text: &str| trace.iter().any(|r| r["kind"] == kind && r[field].to_string().contains(text));
    assert!(has("model", "instructions", "Be kind to the cat."), "{trace:?}");
    assert!(has("told", "text", "say hello") && has("wrote", "text", "I see the ball"), "{trace:?}");
    assert!(has("input", "what", "F0.6") && has("move", "motion", "F0.6"), "{trace:?}");
    assert!(has("model", "why", "closed") && has("hold", "why", "the agent is reconnecting"), "{trace:?}");
    let said: Vec<_> = log.iter().map(|l| l["msg"].as_str().unwrap()).collect();
    assert_eq!(
        (said[0], *said.last().unwrap()),
        ("the test's run is starting", "The session was stopped. It is on its way back to its dock")
    );
    for line in trace.iter().chain(&log) {
        assert!(droid_runner::serve::time::parse(line["at"].as_str().unwrap()).is_some(), "{line}");
        assert!(!line.to_string().contains("9c1e"), "an ID: {line}");
    }
}

#[test]
fn a_log_that_cannot_be_written_holds_up_neither_the_robot_nor_the_end() {
    let mut rig = Rig::working(&Plan::default());
    let records = Arc::clone(&rig.records);
    let stuck = records.lock().unwrap();
    rig.pass(SECOND * 25);
    rig.drives();
    let told = Instant::now();
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    assert!(told.elapsed() < SECOND * 10, "{:?}", told.elapsed());
    assert!(!rig.device.sim().moving());
    let saved = rig.saved();
    let ended = rig.wrote(EventKind::StatusChanged, "The run ended");
    drop(stuck);
    assert!(saved.is_some(), "the save is independent of the blocked log");
    assert!(ended, "the end of the run must be in its journal");
}

#[test]
fn a_slow_save_can_finish_after_the_last_report_without_losing_the_end_event() {
    let mut rig = Rig::working(&Plan::default());
    rig.model.stick(Some(Stuck::Export));
    let told = Instant::now();
    rig.stop.stop();
    until("the last report while the model export is blocked", || rig.port_os.exit().is_some());
    assert!(rig.saved().is_none());
    rig.model.stick(None);
    rig.ends(ExitReason::Renew);
    assert!(told.elapsed() < SECOND * 10, "{:?}", told.elapsed());
    assert!(rig.saved().is_some());
    assert!(rig.wrote(EventKind::StatusChanged, "The run ended"));
}

/// A container that is told to stop has ten seconds.
#[test]
fn a_run_told_to_stop_says_so_in_time_however_slow_the_robot_and_the_folder_are() {
    let rig = Rig::working(&Plan::default());
    rig.device.fault(Some(Fault::Delay(SECOND * 16)));
    rig.model.stick(Some(Stuck::Export));
    rig.types("F0.6");
    until("remote control to be started", || rig.device.count("start") == 1);
    let told = Instant::now();
    rig.stop.stop();
    until("the last report", || rig.port_os.exit().is_some());
    assert!(told.elapsed() < SECOND * 9, "{:?}", told.elapsed());
    until("the run to be over", || rig.over());
    assert!(told.elapsed() < SECOND * 10, "{:?}", told.elapsed());
    assert_eq!(rig.port_os.exit().unwrap().reason, ExitReason::Renew);
    rig.model.stick(None);
}

#[test]
fn a_run_left_paused_ends_quietly_and_leaves_the_robot_where_the_person_put_it() {
    let mut rig = Rig::working(&Plan::default());
    rig.drives();
    rig.port_os.want(DesiredState::Paused);
    rig.pass(MINUTE * 11);
    rig.ends(ExitReason::Standby);
    for command in ["home", "end", "close"] {
        assert_eq!(rig.device.count(command), 0, "nothing gets in the way of the person who drives: {command}");
    }
    assert!(rig.saved().unwrap().state.away_from_dock, "the next run knows");
}

#[test]
fn a_task_called_off_without_a_call_is_told_to_the_next_one() {
    let rig = Rig::working(&Plan::default());
    rig.model.unavailable(true);
    rig.model.drop_call("scripted");
    until("the call to end", || !rig.model.in_call());
    rig.port_os.call_off("t1");
    rig.pass(MINUTE);
    assert!(!rig.told("was called off"), "nobody is there to hear it");
    rig.model.unavailable(false);
    rig.pass_until("the next call to hear it", || rig.told("Task 1 was called off"));
    rig.pass(SECOND * 5);
    assert_eq!(rig.model.told().iter().filter(|t| t.contains("Task 1 was called off")).count(), 1, "once");
}

#[test]
fn a_task_called_off_stops_the_robot() {
    let mut rig = Rig::working(&Plan::default());
    rig.drives();
    rig.port_os.call_off("t1");
    rig.pass_until("the agent to hear", || rig.told("Task 1 was called off"));
    until("the robot to stop", || rig.device.count("stop") > 0 && !rig.device.sim().moving());
    rig.port_os.want(DesiredState::Ended);
    rig.ends(ExitReason::UserStopped);
    assert_eq!(rig.saved().unwrap().state.tasks[0].status, TaskStatus::Dropped);
}

#[test]
fn without_port_os_the_robot_stops_and_the_run_waits_two_minutes() {
    let mut rig = Rig::working(&Plan::default());
    rig.drives();
    rig.port_os.failing(Some(RunCallError::Unavailable("scripted".into())));
    rig.pass(SECOND * 8);
    until("the robot to stop", || !rig.device.sim().moving());
    rig.cannot_drive();
    rig.port_os.failing(None);
    rig.pass(SECOND * 4);
    rig.drives();

    rig.port_os.failing(Some(RunCallError::Unavailable("scripted".into())));
    rig.pass(MINUTE * 3);
    rig.ends(ExitReason::InternalError);
    assert!(rig.saved().is_some(), "it saved before it left");
    assert_eq!(rig.device.count("home"), 0, "another run carries on where it is");
}

#[test]
fn a_replaced_run_and_an_ended_session_stop_at_once() {
    for (e, reason) in [(RunCallError::Replaced, ExitReason::InternalError), (RunCallError::SessionEnded, ExitReason::UserStopped)] {
        let mut rig = Rig::working(&Plan::default());
        rig.drives();
        rig.port_os.failing(Some(e));
        rig.pass(SECOND * 3);
        rig.ends(reason);
        assert!(!rig.device.sim().moving());
    }
}

#[test]
fn a_run_that_is_not_taken_in_yet_waits_and_touches_nothing() {
    let mut rig = Rig::start(&Plan::default(), |rig| {
        rig.port_os.ask("t1", "find the ball");
        rig.port_os.failing(Some(RunCallError::Unavailable("HTTP 503".into())));
    });
    rig.pass(SECOND * 100);
    assert!(!rig.over(), "it reports again");
    assert!(rig.port_os.reported() >= 45, "every two seconds: {}", rig.port_os.reported());
    assert_eq!((rig.device.opened().0, rig.model.calls()), (0, 0));
    // The two minutes a camera may be gone count from here.
    rig.device.offline(Some(OpenError::Unavailable("scripted".into())));
    rig.port_os.failing(None);
    rig.pass(SECOND * 100);
    assert!(!rig.over(), "{:?}", rig.port_os.exit());
    rig.device.offline(None);
    rig.pass_until("the camera to be opened", || rig.device.opened().0 == 1);
    rig.ready();
    until("the task", || rig.told("find the ball"));
    rig.drives();
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
}

#[test]
fn a_save_that_the_run_before_was_still_writing_is_carried_on_from() {
    let mut rig = Rig::working(&Plan::default());
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    let (history, unfinished) = (rig.path().join("history"), rig.path().join("unfinished"));
    let rig = rig.next(|rig| {
        std::fs::rename(&history, &unfinished).unwrap();
        rig.port_os.ask("t1", "find the ball");
        rig.port_os.failing(Some(RunCallError::Unavailable("HTTP 503".into())));
    });
    rig.pass(SECOND * 10);
    std::fs::rename(&unfinished, &history).unwrap();
    rig.port_os.failing(None);
    rig.pass_until("the task to be told", || rig.told("find the ball"));
    assert!(rig.told("You have done this before"), "{:?}", rig.model.told());
}

#[test]
fn saves_that_take_minutes_to_read_do_not_end_the_run() {
    let mut rig = Rig::working(&Plan::default());
    rig.model.remember("the ball is red");
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    let rig = rig.next(|rig| {
        rig.port_os.ask("t1", "find the ball");
        rig.model.stick(Some(Stuck::Import));
    });
    until("the save to be read", || rig.model.hangs());
    for _ in 0..70 {
        let reported = rig.port_os.reported();
        rig.skip(SECOND * 2);
        until("another report", || rig.port_os.reported() > reported);
    }
    rig.model.stick(None);
    rig.pass(SECOND * 3);
    rig.ready();
    until("the task", || rig.told("find the ball"));
}

#[test]
fn a_run_that_is_never_taken_in_leaves_the_device_and_the_folder_alone() {
    let taken = |e| (Some(e), false);
    for ((e, told_to_stop), reason) in [
        (taken(RunCallError::Replaced), ExitReason::InternalError),
        (taken(RunCallError::SessionEnded), ExitReason::UserStopped),
        ((None, false), ExitReason::InternalError),
        ((None, true), ExitReason::Renew),
    ] {
        let mut rig = Rig::start(&Plan::default(), |rig| rig.port_os.failing(Some(RunCallError::Unavailable("HTTP 503".into()))));
        rig.pass(SECOND * 20);
        if told_to_stop {
            rig.stop.stop();
        } else if e.is_some() {
            rig.port_os.failing(e);
        } else {
            rig.pass(MINUTE * 2);
        }
        rig.ends(reason);
        assert_eq!((rig.device.opened().0, rig.device.sent().len()), (0, 0));
        assert_eq!(std::fs::read_dir(rig.path()).unwrap().count(), 0, "another container may be writing there");
    }
}

#[test]
fn a_frozen_camera_stops_the_robot_and_is_opened_again() {
    let mut rig = Rig::working(&Plan::default());
    rig.drives();
    rig.device.offline(Some(OpenError::Unavailable("scripted".into())));
    rig.device.freeze();
    rig.pass(SECOND * 8);
    until("the robot to be stopped", || rig.device.count("stop") > 0 && !rig.device.sim().moving());
    rig.cannot_drive();
    assert_eq!(rig.device.opened(), (1, 0), "it may come back by itself");
    rig.pass(SECOND * 14);
    until("the camera to be let go", || rig.device.opened().1 == 1);
    rig.device.offline(None);
    rig.pass_until("the camera to be opened again", || rig.device.opened().0 == 2);
    rig.pass(SECOND * 2);
    rig.drives();
    assert_eq!(rig.model.calls(), 1, "the call goes on");

    rig.device.offline(Some(OpenError::Unavailable("scripted".into())));
    rig.device.freeze();
    rig.pass(MINUTE * 3);
    rig.ends(ExitReason::DeviceLost);
    assert_eq!(rig.device.count("home"), 1, "it may still hear");
}

#[test]
fn a_camera_that_comes_back_by_itself_is_kept_and_one_whose_session_is_over_is_not_waited_for() {
    let rig = Rig::working(&Plan::default());
    rig.drives();
    rig.device.freeze();
    rig.pass(SECOND * 12);
    rig.cannot_drive();
    rig.device.thaw();
    rig.pass(SECOND * 2);
    rig.drives();
    assert_eq!(rig.device.opened(), (1, 0), "a robot refuses a new session for a while after it lost one");
    assert!(rig.wrote(EventKind::Error, "waiting for it to come back"));

    // At 8 seconds, before a camera that may come back is given up.
    rig.device.end_camera();
    rig.pass(SECOND * 8);
    until("the camera to be let go", || rig.device.opened().1 == 1);
    rig.pass_until("the camera to be opened again", || rig.device.opened().0 == 2);
    rig.pass(SECOND * 2);
    rig.drives();
}

#[test]
fn a_device_that_refuses_ends_the_run_with_that_reason_and_a_lost_sign_in_renews_it() {
    let mut rig = Rig::start(&Plan::default(), |rig| rig.device.offline(Some(OpenError::Refused("camera_pin_required".into()))));
    rig.pass(MINUTE * 3);
    let exit = rig.ends(ExitReason::DeviceRefused);
    assert!(exit.message.contains("camera_pin_required"));
    assert_eq!(rig.model.calls(), 0, "no call without a picture");

    let mut rig = Rig::start(&Plan::default(), |rig| rig.device.fail_open(OpenError::SignIn("expired".into())));
    rig.ends(ExitReason::Renew);
}

#[test]
fn a_dropped_call_is_made_again_with_its_memory_and_tasks() {
    let mut rig = Rig::working(&Plan::default());
    rig.model.remember("the ball is red");
    rig.drives();
    rig.model.fail_call(ModelError::Unavailable("scripted".into()));
    rig.model.drop_call("closed");
    rig.pass_until("the second call", || rig.model.calls() == 2);
    until("the robot to be stopped", || rig.device.count("stop") > 0 && !rig.device.sim().moving());
    assert_eq!(rig.model.remembered().as_deref(), Some("the ball is red"));
    assert!(rig.model.told()[0].contains("Task 1: find the ball"));
    rig.pass(SECOND);
    rig.drives();

    rig.model.unavailable(true);
    rig.model.drop_call("closed");
    rig.pass(MINUTE * 3);
    rig.ends(ExitReason::ModelLost);
    assert!(rig.wrote(EventKind::Error, "calling again"));
}

#[test]
fn a_model_that_says_no_ends_the_run_with_why() {
    let said = "scripted".to_owned();
    for (e, reason) in [
        (ModelError::SignInRefused(said.clone()), ExitReason::ModelTokenRefused),
        (ModelError::UsageLimit(said.clone()), ExitReason::UsageLimit),
        (ModelError::Refused(said.clone()), ExitReason::ModelRefused),
        (ModelError::Setup(said), ExitReason::InternalError),
    ] {
        let mut rig = Rig::start(&Plan::default(), |rig| rig.model.fail_call(e));
        rig.ends(reason);
    }
}

#[test]
fn a_container_told_to_stop_stops_the_robot_saves_and_leaves() {
    let mut rig = Rig::working(&Plan::default());
    rig.model.remember("the ball is red");
    rig.drives();
    until("the robot to move", || rig.device.sim().moving());
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    assert!(!rig.device.sim().moving());
    assert_eq!(rig.device.count("home"), 0);
    let saved = rig.saved().unwrap();
    assert!(saved.state.away_from_dock);
    assert_eq!(saved.conversation.as_deref(), Some(b"the ball is red".as_slice()));
    assert_eq!(saved.state.tasks[0].status, TaskStatus::InProgress);

    // The next one ends its session at once: the robot is still sent home.
    let mut rig = rig.next(|_| {});
    rig.ready();
    rig.port_os.want(DesiredState::Ended);
    rig.ends(ExitReason::UserStopped);
    assert_eq!(rig.device.count("home"), 1);
}

#[test]
fn the_end_of_the_session_is_told_in_time_and_the_robot_is_home_by_then() {
    let mut rig = Rig::working(&Plan { session: MINUTE * 9, ..Plan::default() });
    rig.drives();
    rig.pass(MINUTE * 4 + SECOND * 10);
    assert!(rig.told("The session ends in five minutes"));
    rig.port_os.ask("t2", "say hello");
    rig.pass(MINUTE);
    assert!(!rig.told("say hello"), "no new work");
    rig.pass(MINUTE * 3);
    rig.ends(ExitReason::TimeLimit);
    assert_eq!(rig.device.count("home"), 1);
}

#[test]
fn a_run_ends_at_a_quiet_moment_before_its_keys_run_out() {
    let mut rig = Rig::working(&Plan { keys: MINUTE * 14, ..Plan::default() });
    rig.pass(MINUTE * 3);
    assert!(!rig.over());
    rig.model.thinking(true);
    rig.port_os.ask("t2", "say hello");
    rig.pass_until("the second task", || rig.told("say hello"));
    rig.pass(MINUTE * 4);
    assert!(!rig.over(), "not while it works");
    rig.model.thinking(false);
    rig.pass(SECOND * 20);
    rig.ends(ExitReason::Renew);
    let tasks = rig.saved().unwrap().state.tasks;
    assert_eq!(tasks.iter().map(|t| t.status).collect::<Vec<_>>(), [TaskStatus::Done; 2], "the next run does not do them again");

    let mut rig = Rig::working(&Plan { keys: MINUTE * 14, ..Plan::default() });
    rig.model.thinking(true);
    rig.pass(MINUTE * 13);
    rig.ends(ExitReason::Renew);
}

#[test]
fn memory_the_model_cannot_use_is_said_and_the_tasks_are_kept() {
    let mut rig = Rig::working(&Plan::default());
    rig.model.remember("the ball is red");
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    let mut rig = rig.next(|rig| {
        rig.model.refuse_memory();
        rig.port_os.ask("t1", "find the ball");
    });
    rig.ready();
    assert_eq!(rig.model.remembered(), None);
    assert!(rig.told("Task 1: find the ball"));
    rig.stop.stop();
    rig.ends(ExitReason::Renew);
    assert!(rig.wrote(EventKind::HistoryLost, "without it"));
}

#[test]
fn a_move_whose_reply_is_lost_leaves_the_robot_counted_as_away() {
    let mut rig = Rig::working(&Plan::default());
    rig.device.fault(Some(Fault::LoseReplies));
    rig.types("F0.3");
    until("remote control to be tried", || rig.device.count("start") > 0);
    rig.device.fault(None);
    rig.port_os.want(DesiredState::Ended);
    rig.ends(ExitReason::UserStopped);
    assert_eq!(rig.device.count("home"), 1);
    assert_eq!(rig.events().iter().filter(|e| e.command.as_ref().is_some_and(|c| c.name == "start")).count(), 1);
}

#[test]
fn a_robot_that_cannot_be_sent_home_is_said() {
    let mut rig = Rig::working(&Plan::default());
    rig.drives();
    rig.device.fault(Some(Fault::Refuse(RobotError::Unavailable("scripted".into()))));
    rig.port_os.want(DesiredState::Ended);
    let exit = rig.ends(ExitReason::UserStopped);
    assert!(exit.message.contains("could not be sent back"), "{exit:?}");
}

/// The camera is a shared one, which Port OS ends after an hour, and calls to the model drop too.
#[test]
fn a_run_lasts_a_whole_day() {
    let mut rig = Rig::working(&Plan::default());
    for hour in 1..24 {
        // Something to do every nine minutes, or the run would go on standby.
        for part in 0..6 {
            let id = format!("h{hour}p{part}");
            rig.port_os.ask(&id, "look around");
            for _ in 0..180 {
                rig.step(Duration::from_secs(3));
            }
            assert!(!rig.over(), "over in hour {hour}: {:?}", rig.port_os.exit());
        }
        rig.device.end_camera();
        rig.pass_until("the camera to be opened again", || rig.device.opened().0 == hour + 1);
        if hour % 6 == 0 {
            rig.model.drop_call("closed");
            rig.pass_until("another call", || rig.model.calls() == hour / 6 + 1);
        }
        rig.pass(SECOND * 31);
    }
    assert!(rig.device.sent().iter().all(|c| *c == "close"), "nobody asked it to move: {:?}", rig.device.sent());
    while !rig.over() {
        rig.port_os.ask(&format!("last{}", rig.port_os.reported()), "look around");
        rig.pass(MINUTE * 5);
    }
    rig.ends(ExitReason::TimeLimit);
    assert!(rig.saved().is_some());
    rig.events();
}
