//! The Port OS robot against a fake messenger: the moves, the refusals, the camera session
//! answered by the simulated robot over loopback WebRTC (a fake answerer standing in for the
//! Roborock), start and stop order, the sound fallback and the microphone gate. Nothing here
//! talks to Port OS Cloud.

#![allow(clippy::unwrap_used)]

use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use droid_devices::OpenDevice as _;
use portos_cloud::controller::{ControllerError, HoldCancel, HoldEnd, Sent};
use serde_json::{Value, json};
use skydive_roborock::app::{App, STATIONARY_GUIDE};
use skydive_roborock::measure::{self, Check};
use skydive_roborock::pantilt::PAN_TILT_GUIDE;
use skydive_roborock::portos::{
    CameraOptions, CameraSession, Messenger, NO_CAMERA_AUDIO, PortOsCamera, PortOsRig, PortOsRobot, PortOsSpeaker, RemoteControl,
    remote_control_from_endpoint, whole_seconds,
};
use skydive_roborock::rtc::SimStreamer;
use skydive_roborock::timeline::Timeline;
use skydive_roborock::{BatchLimits, Bounds, LocalSim, Motion, MoveCmd, Panel, PanelButton, Robot, RobotError, Sound, Speaker, World, pcm};
use skydive_rtc::{PacketPath, UdpPath};

const DEADLINE: Duration = Duration::from_secs(30);

