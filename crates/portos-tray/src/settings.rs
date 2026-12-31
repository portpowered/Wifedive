//! The Droid settings window (`assets/settings.html` and `settings.js`):
//! the droid's voice, the instructions for its voice and for its Codex
//! brain, Codex's model and effort, the camera and the idle time.
//!
//! The page reads and writes them through `portos agent settings` (which
//! changes the instance's `[config]` with the local API's
//! `instances/update`), never the instance file itself. Each change is
//! checked first, field by field, with the droid's own rules
//! ([`editable`], the same source file as `portos_agent::editable`), so
//! the page can say which field is wrong. Saving restarts the droid with
//! them: they apply from the next call.
//!
//! With a `wifedive` instance the window has a Wifedive section too
//! ([`wifedive_settings`]): its changes come under `changes.wifedive`, are
//! checked with the rest (nothing is saved while any field is refused), and
//! are saved first, to that instance. When the droid's own save then fails,
//! the Wifedive instance gets its previous `[config]` back, so a failed Save
//! changes nothing.

use std::collections::BTreeMap;

use portos_config::Home;
use serde_json::{Map, Value, json};

use crate::agents::{Agents, DIR, clip};
use crate::first_run::droid_config;
use crate::page::Window;
use crate::portos::Portos;
use crate::wifedive::STATISTICS_PAGE;
use crate::wifedive_settings;

// The rules, shared with `portos agent settings` without linking the
// droid's crate (as `agents` shares its list).
pub mod computer;
#[path = "../../portos-agent/src/editable.rs"]
#[allow(dead_code)]
pub mod editable;
pub mod grok;

/// The Realtime prompting guide, for the droid's live voice: linked beside
/// "Voice agent instructions".
pub const VOICE_PROMPTING_GUIDE: &str = "https://developers.openai.com/cookbook/examples/realtime_prompting_guide";
/// The Codex prompting guide, for Codex, the droid's delegate agent:
/// linked beside "Delegate agent instructions".
pub const CODEX_PROMPTING_GUIDE: &str = "https://developers.openai.com/cookbook/examples/gpt-5/codex_prompting_guide";
/// The only pages the settings window opens in the browser (the Wifedive
/// section's "See exactly what is sent" is the third).
pub const LINKS: &[&str] = &[VOICE_PROMPTING_GUIDE, CODEX_PROMPTING_GUIDE, STATISTICS_PAGE];

/// The settings window: resizable, with the usual minimize, maximize and
/// close buttons (on macOS, the green button makes it full screen). The
/// page keeps its content at most 640 px wide, centred, with Save and
/// Cancel at the bottom.
pub const WINDOW: Window = Window { size: (600.0, 780.0), min_size: (420.0, 480.0), resizable: true, maximizable: true };

/// What the settings page asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// The settings as they are.
    Load,
    /// Check a stored credential or verify and replace it.
    GrokKey(grok::Private, portos_voice::grok::Access),
    GrokAccount(grok::AccountAction),
    /// Applied separately from ordinary settings, with explicit consent.
    ComputerAccess(computer::Action),
    /// Refresh shortcut activation without resetting unsaved fields.
    Hotkey,
    /// Separately confirmed, never part of Save.
    DeleteData,
    ForgetHistory,
    /// Save these changes: each key's new value, `null` for its default.
    Save(Map<String, Value>),
    /// Open Choose agent (the setup window's agents).
    ChooseAgent,
    /// Open one of [`LINKS`] in the user's browser.
    OpenUrl(&'static str),
    /// Open Wifedive's data folder in the file manager (the page names no path).
    OpenFolder,
    /// Open the Call timings window.
    OpenTimings,
    /// Close the window, keeping nothing unsaved.
    Close,
}

impl Command {
    /// The command in a message from the page, if it is one.
    #[must_use]
    pub fn parse(body: &str) -> Option<Self> {
        let msg = serde_json::from_str::<Value>(body).ok()?;
        if let Some(action) = grok::AccountAction::parse(&msg) {
            return Some(Self::GrokAccount(action));
        }
        Some(match msg["cmd"].as_str()? {
            "settings-load" => Self::Load,
            "computer-access" => Self::ComputerAccess(computer::Action::parse(&msg)?),
            "grok-key" => Self::GrokKey(grok::Private::from(msg["key"].as_str()?.to_owned()), grok::access(&msg)?),
            "settings-hotkey" => Self::Hotkey,
            "settings-forget-history" if msg["confirmed"] == true => Self::ForgetHistory,
            "settings-delete-data" if msg["confirmed"] == true => Self::DeleteData,
            "settings-save" => Self::Save(msg["changes"].as_object()?.clone()),
            "choose-agent" => Self::ChooseAgent,
            "open-data-folder" => Self::OpenFolder,
            "open-timings" => Self::OpenTimings,
            "open-url" => Self::OpenUrl(LINKS.iter().find(|url| msg["url"] == **url)?),
            "settings-close" => Self::Close,
            _ => return None,
        })
    }
}

