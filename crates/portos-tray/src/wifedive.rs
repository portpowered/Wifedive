//! The Wifedive steps of the setup page (Wifedive CX §3.1 steps 4 to 7). Practice
//! status uses the setup command queue. Setup and Droid settings share the following choices:
//! the microphone, the display grant and usage statistics.
//! Each is a setting of the `wifedive` instance, read from its file and saved with `portos
//! instances update wifedive --set`, which restarts the worker
//! with it; the statistics choice goes through `portos wifedive analytics on|off`, the seam the
//! sender (wire Task 26b) reads. The page tests the microphone itself (its picker, level meter,
//! test sound and echo check run in the page); the tray only stores the one picked.
//!
//! With no `wifedive` instance the page state is `null` and the page shows the camera step instead.

use std::path::PathBuf;
use std::sync::Mutex;

use portos_config::Home;
use serde_json::{Map, Value, json};

/// Setup and Droid Settings share this writer. Hold it from the config read
/// through the CLI's commit, including a Settings rollback.
pub(crate) static CONFIG_WRITER: Mutex<()> = Mutex::new(());

#[cfg(test)]
#[path = "wifedive/setup_writes.rs"]
mod setup_writes;

use crate::portos::{EXIT_OUTCOME_UNKNOWN, Output, Portos, Problem, setup_outcome_unknown};

/// The Wifedive plugin's instance, by its usual ID.
pub const INSTANCE: &str = "wifedive";
/// The longest microphone name the plugin takes (its schema's `maxLength`).
pub const MAX_MICROPHONE_CHARS: usize = 256;

/// What usage statistics send, and how to turn them off: the page "See exactly what is sent"
/// opens (the page names no address).
pub const STATISTICS_PAGE: &str = "https://github.com/portpowered/portos-wifedive/blob/main/docs/guides/cli.md#usage-statistics";
/// Windows' microphone privacy settings (CX A1, Open settings).
pub const MICROPHONE_SETTINGS: &str = "ms-settings:privacy-microphone";

/// Opens [`MICROPHONE_SETTINGS`] (Windows; nothing elsewhere). A fixed address: the page names none.
pub fn open_microphone_settings() {
    #[cfg(windows)]
    if let Ok(mut child) = std::process::Command::new("explorer.exe").arg(MICROPHONE_SETTINGS).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// What the page asks of the Wifedive steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The state again (`{"cmd": "wifedive"}`).
    Refresh,
    /// Read-only poll while the person tries the droid.
    Practice,
    /// Grant `display` (`"primary"`, `"monitor:<name>"`, or `"off"` to revoke), once the person has
    /// ticked "I understand..." (`understood`; revoking needs no tick).
    Display { display: String, understood: bool },
    /// Use the microphone of this Windows name; empty: the default communications microphone.
    Microphone(String),
    /// Usage statistics on or off.
    Analytics(bool),
}

impl Change {
    /// Parse a setup request. The page cannot supply a sign-in path or a command line.
    #[must_use]
    pub fn parse(msg: &Value) -> Option<Self> {
        Some(match msg["cmd"].as_str()? {
            "wifedive" => Self::Refresh,
            "practice-status" => Self::Practice,
            "grant-display" => Self::Display { display: msg["display"].as_str()?.to_owned(), understood: msg["understood"] == true },
            "microphone" => Self::Microphone(msg["name"].as_str()?.to_owned()),
            "analytics" => Self::Analytics(msg["on"].as_bool()?),
            _ => return None,
        })
    }
}

fn instance_file(home: &Home) -> PathBuf {
    home.instances_dir().join(format!("{INSTANCE}.toml"))
}

