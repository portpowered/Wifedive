//! The setup page: what it shows and what it changes.
//!
//! 1. Codex: installed (`portos agent doctor`) and signed in (the droid's
//!    page frame: a `login` code while it signs in).
//! 2. Microphone and camera: the droid's `camera` setting, off by default,
//!    written with `portos instances update agent --set`.
//! 3. Done: writes the marker, so the page opens by itself only once.

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use portos_config::Home;
use serde_json::{Value, json};

use crate::portos::{INSTANCE, Portos, Problem};

/// The marker file, in the home's `state` directory: the setup page has
/// been finished (or closed) once.
pub const MARKER: &str = "tray-setup-done";

#[must_use]
pub fn marker(home: &Home) -> PathBuf {
    home.state_dir().join(MARKER)
}

/// The tray window's webview data folder (`WebView2`'s user data folder):
/// `<home>/state/tray-webview`. Without one, `WebView2` would create it
/// beside `portos-tray.exe`, in the install folder.
#[must_use]
pub fn webview_data_dir(home: &Home) -> PathBuf {
    home.state_dir().join("tray-webview")
}

/// True until the setup page has been closed once in this home.
#[must_use]
pub fn needs_setup(home: &Home) -> bool {
    !marker(home).exists()
}

/// CLI setup or a previous launch may already have picked a provider.
/// Only offer the initial choice when the droid is genuinely absent.
#[must_use]
pub fn needs_provider(home: &Home) -> bool {
    needs_setup(home) && matches!(portos_config::needs_droid_setup(home), Ok(true))
}

/// Native replies for one setup window. Wifedive and the droid report
/// independently, and only Finish completes the bundled `ChatGPT` flow.
#[derive(Default)]
pub struct Completion {
    grok_activated: bool,
    cloud_linked: bool,
    wifedive: bool,
    /// None until the profile arrives, or while Grok is the standalone provider.
    codex_ready: Option<bool>,
}

impl Completion {
    pub fn update(&mut self, state: &Value) {
        self.grok_activated |= state["grokActivated"] == true;
        self.cloud_linked |= state["cloud"]["state"] == "linked";
        if let Some(instance) = state.get("wifedive") {
            self.wifedive = instance.is_object();
        }
        if let Some(standalone) = state["standaloneVoice"].as_bool() {
            self.codex_ready = (!standalone).then(|| state["skipCodex"] == true || state["codex"]["state"] == "signed-in");
        }
    }

    #[must_use]
    pub fn should_mark_done(&self, home: &Home, finished: bool) -> bool {
        if self.grok_activated {
            return true;
        }
        // A Cloud reply cannot complete a standalone Grok setup, in either reply order.
        let Some(ready) = self.codex_ready else { return false };
        // A device-code sign-in may have finished after the last Check again.
        self.cloud_linked
            || finished && self.wifedive && (ready || skips_codex(droid_config(home).as_ref(), home, own_codex_home().as_deref()))
    }
}

pub fn mark_done(home: &Home) -> std::io::Result<()> {
    std::fs::create_dir_all(home.state_dir())?;
    std::fs::write(marker(home), "The Port OS Wifedive setup page was finished. Delete this file to see it again at the next start.\n")
}

/// The Codex step from `portos agent doctor` and the droid's frame:
/// `{state, message, login}`, where `state` is `missing`, `starting`,
/// `signing-in`, `signed-in` or `error`; an error has the droid's `reason`
/// too (its code, or `null`).
#[must_use]
pub fn codex_step(doctor: &Value, frame: Option<&Value>) -> Value {
    // The doctor's advice is a list; its first entry says how to get Codex.
    let advice = doctor["advice"]
        .as_str()
        .or_else(|| doctor["advice"][0].as_str())
        .unwrap_or("Run `portos agent setup` from an installed Port OS Wifedive: its agent plugin ships Codex beside its worker");
    if doctor["codex"]["path"].is_null() {
        return json!({"state": "missing", "message": advice, "login": null});
    }
    let version = doctor["codex"]["version"].as_str().unwrap_or("installed");
    let Some(frame) = frame else {
        return json!({"state": "starting", "message": format!("Codex {version}. The droid is starting."), "login": null});
    };
    let login = frame["login"].as_object().filter(|l| l["url"].as_str().is_some_and(|u| u.starts_with("https://")));
    match (frame["state"].as_str(), login) {
        (_, Some(login)) => json!({
            "state": "signing-in",
            "message": "Sign in to Codex: open the link and enter the code.",
            "login": {"url": login["url"], "code": login["code"]},
        }),
        (Some("setup"), None) => json!({"state": "starting", "message": format!("Codex {version}. Signing in..."), "login": null}),
        (Some("error"), None) => {
            let message = frame["caption"].as_str().unwrap_or("The droid cannot start Codex.");
            json!({"state": "error", "reason": frame["reason"], "message": message, "login": null})
        }
        _ => json!({"state": "signed-in", "message": format!("Codex {version}, signed in."), "login": null}),
    }
}

