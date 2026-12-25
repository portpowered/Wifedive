//! The `droid-runner` program as its container starts it, against mocks over real HTTP and WebRTC.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use portos_testkit::droid::{Scenario, fake_voice_folder};

/// Kills the program if a test fails half way.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn runner() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_droid-runner"));
    command.env_clear().stdout(Stdio::piped()).stderr(Stdio::piped());
    // What a program on Windows cannot do without.
    for keep in ["SystemRoot", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(keep) {
            command.env(keep, value);
        }
    }
    command
}

#[test]
fn a_run_drives_is_watched_and_ends_and_its_log_holds_no_secret() {
    let folder = tempfile::tempdir().unwrap();
    let scenario = Scenario::start().unwrap();
    let env = scenario.env(folder.path().to_str().unwrap());
    let mut command = runner();
    command.args(["serve", "--loopback"]).envs(env.clone()).env("RUST_LOG", "debug");
    let home = tempfile::tempdir().unwrap();
    command.env("VOICE_FOLDER", fake_voice_folder(home.path()).unwrap());
    let mut running = Running(command.spawn().unwrap());
    // Read while it runs, or a full pipe would stop it.
    let (stdout, stderr) = (running.0.stdout.take().unwrap(), running.0.stderr.take().unwrap());
    let read = |mut from: Box<dyn std::io::Read + Send>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            from.read_to_string(&mut text).unwrap();
            text
        })
    };
    let (stdout, stderr) = (read(Box::new(stdout)), read(Box::new(stderr)));
    let played = scenario.play(folder.path());
    if played.is_err() {
        let _ = running.0.kill();
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = running.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "the runner does not exit");
        std::thread::sleep(Duration::from_millis(10));
    };
    let log = format!("{}{}", stdout.join().unwrap(), stderr.join().unwrap());
    assert_eq!(played, Ok(()), "{log}");
    assert!(status.success(), "{status}: {log}");
    assert!(log.contains("USER_STOPPED"), "{log}");
    for secret in ["FAKE", "a=candidate", "ice-pwd"] {
        assert!(!log.contains(secret), "{secret} is in the log: {log}");
    }

    let value = |name: &str| env.iter().find(|(n, _)| *n == name).unwrap().1.as_str();
    let kept = |what: &str| -> String {
        let session = value("SESSION_ID").rsplit('/').next().unwrap();
        let mut pieces: Vec<_> = std::fs::read_dir(folder.path().join(what).join(session)).unwrap().map(|f| f.unwrap().path()).collect();
        pieces.sort();
        pieces.iter().map(|p| std::fs::read_to_string(p).unwrap()).collect()
    };
    let films = folder.path().join("recordings").join(value("SESSION_ID").rsplit('/').next().unwrap());
    let film = std::fs::read(films.join(format!("{:08}-0001.mp4", value("RUN_NUMBER").parse::<u32>().unwrap()))).unwrap();
    if let Some(keep) = std::env::var_os("PORTOS_SCREENSHOTS") {
        std::fs::write(std::path::Path::new(&keep).join("droid.mp4"), &film).unwrap();
    }
    for part in [b"moov", b"avcC", b"Opus"] {
        assert!(film.windows(4).any(|w| w == part), "the film has pictures and sound");
    }
    let (logs, traces) = (kept("logs"), kept("traces"));
    assert!(logs.lines().last().unwrap().contains("USER_STOPPED"), "the last line of the log is there: {logs}");
    // The video encoder writes a few of its own on stderr.
    assert_eq!(logs.lines().count(), log.lines().filter(|l| l.starts_with('{')).count(), "as is every other");
    assert!(traces.contains(r#""kind":"move""#) && traces.contains(r#""kind":"recording""#), "{traces}");
    let ids = ["SESSION_ID", "RUN_ID", "ENDPOINT_ID"].map(value);
    for secret in ["FAKE", "a=candidate", "ice-pwd"].iter().chain(&ids) {
        assert!(!logs.contains(secret) && !traces.contains(secret), "{secret} is in the log or the trace: {logs}{traces}");
    }
}

#[test]
fn the_built_in_instructions_are_printed_without_an_environment() {
    let output = runner().arg("instructions").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let printed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    for (field, text) in [
        ("cameraInstructions", "You are a camera."),
        ("vacuumInstructions", "You drive a robot vacuum"),
        ("behaviorInstructions", "Do what they ask."),
        ("effort", "XHIGH"),
    ] {
        assert!(printed[field].as_str().unwrap().contains(text), "{printed}");
    }
}

#[test]
fn a_missing_variable_is_named_and_real_addresses_need_https() {
    let output = runner().arg("serve").output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("RUN_CONFIG is not set"), "{output:?}");

    let scenario = Scenario::start().unwrap();
    let output = runner().arg("serve").envs(scenario.env("unused")).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("PORTOS_API_URL must be an https address"), "{output:?}");
}
