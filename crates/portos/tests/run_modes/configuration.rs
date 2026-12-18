use super::*;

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
    // `--body-file -`: the body from standard input, never on the command line.
    for (input, code) in [("{}", Some(0)), ("{", Some(2))] {
        let mut child = portos(h)
            .args(["devices", "control", "more/kitchen", "power", "turn-off", "--body-file", "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), input.as_bytes()).unwrap();
        assert_eq!(child.wait().unwrap().code(), code, "{input}");
    }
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

    // The default admits this release. A home that disables unsigned
    // plugins also rejects signatures from keys it does not trust.
    assert!(run(&h, &["config", "validate"]).status.success());
    let config_file = config.join("portos.toml");
    let toml = std::fs::read_to_string(&config_file).unwrap().replace("allow_unsigned = true", "allow_unsigned = false");
    std::fs::write(&config_file, &toml).unwrap();
    let o = run(&h, &["config", "validate"]);
    assert_eq!(o.status.code(), Some(3));
    assert!(stderr(&o).contains("is signed by") || stdout(&o).contains("is signed by"));

    std::fs::write(&config_file, toml.replace("trusted_keys = []", &format!("trusted_keys = [{public:?}]"))).unwrap();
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
