//! A private package-shaped copy of the CLI. No native desktop or account
//! is used when provisioning an offline profile.
#![allow(clippy::unwrap_used)] // Fail immediately on an incomplete test install.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use portos_config::load_config;
use portos_testkit::{TestHome, workspace_bin};
use serde_json::{Value, json};

struct Package {
    profile: TestHome,
    cli: PathBuf,
    bundle: PathBuf,
}

impl Package {
    fn new() -> Self {
        let profile = TestHome::new();
        let (cli, bundle) = Self::copy_into(&profile.path().join("package"));
        Self { profile, cli, bundle }
    }

    fn copy_into(root: &Path) -> (PathBuf, PathBuf) {
        let bundle = root.join("plugins/computer-use");
        fs::create_dir_all(bundle.join("bin")).unwrap();
        let cli = root.join(format!("portos{}", std::env::consts::EXE_SUFFIX));
        fs::copy(env!("CARGO_BIN_EXE_portos"), &cli).unwrap();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-computer-use/plugin");
        for file in ["plugin.toml", "config.schema.json"] {
            fs::copy(src.join(file), bundle.join(file)).unwrap();
        }
        let worker = workspace_bin("portos-computer-use-worker");
        fs::copy(&worker, bundle.join("bin").join(worker.file_name().unwrap())).unwrap();
        #[cfg(target_os = "macos")]
        fs::write(bundle.join("bin/portos-mac-backend"), b"offline fixture").unwrap();
        (cli, bundle)
    }

    fn run(&self, args: &[&str], exit: i32) -> Value {
        self.command(&["agent", "computer-access"], args, exit)
    }

    fn startup(&self, exit: i32) -> Value {
        self.command(&["wifedive", "setup-bundled"], &[], exit)
    }

    fn command(&self, command: &[&str], args: &[&str], exit: i32) -> Value {
        let output = Command::new(&self.cli)
            .arg("--home")
            .arg(self.profile.path())
            .arg("--json")
            .args(command)
            .args(args)
            .env("PORTOS_ERROR_FORMAT", "json")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(exit), "{stderr}");
        if exit == 0 {
            serde_json::from_slice(&output.stdout).unwrap()
        } else {
            serde_json::from_str(stderr.lines().last().unwrap()).unwrap()
        }
    }

    fn instance(&self) -> PathBuf {
        self.profile.home.instances_dir().join("computer-use.toml")
    }
}

#[test]
fn status_has_no_side_effects_and_only_named_apps_are_granted() {
    let p = Package::new();
    let home = &p.profile.home;
    let original = fs::read_to_string(home.config_file()).unwrap().replace("allow_unsigned = true", "allow_unsigned = false");
    fs::write(home.config_file(), &original).unwrap();
    let before = p.run(&[], 0);
    assert_eq!(before["enabled"], false);
    assert_eq!(before["allowedApps"], json!([]));
    assert_eq!(fs::read_to_string(home.config_file()).unwrap(), original);
    assert!(!p.instance().exists());
    assert!(!home.plugin_dir("computer-use", "0.1.0").exists());
    for bad in ["*", "", "chrome*", "../other", "app --run", "com.name\nother"] {
        assert_eq!(p.run(&["--app", bad], 2)["error"]["reason"], "COMPUTER_APP_INVALID");
    }
    assert!(!p.instance().exists());
    let state = p.run(&["--app", "com.apple.TextEdit", "--app", "chrome.exe"], 0);
    assert_eq!(state["enabled"], true);
    assert_eq!(state["mcpInstance"], "computer-use");
    let id = if cfg!(windows) { "com.apple.textedit" } else { "com.apple.TextEdit" };
    assert_eq!(state["allowedApps"], json!([id, "chrome.exe"]));
    assert!(state["ready"].is_null());
    let settings = load_config(home).unwrap();
    assert!(!settings.plugins.allow_unsigned);
    assert!(!settings.desktop.remote_control);
    assert!(settings.mcp.allow_computer_use);
    let original = fs::read_to_string(p.instance()).unwrap();
    let instance: toml::Value = toml::from_str(&original).unwrap();
    assert_eq!(instance["config"]["backend"].as_str(), Some("native"));
    assert!(instance["config"].get("allow_display_capture").is_none());
    assert!(instance.get("cloud").is_none());
    fs::write(p.instance(), format!("{original}\nsession_ttl_seconds = 30 # keep this\n")).unwrap();
    let updated = p.run(&["--app", "firefox"], 0);
    assert_eq!(updated["allowedApps"], json!(["firefox"]));
    assert!(fs::read_to_string(p.instance()).unwrap().contains("session_ttl_seconds = 30 # keep this"));
    let revoked = p.run(&["--off"], 0);
    assert_eq!(revoked["enabled"], false);
    assert_eq!(revoked["mcpEnabled"], false);
    assert_eq!(revoked["allowedApps"], json!(["firefox"]));
    assert!(!load_config(home).unwrap().mcp.allow_computer_use);
}

