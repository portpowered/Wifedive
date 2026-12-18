//! The Wifedive part of the Droid settings window: the display grant, the microphone, the shortcut, the usage
//! statistics choice, whether calls are recorded on this computer (`record`), whether a call shows the performance panel under the
//! droid (`performance_stats`) and how long an administrator prompt may pause a call
//! (`secure_desktop_wait_ms`, the one tuning key the Wifedive CX makes the person's to change; the
//! other Task 25 keys stay in the instance's file). Each is a setting of the `wifedive` instance;
//! they are checked field by field first, then saved together with one `portos instances update
//! wifedive --config` (the whole `[config]`, changed), which restarts the worker once.

use portos_config::Home;
use serde_json::{Map, Value, json};

use crate::portos::{Portos, Problem};
use crate::wifedive::{self, MAX_MICROPHONE_CHARS};

/// `secure_desktop_wait_ms`: its least, greatest and default value, as the plugin's schema says
/// (a test holds them to it).
pub const SECURE_DESKTOP_WAIT_MS: [u64; 3] = [1000, 600_000, 30_000];

/// The keys the window changes (and `understood`, the tick a new grant needs).
const KEYS: [&str; 7] = ["hotkey", "display", "microphone", "analytics", "secure_desktop_wait_ms", "record", "performance_stats"];

const DEFAULT_HOTKEY: &str = "ctrl+alt+w";
const SHORTCUT_UNKNOWN: &str = "Could not check whether Windows can register the shortcut. Try saving again.";

pub(crate) const FORGET_ARGS: &[&str] = &["--no-ephemeral", "--json", "wifedive", "forget-history", "--yes"];
pub(crate) const DELETE_ARGS: &[&str] = &["--no-ephemeral", "--json", "wifedive", "delete-data", "--yes"];

/// Ask the running worker once. Only refresh statistics, preserving any edits in the form.
#[must_use]
pub fn delete_data(portos: &dyn Portos) -> Value {
    remove(portos, DELETE_ARGS)
}

/// Keep the form, statistics and call list intact.
#[must_use]
pub fn forget_history(portos: &dyn Portos) -> Value {
    remove(portos, FORGET_ARGS)
}

fn remove(portos: &dyn Portos, args: &[&str]) -> Value {
    let _writer = wifedive::CONFIG_WRITER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let result = match portos.run(args) {
        Ok(output) if output.code == 0 => {
            let response = output.json();
            let removed = &response["removed"];
            if removed.as_array().is_some_and(|items| items.iter().all(Value::is_string)) {
                if args == FORGET_ARGS {
                    return json!({"deleteResult": {"removed": removed}});
                }
                let analytics = portos.run(&["--json", "wifedive", "analytics"]).ok().filter(|o| o.code == 0).map(|o| o.json());
                json!({"removed": removed, "analytics": analytics})
            } else {
                unknown_deletion()
            }
        }
        Ok(output) => deletion_failure(&output),
        Err(_) => unknown_deletion(),
    };
    json!({"deleteResult": result})
}

fn deletion_failure(output: &crate::portos::Output) -> Value {
    if output.code == 4 {
        return json!({"error": Problem::new("UNAVAILABLE", "SKYDIVE_NOT_CONFIGURED", "Start Port OS Wifedive first.").to_json()});
    }
    let error = output.stderr.lines().rev().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find_map(|v| v.get("error").cloned());
    if let Some(error) = error
        && output.code != i32::from(crate::portos::OUTCOME_UNKNOWN)
        && matches!(
            error["type"].as_str(),
            Some(
                "INVALID_PARAMS"
                    | "INVALID_CONFIG"
                    | "NOT_FOUND"
                    | "CONFLICT"
                    | "DENIED"
                    | "UNAVAILABLE"
                    | "UNSUPPORTED"
                    | "INCOMPATIBLE_PROTOCOL"
                    | "OVERLOADED"
            )
        )
        && error["message"].is_string()
    {
        return json!({"error": error});
    }
    unknown_deletion()
}

fn unknown_deletion() -> Value {
    let error = Problem::new(
        "OUTCOME_UNKNOWN",
        "SKYDIVE_DELETE_INCOMPLETE",
        "Deletion could not be confirmed. Some local data may remain. Check before trying again.",
    );
    json!({"error": error.to_json()})
}