fn until(what: &str, f: impl Fn() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

type Handler = Box<dyn Fn(&str, &Value) -> Result<Value, ControllerError> + Send + Sync>;

/// A messenger that logs every message (`interface/message`, body) and answers with `handler`.
struct FakeMessenger {
    log: Mutex<Vec<(String, Value)>>,
    timeouts: Mutex<Vec<(String, Duration)>>,
    handler: Handler,
}

impl FakeMessenger {
    fn new(handler: impl Fn(&str, &Value) -> Result<Value, ControllerError> + Send + Sync + 'static) -> Arc<FakeMessenger> {
        Arc::new(FakeMessenger { log: Mutex::new(Vec::new()), timeouts: Mutex::new(Vec::new()), handler: Box::new(handler) })
    }

    fn names(&self) -> Vec<String> {
        self.log.lock().unwrap().iter().map(|(n, _)| n.clone()).collect()
    }

    fn bodies(&self, name: &str) -> Vec<Value> {
        self.log.lock().unwrap().iter().filter(|(n, _)| n == name).map(|(_, b)| b.clone()).collect()
    }

    fn count(&self, name: &str) -> usize {
        self.bodies(name).len()
    }
}

impl Messenger for FakeMessenger {
    fn send(&self, interface: &str, message: &str, body: Value, timeout: Duration) -> Result<Value, ControllerError> {
        let name = format!("{interface}/{message}");
        self.log.lock().unwrap().push((name.clone(), body.clone()));
        self.timeouts.lock().unwrap().push((name.clone(), timeout));
        (self.handler)(&name, &body)
    }

    /// Answers as [`Messenger::send`] does, with the request ID `req-<n>`.
    fn send_request(&self, interface: &str, message: &str, body: Value, timeout: Duration) -> Result<Sent, ControllerError> {
        let reply = self.send(interface, message, body, timeout)?;
        Ok(Sent { request_id: format!("req-{}", self.log.lock().unwrap().len()), reply })
    }

    /// Logs `hold` with the request ID, then holds until cancelled.
    fn hold(&self, request_id: &str, cancel: &HoldCancel) -> Result<HoldEnd, ControllerError> {
        self.log.lock().unwrap().push(("hold".into(), json!(request_id)));
        let deadline = Instant::now() + DEADLINE;
        while !cancel.is_cancelled() {
            if Instant::now() > deadline {
                return Err(ControllerError::Timeout);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.log.lock().unwrap().push(("hold ended".into(), json!(request_id)));
        Ok(HoldEnd::Cancelled)
    }
}

fn move_reply() -> Value {
    json!({"header": {"namespace": "remote-control", "name": "move-response"}, "body": {"distanceMetres": 0.3, "turnedDegrees": 0.5,
        "pose": {"point": {"type": "Point", "coordinates": [1.0, 2.0]}, "heading": 45.0, "relativeToGroupRouteId": "map"}}})
}

fn refused(code: &str) -> ControllerError {
    ControllerError::Refused { code: code.into(), message: format!("{code} (measured 0.01 m)") }
}

/// A Port OS that answers remote control at once and answers the camera offer with the simulated
/// robot's camera over loopback WebRTC.
struct FakeRoborock {
    sim: Arc<LocalSim>,
    streamer: Arc<Mutex<Option<SimStreamer>>>,
}

impl FakeRoborock {
    fn new() -> FakeRoborock {
        FakeRoborock { sim: LocalSim::start(World::demo(), Bounds::default()), streamer: Arc::default() }
    }

    fn messenger(&self) -> Arc<FakeMessenger> {
        self.messenger_with(|| Ok(move_reply()))
    }

    /// [`FakeRoborock::messenger`], with `on_move` answering every move.
    fn messenger_with(&self, on_move: impl Fn() -> Result<Value, ControllerError> + Send + Sync + 'static) -> Arc<FakeMessenger> {
        self.messenger_hook(move |name, _| (name == "remote-control/move").then(&on_move))
    }

    /// [`FakeRoborock::messenger`], with `hook` answering first: `None` leaves a message to the
    /// fake robot.
    fn messenger_hook(
        &self,
        hook: impl Fn(&str, &Value) -> Option<Result<Value, ControllerError>> + Send + Sync + 'static,
    ) -> Arc<FakeMessenger> {
        let (sim, streamer) = (Arc::clone(&self.sim), Arc::clone(&self.streamer));
        FakeMessenger::new(move |name, body| match hook(name, body) {
            Some(answer) => answer,
            None => match name {
                "rtc-session/initiate-session-with-offer" => {
                    let offer = body["offer"]["value"].as_str().unwrap_or_default();
                    let (s, answer) = SimStreamer::answer(Arc::clone(&sim), offer).map_err(|e| ControllerError::Http(e.to_string()))?;
                    *streamer.lock().unwrap() = Some(s);
                    Ok(json!({"header": {"namespace": "rtc-session", "name": "answer-generated"},
                    "body": {"answer": {"format": "SDP", "value": {"sdp": answer, "streamToken": "fake"}}}}))
                }
                "remote-control/move" => Ok(move_reply()),
                _ => Ok(Value::Null),
            },
        })
    }

    fn heard_samples(&self) -> u64 {
        self.streamer.lock().unwrap().as_ref().map_or(0, SimStreamer::heard_samples)
    }
}

impl Drop for FakeRoborock {
    fn drop(&mut self) {
        drop(self.streamer.lock().unwrap().take());
        self.sim.shutdown();
    }
}

fn loopback() -> Box<dyn PacketPath> {
    Box::new(UdpPath::bind(IpAddr::V4(Ipv4Addr::LOCALHOST)).unwrap())
}

fn start_rig(messenger: &Arc<FakeMessenger>) -> PortOsRig {
    PortOsRig::start(Arc::clone(messenger) as Arc<dyn Messenger>, Bounds::default(), loopback(), &CameraOptions::default()).unwrap()
}

#[test]
fn ring_step_and_disconnect_share_the_audio_video_session_without_robot_control() {
    let robot = FakeRoborock::new();
    let fake = robot.messenger();
    let opts = CameraOptions { session: CameraSession::Shared, ..CameraOptions::default() };
    let camera = PortOsCamera::open(fake.clone(), loopback(), &opts).unwrap();
    until("shared camera request is held", || fake.count("hold") == 1);
    camera.step_ptz("RIGHT").unwrap();
    drop(camera);
    assert_eq!(
        fake.names(),
        ["rtc-session/initiate-session-with-offer", "hold", "camera/step-ptz", "rtc-session/disconnect-session", "hold ended"]
    );
    let offer = &fake.bodies("rtc-session/initiate-session-with-offer")[0];
    assert_eq!(offer["sessionMode"], "SHARED");
    let sdp = offer["offer"]["value"].as_str().unwrap();
    assert!(sdp.contains("m=video") && sdp.contains("m=audio"));
    assert_eq!(fake.bodies("camera/step-ptz"), [json!({"sessionId":offer["sessionId"],"direction":"RIGHT"})]);
    assert_eq!(fake.bodies("rtc-session/disconnect-session")[0]["sessionId"], offer["sessionId"]);
}

#[test]
fn start_moves_and_stop_go_in_order() {
    let robot = FakeRoborock::new();
    let fake = robot.messenger();
    let rig = start_rig(&fake);
    let mut started = fake.names();
    started.sort();
    assert_eq!(started, ["remote-control/start-session", "rtc-session/initiate-session-with-offer"], "both, in either order");
    let offer = &fake.bodies("rtc-session/initiate-session-with-offer")[0];
    assert_eq!(offer["sessionDomain"], "cli");
    assert_eq!(offer["offer"]["format"], "SDP");
    assert!(offer["offer"]["value"].as_str().unwrap().contains("m=video"));
    assert!(offer.get("authorization").is_none(), "no PIN, no authorization");
    let session_id = offer["sessionId"].as_str().unwrap().to_owned();
    until("the first picture from the robot's camera", || rig.camera.rtc().frames_received() > 0);

    let timeline = Arc::new(Timeline::memory());
    let (_surface, frames) = skydive::surface(skydive::Size::new(1024, 576));
    let app = App::start(rig.parts(), frames, Panel::new(1024, 576), Arc::clone(&timeline)).unwrap();
    assert_eq!(fake.count("remote-control/start-session"), 1, "the panel does not start remote control twice");

    app.click(PanelButton::Move(Motion::Forward));
    until("the first move's reply", || app.controls().status().last_done == Some(1));
    app.click(PanelButton::Move(Motion::TurnLeft));
    until("the second move's reply", || app.controls().status().last_done == Some(2));
    let moves = fake.bodies("remote-control/move");
    assert_eq!(moves.len(), 2);
    assert_eq!(moves[0]["seqNum"], 1);
    assert_eq!(moves[1]["seqNum"], 2);
    assert!(moves[0]["velocity"].as_f64().unwrap() > 0.0 && moves[0]["omega"].as_f64().unwrap().abs() < 1e-9);
    assert!(moves[1]["omega"].as_f64().unwrap() > 0.0, "a left turn is positive omega");
    assert_eq!(moves[0]["duration"].as_u64().unwrap() % 100, 0, "a multiple of the increment");

    // Hold a move, then stop: no new move after the stop, end-session, then disconnect.
    app.press(PanelButton::Move(Motion::Forward));
    until("a held move to be sent", || fake.count("remote-control/move") >= 3);
    app.stop();
    rig.stop();
    rig.stop();
    drop(app);
    drop(rig);
    let names = fake.names();
    let end = names.iter().position(|n| n == "remote-control/end-session").unwrap();
    assert_eq!(names[end + 1..], ["rtc-session/disconnect-session"], "the camera disconnects last: {names:?}");
    assert!(names[..end].iter().all(|n| n != "rtc-session/disconnect-session"));
    assert_eq!(fake.count("remote-control/end-session"), 1);
    assert_eq!(fake.count("rtc-session/disconnect-session"), 1);
    assert_eq!(fake.bodies("rtc-session/disconnect-session")[0], json!({"sessionId": session_id}));
}

#[test]
fn a_move_reply_and_every_refusal_map_onto_robot_errors() {
    let replies: Arc<Mutex<Vec<Result<Value, ControllerError>>>> = Arc::default();
    let script = Arc::clone(&replies);
    let fake =
        FakeMessenger::new(move |name, _| if name == "remote-control/move" { script.lock().unwrap().remove(0) } else { Ok(Value::Null) });
    let robot = PortOsRobot::new(Arc::clone(&fake) as Arc<dyn Messenger>, Bounds::default());
    robot.start_session().unwrap();
    let step = MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 1000 };

    replies.lock().unwrap().extend([
        Ok(move_reply()),
        Err(refused("remote_control_move_in_progress")),
        Err(refused("remote_control_move_not_carried_out")),
        Err(refused("VALUE_OUT_OF_RANGE")),
        Err(ControllerError::OutcomeUnknown),
        Err(ControllerError::Timeout),
        Err(refused("remote_control_not_active")),
    ]);
    let done = robot.move_and_wait(7, step).unwrap();
    assert_eq!(done.seq, 7);
    assert!((done.distance_m - 0.3).abs() < 1e-6);
    let pose = done.pose.unwrap();
    assert!((pose.x - 1.0).abs() < 1e-9 && (pose.heading - std::f64::consts::FRAC_PI_4).abs() < 1e-9);
    assert_eq!(robot.move_and_wait(8, step), Err(RobotError::MoveInProgress));
    assert!(matches!(robot.move_and_wait(9, step), Err(RobotError::NotCarriedOut(m)) if m.contains("measured")));
    assert!(matches!(robot.move_and_wait(10, step), Err(RobotError::OutOfRange(_))));
    assert!(matches!(robot.move_and_wait(11, step), Err(RobotError::OutcomeUnknown(_))), "a lost reply is never retry-safe");
    assert!(matches!(robot.move_and_wait(12, step), Err(RobotError::OutcomeUnknown(_))), "nor is a timeout");
    assert_eq!(robot.move_and_wait(13, step), Err(RobotError::NotActive));
    assert!(!robot.started(), "a robot back on its dock needs start-session again");
    robot.start_session().unwrap();
    assert_eq!(fake.count("remote-control/start-session"), 2);
    let seqs: Vec<u64> = fake.bodies("remote-control/move").iter().map(|b| b["seqNum"].as_u64().unwrap()).collect();
    assert_eq!(seqs, [1, 2, 3, 4, 5, 6, 7]);
}

#[test]
fn an_accepted_move_is_done_only_after_its_length() {
    // The robot answers `move` as soon as it accepts it; the move still runs for its duration.
    let fake = FakeMessenger::new(|_, _| Ok(Value::Null));
    let robot = PortOsRobot::new(Arc::clone(&fake) as Arc<dyn Messenger>, Bounds::default());
    robot.start_session().unwrap();
    let started = Instant::now();
    robot.move_and_wait(1, MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 1000 }).unwrap();
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(800), "done after {took:?}, before the move could have ended");
    assert!(took < Duration::from_millis(1000), "a hold's next move goes out just before this one ends: {took:?}");
}