#[test]
fn master_switch_missing_bundle_and_modified_copy_cannot_grant_access() {
    let p = Package::new();
    let home = &p.profile.home;
    let original = fs::read_to_string(home.config_file()).unwrap();
    let disabled = original.replace("[desktop]\nenabled = true", "[desktop]\nenabled = false");
    fs::write(home.config_file(), &disabled).unwrap();
    assert_eq!(p.run(&["--app", "firefox"], 8)["error"]["reason"], "DESKTOP_DISABLED");
    assert_eq!(fs::read_to_string(home.config_file()).unwrap(), disabled);
    fs::write(home.config_file(), &original).unwrap();
    portos_config::install_plugin(home, &p.bundle, false).unwrap();
    let added = home.plugin_dir("computer-use", "0.1.0").join("user-data");
    fs::write(&added, "custom").unwrap();
    assert_eq!(p.run(&["--app", "firefox"], 7)["error"]["reason"], "COMPUTER_ACCESS_CONFLICT");
    assert_eq!(fs::read_to_string(added).unwrap(), "custom");
    fs::remove_dir_all(&p.bundle).unwrap();
    assert_eq!(p.run(&["--app", "firefox"], 1)["error"]["reason"], "COMPUTER_PLUGIN_MISSING");
    assert_eq!(fs::read_to_string(home.config_file()).unwrap(), original);
    assert!(!p.instance().exists());
}

#[test]
fn do_not_replace_a_different_grant_or_expose_a_shared_instance() {
    let p = Package::new();
    let home = &p.profile.home;
    p.run(&["--app", "firefox"], 0);
    p.run(&["--off"], 0);
    let original = fs::read_to_string(p.instance()).unwrap();
    for conflict in [
        format!("{original}\n[cloud]\npublish = true\n"),
        format!("{original}\nallow_display_capture = true\n"),
        format!("{original}\ndisplay_grant = 'primary'\n"),
        original.replace("\"native\"", "\"fake\""),
    ] {
        fs::write(p.instance(), &conflict).unwrap();
        assert_eq!(p.run(&["--app", "other"], 7)["error"]["reason"], "COMPUTER_ACCESS_CONFLICT");
        assert_eq!(fs::read_to_string(p.instance()).unwrap(), conflict);
        assert!(!load_config(home).unwrap().mcp.allow_computer_use);
    }
}

