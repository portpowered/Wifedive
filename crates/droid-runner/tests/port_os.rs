//! The calls to Port OS over HTTP, and a device opened, driven and closed through it.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droid_devices::portos::EndpointMessenger;
use droid_devices::{CommandLog, CommandOutcome, DeviceDriver, MoveCmd, OpenError, PortOsDriver, Robot};
use droid_model::ModelError;
use portos_cloud::agent_runs::{
    ControlPlane, DesiredState, Exit, ExitReason, HttpControlPlane, Report, RunCallError, RunStatus, TaskStatus, Usage, UsagePart,
    UsageUnit,
};
use portos_cloud::controller::BlockingController;
use portos_config::model::DeviceClientSection;
use portos_testkit::droid::{FakePortOs, Keys, ScriptedPortOs};
use portos_testkit::gpt_live::{Answer, ENDS_AT, FakeLive};
use skydive_rtc::{PacketPath, UdpPath};

const STARTING: Report = Report { status: RunStatus::Starting, exit: None, usage: Vec::new() };

fn server(script: &ScriptedPortOs) -> FakePortOs {
    FakePortOs::start(0, script.clone(), Keys { device: "device".into(), report: "report".into() }).unwrap()
}

fn until(what: &str, f: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_report_is_answered_with_what_to_do() {
    let script = ScriptedPortOs::new();
    let server = server(&script);
    let control = HttpControlPlane::new(&server.url(), "run-1", "report").unwrap();
    script.ask("t1", "find the ball");
    script.offer("v1", "v=0 offer");
    let directions = control.report(&STARTING).unwrap();
    assert_eq!(directions.desired_state, DesiredState::Running);
    assert_eq!((directions.tasks[0].text.as_str(), directions.tasks[0].status), ("find the ball", TaskStatus::Queued));
    assert_eq!(directions.viewer_offers[0].offer_sdp, "v=0 offer");
    assert!(!format!("{directions:?}").contains("v=0"), "an offer is never printed");

    assert_eq!(control.answer_viewer("v1", "v=0 answer"), Ok(()));
    assert_eq!(script.answer("v1").as_deref(), Some("v=0 answer"));
    assert_eq!(control.answer_viewer("v1", "v=0 answer"), Err(RunCallError::ViewerGone));

    let exit = Exit { reason: ExitReason::UserStopped, message: "The session was stopped".into() };
    let usage = vec![Usage { part: UsagePart::Thinking, unit: UsageUnit::CachedInputTokens, quantity: 60 }];
    let last = Report { status: RunStatus::Exited, exit: Some(exit.clone()), usage: usage.clone() };
    let sent = serde_json::to_value(&last).unwrap();
    assert_eq!(sent["usage"], serde_json::json!([{"part": "THINKING", "unit": "CACHED_INPUT_TOKENS", "quantity": 60}]));
    assert!(serde_json::to_value(&STARTING).unwrap().get("usage").is_none(), "an older Port OS refuses what it doesn't know");
    control.report(&last).unwrap();
    assert_eq!((script.exit(), script.usage()), (Some(exit), usage));
}

/// The run stops the music and every move after five seconds without an answer.
#[test]
fn a_report_that_is_lost_on_the_way_is_given_up_in_time_for_the_next_one() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let answers = std::thread::spawn(move || {
        // Takes the first report and never answers it.
        let _lost = listener.accept().unwrap();
        let (mut next, _) = listener.accept().unwrap();
        let _ = next.read(&mut [0; 4096]).unwrap();
        next.write_all(b"HTTP/1.1 409 Conflict\r\ncontent-length: 0\r\n\r\n").unwrap();
    });
    let control = HttpControlPlane::new(&url, "run-1", "report").unwrap();
    let running = Report { status: RunStatus::Running, exit: None, usage: Vec::new() };
    let began = Instant::now();
    assert!(matches!(control.report(&running), Err(RunCallError::Unavailable(_))));
    assert_eq!(control.report(&running), Err(RunCallError::SessionEnded), "the next one has a connection of its own");
    assert!(began.elapsed() < Duration::from_secs(4), "{:?}", began.elapsed());
    answers.join().unwrap();
}