#[test]
fn a_held_move_ends_at_once_on_stop() {
    // move_and_wait holds the worker for the move's length; a stop must not wait that out.
    let fake = FakeMessenger::new(|_, _| Ok(Value::Null));
    let robot = Arc::new(PortOsRobot::new(Arc::clone(&fake) as Arc<dyn Messenger>, Bounds::default()));
    robot.start_session().unwrap();
    let mover = std::thread::spawn({
        let robot = Arc::clone(&robot);
        move || {
            let started = Instant::now();
            let moved = robot.move_and_wait(1, MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 5000 });
            (moved, started.elapsed())
        }
    });
    until("the move to be sent", || fake.count("remote-control/move") == 1);
    robot.stop().unwrap();
    until("the held move to end", || mover.is_finished());
    let (moved, took) = mover.join().unwrap();
    assert!(moved.is_ok(), "the move was accepted: {moved:?}");
    assert!(took < Duration::from_millis(4000), "held for {took:?} after a stop");
}

#[test]
fn a_move_outside_the_bounds_is_refused_before_it_is_sent() {
    let fake = FakeMessenger::new(|_, _| Ok(Value::Null));
    let robot = PortOsRobot::new(Arc::clone(&fake) as Arc<dyn Messenger>, Bounds::default());
    robot.start_session().unwrap();
    for bad in [
        MoveCmd { velocity: 0.2, omega: 0.0, duration_ms: 150 },
        MoveCmd { velocity: 0.5, omega: 0.0, duration_ms: 1000 },
        MoveCmd { velocity: 0.0, omega: -2.0, duration_ms: 1000 },
        MoveCmd { velocity: 0.1, omega: 0.0, duration_ms: 20_000 },
    ] {
        assert!(matches!(robot.move_and_wait(1, bad), Err(RobotError::OutOfRange(_))), "{bad:?}");
    }
    assert_eq!(fake.count("remote-control/move"), 0);
}

#[test]
fn a_second_move_while_one_runs_is_refused_at_once_without_a_message() {
    let (release, wait): (Sender<()>, Receiver<()>) = channel();
    let wait = Mutex::new(wait);
    let fake = FakeMessenger::new(move |name, _| {
        if name == "remote-control/move" {
            let _ = wait.lock().unwrap().recv_timeout(DEADLINE);
        }
        Ok(move_reply())
    });
    let robot = Arc::new(PortOsRobot::new(Arc::clone(&fake) as Arc<dyn Messenger>, Bounds::default()));
    robot.start_session().unwrap();
    let step = MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 1000 };
    let first = std::thread::spawn({
        let robot = Arc::clone(&robot);
        move || robot.move_and_wait(1, step)
    });
    until("the first move to be sent", || fake.count("remote-control/move") == 1);
    assert_eq!(robot.move_and_wait(2, step), Err(RobotError::MoveInProgress));
    assert_eq!(fake.count("remote-control/move"), 1, "the refused move was never sent");
    release.send(()).unwrap();
    assert!(first.join().unwrap().is_ok());
}

#[test]
fn a_camera_that_fails_ends_remote_control_and_disconnects_a_session_that_may_exist() {
    // The offer's reply is lost: the robot may have started a session.
    let fake = FakeMessenger::new(|name, _| match name {
        "rtc-session/initiate-session-with-offer" => Err(ControllerError::OutcomeUnknown),
        _ => Ok(Value::Null),
    });
    let err = PortOsRig::start(Arc::clone(&fake) as Arc<dyn Messenger>, Bounds::default(), loopback(), &CameraOptions::default()).err();
    assert!(matches!(err, Some(RobotError::OutcomeUnknown(_))), "{err:?}");
    let names = fake.names();
    let at = |name: &str| names.iter().position(|n| n == name).unwrap_or_else(|| panic!("no {name}: {names:?}"));
    assert_eq!(names.len(), 4, "{names:?}");
    assert!(at("rtc-session/initiate-session-with-offer") < at("rtc-session/disconnect-session"), "{names:?}");
    assert_eq!(names[3], "remote-control/end-session", "remote control ends once both are back: {names:?}");

    // Refused for want of a PIN: no session to disconnect; the PIN goes in the next offer.
    let fake = FakeMessenger::new(|name, _| match name {
        "rtc-session/initiate-session-with-offer" => Err(refused("camera_pin_required")),
        _ => Ok(Value::Null),
    });
    let opts = CameraOptions { pin: Some("0000".into()), ..CameraOptions::default() };
    let err = PortOsRig::start(Arc::clone(&fake) as Arc<dyn Messenger>, Bounds::default(), loopback(), &opts).err();
    assert!(matches!(&err, Some(RobotError::Unavailable(m)) if m.contains("PIN") && !m.contains("0000")), "{err:?}");
    let names = fake.names();
    let mut started = names[..2].to_vec();
    started.sort();
    assert_eq!(started, ["remote-control/start-session", "rtc-session/initiate-session-with-offer"], "{names:?}");
    assert_eq!(names[2..], ["remote-control/end-session"]);
    assert_eq!(
        fake.bodies("rtc-session/initiate-session-with-offer")[0]["authorization"],
        json!([{"type": "ROBOROCK_PIN", "pin": "0000"}])
    );
}

/// A Ring: Port OS's relay answers a shared session, which lasts while its request is held. The
/// hold opens with the answer, before the first picture, and closes after `disconnect-session`.
#[test]
fn a_shared_camera_holds_its_request_until_it_closes() {
    let robot = FakeRoborock::new();
    let fake = robot.messenger();
    let shared = CameraOptions { session: CameraSession::Shared, ..CameraOptions::default() };
    let rig = PortOsRig::start_stationary(Arc::clone(&fake) as Arc<dyn Messenger>, loopback(), &shared).unwrap();
    assert_eq!(fake.bodies("rtc-session/initiate-session-with-offer")[0]["sessionMode"], "SHARED");
    until("the hold", || fake.count("hold") == 1);
    assert_eq!(fake.bodies("hold")[0], "req-1", "the offer's own request is held");
    until("the first picture from the shared camera", || rig.camera.rtc().frames_received() > 0);
    assert_eq!(fake.count("hold ended"), 0, "held while the camera is open");
    drop(rig);
    let names = fake.names();
    let at = |n: &str| names.iter().position(|x| x == n).unwrap_or_else(|| unreachable!("no {n} in {names:?}"));
    assert!(at("rtc-session/disconnect-session") < at("hold ended"), "{names:?}");

    // A single-peer session (the Roborock) holds nothing.
    let fake = robot.messenger();
    let rig = PortOsRig::start_stationary(Arc::clone(&fake) as Arc<dyn Messenger>, loopback(), &CameraOptions::default()).unwrap();
    until("the first picture", || rig.camera.rtc().frames_received() > 0);
    drop(rig);
    assert_eq!(fake.count("hold"), 0);
}