/// The instance's `[config]` (`{}` when it has none), or `None` when there is no instance.
#[must_use]
pub fn config(home: &Home) -> Option<Map<String, Value>> {
    let text = std::fs::read_to_string(instance_file(home)).ok()?;
    let table: toml::Table = toml::from_str(&text).ok()?;
    match serde_json::to_value(table.get("config").cloned().unwrap_or(toml::Value::Table(toml::Table::new()))).ok()? {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

/// The page state of the Wifedive steps: `null` without an instance, else `{display, microphone,
/// analytics: {analytics, enabled, offBy}, displays: [...]}`. `display` is the setting as written
/// (`null` when the instance has none yet); `displays` is what `portos wifedive displays` lists
/// (empty when the worker does not answer: the page then offers the primary display alone).
#[must_use]
pub fn state(portos: &dyn Portos, home: &Home) -> Value {
    let Some(config) = config(home) else { return Value::Null };
    let analytics = portos
        .run(&["--json", "wifedive", "analytics"])
        .ok()
        .filter(|o| o.code == 0)
        .map(|o| o.json())
        .filter(Value::is_object)
        .unwrap_or_else(|| {
            let on = config.get("analytics").and_then(Value::as_bool).unwrap_or(true);
            json!({"analytics": on, "enabled": on, "offBy": null})
        });
    let displays = portos
        .run(&["--json", "wifedive", "displays"])
        .ok()
        .filter(|o| o.code == 0)
        .map(|o| o.json()["displays"].clone())
        .filter(Value::is_array)
        .unwrap_or_else(|| json!([]));
    json!({
        "display": config.get("display").cloned().unwrap_or(Value::Null),
        "microphone": config.get("microphone").and_then(Value::as_str).unwrap_or(""),
        "analytics": analytics,
        "displays": displays,
    })
}

/// Settings changes return a new snapshot and a typed error or null. Practice
/// returns only the call status and leaves settings alone.
#[must_use]
pub fn apply(portos: &dyn Portos, home: &Home, change: &Change) -> Value {
    match change {
        Change::Refresh => return json!({"wifedive": state(portos, home)}),
        Change::Practice => return practice(portos),
        _ => {}
    }
    let error = {
        #[cfg(test)]
        setup_writes::at_writer();
        let _writer = CONFIG_WRITER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        save(portos, home, change).err().map(|p| p.to_json())
    };
    json!({"wifedive": state(portos, home), "wifediveError": error})
}

// Project just the counters and phase. Never forward the raw CLI output to the page.
fn practice(portos: &dyn Portos) -> Value {
    let status = portos.run(&["--json", "wifedive", "status"]).ok().filter(|o| o.code == 0).map_or(Value::Null, |o| o.json());
    match (status["callState"].as_str(), status["callsStarted"].as_u64(), status["inkDrawn"].as_u64()) {
        (Some(phase @ ("idle" | "connecting" | "open" | "closing")), Some(calls), Some(ink)) => {
            json!({"practice": {"callState": phase, "callsStarted": calls, "inkDrawn": ink}})
        }
        _ => json!({"wifediveError": Problem::new("UNAVAILABLE", "WIFEDIVE_UNREACHABLE", "Could not check the call.").to_json()}),
    }
}

/// [`apply`], the answer carrying the page's save id back as `save` (when it sent one), so the
/// page counts only the answer to the save it waits for.
#[must_use]
pub fn answer(portos: &dyn Portos, home: &Home, change: &Change, save: Option<String>) -> Value {
    let mut state = apply(portos, home, change);
    if let Some(save) = save {
        state["save"] = json!(save);
    }
    state
}

/// What is wrong with a `display` change: `None` when it can be saved. A display is one of
/// `"off"`, `"primary"` or `"monitor:<name>"`, and anything but `"off"` needs the tick
/// (`understood`). `null` is refused: an absent setting is off, so a grant is always written, and
/// only with the tick (Wifedive CX §3.1 step 5).
#[must_use]
pub(crate) fn display_problem(value: &Value, understood: bool) -> Option<String> {
    let Some(display) = value.as_str() else { return Some(NO_DISPLAY.to_owned()) };
    let named = display.strip_prefix("monitor:").is_some_and(|name| !name.is_empty());
    if display != "off" && display != "primary" && !named {
        return Some(NO_DISPLAY.to_owned());
    }
    (display != "off" && !understood).then(|| "Tick \"I understand that it can click and type anywhere on this display\" first.".to_owned())
}

/// A display change that names no display.
const NO_DISPLAY: &str = "Choose a display, or Off.";

fn save(portos: &dyn Portos, home: &Home, change: &Change) -> Result<(), Problem> {
    match change {
        Change::Refresh | Change::Practice => Ok(()),
        Change::Display { display, understood } => {
            match display_problem(&json!(display), *understood) {
                None => {}
                Some(p) if p == NO_DISPLAY => return Err(Problem::new("INVALID_PARAMS", "WIFEDIVE_NOT_SAVED", "choose a display, or off")),
                Some(_) => {
                    return Err(Problem::new(
                        "INVALID_PARAMS",
                        "DISPLAY_NOT_CONFIRMED",
                        "tick \"I understand that it can click and type anywhere on this display\" first",
                    ));
                }
            }
            patch_config(portos, home, &json!({"display": display}))
        }
        Change::Microphone(name) => {
            if name.chars().count() > MAX_MICROPHONE_CHARS {
                return Err(Problem::new("INVALID_CONFIG", "WIFEDIVE_NOT_SAVED", "that microphone's name is too long to save"));
            }
            patch_config(portos, home, &json!({"microphone": name}))
        }
        Change::Analytics(on) => {
            config(home).ok_or_else(not_set_up)?;
            let o = portos.run(&["--json", "wifedive", "analytics", if *on { "on" } else { "off" }]).map_err(cannot_run)?;
            save_result(&o, "the usage statistics choice")
        }
    }
}

/// Patch the setup step's setting through the instance edit lock.
fn patch_config(portos: &dyn Portos, home: &Home, set: &Value) -> Result<(), Problem> {
    config(home).ok_or_else(not_set_up)?;
    write_config(portos, "--set", set)
}

/// Saves `config` as the instance's whole `[config]`.
pub(crate) fn save_config(portos: &dyn Portos, config: Map<String, Value>) -> Result<(), Problem> {
    write_config(portos, "--config", &Value::Object(config))
}

fn write_config(portos: &dyn Portos, option: &str, config: &Value) -> Result<(), Problem> {
    let json = config.to_string();
    let o = portos.run(&["--json", "instances", "update", INSTANCE, option, &json]).map_err(cannot_run)?;
    save_result(&o, "the wifedive setting")
}

fn save_result(output: &Output, what: &str) -> Result<(), Problem> {
    match output.code {
        0 => Ok(()),
        EXIT_OUTCOME_UNKNOWN => {
            Err(setup_outcome_unknown(format!("Could not confirm {what}. Check the current setting before trying again.")))
        }
        _ => Err(not_saved(what, &output.message())),
    }
}

pub(crate) fn not_set_up() -> Problem {
    Problem::new(
        "UNAVAILABLE",
        "WIFEDIVE_NOT_SET_UP",
        "wifedive is not set up: there is no wifedive instance (see `portos instances list`)",
    )
}

#[allow(clippy::needless_pass_by_value)] // used with `map_err`
fn cannot_run(e: std::io::Error) -> Problem {
    Problem::new("UNAVAILABLE", "PORTOS_FAILED", format!("cannot run portos: {e}"))
}

fn not_saved(what: &str, detail: &str) -> Problem {
    Problem::new("INVALID_CONFIG", "WIFEDIVE_NOT_SAVED", format!("{what} was not saved: {detail}"))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::portos::Output;

    /// Records each `portos` run and answers with `code`.
    struct Recorder(RefCell<Vec<Vec<String>>>, i32);

    impl Portos for Recorder {
        fn run(&self, args: &[&str]) -> std::io::Result<Output> {
            self.0.borrow_mut().push(args.iter().map(|a| (*a).to_owned()).collect());
            Ok(Output { code: self.1, stdout: String::new(), stderr: "error: refused".into() })
        }
        fn start_daemon(&self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn home(config: Option<&str>) -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        if let Some(config) = config {
            std::fs::create_dir_all(home.instances_dir()).unwrap();
            std::fs::write(instance_file(&home), format!("[instance]\nid = \"wifedive\"\n\n[config]\n{config}")).unwrap();
        }
        (dir, home)
    }

    #[test]
    fn page_messages() {
        let parse = |s: &str| Change::parse(&serde_json::from_str(s).unwrap());
        assert_eq!(parse(r#"{"cmd":"wifedive"}"#), Some(Change::Refresh));
        assert_eq!(
            parse(r#"{"cmd":"grant-display","display":"primary","understood":true}"#),
            Some(Change::Display { display: "primary".into(), understood: true })
        );
        assert_eq!(
            parse(r#"{"cmd":"grant-display","display":"primary"}"#),
            Some(Change::Display { display: "primary".into(), understood: false })
        );
        assert_eq!(parse(r#"{"cmd":"microphone","name":""}"#), Some(Change::Microphone(String::new())));
        assert_eq!(parse(r#"{"cmd":"analytics","on":false}"#), Some(Change::Analytics(false)));
        for bad in [r#"{"cmd":"analytics"}"#, r#"{"cmd":"grant-display"}"#, r#"{"cmd":"microphone"}"#, r#"{"cmd":"other"}"#] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn no_instance_is_no_wifedive_steps() {
        let (_dir, home) = home(None);
        let portos = Recorder(RefCell::new(vec![]), 0);
        assert_eq!(state(&portos, &home), Value::Null);
        assert!(portos.0.borrow().is_empty(), "nothing is asked");
        let v = apply(&portos, &home, &Change::Analytics(false));
        assert_eq!(v["wifediveError"]["reason"], "WIFEDIVE_NOT_SET_UP");
    }

    #[test]
    fn a_grant_needs_the_tick_and_keeps_the_rest_of_the_config() {
        let (_dir, home) = home(Some("display = \"off\"\ntrace = true\n"));
        let portos = Recorder(RefCell::new(vec![]), 0);
        let v = apply(&portos, &home, &Change::Display { display: "primary".into(), understood: false });
        assert_eq!(v["wifediveError"]["reason"], "DISPLAY_NOT_CONFIRMED");
        assert!(!portos.0.borrow().iter().any(|a| a.contains(&"update".to_owned())), "nothing saved");

        let v = answer(&portos, &home, &Change::Display { display: "primary".into(), understood: true }, Some("page-2".into()));
        assert_eq!(v["wifediveError"], Value::Null);
        assert_eq!(v["save"], "page-2");
        let calls = portos.0.borrow();
        let call = calls.iter().find(|a| a.contains(&"update".to_owned())).unwrap();
        assert_eq!(call[..5], ["--json", "instances", "update", "wifedive", "--set"]);
        assert_eq!(serde_json::from_str::<Value>(&call[5]).unwrap(), json!({"display": "primary"}));
        drop(calls);
        // Revoking needs no tick, and leaves no grant: "off" is written, not removed.
        let v = apply(&portos, &home, &Change::Display { display: "off".into(), understood: false });
        assert_eq!(v["wifediveError"], Value::Null);
        let calls = portos.0.borrow();
        let last = calls.iter().rfind(|a| a.contains(&"update".to_owned())).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&last[5]).unwrap()["display"], "off");
        drop(calls);
        // A display that names none is refused, tick or not.
        let v = apply(&portos, &home, &Change::Display { display: "everything".into(), understood: true });
        assert_eq!(v["wifediveError"]["reason"], "WIFEDIVE_NOT_SAVED");
    }

    /// Setup skipped (the window closed before step 5): the instance has no `display`, which is no
    /// grant; the page shows none chosen.
    #[test]
    fn a_skipped_screen_step_leaves_no_grant() {
        let (_dir, home) = home(Some("trace = false\n"));
        let portos = Recorder(RefCell::new(vec![]), 0);
        assert_eq!(state(&portos, &home)["display"], Value::Null);
        assert!(!config(&home).unwrap().contains_key("display"));
        assert!(!portos.0.borrow().iter().any(|a| a.contains(&"update".to_owned())), "nothing written for it");
    }

    #[test]
    fn a_save_without_a_cli_answer_has_an_unknown_outcome() {
        let (_dir, home) = home(Some(""));
        let portos = Recorder(RefCell::new(vec![]), EXIT_OUTCOME_UNKNOWN);
        let v = apply(&portos, &home, &Change::Analytics(false));
        assert_eq!(v["wifediveError"]["type"], "OUTCOME_UNKNOWN");
        assert_eq!(v["wifediveError"]["reason"], "WIFEDIVE_SETUP_OUTCOME_UNKNOWN");
    }

    #[test]
    fn a_refusal_is_a_typed_problem() {
        let (_dir, home) = home(Some(""));
        let refusing = Recorder(RefCell::new(vec![]), 3);
        let v = apply(&refusing, &home, &Change::Microphone("Headset (USB)".into()));
        assert_eq!(v["wifediveError"]["reason"], "WIFEDIVE_NOT_SAVED");
        assert_eq!(v["wifediveError"]["message"], "the wifedive setting was not saved: refused");
        let v = apply(&refusing, &home, &Change::Microphone("m".repeat(MAX_MICROPHONE_CHARS + 1)));
        assert_eq!(v["wifediveError"]["reason"], "WIFEDIVE_NOT_SAVED");
        let v = apply(&refusing, &home, &Change::Analytics(true));
        assert_eq!(v["wifediveError"]["message"], "the usage statistics choice was not saved: refused");
        // What the CLI would not say falls back to the file: statistics on, no displays.
        assert_eq!(v["wifedive"]["analytics"], json!({"analytics": true, "enabled": true, "offBy": null}));
        assert_eq!((&v["wifedive"]["displays"], &v["wifedive"]["display"]), (&json!([]), &Value::Null));
    }
}
