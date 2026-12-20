//! `measure` on the simulator: each check of spec 8.1 gives a report with its measurement.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use skydive_roborock::measure::{self, Check, Options, Rig};
use skydive_roborock::{Bounds, LocalSim, World};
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
    let report = measure::run(check, &rig, opts);
    sim.shutdown();
    report.expect("the check ran")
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
    assert!((350.0..1000.0).contains(&start), "start_ms {start}");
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
    assert!(stop < 250.0, "stop_ms {stop}");
    assert_eq!(report["results"]["settled"], true);
}

#[test]
fn takeover_turns_without_waiting_for_the_forward_move() {
    let report = measure(Check::Takeover, 0, &Options::default());
    let started = num(&report, "turn_started_ms");
    assert!(started < 300.0, "turn_started_ms {started}");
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
    assert!(still < 200.0, "longest_still_ms {still}");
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
