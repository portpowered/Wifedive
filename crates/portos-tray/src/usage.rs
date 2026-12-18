//! The tray's part of Wifedive's usage statistics (Skydive Windows plan §9.4): the install and
//! update pings at its start, the setup steps, the Screen... menu item, and the installer's
//! `ANALYTICS=0`. Each event goes to the worker with `portos wifedive analytics record <EVENT>`,
//! which queues it only while statistics are on (and drops it in a shell with an opt-out set);
//! nothing here sends anything itself.
//!
//! The files below mirror the CLI's (`crates/portos/src/wifedive/analytics.rs`); keep them in step.

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use portos_config::Home;
use serde_json::{Value, json};

use crate::portos::{Portos, Report, Stage};
use crate::wifedive::{INSTANCE, config};

/// In the home's state directory: the installer was given `ANALYTICS=0`. Written by `portos-tray
/// --analytics off` (the installer's custom action), removed when statistics are turned on.
pub const INSTALLER_MARKER: &str = "wifedive-analytics-off";
/// In the home's state directory: the setup steps already recorded, one number a line, so setup
/// opened again does not send them twice.
pub const STEPS_FILE: &str = "wifedive-analytics-steps";
/// In the home's state directory: the version the last install or update ping was for.
pub const PINGED_FILE: &str = "wifedive-analytics-pinged";
/// The worker's files in the instance's data directory (`portos-skydive/src/analytics/files.rs`).
const ID_FILE: &str = "analytics-id.json";
const OPT_OUT_FILE: &str = "analytics-opt-out.json";
/// What the daemon writes in [`OPT_OUT_FILE`] for [`INSTALLER_MARKER`].
const INSTALLER: &str = "ANALYTICS=0";

/// Held while a ping or a setup step is read, recorded and noted: the tray sends them from
/// threads that may overlap, and each must go once.
static NOTING: Mutex<()> = Mutex::new(());

/// Takes [`NOTING`]. A test counts, for each home, the callers that have come to take it.
fn noting(home: &Home) -> std::sync::MutexGuard<'static, ()> {
    #[cfg(test)]
    tests::arrived(home);
    #[cfg(not(test))]
    let _ = home;
    NOTING.lock().unwrap_or_else(PoisonError::into_inner)
}

fn marker(home: &Home) -> PathBuf {
    home.state_dir().join(INSTALLER_MARKER)
}

fn data(home: &Home, name: &str) -> PathBuf {
    home.instance_data_dir(INSTANCE).join(name)
}

/// `--analytics off`: the installer's `ANALYTICS=0`. Statistics stay off, pings included, until
/// they are turned on in Settings or with `portos wifedive analytics on`.
///
/// # Errors
/// When the marker cannot be written.
pub fn turn_off_at_install(home: &Home) -> std::io::Result<()> {
    std::fs::create_dir_all(home.state_dir())?;
    std::fs::write(marker(home), "The installer was given ANALYTICS=0: wifedive usage statistics are off until turned on.\n")
}

