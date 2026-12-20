//! The panel as a Skydive host, against the simulated robot over loopback WebRTC: a fake model
//! server clicks the Forward button and the robot moves; a sound reaches the robot's speaker.

use std::sync::Arc;
use std::time::{Duration, Instant};

use portos_testkit::skydive::{FakeSkydive, Script, Step};
use serde_json::json;
use skydive::{Config, Credentials, Size};
use skydive_roborock::app::App;
use skydive_roborock::rtc::SimRig;
use skydive_roborock::timeline::Timeline;
use skydive_roborock::{Bounds, Motion, Panel, PanelButton, Robot, Sound, World};

const DEADLINE: Duration = Duration::from_secs(30);
const PANEL: Size = Size::new(1024, 576);

fn until(what: &str, f: impl Fn() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn rig_and_app() -> (SimRig, App, skydive::Surface, Arc<Timeline>) {
    let rig = SimRig::start(World::demo(), Bounds::default()).unwrap_or_else(|e| unreachable!("rig: {e}"));
    until("the first camera picture over WebRTC", || rig.camera.frames_received() > 0);
    let timeline = Arc::new(Timeline::memory());
    let (surface, frames) = skydive::surface(PANEL);
    let app = App::start(rig.parts(), frames, Panel::new(PANEL.width, PANEL.height), Arc::clone(&timeline))
        .unwrap_or_else(|e| unreachable!("app: {e}"));
    (rig, app, surface, timeline)
}

#[test]
fn the_model_clicks_forward_and_the_simulated_robot_moves() {
    let (rig, app, surface, timeline) = rig_and_app();
    let (x, y, w, h) = app.panel().button_rect(PanelButton::Move(Motion::Forward));
    let (cx, cy) = (x + w / 2, y + h / 2);
    let commands = json!({"type": "computer.commands", "event_id": "event_commands", "batch_seq": 1, "updates": [
        {"op": "ready", "command_id": "cmd_move", "command": {"type": "computer.move", "x": {"absolute": cx}, "y": {"absolute": cy}}},
        {"op": "ready", "command_id": "cmd_click", "command": {"type": "computer.click", "button": "left"}}]});
    let fake = FakeSkydive::start(Script {
        steps: vec![
            Step::SessionCreated,
            Step::AwaitClient { type_: "input.text.append".into(), timeout: DEADLINE },
            Step::SendFresh(commands),
            Step::AwaitClient { type_: "computer.command.results".into(), timeout: DEADLINE },
        ],
        accept_text: false,
    });
    let start_x = rig.sim.pose().x;
    let config = Config::builder()
        .surface(surface)
        .input(app.input())
        .instructions("Drive forward one step.")
        .credentials(Credentials::Fake)
        .endpoint(fake.endpoint())
        .loopback()
        .connect_timeout(DEADLINE)
        .build()
        .unwrap_or_else(|e| unreachable!("config: {e}"));
    let call = skydive::start(config).unwrap_or_else(|e| unreachable!("call: {e}"));

    let deadline = Instant::now() + DEADLINE;
    while app.controls().status().last_done != Some(1) {
        if Instant::now() > deadline {
            let types: Vec<String> = fake.received().iter().map(|m| m["type"].to_string()).collect();
            let results: Vec<String> =
                fake.received().iter().filter(|m| m["type"] == "computer.command.results").map(ToString::to_string).collect();
            panic!(
                "no move: script error {:?}, received {types:?}, results {results:?}, inputs {:?}, status {:?}",
                fake.script_error(),
                timeline.rows("input"),
                app.controls().status()
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let moved = rig.sim.pose().x - start_x;
    assert!((moved - 0.3).abs() < 0.03, "moved {moved} m");
    until("the move on camera", || !timeline.rows("visible").is_empty());
    until("the fake to see the results", || fake.script_finished());
    assert_eq!(fake.script_error(), None);

    let moves = timeline.rows("move");
    assert_eq!(moves.len(), 1, "{moves:?}");
    assert_eq!(moves[0]["ok"], true);
    assert_eq!(moves[0]["motion"], "Forward");
    let inputs = timeline.rows("input");
    assert!(inputs.iter().any(|r| r["by"] == "model" && r["what"] == "press Forward"), "{inputs:?}");
    assert!(app.painted() > 0);

    let report = call.end();
    assert!(report.frames_sent > 0);
    app.stop();
    assert_eq!(
        rig.sim.move_and_wait(9, skydive_roborock::step(Motion::Forward, &Bounds::default())).err().map(|e| e.to_string()),
        Some("remote control is not active".into())
    );
    rig.stop();
}

#[test]
fn a_sound_goes_over_the_camera_session_and_a_second_is_refused_while_it_plays() {
    let (rig, app, _surface, timeline) = rig_and_app();
    until("the camera session", || rig.camera.connected());
    app.click(PanelButton::Sound(Sound::Alarm));
    app.click(PanelButton::Sound(Sound::Happy));
    until("the robot to hear the sound", || rig.heard_samples() > 0);
    let sounds = timeline.rows("sound");
    assert_eq!(sounds.len(), 2, "{sounds:?}");
    assert_eq!(sounds[0]["ok"], true);
    assert_eq!(sounds[1]["ok"], false, "the second sound is refused while the first plays");
    app.stop();
    rig.stop();
}