#[test]
fn remote_control_and_the_camera_start_together() {
    // start-session is answered only once the camera's offer has been sent: started one after the
    // other, the start would wait out the deadline and fail.
    let (offered, seen) = channel::<()>();
    let offered = Mutex::new(offered);
    let seen = Mutex::new(seen);
    let robot = FakeRoborock::new();
    let fake = robot.messenger_hook(move |name, _| match name {
        "rtc-session/initiate-session-with-offer" => {
            offered.lock().unwrap().send(()).ok();
            None
        }
        "remote-control/start-session" => Some(
            seen.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .map(|()| Value::Null)
                .map_err(|_| ControllerError::Http("the camera's offer was not sent while remote control started".into())),
        ),
        _ => None,
    });
    let rig = start_rig(&fake);
    until("the first picture from the robot's camera", || rig.camera.rtc().frames_received() > 0);
    drop(rig);
}

#[test]
fn a_refused_remote_control_disconnects_the_camera_and_reports_the_refusal() {
    let robot = FakeRoborock::new();
    let fake = robot.messenger_hook(|name, _| (name == "remote-control/start-session").then(|| Err(refused("DEVICE_OFFLINE"))));
    let err = PortOsRig::start(Arc::clone(&fake) as Arc<dyn Messenger>, Bounds::default(), loopback(), &CameraOptions::default()).err();
    assert!(err.is_some(), "remote control's refusal is the start's error");
    assert_eq!(fake.count("rtc-session/disconnect-session"), 1, "{:?}", fake.names());
    assert_eq!(fake.count("remote-control/end-session"), 0, "remote control never started");
}

#[test]
fn without_session_audio_a_sound_goes_through_play_audio_and_keeps_the_busy_rule() {
    let fake = FakeMessenger::new(|_, _| Ok(Value::Null));
    let speaker = PortOsSpeaker::new(Arc::clone(&fake) as Arc<dyn Messenger>, None);
    let happy = pcm(skydive_roborock::Sound::Happy);
    speaker.play(&happy).unwrap();
    let bodies = fake.bodies("media-player/play-audio");
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["audio"]["mimeType"], "audio/wav");
    let wav = base64::engine::general_purpose::STANDARD.decode(bodies[0]["audio"]["data"].as_str().unwrap()).unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(wav.len(), 44 + happy.len() * 2);
    assert!(speaker.playing());
    assert_eq!(speaker.play(&happy), Err(RobotError::SoundBusy), "one sound at a time");
    assert_eq!(fake.count("media-player/play-audio"), 1, "the refused sound was never sent");
    until("the sound to finish", || !speaker.playing());
    speaker.play(&happy).unwrap();
    assert_eq!(fake.count("media-player/play-audio"), 2);

    // A refused sound leaves the speaker free; a lost reply keeps it busy for the sound's length.
    let fake = FakeMessenger::new(|_, _| Err(refused("media_unsupported")));
    let speaker = PortOsSpeaker::new(Arc::clone(&fake) as Arc<dyn Messenger>, None);
    assert!(matches!(speaker.play(&happy), Err(RobotError::Unavailable(_))));
    assert!(!speaker.playing());
    let fake = FakeMessenger::new(|_, _| Err(ControllerError::OutcomeUnknown));
    let speaker = PortOsSpeaker::new(Arc::clone(&fake) as Arc<dyn Messenger>, None);
    assert!(matches!(speaker.play(&happy), Err(RobotError::OutcomeUnknown(_))));
    assert!(speaker.playing(), "a sound that may be playing keeps the microphone shut");
}

#[test]
fn a_robot_that_says_it_is_busy_is_not_sent_the_sound_again_at_once() {
    let fake = FakeMessenger::new(|_, _| Err(refused("talkback_busy")));
    let speaker = PortOsSpeaker::new(Arc::clone(&fake) as Arc<dyn Messenger>, None);
    let happy = pcm(skydive_roborock::Sound::Happy);
    // Asked as often as can be, as a caller that waits for its turn does.
    let ask = |sent: usize| {
        let from = Instant::now();
        until("the next try", || {
            assert_eq!(speaker.play(&happy), Err(RobotError::SoundBusy));
            fake.count("media-player/play-audio") == sent
        });
        from.elapsed()
    };
    ask(1);
    let (second, third) = (ask(2), ask(3));
    assert!(second >= Duration::from_millis(900), "{second:?}");
    assert!(third >= Duration::from_millis(1900), "the wait grows: {third:?}");
}

#[test]
fn with_session_audio_a_sound_goes_over_the_camera_session_and_shuts_the_microphone() {
    let robot = FakeRoborock::new();
    let fake = robot.messenger();
    let rig = start_rig(&fake);
    until("the camera session to connect", || rig.camera.rtc().connected() && rig.camera.rtc().frames_received() > 0);
    assert!(rig.camera.rtc().sends_audio());
    let gate = rig.mic_gate(Duration::ZERO);
    assert!(gate.admit(Instant::now()), "the microphone is open while nothing plays");

    rig.speaker.play(&pcm(skydive_roborock::Sound::Alarm)).unwrap();
    assert!(!gate.admit(Instant::now()), "the microphone is shut while the robot plays");
    assert_eq!(rig.speaker.play(&pcm(skydive_roborock::Sound::Sad)), Err(RobotError::SoundBusy));
    until("the robot's speaker to hear the sound", || robot.heard_samples() > 0);
    assert_eq!(fake.count("media-player/play-audio"), 0, "no fallback when the session takes audio");
    until("the sound to finish", || !rig.speaker.playing());
    assert!(gate.admit(Instant::now()), "the microphone opens again");
    rig.stop();
}

#[test]
fn a_device_is_heard_also_while_it_plays_a_sound() {
    let robot = FakeRoborock::new();
    let fake = robot.messenger();
    let rig = PortOsRig::start_pan_tilt(Arc::clone(&fake) as Arc<dyn Messenger>, loopback(), &CameraOptions::default()).unwrap();
    robot.streamer.lock().unwrap().as_mut().unwrap().hear_a_tone().unwrap();
    let loud = Arc::new(AtomicU64::new(0));
    let heard = Arc::clone(&loud);
    let microphone = rig
        .hear(Box::new(move |pcm| {
            heard.fetch_add(u64::from(pcm.iter().any(|s| s.unsigned_abs() > 1000)), Ordering::SeqCst);
        }))
        .unwrap();
    until("the tone", || loud.load(Ordering::SeqCst) > 5);

    rig.speaker.play(&pcm(Sound::Alarm)).unwrap();
    let before = loud.load(Ordering::SeqCst);
    until("the tone during the sound", || loud.load(Ordering::SeqCst) > before + 5);
    assert!(rig.speaker.playing(), "all of that while the sound played");
    until("the sound to finish", || !rig.speaker.playing());
    assert_eq!(microphone.stats().gated, 0, "nothing was held back");
    drop(microphone);
    rig.stop();
}