#[test]
fn existing_mcp_grants_are_preserved_and_new_ones_are_scoped() {
    let p = Package::new();
    let file = p.profile.home.config_file();
    let broad = "schema_version = 1\nmcp = {allow_computer_use = true} # deliberately broad\n";
    fs::write(&file, broad).unwrap();
    assert!(p.run(&["--app", "notepad.exe"], 0)["mcpInstance"].is_null());
    assert_eq!(fs::read_to_string(&file).unwrap(), broad);
    p.run(&["--off"], 0);
    assert_eq!(p.run(&["--app", "notepad.exe"], 0)["mcpInstance"], "computer-use");
    assert!(fs::read_to_string(&file).unwrap().contains("# deliberately broad"));
    let scoped = "schema_version = 1\n[mcp]\nallow_computer_use = true\ncomputer_use_instance = 'other'\n";
    fs::write(&file, scoped).unwrap();
    assert_eq!(p.run(&["--app", "another"], 7)["error"]["reason"], "COMPUTER_ACCESS_CONFLICT");
    assert_eq!(fs::read_to_string(&file).unwrap(), scoped);
    assert_eq!(p.run(&[], 0)["allowedApps"], json!(["notepad.exe"]));
}

/// Exercise the CLI → daemon → bundled worker path. The only helper in
/// the private package returns synthetic permissions and never sees a desktop.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn daemon_reports_missing_native_permissions_and_applies_revocation() {
    use std::{
        os::unix::fs::PermissionsExt as _,
        process::Child,
        time::{Duration, Instant},
    };
    struct Daemon(Child);
    impl Drop for Daemon {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let p = Package::new();
    let helper = p.bundle.join("bin/portos-mac-backend");
    fs::write(
        &helper,
        r#"#!/bin/sh
cat >/dev/null
printf '%s\n' '{"available":true,"screen":true,"input":false}'
"#,
    )
    .unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
    let command = || {
        let mut cmd = Command::new(&p.cli);
        cmd.arg("--home").arg(p.profile.path()).stdin(Stdio::null());
        cmd
    };
    let file = p.profile.home.config_file();
    let broken_file = p.profile.home.instances_dir().join("broken.toml");
    let initial = fs::read_to_string(&file).unwrap().replace("allow_computer_use = false", "allow_computer_use = true");
    fs::write(&file, initial).unwrap();
    fs::write(&broken_file, "[").unwrap();
    let mut daemon = Daemon(command().arg("daemon").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let o = command().args(["--no-ephemeral", "--json", "status"]).output().unwrap();
        if serde_json::from_slice::<Value>(&o.stdout).is_ok_and(|v| v["starting"] == false) {
            break;
        }
        assert!(daemon.0.try_wait().unwrap().is_none() && Instant::now() < deadline, "daemon did not start");
    }
    let empty = p.run(&[], 0);
    assert_eq!(empty["savedMcpEnabled"], true);
    assert_eq!(empty["mcpEnabled"], false);
    assert!(empty["problem"].is_string());
    assert_eq!(p.run(&["--off"], 0)["savedMcpEnabled"], false);
    fs::remove_file(&broken_file).unwrap();
    let grant = p.run(&["--app", "com.apple.TextEdit"], 0);
    assert_eq!(grant["enabled"], true);
    assert_eq!(grant["capturePermission"], "granted", "{grant}");
    assert_eq!(grant["inputPermission"], "denied");
    assert_eq!(grant["ready"], false);
    let peer = portos_runtime::ipc::connect(&p.profile.home).await.unwrap().unwrap();
    let limit = Some(Duration::from_secs(10));
    peer.request("initialize", json!({"clientInfo":{"name":"test","version":"0"}}), limit).await.unwrap();
    let start = || {
        peer.request(
            "message/dispatch",
            json!({
                "target":"computer-use/computer", "origin":"mcp", "message":"computer-use/start-session", "body":{}
            }),
            limit,
        )
    };
    assert!(start().await.unwrap()["response"]["body"]["sessionId"].is_string());
    let open = fs::read_to_string(&file).unwrap();
    fs::write(&broken_file, "[").unwrap();
    let broken = p.run(&[], 0);
    assert!(broken["problem"].is_string());
    assert_eq!(broken["enabled"], true);
    let off = p.run(&["--off"], 0);
    assert_eq!(off["mcpEnabled"], false);
    assert_eq!(off["savedMcpEnabled"], false);
    assert_eq!(start().await.unwrap_err().into_rpc_error().kind(), Some("DENIED"));
    // An invalid snapshot can never reopen the gate. Show the discrepancy
    // rather than trusting only the saved flag on the next status check.
    fs::write(&file, open).unwrap();
    let stale = p.run(&[], 0);
    assert_eq!(stale["mcpEnabled"], false);
    assert_eq!(stale["savedMcpEnabled"], true);
    assert!(stale["problem"].as_str().unwrap().contains("off in the daemon"));
    assert_eq!(start().await.unwrap_err().into_rpc_error().kind(), Some("DENIED"));
    peer.close().await;
    assert!(command().arg("stop").output().unwrap().status.success());
    let deadline = Instant::now() + Duration::from_secs(20);
    while daemon.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "daemon did not stop");
        std::thread::yield_now();
    }
}

