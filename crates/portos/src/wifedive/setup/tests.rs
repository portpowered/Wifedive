#![allow(clippy::unwrap_used)]

use portos_testkit::{TestHome, workspace_bin};
use serde_json::Value;

use super::*;

#[test]
fn a_verified_history_entry_upgrades_a_legacy_bundle_without_a_receipt() {
    let th = TestHome::new();
    let home = &th.home;
    let package = th.path().parent().unwrap().join("package");
    let bundle = package.join("plugins/wifedive");
    write_bundle(&bundle, "0.1.0");
    // The test harness is outside the package, so it validates the fixtures with a test key.
    let key = portos_config::signing::generate_key().unwrap();
    let public = portos_config::signing::sign(&bundle, &key).unwrap();
    let config = fs::read_to_string(home.config_file())
        .unwrap()
        .replace("allow_unsigned = true", "allow_unsigned = false")
        .replace("trusted_keys = []", &format!("trusted_keys = [{public:?}]"));
    fs::write(home.config_file(), &config).unwrap();
    assert!(!portos_config::load_config(home).unwrap().plugins.allow_unsigned);
    let installed = install_plugin(home, &bundle, false).unwrap().path;
    let settings = json!({"display":"off","analytics":false});
    let instance = create_instance(home, TARGET, TARGET, "0.1.0", &settings).unwrap();
    assert!(!home.wifedive_bundle_receipt("0.1.0").unwrap().exists());
    let before = fs::read_to_string(&instance).unwrap();
    let old_files = statement(&installed).unwrap();
    let verified_history = json!({"0.1.0": [old_files]}).to_string();
    write_bundle(&bundle, "0.1.1");
    copy_working_binary("portos-skydive-worker", &bundle.join("bin"));
    portos_config::signing::sign(&bundle, &key).unwrap();

    assert!(provision(home, &bundle, &verified_history).unwrap().0);
    assert_eq!(fs::read_to_string(instance).unwrap(), before.replace("0.1.0", "0.1.1"));
    assert!(statement(&installed).is_ok_and(|actual| actual == old_files));
    let receipt = fs::read_to_string(home.wifedive_bundle_receipt("0.1.1").unwrap()).unwrap();
    assert!(statement(&bundle).is_ok_and(|contents| contents == receipt));
    assert_eq!(fs::read_to_string(home.config_file()).unwrap(), config);
    assert_worker_loaded(&package, home);
}

#[test]
fn a_new_install_does_not_record_calls() {
    let th = TestHome::new();
    let home = &th.home;
    let bundle = th.path().parent().unwrap().join("package/plugins/wifedive");
    write_bundle(&bundle, "0.1.0");
    assert!(provision(home, &bundle, "{}").unwrap().0);
    let instance = current_instance(home).unwrap().unwrap();
    assert_eq!(instance.config.get("record"), Some(&toml::Value::Boolean(false)));
    // An upgrade keeps the saved choice (and the test above: an instance without one stays without).
    write_bundle(&bundle, "0.1.1");
    let history = json!({"0.1.0": [statement(&home.plugin_dir(TARGET, "0.1.0")).unwrap()]}).to_string();
    let path = find_instance(home, TARGET).unwrap().unwrap();
    fs::write(&path, fs::read_to_string(&path).unwrap().replace("record = false", "record = true")).unwrap();
    assert!(provision(home, &bundle, &history).unwrap().0);
    let instance = current_instance(home).unwrap().unwrap();
    assert_eq!((instance.instance.version.as_str(), instance.config.get("record")), ("0.1.1", Some(&toml::Value::Boolean(true))));
}

#[test]
fn a_rebuilt_droid_release_of_the_same_version_replaces_the_installed_copy() {
    let th = TestHome::new();
    let home = &th.home;
    let plugins = th.path().parent().unwrap().join("package/plugins");
    let (bundle, agent) = (plugins.join("wifedive"), plugins.join("agent"));
    assert!(!refresh_bundled_droid(home, &bundle), "no bundled droid");
    write_bundle(&agent, "0.1.0");
    let manifest = fs::read_to_string(agent.join("plugin.toml")).unwrap().replacen("id = \"wifedive\"", "id = \"agent\"", 1);
    fs::write(agent.join("plugin.toml"), manifest).unwrap();
    assert!(!refresh_bundled_droid(home, &bundle), "a droid that is not installed is left to its own setup");
    let installed = install_plugin(home, &agent, false).unwrap().path;
    assert!(!refresh_bundled_droid(home, &bundle), "the same files stay");

    let worker = agent.join("bin").join(format!("portos-skydive-worker{}", std::env::consts::EXE_SUFFIX));
    fs::write(&worker, "rebuilt").unwrap();
    assert!(refresh_bundled_droid(home, &bundle));
    assert_eq!(statement(&installed).unwrap(), statement(&agent).unwrap());
}

fn copy_working_binary(name: &str, dir: &Path) -> PathBuf {
    let dest = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    fs::copy(workspace_bin(name), &dest).unwrap();
    dest
}

fn assert_worker_loaded(package: &Path, home: &Home) {
    // Listing devices starts and shuts down a temporary runtime. Registering the route proves
    // the new worker loaded under signed-only policy without starting a call.
    let portos = copy_working_binary("portos", package);
    let output = std::process::Command::new(portos)
        .arg("--home")
        .arg(home.root())
        .args(["--json", "devices", "list"])
        .env("WIFEDIVE_NO_ANALYTICS", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "the signed-only home must start the upgraded worker");
    let devices: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        devices["routes"].as_array().unwrap().iter().any(|route| route["instanceId"] == TARGET && route["nativeId"] == TARGET),
        "the upgraded worker must register its Wifedive route"
    );
}

fn write_bundle(bundle: &Path, version: &str) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-skydive/plugin");
    let mut manifest = fs::read_to_string(source.join("plugin.toml")).unwrap().parse::<toml::Table>().unwrap();
    manifest.get_mut("plugin").unwrap().as_table_mut().unwrap().insert("version".into(), version.into());
    fs::create_dir_all(bundle.join("bin")).unwrap();
    fs::write(bundle.join("plugin.toml"), toml::to_string(&manifest).unwrap()).unwrap();
    fs::copy(source.join("config.schema.json"), bundle.join("config.schema.json")).unwrap();
    let worker = format!("portos-skydive-worker{}", std::env::consts::EXE_SUFFIX);
    fs::write(bundle.join("bin").join(worker), version).unwrap();
}