#[test]
fn each_refusal_says_whether_to_stop_or_to_try_again() {
    let script = ScriptedPortOs::new();
    let server = server(&script);
    let control = HttpControlPlane::new(&server.url(), "run-1", "report").unwrap();
    for e in [RunCallError::Replaced, RunCallError::SessionEnded, RunCallError::Rejected(400)] {
        script.failing(Some(e.clone()));
        assert_eq!(control.report(&STARTING), Err(e));
    }
    script.failing(Some(RunCallError::Unavailable("scripted".into())));
    assert_eq!(control.report(&STARTING), Err(RunCallError::Unavailable("HTTP 503".into())));
    let stranger = HttpControlPlane::new(&server.url(), "run-1", "device").unwrap();
    assert_eq!(stranger.report(&STARTING), Err(RunCallError::Replaced), "each token is for its own calls");

    let url = server.url();
    drop(server);
    let gone = HttpControlPlane::new(&url, "run-SECRET", "report").unwrap().report(&STARTING);
    assert!(matches!(&gone, Err(RunCallError::Unavailable(why)) if !why.contains("run-SECRET")), "{gone:?}");
    assert!(HttpControlPlane::new("http://api.example.test", "run-1", "report").is_err(), "a token goes over HTTPS only");
}

#[test]
fn an_agent_reads_and_saves_what_it_is_told_over_http() {
    let script = ScriptedPortOs::new();
    let server = server(&script);
    let control = HttpControlPlane::new(&server.url(), "run-1", "report").unwrap();
    let read = control.profile().unwrap();
    assert_eq!((read.settings.instructions.as_str(), read.self_editing, read.saves_left), ("Be kind to the cat.", true, 20));

    let mut mine = read.settings.clone();
    mine.name = "Rover".into();
    let saved = control.save_profile(&read.etag, &mine).unwrap();
    assert_eq!((&saved.settings, saved.saves_left), (&mine, 19));
    assert_eq!(script.saved_settings().as_ref(), Some(&mine));
    assert_eq!(control.save_profile(&read.etag, &mine), Err(RunCallError::Rejected(412)), "of an older version");
    script.owner_saves(|p| p.self_editing = false);
    let now = control.profile().unwrap();
    assert_eq!(control.save_profile(&now.etag, &mine), Err(RunCallError::Rejected(403)));

    script.forget_profiles();
    assert_eq!(control.profile(), Err(RunCallError::Rejected(404)), "a Port OS from before these calls");
    let stranger = HttpControlPlane::new(&server.url(), "run-1", "device").unwrap();
    assert_eq!(stranger.profile(), Err(RunCallError::Replaced));
}

#[test]
fn port_os_places_a_call_to_a_model_and_says_why_not() {
    let script = ScriptedPortOs::new();
    let server = server(&script);
    let control = HttpControlPlane::new(&server.url(), "run-1", "report").unwrap();
    assert_eq!(control.place_model_call("v=0"), Err(RunCallError::Rejected(409)), "a run of another model");
    let live = FakeLive::new();
    script.place_calls_with(live.placer());
    live.answer_with(Answer::Garbage("v=0 answer".into()));
    let placed = control.place_model_call("v=0 offer").unwrap();
    assert_eq!((placed.answer_sdp.as_str(), placed.session_expires_at.as_str()), ("v=0 answer", ENDS_AT));
    assert!(!format!("{placed:?}").contains("v=0"), "an answer is never printed");
    live.answer_with(Answer::Refuse(ModelError::Refused("no".into())));
    assert_eq!(control.place_model_call("v=0 offer"), Err(RunCallError::Rejected(502)));
    live.answer_with(Answer::Refuse(ModelError::OutcomeUnknown("slow".into())));
    assert_eq!(control.place_model_call("v=0 offer"), Err(RunCallError::Unavailable("HTTP 504".into())));
    script.not_ready(1);
    assert_eq!(control.place_model_call("v=0 offer"), Err(RunCallError::Rejected(503)), "no call was placed");
    let stranger = HttpControlPlane::new(&server.url(), "run-1", "device").unwrap();
    assert_eq!(stranger.place_model_call("v=0 offer"), Err(RunCallError::Replaced));
    assert_eq!(live.calls(), 3, "one each");
}

