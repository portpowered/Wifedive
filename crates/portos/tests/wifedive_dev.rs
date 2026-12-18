//! Try the source build setup without a tray, a daemon or a call.
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime};

use portos_config::Home;
use portos_runtime::{HomeLock, LocalApi, LockError, Runtime, RuntimeDeps, ipc};
use portos_testkit::{TestHome, skydive::FAKE_SECRETS, workspace_bin};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

const PORTOS: &str = env!("CARGO_BIN_EXE_portos");
const SKYDIVE_WORKER: &str = "portos-skydive-worker";

struct DevHome(Home);

impl DevHome {
    fn portos(&self, args: &[&str]) -> std::io::Result<Output> {
        Command::new(PORTOS).arg("--home").arg(self.0.root()).args(args).stdin(Stdio::null()).output()
    }

    fn stop(&self) -> Result<Option<i32>, String> {
        self.stop_and_wait(|| {})
    }

    fn stop_and_wait(&self, mut on_busy: impl FnMut()) -> Result<Option<i32>, String> {
        if !self.0.root().exists() {
            return Ok(None);
        }
        let stop = self.portos(&["stop"]).map(|output| output.status.code());
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match HomeLock::try_acquire(&self.0) {
                Ok(_) => break,
                Err(LockError::Busy(_)) if Instant::now() < deadline => {
                    on_busy();
                    std::thread::park_timeout(deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(20)));
                }
                Err(error) => return Err(format!("development home lock was not released: {error}")),
            }
        }
        match stop {
            Ok(code @ Some(0 | 4)) => Ok(code),
            Ok(code) => Err(format!("portos stop exited {code:?}")),
            Err(error) => Err(format!("could not run portos stop: {error}")),
        }
    }
}

impl Drop for DevHome {
    fn drop(&mut self) {
        let stopped = self.stop();
        if std::thread::panicking() {
            if let Err(error) = stopped {
                eprintln!("{error}");
            }
        } else {
            stopped.expect("development home cleanup failed");
        }
    }
}

fn run_script(sandbox: &TestHome, protected: &Home, target: Option<&Path>, home: &Path, reset: bool) -> Option<Output> {
    let mut ps = script_command(sandbox);
    ps.arg("-Home").arg(home).env("PORTOS_HOME", protected.root());
    if reset {
        ps.arg("-Reset");
    }
    if let Some(target) = target {
        ps.env("CARGO_TARGET_DIR", target);
    }
    powershell_output(&mut ps)
}

fn script_command(sandbox: &TestHome) -> Command {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/wifedive-dev.ps1");
    let mut ps = Command::new("powershell.exe");
    ps.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script)
        .arg("-NoLaunch")
        // Keep agent setup's version probe away from the developer's Codex.
        .env("PATH", sandbox.path())
        .env("CODEX_HOME", sandbox.path())
        .env("TEMP", sandbox.path())
        .env("TMP", sandbox.path())
        .stdin(Stdio::null());
    ps
}

fn powershell_output(ps: &mut Command) -> Option<Output> {
    match ps.output() {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            eprintln!("skipped: powershell.exe is unavailable");
            None
        }
        result => Some(result.unwrap()),
    }
}

#[test]
fn headless_cleanup_waits_for_the_home_lock_after_the_stop_reply() {
    let sandbox = TestHome::as_initialized();
    let executor = tokio::runtime::Runtime::new().unwrap();
    let dev = DevHome(Home::new(sandbox.path()));
    let mut lock = Some(HomeLock::try_acquire(&dev.0).unwrap());
    let stop = CancellationToken::new();
    let (runtime, server) = executor.block_on(async {
        // An empty runtime serves IPC only. It never reconciles or starts workers.
        let runtime = Runtime::open(dev.0.clone(), RuntimeDeps::production(&dev.0)).unwrap();
        let server = ipc::serve(&dev.0, LocalApi::new(runtime.clone(), stop.clone()), stop.clone()).unwrap();
        (runtime, server)
    });

    let stopped = dev.stop_and_wait(|| {
        if stop.is_cancelled() {
            // Release only after cleanup observes the lock still held after shutdown.
            drop(lock.take());
        }
    });
    stop.cancel();
    executor.block_on(async {
        server.await.unwrap();
        runtime.shutdown().await;
    });
    assert_eq!(stopped.unwrap(), Some(0));
    assert!(lock.is_none(), "cleanup returned while the daemon fixture still owned the home lock");
}

