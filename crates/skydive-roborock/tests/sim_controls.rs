//! The controls driving the simulated robot in real time.

use std::sync::Arc;
use std::time::{Duration, Instant};

use skydive_roborock::{Bounds, Camera, ControlStatus, Controls, LocalSim, Motion, MoveCmd, Panel, PanelState, Robot, World};

const DEADLINE: Duration = Duration::from_secs(20);

fn until(what: &str, controls: &Controls, f: impl Fn(&ControlStatus) -> bool) {
    let deadline = Instant::now() + DEADLINE;
    loop {
        let status = controls.status();
        if f(&status) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}: {status:?}");
        std::thread::yield_now();
    }
}

#[test]
fn a_click_drives_the_simulated_robot_one_step_and_a_turn_turns_it() {
    let sim = LocalSim::start(World::demo(), Bounds::default());
    assert_eq!(sim.start_session(), Ok(()));
    let controls = Controls::start(Arc::clone(&sim) as Arc<dyn Robot>);

    controls.click(Motion::Forward);
    until("move 1 done", &controls, |s| s.last_done == Some(1));
    let pose = sim.pose();
    assert!((pose.x - 1.3).abs() < 0.02 && (pose.y - 1.0).abs() < 1e-6, "{pose:?}");

    controls.click(Motion::TurnLeft);
    until("move 2 done", &controls, |s| s.last_done == Some(2));
    let heading = sim.pose().heading.to_degrees();
    assert!((heading - 30.0).abs() < 1.5, "heading {heading}");
    assert_eq!(controls.status().last_error, None);

    // The panel draws what the camera sees now, with the status line.
    let frame = sim.latest();
    assert!(frame.is_some());
    let mut out = Vec::new();
    let state = PanelState { status: controls.status(), camera_age_ms: Some(0), ..PanelState::default() };
    Panel::default().draw(&mut out, frame.as_ref(), &state);
    assert_eq!(out.len(), 1280 * 720 * 4);

    controls.shutdown();
    assert_eq!(sim.end_session(), Ok(()));
    sim.shutdown();
}

fn wait(what: &str, f: impl Fn() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_newer_move_takes_over_on_the_simulator() {
    let sim = LocalSim::start(World::demo(), Bounds::default());
    assert_eq!(sim.start_session(), Ok(()));
    let started = Instant::now();
    assert_eq!(sim.send_move(1, MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 3000 }), Ok(()));
    assert!(started.elapsed() < Duration::from_millis(500), "send_move answers on accept");
    wait("the first move to drive", || sim.pose().x > 1.05);
    assert_eq!(sim.send_move(2, MoveCmd { velocity: 0.0, omega: 1.5, duration_ms: 1000 }), Ok(()));
    let x = sim.pose().x;
    wait("the second move to end", || !sim.moving());
    let pose = sim.pose();
    assert!((pose.x - x).abs() < 0.01, "the second move turns in place: {pose:?}");
    assert!((pose.heading.to_degrees() - 86.0).abs() < 2.0, "{pose:?}");
    assert!(pose.x < 1.6, "the first move was cut short: {pose:?}");
    sim.shutdown();
}

#[test]
fn stop_halts_the_simulator_mid_move_and_go_home_docks_it() {
    let sim = LocalSim::start(World::demo(), Bounds::default());
    assert_eq!(sim.docked(), Ok(Some(true)));
    assert_eq!(sim.start_session(), Ok(()));
    assert_eq!(sim.send_move(1, MoveCmd { velocity: 0.3, omega: 0.2, duration_ms: 5000 }), Ok(()));
    wait("the move to drive", || sim.pose().x > 1.2);
    assert_eq!(Robot::stop(sim.as_ref()), Ok(()));
    assert!(!sim.moving());
    let halted = sim.pose();
    assert_eq!(sim.docked(), Ok(Some(false)));
    // A camera frame later, the robot has not moved on.
    let frame = sim.latest().map(|f| f.captured);
    wait("a later camera frame", || sim.latest().map(|f| f.captured) > frame);
    assert!((sim.pose().x - halted.x).abs() < 0.004, "{halted:?} then {:?}", sim.pose());

    assert_eq!(sim.go_home(), Ok(()));
    wait("the robot to dock", || sim.docked() == Ok(Some(true)));
    let home = sim.pose();
    assert!((home.x - 1.0).abs() < 0.01 && (home.y - 1.0).abs() < 0.01 && home.heading.abs() < 0.02, "{home:?}");
    assert_eq!(sim.send_move(2, MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 1000 }), Err(skydive_roborock::RobotError::NotActive));
    sim.shutdown();
}

#[test]
fn a_line_drives_the_simulator_and_stop_and_go_home_end_it() {
    let sim = LocalSim::start(World::demo(), Bounds::default());
    assert_eq!(sim.start_session(), Ok(()));
    let controls = Controls::start(Arc::clone(&sim) as Arc<dyn Robot>);

    assert_eq!(controls.run_line("F0.3 L90"), Ok(()));
    until("the line to finish", &controls, |s| s.queued_ms == 0 && s.running.is_none() && s.last_done == Some(2));
    wait("the robot to come to rest", || !sim.moving());
    let pose = sim.pose();
    // The turn is sent 150 ms early and takes over: with no trip through the cloud to use up that
    // lead, the simulator drives up to 150 ms x 0.3 m/s less.
    assert!(pose.x > 1.25 - 0.01 && pose.x < 1.3 + 0.01 && (pose.y - 1.0).abs() < 0.03, "{pose:?}");
    assert!((pose.heading.to_degrees() - 90.0).abs() < 3.0, "{pose:?}");

    assert_eq!(controls.run_line("F0.9"), Ok(()));
    wait("the line to drive", || sim.moving());
    let pressed = Instant::now();
    controls.stop();
    // Stop returns at once; the halt thread sends it.
    wait("stop to halt the robot", || !sim.moving());
    assert!(pressed.elapsed() < Duration::from_secs(1), "stop halts at once: {:?}", pressed.elapsed());
    assert_eq!(controls.status().queued_ms, 0);

    controls.go_home();
    assert!(controls.status().going_home);
    until("the robot to dock", &controls, |s| !s.going_home);
    assert_eq!(sim.docked(), Ok(Some(true)));
    controls.shutdown();
    sim.shutdown();
}
