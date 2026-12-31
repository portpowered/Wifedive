//! Exercise the same companion lookup and process handoff as the desktop
//! package. The real CLI provisions a disposable profile, without a login,
//! network, microphone, window, device, daemon or Codex installation.
#![allow(clippy::unwrap_used)]

use portos_testkit::{TestHome, workspace_bin};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output, Stdio},
};

fn package(root: &Path) {
    let bundle = root.join("plugins/agent");
    fs::create_dir_all(bundle.join("bin")).unwrap();
    for name in ["wifedive", "portos", "portos-agent-worker"] {
        let source = workspace_bin(name);
        let dest = if name.ends_with("-worker") { bundle.join("bin") } else { root.to_owned() };
        fs::copy(&source, dest.join(source.file_name().unwrap())).unwrap();
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-agent/plugin");
    for file in ["plugin.toml", "config.schema.json"] {
        fs::copy(src.join(file), bundle.join(file)).unwrap();
    }
}

fn invoke(profile: &TestHome, exe: &Path, args: &[&str], code: i32) -> Output {
    let result = Command::new(exe)
        .arg("grok")
        .arg("--home")
        .arg(profile.path())
        .args(args)
        .env("SKYDIVE_ERROR_FORMAT", "json")
        .env("CODEX_HOME", profile.path().join("unavailable"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(code), "{result:?}");
    result
}

#[test]
fn standalone_cli_does_not_search_path_for_companions() {
    let profile = TestHome::new();
    let copy = profile.path().join(format!("wifedive{}", std::env::consts::EXE_SUFFIX));
    fs::copy(env!("CARGO_BIN_EXE_wifedive"), &copy).unwrap();
    let error = invoke(&profile, &copy, &["--status", "--json"], 1);
    assert!(String::from_utf8_lossy(&error.stderr).contains("DROID_NOT_INSTALLED"));
    assert!(!profile.home.instances_dir().join("agent.toml").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn upgrading_the_same_install_repairs_an_idle_unmodified_droid_without_editing_settings() {
    let profile = TestHome::new();
    let root = profile.path().join("package");
    package(&root);
    let exe = root.join("wifedive");
    fs::copy(&exe, root.join("portos-tray")).unwrap();
    let config = profile.home.config_file();
    let signed_only = fs::read_to_string(&config).unwrap().replace("allow_unsigned = true", "allow_unsigned = false");
    fs::write(&config, &signed_only).unwrap();
    invoke(&profile, &exe, &[], 2);
    let instance = profile.home.instances_dir().join("agent.toml");
    let edited = fs::read_to_string(&instance).unwrap().replace("voice = \"grok\"", "voice = \"off\" # my choice");
    fs::write(&instance, &edited).unwrap();
    let installed = profile.home.plugin_dir("agent", "0.1.0").join("config.schema.json");
    let original = fs::read_to_string(&installed).unwrap();
    let updated = format!("{original}\n");
    fs::write(root.join("plugins/agent/config.schema.json"), &updated).unwrap();
    let status = || -> Value { serde_json::from_slice(&invoke(&profile, &exe, &["--status", "--json"], 69).stdout).unwrap() };
    assert_eq!(status()["plugin"]["trust"], "refused");
    assert_eq!(fs::read_to_string(&installed).unwrap(), original);

    let other = edited.replace("portos_path = ", "portos_path = '/another/portos' # ");
    assert_ne!(edited, other);
    fs::write(&instance, &other).unwrap();
    let foreign = invoke(&profile, &exe, &["--settings"], 1);
    assert!(String::from_utf8_lossy(&foreign.stderr).contains("agent setup"));
    assert_eq!(fs::read_to_string(&installed).unwrap(), original);
    assert_eq!(fs::read_to_string(&instance).unwrap(), other);
    fs::write(&instance, &edited).unwrap();

    let lock = fs::OpenOptions::new().write(true).open(profile.home.lock_file()).unwrap();
    lock.try_lock().unwrap();
    let busy = invoke(&profile, &exe, &["--settings"], 1);
    assert!(String::from_utf8_lossy(&busy.stderr).contains("WIFEDIVE_SETUP_FAILED"));
    assert_eq!(fs::read_to_string(&installed).unwrap(), original);
    drop(lock);

    invoke(&profile, &exe, &["--settings"], 2);
    assert_eq!(fs::read_to_string(&installed).unwrap(), updated);
    assert_eq!(status()["plugin"]["trust"], "bundled");
    assert_eq!(fs::read_to_string(&instance).unwrap(), edited);
    assert_eq!(fs::read_to_string(&config).unwrap(), signed_only);
    let custom = format!("{updated}\n");
    fs::write(&installed, &custom).unwrap();
    let blocked = invoke(&profile, &exe, &["--settings"], 1);
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("agent setup"));
    assert_eq!(fs::read_to_string(&installed).unwrap(), custom);
    assert_eq!(fs::read_to_string(&instance).unwrap(), edited);
}

#[cfg(target_os = "macos")]
#[test]
fn an_older_install_without_a_receipt_gets_a_profile_specific_setup_command() {
    let profile = TestHome::new();
    let root = profile.path().join("old package");
    package(&root);
    let exe = root.join("wifedive");
    fs::copy(&exe, root.join("portos-tray")).unwrap();
    let setup = Command::new(root.join("portos"))
        .arg("--home")
        .arg(profile.path())
        .args(["agent", "setup", "--grok-default"])
        .env("CODEX_HOME", profile.path().join("unavailable"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(setup.status.code(), Some(69), "{setup:?}");
    let instance = profile.home.instances_dir().join("agent.toml");
    let settings = fs::read(&instance).unwrap();
    let installed = profile.home.plugin_dir("agent", "0.1.0").join("config.schema.json");
    let original = fs::read_to_string(&installed).unwrap();
    fs::write(root.join("plugins/agent/config.schema.json"), format!("{original}\n")).unwrap();
    let blocked = invoke(&profile, &exe, &["--settings"], 1);
    let stderr = String::from_utf8(blocked.stderr).unwrap();
    let error: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    assert_eq!(error["error"]["reason"], "WIFEDIVE_SETUP_FAILED");
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("old package/portos' --home '"), "{message}");
    assert!(message.contains(&format!("{}' agent setup", profile.path().display())), "{message}");
    assert_eq!(fs::read_to_string(installed).unwrap(), original);
    assert_eq!(fs::read(instance).unwrap(), settings);
}

#[test]
fn packaged_cli_reports_grok_only_readiness_and_preserves_the_profile() {
    let profile = TestHome::new();
    let root = profile.path().join("package");
    package(&root);
    let exe = root.join(format!("wifedive{}", std::env::consts::EXE_SUFFIX));
    let instance = profile.home.instances_dir().join("agent.toml");
    let status = || -> Value {
        let result = invoke(&profile, &exe, &["--status", "--json"], 69);
        serde_json::from_slice(&result.stdout).unwrap()
    };
    let fresh = status();
    assert_eq!(fresh["instance"], false);
    assert!(fresh["codex"].is_null());
    assert!(!instance.exists());
    // The real agent sets up the profile. A dummy tray (the CLI under
    // another name) rejects the GUI flag, keeping this test headless.
    let tray = root.join(format!("portos-tray{}", std::env::consts::EXE_SUFFIX));
    fs::copy(&exe, &tray).unwrap();
    let first = invoke(&profile, &exe, &[], 2);
    assert!(String::from_utf8_lossy(&first.stderr).contains("--home"));
    let initial = fs::read_to_string(&instance).unwrap();
    assert!(initial.contains("voice = \"grok\""));
    assert!(initial.contains("wake_engine = \"off\""));
    assert!(initial.contains("unattended = false"));
    let ready = status();
    assert_eq!(ready["instance"], true);
    assert_eq!(ready["ready"], false);
    assert!(ready["codex"].is_null());
    assert!(ready["grok_key_set"] == false || ready["grok_account_set"] == false);
    for args in [&["--ask", "", "--json"][..], &["--ask", "--json"][..]] {
        let result = invoke(&profile, &exe, args, 2);
        let stderr = String::from_utf8(result.stderr).unwrap();
        let error: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
        assert_eq!(error["error"]["reason"], "GROK_TASK_INVALID");
        assert_eq!(error["error"]["type"], "INVALID_PARAMS");
    }
    let edited = initial.replace("voice = \"grok\"", "voice = \"off\"");
    fs::write(&instance, &edited).unwrap();
    invoke(&profile, &exe, &["--settings"], 2);
    assert_eq!(fs::read_to_string(&instance).unwrap(), edited);
    assert!(status()["codex"].is_null());
    #[cfg(unix)]
    {
        let alias = profile.path().join("link");
        std::os::unix::fs::symlink(&exe, &alias).unwrap();
        let result = invoke(&profile, &alias, &["--status", "--json"], 69);
        assert_eq!(serde_json::from_slice::<Value>(&result.stdout).unwrap(), status());
    }
}

#[cfg(unix)]
#[test]
fn relative_profiles_are_absolute_before_the_worker_changes_directory() {
    use std::os::unix::fs::PermissionsExt;

    let profile = TestHome::new();
    let root = profile.path().join("package");
    fs::create_dir_all(root.join("plugins/agent")).unwrap();
    fs::write(root.join("plugins/agent/plugin.toml"), "").unwrap();
    let exe = root.join("wifedive");
    fs::copy(env!("CARGO_BIN_EXE_wifedive"), &exe).unwrap();
    let cli = root.join("portos");
    fs::write(&cli, "#!/bin/sh\ncd /; test \"$1\" = --home && test \"$2\" = \"$PORTOS_HOME\" && printf '%s' \"$2\"\n").unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();
    for explicit in [false, true] {
        let mut cmd = Command::new(&exe);
        cmd.current_dir(profile.path()).env("PORTOS_HOME", "./from env").args(["grok", "--status"]);
        if explicit {
            cmd.args(["--home", "./from args"]);
        }
        let result = cmd.output().unwrap();
        assert!(result.status.success(), "{result:?}");
        let expected = profile.path().canonicalize().unwrap().join(if explicit { "from args" } else { "from env" });
        let selected = String::from_utf8(result.stdout).unwrap();
        assert_eq!(Path::new(&selected), expected);
        assert!(!expected.exists(), "A status query must not initialize the profile");
    }
}