fn secret_free(text: &[u8]) {
    let text = String::from_utf8_lossy(text);
    for secret in FAKE_SECRETS {
        assert!(!text.contains(secret), "development setup leaked a fake credential or session identifier");
    }
}

fn parse_toml(path: &Path) -> toml::Value {
    let bytes = fs::read(path).unwrap();
    secret_free(&bytes);
    toml::from_str(std::str::from_utf8(&bytes).unwrap()).expect("generated TOML must parse")
}

fn check_setup(dev: &DevHome, portos: &Path) {
    let list = dev.portos(&["instances", "list", "--json"]).unwrap();
    assert!(list.status.success(), "instances list failed");
    secret_free(&list.stdout);
    secret_free(&list.stderr);
    let json: Value = serde_json::from_slice(&list.stdout).expect("instances list should produce JSON");
    let instances = json["instances"].as_array().unwrap();
    assert_eq!(instances.len(), 2);
    for id in ["agent", "wifedive"] {
        assert!(instances.iter().any(|instance| instance["id"] == id && instance["plugin"] == id));
    }

    let config = parse_toml(&dev.0.config_file());
    assert_eq!(config["plugins"]["allow_unsigned"].as_bool(), Some(true));
    let agent = parse_toml(&dev.0.instances_dir().join("agent.toml"));
    assert_eq!(agent["config"]["voice"].as_str(), Some("wifedive"));
    let portos_path = agent["config"]["portos_path"].as_str().unwrap();
    assert_eq!(fs::canonicalize(portos_path).unwrap(), fs::canonicalize(portos).unwrap());
    let wifedive = parse_toml(&dev.0.instances_dir().join("wifedive.toml"));
    assert!(wifedive.get("config").and_then(|config| config.get("display")).is_none(), "setup pre-granted the display");
    assert!(dev.0.plugin_dir("agent", "0.1.0").join("bin/portos-avatar.exe").is_file());
    assert!(dev.0.plugin_dir("wifedive", "0.1.0").join("bin/portos-skydive-worker.exe").is_file());
}

fn check_script_output(output: &Output, expected_error: Option<&str>) {
    secret_free(&output.stdout);
    secret_free(&output.stderr);
    let error = String::from_utf8_lossy(&output.stderr);
    if let Some(expected_error) = expected_error {
        assert!(!output.status.success());
        assert!(error.split_whitespace().collect::<Vec<_>>().join(" ").contains(expected_error), "{error}");
    } else {
        assert!(output.status.success(), "wifedive-dev.ps1 failed with {}\n{error}", output.status);
    }
}

fn build_fixture(sandbox: &TestHome) -> PathBuf {
    let target = sandbox.path().join("private target");
    let build = target.join("debug");
    fs::create_dir_all(&build).unwrap();
    for name in ["portos", "portos-agent-worker", "portos-avatar", SKYDIVE_WORKER] {
        fs::copy(workspace_bin(name), build.join(format!("{name}.exe"))).unwrap();
    }
    target
}

fn protected_home(sandbox: &TestHome) -> Home {
    let home = Home::new(sandbox.path().join("portos home"));
    home.init().unwrap();
    home
}

fn mark_workers(dev: &Home) -> [(PathBuf, SystemTime); 2] {
    [("agent", "portos-agent-worker"), ("wifedive", SKYDIVE_WORKER)].map(|(plugin, app)| {
        let worker = dev.plugin_dir(plugin, "0.1.0").join(format!("bin/{app}.exe"));
        let file = fs::OpenOptions::new().write(true).open(&worker).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)).unwrap();
        (worker, file.metadata().unwrap().modified().unwrap())
    })
}

