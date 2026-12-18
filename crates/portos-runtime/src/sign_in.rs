//! The Codex sign-in file a Wifedive worker reads, resolved by the runtime: the plugin host clears
//! a worker's environment, so the worker never sees the daemon's `CODEX_HOME`.

use std::path::{Path, PathBuf};

use portos_config::{Home, model::InstanceSection};
use serde_json::{Map, Value};

/// The plugin whose instances are given `auth_file`.
const WIFEDIVE: &str = "wifedive";
/// The setting the worker reads its sign-in from.
const AUTH_FILE: &str = "auth_file";

/// The tray signs the user in through the droid's private Codex home. Pass its location even
/// before sign-in finishes so the worker can read the file on the first call without a restart.
pub(crate) fn bundled_codex_home(home: &Home, instance: &InstanceSection) -> Option<PathBuf> {
    (instance.id == WIFEDIVE && instance.plugin == WIFEDIVE && home.wifedive_bundle_receipt(&instance.version).is_some_and(|p| p.is_file()))
        .then(|| home.instance_data_dir("agent").join("codex"))
}

/// `config` as `plugin_id`'s worker is started with it: a Wifedive instance without `auth_file`
/// is given the tray's Codex home, or this process's `$CODEX_HOME`, or `~/.codex`.
/// Every other instance's settings are passed as they are.
pub(crate) fn start_config(plugin_id: &str, config: &Value, bundled_codex_home: Option<PathBuf>) -> Value {
    if plugin_id != WIFEDIVE {
        return config.clone();
    }
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let user_home = var(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    with_auth_file(config, bundled_codex_home.or_else(|| var("CODEX_HOME").map(absolute)), user_home)
}

/// `path` from this process's working directory: the worker's is its data directory, where a
/// relative `CODEX_HOME` would name another folder.
fn absolute(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

/// `config` with `auth_file` set from `codex_home` (else `user_home/.codex`) when it has none. A
/// path that is not Unicode is left out: the worker then looks for the file itself.
fn with_auth_file(config: &Value, codex_home: Option<PathBuf>, user_home: Option<PathBuf>) -> Value {
    let mut config = if config.is_null() { Value::Object(Map::new()) } else { config.clone() };
    let Some(settings) = config.as_object_mut() else { return config };
    if settings.get(AUTH_FILE).is_some_and(|v| !v.is_null()) {
        return config;
    }
    let file = codex_home.or_else(|| user_home.map(|h| h.join(".codex"))).map(|dir| dir.join("auth.json"));
    if let Some(path) = file.as_deref().and_then(Path::to_str) {
        settings.insert(AUTH_FILE.into(), Value::from(path));
    }
    config
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_provisioned_worker_reads_the_droids_sign_in_even_before_the_file_exists() {
        let th = portos_testkit::TestHome::new();
        let spec = InstanceSection { id: "wifedive".into(), plugin: "wifedive".into(), version: "0.1.1".into(), enabled: true };
        let receipt = th.home.wifedive_bundle_receipt(&spec.version).unwrap();
        assert!(bundled_codex_home(&th.home, &spec).is_none());
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::write(receipt, b"fixture").unwrap();
        let codex = bundled_codex_home(&th.home, &spec);
        let expected = th.home.instance_data_dir("agent").join("codex").join("auth.json");
        assert!(!expected.exists());
        assert_eq!(start_config("wifedive", &json!({}), codex.clone())[AUTH_FILE], json!(expected));
        assert_eq!(start_config("wifedive", &json!({"auth_file": "custom.json"}), codex)[AUTH_FILE], "custom.json");
    }

    #[test]
    fn a_wifedive_instance_is_given_the_codex_sign_in() {
        let (codex, user) = (Some(PathBuf::from("codex-home")), Some(PathBuf::from("user")));
        let given = |config: Value, codex: Option<PathBuf>, user: Option<PathBuf>| with_auth_file(&config, codex, user)[AUTH_FILE].clone();
        let file = |p: PathBuf| Value::from(p.to_str().unwrap());
        assert_eq!(given(json!({}), codex.clone(), user.clone()), file(Path::new("codex-home").join("auth.json")));
        assert_eq!(given(Value::Null, None, user.clone()), file(Path::new("user").join(".codex").join("auth.json")));
        assert_eq!(given(json!({"auth_file": "mine.json"}), codex.clone(), user), json!("mine.json"), "a setting wins");
        assert_eq!(given(json!({}), None, None), Value::Null, "nothing to give: the worker looks itself");
        let kept = with_auth_file(&json!({"endpoint": "http://127.0.0.1:9"}), codex, None);
        assert_eq!(kept["endpoint"], "http://127.0.0.1:9");
    }

    #[test]
    fn a_relative_codex_home_is_made_absolute() {
        let made = absolute(PathBuf::from("codex-home"));
        assert!(made.is_absolute(), "{}", made.display());
        assert_eq!(made, std::env::current_dir().unwrap().join("codex-home"));
    }

    #[test]
    fn other_plugins_get_their_settings_as_they_are() {
        let config = json!({"backend": "fake"});
        assert_eq!(start_config("computer-use", &config, None), config);
        assert_eq!(start_config("agent", &Value::Null, None), Value::Null);
    }
}