/// The droid's current page frame, read from its page server (the URL in
/// `instances/agent/data/avatar-url`), or `None` if it does not answer
/// within `within`.
#[must_use]
pub fn read_frame(home: &Home, within: Duration) -> Option<Value> {
    let url = std::fs::read_to_string(home.instance_data_dir(INSTANCE).join("avatar-url")).ok()?;
    let rest = url.trim().strip_prefix("http://")?;
    let (host, query) = rest.split_once('/')?;
    let token = query.split_once("t=")?.1;
    let name = host.rsplit_once(':').map_or(host, |(h, _)| h);
    if !matches!(name, "127.0.0.1" | "localhost") {
        return None;
    }
    let deadline = Instant::now() + within;
    let addr = std::net::ToSocketAddrs::to_socket_addrs(host).ok()?.next()?;
    let mut stream = std::net::TcpStream::connect_timeout(&addr, within).ok()?;
    stream.set_read_timeout(Some(within)).ok()?;
    write!(stream, "GET /v1/events?t={token} HTTP/1.1\r\nHost: {host}\r\n\r\n").ok()?;
    let mut lines = BufReader::new(stream);
    let mut line = String::new();
    while Instant::now() < deadline {
        line.clear();
        if lines.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if let Some(frame) = line.trim_end().strip_prefix("data: ").and_then(|d| serde_json::from_str(d).ok()) {
            return Some(frame);
        }
    }
    None
}