#[test]
fn powershell_51_prepares_and_refreshes_an_ungranted_wifedive_dev_home() {
    let sandbox = TestHome::as_initialized();
    let protected = protected_home(&sandbox);
    let original_config = fs::read(protected.config_file()).unwrap();
    let dev = DevHome(Home::new(sandbox.path().join("portos home dev")));
    let target = build_fixture(&sandbox);
    let auth = sandbox.path().join("auth.json");
    fs::write(&auth, serde_json::to_vec(&FAKE_SECRETS).unwrap()).unwrap();
    let run = || run_script(&sandbox, &protected, Some(&target), dev.0.root(), false);
    let Some(initial) = run() else { return };
    let portos = target.join("debug/portos.exe");
    check_script_output(&initial, None);
    check_setup(&dev, &portos);

    let workers = mark_workers(&dev.0);
    check_script_output(&run().unwrap(), None);
    for (worker, marked) in &workers {
        assert_eq!(fs::metadata(worker).unwrap().modified().unwrap(), *marked, "reinstalled {}", worker.display());
    }
    let source = target.join(format!("debug/{SKYDIVE_WORKER}.exe"));
    fs::OpenOptions::new().append(true).open(&source).unwrap().write_all(b"private rebuilt worker").unwrap();
    check_script_output(&run().unwrap(), None);
    assert!(fs::read(&workers[1].0).unwrap() == fs::read(source).unwrap(), "rebuilt Wifedive worker was not installed");
    assert_eq!(fs::metadata(&workers[0].0).unwrap().modified().unwrap(), workers[0].1);
    check_setup(&dev, &portos);
    secret_free(&fs::read(dev.0.root().join(".wifedive-dev-home")).unwrap());
    assert!(fs::read(auth).unwrap() == serde_json::to_vec(&FAKE_SECRETS).unwrap(), "test auth file was altered");
    assert!(!dev.0.instance_data_dir("agent").join("codex/auth.json").exists());
    assert!(fs::read(protected.config_file()).unwrap() == original_config, "the other home's config changed");
    assert!(!fs::read_dir(dev.0.root()).unwrap().any(|entry| entry.unwrap().file_name().to_string_lossy().starts_with("wifedive-dev-")));
    assert_eq!(dev.stop().unwrap(), Some(4), "headless setup started a daemon");
}

#[test]
fn reset_refuses_an_unmarked_home() {
    let sandbox = TestHome::as_initialized();
    let unrelated = sandbox.path().join("unmarked home");
    fs::create_dir(&unrelated).unwrap();
    let sentinel = unrelated.join("keep.txt");
    fs::write(&sentinel, "keep").unwrap();
    let Some(output) = run_script(&sandbox, &protected_home(&sandbox), None, &unrelated, true) else { return };
    check_script_output(&output, Some("without its wifedive development home marker"));
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "keep");
}

#[test]
fn rejects_overlapping_homes_before_provisioning_or_reset() {
    let sandbox = TestHome::as_initialized();
    let protected = protected_home(&sandbox);
    let snapshot = fs::read(protected.config_file()).unwrap();
    let child = protected.root().join("..\\PORTOS HOME\\new dev home");
    let trailing = PathBuf::from(format!("{}\\\\", protected.root().display()));
    for candidate in [&child, protected.root(), &trailing, sandbox.path()] {
        for reset in [false, true] {
            let Some(output) = run_script(&sandbox, &protected, None, candidate, reset) else { return };
            check_script_output(&output, Some("overlaps the Port OS home"));
        }
    }
    assert!(!child.exists());
    assert!(!sandbox.path().join(".wifedive-dev-home").exists());
    assert!(!protected.root().join(".wifedive-dev-home").exists());
    assert!(fs::read(protected.config_file()).unwrap() == snapshot, "protected config changed");
}