fn driver(server: &FakePortOs, token: &str, log: CommandLog) -> PortOsDriver {
    let service = DeviceClientSection { api_url: server.url(), auth_url: server.url(), ..DeviceClientSection::default() };
    let controller = BlockingController::from_access_token(token.into(), &service).unwrap();
    let path = || UdpPath::bind(IpAddr::V4(Ipv4Addr::LOCALHOST)).map(|p| Box::new(p) as Box<dyn PacketPath>);
    PortOsDriver::new(Arc::new(EndpointMessenger::new(controller, "endpoint", None)), log, Box::new(path))
}

#[test]
fn a_device_is_opened_without_moving_it_driven_closed_and_opened_again() {
    let server = server(&ScriptedPortOs::new());
    let seen: Arc<Mutex<Vec<(String, CommandOutcome)>>> = Arc::default();
    let log = Arc::clone(&seen);
    let driver = driver(&server, "device", Arc::new(move |_, message, outcome| log.lock().unwrap().push((message.to_owned(), outcome))));

    let device = driver.open().unwrap();
    until("a picture", || device.pictures() > 0);
    assert_eq!(server.sim().docked(), Ok(Some(true)));
    assert!(!server.messages().iter().any(|m| m.starts_with("remote-control/")), "opening is not driving: {:?}", server.messages());

    let robot = device.parts().robot;
    robot.start_session().unwrap();
    robot.send_move(1, MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 1000 }).unwrap();
    until("the robot to leave its dock", || server.sim().docked() == Ok(Some(false)));
    device.close();
    device.close();
    let messages = server.messages();
    assert_eq!(messages.iter().filter(|m| *m == "rtc-session/disconnect-session").count(), 1, "{messages:?}");
    assert!(messages.contains(&"remote-control/end-session".to_owned()), "{messages:?}");
    let seen = seen.lock().unwrap().clone();
    assert!(seen.contains(&("move".into(), CommandOutcome::Succeeded)), "{seen:?}");

    let device = driver.open().unwrap();
    until("a picture of the second session", || device.pictures() > 0);
    device.close();
}

#[test]
fn a_token_that_is_refused_is_a_lost_sign_in() {
    let server = server(&ScriptedPortOs::new());
    let driver = driver(&server, "expired", Arc::new(|_, _, _| {}));
    assert!(matches!(driver.open().err(), Some(OpenError::SignIn(_))));
}

#[test]
fn fixed_camera_voice_is_opt_in_and_never_moves_or_uses_the_media_player() {
    use droid_devices::portos::{CameraOptions, PortOsRig};
    use droid_devices::{OpenDevice as _, RobotError};
    let server = server(&ScriptedPortOs::new());
    for voice in [false, true] {
        let service = DeviceClientSection { api_url: server.url(), auth_url: server.url(), ..DeviceClientSection::default() };
        let controller = BlockingController::from_access_token("device".into(), &service).unwrap();
        let messenger = Arc::new(EndpointMessenger::new(controller, "endpoint", None));
        let path = Box::new(UdpPath::bind(Ipv4Addr::LOCALHOST.into()).unwrap());
        let device = if voice {
            PortOsRig::start_fixed_voice(messenger, path, &CameraOptions::default()).unwrap()
        } else {
            PortOsRig::start_stationary(messenger, path, &CameraOptions::default()).unwrap()
        };
        until("fixed camera video", || device.pictures() > 0);
        let parts = device.parts();
        assert!(parts.robot.stationary());
        assert_eq!(parts.robot.go_home(), Err(RobotError::Stationary));
        if voice {
            let line = parts.speaker.line().unwrap();
            until("negotiated speaker", || line.connected());
            assert!(line.send(&[5000; 960]));
            until("a sent audio frame", || line.sent() > 0);
        } else {
            assert!(parts.speaker.line().is_none());
            assert_eq!(parts.speaker.play(&[5000; 960]), Err(RobotError::Stationary));
        }
        device.close();
    }
    assert!(server.messages().iter().all(|m| m.starts_with("rtc-session/")));
}
