//! Run-mode scenarios (test plan M01–M06): the real `portos` binary against
//! the real mock light worker process, in a temporary home.
//!
//! Needs `cargo build --workspace` first (for `portos-mock-light-worker`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::zombie_processes)]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use portos_testkit::{FAKE_AUTH_LINK, FakeGateway, FakeTokenService, TestHome, device_token, workspace_bin};
use serde_json::{Value, json};

const PORTOS: &str = env!("CARGO_BIN_EXE_portos");

fn home_with_lights() -> TestHome {
    let th = TestHome::new();
    th.install_mock_light(&workspace_bin("portos-mock-light-worker"));
    th.add_mock_instance("lights", "");
    th
}

fn portos(home: &Path) -> Command {
    let mut c = Command::new(PORTOS);
    c.arg("--home").arg(home).env_remove("PORTOS_HOME").env("PORTOS_LOG", "warn");
    c
}

fn run(home: &Path, args: &[&str]) -> Output {
    let out = portos(home).args(args).output().unwrap();
    eprintln!(
        "$ portos {}\n[{:?}]\n{}{}",
        args.join(" "),
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn wait_exit(child: &mut Child, within: Duration) -> Option<i32> {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    panic!("process did not exit within {within:?}");
}

/// Kills the child on drop so a failing test leaves nothing running.
struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_daemon(home: &Path) -> Guard {
    start_daemon_logging(home, "warn")
}

/// [`start_daemon`] writing log lines at `level` and above.
fn start_daemon_logging(home: &Path, level: &str) -> Guard {
    let child = portos(home)
        .env("PORTOS_LOG", level)
        .arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let o = portos(home).args(["--no-ephemeral", "--json", "status"]).output().unwrap();
        if o.status.success() {
            let v: Value = serde_json::from_slice(&o.stdout).unwrap();
            if v["starting"] == false && v["instances"]["ready"] == v["instances"]["configured"] {
                return Guard(child);
            }
        }
        assert!(Instant::now() < deadline, "daemon did not become ready: {}", stderr(&o));
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A JSON-RPC client over a child's stdio.
struct Stdio2 {
    child: Guard,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    next: i64,
}

impl Stdio2 {
    fn spawn(home: &Path, args: &[&str]) -> Self {
        let mut child = portos(home).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let stdin = child.stdin.take();
        let out = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self { child: Guard(child), stdin, lines, next: 0 }
    }

    fn send(&mut self, v: &Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let line = self.lines.recv_timeout(Duration::from_secs(20)).expect("response");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == id {
                return v;
            }
        }
    }
}

#[test]
fn m05_one_shot_without_daemon_uses_a_temporary_runtime() {
    let th = home_with_lights();
    let h = th.home.root();
    let o = run(h, &["devices", "list"]);
    assert!(o.status.success());
    assert!(stdout(&o).contains("Living room") && stdout(&o).contains("lights/kitchen"));
    assert!(stderr(&o).contains("portos daemon"), "hint printed");

    let o = run(h, &["devices", "control", "Kitchen", "power", "turn-off"]);
    assert!(o.status.success());
    assert_eq!(stdout(&o).trim(), "Kitchen: completed");

    // State is the plugin's, persisted in its data directory across runs.
    let o = run(h, &["devices", "show", "lights/kitchen"]);
    assert_eq!(stdout(&o).trim(), "power = off");

    let o = run(h, &["--no-ephemeral", "devices", "list"]);
    assert_eq!(o.status.code(), Some(4));
    assert!(stderr(&o).contains("no Port OS daemon is running"));
}

#[test]
fn one_shot_errors_have_documented_exit_codes() {
    let th = home_with_lights();
    th.add_mock_instance("more", "");
    let h = th.home.root();
    assert_eq!(run(h, &["devices", "control", "Garage", "power", "turn-off"]).status.code(), Some(7));
    let o = run(h, &["devices", "control", "Kitchen", "power", "turn-off"]);
    assert_eq!(o.status.code(), Some(7), "ambiguous name");
    assert!(stderr(&o).contains("more/kitchen") || stderr(&o).contains(":more:kitchen"));
    assert_eq!(run(h, &["devices", "control", "more/kitchen", "power", "turn-off", "--body", "{"]).status.code(), Some(2));
    // A body too large for a command line comes from a file.
    let body = h.join("body.json");
    std::fs::write(&body, "{}").unwrap();
    let file = body.to_str().unwrap();
    assert!(run(h, &["devices", "control", "more/kitchen", "power", "turn-off", "--body-file", file]).status.success());
    let missing = h.join("missing.json");
    let o = run(h, &["devices", "control", "more/kitchen", "power", "turn-off", "--body-file", missing.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(2));
    assert!(stderr(&o).contains("cannot read --body-file"), "{}", stderr(&o));
    std::fs::write(&body, "{").unwrap();
    assert_eq!(run(h, &["devices", "control", "more/kitchen", "power", "turn-off", "--body-file", file]).status.code(), Some(2));
    assert_eq!(
        run(h, &["devices", "control", "more/kitchen", "power", "turn-off", "--body", "{}", "--body-file", file]).status.code(),
        Some(2)
    );
    let o = run(h, &["--json", "devices", "control", "more/kitchen", "power", "turn-on"]);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["outcome"], "completed");
    assert_eq!(v["route"]["instanceId"], "more");
}

/// F29: a corrupt installation identity stops commands with exit 1 and
/// `portos doctor` names it; the file is never replaced by a new identity.
#[test]
fn f29_a_corrupt_identity_is_reported_and_kept() {
    let th = home_with_lights();
    let h = th.home.root();
    assert!(run(h, &["devices", "list"]).status.success());
    let o = run(h, &["doctor"]);
    assert!(o.status.success());
    assert!(stdout(&o).contains("installation identity present"), "{}", stdout(&o));

    let file = th.home.installation_file();
    std::fs::write(&file, "{\"installationId\": ").unwrap();
    let o = run(h, &["devices", "list"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("is corrupt"), "{}", stderr(&o));
    let o = run(h, &["doctor"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stdout(&o).contains("is corrupt"), "{}", stdout(&o));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{\"installationId\": ");
}

#[test]
fn config_commands() {
    let th = home_with_lights();
    let h = th.home.root();
    let o = run(h, &["config", "validate"]);
    assert!(o.status.success());
    assert!(stdout(&o).contains("valid (1 instance)"));
    let o = run(h, &["config", "plan"]);
    assert_eq!(stdout(&o).trim(), "start    lights");
    std::fs::write(
        th.home.instances_dir().join("bad.toml"),
        "schema_version = 1\n[instance]\nid = \"bad\"\nplugin = \"nope\"\nversion = \"1\"\n",
    )
    .unwrap();
    let o = run(h, &["--json", "config", "validate"]);
    assert_eq!(o.status.code(), Some(3));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["valid"], false);
    assert_eq!(run(h, &["devices", "list"]).status.code(), Some(3));
    assert_eq!(run(h, &["config", "apply"]).status.code(), Some(4));
}

/// Architecture plan §6: with a `layout.toml` in the home, the CLI and the
/// runtime it starts read the configuration from the directory it names
/// (the Debian package's `/etc/portos`), and a broken one stops every
/// command with exit 3 instead of running with no configuration.
#[test]
fn a_layout_file_moves_the_configuration_out_of_the_home() {
    let dir = tempfile::tempdir().unwrap();
    let (h, etc, cache) = (dir.path().join("state"), dir.path().join("etc"), dir.path().join("cache"));
    std::fs::create_dir(&h).unwrap();
    // A JSON string is a valid TOML basic string, backslashes included.
    let quote = |p: &Path| serde_json::to_string(&p.display().to_string()).unwrap();
    std::fs::write(h.join("layout.toml"), format!("config_dir = {}\ncache_dir = {}\n", quote(&etc), quote(&cache))).unwrap();
    let o = run(&h, &["--json", "init"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["config"], etc.join("portos.toml").display().to_string());
    assert!(etc.join("portos.toml").is_file() && cache.is_dir() && h.join("state").is_dir());
    assert!(!h.join("config").exists() && !h.join("cache").exists());

    // The mock plugin is unsigned, as in `TestHome`.
    let text = std::fs::read_to_string(etc.join("portos.toml")).unwrap();
    std::fs::write(etc.join("portos.toml"), text.replace("allow_unsigned = false", "allow_unsigned = true")).unwrap();
    let src = home_with_lights();
    let o = run(&h, &["plugin", "install", "--from", src.home.plugin_dir("mock-light", "0.1.0").to_str().unwrap()]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(h.join("plugins/mock-light").is_dir(), "plugins stay in the home");
    for entry in std::fs::read_dir(src.home.instances_dir()).unwrap() {
        let path = entry.unwrap().path();
        std::fs::copy(&path, etc.join("instances.d").join(path.file_name().unwrap())).unwrap();
    }
    let o = run(&h, &["--json", "devices", "list"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains(":lights:kitchen\""), "the instance in the moved configuration runs");

    std::fs::write(h.join("layout.toml"), "config_dir = \"relative\"\n").unwrap();
    for args in [&["status"][..], &["init"], &["devices", "list"]] {
        let o = run(&h, args);
        assert_eq!(o.status.code(), Some(3), "{args:?}");
        assert!(stderr(&o).contains("layout.toml") && stderr(&o).contains("must be an absolute path"), "{}", stderr(&o));
    }
    assert!(!h.join("config").exists(), "nothing falls back to the home");
}

#[test]
fn init_and_plugin_install() {
    let dir = tempfile::tempdir().unwrap();
    let h = dir.path().join("h");
    let o = run(&h, &["init"]);
    assert!(o.status.success() && stdout(&o).starts_with("Created"));
    assert!(stdout(&run(&h, &["init"])).contains("already initialized"));
    assert!(stdout(&run(&h, &["plugin", "list"])).contains("No plugins installed"));

    // Build a plugin release directory the way a packager would.
    let src = home_with_lights();
    let release = src.home.plugin_dir("mock-light", "0.1.0");
    let o = run(&h, &["plugin", "install", "--from", release.to_str().unwrap()]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&run(&h, &["plugin", "list"])).contains("mock-light"));
    assert_eq!(run(&h, &["plugin", "install", "--from", release.to_str().unwrap()]).status.code(), Some(1));
    assert!(run(&h, &["plugin", "install", "--force", "--from", release.to_str().unwrap()]).status.success());
}

/// M09: with no `--home` and no `PORTOS_HOME`, `portos` makes its home in
/// the user's own data directory, controls devices from it, and writes
/// nothing else in the user's directory. Unix only: there the per-user
/// directory follows `HOME` and `XDG_DATA_HOME`, so the test can point it
/// at a temporary directory. (Windows reads it from the shell, so a test
/// would write to the real profile; the read-only Windows test below and
/// the resolution order in `portos-config` cover it there.)
#[cfg(unix)]
#[test]
fn m09_the_default_home_is_per_user_and_works() {
    // In /tmp, not the temp directory: on macOS that is a long path under
    // /var/folders, and with `Library/Application Support/PortOS/state/
    // portos.sock` after it the socket path passes the 104-byte limit.
    let user = tempfile::tempdir_in("/tmp").unwrap();
    let expected =
        if cfg!(target_os = "macos") { user.path().join("Library/Application Support") } else { user.path().join(".local/share") }
            .join(portos_config::DEFAULT_DIR_NAME);
    let default_home = |args: &[&str]| {
        let out = Command::new(PORTOS)
            .args(args)
            .env_remove("PORTOS_HOME")
            .env("HOME", user.path())
            .env("XDG_DATA_HOME", user.path().join(".local/share"))
            .env("PORTOS_LOG", "warn")
            .output()
            .unwrap();
        assert!(out.status.success(), "portos {}\n{}{}", args.join(" "), stdout(&out), stderr(&out));
        out
    };

    default_home(&["init"]);
    let home = portos_config::Home::new(&expected);
    assert!(home.config_file().is_file(), "no home at {}", expected.display());
    let text = std::fs::read_to_string(home.config_file()).unwrap();
    std::fs::write(home.config_file(), text.replace("allow_unsigned = false", "allow_unsigned = true")).unwrap();
    let src = home_with_lights();
    let release = src.home.plugin_dir("mock-light", "0.1.0");
    default_home(&["plugin", "install", "--from", release.to_str().unwrap()]);
    std::fs::copy(src.home.instances_dir().join("lights.toml"), home.instances_dir().join("lights.toml")).unwrap();
    assert_eq!(stdout(&default_home(&["devices", "control", "Kitchen", "power", "turn-off"])).trim(), "Kitchen: completed");

    let mut stray = Vec::new();
    let mut walk = vec![user.path().to_path_buf()];
    while let Some(dir) = walk.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.starts_with(&expected) {
                continue;
            }
            if path.is_dir() {
                walk.push(path);
            } else {
                stray.push(path);
            }
        }
    }
    assert!(stray.is_empty(), "written outside the home: {stray:?}");
}

/// M09 on Windows, read-only: with no `--home` and no `PORTOS_HOME`, the
/// binary's home is `%LOCALAPPDATA%\PortOS`. `--no-ephemeral status` only
/// dials the daemon, so the real profile is not written to. (The full
/// init-and-control flow is the Unix test above.)
#[cfg(windows)]
#[test]
fn m09_the_default_home_on_windows_is_in_local_app_data() {
    let local = std::env::var_os("LOCALAPPDATA").expect("Windows sets LOCALAPPDATA");
    let expected = std::path::PathBuf::from(local).join(portos_config::DEFAULT_DIR_NAME);
    let existed = expected.exists();
    let out = Command::new(PORTOS)
        .args(["--no-ephemeral", "--json", "status"])
        .env_remove("PORTOS_HOME")
        .env("PORTOS_LOG", "warn")
        .output()
        .unwrap();
    // A daemon for the real home answers with its home; otherwise the
    // error names the home it looked for.
    let reported = if out.status.success() {
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["home"].as_str().unwrap().to_owned()
    } else {
        let err = stderr(&out);
        err.split("no Port OS daemon is running for ").nth(1).and_then(|s| s.split(';').next()).expect(&err).to_owned()
    };
    assert_eq!(reported.to_lowercase(), expected.display().to_string().to_lowercase());
    assert_eq!(expected.exists(), existed, "status must not create the home");
}

#[test]
fn signed_plugins_load_only_from_trusted_keys() {
    let dir = tempfile::tempdir().unwrap();
    let h = dir.path().join("h");
    assert!(run(&h, &["init"]).status.success());
    let key_file = dir.path().join("signing.key");
    let key_arg = key_file.to_str().unwrap();

    let o = run(&h, &["--json", "plugin", "keygen", "--out", key_arg]);
    assert!(o.status.success());
    let public = serde_json::from_slice::<Value>(&o.stdout).unwrap()["publicKey"].as_str().unwrap().to_owned();
    assert!(public.starts_with("ed25519:"));
    assert_eq!(run(&h, &["plugin", "keygen", "--out", key_arg]).status.code(), Some(1), "keygen must not overwrite a key");

    let src = home_with_lights();
    let release = src.home.plugin_dir("mock-light", "0.1.0");
    let o = run(&h, &["plugin", "sign", "--key", key_arg, release.to_str().unwrap()]);
    assert!(o.status.success() && stdout(&o).contains(&public), "{}", stderr(&o));
    assert!(run(&h, &["plugin", "install", "--from", release.to_str().unwrap()]).status.success());
    let config = h.join("config");
    std::fs::write(
        config.join("instances.d/lights.toml"),
        "schema_version = 1
[instance]
id = \"lights\"
plugin = \"mock-light\"
version = \"0.1.0\"
",
    )
    .unwrap();

    // Signed by a key the home does not trust yet.
    let o = run(&h, &["config", "validate"]);
    assert_eq!(o.status.code(), Some(3));
    assert!(stderr(&o).contains("is signed by") || stdout(&o).contains("is signed by"));

    let toml = std::fs::read_to_string(config.join("portos.toml")).unwrap();
    std::fs::write(config.join("portos.toml"), toml.replace("trusted_keys = []", &format!("trusted_keys = [{public:?}]"))).unwrap();
    assert!(run(&h, &["config", "validate"]).status.success());
    let list: Value = serde_json::from_slice(&run(&h, &["--json", "plugin", "list"]).stdout).unwrap();
    assert_eq!(list["plugins"][0]["signature"], "trusted");

    // Changing an installed file breaks the signature.
    let installed = h.join("plugins/mock-light/0.1.0");
    std::fs::write(installed.join("extra.txt"), "x").unwrap();
    let o = run(&h, &["config", "validate"]);
    assert_eq!(o.status.code(), Some(3));
    assert!(format!("{}{}", stdout(&o), stderr(&o)).contains("does not match the package contents"));
}

#[test]
fn m01_m04_m06_daemon_serves_one_shots_and_owns_the_home() {
    let th = home_with_lights();
    let h = th.home.root();
    let mut daemon = start_daemon(h);

    // M04: one-shots use the daemon: no hint, works with --no-ephemeral.
    let o = run(h, &["--no-ephemeral", "devices", "control", "Living room", "power", "turn-off"]);
    assert!(o.status.success());
    assert!(!stderr(&o).contains("hint"));
    let o = run(h, &["--json", "status"]);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["daemon"], true);
    assert_eq!(v["routes"], 2);

    // M06: a second daemon for the same home is refused.
    let o = run(h, &["daemon"]);
    assert_eq!(o.status.code(), Some(5));

    // Config changes are picked up without a restart.
    th.add_mock_instance("more", "[config]\nlights = [{id = \"porch\", name = \"Porch\"}]\n");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !stdout(&run(h, &["--no-ephemeral", "devices", "list"])).contains("Porch") {
        assert!(Instant::now() < deadline, "config change not applied");
        std::thread::sleep(Duration::from_millis(200));
    }

    // M01: graceful stop, lock released.
    assert!(run(h, &["stop"]).status.success());
    assert_eq!(wait_exit(&mut daemon.0, Duration::from_secs(20)), Some(0));
    let o = run(h, &["devices", "show", "lights/living-room"]);
    assert!(o.status.success(), "home usable after the daemon stopped");
    assert_eq!(stdout(&o).trim(), "power = off");
}

/// F04: a daemon that starts after a bad edit runs the last configuration
/// it accepted, says so, and goes back to the files once they are fixed.
#[test]
fn f04_a_daemon_started_with_a_bad_edit_runs_the_last_known_good_configuration() {
    let th = home_with_lights();
    let h = th.home.root();
    let mut daemon = start_daemon(h);
    assert!(run(h, &["stop"]).status.success());
    assert_eq!(wait_exit(&mut daemon.0, Duration::from_secs(20)), Some(0));

    th.add_mock_instance("lights", "[config]\nno_such_setting = 1\n");
    let _daemon = start_daemon(h);
    let o = run(h, &["status"]);
    assert!(stdout(&o).contains("running the last known good one"), "{}", stdout(&o));
    let o = run(h, &["--no-ephemeral", "devices", "control", "Living room", "power", "turn-off"]);
    assert!(o.status.success(), "{}", stderr(&o));

    th.add_mock_instance("lights", "");
    assert!(run(h, &["config", "apply"]).status.success());
    let v: Value = serde_json::from_slice(&run(h, &["--json", "status"]).stdout).unwrap();
    assert_eq!(v["lastKnownGood"], false, "{v}");
}

/// `portos instances disable|enable|restart`: a running daemon applies the
/// change at once; without one the file changes and nothing restarts.
#[test]
fn instances_are_disabled_enabled_and_restarted_from_the_cli() {
    let th = home_with_lights();
    let h = th.home.root();
    let o = run(h, &["instances", "disable", "lights"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("takes effect when a daemon or app-server starts"), "{}", stdout(&o));
    let o = run(h, &["instances", "restart", "lights"]);
    assert_eq!(o.status.code(), Some(4), "restart needs a daemon");
    assert!(run(h, &["instances", "enable", "lights"]).status.success());

    let _daemon = start_daemon(h);
    let status = |h: &Path| -> Value {
        let v: Value = serde_json::from_slice(&run(h, &["--json", "instances", "list"]).stdout).unwrap();
        v["instances"][0].clone()
    };
    let before = status(h)["generationId"].clone();
    let o = run(h, &["instances", "restart", "lights"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(stdout(&o).trim(), "Restarted lights.");
    let after = status(h);
    assert_eq!(after["status"], "ready", "{after}");
    assert_ne!(after["generationId"], before, "{after}");

    let o = run(h, &["instances", "disable", "lights"]);
    assert_eq!(stdout(&o).trim(), "lights is now disabled.");
    assert_ne!(status(h)["status"], "ready");
    let o = run(h, &["instances", "restart", "lights"]);
    assert_eq!(o.status.code(), Some(7), "CONFLICT: disabled");
    assert!(stderr(&o).contains("portos instances enable lights"), "{}", stderr(&o));
    let o = run(h, &["instances", "enable", "lights"]);
    assert_eq!(stdout(&o).trim(), "lights is now enabled.");
    assert_eq!(status(h)["status"], "ready");
    assert_eq!(run(h, &["instances", "restart", "garage"]).status.code(), Some(7));
}

/// `portos instances create|update|delete`: checked before anything is
/// written, then applied by a running daemon.
#[test]
fn instances_are_created_updated_and_deleted_from_the_cli() {
    let th = home_with_lights();
    let h = th.home.root();
    let file = th.home.instances_dir().join("porch.toml");
    let create = ["instances", "create", "porch", "--plugin", "mock-light", "--version", "0.1.0"];
    let o = run(h, &[&create[..], &["--config", r#"{"colour": 1}"#]].concat());
    assert_eq!(o.status.code(), Some(3), "invalid against the schema: {}", stderr(&o));
    assert!(stderr(&o).contains("colour"), "{}", stderr(&o));
    assert!(!file.exists());
    assert_eq!(run(h, &[&create[..], &["--config", "[1]"]].concat()).status.code(), Some(2));
    let o = run(h, &create);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("takes effect when a daemon or app-server starts"), "{}", stdout(&o));
    assert_eq!(run(h, &create).status.code(), Some(7), "exists");

    let _daemon = start_daemon(h);
    let listed = |h: &Path| -> Value { serde_json::from_slice(&run(h, &["--json", "instances", "list"]).stdout).unwrap() };
    let ready = |v: &Value, id: &str| v["instances"].as_array().unwrap().iter().any(|i| i["id"] == id && i["status"] == "ready");
    // The daemon is ready once it answers; the instance starts meanwhile.
    wait_for(Duration::from_secs(20), "porch to be ready", || ready(&listed(h), "porch").then_some(()));
    let o = run(h, &["--json", "instances", "update", "porch", "--config", r#"{"dispatch_delay_ms": 1}"#]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((&v["changed"], &v["applied"]), (&json!(true), &json!(true)), "{v}");
    assert!(std::fs::read_to_string(&file).unwrap().contains("dispatch_delay_ms = 1"));
    let o = run(h, &["instances", "update", "porch", "--config", r#"{"dispatch_delay_ms": 1}"#]);
    assert_eq!(stdout(&o).trim(), "porch already has that configuration.");
    let o = run(h, &["instances", "delete", "porch"]);
    assert!(stdout(&o).contains("applied"), "{}", stdout(&o));
    assert!(!file.exists());
    let v = listed(h);
    assert!(!v["instances"].as_array().unwrap().iter().any(|i| i["id"] == "porch"), "{v}");
    assert!(ready(&v, "lights"), "{v}");
    assert_eq!(run(h, &["instances", "delete", "porch"]).status.code(), Some(7));
}

/// `portos devices commands` shows what the daemon did lately.
#[test]
fn recent_commands_are_listed_by_the_daemon() {
    let th = home_with_lights();
    let h = th.home.root();
    assert_eq!(run(h, &["devices", "commands"]).status.code(), Some(4), "needs a daemon");
    let _daemon = start_daemon(h);
    let o = run(h, &["--json", "devices", "control", "Kitchen", "power", "turn-off"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let id = v["dispatchId"].as_str().unwrap().to_owned();
    let o = run(h, &["--json", "devices", "commands"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["messages"][0]["dispatchId"], id.as_str(), "{v}");
    assert_eq!(v["messages"][0]["state"], "completed", "{v}");
    let o = run(h, &["devices", "commands", &id]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("Kitchen  power/turn-off completed"), "{}", stdout(&o));
    assert_eq!(run(h, &["devices", "commands", "dispatch-nope"]).status.code(), Some(7));
}

/// `portos events`: needs a daemon; prints instance changes as JSON lines.
#[test]
fn events_are_printed_as_they_happen() {
    let th = home_with_lights();
    let h = th.home.root();
    assert_eq!(run(h, &["events", "--count", "1"]).status.code(), Some(4), "needs a daemon");
    let _daemon = start_daemon(h);
    let mut events = Command::new(workspace_bin("portos"))
        .args(["--home", &h.display().to_string(), "--json", "events", "--type", "instance", "--count", "1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Subscribed once it says so on stderr.
    let mut err = BufReader::new(events.stderr.take().unwrap());
    let mut line = String::new();
    err.read_line(&mut line).unwrap();
    assert!(line.contains("Waiting for events"), "{line}");
    assert!(run(h, &["instances", "disable", "lights"]).status.success());
    assert_eq!(wait_exit(&mut events, Duration::from_secs(20)), Some(0), "portos events did not stop after one event");
    let mut out = String::new();
    std::io::Read::read_to_string(&mut events.stdout.take().unwrap(), &mut out).unwrap();
    let event: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!((&event["type"], &event["instance"]), (&json!("instance"), &json!("lights")), "{event}");
    assert!(event["seq"].as_u64().is_some(), "{event}");
}

/// `portos logs`: needs a daemon; prints the lines it writes from now on.
#[test]
fn daemon_log_lines_are_printed_as_they_are_written() {
    let th = home_with_lights();
    let h = th.home.root();
    assert_eq!(run(h, &["logs", "--count", "1"]).status.code(), Some(4), "needs a daemon");
    let _daemon = start_daemon_logging(h, "info");
    let mut logs = Command::new(workspace_bin("portos"))
        .args(["--home", &h.display().to_string(), "--json", "logs", "--count", "1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = BufReader::new(logs.stderr.take().unwrap());
    let mut line = String::new();
    err.read_line(&mut line).unwrap();
    assert!(line.contains("Waiting for log lines"), "{line}");
    // Restarting logs at info level ("instance ready").
    assert!(run(h, &["instances", "restart", "lights"]).status.success());
    assert_eq!(wait_exit(&mut logs, Duration::from_secs(20)), Some(0), "portos logs did not stop after one line");
    let mut out = String::new();
    std::io::Read::read_to_string(&mut logs.stdout.take().unwrap(), &mut out).unwrap();
    let line: Value = serde_json::from_str(out.trim()).unwrap();
    let text = line["text"].as_str().unwrap();
    assert!(!text.is_empty() && !text.contains('\u{1b}'), "{line}");
    assert!(line["seq"].as_u64().is_some(), "{line}");
}

/// `portos plugin remove`: refused while an instance file names the
/// release, then removes it; exit codes follow the failure.
#[test]
fn a_plugin_release_is_removed_only_when_no_instance_uses_it() {
    let th = home_with_lights();
    let h = th.home.root();
    let o = run(h, &["plugin", "remove", "mock-light", "0.1.0"]);
    assert_eq!(o.status.code(), Some(7), "in use");
    assert!(stderr(&o).contains("used by lights"), "{}", stderr(&o));
    assert!(th.home.plugin_dir("mock-light", "0.1.0").join("plugin.toml").is_file());
    assert_eq!(run(h, &["plugin", "remove", "mock-light", ".."]).status.code(), Some(2));
    assert_eq!(run(h, &["plugin", "remove", "mock-light", "9.9.9"]).status.code(), Some(7));

    std::fs::remove_file(th.home.instances_dir().join("lights.toml")).unwrap();
    let o = run(h, &["--json", "plugin", "remove", "mock-light", "0.1.0"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["removed"], true, "{v}");
    assert!(!th.home.plugin_dir("mock-light", "0.1.0").exists());
    let listed: Value = serde_json::from_slice(&run(h, &["--json", "plugin", "list"]).stdout).unwrap();
    assert_eq!(listed, json!({"plugins": []}), "{listed}");
}

/// A connection to `app-server --listen`: its reader and its writer.
type Listener = (BufReader<Box<dyn std::io::Read>>, Box<dyn Write>);

/// A client of `app-server --listen` on a socket or pipe, std only.
fn dial_listener(name: &str) -> Option<Listener> {
    #[cfg(windows)]
    {
        let file = std::fs::OpenOptions::new().read(true).write(true).open(name).ok()?;
        let reader: Box<dyn std::io::Read> = Box::new(file.try_clone().ok()?);
        Some((BufReader::new(reader), Box::new(file)))
    }
    #[cfg(unix)]
    {
        let stream = std::os::unix::net::UnixStream::connect(name).ok()?;
        let reader: Box<dyn std::io::Read> = Box::new(stream.try_clone().ok()?);
        Some((BufReader::new(reader), Box::new(stream)))
    }
}

fn call_listener(conn: &mut Listener, id: i64, method: &str) -> Value {
    writeln!(conn.1, "{}", json!({"jsonrpc": "2.0", "id": id, "method": method})).unwrap();
    conn.1.flush().unwrap();
    let mut line = String::new();
    conn.0.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

/// M02: `app-server --listen` serves the local API on a socket or pipe the
/// parent names, and exits on `shutdown` or when its stdin closes.
#[test]
fn m02_app_server_listens_on_a_socket_or_pipe() {
    let th = home_with_lights();
    let h = th.home.root();
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let unique = format!("portos-test-{}-{nanos}", std::process::id());
    let (listen, name) = if cfg!(windows) {
        (format!("pipe://{unique}"), format!(r"\\.\pipe\{unique}"))
    } else {
        let path = th.home.root().join("api.sock").display().to_string();
        (format!("unix://{path}"), path)
    };
    let spawn = || {
        Guard(
            portos(h)
                .args(["app-server", "--listen", &listen])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let connect = || wait_for(Duration::from_secs(20), "the listener", || dial_listener(&name));

    let mut server = spawn();
    let mut conn = connect();
    let routes = wait_for(Duration::from_secs(20), "the routes", || {
        let v = call_listener(&mut conn, 1, "routes/list");
        (v["result"]["routes"].as_array().map_or(0, Vec::len) == 2).then_some(v)
    });
    assert_eq!(routes["result"]["routes"].as_array().unwrap().len(), 2);
    assert!(call_listener(&mut conn, 2, "shutdown").get("result").is_some());
    assert_eq!(wait_exit(&mut server.0, Duration::from_secs(20)), Some(0));

    // Closing its stdin stops it too: it never outlives its parent.
    let mut server = spawn();
    drop(connect());
    drop(server.0.stdin.take());
    assert_eq!(wait_exit(&mut server.0, Duration::from_secs(20)), Some(0));

    let wrong = if cfg!(windows) { "unix:///tmp/portos.sock" } else { "pipe://portos" };
    for listen in [wrong, "tcp://127.0.0.1:1"] {
        assert_eq!(run(h, &["app-server", "--listen", listen]).status.code(), Some(2), "{listen}");
    }
}

#[test]
fn m06_concurrent_daemons_have_one_owner() {
    let th = home_with_lights();
    let h = th.home.root();
    let mut kids: Vec<Guard> = (0..3)
        .map(|_| Guard(portos(h).arg("daemon").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()))
        .collect();
    // Wait until one daemon answers and the other two have given up.
    let deadline = Instant::now() + Duration::from_secs(20);
    let (mut refused, mut running) = (vec![], vec![]);
    loop {
        refused.clear();
        running.clear();
        for (i, k) in kids.iter_mut().enumerate() {
            match k.0.try_wait().unwrap() {
                Some(s) => refused.push(s.code()),
                None => running.push(i),
            }
        }
        let answering = portos(h).args(["--no-ephemeral", "status"]).output().unwrap().status.success();
        if answering && refused.len() == 2 {
            break;
        }
        assert!(Instant::now() < deadline, "expected one owner and two refusals; exited with {refused:?}, answering: {answering}");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(refused, [Some(5), Some(5)]);
    assert!(run(h, &["stop"]).status.success());
    assert_eq!(wait_exit(&mut kids[running[0]].0, Duration::from_secs(20)), Some(0));
}

#[test]
fn m02_m03_app_server_speaks_the_local_api_on_stdio() {
    let th = home_with_lights();
    let h = th.home.root();
    let mut s = Stdio2::spawn(h, &["app-server", "--listen", "stdio://"]);
    let init = s.call("initialize", json!({"clientInfo": {"name": "test"}}));
    assert_eq!(init["result"]["protocolVersion"], 1);
    let routes = s.call("endpoints/list", Value::Null);
    assert_eq!(routes["result"]["routes"].as_array().unwrap().len(), 2);
    let d = s.call("message/dispatch", json!({"target": "Kitchen", "message": "power/turn-off"}));
    assert_eq!(d["result"]["outcome"], "completed");
    let e = s.call("message/dispatch", json!({"target": "Kitchen", "message": "power/turn-off", "origin": "cloud"}));
    assert_eq!(e["error"]["code"], -32602);
    // No IPC listener: the home looks daemon-less but owned.
    assert_eq!(run(h, &["--no-ephemeral", "status"]).status.code(), Some(4));
    assert!(s.call("shutdown", Value::Null)["result"].is_object());
    assert_eq!(wait_exit(&mut s.child.0, Duration::from_secs(20)), Some(0));

    // M03: closing stdin also ends it, and the home is reusable.
    let mut s = Stdio2::spawn(h, &["app-server"]);
    s.call("initialize", json!({}));
    drop(s.stdin.take());
    assert_eq!(wait_exit(&mut s.child.0, Duration::from_secs(20)), Some(0));
    assert!(run(h, &["devices", "list"]).status.success());

    // A host that writes its requests and closes stdin at once still gets
    // every answer before the app-server exits.
    let mut s = Stdio2::spawn(h, &["app-server"]);
    s.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}));
    s.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "message/dispatch", "params": {"target": "Kitchen", "message": "power/turn-on"}}));
    drop(s.stdin.take());
    assert_eq!(wait_exit(&mut s.child.0, Duration::from_secs(20)), Some(0));
    let answers: Vec<Value> = s.lines.iter().map(|l| serde_json::from_str(&l).unwrap()).collect();
    let dispatch = answers.iter().find(|v| v["id"] == 2).expect("the dispatch is answered");
    assert_eq!(dispatch["result"]["outcome"], "completed");
    assert!(answers.iter().any(|v| v["id"] == 1), "initialize is answered");
}

#[test]
fn mcp_controls_devices_for_an_mcp_client() {
    let th = home_with_lights();
    let h = th.home.root();
    let mut s = Stdio2::spawn(h, &["mcp"]);
    let init =
        s.call("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}));
    assert_eq!(init["result"]["serverInfo"]["name"], "portos");
    s.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let tools = s.call("tools/list", json!({}));
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 3);
    let q = s.call("tools/call", json!({"name": "endpoint_query", "arguments": {"query": "living"}}));
    let routes = &q["result"]["structuredContent"]["routes"];
    assert_eq!(routes.as_array().unwrap().len(), 1);
    let id = routes[0]["localRouteId"].as_str().unwrap().to_owned();
    let c = s.call("tools/call", json!({"name": "control", "arguments": {"target": id, "message": "power/turn-off"}}));
    assert_eq!(c["result"]["isError"], false);
    assert_eq!(c["result"]["structuredContent"]["outcome"], "completed");
    let show = s.call("tools/call", json!({"name": "endpoint_show", "arguments": {"target": "Living room"}}));
    assert_eq!(show["result"]["structuredContent"]["attributes"]["power"], "off");
    drop(s.stdin.take());
    assert_eq!(wait_exit(&mut s.child.0, Duration::from_secs(20)), Some(0));
}

#[test]
fn log_level_in_portos_toml_sets_the_default_filter() {
    let th = TestHome::new();
    let mcp_stderr = || {
        // stdin closes at once, so `portos mcp` starts, logs and exits.
        let out = portos(th.home.root()).env_remove("PORTOS_LOG").arg("mcp").stdin(Stdio::null()).output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        stderr(&out)
    };
    assert!(mcp_stderr().contains("serving on stdio"), "info is the default");
    let cfg = th.home.config_file();
    let text = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(&cfg, text.replace("log_level = \"info\"", "log_level = \"error\"")).unwrap();
    assert!(!mcp_stderr().contains("serving on stdio"), "log_level = error hides info lines");
}

/// I12 (the local half), F15: `cloud status` reads the stored link and
/// `cloud unlink` removes it, without a daemon and without the network. No
/// token is ever printed. Revoking at the server waits for the transport.
#[test]
fn cloud_status_and_unlink_use_the_stored_link() {
    let th = TestHome::new();
    let service = FakeTokenService::start();
    service.configure(&th);
    let h = th.home.root();
    let status = |args: &[&str]| -> Value { serde_json::from_slice(&run(h, args).stdout).unwrap() };
    assert_eq!(status(&["--json", "cloud", "status"])["linked"], false);

    let dir = th.home.private_dir().join("cloud");
    std::fs::create_dir_all(&dir).unwrap();
    let grant = dir.join("grant.json");
    let seed = format!("{}=", "A".repeat(43));
    let stored = json!({"accessToken": "secret-at", "refreshToken": "secret-rt", "expiresAt": 4_102_444_800u64, "scope": "endpoint:read", "dpopSeed": seed});
    std::fs::write(&grant, stored.to_string()).unwrap();
    let o = run(h, &["--json", "cloud", "status"]);
    assert!(o.status.success());
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((v["linked"].clone(), v["scope"].clone()), (json!(true), json!("endpoint:read")));
    assert_eq!(status(&["--json", "status"])["cloud"]["linked"], true);
    for o in [run(h, &["cloud", "status"]), run(h, &["status"])] {
        assert!(!stdout(&o).contains("secret") && !stderr(&o).contains("secret"));
    }

    // The refresh token is revoked at the server (RFC 7009), without DPoP.
    let o = run(h, &["--json", "cloud", "unlink"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v, json!({"linked": false, "wasLinked": true, "revokedAtServer": true}));
    let revoke = service.requests().into_iter().find(|r| r.path == "/auth/revoke").expect("a revocation request");
    assert_eq!(revoke.form.get("token").map(String::as_str), Some("secret-rt"));
    assert_eq!(revoke.form.get("client_id").map(String::as_str), Some("port1/systems/zero/oauth-clients/desktop"));
    assert!(!revoke.dpop);
    assert!(!grant.exists());
    assert_eq!(status(&["--json", "cloud", "status"])["linked"], false);
    assert_eq!(status(&["--json", "cloud", "unlink"])["wasLinked"], false);

    // A server that cannot revoke does not keep the grant here, and is not
    // reported as having revoked it.
    std::fs::write(&grant, stored.to_string()).unwrap();
    service.set_revoke_status(503);
    assert_eq!(status(&["--json", "cloud", "unlink"]), json!({"linked": false, "wasLinked": true, "revokedAtServer": false}));
    assert!(!grant.exists());
}

/// M13: `portos cloud link --device` runs the device-code flow in the
/// terminal: the code on stderr, the link state on stdout, never a token on
/// either.
#[test]
fn m13_cloud_link_runs_the_device_code_flow() {
    let th = TestHome::new();
    let service = FakeTokenService::start();
    service.configure(&th);
    let h = th.home.root();

    let o = run(h, &["--json", "cloud", "link", "--device"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["linked"], true);
    assert!(stderr(&o).contains("TEST-CODE") && stderr(&o).contains(&format!("{}/device", service.url())));
    assert!(stderr(&o).contains("[device_client] enabled = true"), "the device client is off in a new home");
    assert!(!stderr(&o).contains("Opened"), "no browser when stderr is not a terminal");
    for text in [stdout(&o), stderr(&o)] {
        assert!(!text.contains("at-test") && !text.contains("rt-test") && !text.contains("dc-test"));
    }
    let paths: Vec<_> = service.requests().into_iter().map(|r| (r.path, r.dpop)).collect();
    assert_eq!(paths, [("/auth/device-authorization".to_owned(), true), ("/auth/token".to_owned(), true)]);
    assert!(th.home.private_dir().join("cloud").join("grant.json").exists());
    assert_eq!(serde_json::from_slice::<Value>(&run(h, &["--json", "cloud", "status"]).stdout).unwrap()["linked"], true);

    let o = run(h, &["cloud", "link", "--device", "--no-browser"]);
    assert_eq!(o.status.code(), Some(7), "already linked: {}", stderr(&o));
    assert!(stderr(&o).contains("cloud unlink"));
    assert_eq!(service.requests().len(), 2, "a second link makes no request");
}

/// `portos cloud link --browser` running, with its stderr read line by line.
struct SignIn {
    child: Guard,
    stderr: mpsc::Receiver<String>,
    seen: Vec<String>,
}

impl SignIn {
    fn start(home: &Path, args: &[&str]) -> Self {
        let mut child = portos(home)
            .args(["--json", "cloud", "link", "--browser"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (tx, stderr) = mpsc::channel();
        let pipe = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        Self { child: Guard(child), stderr, seen: Vec::new() }
    }

    /// The authorize URL it prints.
    fn authorize_url(&mut self) -> String {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self.stderr.recv_timeout(left).unwrap_or_else(|_| panic!("no sign-in address; stderr: {:?}", self.seen));
            self.seen.push(line.clone());
            if let Some(url) = line.strip_prefix("To sign in to Port OS, open ") {
                return url.to_owned();
            }
        }
    }

    /// Its exit code, stdout and the rest of stderr.
    fn finish(mut self) -> (Option<i32>, String, String) {
        let code = wait_exit(&mut self.child.0, Duration::from_secs(30));
        let mut out = String::new();
        std::io::Read::read_to_string(&mut self.child.0.stdout.take().unwrap(), &mut out).unwrap();
        self.seen.extend(self.stderr.try_iter());
        (
            code,
            out,
            self.seen.join(
                "
",
            ),
        )
    }
}

/// `portos cloud link` signs in through the browser: it listens once on
/// `127.0.0.1`, prints the authorize URL (and opens it, given an https://
/// address and a desktop), and once the browser comes back with a code the
/// runtime redeems it and the tab says so. Here a temporary runtime holds
/// the key, as no daemon runs; the fake token service approves at once.
#[test]
fn cloud_link_browser_signs_in_against_the_fake() {
    let th = TestHome::new();
    let service = FakeTokenService::start();
    service.configure(&th);
    let h = th.home.root();

    let mut sign_in = SignIn::start(h, &[]);
    let url = sign_in.authorize_url();
    assert!(url.starts_with(&format!("{}/oauth/authorize?", service.url())), "{url}");
    assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A"), "{url}");
    let (status, page) = portos_testkit::sign_in_with_browser(&url).unwrap_or_else(|e| panic!("the browser at {url}: {e}"));
    assert_eq!(status, 200);
    assert!(page.contains("You're signed in to Port OS"), "{page}");
    let (code, out, err) = sign_in.finish();
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["linked"], true, "{out}");
    assert!(!err.contains("Opened"), "no browser for a plain http:// address: {err}");
    for text in [&out, &err] {
        assert!(!text.contains("at-test") && !text.contains("rt-test") && !text.contains("code-test"), "{text}");
    }
    let redeem = service.requests().into_iter().find(|r| r.path == "/auth/token").unwrap();
    assert_eq!(redeem.form.get("grant_type").map(String::as_str), Some("authorization_code"));
    assert_eq!(serde_json::from_slice::<Value>(&run(h, &["--json", "cloud", "status"]).stdout).unwrap()["linked"], true);
}

/// Review focus 4: Cancel on the consent page. The tab says the sign-in
/// was cancelled and the command fails with `LINK_DENIED` (exit 8); a
/// daemon holds the link here, as for the tray, and `cloud status` says
/// why. A parent that closes stdin stops a waiting sign-in.
#[test]
fn cloud_link_browser_cancelled_in_the_browser() {
    let th = TestHome::new();
    let service = FakeTokenService::start();
    service.configure(&th);
    let h = th.home.root();
    let _daemon = start_daemon(h);

    service.set_authorize_error(Some("access_denied"));
    let mut sign_in = SignIn::start(h, &["--no-ephemeral"]);
    let url = sign_in.authorize_url();
    let (_, page) = portos_testkit::sign_in_with_browser(&url).unwrap_or_else(|e| panic!("the browser at {url}: {e}"));
    assert!(page.contains("Sign-in was cancelled"), "{page}");
    let (code, _, err) = sign_in.finish();
    assert_eq!(code, Some(8), "{err}");
    assert!(err.contains("cancelled in the browser"), "{err}");
    let status: Value = serde_json::from_slice(&run(h, &["--json", "cloud", "status"]).stdout).unwrap();
    assert_eq!(status["lastLinkError"]["data"]["reason"], "LINK_DENIED", "{status}");

    let mut sign_in = SignIn::start(h, &["--no-ephemeral", "--exit-with-stdin"]);
    sign_in.authorize_url();
    drop(sign_in.child.0.stdin.take());
    let (code, _, err) = sign_in.finish();
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("the sign-in was stopped"), "{err}");
    assert!(service.requests().iter().all(|r| r.path != "/auth/token"), "nothing was redeemed");
}

/// M13 for the setup window: `portos cloud link --no-wait` asks the daemon
/// to start the link and prints its code and sign-in page at once; the
/// daemon waits for approval and `cloud status` follows it. Without a
/// daemon it is exit code 4; once linked, 7.
#[test]
fn m13_cloud_link_no_wait_hands_the_link_to_the_daemon() {
    let th = TestHome::new();
    let service = FakeTokenService::start();
    service.configure(&th);
    service.set_device_code_error(Some("authorization_pending"));
    let h = th.home.root();
    assert_eq!(run(h, &["--json", "cloud", "link", "--no-wait"]).status.code(), Some(4), "no daemon");

    let _daemon = start_daemon(h);
    let o = run(h, &["--json", "cloud", "link", "--no-wait"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((v["state"].clone(), v["userCode"].clone()), (json!("linking"), json!("TEST-CODE")));
    assert_eq!(v["verificationUri"], format!("{}/device", service.url()));
    assert!(!stdout(&o).contains("dc-test") && !stderr(&o).contains("Opened"), "no device code, no browser");
    let status = |args: &[&str]| -> Value { serde_json::from_slice(&run(h, args).stdout).unwrap() };
    assert_eq!(status(&["--json", "cloud", "status"])["state"], "linking");

    service.set_device_code_error(None);
    let deadline = Instant::now() + Duration::from_secs(15);
    while status(&["--json", "cloud", "status"])["linked"] != true {
        assert!(Instant::now() < deadline, "the daemon did not store the link");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(run(h, &["--json", "cloud", "link", "--no-wait"]).status.code(), Some(7), "already linked");
}

/// `portos cloud publish` and `unpublish` edit the instance file without a
/// daemon, keep its comments, and report an unknown instance with exit 7.
#[test]
fn cloud_publish_edits_the_instance_file() {
    let th = home_with_lights();
    let h = th.home.root();
    let file = th.home.instances_dir().join("lights.toml");
    let before = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("# kitchen and living room\n{before}")).unwrap();

    let o = run(h, &["--json", "cloud", "publish", "lights"]);
    assert!(o.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&o.stdout).unwrap()["changed"], true);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.starts_with("# kitchen and living room\n") && text.contains("publish = true"), "{text}");

    assert!(run(h, &["cloud", "unpublish", "lights"]).status.success());
    assert!(std::fs::read_to_string(&file).unwrap().contains("publish = false"));
    assert_eq!(run(h, &["cloud", "publish", "garage"]).status.code(), Some(7));
}

/// Rewrites `[device_client]`: `enabled`, and `auth_url`/`api_url` when given.
fn set_device_client(th: &TestHome, enabled: bool, url: Option<&str>) {
    let file = th.home.config_file();
    let text = std::fs::read_to_string(&file).unwrap();
    let start = text.find("[device_client]").expect("a [device_client] table");
    let (head, rest) = text.split_at(start);
    let mut table: Vec<String> = Vec::new();
    let mut lines = rest.lines();
    table.push(lines.next().unwrap().to_owned());
    if let Some(url) = url {
        table.push(format!("auth_url = \"{url}\"\napi_url = \"{url}\""));
    }
    let mut after = Vec::new();
    let mut in_table = true;
    for line in lines {
        if line.starts_with('[') {
            in_table = false;
        }
        if !in_table {
            after.push(line);
        } else if line.starts_with("enabled") {
            table.push(format!("enabled = {enabled}"));
        } else if !(url.is_some() && (line.starts_with("auth_url") || line.starts_with("api_url"))) {
            table.push(line.to_owned());
        }
    }
    std::fs::write(&file, format!("{head}{}\n\n{}\n", table.join("\n").trim_end(), after.join("\n"))).unwrap();
}

fn store_grant(th: &TestHome) -> std::path::PathBuf {
    let dir = th.home.private_dir().join("cloud");
    std::fs::create_dir_all(&dir).unwrap();
    let seed = format!("{}=", "A".repeat(43));
    let grant = json!({"accessToken": "secret-at", "refreshToken": "secret-rt", "expiresAt": 4_102_444_800u64, "scope": "endpoint:read", "dpopSeed": seed});
    std::fs::write(dir.join("grant.json"), grant.to_string()).unwrap();
    dir.join("grant.json")
}

fn cloud_checks(h: &Path) -> (bool, Vec<(String, String)>) {
    let o = run(h, &["--json", "doctor"]);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(o.status.success(), v["ok"] == true);
    assert!(!stdout(&o).contains("secret") && !stderr(&o).contains("secret"), "no token in doctor output");
    let checks = v["checks"].as_array().unwrap().iter().filter(|c| c["check"] == "cloud");
    (v["ok"] == true, checks.map(|c| (c["status"].as_str().unwrap().to_owned(), c["message"].as_str().unwrap().to_owned())).collect())
}

/// `portos doctor` checks the cloud link offline: the token service
/// settings, a stored link that cannot be read, and a link through which
/// Port OS Cloud could reach nothing. It never prints a token.
#[test]
fn doctor_checks_the_cloud_link_offline() {
    let th = home_with_lights();
    let h = th.home.root();
    let (ok, checks) = cloud_checks(h);
    assert!(ok);
    assert_eq!(checks, [("ok".to_owned(), "not linked to Port OS Cloud".to_owned())]);

    set_device_client(&th, false, Some("http://auth.example.com"));
    let (ok, checks) = cloud_checks(h);
    assert!(!ok && checks.iter().any(|(s, m)| s == "fail" && m.contains("auth_url must be an https://")), "{checks:?}");
    set_device_client(&th, false, Some("https://auth.example.com"));

    let grant = store_grant(&th);
    let (ok, checks) = cloud_checks(h);
    assert!(ok, "warnings only: {checks:?}");
    let warns: Vec<_> = checks.iter().filter(|(s, _)| s == "warn").map(|(_, m)| m.as_str()).collect();
    assert!(warns.iter().any(|m| m.contains("[device_client] enabled = false")), "{warns:?}");
    assert!(warns.iter().any(|m| m.contains("no instance is shared")), "{warns:?}");

    set_device_client(&th, true, None);
    assert!(run(h, &["cloud", "publish", "lights"]).status.success());
    let (ok, checks) = cloud_checks(h);
    assert!(ok);
    assert_eq!(checks, [("ok".to_owned(), "linked to Port OS Cloud (endpoint:read)".to_owned())]);

    std::fs::write(&grant, "{not json").unwrap();
    let (ok, checks) = cloud_checks(h);
    assert!(!ok && checks.iter().any(|(s, m)| s == "fail" && m.contains("cloud unlink")), "{checks:?}");
}

/// I07: without a network, local control works, linking fails with a typed
/// error, and unlinking still forgets the link here and says the server
/// was not told.
#[test]
fn i07_without_a_network_local_control_works_and_the_cloud_degrades() {
    let th = home_with_lights();
    let h = th.home.root();
    // A loopback port nothing listens on: connections are refused at once.
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    set_device_client(&th, true, Some(&closed));

    let o = run(h, &["cloud", "link", "--device", "--no-browser"]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(stderr(&o).contains("cannot reach Port OS Cloud"), "{}", stderr(&o));
    assert!(!th.home.private_dir().join("cloud").join("grant.json").exists());

    let o = run(h, &["devices", "control", "Kitchen", "power", "turn-off"]);
    assert!(o.status.success(), "local control without the cloud: {}", stderr(&o));

    let grant = store_grant(&th);
    let o = run(h, &["--json", "cloud", "unlink"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v, json!({"linked": false, "wasLinked": true, "revokedAtServer": false}));
    assert!(!grant.exists());
}

/// M10 (archive part): `portos service install|uninstall` registers this
/// binary for this home as a per-user service. `--dry-run` shows the
/// definition and commands and changes nothing. On Windows it is a logon
/// task that runs the daemon through `portosw`.
#[test]
fn m10_service_install_shows_the_definition_without_changing_anything() {
    let th = TestHome::new();
    let h = th.home.root();
    let user = tempfile::tempdir().unwrap();
    let service = |args: &[&str]| portos(h).args(args).env("HOME", user.path()).env_remove("XDG_CONFIG_HOME").output().unwrap();

    if cfg!(windows) {
        let o = service(&["--json", "service", "install", "--dry-run"]);
        assert!(o.status.success(), "{}", stderr(&o));
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        let contents = v["contents"].as_str().unwrap();
        assert!(contents.contains(r"\portosw.exe</Command>") && contents.contains("daemon --home"), "{contents}");
        assert!(contents.contains(h.to_str().unwrap()), "{contents}");
        assert_eq!(
            v["commands"][0].as_str().unwrap().split(' ').take(4).collect::<Vec<_>>(),
            ["schtasks", "/Create", "/TN", r"PortOS\daemon"]
        );
        assert!(!h.join("service").exists(), "a dry run writes nothing");
        let o = service(&["service", "uninstall"]);
        assert!(o.status.success() && stdout(&o).contains("No Port OS service is installed"), "{}", stderr(&o));
        return;
    }
    let o = service(&["--json", "service", "install", "--dry-run"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let contents = v["contents"].as_str().unwrap();
    assert!(contents.contains(PORTOS) && contents.contains(h.to_str().unwrap()) && contents.contains("daemon"), "{contents}");
    assert!(v["definition"].as_str().unwrap().starts_with(user.path().to_str().unwrap()));
    assert_ne!(v["commands"].as_array().unwrap().len(), 0);
    assert_eq!(std::fs::read_dir(user.path()).unwrap().count(), 0, "a dry run writes nothing");

    let o = service(&["--json", "service", "uninstall", "--dry-run"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(serde_json::from_slice::<Value>(&o.stdout).unwrap()["installed"], false);
    let o = service(&["service", "uninstall"]);
    assert!(o.status.success() && stdout(&o).contains("No Port OS service is installed"), "{}", stderr(&o));
}

/// Polls `check` until it returns `Some`, or fails the test after `within`.
fn wait_for<T>(within: Duration, what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + within;
    loop {
        if let Some(v) = check() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The declaration of `route` in the route-discovery report posted to
/// `/messages`, which must be for this home's installation.
/// Whether the attribute report `m` gives `value` as the first attribute of
/// `route`, with when the desktop read it (`sampledAt`).
fn reports(m: &Value, route: &str, value: &Value) -> bool {
    let item = &m["payload"]["items"][0];
    item["associatedPluginRouteId"] == route && item["attributes"][0]["value"] == *value && item["attributes"][0]["sampledAt"].is_string()
}

fn declared_route(service: &FakeTokenService, home: &Path, route: &str) -> Value {
    let installation: Value =
        serde_json::from_str(&std::fs::read_to_string(home.join("state").join("installation.json")).unwrap()).unwrap();
    let declaration = wait_for(Duration::from_secs(20), "the route declaration", || {
        service.messages().into_iter().find(|m| m["header"]["name"] == "route-discovery-report")
    });
    assert_eq!(declaration["target"], json!({"type": "ROUTE", "value": installation["installationId"]}), "{declaration}");
    let declared = declaration["payload"]["routes"].as_array().unwrap().iter().find(|r| r["associatedPluginRouteId"] == route).cloned();
    declared.unwrap_or_else(|| panic!("{route} is not declared: {declaration}"))
}

/// M3 end to end: the daemon holds the gateway connection for a linked
/// home, declares the published routes and reports their state, runs a
/// command the gateway sends to a published route through the local
/// policy, posts the reply to `/messages`, and drops the connection on
/// `cloud unlink`. One-shot commands never connect.
#[test]
fn m03_the_daemon_holds_the_gateway_connection_and_answers_commands() {
    let th = home_with_lights();
    let h = th.home.root();
    let service = FakeTokenService::start();
    service.configure(&th);
    let gateway = FakeGateway::start();
    gateway.configure(&th);
    set_device_client(&th, true, None);
    th.add_mock_instance(
        "lights",
        "[config]
event_on_dispatch = \"power/changed\"
speaker = true
",
    );
    assert!(run(h, &["cloud", "publish", "lights"]).status.success());
    let dir = th.home.private_dir().join("cloud");
    std::fs::create_dir_all(&dir).unwrap();
    let token = device_token();
    let seed = format!("{}=", "A".repeat(43));
    let grant = json!({"accessToken": token, "refreshToken": "secret-rt", "expiresAt": 4_102_444_800u64, "scope": "endpoint:read", "dpopSeed": seed});
    std::fs::write(dir.join("grant.json"), grant.to_string()).unwrap();

    // A one-shot command does not take the connection from a daemon.
    assert!(serde_json::from_slice::<Value>(&run(h, &["--json", "cloud", "status"]).stdout).unwrap().get("connection").is_none());
    assert_eq!(gateway.upgrades(), [], "a one-shot command connected");

    let _daemon = start_daemon(h);
    let upgrade = wait_for(Duration::from_secs(20), "the upgrade", || gateway.upgrades().into_iter().next());
    assert_eq!(upgrade.path, format!("/devices/{}", FAKE_AUTH_LINK.replace('/', "%2F")));
    assert_eq!(upgrade.authorization, Some(format!("Bearer {token}")));
    let v = wait_for(Duration::from_secs(20), "online", || {
        let v: Value = serde_json::from_slice(&run(h, &["--json", "cloud", "status"]).stdout).ok()?;
        (v["connection"] == "online").then_some(v)
    });
    assert_eq!(v["state"], "linked-online", "{v}");

    let routes: Value = serde_json::from_slice(&run(h, &["--no-ephemeral", "--json", "devices", "list"]).stdout).unwrap();
    let kitchen = routes["routes"].as_array().unwrap().iter().find(|r| r["displayName"] == "Kitchen").expect("the Kitchen route");
    let id = kitchen["localRouteId"].as_str().unwrap().to_owned();
    // The shared routes are declared for the paired device (this
    // installation), in the profile that fits them.
    let declared = declared_route(&service, h, &id);
    assert_eq!(declared["pluginProfileId"], "media");
    assert_eq!(declared["ontologicalTypes"], json!(["SPEAKER"]));
    assert_eq!(declared["name"], json!({"type": "PLAIN", "value": "Kitchen"}));
    assert_eq!(
        declared["interfaces"],
        json!([{"name": "port1/systems/zero/capability-interfaces/speaker", "version": "1.0"}]),
        "no messages or attributes: the profile's full support"
    );

    // Their state goes up as attribute reports of the declared interfaces:
    // every route's last known values on connect, then each change, all with sampledAt.
    let report = |muted: bool| {
        service.messages().into_iter().find(|m| {
            let attribute = &m["payload"]["items"][0]["attributes"][0];
            m["header"]["name"] == "attribute-report"
                && m["target"]["value"] == id.as_str()
                && attribute["name"] == "muted"
                && attribute["value"] == json!({ "value": muted })
        })
    };
    let snapshot = wait_for(Duration::from_secs(20), "the snapshot", || report(false));
    assert!(reports(&snapshot, &id, &json!({"value": false})), "{snapshot}");
    assert_eq!(snapshot["payload"]["items"][0]["attributes"][0]["namespace"], "port1/systems/zero/capability-interfaces/speaker");
    assert!(
        !service.messages().iter().any(|m| m["payload"]["items"][0]["attributes"][0]["name"] == "power"),
        "power is not a declared interface"
    );
    gateway.send_command("cmd-1", &id, "power/turn-off", &json!({}));
    let replied = |command: &str| service.messages().into_iter().find(|m| m["context"]["correlationToken"] == command);
    let reply = wait_for(Duration::from_secs(20), "the reply", || replied("cmd-1"));
    assert_eq!(reply["target"], json!({"type": "ROUTE", "value": id}), "{reply}");
    // No response message of its own: the reply is the power interface's state after the command.
    assert_eq!(reply["header"]["name"], "attribute-report", "{reply}");
    assert!(reports(&reply, &id, &json!({"value": "off"})), "{reply}");
    let change = wait_for(Duration::from_secs(20), "the change event", || report(true));
    assert!(reports(&change, &id, &json!({"value": true})), "{change}");
    // An event the plugin publishes goes up the same way, under its name.
    let event = wait_for(Duration::from_secs(20), "the published event", || {
        service.messages().into_iter().find(|m| m["header"]["name"] == "changed" && m["target"]["value"] == id.as_str())
    });
    assert_eq!(event["payload"], json!({"on": false}), "{event}");
    let post = service.requests().into_iter().find(|r| r.path == "/messages").unwrap();
    assert_eq!(post.authorization, Some(format!("Bearer {token}")));
    assert!(post.idempotency_key.is_some());

    // A route the cloud does not know by its local ID is an error reply.
    gateway.send_command("cmd-2", "Kitchen", "power/turn-off", &json!({}));
    let reply = wait_for(Duration::from_secs(20), "the error reply", || replied("cmd-2"));
    assert_eq!(reply["header"]["name"], "error-dispatch", "{reply}");
    assert_eq!(reply["payload"]["error"]["family"], "ENDPOINT_NOT_FOUND", "{reply}");

    // Turning the device client off drops the connection; on again reconnects.
    let connection = || -> Option<Value> {
        let v: Value = serde_json::from_slice(&run(h, &["--json", "cloud", "status"]).stdout).ok()?;
        Some(v["connection"].clone())
    };
    set_device_client(&th, false, None);
    wait_for(Duration::from_secs(20), "disabled", || (connection()? == "disabled" && !gateway.is_open()).then_some(()));
    set_device_client(&th, true, None);
    wait_for(Duration::from_secs(20), "a second upgrade", || (gateway.upgrades().len() == 2).then_some(()));
    wait_for(Duration::from_secs(20), "online again", || (connection()? == "online").then_some(()));

    let o = run(h, &["--json", "cloud", "unlink"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(serde_json::from_slice::<Value>(&o.stdout).unwrap()["wasLinked"], true);
    wait_for(Duration::from_secs(20), "the connection to close", || (!gateway.is_open()).then_some(()));
    assert!(service.requests().iter().any(|r| r.path == "/auth/revoke"));
    let v: Value = serde_json::from_slice(&run(h, &["--json", "cloud", "status"]).stdout).unwrap();
    assert_eq!(v["linked"], false);
    for o in [run(h, &["cloud", "status"]), run(h, &["status"])] {
        assert!(!stdout(&o).contains(&token) && !stderr(&o).contains(&token));
    }
}

/// M3: a new link is paired with Port OS Cloud's Port OS Device plugin
/// before the daemon connects. The exchange is made with the link's access
/// token and the installation ID; the refreshed token carries the auth link
/// the gateway connection uses.
#[test]
fn m03_a_new_link_is_paired_before_it_connects() {
    let th = home_with_lights();
    let h = th.home.root();
    let service = FakeTokenService::start();
    service.configure(&th);
    service.set_paired_access_token(&device_token());
    let gateway = FakeGateway::start();
    gateway.configure(&th);
    set_device_client(&th, true, None);
    let dir = th.home.private_dir().join("cloud");
    std::fs::create_dir_all(&dir).unwrap();
    let seed = format!("{}=", "A".repeat(43));
    let grant = json!({"accessToken": "at-unpaired", "refreshToken": "rt-unpaired", "expiresAt": 4_102_444_800u64, "scope": "endpoint:read", "dpopSeed": seed});
    std::fs::write(dir.join("grant.json"), grant.to_string()).unwrap();

    let _daemon = start_daemon(h);
    let upgrade = wait_for(Duration::from_secs(20), "the upgrade", || gateway.upgrades().into_iter().next());
    assert_eq!(upgrade.authorization, Some(format!("Bearer {}", device_token())), "connected with the paired token");

    let requests = service.requests();
    let exchange = requests.iter().position(|r| r.path == "/plugin-auth-code-exchanges").expect("the pairing exchange");
    let refresh = requests.iter().position(|r| r.form.get("grant_type").map(String::as_str) == Some("refresh_token"));
    assert!(refresh.is_some_and(|r| r > exchange), "a refresh follows the exchange: {requests:?}");
    let exchange = &requests[exchange];
    assert_eq!(exchange.authorization.as_deref(), Some("Bearer at-unpaired"));
    assert!(exchange.idempotency_key.is_some());
    let installation: Value = serde_json::from_str(&std::fs::read_to_string(h.join("state").join("installation.json")).unwrap()).unwrap();
    let body: Value = serde_json::from_str(&exchange.body).unwrap();
    assert_eq!(body["principalId"], "~self");
    assert_eq!(body["pluginId"], "port1/systems/zero/plugins/ba3ab3a3-c7ea-4eaa-90a7-4ecd28fe856f");
    let data = &body["pluginAuthenticationData"];
    assert_eq!((&data["deviceId"], &data["model"]), (&installation["installationId"], &json!("Port OS Desktop")), "{body}");
    assert_eq!(requests.iter().filter(|r| r.path == "/plugin-auth-code-exchanges").count(), 1);
}
