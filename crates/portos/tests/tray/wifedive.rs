//! The tray's normal startup against a packaged layout, without a window or call.

use super::*;

fn with_wifedive(th: &TestHome) -> PathBuf {
    let bin = installation(th.path().parent().unwrap());
    std::fs::write(bin.join("README.md"), "Port OS test package").unwrap();
    let plugins = bin.join("plugins");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-skydive/plugin");
    let wifedive = plugins.join("wifedive");
    std::fs::create_dir_all(wifedive.join("bin")).unwrap();
    for file in ["plugin.toml", "config.schema.json"] {
        std::fs::copy(src.join(file), wifedive.join(file)).unwrap();
    }
    std::fs::copy(workspace_bin("portos-skydive-worker"), wifedive.join("bin").join(exe("portos-skydive-worker"))).unwrap();
    let agent = plugins.join("agent").join("bin");
    std::fs::copy(workspace_bin("portos-fake-codex"), agent.join(exe("codex"))).unwrap();
    // No avatar executable exists beside the agent worker in this fixture.
    bin
}

fn read_unsecret(file: &Path) -> String {
    let text = std::fs::read_to_string(file).unwrap();
    for secret in portos_testkit::skydive::FAKE_SECRETS {
        assert!(!text.contains(secret), "setup wrote secret material");
    }
    text
}

#[test]
fn a_fresh_tray_creates_both_instances_and_defaults_the_voice_once() {
    let th = TestHome::new();
    let bin = with_wifedive(&th);
    let portos = bin.join(exe("portos"));
    let tray = bin.join(exe("portos-tray"));
    let _stop = StopDaemon(&th);
    let (report, code) = check_with(&tray, th.path(), &[]);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(report["droid"]["instance"], "created");
    assert_eq!(report["droid"]["status"], "ready");
    let agent = th.home.instances_dir().join("agent.toml");
    let wifedive = th.home.instances_dir().join("wifedive.toml");
    let agent_text = read_unsecret(&agent);
    let wifedive_text = read_unsecret(&wifedive);
    assert!(agent_text.contains("voice = \"wifedive\""));
    assert!(!wifedive_text.contains("display"));
    let status = json_from(&portos, th.path(), &["wifedive", "status"]);
    assert_eq!(status["callState"], "idle");
    let voice_marker = th.home.state_dir().join("tray-wifedive-voice-default");
    assert_eq!(read_unsecret(&voice_marker), "done");
    read_unsecret(&th.home.wifedive_bundle_receipt("0.1.0").unwrap());

    let schema = th.home.plugin_dir("wifedive", "0.1.0").join("config.schema.json");
    let tracked = [&agent, &wifedive, &schema, &voice_marker];
    let times = tracked.map(|p| p.metadata().unwrap().modified().unwrap());
    let (report, code) = check_with(&tray, th.path(), &[]);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(report["daemon"], "running");
    assert_eq!(report["droid"]["instance"], "existing");
    assert_eq!(tracked.map(|p| p.metadata().unwrap().modified().unwrap()), times);
    assert_eq!(read_unsecret(&agent), agent_text);
    assert_eq!(read_unsecret(&wifedive), wifedive_text);
}

#[test]
fn a_retry_finishes_the_voice_default_after_provisioning_was_interrupted() {
    let th = TestHome::new();
    let bin = with_wifedive(&th);
    let portos = bin.join(exe("portos"));
    let pending = json_from(&portos, th.path(), &["wifedive", "setup-bundled"]);
    assert_eq!(pending["defaultVoice"], true);
    assert!(!th.home.instances_dir().join("agent.toml").is_file());
    let _stop = StopDaemon(&th);
    assert_eq!(check_with(&bin.join(exe("portos-tray")), th.path(), &[]).1, Some(0));
    assert!(read_unsecret(&th.home.instances_dir().join("agent.toml")).contains("voice = \"wifedive\""));
}