/// Before the statistics choice is saved: off deletes the stored client id (so a request the
/// worker sends as it restarts carries none); on undoes the installer's `ANALYTICS=0`.
pub fn choosing(home: &Home, on: bool) {
    if !on {
        let _ = std::fs::remove_file(data(home, ID_FILE));
        return;
    }
    let _ = std::fs::remove_file(marker(home));
    let stored = std::fs::read_to_string(data(home, OPT_OUT_FILE)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    if stored.is_some_and(|v| v["offBy"] == INSTALLER) {
        let _ = std::fs::remove_file(data(home, OPT_OUT_FILE));
    }
}

/// Whether a ping is still owed for `version`: none was noted for it, and the installer's
/// `ANALYTICS=0` is not set (a home set up before pings were sent, or an older start, notes the
/// version at once in [`ping_due`]).
fn owed(home: &Home, version: &str) -> bool {
    let last = std::fs::read_to_string(home.state_dir().join(PINGED_FILE));
    last.is_ok_and(|last| last.trim() != version) && !marker(home).exists()
}

/// The ping this start owes, if any: `wd_install` the first time, `wd_update` once a version
/// later. A fresh home (its setup page not finished) notes at its first start that it owes the
/// install ping (an empty [`PINGED_FILE`]), so the ping still goes once the `wifedive` instance
/// exists, even when that is after setup. A home set up before this version (setup finished, no
/// ping noted) owes none: the version it came from is unknown. None, for now, without the instance
/// or with `ANALYTICS=0`.
#[must_use]
pub fn ping_due(home: &Home, version: &str) -> Option<Value> {
    let last = match std::fs::read_to_string(home.state_dir().join(PINGED_FILE)) {
        Ok(last) => last.trim().to_owned(),
        Err(_) if crate::first_run::needs_setup(home) => {
            let _ = pinged(home, "");
            String::new()
        }
        Err(_) => {
            let _ = pinged(home, version);
            return None;
        }
    };
    if last == version || config(home).is_none() || marker(home).exists() {
        return None;
    }
    Some(if last.is_empty() { json!({"event": "wd_install"}) } else { json!({"event": "wd_update", "from_version": last}) })
}

fn pinged(home: &Home, version: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(home.state_dir())?;
    std::fs::write(home.state_dir().join(PINGED_FILE), version)
}

/// Sends the ping [`ping_due`] says, and notes it once the worker has answered (sent or not: off
/// is an answer). Not answered (no instance, daemon or worker yet) leaves it for the next try.
pub fn ping(portos: &dyn Portos, home: &Home, version: &str) {
    let _noting = noting(home);
    if let Some(event) = ping_due(home, version)
        && record(portos, &event).is_some()
    {
        let _ = pinged(home, version);
    }
}

/// Starts Port OS and reports readiness to the tray before trying any owed usage statistics ping.
pub fn start(
    portos: &dyn Portos,
    home: &Home,
    version: &str,
    stage: &mut dyn FnMut(Stage),
    ensure: impl FnOnce(&mut dyn FnMut(Stage)) -> Report,
    ready: impl FnOnce(Report),
    wait_for_wifedive: &mut dyn FnMut() -> bool,
) {
    let report = ensure(stage);
    let up = report.problem.is_none();
    ready(report);
    if up {
        ping_until_ready(portos, home, version, wait_for_wifedive);
    }
}

/// Once Port OS runs: [`ping`], then again after each `wait` while the ping is
/// still owed, so it goes once the `wifedive` instance is ready (made by setup, say, or started
/// late), with no restart. `wait` waits a while and says whether to go on.
fn ping_until_ready(portos: &dyn Portos, home: &Home, version: &str, wait: &mut dyn FnMut() -> bool) {
    loop {
        ping(portos, home, version);
        if !owed(home, version) || !wait() {
            return;
        }
    }
}

/// A setup step left (`step` 1 to 7, `outcome` `done`, `skipped`, `failed` or `quit`), with the
/// typed reason of a failed one.
#[must_use]
pub fn setup_step(step: u64, outcome: &str, error_code: Option<&str>) -> Value {
    let mut event = json!({"event": "wd_setup_step", "step": step, "outcome": outcome});
    if let Some(code) = error_code {
        event["error_code"] = json!(code);
    }
    event
}

/// Sends a setup step's event (the page's `setup-step`) unless that step was already recorded on
/// this computer; notes it once the worker has answered.
pub fn record_step(portos: &dyn Portos, home: &Home, event: &Value) {
    let file = home.state_dir().join(STEPS_FILE);
    let Some(step) = event["step"].as_u64() else { return };
    let _noting = noting(home);
    let done = std::fs::read_to_string(&file).unwrap_or_default();
    if done.lines().any(|l| l.trim() == step.to_string()) {
        return;
    }
    if record(portos, event).is_some() {
        let _ = std::fs::create_dir_all(home.state_dir());
        let _ = std::fs::write(&file, format!("{done}{step}\n"));
    }
}

/// Sends `event` to the worker: whether it was queued, or `None` when nothing answered.
pub fn record(portos: &dyn Portos, event: &Value) -> Option<bool> {
    let o = portos.run(&["--json", "wifedive", "analytics", "record", &event.to_string()]).ok()?;
    (o.code == 0).then(|| o.json()["recorded"] == true)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver};
    use std::time::Duration;

    use super::*;
    use crate::portos::Output;

    struct Recorder(Mutex<Vec<String>>, i32);

    impl Recorder {
        fn calls(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    impl Portos for Recorder {
        fn run(&self, args: &[&str]) -> std::io::Result<Output> {
            self.0.lock().unwrap().push(args.join(" "));
            // Slow, as the CLI is: overlapping calls overlap here.
            std::thread::yield_now();
            Ok(Output { code: self.1, stdout: r#"{"recorded":true}"#.to_owned(), stderr: String::new() })
        }
        fn start_daemon(&self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn home() -> (tempfile::TempDir, Home) {
        let (dir, home) = bare();
        add_instance(&home);
        (dir, home)
    }

    fn bare() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        (dir, home)
    }

    fn add_instance(home: &Home) {
        std::fs::create_dir_all(home.instances_dir()).unwrap();
        std::fs::write(home.instances_dir().join("wifedive.toml"), "[instance]\nid = \"wifedive\"\n").unwrap();
    }

    #[test]
    fn install_then_update_each_pinged_once() {
        let (_dir, home) = home();
        let unanswered = Recorder(Mutex::new(vec![]), 1);
        ping(&unanswered, &home, "0.6.0");
        assert_eq!(ping_due(&home, "0.6.0"), Some(json!({"event": "wd_install"})), "not answered: tried again next start");
        let portos = Recorder(Mutex::new(vec![]), 0);
        ping(&portos, &home, "0.6.0");
        ping(&portos, &home, "0.6.0");
        ping(&portos, &home, "0.7.0-rc.1");
        assert_eq!(
            portos.calls(),
            [
                r#"--json wifedive analytics record {"event":"wd_install"}"#,
                r#"--json wifedive analytics record {"event":"wd_update","from_version":"0.6.0"}"#
            ]
        );
    }

    #[test]
    fn no_ping_with_analytics_0_without_an_instance_or_for_a_home_set_up_before() {
        let (_dir, home) = home();
        turn_off_at_install(&home).unwrap();
        assert_eq!(ping_due(&home, "0.6.0"), None);
        choosing(&home, true);
        assert!(ping_due(&home, "0.6.0").is_some(), "turning them on undoes ANALYTICS=0");
        let (_old, old) = home_set_up_before();
        assert_eq!(ping_due(&old, "0.6.0"), None, "set up before pings were sent: the version it came from is unknown");
        assert_eq!(ping_due(&old, "0.7.0"), Some(json!({"event": "wd_update", "from_version": "0.6.0"})));
        std::fs::remove_file(old.instances_dir().join("wifedive.toml")).unwrap();
        assert_eq!(ping_due(&old, "0.8.0"), None);
    }

    fn home_set_up_before() -> (tempfile::TempDir, Home) {
        let (dir, home) = home();
        crate::first_run::mark_done(&home).unwrap();
        (dir, home)
    }

    #[test]
    fn a_fresh_install_pings_once_the_instance_exists_even_after_setup() {
        let (_dir, home) = bare();
        assert_eq!(ping_due(&home, "0.6.0"), None, "no instance at the first start");
        crate::first_run::mark_done(&home).unwrap();
        add_instance(&home);
        assert_eq!(ping_due(&home, "0.6.0"), Some(json!({"event": "wd_install"})), "still owed after setup");
    }

    #[test]
    fn off_deletes_the_client_id_and_on_the_installers_opt_out() {
        let (_dir, home) = home();
        std::fs::create_dir_all(home.instance_data_dir(INSTANCE)).unwrap();
        std::fs::write(data(&home, ID_FILE), r#"{"client_id":"x"}"#).unwrap();
        choosing(&home, false);
        assert!(!data(&home, ID_FILE).exists());
        std::fs::write(data(&home, OPT_OUT_FILE), r#"{"offBy":"DO_NOT_TRACK"}"#).unwrap();
        choosing(&home, true);
        assert!(data(&home, OPT_OUT_FILE).exists(), "the daemon's environment is not the tray's to undo");
        std::fs::write(data(&home, OPT_OUT_FILE), r#"{"offBy":"ANALYTICS=0"}"#).unwrap();
        choosing(&home, true);
        assert!(!data(&home, OPT_OUT_FILE).exists());
        assert_eq!(setup_step(4, "failed", Some("MICROPHONE_UNAVAILABLE"))["error_code"], "MICROPHONE_UNAVAILABLE");
    }

    #[test]
    fn a_setup_step_is_recorded_once_across_setup_opened_again() {
        let (_dir, home) = home();
        let unanswered = Recorder(Mutex::new(vec![]), 1);
        record_step(&unanswered, &home, &setup_step(5, "done", None));
        let portos = Recorder(Mutex::new(vec![]), 0);
        for _ in 0..2 {
            record_step(&portos, &home, &setup_step(5, "done", None));
            record_step(&portos, &home, &setup_step(6, "done", None));
        }
        assert_eq!(
            portos.calls(),
            [
                r#"--json wifedive analytics record {"event":"wd_setup_step","outcome":"done","step":5}"#,
                r#"--json wifedive analytics record {"event":"wd_setup_step","outcome":"done","step":6}"#
            ],
            "not answered: tried again; then each once"
        );
    }

    /// Callers that came to take the noting lock, by home.
    static ARRIVED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    pub(super) fn arrived(home: &Home) {
        ARRIVED.lock().unwrap_or_else(PoisonError::into_inner).push(home.state_dir());
    }

    fn arrivals(home: &Home) -> usize {
        ARRIVED.lock().unwrap_or_else(PoisonError::into_inner).iter().filter(|p| **p == home.state_dir()).count()
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "{what}");
            std::thread::park_timeout(std::time::Duration::from_millis(5));
        }
    }

    /// The worker, holding its first answer until the test opens the gate.
    struct Gated {
        calls: Mutex<Vec<String>>,
        entered: AtomicBool,
        open: Mutex<Receiver<()>>,
    }

    impl Portos for Gated {
        fn run(&self, args: &[&str]) -> std::io::Result<Output> {
            self.calls.lock().unwrap().push(args.join(" "));
            if !self.entered.swap(true, Ordering::AcqRel) {
                let _ = self.open.lock().unwrap().recv_timeout(Duration::from_secs(10));
            }
            Ok(Output { code: 0, stdout: r#"{"recorded":true}"#.to_owned(), stderr: String::new() })
        }
        fn start_daemon(&self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn overlapping_steps_record_each_once_and_both_are_noted() {
        let (_dir, home) = home();
        let (release, gate) = mpsc::sync_channel(0);
        let portos = Gated { calls: Mutex::default(), entered: AtomicBool::default(), open: Mutex::new(gate) };
        std::thread::scope(|s| {
            let release = release;
            s.spawn(|| record_step(&portos, &home, &setup_step(5, "done", None)));
            until("the first step never reached the worker", || portos.entered.load(Ordering::Acquire));
            // While the first is being recorded: the same step again, and another.
            s.spawn(|| record_step(&portos, &home, &setup_step(5, "done", None)));
            s.spawn(|| record_step(&portos, &home, &setup_step(6, "done", None)));
            until("the others never came", || arrivals(&home) == 3);
            drop(release);
        });
        let mut calls = portos.calls.lock().unwrap().clone();
        calls.sort();
        assert_eq!(
            calls,
            [
                r#"--json wifedive analytics record {"event":"wd_setup_step","outcome":"done","step":5}"#,
                r#"--json wifedive analytics record {"event":"wd_setup_step","outcome":"done","step":6}"#
            ],
            "the same step once"
        );
        let noted = std::fs::read_to_string(home.state_dir().join(STEPS_FILE)).unwrap();
        let mut lines: Vec<&str> = noted.lines().collect();
        lines.sort_unstable();
        assert_eq!(lines, ["5", "6"], "both steps noted");
    }
}