fn create_junction(junction: &Path, target: &Path) -> Option<()> {
    let output = powershell_output(
        Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "New-Item -ItemType Junction -Path $env:TEST_JUNCTION -Target $env:TEST_TARGET -ErrorAction Stop | Out-Null",
            ])
            .env("TEST_JUNCTION", junction)
            .env("TEST_TARGET", target),
    )?;
    assert!(output.status.success(), "could not create a private junction for this test");
    Some(())
}

#[test]
fn rejects_a_home_nested_in_the_target_of_a_protected_junction() {
    let sandbox = TestHome::as_initialized();
    let protected = protected_home(&sandbox);
    let junction = Home::new(sandbox.path().join("protected junction"));
    let Some(()) = create_junction(junction.root(), protected.root()) else { return };
    let child = protected.root().join("new dev home");
    let output = run_script(&sandbox, &junction, None, &child, false);
    fs::remove_dir(junction.root()).unwrap();
    check_script_output(&output.unwrap(), Some("overlaps the Port OS home"));
    assert!(!child.exists());
}

#[test]
fn rejects_a_requested_home_reached_through_a_junction() {
    let sandbox = TestHome::as_initialized();
    let protected = protected_home(&sandbox);
    let target = sandbox.path().join("junction target");
    let junction = sandbox.path().join("requested junction");
    fs::create_dir(&target).unwrap();
    let Some(()) = create_junction(&junction, &target) else { return };
    let output = run_script(&sandbox, &protected, None, &junction.join("new dev home"), false);
    fs::remove_dir(junction).unwrap();
    check_script_output(&output.unwrap(), Some("development home cannot use a reparse point"));
    assert_eq!(fs::read_dir(target).unwrap().count(), 0);
}

#[test]
fn rejects_the_short_name_of_a_protected_home_when_available() {
    let sandbox = TestHome::as_initialized();
    let protected = protected_home(&sandbox);
    let Some(output) = powershell_output(Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command",
            "[Console]::OutputEncoding = [Text.Encoding]::UTF8; (New-Object -ComObject Scripting.FileSystemObject).GetFolder($env:TEST_TARGET).ShortPath"])
        .env("TEST_TARGET", protected.root())) else { return };
    assert!(output.status.success(), "could not query the private fixture's short name");
    let alias = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim().trim_start_matches('\u{feff}'));
    if alias.file_name().is_some_and(|name| name.eq_ignore_ascii_case(protected.root().file_name().unwrap())) {
        eprintln!("skipped: this volume did not create a distinct 8.3 name for the private fixture");
        return;
    }
    assert_eq!(fs::canonicalize(&alias).unwrap(), fs::canonicalize(protected.root()).unwrap());
    let original = fs::read(protected.config_file()).unwrap();
    let output = run_script(&sandbox, &protected, None, &alias, true).unwrap();
    check_script_output(&output, Some("overlaps the Port OS home"));
    assert!(!protected.root().join(".wifedive-dev-home").exists());
    assert!(fs::read(protected.config_file()).unwrap() == original, "protected config changed");
}

#[test]
fn rejects_the_default_portos_home_in_a_redirected_profile() {
    let sandbox = TestHome::as_initialized();
    let local_app_data = sandbox.path().join("private local app data");
    let protected = Home::new(local_app_data.join("PortOS"));
    protected.init().unwrap();
    let original = fs::read(protected.config_file()).unwrap();
    for explicit in [true, false] {
        let mut ps = script_command(&sandbox);
        ps.env("LOCALAPPDATA", &local_app_data).env("USERPROFILE", protected.root()).env_remove("PORTOS_HOME");
        if explicit {
            ps.arg("-Home").arg(protected.root());
        }
        let Some(output) = powershell_output(&mut ps) else { return };
        check_script_output(&output, Some("overlaps the Port OS home"));
    }
    assert!(!protected.root().join(".wifedive-dev-home").exists());
    assert!(!protected.root().join("wifedive-dev-home").exists());
    assert!(fs::read(protected.config_file()).unwrap() == original, "the default home's config changed");
}