/// A direct-mode installation can switch voices without losing any of its settings.
#[test]
fn setup_accepts_the_direct_droid_config_before_and_after_selecting_wifedive() {
    use portos_agent::settings::{Settings, Voice};

    let th = TestHome::new();
    let bin = with_wifedive(&th);
    let portos = bin.join(exe("portos"));
    let bundled = bin.join("plugins/agent");
    json_from(&portos, th.path(), &["plugin", "install", "--from", bundled.to_str().unwrap()]);
    let schema: Value = serde_json::from_str(&read_unsecret(&bundled.join("config.schema.json"))).unwrap();
    let agent = th.home.instances_dir().join("agent.toml");
    let mut config = serde_json::json!({
        "voice_name": "juniper", "wake_engine": "off", "model": "gpt-6.1-terra",
        "codex_service_tier": "priority", "codex_reasoning_effort": "low",
        "direct_speech": true, "direct_screen": true, "character": "test-character", "portos_path": portos
    });
    assert_eq!(portos_config::validate_against_schema(&schema, &config), Vec::<String>::new());
    let direct = Settings::from_config(&config).unwrap();
    assert!(direct.direct() && direct.direct_screen);
    assert_eq!(direct.service_tier.as_deref(), Some("priority"));
    let instance = serde_json::json!({
        "schema_version": 1, "instance": {"id": "agent", "plugin": "agent", "version": "0.1.0"}, "config": config
    });
    std::fs::write(&agent, toml::to_string(&instance).unwrap()).unwrap();
    let _stop = StopDaemon(&th);
    let (_, code) = check_with(&bin.join(exe("portos-tray")), th.path(), &[]);
    assert_eq!(code, Some(0));
    let saved: Value = toml::from_str(&read_unsecret(&agent)).unwrap();
    config["voice"] = "wifedive".into();
    assert_eq!(saved["config"], config);
    assert_eq!(portos_config::validate_against_schema(&schema, &saved["config"]), Vec::<String>::new());
    let now = Settings::from_config(&saved["config"]).unwrap();
    assert_eq!(now.voice, Voice::Wifedive);
    assert!(!now.direct() && !now.voice.codex_call());
}

/// The owner's upgrade: an earlier build of the droid's release, under the same version, did not
/// know the wifedive voice. Setup brings in the bundled copy before defaulting the voice.
#[test]
fn an_upgrade_refreshes_a_stale_droid_release_before_defaulting_the_voice() {
    let th = TestHome::new();
    let bin = with_wifedive(&th);
    let portos = bin.join(exe("portos"));
    let bundled = bin.join("plugins/agent");
    json_from(&portos, th.path(), &["plugin", "install", "--from", bundled.to_str().unwrap()]);
    let stale = th.home.plugin_dir("agent", "0.1.0").join("config.schema.json");
    let schema = std::fs::read_to_string(&stale).unwrap();
    assert!(schema.contains("\"wifedive\", "), "the fixture schema lists the voice");
    std::fs::write(&stale, schema.replace("\"wifedive\", ", "")).unwrap();
    write_droid_instance(&th, &portos);
    let agent = th.home.instances_dir().join("agent.toml");
    std::fs::write(&agent, read_unsecret(&agent).replace("voice = \"off\"\n", "")).unwrap();
    let marker = th.home.state_dir().join("tray-wifedive-voice-default");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, "creating").unwrap();

    let _stop = StopDaemon(&th);
    let (report, code) = check_with(&bin.join(exe("portos-tray")), th.path(), &[]);
    assert_eq!(code, Some(0), "{report}");
    assert!(read_unsecret(&agent).contains("voice = \"wifedive\""));
    assert_eq!(read_unsecret(&marker), "done");
    let home_copy = portos_config::signing::statement(&th.home.plugin_dir("agent", "0.1.0")).unwrap();
    assert_eq!(home_copy, portos_config::signing::statement(&bundled).unwrap());
}

