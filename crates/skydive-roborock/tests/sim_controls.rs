//! The controls driving the simulated robot in real time.

use std::sync::Arc;
use std::time::{Duration, Instant};

use skydive_roborock::{Bounds, Camera, ControlStatus, Controls, LocalSim, Motion, Panel, PanelState, Robot, World};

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

    controls.stop();
    assert_eq!(sim.end_session(), Ok(()));
    sim.stop();
}