#[test]
fn stop_is_sent_while_a_move_is_running() {
    // The fake holds the move's reply: stop goes out at once and returns before it.
    let (release, wait): (Sender<()>, Receiver<()>) = channel();
    let wait = Mutex::new(wait);
    let fake = FakeMessenger::new(move |name, _| {
        if name == "remote-control/move" {
            let _ = wait.lock().unwrap().recv_timeout(DEADLINE);
        }
        Ok(move_reply())
    });
    let robot = Arc::new(PortOsRobot::new(Arc::clone(&fake) as Arc<dyn Messenger>, Bounds::default()));
    robot.start_session().unwrap();
    let mover = std::thread::spawn({
        let robot = Arc::clone(&robot);
        move || robot.send_move(1, MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 3000 })
    });
    until("the move to be sent", || fake.count("remote-control/move") == 1);
    robot.stop().unwrap();
    assert!(!mover.is_finished(), "stop returned before the move's reply");
    assert_eq!(fake.names().last().map(String::as_str), Some("remote-control/stop-session"));
    release.send(()).unwrap();
    assert!(mover.join().unwrap().is_ok());
    assert!(robot.started(), "stop stays in remote control");
}

#[test]
fn go_home_sends_three_messages_in_order() {
    let fake = FakeMessenger::new(|_, _| Ok(Value::Null));
    let robot = PortOsRobot::new(Arc::clone(&fake) as Arc<dyn Messenger>, Bounds::default());
    robot.start_session().unwrap();
    robot.go_home().unwrap();
    assert_eq!(
        fake.names(),
        [
            "remote-control/start-session",
            "remote-control/stop-session",
            "remote-control/end-session",
            "robotic-vacuum-cleaner/return-to-dock"
        ]
    );
    assert!(!robot.started(), "the next drive re-enters remote control");
    robot.start_session().unwrap();
    assert_eq!(fake.count("remote-control/start-session"), 2);
}

#[test]
fn seq_keeps_counting_after_idle() {
    // The robot dropped remote control after 30 s idle: one move is answered "not active", and the
    // next re-enters it on its own, with a higher seqNum and no start-session.
    let replies: Arc<Mutex<Vec<Result<Value, ControllerError>>>> =
        Arc::new(Mutex::new(vec![Ok(move_reply()), Err(refused("remote_control_not_active")), Ok(move_reply())]));
    let script = Arc::clone(&replies);
    let fake =
        FakeMessenger::new(move |name, _| if name == "remote-control/move" { script.lock().unwrap().remove(0) } else { Ok(Value::Null) });
    let robot = PortOsRobot::new(Arc::clone(&fake) as Arc<dyn Messenger>, Bounds::default());
    robot.start_session().unwrap();
    let step = MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 1000 };
    let started = Instant::now();
    assert_eq!(robot.send_move(1, step), Ok(()));
    assert!(started.elapsed() < Duration::from_millis(500), "send_move answers on accept, not after the move");
    assert_eq!(robot.send_move(2, step), Err(RobotError::NotActive));
    robot.start_session().unwrap();
    assert_eq!(robot.send_move(3, step), Ok(()));
    assert_eq!(fake.count("remote-control/start-session"), 1, "no start-session after idle");
    let seqs: Vec<u64> = fake.bodies("remote-control/move").iter().map(|b| b["seqNum"].as_u64().unwrap()).collect();
    assert_eq!(seqs, [1, 2, 3]);
}

#[test]
fn button_steps_keep_to_whole_seconds_where_the_route_allows() {
    let fine = Bounds { min_duration_ms: 100, max_duration_ms: 5000, duration_increment_ms: 50, ..Bounds::default() };
    let whole = whole_seconds(fine);
    assert_eq!((whole.min_duration_ms, whole.max_duration_ms, whole.duration_increment_ms), (1000, 5000, 1000));
    assert_eq!((whole.max_velocity, whole.max_omega), (fine.max_velocity, fine.max_omega), "only durations change");
    let odd = Bounds { min_duration_ms: 100, max_duration_ms: 5000, duration_increment_ms: 300, ..Bounds::default() };
    assert_eq!(whole_seconds(odd), odd, "1 s is not one of its durations");
    let short = Bounds { min_duration_ms: 100, max_duration_ms: 800, duration_increment_ms: 100, ..Bounds::default() };
    assert_eq!(whole_seconds(short), short);

    // The robot fits button steps to whole seconds; lines and batches keep the fine bounds.
    let fake = FakeMessenger::new(|_, _| Ok(Value::Null));
    let robot = PortOsRobot::new(Arc::clone(&fake) as Arc<dyn Messenger>, fine);
    assert_eq!(robot.bounds(), fine);
    assert_eq!(robot.step_bounds(), whole);
    let turn = skydive_roborock::moves::step(Motion::TurnLeft, &robot.step_bounds());
    assert_eq!(turn.duration_ms, 1000, "30 degrees in one whole second, not 650 ms");
}

#[test]
fn a_move_batch_is_sent_only_when_the_route_reports_its_limits() {
    let rc =
        |config: Value| json!({"interfaces": [{"name": "remote-control", "configuration": config, "messages": ["move", "move-batch"]}]});
    let plain = remote_control_from_endpoint(&rc(json!({"maxVelocity": 0.3, "minDuration": 100, "durationIncrement": 50})), None).unwrap();
    assert_eq!(plain.move_batch, None, "named but without its limits: not offered");
    assert_eq!((plain.bounds.min_duration_ms, plain.bounds.duration_increment_ms), (100, 50));
    let half = remote_control_from_endpoint(&rc(json!({"maxBatchMoves": 50})), None).unwrap();
    assert_eq!(half.move_batch, None, "both limits are needed");
    let offered = remote_control_from_endpoint(&rc(json!({"maxBatchMoves": 50, "maxBatchDuration": 15000})), None).unwrap();
    assert_eq!(offered.move_batch, Some(BatchLimits { max_moves: 50, max_ms: 15_000 }));

    let fake = FakeMessenger::new(|name, body| {
        // Port OS refuses a batch longer than the request's time left, before any motion.
        if name == "remote-control/move-batch" && body["moves"].as_array().is_some_and(|m| m.len() == 3) {
            return Err(refused("remote_control_out_of_time"));
        }
        Ok(Value::Null)
    });
    let without = PortOsRobot::new(Arc::clone(&fake) as Arc<dyn Messenger>, Bounds::default());
    assert_eq!(without.batch_limits(), None);
    let moves = [MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 2000 }, MoveCmd { velocity: 0.0, omega: 0.785, duration_ms: 1000 }];
    assert!(matches!(without.send_batch(1, &moves), Err(RobotError::Unavailable(_))));
    assert_eq!(fake.count("remote-control/move-batch"), 0);

    let with = PortOsRobot::new(Arc::clone(&fake) as Arc<dyn Messenger>, offered.bounds).with_move_batch(offered.move_batch);
    assert_eq!(with.batch_limits(), offered.move_batch);
    with.start_session().unwrap();
    with.send_batch(1, &moves).unwrap();
    assert_eq!(
        fake.bodies("remote-control/move-batch"),
        [json!({"seqNum": 1, "moves": [
            {"velocity": 0.3, "omega": 0.0, "duration": 2000},
            {"velocity": 0.0, "omega": 0.785, "duration": 1000}]})]
    );
    let waited = fake.timeouts.lock().unwrap().iter().find(|(n, _)| n == "remote-control/move-batch").map(|(_, t)| *t);
    assert!(waited.is_some_and(|t| t > Duration::from_secs(3)), "a batch answers after it has run: {waited:?}");

    let bad = [MoveCmd { velocity: 0.9, omega: 0.0, duration_ms: 1000 }];
    assert!(matches!(with.send_batch(2, &bad), Err(RobotError::OutOfRange(_))), "checked before it is sent");
    let many = vec![MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 100 }; 51];
    assert!(matches!(with.send_batch(3, &many), Err(RobotError::OutOfRange(_))), "more than 50 moves");
    let long = vec![MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 5000 }; 4];
    assert!(matches!(with.send_batch(4, &long), Err(RobotError::OutOfRange(_))), "more than 15 s");
    assert_eq!(fake.count("remote-control/move-batch"), 1, "nothing oversized was sent");

    let three = [moves[0], moves[1], moves[0]];
    assert!(matches!(with.send_batch(5, &three), Err(RobotError::OutOfTime(_))), "a typed refusal, not outcome unknown");
}