fn saved_hotkey(value: &Value) -> &str {
    match value {
        Value::Bool(true) => DEFAULT_HOTKEY,
        Value::String(text) if !text.trim().is_empty() && !text.trim().eq_ignore_ascii_case("off") => text.trim(),
        _ => "off",
    }
}

/// The saved preference and current registration, read independently.
#[must_use]
pub fn hotkey_state(portos: &dyn Portos, home: &Home) -> Value {
    let config = wifedive::config(home).unwrap_or_default();
    hotkey_activation(portos, config.get("hotkey").unwrap_or(&Value::Null))
}

fn hotkey_activation(portos: &dyn Portos, choice: &Value) -> Value {
    let choice = saved_hotkey(choice).to_ascii_lowercase();
    if choice == "off" {
        return json!({"hotkey": choice, "hotkeyState": "off"});
    }
    let status = portos.run(&["--no-ephemeral", "--json", "wifedive", "status"]).ok().filter(|o| o.code == 0).map(|o| o.json());
    let status = status.as_ref().filter(|s| s["settings"]["hotkey"] == choice);
    let (state, error) = match status {
        Some(s) if s["hotkeyRegistration"] == "registered" => ("registered", Value::Null),
        Some(s) if s["hotkeyRegistration"] == "taken" => ("taken", s["hotkeyError"].clone()),
        Some(s) if s["hotkeyRegistration"] == "native_failure" => ("native_failure", s["hotkeyError"].clone()),
        _ => ("pending", Value::Null),
    };
    json!({"hotkey": choice, "hotkeyState": state, "hotkeyError": error})
}

/// The section's state: the setup steps' (`wifedive::state`) with `secure_desktop_wait_ms` (`null`
/// for the default) and its `limits`, or `null` with no `wifedive` instance.
#[must_use]
pub fn state(portos: &dyn Portos, home: &Home) -> Value {
    let mut state = wifedive::state(portos, home);
    if let Some(config) = wifedive::config(home)
        && let Some(map) = state.as_object_mut()
    {
        if let Value::Object(hotkey) = hotkey_activation(portos, config.get("hotkey").unwrap_or(&Value::Null)) {
            map.extend(hotkey);
        }
        let wait = config.get("secure_desktop_wait_ms").cloned().unwrap_or(Value::Null);
        map.insert("secure_desktop_wait_ms".into(), wait);
        map.insert("record".into(), json!(config.get("record") == Some(&json!(true))));
        map.insert("performance_stats".into(), json!(config.get("performance_stats") == Some(&json!(true))));
        map.insert("dataFolder".into(), json!(home.instance_data_dir("wifedive").display().to_string()));
        let [min, max, default] = SECURE_DESKTOP_WAIT_MS;
        map.insert("limits".into(), json!({"secure_desktop_wait_ms": {"min": min, "max": max, "default": default}}));
    }
    state
}

/// What is wrong with each change, by key (empty: all of them can be saved).
#[must_use]
pub fn check(changes: &Map<String, Value>) -> Map<String, Value> {
    let mut errors = Map::new();
    let understood = changes.get("understood") == Some(&json!(true));
    for (key, value) in changes {
        let problem = match key.as_str() {
            "understood" => None,
            "display" => wifedive::display_problem(value, understood),
            "microphone" => match value.as_str() {
                Some(name) if name.chars().count() <= MAX_MICROPHONE_CHARS => None,
                Some(_) => Some(format!("At most {MAX_MICROPHONE_CHARS} characters.")),
                None => Some("Choose a microphone.".to_owned()),
            },
            "analytics" | "record" | "performance_stats" => (!value.is_boolean()).then(|| "On or off.".to_owned()),
            "hotkey" => (!(value.is_string() || value.is_boolean())).then(|| "Enter a key chord or off.".to_owned()),
            "secure_desktop_wait_ms" => wait_problem(value),
            _ => Some("Not a wifedive setting.".to_owned()),
        };
        if let Some(problem) = problem {
            errors.insert(key.clone(), json!(problem));
        }
    }
    errors
}