#[test]
fn an_idle_package_upgrade_preserves_the_app_grant_and_the_off_switch() {
    let p = Package::new();
    let home = &p.profile.home;
    let config = home.config_file();
    fs::write(&config, fs::read_to_string(&config).unwrap().replace("allow_unsigned = true", "allow_unsigned = false")).unwrap();
    assert_eq!(p.startup(0)["changed"], false);
    assert!(!p.instance().exists());
    assert_eq!(p.run(&["--app", "firefox"], 0)["enabled"], true);
    let settings = fs::read(p.instance()).unwrap();
    let installed = home.plugin_dir("computer-use", "0.1.0").join("build");
    for (build, enabled) in [("second", true), ("third", false)] {
        if !enabled {
            p.run(&["--off"], 0);
        }
        let grant = fs::read(&config).unwrap();
        fs::write(p.bundle.join("build"), build).unwrap();
        let owner = portos_runtime::HomeLock::try_acquire(home).unwrap();
        let problem = p.startup(1);
        assert_eq!(problem["error"]["reason"], "WIFEDIVE_SETUP_FAILED", "{problem}");
        assert!(problem["error"]["message"].as_str().unwrap().contains("daemon"));
        assert_ne!(fs::read_to_string(&installed).ok().as_deref(), Some(build));
        drop(owner);
        assert_eq!(p.startup(0)["changed"], true);
        assert_eq!(fs::read_to_string(&installed).unwrap(), build);
        assert_eq!(p.startup(0)["changed"], false);
        assert_eq!(fs::read(&config).unwrap(), grant);
        assert_eq!(fs::read(p.instance()).unwrap(), settings);
        let state = p.run(&[], 0);
        assert_eq!(state["enabled"], enabled, "{state}");
        assert_eq!(state["allowedApps"], json!(["firefox"]));
    }
}

#[test]
fn upgrades_leave_independent_or_modified_computer_releases_alone() {
    for kind in ["independent", "local edit", "signed", "moved"] {
        let mut p = Package::new();
        let home = &p.profile.home;
        if kind == "independent" {
            portos_config::install_plugin(home, &p.bundle, false).unwrap();
        }
        p.run(&["--app", "firefox"], 0);
        let copy = home.plugin_dir("computer-use", "0.1.0");
        if kind == "local edit" {
            fs::write(copy.join("notes"), "keep").unwrap();
        } else if kind == "signed" {
            fs::write(copy.join(portos_config::signing::SIGNATURE_FILE), "preserve even a damaged signature").unwrap();
        } else if kind == "moved" {
            // Ownership is tied to the CLI's canonical path. Windows can still
            // hold a just-exited executable open, so leave the first copy in place.
            (p.cli, p.bundle) = Package::copy_into(&p.profile.path().join("other"));
        }
        fs::write(p.bundle.join("build"), "new").unwrap();
        assert_eq!(p.startup(0)["changed"], false, "{kind}");
        assert!(!copy.join("build").exists(), "{kind}");
        if kind == "local edit" {
            assert_eq!(fs::read_to_string(copy.join("notes")).unwrap(), "keep");
        }
    }
}
