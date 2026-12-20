//! `measure` on the simulator: each check of spec 8.1 gives a report with its measurement.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use skydive_roborock::measure::{self, Check, Options, Rig};
use skydive_roborock::{Bounds, Camera, CameraFrame, LocalSim, MoveCmd, Robot, RobotError, World};
use skydive_sim::SimOptions;

fn sim_rig(start_delay_ms: u32) -> (Arc<LocalSim>, Rig) {
    let sim = LocalSim::start_with(World::demo(), Bounds::default(), SimOptions { start_delay_ms });
    let pose = Arc::clone(&sim);
    let rig =
        Rig { robot: Arc::clone(&sim) as _, camera: Arc::clone(&sim) as _, pose: Some(Arc::new(move || pose.pose())), label: "sim".into() };
    (sim, rig)
}

fn measure(check: Check, start_delay_ms: u32, opts: &Options) -> Value {
    let (sim, rig) = sim_rig(start_delay_ms);
    let outcome = measure::run(check, &rig, opts);
    sim.shutdown();
    assert_eq!(outcome.error, None);
    assert!(!outcome.stopped);
    outcome.report
}

fn num(report: &Value, key: &str) -> f64 {
    report["results"][key].as_f64().expect("a number in the results")
}

#[test]
fn names_round_trip_and_a_wrong_one_lists_the_checks() {
    for (name, check) in Check::ALL {
        assert_eq!(Check::parse(name), Ok(check));
        assert_eq!(check.name(), name);
    }
    let e = Check::parse("nope").unwrap_err();
    assert!(e.contains("short-moves") && e.contains("home"), "{e}");
}

#[test]
fn start_reports_the_simulators_start_delay() {
    let report = measure(Check::Start, 400, &Options::default());
    let start = num(&report, "start_ms");
    assert!((350.0..2500.0).contains(&start), "start_ms {start}");
    assert_eq!(report["check"], "start");
    assert_eq!(report["results"]["moved"], true);
    assert!(report["messages"].as_array().is_some_and(|m| m.iter().any(|e| e["what"] == "start-session")));
    assert!(report["frames"].as_array().is_some_and(|f| f.len() > 10));
}

#[test]
fn stop_reports_a_halt_within_a_picture_or_two() {
    let report = measure(Check::Stop, 0, &Options::default());
    assert_eq!(report["results"]["moved_before_stop"], true);
    let stop = num(&report, "stop_ms");
    assert!(stop < 1000.0, "stop_ms {stop}");
    assert_eq!(report["results"]["settled"], true);
}

#[test]
fn takeover_turns_without_waiting_for_the_forward_move() {
    let report = measure(Check::Takeover, 0, &Options::default());
    let started = num(&report, "turn_started_ms");
    assert!(started < 1200.0, "turn_started_ms {started}");
    assert_eq!(report["results"]["turn_started_before_forward_ended"], true);
}

#[test]
fn short_moves_say_which_ones_the_robot_took() {
    let report = measure(Check::ShortMoves, 0, &Options::default());
    let moves = report["results"]["moves"].as_array().expect("moves");
    assert_eq!(moves.len(), 3);
    assert_eq!(moves[0]["accepted"], true);
    assert_eq!(moves[0]["moved"], true);
    assert!(moves[0]["distance_m"].as_f64().is_some_and(|d| (d - 0.1).abs() < 0.03), "{}", moves[0]);
}

#[test]
fn turns_come_back_to_the_same_picture() {
    let report = measure(Check::Turn, 0, &Options::default());
    for key in ["l360", "l90_x4"] {
        let err = report["results"][key]["pose_error"]["heading_error_deg"].as_f64().expect("heading error");
        assert!(err.abs() < 3.0, "{key}: {err}");
        let diff = report["results"][key]["picture_diff"].as_f64().expect("picture diff");
        assert!(diff < 2.0, "{key}: picture diff {diff}");
    }
}

#[test]
fn the_square_comes_back() {
    let report = measure(Check::Square, 0, &Options::default());
    let pose = &report["results"]["square_0_6_m"]["pose_error"];
    assert!(pose["offset_m"].as_f64().is_some_and(|d| d < 0.05), "{pose}");
    assert!(pose["heading_error_deg"].as_f64().is_some_and(|d| d.abs() < 3.0), "{pose}");
}

