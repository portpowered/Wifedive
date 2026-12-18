//! Drift check (docs plan DOC0x): every key of the configuration model is
//! documented in `docs/reference/config.md`. Keys are found by serializing
//! the real model types, so a new field fails this test until documented.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

use portos_config::model::{InstanceFile, LifecycleMode, PluginManifest, PortosConfig, RestartPolicy};

fn reference() -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/reference/config.md")).unwrap()
}

/// Dotted key paths of a serialized value (tables recurse; other values are leaves).
fn keys(prefix: &str, value: &toml::Value, out: &mut Vec<String>) {
    let toml::Value::Table(table) = value else { return };
    for (k, v) in table {
        let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        match v {
            toml::Value::Table(t) if !t.is_empty() => keys(&path, v, out),
            _ => out.push(path),
        }
    }
}

fn documented_keys(value: &impl serde::Serialize) -> Vec<String> {
    let value = toml::Value::try_from(value).unwrap();
    let mut out = vec![];
    keys("", &value, &mut out);
    out
}

fn assert_documented(what: &str, keys: &[String]) {
    let doc = reference();
    let missing: Vec<_> = keys.iter().filter(|k| !doc.contains(&format!("| `{k}` |"))).collect();
    assert!(missing.is_empty(), "docs/reference/config.md is missing {what} keys: {missing:?}");
}

#[test]
fn every_portos_toml_key_is_documented() {
    // Optional sections are filled in so their keys serialize too.
    let config: PortosConfig =
        toml::from_str("schema_version = 1\n[runtimes.python]\n[update]\nurl = \"https://example.invalid/\"\n").unwrap();
    let keys = documented_keys(&config);
    assert!(keys.iter().any(|k| k == "runtimes.python.manager"), "{keys:?}");
    assert_documented("portos.toml", &keys);
}

#[test]
fn every_instance_key_and_lifecycle_value_is_documented() {
    let instance: InstanceFile = toml::from_str(
        "schema_version = 1\n[instance]\nid = \"a\"\nplugin = \"p\"\nversion = \"1\"\n[lifecycle]\nidle_timeout_seconds = 60\n",
    )
    .unwrap();
    assert_documented("instance", &documented_keys(&instance));
    let doc = reference();
    for mode in [LifecycleMode::Always, LifecycleMode::OnDemand, LifecycleMode::UserSession, LifecycleMode::Manual] {
        let name = toml::Value::try_from(mode).unwrap();
        assert!(doc.contains(&format!("`{}`", name.as_str().unwrap())), "lifecycle mode {name} is not documented");
    }
    for restart in [RestartPolicy::OnFailure, RestartPolicy::Never] {
        let name = toml::Value::try_from(restart).unwrap();
        assert!(doc.contains(&format!("`{}`", name.as_str().unwrap())), "restart policy {name} is not documented");
    }
}

#[test]
fn every_plugin_manifest_key_is_documented() {
    let manifest: PluginManifest = toml::from_str(
        r#"manifest_version = 1
artifacts = { "bin/x" = "sha256:00" }
[plugin]
id = "p"
version = "1"
name = "P"
[protocol]
minimum = 1
maximum = 1
transport = "stdio-jsonrpc"
[runtime]
kind = "native"
executable = "bin/x"
python = "3.13"
entrypoint = "m"
lockfile = "uv.lock"
[instance]
config_schema = "s.json"
[permissions]
secrets = ["token"]
"#,
    )
    .unwrap();
    let keys: Vec<String> =
        documented_keys(&manifest).into_iter().map(|k| if k.starts_with("artifacts.") { "artifacts".to_owned() } else { k }).collect();
    assert_documented("plugin.toml", &keys);
}

#[test]
fn computer_use_settings_are_documented() {
    let schema: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-computer-use/plugin/config.schema.json")).unwrap(),
    )
    .unwrap();
    let keys: Vec<String> = schema["properties"].as_object().unwrap().keys().cloned().collect();
    assert!(keys.len() >= 6, "{keys:?}");
    assert_documented("computer-use [config]", &keys);
}

#[test]
fn wifedive_settings_are_documented() {
    let schema: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-skydive/plugin/config.schema.json")).unwrap(),
    )
    .unwrap();
    let keys: Vec<String> = schema["properties"].as_object().unwrap().keys().cloned().collect();
    assert!(keys.len() >= 11, "{keys:?}");
    assert_documented("wifedive [config]", &keys);
}
