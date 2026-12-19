//! The Codex sign-in file a Wifedive worker reads, resolved by the runtime: the plugin host clears
//! a worker's environment but `CODEX_HOME`, which the Wifedive worker does not read.

use std::path::{Path, PathBuf};

use portos_config::{Home, model::InstanceSection};
use serde_json::{Map, Value};

/// The plugin whose instances are given `auth_file`.
const WIFEDIVE: &str = "wifedive";
/// The setting the worker reads its sign-in from.
const AUTH_FILE: &str = "auth_file";

/// The tray signs the user in through the droid's private Codex home when they have no Codex
/// sign-in of their own ([`codex_home_for_calls`]).
pub(crate) fn bundled_codex_home(home: &Home, instance: &InstanceSection) -> Option<PathBuf> {
    (instance.id == WIFEDIVE && instance.plugin == WIFEDIVE && home.wifedive_bundle_receipt(&instance.version).is_some_and(|p| p.is_file()))
        .then(|| home.instance_data_dir("agent").join("codex"))
}

/// `config` as `plugin_id`'s worker is started with it: a Wifedive instance without `auth_file`
/// is given the person's own Codex sign-in (this process's `$CODEX_HOME`, or `~/.codex`) when
/// they have one, else the tray's Codex home, else their own Codex home's file all the same.
/// Every other instance's settings are passed as they are.
pub(crate) fn start_config(plugin_id: &str, config: &Value, bundled_codex_home: Option<PathBuf>) -> Value {
    if plugin_id != WIFEDIVE {
        return config.clone();
    }
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let user_home = var(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let own = var("CODEX_HOME").map(absolute).or_else(|| user_home.map(|h| h.join(".codex")));
    with_auth_file(config, codex_home_for_calls(own, bundled_codex_home))
}

/// Where a call's sign-in is read: the person's own Codex home when they are signed in there, so
/// someone who already uses Codex is never asked to sign in again; else the tray's, which its
/// setup signs in to (named even before that file exists, so the first call needs no restart).
fn codex_home_for_calls(own: Option<PathBuf>, bundled: Option<PathBuf>) -> Option<PathBuf> {
    match own {
        Some(own) if own.join("auth.json").is_file() => Some(own),
        own => bundled.or(own),
    }
}

/// `path` from this process's working directory: the worker's is its data directory, where a
/// relative `CODEX_HOME` would name another folder.
fn absolute(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

/// `config` with `auth_file` set to `codex_home`'s `auth.json` when it has none. A path that is
/// not Unicode is left out: the worker then looks for the file itself.
fn with_auth_file(config: &Value, codex_home: Option<PathBuf>) -> Value {
    let mut config = if config.is_null() { Value::Object(Map::new()) } else { config.clone() };
    let Some(settings) = config.as_object_mut() else { return config };
    if settings.get(AUTH_FILE).is_some_and(|v| !v.is_null()) {
        return config;
    }
    if let Some(path) = codex_home.map(|dir| dir.join("auth.json")).as_deref().and_then(Path::to_str) {
        settings.insert(AUTH_FILE.into(), Value::from(path));
    }
    config
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn without_their_own_sign_in_the_worker_reads_the_droids_even_before_the_file_exists() {
        let th = portos_testkit::TestHome::new();
        let spec = InstanceSection { id: "wifedive".into(), plugin: "wifedive".into(), version: "0.1.1".into(), enabled: true };
        let receipt = th.home.wifedive_bundle_receipt(&spec.version).unwrap();
        assert!(bundled_codex_home(&th.home, &spec).is_none());
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::write(receipt, b"fixture").unwrap();
        let codex = bundled_codex_home(&th.home, &spec);
        let expected = th.home.instance_data_dir("agent").join("codex").join("auth.json");
        assert!(!expected.exists());
        // Someone without a Codex sign-in of their own: the tray's file, named before it exists.
        let unsigned = Some(th.home.root().join("no-codex"));
        assert_eq!(with_auth_file(&json!({}), codex_home_for_calls(unsigned, codex))[AUTH_FILE], json!(expected));
    }

    #[test]
    fn a_wifedive_instance_is_given_the_codex_sign_in() {
        let codex = Some(PathBuf::from("codex-home"));
        let given = |config: Value, codex: Option<PathBuf>| with_auth_file(&config, codex)[AUTH_FILE].clone();
        assert_eq!(given(json!({}), codex.clone()), Value::from(Path::new("codex-home").join("auth.json").to_str().unwrap()));
        assert_eq!(given(json!({"auth_file": "mine.json"}), codex.clone()), json!("mine.json"), "a setting wins");
        assert_eq!(given(json!({}), None), Value::Null, "nothing to give: the worker looks itself");
        let kept = with_auth_file(&json!({"endpoint": "http://127.0.0.1:9"}), codex);
        assert_eq!(kept["endpoint"], "http://127.0.0.1:9");
    }

    #[test]
    fn calls_use_the_persons_own_codex_sign_in_when_they_have_one() {
        let th = portos_testkit::TestHome::new();
        let own = th.home.root().join("own-codex");
        let tray = th.home.root().join("tray-codex");
        assert_eq!(codex_home_for_calls(Some(own.clone()), Some(tray.clone())), Some(tray.clone()), "not signed in: the tray's");
        assert_eq!(codex_home_for_calls(Some(own.clone()), None), Some(own.clone()), "no tray: their own place all the same");
        assert_eq!(codex_home_for_calls(None, None), None);
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("auth.json"), b"{}").unwrap();
        assert_eq!(codex_home_for_calls(Some(own.clone()), Some(tray)), Some(own), "signed in: theirs, no second sign-in");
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