/// `measure start` on the Port OS robot whose moves are answered by `on_move` (given the check's
/// stop, as the CLI's sign-out hook stops it): the check's verdict.
fn measure_start(
    on_move: impl Fn(&skydive::Stop) -> Result<Value, ControllerError> + Send + Sync + 'static,
) -> Result<(), skydive_roborock::exit::Failure> {
    let robot = FakeRoborock::new();
    let opts = measure::Options::default();
    let stop = opts.stop.clone();
    let fake = robot.messenger_with(move || on_move(&stop));
    let rig = start_rig(&fake);
    until("the first picture from the robot's camera", || rig.camera.rtc().frames_received() > 0);
    let parts = rig.parts();
    let measured = measure::Rig { robot: parts.robot, camera: parts.camera, pose: None, label: "portos".into() };
    let outcome = measure::run(Check::Start, &measured, &opts);
    rig.stop();
    assert!(fake.count("remote-control/move") >= 1, "the check sent its move");
    assert!(outcome.report["messages"].as_array().is_some_and(|m| m.iter().any(|e| e["what"] == "end-session")), "cleaned up");
    outcome.verdict(Check::Start)
}

#[test]
fn a_sign_out_mid_measure_exits_with_its_own_code_even_when_it_stopped_the_check() {
    use skydive_roborock::exit::{LINK_REVOKED, NOT_SIGNED_IN};
    for (error, exit, reason) in [
        (ControllerError::Unauthorized, LINK_REVOKED, "LINK_REVOKED"),
        (ControllerError::TokenExpired, NOT_SIGNED_IN, "NOT_SIGNED_IN"),
        (ControllerError::NotLinked, NOT_SIGNED_IN, "NOT_SIGNED_IN"),
    ] {
        let f = measure_start(move |stop| {
            stop.stop();
            Err(error.clone())
        })
        .unwrap_err();
        assert_eq!((f.exit, f.reason()), (exit, Some(reason)), "{f}");
    }
}

#[test]
fn a_move_with_no_reply_mid_measure_exits_outcome_unknown() {
    let f = measure_start(|_| Err(ControllerError::Timeout)).unwrap_err();
    assert_eq!((f.exit, f.reason()), (skydive_roborock::exit::OUTCOME_UNKNOWN, Some("OUTCOME_UNKNOWN")), "{f}");
    assert_eq!(measure_start(|_| Ok(move_reply())), Ok(()), "a check that went through exits 0");
}

/// A rig on a route that offers `move-batch`, whose batches stay out (as a long one runs) until a
/// `stop-session` or `end-session` comes, or the deadline passes.
fn batch_rig(robot: &FakeRoborock) -> (Arc<FakeMessenger>, PortOsRig) {
    let halted = Arc::new((Mutex::new(false), Condvar::new()));
    let fake = robot.messenger_hook(move |name, _| match name {
        "remote-control/stop-session" | "remote-control/end-session" => {
            *halted.0.lock().unwrap() = true;
            halted.1.notify_all();
            Some(Ok(Value::Null))
        }
        "remote-control/move-batch" => {
            let (flag, cv) = &*halted;
            drop(cv.wait_timeout_while(flag.lock().unwrap(), DEADLINE, |h| !*h).unwrap());
            Some(Ok(Value::Null))
        }
        _ => None,
    });
    let rc = RemoteControl { bounds: Bounds::default(), move_batch: Some(BatchLimits { max_moves: 50, max_ms: 15_000 }) };
    let rig = PortOsRig::start(Arc::clone(&fake) as Arc<dyn Messenger>, rc, loopback(), &CameraOptions::default()).unwrap();
    (fake, rig)
}

fn position(names: &[String], name: &str) -> usize {
    names.iter().position(|n| n == name).unwrap_or_else(|| unreachable!("no {name} in {names:?}"))
}

#[test]
fn ending_a_run_halts_the_robot_before_remote_control_ends() {
    let robot = FakeRoborock::new();
    let (fake, rig) = batch_rig(&robot);
    let timeline = Arc::new(Timeline::memory());
    let (_surface, frames) = skydive::surface(skydive::Size::new(1024, 576));
    let app = App::start(rig.parts(), frames, Panel::new(1024, 576), Arc::clone(&timeline)).unwrap();

    app.run_line("F0.6 F0.6");
    until("a batch in flight", || fake.count("remote-control/move-batch") == 1);
    app.stop();
    let names = fake.names();
    let (stop, end) = (position(&names, "remote-control/stop-session"), position(&names, "remote-control/end-session"));
    assert!(stop < end, "stop-session goes before end-session: {names:?}");
    assert!(names[stop..].iter().all(|n| !n.starts_with("remote-control/move")), "nothing moves after the stop: {names:?}");
    let session: Vec<String> = timeline.rows("session").iter().map(|r| r["what"].as_str().unwrap_or_default().to_owned()).collect();
    let (halted, ended) = (position(&session, "robot stopped"), position(&session, "remote control ended"));
    assert!(halted < ended, "{session:?}");

    // The batch out at the stop may earn the same stop again, never after end-session.
    assert!(names[end..].iter().all(|n| n != "remote-control/stop-session"), "{names:?}");
    rig.stop();
    assert_eq!(fake.names().len(), names.len() + 1, "the rig only disconnects: {:?}", fake.names());
    assert_eq!(fake.count("remote-control/end-session"), 1);
}

