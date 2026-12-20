//! The panel as a Skydive host, against the simulated robot over loopback WebRTC: a fake model
//! server clicks the Forward button and the robot moves; a sound reaches the robot's speaker; the
//! model's typed move line drives the robot, Esc stops it and Go home docks it; the model hears the
//! sounds we play through the mixer; `--view` sees the pictures the call encodes.

use std::sync::Arc;
use std::time::{Duration, Instant};

use portos_testkit::skydive::{FakeSkydive, Script, Step};
use serde_json::json;
use skydive::{Button, Config, Credentials, InputSink, Key, Size};
use skydive_roborock::app::{App, PANEL_GUIDE, PanelInput, Parts};
use skydive_roborock::mixer::{self, HeardSpeaker, Mixer};
use skydive_roborock::panel::{Field, PanelState, status_lines};
use skydive_roborock::rtc::SimRig;
use skydive_roborock::timeline::Timeline;
use skydive_roborock::view::View;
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
    rig_and_app_with(|parts| parts)
}

/// [`rig_and_app`] with the robot's parts changed by `parts` first.
fn rig_and_app_with(parts: impl FnOnce(Parts) -> Parts) -> (SimRig, App, skydive::Surface, Arc<Timeline>) {
    let rig = SimRig::start(World::demo(), Bounds::default()).unwrap_or_else(|e| unreachable!("rig: {e}"));
    until("the first camera picture over WebRTC", || rig.camera.frames_received() > 0);
    let timeline = Arc::new(Timeline::memory());
    let (surface, frames) = skydive::surface(PANEL);
    let app = App::start(parts(rig.parts()), frames, Panel::new(PANEL.width, PANEL.height), Arc::clone(&timeline))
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

/// Clicks the centre of `b` as the model would.
fn click(input: &mut PanelInput, app: &App, b: PanelButton) {
    let (x, y, w, h) = app.panel().button_rect(b);
    assert_eq!(input.pointer(x + w / 2, y + h / 2), Ok(()));
    assert_eq!(input.button(Button::Left, true), Ok(()));
    assert_eq!(input.button(Button::Left, false), Ok(()));
}

fn press_key(input: &mut PanelInput, key: Key) {
    assert_eq!(input.key(key, true), Ok(()));
    assert_eq!(input.key(key, false), Ok(()));
}

#[test]
fn the_model_types_a_move_line_stops_it_with_esc_and_sends_the_robot_home() {
    let (rig, app, _surface, timeline) = rig_and_app();
    let mut input = app.input();
    let start = rig.sim.pose();

    click(&mut input, &app, PanelButton::Field(Field::Move));
    assert_eq!(input.text("F0.6 L45"), Ok(()));
    press_key(&mut input, Key::ENTER);
    until("the line to finish", || {
        let s = app.controls().status();
        s.last_done == Some(2) && s.queued_ms == 0 && s.running.is_none() && !rig.sim.moving()
    });
    let pose = rig.sim.pose();
    let moved = (pose.x - start.x).hypot(pose.y - start.y);
    // The turn is sent 150 ms early and takes over the last 150 ms of the drive.
    assert!(moved > 0.54 && moved < 0.62, "moved {moved} m: {pose:?}");
    assert!(((pose.heading - start.heading).to_degrees() - 45.0).abs() < 3.0, "{pose:?}");
    assert_eq!(app.controls().status().last_error, None);
    let inputs = timeline.rows("input");
    assert!(inputs.iter().any(|r| r["what"] == "line F0.6 L45"), "{inputs:?}");

    // Esc stops the robot halfway through a line, even with the MOVE line focused.
    click(&mut input, &app, PanelButton::Field(Field::Move));
    assert_eq!(input.text("F1.5"), Ok(()));
    press_key(&mut input, Key::ENTER);
    let before = rig.sim.pose();
    until("the robot to drive", || rig.sim.pose().x.hypot(rig.sim.pose().y) > before.x.hypot(before.y) + 0.05);
    press_key(&mut input, Key::ESCAPE);
    until("the robot to stop", || !rig.sim.moving());
    let stopped = rig.sim.pose();
    assert!((stopped.x - before.x).hypot(stopped.y - before.y) < 1.0, "stopped well short of 1.5 m: {stopped:?}");
    assert_eq!(app.controls().status().queued_ms, 0);

    click(&mut input, &app, PanelButton::GoHome);
    assert!(app.controls().status().going_home);
    until("the robot to dock", || rig.sim.docked() == Ok(Some(true)));
    until("the panel to see it docked", || !app.controls().status().going_home);
    app.stop();
    rig.stop();
}

#[test]
fn a_bad_token_is_named_on_the_status_line_and_the_guide_is_short() {
    let (rig, app, _surface, _timeline) = rig_and_app();
    let mut input = app.input();
    click(&mut input, &app, PanelButton::Field(Field::Move));
    assert_eq!(input.text("X1 F0.3\n"), Ok(()), "a typed newline is Enter");
    until("the error", || app.controls().status().last_error.is_some());
    let state = PanelState { status: app.controls().status(), ..PanelState::default() };
    let lines = status_lines(&state);
    assert!(lines.iter().any(|l| l.contains(r#"token 1 "X1""#)), "{lines:?}");
    assert_eq!(app.controls().status().last_done, None, "nothing of the line was sent");
    assert_eq!(app.field_text(Field::Move), "X1 F0.3", "a refused line stays to be fixed");
    // Backspace edits the focused line; digits typed into it do not play sounds.
    press_key(&mut input, Key::BACKSPACE);
    assert_eq!(input.text("6"), Ok(()));
    assert_eq!(app.field_text(Field::Move), "X1 F0.6");

    assert!(PANEL_GUIDE.len() < 600, "{} characters", PANEL_GUIDE.len());
    for needle in ["F0.6", "L45", "AL0.5", "M0.2,0,0.5", "W2", "STOP when unsure"] {
        assert!(PANEL_GUIDE.contains(needle), "the guide names {needle}");
    }
    app.stop();
    rig.stop();
}

/// Bigger than any Opus packet of silence from the up lane (about 21 bytes), smaller than 20 ms of
/// a loud tone.
const LOUD: usize = 50;

#[test]
fn the_model_hears_our_sound_through_the_mixer() {
    let (audio, samples) = skydive::audio_in(mixer::RATE);
    let mixer = Mixer::into_audio_in(audio);
    let ours = mixer.source_with_backlog("ours", Duration::from_secs(12));
    let (rig, app, surface, _timeline) = rig_and_app_with(|mut parts| {
        parts.speaker = Arc::new(HeardSpeaker::new(parts.speaker, ours));
        parts
    });
    until("the camera session", || rig.camera.connected());
    let fake = FakeSkydive::start(Script::press_a());
    let config = Config::builder()
        .surface(surface)
        .input(app.input())
        .credentials(Credentials::Fake)
        .endpoint(fake.endpoint())
        .loopback()
        .connect_timeout(DEADLINE)
        .audio_in(samples)
        .build()
        .unwrap_or_else(|e| unreachable!("config: {e}"));
    mixer.start().unwrap_or_else(|e| unreachable!("mixer: {e}"));
    let call = skydive::start(config).unwrap_or_else(|e| unreachable!("call: {e}"));
    until("the call to open", || call.status().open);
    assert_eq!(fake.audio().len(), 0, "nothing heard before anything plays: no made-up silence");

    app.click(PanelButton::Sound(Sound::Happy));
    until("the model to hear the sound", || fake.audio().iter().filter(|p| p.len > LOUD).count() >= 10);
    until("the robot to hear it too", || rig.heard_samples() > 0);
    assert!(mixer.blocks() >= 10);
    let report = call.end();
    assert_eq!(report.reason.as_deref(), Some("user_stop"), "{report:?}");
    mixer.stop();
    app.stop();
    rig.stop();
}

#[test]
fn the_view_sees_the_frames_the_call_encodes() {
    let rig = SimRig::start(World::demo(), Bounds::default()).unwrap_or_else(|e| unreachable!("rig: {e}"));
    until("the first camera picture over WebRTC", || rig.camera.frames_received() > 0);
    let (surface, frames) = skydive::surface(PANEL);
    let sent_size = surface.picture_size();
    let app = App::start(rig.parts(), frames.clone(), Panel::new(PANEL.width, PANEL.height), Arc::new(Timeline::memory()))
        .unwrap_or_else(|e| unreachable!("app: {e}"));
    // Headless: the window is never opened; the view only takes the pictures.
    let view = View::new(false);
    let tap = view.clone();
    app.on_frame(move |w, h, rgba| tap.show(w, h, rgba));
    let before = frames.counts();
    let fake = FakeSkydive::start(Script::press_a());
    let config = Config::builder()
        .surface(surface)
        .input(app.input())
        .credentials(Credentials::Fake)
        .endpoint(fake.endpoint())
        .loopback()
        .connect_timeout(DEADLINE)
        .build()
        .unwrap_or_else(|e| unreachable!("config: {e}"));
    let call = skydive::start(config).unwrap_or_else(|e| unreachable!("call: {e}"));
    until("pictures sent to the model", || call.status().frames_sent > 0);
    until("pictures in the view", || view.frames() > 0);
    let frame = view.take().unwrap_or_else(|| unreachable!("a picture waits"));
    assert_eq!((frame.width, frame.height), (sent_size.width, sent_size.height), "the size the call encodes");
    assert_eq!(frame.rgba.len(), PANEL.width as usize * PANEL.height as usize * 4);
    let report = call.end();
    assert!(report.frames_sent > 0);
    app.stop();
    // Every picture handed to the call went to the view too, and only those (one may have been
    // handed over just before `before` was read and shown just after the tap was set).
    let (pushed, dropped) = frames.counts();
    let handed = pushed + dropped - before.0 - before.1;
    assert!(view.frames() == handed || view.frames() == handed + 1, "{} shown, {handed} handed to the call", view.frames());
    rig.stop();
}