#[test]
fn the_tray_repins_a_signed_only_home_with_a_running_daemon() {
    let th = signed_only_home();
    let bin = with_wifedive(&th);
    let portos = bin.join(exe("portos"));
    let tray = bin.join(exe("portos-tray"));
    let bundled = bin.join("plugins/agent");
    json_from(&portos, th.path(), &["plugin", "install", "--from", bundled.to_str().unwrap()]);
    write_droid_instance(&th, &portos);
    let agent = th.home.instances_dir().join("agent.toml");
    let voice_choice = read_unsecret(&agent);
    let _stop = StopDaemon(&th);
    assert_eq!(check_with(&tray, th.path(), &[]).1, Some(0));
    assert_eq!(read_unsecret(&agent), voice_choice);
    let wifedive = th.home.instances_dir().join("wifedive.toml");
    json_from(&portos, th.path(), &["instances", "update", "wifedive", "--config", r#"{"display":"off","analytics":false}"#]);
    let before = read_unsecret(&wifedive);
    let list = json_from(&portos, th.path(), &["instances", "list"]);
    let old_revision = wifedive_instance(&list)["revision"].clone();
    let old = th.home.plugin_dir("wifedive", "0.1.0");
    let old_files = portos_config::signing::statement(&old).unwrap();
    bundle_version(&bin, "0.1.1");

    let (report, code) = check_with(&tray, th.path(), &[]);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(report["daemon"], "running");
    assert_eq!(read_unsecret(&agent), voice_choice);
    assert_eq!(read_unsecret(&wifedive), before.replace("0.1.0", "0.1.1"));
    assert_eq!(portos_config::signing::statement(&old).unwrap(), old_files);
    let list = json_from(&portos, th.path(), &["instances", "list"]);
    let instance = wifedive_instance(&list);
    assert_eq!(instance["status"], "ready");
    assert_eq!(instance["version"], "0.1.1");
    assert_ne!(instance["revision"], old_revision);
    let plugins = json_from(&portos, th.path(), &["plugin", "list"]);
    assert!(
        plugins["plugins"].as_array().unwrap().iter().any(|p| p["id"] == "wifedive" && p["version"] == "0.1.1" && p["trust"] == "bundled")
    );
}

fn bundle_version(bin: &Path, version: &str) {
    let manifest = bin.join("plugins/wifedive/plugin.toml");
    let mut doc: toml::Value = toml::from_str(&read_unsecret(&manifest)).unwrap();
    doc["plugin"]["version"] = version.into();
    std::fs::write(manifest, toml::to_string(&doc).unwrap()).unwrap();
}

fn wifedive_instance(list: &Value) -> &Value {
    list["instances"].as_array().unwrap().iter().find(|i| i["id"] == "wifedive").unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tray_retry_applies_the_new_pin_already_on_disk() {
    use portos_runtime::{LocalApi, Runtime, RuntimeDeps, ipc};
    use tokio_util::sync::CancellationToken;

    let th = TestHome::new();
    let bin = with_wifedive(&th);
    let portos = bin.join(exe("portos"));
    json_from(&portos, th.path(), &["wifedive", "setup-bundled"]);
    // The daemon's ordinary IPC and runtime, with no config watcher to race the tray.
    let rt = Runtime::open(th.home.clone(), RuntimeDeps::production(&th.home)).unwrap();
    rt.mark_serving();
    let initial = rt.reconcile(None).await;
    bundle_version(&bin, "0.1.1");
    let saved = json_from(&portos, th.path(), &["wifedive", "setup-bundled"]);
    let before = rt.instances().await;
    let stop = CancellationToken::new();
    let server = ipc::serve(&th.home, LocalApi::new(rt.clone(), stop.clone()), stop.clone()).unwrap();
    let home = th.path().to_owned();
    let retry = tokio::task::spawn_blocking(move || check_with(&bin.join(exe("portos-tray")), &home, &[])).await;
    let after = rt.instances().await;
    stop.cancel();
    server.await.unwrap();
    rt.shutdown().await;

    let installed = |instances: Vec<portos_runtime::InstanceInfo>| instances.into_iter().find(|i| i.id == "wifedive").unwrap();
    assert!(initial.unwrap().all_ok());
    assert_eq!(saved["version"], "0.1.1");
    assert!(read_unsecret(&th.home.instances_dir().join("wifedive.toml")).contains("version = \"0.1.1\""));
    let (old, new) = (installed(before), installed(after));
    assert_eq!((old.version.as_str(), old.status), ("0.1.0", portos_runtime::InstanceStatus::Ready));
    assert_eq!((new.version.as_str(), new.status), ("0.1.1", portos_runtime::InstanceStatus::Ready));
    assert_ne!(old.generation_id, new.generation_id);
    assert_eq!(retry.unwrap().1, Some(0));
}

#[test]
fn the_tray_preserves_a_development_pin_even_if_a_sidecar_matches() {
    let th = TestHome::new();
    let bin = with_wifedive(&th);
    let portos = bin.join(exe("portos"));
    let tray = bin.join(exe("portos-tray"));
    bundle_version(&bin, "0.0.9-dev");
    let bundled = bin.join("plugins/wifedive");
    json_from(&portos, th.path(), &["plugin", "install", "--from", bundled.to_str().unwrap()]);
    json_from(&portos, th.path(), &["instances", "create", "wifedive", "--plugin", "wifedive", "--version", "0.0.9-dev"]);
    assert!(!th.home.wifedive_bundle_receipt("0.0.9-dev").unwrap().exists());
    let installed = th.home.plugin_dir("wifedive", "0.0.9-dev");
    let statement = portos_config::signing::statement(&installed).unwrap();
    let forged = serde_json::json!({"0.0.9-dev": [statement]}).to_string();
    std::fs::write(bin.join("plugins/wifedive-history.json"), forged).unwrap();
    bundle_version(&bin, "0.1.1");
    let bundled = bin.join("plugins/agent");
    json_from(&portos, th.path(), &["plugin", "install", "--from", bundled.to_str().unwrap()]);
    write_droid_instance(&th, &portos);
    let agent = th.home.instances_dir().join("agent.toml");
    let absent = read_unsecret(&agent).replace("voice = \"off\"\n", "");
    std::fs::write(&agent, &absent).unwrap();
    let _stop = StopDaemon(&th);
    for _ in 0..2 {
        assert_eq!(check_with(&tray, th.path(), &[]).1, Some(0));
        assert_eq!(read_unsecret(&agent), absent);
        assert!(read_unsecret(&th.home.instances_dir().join("wifedive.toml")).contains("0.0.9-dev"));
        assert!(!th.home.plugin_dir("wifedive", "0.1.1").exists());
    }
}

#[test]
fn resetting_the_voice_keeps_it_unset_on_later_starts() {
    let th = TestHome::new();
    let bin = with_wifedive(&th);
    let portos = bin.join(exe("portos"));
    let tray = bin.join(exe("portos-tray"));
    let _stop = StopDaemon(&th);
    assert_eq!(check_with(&tray, th.path(), &[]).1, Some(0));
    json_from(&portos, th.path(), &["agent", "settings", "set", "voice="]);
    assert_eq!(check_with(&tray, th.path(), &[]).1, Some(0));
    assert!(!read_unsecret(&th.home.instances_dir().join("agent.toml")).contains("voice ="));
}

#[test]
#[cfg_attr(not(debug_assertions), ignore = "fake sign-in is debug-only")]
fn sign_in_hands_credentials_to_the_already_running_wifedive_worker() {
    use portos_testkit::{
        SignallingTap,
        skydive::{FakeSkydive, Script},
    };

    let th = TestHome::new();
    let bin = with_wifedive(&th);
    let portos = bin.join(exe("portos"));
    let tray = bin.join(exe("portos-tray"));
    let fake = FakeSkydive::start(Script::input_text());
    let tap = SignallingTap::start(&fake.endpoint());
    json_from(&portos, th.path(), &["wifedive", "setup-bundled"]);
    let config = serde_json::json!({"display":"primary", "endpoint":tap.endpoint()}).to_string();
    json_from(&portos, th.path(), &["instances", "update", "wifedive", "--config", &config]);
    let codex = th.home.instance_data_dir("agent").join("codex");
    std::fs::create_dir_all(&codex).unwrap();
    let pending = codex.join("fake-login-pending");
    std::fs::write(&pending, b"").unwrap();
    let daemon = StopDaemon(&th);
    assert_eq!(check_with(&tray, th.path(), &[]).1, Some(0));
    let mut page = PageEvents::open(&th);
    let frame = page.next_where(|f| f["login"].is_object());
    assert_eq!(frame["state"], "setup");
    assert!(!codex.join("auth.json").exists());
    let list = json_from(&portos, th.path(), &["instances", "list"]);
    let generation = &wifedive_instance(&list)["generationId"];
    assert!(generation.is_string());
    std::fs::remove_file(pending).unwrap();
    let frame = page.next_where(|f| f["state"] == "idle");
    assert!(frame["login"].is_null());
    assert!(codex.join("auth.json").is_file());
    json_from(&portos, th.path(), &["wifedive", "say", "fixture call"]);
    assert!(tap.used_fake_credentials(), "the worker did not send fixture credentials to the loopback server");
    assert_eq!(json_from(&portos, th.path(), &["wifedive", "status"])["callState"], "open");
    json_from(&portos, th.path(), &["wifedive", "stop"]);
    assert_eq!(wifedive_instance(&json_from(&portos, th.path(), &["instances", "list"]))["generationId"], generation.clone());
    read_unsecret(&codex.join("requests.log"));
    read_unsecret(&th.home.instances_dir().join("wifedive.toml"));
    drop(daemon);
    let ice = tap.ice_credentials(true);
    let log = read_unsecret(&th.home.logs_dir().join("daemon.log"));
    for secret in ice {
        assert!(!log.contains(&secret), "the daemon log contains an ICE credential");
    }
}

#[test]
fn an_incomplete_bundle_returns_a_typed_setup_error() {
    let th = TestHome::new();
    let bin = with_wifedive(&th);
    std::fs::remove_file(bin.join("plugins/wifedive/plugin.toml")).unwrap();
    let tray = bin.join(exe("portos-tray"));
    let _stop = StopDaemon(&th);
    let (report, code) = check_with(&tray, th.path(), &[]);
    assert_eq!(code, Some(1));
    assert_eq!(report["error"]["type"], "UNAVAILABLE");
    assert_eq!(report["error"]["reason"], "WIFEDIVE_SETUP_FAILED");
    assert!(!th.home.instances_dir().join("wifedive.toml").exists());
}

#[cfg(windows)]
#[test]
fn a_windows_package_requires_the_wifedive_bundle() {
    let th = TestHome::new();
    let bin = installation(th.path().parent().unwrap());
    std::fs::write(bin.join("README.md"), "Port OS test package").unwrap();
    let (report, code) = check_with(&bin.join(exe("portos-tray")), th.path(), &[]);
    assert_eq!(code, Some(1));
    assert_eq!(report["error"]["reason"], "WIFEDIVE_SETUP_FAILED");
    assert_eq!(run(th.path(), &["--no-ephemeral", "status"]).status.code(), Some(4));
}

#[test]
fn a_worker_that_cannot_launch_keeps_tray_startup_from_succeeding() {
    let th = TestHome::new();
    let bin = with_wifedive(&th);
    std::fs::write(bin.join("plugins/wifedive/bin").join(exe("portos-skydive-worker")), b"invalid executable").unwrap();
    let _stop = StopDaemon(&th);
    let (report, code) = check_with(&bin.join(exe("portos-tray")), th.path(), &[]);
    assert_eq!(code, Some(1));
    assert_eq!(report["error"]["reason"], "WIFEDIVE_SETUP_FAILED");
    assert_eq!(report["daemon"], "started");
}

/// A rebuilt installer keeps the version (a dev MSI is always 0.1.0). Once the daemon has stopped,
/// setup replaces the copy it recorded itself instead of failing every upgrade.
#[test]
fn a_rebuilt_bundle_replaces_its_own_recorded_release_while_no_daemon_runs() {
    let th = signed_only_home();
    let bin = with_wifedive(&th);
    let tray = bin.join(exe("portos-tray"));
    let _stop = StopDaemon(&th);
    assert_eq!(check_with(&tray, th.path(), &[]).1, Some(0));
    drop(StopDaemon(&th));
    let old = th.home.plugin_dir("wifedive", "0.1.0");
    let before = portos_config::signing::statement(&old).unwrap();
    let schema = bin.join("plugins/wifedive/config.schema.json");
    std::fs::write(&schema, format!("{}\n", read_unsecret(&schema))).unwrap();
    let (report, code) = check_with(&tray, th.path(), &[]);
    assert_eq!(code, Some(0), "{report}");
    let after = portos_config::signing::statement(&old).unwrap();
    assert_ne!(after, before);
    assert_eq!(after, portos_config::signing::statement(&bin.join("plugins/wifedive")).unwrap());
}

#[test]
fn a_changed_bundle_cannot_replace_a_running_release_at_the_same_version() {
    let th = signed_only_home();
    let bin = with_wifedive(&th);
    let tray = bin.join(exe("portos-tray"));
    let _stop = StopDaemon(&th);
    assert_eq!(check_with(&tray, th.path(), &[]).1, Some(0));
    let old = th.home.plugin_dir("wifedive", "0.1.0");
    let before = portos_config::signing::statement(&old).unwrap();
    let schema = bin.join("plugins/wifedive/config.schema.json");
    std::fs::write(&schema, format!("{}\n", read_unsecret(&schema))).unwrap();
    let (report, code) = check_with(&tray, th.path(), &[]);
    assert_eq!(code, Some(1));
    assert_eq!(report["error"]["reason"], "WIFEDIVE_SETUP_FAILED");
    assert_eq!(portos_config::signing::statement(&old).unwrap(), before);
}