#[test]
fn the_stop_flag_clears_the_queue_at_once_and_takes_no_new_move() {
    let robot = FakeRoborock::new();
    let (fake, rig) = batch_rig(&robot);
    let timeline = Arc::new(Timeline::memory());
    let (_surface, frames) = skydive::surface(skydive::Size::new(1024, 576));
    let app = App::start(rig.parts(), frames, Panel::new(1024, 576), Arc::clone(&timeline)).unwrap();

    // A batch out, a wait and more moves queued behind it.
    app.run_line("F0.6 F0.3 W1 F0.3");
    until("a batch in flight", || fake.count("remote-control/move-batch") == 1);
    assert!(app.controls().status().queued_ms > 0);
    app.halt();
    let status = app.controls().status();
    assert_eq!((status.queued_ms, status.held), (0, None), "{status:?}");
    assert!(fake.count("remote-control/stop-session") >= 1, "sent before halt returns");
    assert_eq!(fake.count("remote-control/end-session"), 0, "still in remote control until the run stops");

    // The model may still act while the call ends: nothing new is taken.
    app.run_line("F0.3");
    app.click(PanelButton::Move(Motion::Forward));
    app.controls().go_home();
    assert!(app.controls().status().last_error.is_some_and(|e| e.contains("ending")), "a line is refused");
    app.halt();
    app.stop();
    rig.stop();
    let names = fake.names();
    let stop = position(&names, "remote-control/stop-session");
    assert!(names[stop..].iter().all(|n| !n.starts_with("remote-control/move") && !n.starts_with("robotic-vacuum-cleaner")), "{names:?}");
    assert_eq!(fake.count("remote-control/move-batch"), 1);
}

#[test]
fn a_robot_whose_go_home_stop_failed_is_still_halted_when_the_rig_stops() {
    let robot = FakeRoborock::new();
    let stops = Arc::new(Mutex::new(0_u32));
    let counted = Arc::clone(&stops);
    // The first stop-session (go home's) times out; later ones go through.
    let fake = robot.messenger_hook(move |name, _| {
        if name != "remote-control/stop-session" {
            return None;
        }
        let mut n = counted.lock().unwrap();
        *n += 1;
        (*n == 1).then_some(Err(ControllerError::Timeout))
    });
    let rig = start_rig(&fake);
    assert!(rig.robot.go_home().is_err());
    assert!(!rig.robot.started() && rig.robot.halt_owed());
    rig.stop();
    assert!(!rig.robot.halt_owed());
    let names = fake.names();
    let home = names.iter().position(|n| n == "robotic-vacuum-cleaner/return-to-dock").unwrap();
    assert_eq!(names[home + 1..], ["remote-control/stop-session", "rtc-session/disconnect-session"]);
}

#[test]
fn the_rig_halts_a_robot_still_in_remote_control_before_ending_it() {
    let robot = FakeRoborock::new();
    let fake = robot.messenger();
    let rig = start_rig(&fake);
    rig.stop();
    rig.stop();
    let names = fake.names();
    assert_eq!(
        names[1..],
        [
            "rtc-session/initiate-session-with-offer",
            "remote-control/stop-session",
            "remote-control/end-session",
            "rtc-session/disconnect-session"
        ]
    );
}

#[test]
fn a_pan_tilt_rig_pans_the_camera_on_turns_and_never_drives() {
    let robot = FakeRoborock::new();
    let fake = robot.messenger();
    let rig = PortOsRig::start_pan_tilt(Arc::clone(&fake) as Arc<dyn Messenger>, loopback(), &CameraOptions::default()).unwrap();
    assert!(rig.stationary(), "camera only: remote control is never started");
    until("the first picture from the camera", || rig.camera.rtc().frames_received() > 0);
    let session = fake.bodies("rtc-session/initiate-session-with-offer")[0]["sessionId"].clone();

    // A turn pans by its angle inside the camera's own session; driving and go home send nothing.
    let parts = rig.parts();
    let quarter_left = MoveCmd { velocity: 0.0, omega: std::f64::consts::FRAC_PI_4, duration_ms: 2000 };
    let moved = parts.robot.move_and_wait(1, quarter_left).unwrap();
    assert_eq!(moved.turned_deg, 90.0);
    assert_eq!(fake.bodies("camera/step-ptz"), [json!({ "direction": "LEFT", "degrees": 90.0, "sessionId": session })]);
    let drive = parts.robot.send_move(2, MoveCmd { velocity: 0.2, omega: 0.0, duration_ms: 1000 }).unwrap_err();
    assert!(matches!(&drive, RobotError::OutOfRange(why) if why.contains("cannot drive")), "{drive:?}");
    assert!(matches!(parts.robot.go_home(), Err(RobotError::OutOfRange(_))));
    assert_eq!(parts.robot.stop(), Ok(()));
    assert_eq!(fake.bodies("camera/stop-ptz"), [json!({ "sessionId": session })]);
    // A sound goes to the camera's speaker over its own session, and shuts its microphone meanwhile.
    let gate = rig.mic_gate(Duration::ZERO);
    parts.speaker.play(&pcm(Sound::Happy)).unwrap();
    assert!(!gate.admit(Instant::now()), "the camera's microphone is shut while it plays");
    until("the camera's speaker to hear the sound", || robot.heard_samples() > 0);
    until("the sound to finish", || !rig.speaker.playing());
    assert_eq!(fake.count("media-player/play-audio"), 0, "a camera has no media player");

    // The model is told first what it is driving, and the panel's lines pan it.
    let timeline = Arc::new(Timeline::memory());
    let (_surface, frames) = skydive::surface(skydive::Size::new(1024, 576));
    let app = App::start(rig.parts(), frames, Panel::new(1024, 576), Arc::clone(&timeline)).unwrap();
    assert!(app.guide().starts_with(PAN_TILT_GUIDE), "{}", app.guide());
    app.run_line("R45");
    until("the line's pan", || fake.bodies("camera/step-ptz").len() == 2);
    assert_eq!(fake.bodies("camera/step-ptz")[1]["direction"], "RIGHT");
    // U and D on the line tilt it, in the same session, and the timeline records the tilt.
    app.run_line("U20 D10");
    until("the line's tilts", || fake.bodies("camera/step-ptz").len() == 4);
    let tilts = &fake.bodies("camera/step-ptz")[2..];
    assert_eq!(
        tilts,
        [
            json!({ "direction": "UP", "degrees": 20.0, "sessionId": session }),
            json!({ "direction": "DOWN", "degrees": 10.0, "sessionId": session })
        ]
    );
    until("the tilts in the timeline", || {
        timeline.rows("move").iter().filter(|r| r["tilted_deg"].as_f64().is_some_and(|t| t != 0.0)).count() == 2
    });
    until("the tilts counted like the pan before them", || {
        let status = app.controls().status();
        (status.running, status.last_done) == (None, Some(3))
    });

    app.stop();
    rig.stop();
    drop(app);
    drop(rig);
    let names = fake.names();
    assert!(names.iter().all(|n| !n.starts_with("remote-control/")), "nothing drives: {names:?}");
    assert_eq!(names.last().map(String::as_str), Some("rtc-session/disconnect-session"));
}