#[test]
fn a_chain_has_no_still_pictures_between_its_moves() {
    let report = measure(Check::Chain, 0, &Options::default());
    assert_eq!(report["results"]["moved"], true);
    let still = num(&report, "longest_still_ms");
    assert!(still < 800.0, "longest_still_ms {still}");
    assert!(report["messages"].as_array().is_some_and(|m| m.iter().filter(|e| e["seq"].is_u64()).count() >= 3));
}

#[test]
fn idle_re_entry_runs_the_second_move_without_a_new_session() {
    let opts = Options { idle: Duration::from_millis(600), ..Options::default() };
    let report = measure(Check::Idle, 0, &opts);
    assert_eq!(report["results"]["second_move_accepted"], true);
    assert_eq!(report["results"]["second_moved"], true);
    let starts = report["messages"].as_array().expect("messages").iter().filter(|e| e["what"] == "start-session").count();
    assert_eq!(starts, 1);
}

#[test]
fn go_home_ends_docked() {
    let report = measure(Check::Home, 0, &Options::default());
    assert_eq!(report["results"]["docked"], true);
    assert!(report["results"]["docked_ms"].as_f64().is_some());
}

#[test]
fn the_binary_writes_the_report_only_where_asked() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("stop.json");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_skydive-roborock"))
        .args(["measure", "stop", "--robot", "sim", "--out"])
        .arg(&path)
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&std::fs::read(&path).expect("report")).expect("json");
    assert_eq!(report["check"], "stop");
    assert!(report["results"]["stop_ms"].as_f64().is_some());
    assert!(out.stdout.is_empty(), "nothing on stdout when --out names a file");
    let files: Vec<_> = std::fs::read_dir(dir.path()).expect("dir").collect();
    assert_eq!(files.len(), 1);

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_skydive-roborock"))
        .args(["measure", "start", "--robot", "sim"])
        .output()
        .expect("run");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout).expect("stdout is the report");
    assert_eq!(report["check"], "start");

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_skydive-roborock"))
        .args(["measure", "bogus", "--robot", "sim"])
        .output()
        .expect("run");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no check named"));
}

#[test]
fn a_report_says_how_still_the_picture_is_before_the_first_move() {
    let report = measure(Check::Start, 0, &Options::default());
    let floor = report["noise_floor"].as_f64().expect("noise floor");
    assert!(floor < 0.05, "a standing simulator differs by {floor}");
}

/// A robot that records what it was sent, refuses every move, and (when told) panics instead.
struct Refusing {
    calls: Mutex<Vec<&'static str>>,
    panic: bool,
}

impl Robot for Refusing {
    fn bounds(&self) -> Bounds {
        Bounds::default()
    }
    fn start_session(&self) -> Result<(), RobotError> {
        self.calls.lock().unwrap().push("start-session");
        Ok(())
    }
    fn move_and_wait(&self, _: u64, _: MoveCmd) -> Result<skydive_roborock::Moved, RobotError> {
        Err(RobotError::OutcomeUnknown("lost".into()))
    }
    fn send_move(&self, _: u64, _: MoveCmd) -> Result<(), RobotError> {
        assert!(!self.panic, "the robot blew up");
        self.calls.lock().unwrap().push("send-move");
        Err(RobotError::OutcomeUnknown("reply lost".into()))
    }
    fn stop(&self) -> Result<(), RobotError> {
        self.calls.lock().unwrap().push("stop-session");
        Ok(())
    }
    fn go_home(&self) -> Result<(), RobotError> {
        Ok(())
    }
    fn end_session(&self) -> Result<(), RobotError> {
        self.calls.lock().unwrap().push("end-session");
        Ok(())
    }
}

/// A camera that shows the same picture, new each time it is asked.
struct Still;

impl Camera for Still {
    fn latest(&self) -> Option<CameraFrame> {
        Some(CameraFrame { rgba: Arc::new(vec![7; 8 * 8 * 4]), width: 8, height: 8, captured: std::time::Instant::now() })
    }
}

fn refusing_rig(panic: bool) -> (Arc<Refusing>, Rig) {
    let robot = Arc::new(Refusing { calls: Mutex::new(Vec::new()), panic });
    (Arc::clone(&robot), Rig { robot: robot as _, camera: Arc::new(Still), pose: None, label: "fake".into() })
}