#[test]
fn edits_quoted_trust_keys_and_preserves_other_droid_settings() {
    let sandbox = TestHome::as_initialized();
    let protected = protected_home(&sandbox);
    let dev = DevHome(Home::new(sandbox.path().join("wifedive dev home")));
    let run = || run_script(&sandbox, &protected, None, dev.0.root(), false);
    let Some(initial) = run() else { return };
    check_script_output(&initial, None);

    let agent_file = dev.0.instances_dir().join("agent.toml");
    let mut expected = parse_toml(&agent_file);
    expected["config"]["voice"] = "off".into();
    expected["config"].as_table_mut().unwrap().insert("live_instructions".into(), "first\n[instance]\nvoice = \"off\"\nlast".into());
    fs::write(&agent_file, toml::to_string(&expected).unwrap()).unwrap();
    expected["config"]["voice"] = "wifedive".into();

    let file = dev.0.config_file();
    let config = fs::read_to_string(&file).unwrap();
    for (table, key) in
        [(r#""plugins""#, r#""allow_unsigned""#), ("'plugins'", "'allow_unsigned'"), (r#""plu\u0067ins""#, r#""allow\u005funsigned""#)]
    {
        let quoted = config
            .replace("[plugins]", &format!("[ {table} ]"))
            .replace("allow_unsigned = true", &format!("{key} = false # keep this comment"))
            .replace('\n', "\r\n");
        fs::write(&file, &quoted).unwrap();
        check_script_output(&run().unwrap(), None);
        assert_eq!(fs::read_to_string(&file).unwrap(), quoted.replace("false # keep this comment", "true # keep this comment"));
    }
    assert!(parse_toml(&agent_file) == expected, "setting the voice changed other droid settings");
}

#[test]
fn trust_edit_validates_before_replacing_and_restores_on_invalid_home() {
    let sandbox = TestHome::as_initialized();
    let dev = DevHome(Home::new(sandbox.path()));
    let file = dev.0.config_file();
    let invalid_trust = format!(
        "schema_version = 1\r\n[plugins]\r\n\"allow\\u005funsigned\" = false\r\ntrusted_keys = [{}]\r\n",
        toml::Value::String(FAKE_SECRETS[0].into()),
    );
    fs::write(&file, &invalid_trust).unwrap();
    assert!(
        portos_config::load_config(&dev.0).is_ok_and(|config| !config.plugins.allow_unsigned),
        "the fixture must load with unsigned plugins disabled"
    );
    check_trust_failure(&dev, "DEV_TRUST_INVALID_CONFIG");
    assert!(fs::read(&file).unwrap() == invalid_trust.as_bytes(), "candidate validation changed the original config");

    for key in [r#""allow_unsigned""#, r#""allow\u005funsigned""#] {
        let untrusted = format!("schema_version = 1\r\n[plugins]\r\n{key} = false # keep this comment\r\n");
        fs::write(&file, &untrusted).unwrap();
        fs::write(dev.0.instances_dir().join("broken.toml"), format!("[{}\n", FAKE_SECRETS[1])).unwrap();
        check_trust_failure(&dev, "DEV_TRUST_INVALID_HOME");
        assert!(fs::read(&file).unwrap() == untrusted.as_bytes(), "the original config was not restored");
        assert_eq!(fs::read(file.with_extension("toml.dev-trust.lock")).unwrap().len(), 0);
        assert_eq!(fs::read_dir(dev.0.config_dir()).unwrap().count(), 4, "trust edit left a backup or a temporary file");
    }
}

fn check_trust_failure(dev: &DevHome, reason: &str) {
    let output = Command::new(PORTOS)
        .arg("--home")
        .arg(dev.0.root())
        .args(["config", "enable-dev-plugins"])
        .env("PORTOS_ERROR_FORMAT", "json")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    secret_free(&output.stdout);
    secret_free(&output.stderr);
    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8(output.stderr).unwrap();
    let json: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    assert_eq!(json["error"]["type"], "INVALID_CONFIG");
    assert_eq!(json["error"]["reason"], reason);
}