#[test]
fn a_pan_tilt_camera_whose_session_takes_no_audio_refuses_a_sound_without_a_media_player() {
    let robot = FakeRoborock::new();
    let inner = robot.messenger();
    // The camera answers with audio it sends only: it takes none from us.
    let fake = FakeMessenger::new(move |name, body| {
        let (interface, message) = name.split_once('/').unwrap_or((name, ""));
        let reply = inner.send(interface, message, body.clone(), Duration::from_secs(5));
        if name != "rtc-session/initiate-session-with-offer" {
            return reply;
        }
        let mut reply = reply?;
        let sdp = &mut reply["body"]["answer"]["value"]["sdp"];
        *sdp = json!(sdp.as_str().unwrap_or_default().replace("a=sendrecv", "a=sendonly"));
        Ok(reply)
    });
    let rig = PortOsRig::start_pan_tilt(Arc::clone(&fake) as Arc<dyn Messenger>, loopback(), &CameraOptions::default()).unwrap();
    until("the first picture from the camera", || rig.camera.rtc().frames_received() > 0);
    assert!(!rig.camera.rtc().sends_audio());
    let refused = rig.parts().speaker.play(&pcm(Sound::Happy)).unwrap_err();
    assert_eq!(refused, RobotError::Unavailable(NO_CAMERA_AUDIO.into()));
    assert_eq!(fake.count("media-player/play-audio"), 0);
    rig.stop();
}

#[test]
fn a_stationary_rig_opens_only_the_camera_and_refuses_every_move_and_sound_without_a_message() {
    let robot = FakeRoborock::new();
    let fake = robot.messenger();
    let rig = PortOsRig::start_stationary(Arc::clone(&fake) as Arc<dyn Messenger>, loopback(), &CameraOptions::default()).unwrap();
    assert!(rig.stationary());
    assert_eq!(fake.names(), ["rtc-session/initiate-session-with-offer"], "the camera only");
    until("the first picture from the robot's camera", || rig.camera.rtc().frames_received() > 0);

    // The rig's own robot and speaker refuse at once, without a message.
    let parts = rig.parts();
    let m = MoveCmd { velocity: 0.2, omega: 0.0, duration_ms: 1000 };
    assert!(parts.robot.stationary());
    assert_eq!((parts.robot.keep_alive(), parts.robot.batch_limits()), (None, None), "no keep-alive, no batch");
    assert_eq!(parts.robot.send_move(1, m), Err(RobotError::Stationary));
    assert_eq!(parts.robot.move_and_wait(2, m).err(), Some(RobotError::Stationary));
    assert_eq!(parts.robot.stop(), Ok(()), "halting is a no-op");
    assert_eq!(parts.speaker.play(&pcm(Sound::Happy)), Err(RobotError::Stationary));
    assert_eq!(fake.names(), ["rtc-session/initiate-session-with-offer"]);

    // The panel says so, and refuses its buttons, lines, sounds and go home.
    let timeline = Arc::new(Timeline::memory());
    let (_surface, frames) = skydive::surface(skydive::Size::new(1024, 576));
    let app = App::start(rig.parts(), frames, Panel::new(1024, 576), Arc::clone(&timeline)).unwrap();
    assert!(app.controls().status().stationary);
    assert!(skydive_roborock::status_line(&app.controls().status()).starts_with("stationary"));
    assert!(app.guide().starts_with(STATIONARY_GUIDE), "the model is told first");
    app.click(PanelButton::Move(Motion::Forward));
    until("the step's refusal", || app.controls().status().last_done == Some(1));
    let error = app.controls().status().last_error.unwrap_or_default();
    assert!(error.contains("stationary run"), "{error}");
    app.run_line("F0.3 L90");
    until("the line's refusal", || timeline.rows("move").len() >= 2);
    assert!(timeline.rows("move").iter().all(|r| r["ok"] == false && r["error"].as_str().is_some_and(|e| e.contains("stationary"))));
    let before = timeline.rows("move").len();
    app.run_line("U20");
    until("the tilt's refusal", || timeline.rows("move").len() > before);
    assert!(timeline.rows("move")[before]["error"].as_str().is_some_and(|e| e.contains("stationary")), "a tilt is refused too");
    app.click(PanelButton::Sound(Sound::Happy));
    until("the sound's refusal on the panel", || app.state().note.is_some_and(|n| n.contains("stationary run")));
    app.controls().go_home();
    until("go home's refusal", || app.controls().status().last_error.is_some_and(|e| e.starts_with("go home: stationary")));

    // Stopping disconnects the camera, and that is all.
    app.stop();
    rig.stop();
    rig.stop();
    drop(app);
    drop(rig);
    assert_eq!(fake.names(), ["rtc-session/initiate-session-with-offer", "rtc-session/disconnect-session"]);
    assert_eq!(robot.heard_samples(), 0, "no sound went over the session either");
}

#[test]
fn a_sound_clicked_just_before_the_end_is_still_played() {
    struct Slow(AtomicU64);
    impl Speaker for Slow {
        fn play(&self, _pcm: &[i16]) -> Result<(), RobotError> {
            std::thread::sleep(Duration::from_millis(300)); // how long this robot takes to answer
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }
    let robot = FakeRoborock::new();
    let rig = PortOsRig::start_stationary(robot.messenger() as Arc<dyn Messenger>, loopback(), &CameraOptions::default()).unwrap();
    let speaker = Arc::new(Slow(AtomicU64::new(0)));
    let mut parts = rig.parts();
    parts.speaker = Arc::clone(&speaker) as _;
    let timeline = Arc::new(Timeline::memory());
    let (_surface, frames) = skydive::surface(skydive::Size::new(1024, 576));
    let app = App::start(parts, frames, Panel::new(1024, 576), Arc::clone(&timeline)).unwrap();
    app.click(PanelButton::Sound(Sound::Happy));
    app.stop();
    assert_eq!(speaker.0.load(Ordering::Relaxed), 1);
    let rows = timeline.rows("sound");
    assert!(rows.len() == 1 && rows[0]["ok"] == true, "{rows:?}");
}

#[test]
fn bounded_ring_motion_and_stop_are_bound_to_the_same_live_offer() {
    let robot = FakeRoborock::new();
    let fake = robot.messenger();
    let camera = PortOsCamera::open(fake.clone(), loopback(), &CameraOptions::default()).unwrap();
    let session = &fake.bodies("rtc-session/initiate-session-with-offer")[0]["sessionId"];
    for ms in [0, 99, 2001] {
        assert!(matches!(camera.turn("LEFT", Some(ms)), Err(RobotError::OutOfRange(_))));
    }
    // This fake acknowledges the message with no position. Never treat the lost receipt as a retryable rejection.
    assert!(matches!(camera.turn("LEFT", Some(250)), Err(RobotError::OutcomeUnknown(_))));
    assert!(matches!(camera.stop_axis(true), Err(RobotError::OutcomeUnknown(_))));
    assert_eq!(fake.bodies("camera/move-ptz"), [json!({"sessionId":session,"direction":"LEFT","seconds":0.25})]);
    assert_eq!(fake.bodies("camera/stop-ptz"), [json!({"sessionId":session,"axis":"PAN"})]);
    until("RTC ready", || camera.rtc().connected() && camera.rtc().sends_audio());
    let frames = 5;
    for _ in 0..frames {
        assert!(camera.rtc().send_mixed_frame(&[42; 960]));
    }
    until("outgoing audio counted at the writer and decoded at the peer", || {
        camera.rtc().outgoing_audio() == frames && robot.heard_samples() > 0
    });
}