#[test]
fn a_failed_move_still_halts_and_ends_remote_control_and_the_report_keeps_what_it_has() {
    let (robot, rig) = refusing_rig(false);
    let outcome = measure::run(Check::Start, &rig, &Options::default());
    assert!(outcome.error.as_deref().is_some_and(|e| e.contains("outcome unknown")), "{:?}", outcome.error);
    assert_eq!(*robot.calls.lock().unwrap(), ["start-session", "send-move", "stop-session", "end-session"]);
    assert_eq!(outcome.report["error"], outcome.error.clone().map_or(Value::Null, Value::from));
    assert!(outcome.report["messages"].as_array().is_some_and(|m| m.iter().any(|e| e["what"] == "send-move 0.2 m/s 1000 ms")));
    assert!(outcome.report["noise_floor"].is_number());
}

#[test]
fn a_panic_in_a_check_still_halts_and_ends_remote_control() {
    let (robot, rig) = refusing_rig(true);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| measure::run(Check::Start, &rig, &Options::default())));
    assert!(result.is_err());
    let calls = robot.calls.lock().unwrap().clone();
    assert_eq!(calls, ["start-session", "stop-session", "end-session"]);
}

#[test]
fn stopping_ends_the_check_early_and_reports_stopped() {
    let (robot, rig) = refusing_rig(false);
    let opts = Options::default();
    let stop = opts.stop.clone();
    let timer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        stop.stop();
    });
    let started = std::time::Instant::now();
    let outcome = measure::run(Check::Idle, &rig, &Options { idle: Duration::from_secs(60), ..opts });
    timer.join().expect("timer");
    assert!(started.elapsed() < Duration::from_secs(30));
    assert!(outcome.stopped || outcome.error.is_some(), "{outcome:?}");
    let calls = robot.calls.lock().unwrap().clone();
    assert!(calls.ends_with(&["stop-session", "end-session"]), "{calls:?}");
}

#[test]
fn a_stop_during_a_long_idle_wait_gives_a_stopped_report_on_the_simulator() {
    let (sim, rig) = sim_rig(0);
    let opts = Options { idle: Duration::from_secs(60), ..Options::default() };
    let stop = opts.stop.clone();
    let timer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(2500));
        stop.stop();
    });
    let outcome = measure::run(Check::Idle, &rig, &opts);
    timer.join().expect("timer");
    assert!(outcome.stopped, "{outcome:?}");
    assert_eq!(outcome.error, None);
    assert_eq!(outcome.report["stopped"], true);
    assert!(outcome.report["messages"].as_array().is_some_and(|m| m.iter().any(|e| e["what"] == "end-session")));
    sim.shutdown();
}

#[test]
fn the_binary_refuses_disagreeing_robots_and_an_unwritable_report_path() {
    let mismatch = std::process::Command::new(env!("CARGO_BIN_EXE_skydive-roborock"))
        .args(["--robot", "sim", "measure", "start", "--robot", "portos"])
        .output()
        .expect("run");
    assert_eq!(mismatch.status.code(), Some(2), "a usage error");
    assert!(String::from_utf8_lossy(&mismatch.stderr).contains("disagree"));

    // An unwritable report path is refused before anything drives.
    let dir = tempfile::tempdir().expect("tempdir");
    let bad = dir.path().join("no-such-dir").join("r.json");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_skydive-roborock"))
        .args(["measure", "start", "--out"])
        .arg(&bad)
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(1), "REPORT_UNWRITABLE");
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot write"));
    assert_eq!(out.stdout.len(), 0);
}

#[test]
fn the_binary_refuses_the_old_pin_variable_and_takes_the_robot_from_the_config() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_skydive-roborock"))
        .args(["measure", "start", "--robot", "sim"])
        .env("SKYDIVE_ROBOROCK_PIN", "1234")
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stderr).contains("SKYDIVE_ROBOROCK_PIN is no longer read"));

    // robot.toml says portos: measure means the real robot, and without an endpoint it stops before
    // anything starts.
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("robot.toml");
    std::fs::write(&config, "robot = \"portos\"\n").expect("write");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_skydive-roborock"))
        .arg("--config")
        .arg(&config)
        .args(["measure", "start"])
        .env_remove("SKYDIVE_ROBOROCK_PIN")
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stderr).contains("needs --endpoint"));
}