/// The droid's `[config]` as JSON (`{}` when it has none), or `None` when
/// there is no droid instance.
#[must_use]
pub fn droid_config(home: &Home) -> Option<serde_json::Map<String, Value>> {
    let droid = portos_config::droid_instance(home).ok()??;
    match serde_json::to_value(droid.config).ok()? {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

/// Profiles opened by the Grok launcher, including a text-only delegate.
#[must_use]
pub fn grok_selected(config: &serde_json::Map<String, Value>) -> bool {
    match config.get("voice").and_then(Value::as_str) {
        Some("grok") => true,
        Some("off") => config.get("delegate_provider").is_some_and(|v| v == "grok"),
        _ => false,
    }
}

/// A returning owner can go straight to the droid. Check the selected
/// credential locally without making a model request or starting a call.
#[must_use]
pub fn grok_ready(home: &Home) -> bool {
    let Some(config) = droid_config(home) else { return false };
    if !grok_selected(&config) {
        return false;
    }
    if config.get("grok_auth").is_some_and(|v| v == "account") {
        portos_voice::grok::profile::account_set(&home.private_dir())
    } else {
        portos_runtime::FileSecrets::new(home).is_set(INSTANCE, crate::settings::editable::GROK_KEY)
    }
}

/// Whether the droid may use the camera (`camera`, default off).
#[must_use]
pub fn camera(home: &Home) -> bool {
    droid_config(home).is_some_and(|c| c.get("camera") == Some(&Value::Bool(true)))
}

/// Sets the droid's `camera` setting, keeping the rest of its `[config]`.
pub fn set_camera(portos: &dyn Portos, home: &Home, on: bool) -> Result<(), Problem> {
    update_droid(portos, home, "CAMERA_NOT_SAVED", &json!({"camera": on}), &[])
}

/// Patches the droid's settings through the instance edit lock.
pub fn update_droid(portos: &dyn Portos, home: &Home, reason: &'static str, set: &Value, remove: &[&str]) -> Result<(), Problem> {
    if droid_config(home).is_none() {
        return Err(Problem::new("UNAVAILABLE", "DROID_SETUP_FAILED", "the droid is not set up yet"));
    }
    let json = set.to_string();
    let mut args = vec!["--json", "instances", "update", INSTANCE, "--set", &json];
    for key in remove {
        args.extend(["--remove", key]);
    }
    let o = portos.run(&args).map_err(|e| Problem::new("UNAVAILABLE", "PORTOS_FAILED", format!("cannot run portos: {e}")))?;
    if o.code == 0 {
        return Ok(());
    }
    let what = if reason == "CAMERA_NOT_SAVED" { "the camera setting" } else { "the agent" };
    if o.code == i32::from(crate::portos::OUTCOME_UNKNOWN) {
        return Err(Problem::new("OUTCOME_UNKNOWN", reason, format!("The daemon did not confirm whether it saved {what}.")));
    }
    Err(Problem::new("INVALID_CONFIG", reason, format!("{what} was not saved: {}", o.message())))
}

/// Everything the setup page shows.
pub fn page_state(portos: &dyn Portos, home: &Home) -> Value {
    let config = droid_config(home);
    // A Grok-only profile needs no Codex launch, sign-in or camera check.
    if config.as_ref().is_some_and(|c| grok_selected(c) && !c.get("delegate_provider").is_some_and(|v| v == "chatgpt")) {
        return json!({"droid": true, "standaloneVoice": true, "skipCodex": true});
    }
    let doctor = portos.run(&["--json", "agent", "doctor"]).ok().and_then(|o| serde_json::from_str::<Value>(o.stdout.trim()).ok());
    let frame = read_frame(home, Duration::from_secs(3));
    let codex = match &doctor {
        Some(d) => codex_step(d, frame.as_ref()),
        None => json!({"state": "error", "message": "portos agent doctor did not run.", "login": null}),
    };
    let skip_codex = skips_codex(config.as_ref(), home, own_codex_home().as_deref());
    json!({"codex": codex, "camera": camera(home), "droid": config.is_some(), "standaloneVoice": false, "skipCodex": skip_codex})
}

/// Whether a Skydive droid's setup leaves out the Codex step: it has a sign-in already, the
/// droid's own or the person's (`own`, their Codex home), which its calls then use.
fn skips_codex(config: Option<&serde_json::Map<String, Value>>, home: &Home, own: Option<&std::path::Path>) -> bool {
    let skydive = config.is_some_and(|config| config.get("voice").and_then(Value::as_str) == Some("wifedive"));
    let signed_in = |dir: &std::path::Path| dir.join("auth.json").is_file();
    skydive && (signed_in(&home.instance_data_dir(INSTANCE).join("codex")) || own.is_some_and(signed_in))
}

/// The person's own Codex home: `$CODEX_HOME`, else `~/.codex`.
fn own_codex_home() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    var("CODEX_HOME").or_else(|| var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(|h| h.join(".codex")))
}

#[cfg(test)]
pub(crate) const TEST_DROID: &str = "schema_version = 1\n[instance]\nid = 'agent'\nplugin = 'agent'\nversion = '0.1.0'\n[config]\n";

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::portos::Output;

    fn home() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        (dir, home)
    }

    fn instance_file(home: &Home) -> PathBuf {
        home.instances_dir().join("agent.toml")
    }

    #[test]
    fn setup_opens_until_it_is_done_once() {
        let (_dir, home) = home();
        assert!(needs_setup(&home));
        assert!(needs_provider(&home));
        mark_done(&home).unwrap();
        assert!(!needs_setup(&home));
        assert!(!needs_provider(&home));
        assert!(marker(&home).starts_with(home.state_dir()));
    }

    #[test]
    fn only_finishing_signed_in_wifedive_setup_needs_no_cloud_link() {
        let th = portos_testkit::TestHome::new();
        let home = &th.home;
        let bundled = json!({"wifedive":{"display":"off"}});
        let signed_in = json!({"standaloneVoice":false,"codex":{"state":"signed-in"}});
        let skipped = json!({"standaloneVoice":false,"skipCodex":true});
        for replies in [[&bundled, &signed_in], [&signed_in, &bundled], [&skipped, &bundled]] {
            let mut setup = Completion::default();
            setup.update(replies[0]);
            assert!(!setup.should_mark_done(home, true));
            setup.update(replies[1]);
            assert!(!setup.should_mark_done(home, false), "closing an unfinished wizard");
            assert!(setup.should_mark_done(home, true));
            setup.update(&json!({"standaloneVoice":false,"codex":{"state":"signing-in"}}));
            assert!(!setup.should_mark_done(home, true));
        }
        let mut setup = Completion::default();
        setup.update(&bundled);
        setup.update(&json!({"standaloneVoice":true,"skipCodex":true}));
        assert!(!setup.should_mark_done(home, true), "cancelling Grok setup");
        setup.update(&json!({"grokActivated":true}));
        assert!(setup.should_mark_done(home, false));
        let mut linked = Completion::default();
        linked.update(&json!({"standaloneVoice":false}));
        linked.update(&json!({"cloud":{"state":"linked"}}));
        assert!(linked.should_mark_done(home, false));
    }

    #[test]
    fn a_cloud_reply_cannot_complete_grok_setup_in_either_order() {
        let (_dir, home) = home();
        let linked = json!({"cloud":{"state":"linked"}});
        let grok = json!({"standaloneVoice":true, "skipCodex":true});
        for replies in [[&linked, &grok], [&grok, &linked]] {
            let mut setup = Completion::default();
            for reply in replies {
                setup.update(reply);
                assert!(!setup.should_mark_done(&home, false), "closing the window");
                assert!(!setup.should_mark_done(&home, true), "cancelling Grok setup");
            }
            setup.update(&json!({"grokActivated":true}));
            assert!(setup.should_mark_done(&home, false));
        }
    }

    #[test]
    fn finishing_rechecks_a_wifedive_sign_in_completed_in_the_browser() {
        let th = portos_testkit::TestHome::new();
        let home = &th.home;
        std::fs::write(instance_file(home), format!("{TEST_DROID}voice = 'wifedive'\n")).unwrap();
        let mut setup = Completion::default();
        setup.update(&json!({"wifedive":{},"standaloneVoice":false,"codex":{"state":"signing-in"}}));
        let codex = home.instance_data_dir(INSTANCE).join("codex");
        std::fs::create_dir_all(&codex).unwrap();
        std::fs::write(codex.join("auth.json"), "{}").unwrap();
        assert!(!setup.should_mark_done(home, false));
        assert!(setup.should_mark_done(home, true));
    }

    #[test]
    fn an_existing_droid_already_has_a_provider_even_before_finishing_setup() {
        let (_dir, home) = home();
        std::fs::create_dir_all(home.instances_dir()).unwrap();
        for voice in ["live", "wifedive", "grok"] {
            std::fs::write(instance_file(&home), format!("{TEST_DROID}voice = '{voice}'\n")).unwrap();
            assert!(needs_setup(&home));
            assert!(!needs_provider(&home));
        }
    }

    #[test]
    fn a_renamed_or_damaged_instance_does_not_prompt_for_a_new_provider() {
        let th = portos_testkit::TestHome::new();
        let home = &th.home;
        let file = home.instances_dir().join("my-droid.toml");
        for damaged in ["[instance", "[instance]\nplugin = 'agent'\n", "[config]\nvoice = 'grok'\n"] {
            std::fs::write(&file, damaged).unwrap();
            assert!(!needs_provider(home));
            assert!(droid_config(home).is_none());
        }
        let foreign = TEST_DROID.replace("plugin = 'agent'", "plugin = 'lamp'");
        std::fs::write(&file, format!("{foreign}voice = 'grok'\n")).unwrap();
        assert!(!needs_provider(home));
        assert!(droid_config(home).is_none());
        std::fs::write(&file, format!("{TEST_DROID}voice = 'grok'\n")).unwrap();
        std::fs::write(instance_file(home), "[instance]\nid = 'unrelated'\n[config]\nvoice = 'live'\n").unwrap();
        assert!(!needs_provider(home));
        assert_eq!(droid_config(home).unwrap()["voice"], "grok");
    }

    #[test]
    fn the_window_keeps_its_webview_data_in_the_home() {
        let (_dir, home) = home();
        assert_eq!(webview_data_dir(&home), home.root().join("state").join("tray-webview"));
    }

    #[test]
    fn the_codex_step_follows_doctor_and_the_frame() {
        let missing = json!({"codex": {"path": null}, "advice": "Install Codex: npm install -g @openai/codex"});
        assert_eq!(codex_step(&missing, None)["state"], "missing");
        assert_eq!(codex_step(&missing, None)["message"], "Install Codex: npm install -g @openai/codex");

        let found = json!({"codex": {"path": "C:/codex.exe", "version": "0.50.0"}});
        assert_eq!(codex_step(&found, None)["state"], "starting");
        let signing = json!({"state": "setup", "login": {"url": "https://auth.openai.com/codex/device", "code": "AB-12"}});
        let step = codex_step(&found, Some(&signing));
        assert_eq!(step["state"], "signing-in");
        assert_eq!(step["login"]["code"], "AB-12");
        // Only https links are shown.
        let odd = json!({"state": "setup", "login": {"url": "javascript:alert(1)", "code": "AB-12"}});
        assert_eq!(codex_step(&found, Some(&odd))["state"], "starting");
        assert_eq!(codex_step(&found, Some(&json!({"state": "idle", "login": null})))["state"], "signed-in");
        let error = json!({"state": "error", "caption": "Codex exited"});
        assert_eq!(codex_step(&found, Some(&error))["message"], "Codex exited");
        assert_eq!(codex_step(&found, Some(&error))["reason"], Value::Null, "no code: the page's generic card");
        let error = json!({"state": "error", "reason": "CODEX_EXITED", "caption": "Codex stopped"});
        assert_eq!(codex_step(&found, Some(&error))["reason"], "CODEX_EXITED");
    }

    #[test]
    fn wifedive_setup_skips_codex_when_the_droids_file_exists() {
        let (_dir, home) = home();
        std::fs::create_dir_all(home.instances_dir()).unwrap();
        std::fs::write(instance_file(&home), format!("{TEST_DROID}voice = \"wifedive\"\n")).unwrap();
        let skips = || skips_codex(droid_config(&home).as_ref(), &home, None);
        assert!(!skips());
        let codex = home.instance_data_dir(INSTANCE).join("codex");
        std::fs::create_dir_all(&codex).unwrap();
        std::fs::write(codex.join("auth.json"), b"{}").unwrap();
        assert!(skips());
    }

    #[test]
    fn skydive_setup_skips_codex_when_the_person_is_signed_in_to_codex_already() {
        let (dir, home) = home();
        let own = dir.path().join("own-codex");
        let voice = |v: &str| json!({"voice": v}).as_object().cloned().unwrap();
        let skydive = voice("wifedive");
        assert!(!skips_codex(Some(&skydive), &home, Some(&own)), "no sign-in anywhere: the step shows");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("auth.json"), b"{}").unwrap();
        assert!(skips_codex(Some(&skydive), &home, Some(&own)));
        assert!(!skips_codex(Some(&voice("live")), &home, Some(&own)), "GPT-Live signs the droid in");
        assert!(!skips_codex(None, &home, Some(&own)));
    }

    struct Recorder(RefCell<Vec<Vec<String>>>, i32);

    impl Portos for Recorder {
        fn run(&self, args: &[&str]) -> std::io::Result<Output> {
            self.0.borrow_mut().push(args.iter().map(|a| (*a).to_owned()).collect());
            Ok(Output { code: self.1, stdout: String::new(), stderr: "error: unknown key `camera`".into() })
        }
        fn start_daemon(&self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn returning_grok_droids_open_only_with_the_selected_credential() {
        let (_dir, home) = home();
        let dir = home.private_dir().join("secrets/agent");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(home.instances_dir()).unwrap();
        std::fs::write(dir.join("xai-api-key"), "fake").unwrap();
        for (options, ready) in [
            ("voice = 'grok'", true),
            ("voice = 'off'\ndelegate_provider = 'grok'", true),
            ("voice = 'live'", false),
            ("voice = 'grok'\ngrok_auth = 'account'", false),
        ] {
            std::fs::write(instance_file(&home), format!("{TEST_DROID}{options}\n")).unwrap();
            assert_eq!(grok_ready(&home), ready, "{options}");
        }
    }

    #[test]
    fn grok_setup_needs_neither_codex_nor_the_camera() {
        let (_dir, home) = home();
        std::fs::create_dir_all(home.instances_dir()).unwrap();
        std::fs::write(instance_file(&home), format!("{TEST_DROID}voice = \"grok\"\ncamera = true\n")).unwrap();
        let portos = Recorder(RefCell::new(vec![]), 0);
        let state = page_state(&portos, &home);
        assert_eq!(state, json!({"droid": true, "standaloneVoice": true, "skipCodex": true}));
        let mut setup = Completion::default();
        setup.update(&state);
        assert!(!setup.should_mark_done(&home, false), "a stored selection still needs its key checked");
        setup.update(&json!({"grokActivated": true}));
        assert!(setup.should_mark_done(&home, false));
        assert!(portos.0.borrow().is_empty());
    }

    #[test]
    fn the_camera_is_off_by_default_and_set_with_the_rest_of_the_config() {
        let (_dir, home) = home();
        let portos = Recorder(RefCell::new(vec![]), 0);
        assert!(!camera(&home));
        assert_eq!(set_camera(&portos, &home, true).unwrap_err().reason, "DROID_SETUP_FAILED");

        std::fs::create_dir_all(home.instances_dir()).unwrap();
        let file = format!("{TEST_DROID}voice = \"off\"\n");
        std::fs::write(instance_file(&home), &file).unwrap();
        assert!(!camera(&home));
        set_camera(&portos, &home, true).unwrap();
        let call = portos.0.borrow()[0].clone();
        assert_eq!(call[..5], ["--json", "instances", "update", "agent", "--set"]);
        let config: Value = serde_json::from_str(&call[5]).unwrap();
        assert_eq!(config, json!({"camera": true}));

        std::fs::write(instance_file(&home), format!("{file}camera = true\n")).unwrap();
        assert!(camera(&home));

        // A droid that does not know `camera` yet refuses it: a typed error.
        let refusing = Recorder(RefCell::new(vec![]), 3);
        let p = set_camera(&refusing, &home, true).unwrap_err();
        assert_eq!((p.kind, p.reason), ("INVALID_CONFIG", "CAMERA_NOT_SAVED"));
        assert!(p.message.contains("unknown key `camera`"));
    }

    #[test]
    fn a_voice_save_after_the_setup_read_survives_the_camera_patch() {
        let th = portos_testkit::TestHome::new();
        th.install_mock_light(&std::env::current_exe().unwrap());
        let plugin = th.home.plugin_dir("agent", "0.1.0");
        std::fs::rename(th.home.plugins_dir().join("mock-light"), th.home.plugins_dir().join("agent")).unwrap();
        let manifest = plugin.join("plugin.toml");
        let text = std::fs::read_to_string(&manifest).unwrap().replacen("mock-light", "agent", 1);
        std::fs::write(manifest, text).unwrap();
        std::fs::write(
            plugin.join("config.schema.json"),
            r#"{"type":"object","properties":{"voice":{"type":"string"},"camera":{"type":"boolean"}}}"#,
        )
        .unwrap();
        portos_config::create_instance(&th.home, INSTANCE, "agent", "0.1.0", &json!({"voice":"off"})).unwrap();
        set_camera(&SaveVoiceFirst(&th.home), &th.home, true).unwrap();
        assert_eq!(droid_config(&th.home).unwrap(), json!({"camera":true,"voice":"wifedive"}).as_object().unwrap().clone());
    }

    struct SaveVoiceFirst<'a>(&'a Home);

    impl Portos for SaveVoiceFirst<'_> {
        fn run(&self, args: &[&str]) -> std::io::Result<Output> {
            // Setup has read the file and is about to submit its edit. Complete a settings
            // save through the real locked writer before letting the setup edit reach it.
            portos_config::patch_instance_config(self.0, INSTANCE, &json!({"voice":"wifedive"}), &[]).unwrap();
            assert_eq!(args[..5], ["--json", "instances", "update", INSTANCE, "--set"]);
            portos_config::patch_instance_config(self.0, INSTANCE, &serde_json::from_str(args[5]).unwrap(), &[]).unwrap();
            Ok(Output::default())
        }

        fn start_daemon(&self) -> std::io::Result<()> {
            unreachable!()
        }
    }
}