/// Check the shortcut before either instance is changed, even on a multi-field Save.
pub(crate) fn hotkey_problem(portos: &dyn Portos, changes: &Map<String, Value>) -> Option<Value> {
    let choice = saved_hotkey(changes.get("hotkey")?);
    if choice == "off" {
        return None;
    }
    let body = json!({"check_hotkey": choice}).to_string();
    let result = portos.run(&["--no-ephemeral", "--json", "devices", "control", "wifedive", "wifedive", "get-status", "--body", &body]);
    let response = result.ok().filter(|o| o.code == 0).map_or(Value::Null, |o| o.json());
    let status = &response["response"]["body"];
    if status["hotkeyProbe"] == true {
        return None;
    }
    let error = &status["hotkeyError"];
    Some(if error["message"].is_string() { error.clone() } else { json!({"message": SHORTCUT_UNKNOWN}) })
}

fn wait_problem(value: &Value) -> Option<String> {
    let [min, max, _] = SECURE_DESKTOP_WAIT_MS;
    match value {
        Value::Null => None,
        v if v.as_u64().is_some_and(|n| (min..=max).contains(&n)) => None,
        _ => Some(format!("From {} to {} seconds.", min / 1000, max / 1000)),
    }
}

/// Saves `changes` (checked with [`check`] first): each key's new value, `null` for its default.
///
/// # Errors
/// `WIFEDIVE_NOT_SET_UP` with no instance, `WIFEDIVE_NOT_SAVED` when `portos` refuses them.
pub fn save(portos: &dyn Portos, home: &Home, changes: &Map<String, Value>) -> Result<(), Problem> {
    let mut config = wifedive::config(home).ok_or_else(wifedive::not_set_up)?;
    if let Some(Value::Bool(on)) = changes.get("analytics") {
        crate::usage::choosing(home, *on);
    }
    for key in KEYS {
        match changes.get(key) {
            Some(Value::Null) => drop(config.remove(key)),
            Some(value) => drop(config.insert(key.to_owned(), value.clone())),
            None => {}
        }
    }
    wifedive::save_config(portos, config)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::portos::Output;

    #[test]
    fn deletion_distinguishes_refusals_from_uncertain_outcomes() {
        for (code, kind, reason) in [
            (2, "INVALID_PARAMS", "SKYDIVE_DELETE_CONFIRM_REQUIRED"),
            (7, "NOT_FOUND", "NO_ROUTE"),
            (8, "DENIED", "LOCAL_ONLY"),
            (1, "UNAVAILABLE", "SKYDIVE_NOT_CONFIGURED"),
            (1, "INCOMPATIBLE_PROTOCOL", "VERSION_MISMATCH"),
        ] {
            let error = json!({"type":kind, "reason":reason, "message":"Check your settings."});
            let stderr = json!({"error":error}).to_string();
            assert_eq!(deletion_failure(&Output { code, stderr, ..Output::default() })["error"], error);
        }
        for stderr in [String::new(), json!({"error":{"type":"OUTCOME_UNKNOWN","reason":"WORKER_CRASHED"}}).to_string()] {
            assert_eq!(deletion_failure(&Output { code: 6, stderr, ..Output::default() })["error"]["type"], "OUTCOME_UNKNOWN");
        }
    }

    struct Recorder(RefCell<Vec<Vec<String>>>);

    impl Portos for Recorder {
        fn run(&self, args: &[&str]) -> std::io::Result<Output> {
            self.0.borrow_mut().push(args.iter().map(|a| (*a).to_owned()).collect());
            Ok(Output { code: 0, stdout: String::new(), stderr: String::new() })
        }
        fn start_daemon(&self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn an_occupied_hotkey_refuses_the_entire_save() {
        struct Busy;
        impl Portos for Busy {
            fn run(&self, args: &[&str]) -> std::io::Result<Output> {
                assert_eq!(args.last(), Some(&r#"{"check_hotkey":"ctrl+alt+w"}"#));
                let error = json!({"data":{"type":"CONFLICT","reason":"HOTKEY_IN_USE"},
                    "message":"Ctrl+Alt+W is in use by another program"});
                let stdout = json!({"response":{"body":{"hotkeyProbe":false,"hotkeyError":error}}}).to_string();
                Ok(Output { code: 0, stdout, stderr: String::new() })
            }
            fn start_daemon(&self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let changes = json!({"camera":true, "wifedive":{"hotkey":true, "microphone":"Headset"}});
        let result = crate::settings::save(&Busy, &Home::new(dir.path()), &crate::agents::Agents::new(None), changes.as_object().unwrap());
        assert_eq!(result["errors"], json!({"wifedive.hotkey":"Ctrl+Alt+W is in use by another program"}));
        assert_eq!(result["hotkeyError"]["data"]["reason"], "HOTKEY_IN_USE");
    }

    #[test]
    fn a_missing_probe_result_is_unknown() {
        let portos = Recorder(RefCell::new(vec![]));
        let changes = json!({"hotkey": "ctrl+alt+w"});
        assert_eq!(hotkey_problem(&portos, changes.as_object().unwrap()), Some(json!({"message": SHORTCUT_UNKNOWN})));
        assert_eq!(portos.0.borrow().len(), 1);
    }

    #[test]
    fn the_limits_are_the_plugins() {
        let schema: Value = serde_json::from_str(include_str!("../../portos-skydive/plugin/config.schema.json")).unwrap();
        assert_eq!(schema["properties"]["hotkey"], json!({"type": ["string", "boolean"], "default": "off"}));
        let key = &schema["properties"]["secure_desktop_wait_ms"];
        let [min, max, default] = SECURE_DESKTOP_WAIT_MS;
        assert_eq!((key["minimum"].as_u64(), key["maximum"].as_u64(), key["default"].as_u64()), (Some(min), Some(max), Some(default)));
        assert_eq!(schema["properties"]["microphone"]["maxLength"], json!(MAX_MICROPHONE_CHARS));
    }

    #[test]
    fn each_field_is_checked() {
        let changes = json!({"display": "primary", "microphone": "m".repeat(MAX_MICROPHONE_CHARS + 1), "analytics": "yes", "hotkey": 1,
            "secure_desktop_wait_ms": 999, "codex": 1, "record": "yes", "performance_stats": 1});
        let errors = check(changes.as_object().unwrap());
        assert_eq!(
            errors.keys().collect::<Vec<_>>(),
            ["analytics", "codex", "display", "hotkey", "microphone", "performance_stats", "record", "secure_desktop_wait_ms"]
        );
        assert!(errors["display"].as_str().unwrap().starts_with("Tick"), "{errors:?}");
        assert_eq!(errors["secure_desktop_wait_ms"], "From 1 to 600 seconds.");
        for display in [json!("monitor:"), json!("everything"), Value::Null, json!(1)] {
            let errors = check(json!({"display": display, "understood": true}).as_object().unwrap());
            assert_eq!(errors["display"], "Choose a display, or Off.", "{display}");
        }
        let fine = json!({"display": "monitor:DISPLAY2", "understood": true, "microphone": "", "analytics": false,
            "secure_desktop_wait_ms": null, "record": true, "performance_stats": false});
        assert!(check(fine.as_object().unwrap()).is_empty());
        assert!(check(json!({"display": "off"}).as_object().unwrap()).is_empty(), "revoking needs no tick");
    }

    #[test]
    fn saving_changes_the_config_once_and_null_is_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        std::fs::create_dir_all(home.instances_dir()).unwrap();
        let file = home.instances_dir().join("wifedive.toml");
        std::fs::write(&file, "[instance]\nid = \"wifedive\"\n[config]\ndisplay = \"off\"\nsecure_desktop_wait_ms = 5000\ntrace = true\n")
            .unwrap();
        let portos = Recorder(RefCell::new(vec![]));
        let changes = json!({"display": "primary", "understood": true, "analytics": false, "secure_desktop_wait_ms": null, "record": true,
            "performance_stats": true});
        save(&portos, &home, changes.as_object().unwrap()).unwrap();
        let runs = portos.0.borrow();
        assert_eq!(runs.len(), 1, "one update, one restart");
        assert_eq!(runs[0][..5], ["--json", "instances", "update", "wifedive", "--config"]);
        let saved: Value = serde_json::from_str(&runs[0][5]).unwrap();
        assert_eq!(saved, json!({"display": "primary", "analytics": false, "trace": true, "record": true, "performance_stats": true}));
        drop(runs);
        let state = state(&portos, &home);
        assert_eq!(state["record"], false, "not recorded until saved");
        assert_eq!(state["performance_stats"], false, "no performance panel until saved");
        assert_eq!(state["hotkey"], "off");
        assert_eq!(state["secure_desktop_wait_ms"], 5000);
        assert_eq!(state["limits"]["secure_desktop_wait_ms"], json!({"min": 1000, "max": 600_000, "default": 30_000}));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(super::state(&portos, &home), Value::Null);
    }
}