fn problem(reason: &str, message: &str) -> Value {
    json!({"error": {"reason": reason, "message": message}})
}

/// Show a command for this installation and profile, even if the user has
/// another `portos` on PATH. No actual key is interpolated here.
fn grok_key_command(home: &Home) -> String {
    let tray = std::env::current_exe().ok();
    let exe = crate::portos::find_portos(tray.as_deref().and_then(std::path::Path::parent)).unwrap_or_else(|| "portos".into());
    let root = std::path::absolute(home.root()).unwrap_or_else(|_| home.root().to_owned());
    let quote = |path: &std::path::Path| {
        let escape = if cfg!(windows) { "''" } else { "'\\''" };
        format!("'{}'", path.to_string_lossy().replace('\'', escape))
    };
    let pipe = if cfg!(windows) { "$env:XAI_API_KEY | &" } else { r#"printf '%s' "$XAI_API_KEY" |"# };
    format!("{pipe} {} --home {} secrets set agent xai-api-key", quote(&exe), quote(&root))
}

/// The page's state: `{loaded, character, samples, wifedive, grokKeyCommand}`, where `loaded` is
/// `portos agent settings --json`, `character` the agent the droid is now
/// (`{id, name}`, or `null` for a character of the user's own) and
/// `samples` a recording in each voice that has one (`{voice: url}`). Or
/// `{error: {reason, message}}`.
#[must_use]
pub fn load(portos: &dyn Portos, home: &Home, agents: &Agents) -> Value {
    let o = match portos.run(&["--json", "agent", "settings"]) {
        Ok(o) => o,
        Err(e) => return problem("PORTOS_FAILED", &format!("cannot run portos: {e}")),
    };
    if o.code != 0 {
        let why = if o.stderr.trim().is_empty() { o.stdout.trim() } else { o.stderr.trim() };
        return problem("DROID_SETUP_FAILED", why.trim_start_matches("error: "));
    }
    let Ok(loaded) = serde_json::from_str::<Value>(o.stdout.trim()) else {
        return problem("PORTOS_FAILED", "`portos agent settings` printed something unexpected");
    };
    let character = droid_config(home).and_then(|c| agents.current(&c).map(|a| json!({"id": a.id, "name": a.name})));
    let samples: BTreeMap<&str, String> = agents
        .list
        .iter()
        .filter_map(|a| {
            let path = format!("{}/line-1.webm", a.id);
            clip(&path).map(|_| (a.voice.as_str(), format!("{DIR}/{path}")))
        })
        .collect();
    json!({
        "loaded": loaded, "character": character, "samples": samples,
        "wifedive": wifedive_settings::state(portos, home),
        "grokKeyCommand": grok_key_command(home),
    })
}

/// `value` as `portos agent settings set` takes it: empty for the default.
fn as_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Saves `changes`: `{errors: {key: message}}` when a field is refused
/// (nothing is saved then), `{error: {reason, message}}` when saving
/// failed, or `{saved: true}` with the settings as [`load`] reads them.
#[must_use]
pub fn save(portos: &dyn Portos, home: &Home, agents: &Agents, changes: &Map<String, Value>) -> Value {
    let mut changes = changes.clone();
    let wifedive = match changes.remove("wifedive") {
        Some(Value::Object(w)) => w,
        _ => Map::new(),
    };
    let mut errors: Map<String, Value> =
        changes.iter().filter_map(|(key, value)| editable::check(key, value).err().map(|e| (key.clone(), json!(e.message)))).collect();
    errors.extend(wifedive_settings::check(&wifedive).into_iter().map(|(key, e)| (format!("wifedive.{key}"), e)));
    if errors.is_empty()
        && let Some(error) = wifedive_settings::hotkey_problem(portos, &wifedive)
    {
        // Show the field message and retain the worker's typed refusal for the caller.
        return json!({"errors": {"wifedive.hotkey": error["message"]}, "hotkeyError": error});
    }
    if !errors.is_empty() {
        return json!({"errors": errors});
    }
    if let Err(failed) = save_checked(portos, home, &wifedive, &changes) {
        return failed;
    }
    let mut state = load(portos, home, agents);
    state["saved"] = json!(true);
    if wifedive.contains_key("hotkey") {
        state["hotkeySaved"] = json!(true);
    }
    state
}

/// Refresh only shortcut activation so an open page keeps any unsaved edits.
#[must_use]
pub fn hotkey_status(portos: &dyn Portos, home: &Home) -> Value {
    json!({"hotkeyActivation": wifedive_settings::hotkey_state(portos, home)})
}

fn save_checked(portos: &dyn Portos, home: &Home, wifedive: &Map<String, Value>, changes: &Map<String, Value>) -> Result<(), Value> {
    let _writer = (!wifedive.is_empty()).then(|| crate::wifedive::CONFIG_WRITER.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    // What the Wifedive instance had, to put back if the droid's save fails.
    let before = (!wifedive.is_empty()).then(|| crate::wifedive::config(home)).flatten();
    if !wifedive.is_empty()
        && let Err(p) = wifedive_settings::save(portos, home, wifedive)
    {
        return Err(problem(p.reason, &p.message));
    }
    if !changes.is_empty()
        && let Err(mut failed) = save_droid(portos, changes)
    {
        if let Some(before) = before
            && let Err(p) = crate::wifedive::save_config(portos, before)
        {
            failed["error"]["message"] =
                json!(format!("{}; the wifedive settings could not be put back: {}", failed["error"]["message"], p.message));
        }
        return Err(failed);
    }
    Ok(())
}

/// Saves the droid's own `changes` with `portos agent settings set`; the page's error when it fails.
fn save_droid(portos: &dyn Portos, changes: &Map<String, Value>) -> Result<(), Value> {
    let pairs: Vec<String> = changes.iter().map(|(key, value)| format!("{key}={}", as_text(value))).collect();
    let mut args = vec!["--json", "agent", "settings", "set"];
    args.extend(pairs.iter().map(String::as_str));
    let o = portos.run(&args).map_err(|e| problem("PORTOS_FAILED", &format!("cannot run portos: {e}")))?;
    if o.code != 0 {
        let why = if o.stderr.trim().is_empty() { o.stdout.trim() } else { o.stderr.trim() };
        if let Some(error) = why.lines().rev().filter_map(|s| serde_json::from_str::<Value>(s).ok()).find_map(|v| {
            let err = &v["error"];
            match err["reason"].as_str()? {
                reason @ ("VOICE_CALL_ACTIVE"
                | "CODEX_SIGN_IN_REQUIRED"
                | "GROK_KEY_REQUIRED"
                | "GROK_KEY_REJECTED"
                | "GROK_PLAN_REFUSED"
                | "GROK_AGENT_REFUSED"
                | "WIFEDIVE_NOT_AVAILABLE"
                | "GROK_SIGNIN_EXPIRED"
                | "GROK_SIGNIN_DENIED"
                | "GROK_ACCOUNT_STORE"
                | "GROK_ACCOUNT_UNAVAILABLE"
                | "GROK_UNREACHABLE") => Some(problem(reason, err["message"].as_str()?)),
                _ => None,
            }
        }) {
            return Err(error);
        }
        let message = why.lines().next().unwrap_or_default().trim_start_matches("error: ");
        return Err(problem("SETTINGS_NOT_SAVED", &format!("The settings were not saved: {message}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::portos::Output;

    #[test]
    fn page_commands() {
        assert_eq!(Command::parse(r#"{"cmd":"settings-load"}"#), Some(Command::Load));
        assert_eq!(Command::parse(r#"{"cmd":"open-data-folder","path":"C:/elsewhere"}"#), Some(Command::OpenFolder));
        assert_eq!(Command::parse(r#"{"cmd":"open-timings"}"#), Some(Command::OpenTimings));
        let save = Command::parse(r#"{"cmd":"settings-save","changes":{"camera":true,"model":null}}"#).unwrap();
        let Command::Save(changes) = save else { panic!("{save:?}") };
        assert_eq!(Value::Object(changes), json!({"camera": true, "model": null}));
        assert_eq!(Command::parse(r#"{"cmd":"settings-save"}"#), None);
        assert_eq!(Command::parse(r#"{"cmd":"choose-agent"}"#), Some(Command::ChooseAgent));
        assert_eq!(Command::parse(r#"{"cmd":"settings-close"}"#), Some(Command::Close));
        assert_eq!(Command::parse(r#"{"cmd":"format-disk"}"#), None);
    }

    #[test]
    fn only_the_prompting_guides_open_in_the_browser() {
        for url in [VOICE_PROMPTING_GUIDE, CODEX_PROMPTING_GUIDE] {
            assert_eq!(Command::parse(&json!({"cmd": "open-url", "url": url}).to_string()), Some(Command::OpenUrl(url)));
        }
        for url in [
            json!("https://example.com/"),
            json!(format!("{VOICE_PROMPTING_GUIDE}?x")),
            json!(format!("{CODEX_PROMPTING_GUIDE} --flag")),
            json!("file:///C:/Windows/System32/calc.exe"),
            json!(null),
            json!(1),
        ] {
            assert_eq!(Command::parse(&json!({"cmd": "open-url", "url": url}).to_string()), None, "{url}");
        }
        assert_eq!(Command::parse(r#"{"cmd":"open-url"}"#), None);
    }

    #[test]
    fn the_window_can_be_resized_and_maximized() {
        let w = std::hint::black_box(WINDOW);
        assert!(w.resizable && w.maximizable, "{w:?}");
        assert!(w.min_size.0 <= w.size.0 && w.min_size.1 <= w.size.1, "{w:?}");
    }

    /// Answers `agent settings` with `{}` and records every run.
    struct Recorder(RefCell<Vec<Vec<String>>>, i32);

    impl Portos for Recorder {
        fn run(&self, args: &[&str]) -> std::io::Result<Output> {
            self.0.borrow_mut().push(args.iter().map(|a| (*a).to_owned()).collect());
            let stderr = if self.1 == 0 { String::new() } else { "error: the instance would not be valid".into() };
            Ok(Output { code: self.1, stdout: "{}".into(), stderr })
        }
        fn start_daemon(&self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_refused_field_is_named_and_nothing_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        let portos = Recorder(RefCell::new(vec![]), 0);
        let agents = Agents::new(None);
        // The page puts the quiet time in its range itself; the droid's check
        // still refuses one that is not.
        let changes =
            json!({"codex_reasoning_effort": "extreme", "live_instructions": "a".repeat(4001), "camera": true, "session_idle_seconds": 3});
        let state = save(&portos, &home, &agents, changes.as_object().unwrap());
        let errors = state["errors"].as_object().unwrap();
        assert_eq!(errors.keys().collect::<Vec<_>>(), ["codex_reasoning_effort", "live_instructions", "session_idle_seconds"]);
        assert!(errors["live_instructions"].as_str().unwrap().contains("at most 4000"));
        assert!(portos.0.borrow().is_empty(), "nothing was saved");
    }

    #[test]
    fn the_wifedive_section_is_checked_with_the_rest_and_saved_to_its_instance() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        std::fs::create_dir_all(home.instances_dir()).unwrap();
        std::fs::write(home.instances_dir().join("wifedive.toml"), "[instance]\nid = \"wifedive\"\n[config]\ndisplay = \"off\"\n").unwrap();
        let portos = Recorder(RefCell::new(vec![]), 0);
        let agents = Agents::new(None);
        let changes = json!({"camera": "yes", "wifedive": {"display": "primary", "secure_desktop_wait_ms": 1}});
        let state = save(&portos, &home, &agents, changes.as_object().unwrap());
        let errors = state["errors"].as_object().unwrap();
        assert_eq!(errors.keys().collect::<Vec<_>>(), ["camera", "wifedive.display", "wifedive.secure_desktop_wait_ms"]);
        assert!(portos.0.borrow().is_empty(), "nothing was saved");

        let changes = json!({"wifedive": {"display": "primary", "understood": true, "analytics": false}});
        let state = save(&portos, &home, &agents, changes.as_object().unwrap());
        assert_eq!(state["saved"], true, "{state}");
        let runs = portos.0.borrow();
        assert_eq!(runs[0][..4], ["--json", "instances", "update", "wifedive"]);
        assert!(!runs.iter().any(|r| r.contains(&"set".to_owned())), "no droid change, no droid save");
        drop(runs);
        assert!(state["wifedive"].is_object(), "{state}");

        let refusing = Recorder(RefCell::new(vec![]), 3);
        let state = save(&refusing, &home, &agents, changes.as_object().unwrap());
        assert_eq!(state["error"]["reason"], "WIFEDIVE_NOT_SAVED");
    }

    /// A display of `null` through the page is refused: it would remove the setting, and an absent
    /// display must stay the person's choice of none, never a grant without the tick.
    #[test]
    fn a_null_display_from_the_page_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        std::fs::create_dir_all(home.instances_dir()).unwrap();
        std::fs::write(home.instances_dir().join("wifedive.toml"), "[instance]\nid = \"wifedive\"\n[config]\ndisplay = \"off\"\n").unwrap();
        let portos = Recorder(RefCell::new(vec![]), 0);
        let Some(Command::Save(changes)) = Command::parse(r#"{"cmd":"settings-save","changes":{"wifedive":{"display":null}}}"#) else {
            panic!("a save")
        };
        let state = save(&portos, &home, &Agents::new(None), &changes);
        assert_eq!(state["errors"]["wifedive.display"], "Choose a display, or Off.", "{state}");
        assert!(portos.0.borrow().is_empty(), "nothing was saved");
    }

    /// Answers each run with the next code of `codes` (0 when they run out).
    struct Scripted(RefCell<Vec<Vec<String>>>, RefCell<Vec<i32>>);

    impl Portos for Scripted {
        fn run(&self, args: &[&str]) -> std::io::Result<Output> {
            self.0.borrow_mut().push(args.iter().map(|a| (*a).to_owned()).collect());
            let mut codes = self.1.borrow_mut();
            let code = if codes.is_empty() { 0 } else { codes.remove(0) };
            Ok(Output { code, stdout: "{}".into(), stderr: if code == 0 { String::new() } else { "error: refused".into() } })
        }
        fn start_daemon(&self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Both sections: when the droid's save fails after the Wifedive one, the Wifedive instance
    /// gets its previous settings back, so nothing changed.
    #[test]
    fn a_failed_droid_save_puts_the_wifedive_settings_back() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        std::fs::create_dir_all(home.instances_dir()).unwrap();
        std::fs::write(home.instances_dir().join("wifedive.toml"), "[instance]\nid = \"wifedive\"\n[config]\ndisplay = \"off\"\n").unwrap();
        // The Wifedive save works, the droid's is refused, the putting back works.
        let portos = Scripted(RefCell::new(vec![]), RefCell::new(vec![0, 1, 0]));
        let changes = json!({"camera": true, "wifedive": {"display": "primary", "understood": true}});
        let state = save(&portos, &home, &Agents::new(None), changes.as_object().unwrap());
        assert_eq!(state["error"]["reason"], "SETTINGS_NOT_SAVED", "{state}");
        let runs = portos.0.borrow();
        assert_eq!(runs.len(), 3, "{runs:?}");
        assert_eq!(serde_json::from_str::<Value>(&runs[0][5]).unwrap()["display"], "primary");
        assert_eq!(runs[1][..4], ["--json", "agent", "settings", "set"]);
        assert_eq!(runs[2][..4], ["--json", "instances", "update", "wifedive"]);
        assert_eq!(serde_json::from_str::<Value>(&runs[2][5]).unwrap(), json!({"display": "off"}), "put back");
    }

    #[test]
    fn saving_sets_each_change_and_reads_them_back() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        let portos = Recorder(RefCell::new(vec![]), 0);
        let agents = Agents::new(None);
        let changes = json!({"live_instructions": "Be a pirate.\nSay ahoy.", "camera": false, "model": null, "session_idle_seconds": 60});
        let state = save(&portos, &home, &agents, changes.as_object().unwrap());
        assert_eq!(state["saved"], true, "{state}");
        let runs = portos.0.borrow();
        assert_eq!(
            runs[0],
            [
                "--json",
                "agent",
                "settings",
                "set",
                "camera=false",
                "live_instructions=Be a pirate.\nSay ahoy.",
                "model=",
                "session_idle_seconds=60"
            ]
        );
        assert_eq!(runs[1], ["--json", "agent", "settings"], "read back");
        assert_eq!(state["samples"]["juniper"], "agents/shibu/line-1.webm", "a sample in each agent's voice");

        let refusing = Recorder(RefCell::new(vec![]), 3);
        let state = save(&refusing, &home, &agents, changes.as_object().unwrap());
        assert_eq!(state["error"]["reason"], "SETTINGS_NOT_SAVED");
        assert!(state["error"]["message"].as_str().unwrap().ends_with("the instance would not be valid"), "{state}");
        let state = load(&refusing, &home, &agents);
        assert_eq!(state["error"]["reason"], "DROID_SETUP_FAILED");
    }
}
