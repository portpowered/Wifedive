//! The setup page: its files, the state the tray pushes to it
//! (`window.portosSetup(state)`) and the commands it posts back
//! (`window.ipc.postMessage`). The tray serves it in its window; the tests
//! serve it to a headless browser.
//!
//! The page has three views, picked by its URL's `view`:
//!
//! - `setup` (the first start, and Setup... in the menu): Port OS starting,
//!   signing in to Port OS ([`crate::cloud`]), then the agents, Codex,
//!   the camera and done. Grok setup accepts an account or API key.
//! - `agents` (Choose agent... in the menu): Port OS starting if it is,
//!   then the agents.
//! - `boot` (Open droid before Port OS is up, or a failed start): Port OS
//!   starting, or why it did not, with a retry.

use std::borrow::Cow;
use std::time::Duration;

use portos_config::Home;
use serde_json::{Value, json};

use crate::agents::Agents;
use crate::first_run;
use crate::portos::{self, Portos, Problem, Report, Stage};
use crate::settings::grok;
use crate::wifedive;

/// How the tray makes one of its windows (the setup window's
/// [`SETUP_WINDOW`], the settings window's [`crate::settings::WINDOW`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    /// Width and height at first, in logical pixels.
    pub size: (f64, f64),
    /// The smallest it may be made, in logical pixels.
    pub min_size: (f64, f64),
    pub resizable: bool,
    /// Whether it has a maximize button (on macOS, the green button makes
    /// it full screen).
    pub maximizable: bool,
}

/// The setup and Choose agent window: it may be made bigger and
/// maximized, never smaller than its first size, which the page is laid
/// out for. The page keeps its content at most 720 px wide, centred.
pub const SETUP_WINDOW: Window = Window { size: (520.0, 720.0), min_size: (520.0, 720.0), resizable: true, maximizable: true };

/// The page and the files it loads, built in.
const FILES: &[(&str, &str, &[u8])] = &[
    ("/setup.html", "text/html; charset=utf-8", include_bytes!("../assets/setup.html")),
    ("/setup.js", "text/javascript", include_bytes!("../assets/setup.js")),
    ("/grok-auth.js", "text/javascript", include_bytes!("../assets/grok-auth.js")),
    ("/carousel.js", "text/javascript", include_bytes!("../assets/carousel.js")),
    ("/carousel-slides.js", "text/javascript", include_bytes!("../assets/carousel-slides.js")),
    // The Wifedive steps: the microphone, the screen and usage statistics.
    ("/oobe.js", "text/javascript", include_bytes!("../assets/oobe.js")),
    // Each agent's pose on its slide.
    ("/poses.js", "text/javascript", include_bytes!("../assets/poses.js")),
    // The Droid settings window (`crate::settings`).
    ("/usage.html", "text/html; charset=utf-8", include_bytes!("../assets/usage.html")),
    ("/usage.js", "text/javascript", include_bytes!("../assets/usage.js")),
    // The Tasks and notes window.
    ("/tasks.html", "text/html; charset=utf-8", include_bytes!("../assets/tasks.html")),
    ("/tasks.js", "text/javascript", include_bytes!("../assets/tasks.js")),
    // The Call timings window (`crate::timings`).
    ("/timings.html", "text/html; charset=utf-8", include_bytes!("../assets/timings.html")),
    ("/timings.js", "text/javascript", include_bytes!("../assets/timings.js")),
    ("/settings.html", "text/html; charset=utf-8", include_bytes!("../assets/settings.html")),
    ("/settings.js", "text/javascript", include_bytes!("../assets/settings.js")),
    ("/computer-access.js", "text/javascript", include_bytes!("../assets/computer-access.js")),
    ("/settings-wifedive.js", "text/javascript", include_bytes!("../assets/settings-wifedive.js")),
    ("/tokens.css", "text/css", include_bytes!("../../../assets/brand/tokens.css")),
    ("/type.css", "text/css", include_bytes!("../../../assets/brand/type.css")),
    // The error card, shared with the droid's window.
    ("/error-card.css", "text/css", include_bytes!("../../../assets/brand/error-card.css")),
    ("/errors.js", "text/javascript", include_bytes!("../../../assets/brand/errors.js")),
    ("/fonts.css", "text/css", include_bytes!("../../../assets/brand/fonts.css")),
    ("/manrope.woff2", "font/woff2", include_bytes!("../../../assets/brand/manrope.woff2")),
    ("/portos.svg", "image/svg+xml", include_bytes!("../../../assets/brand/portos.svg")),
    // The droid's VRM runtime, its hover outline and character pack loader, to show each agent as the droid will.
    ("/vrm.js", "text/javascript", include_bytes!("../../portos-agent/assets/vrm.js")),
    ("/outline.js", "text/javascript", include_bytes!("../../portos-agent/assets/outline.js")),
    ("/characters.js", "text/javascript", include_bytes!("../../portos-agent/assets/characters.js")),
];

/// One file for the page.
#[derive(Debug)]
pub struct File {
    pub status: u16,
    pub kind: &'static str,
    pub body: Cow<'static, [u8]>,
}

/// The file at `path` (the URL's path): the page's own, or an agent's
/// recording or model (see [`Agents::serve`]). 404 for anything else.
#[must_use]
pub fn serve(path: &str, agents: &Agents) -> File {
    let path = if path == "/" { "/setup.html" } else { path };
    if let Some((_, kind, body)) = FILES.iter().find(|(p, _, _)| *p == path) {
        return File { status: 200, kind, body: Cow::Borrowed(*body) };
    }
    if path == "/build.js" {
        return File { status: 200, kind: "text/javascript", body: Cow::Owned(build_script().into_bytes()) };
    }
    if let Some((kind, body)) = path.strip_prefix("/agents/").and_then(|p| agents.serve(p)) {
        return File { status: 200, kind, body };
    }
    File { status: 404, kind: "text/plain", body: Cow::Borrowed(b"not found") }
}

/// `/build.js`: this build's stamp as `window.portosBuild` (`{name, version, sha, dirty,
/// built_unix, built_utc}`, see [`crate::build_info`]), for the settings page's footer line.
#[must_use]
pub fn build_script() -> String {
    let mut build = crate::build_info::json();
    build["name"] = json!(portos_config::PRODUCT_NAME);
    format!("window.portosBuild = {};\n", build.to_string().replace('<', "\\u003c"))
}

/// What the page asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// The page state again.
    Refresh,
    /// Start Port OS again after it failed.
    Retry,
    /// Choose the first droid's provider before starting its sign-in.
    FirstVoice(portos::FirstVoice),
    /// Verify an xAI key and switch to Grok Voice.
    ActivateGrok(grok::Private, grok::Selection),
    GrokAccount(grok::AccountAction),
    Camera(bool),
    /// Make this agent the droid, then show the droid.
    Choose(String),
    OpenDroid,
    /// Open this sign-in link (Codex's), if [`is_plain_https`].
    OpenUrl(String),
    /// The Sign in to Port OS step's state again ([`crate::cloud::status`]).
    Cloud,
    /// Sign in to Port OS: start the link, or get the one waiting, and open
    /// its sign-in page ([`crate::cloud::link`]). The page names no address.
    CloudLink,
    /// Close the window: the setup is done.
    Done,
    /// A Wifedive step: its state, the display grant, the microphone or usage statistics, with
    /// the page's save id, which the answer carries back ([`wifedive::answer`]).
    Wifedive(wifedive::Change, Option<String>),
    /// Open Windows' microphone privacy settings (the microphone step's Open settings).
    OpenMicrophoneSettings,
    /// Open the page that lists what usage statistics send ([`wifedive::STATISTICS_PAGE`]).
    OpenStatistics,
    /// A Wifedive setup step was left: its `wd_setup_step` (`{step, outcome, error_code}`) for
    /// usage statistics ([`crate::usage::setup_step`]); the worker checks the values.
    SetupStep(Value),
}

impl Command {
    /// The command in a message from the page, if it is one.
    #[must_use]
    pub fn parse(body: &str) -> Option<Self> {
        let msg = serde_json::from_str::<Value>(body).ok()?;
        if let Some(action) = grok::AccountAction::parse_setup(&msg) {
            return Some(Self::GrokAccount(action));
        }
        let text = |key: &str| msg[key].as_str().map(str::to_owned);
        Some(match msg["cmd"].as_str()? {
            "refresh" => Self::Refresh,
            "retry" => Self::Retry,
            "first-voice" => Self::FirstVoice(match msg["provider"].as_str()? {
                "chatgpt" => portos::FirstVoice::ChatGpt,
                "grok" => portos::FirstVoice::Grok,
                _ => return None,
            }),
            "grok-activate" => Self::ActivateGrok(text("key")?.into(), grok::Selection::setup(&msg)?),
            "camera" => Self::Camera(msg["on"] == true),
            "choose" => Self::Choose(text("agent")?),
            "open-droid" => Self::OpenDroid,
            "open-url" => Self::OpenUrl(text("url")?),
            "cloud" => Self::Cloud,
            "cloud-link" => Self::CloudLink,
            "done" => Self::Done,
            "open-microphone-settings" => Self::OpenMicrophoneSettings,
            "open-statistics" => Self::OpenStatistics,
            "setup-step" => {
                Self::SetupStep(crate::usage::setup_step(msg["step"].as_u64()?, msg["outcome"].as_str()?, msg["error_code"].as_str()))
            }
            _ => return wifedive::Change::parse(&msg).map(|change| Self::Wifedive(change, text("save"))),
        })
    }
}

/// Whether the tray may open `url` in the browser: `https://` only, with
/// nothing a command line could read as more.
#[must_use]
pub fn is_plain_https(url: &str) -> bool {
    url.len() > "https://".len()
        && url.starts_with("https://")
        && url.chars().all(|c| c.is_ascii_graphic() && !matches!(c, '"' | '\'' | '`' | '\\' | '<' | '>' | '|' | '^'))
}

/// The page state while Port OS starts: `{boot: {stage}}`, where `stage`
/// is `daemon` or `droid`.
#[must_use]
pub fn starting(stage: Stage) -> Value {
    json!({"boot": {"stage": stage.as_str()}})
}

/// The page state once the start has finished: `{boot: {stage: "ready"}}`,
/// or `{boot: {stage: "failed", reason, message}}` with the start's typed
/// problem. A droid the daemon could not start (`backoff`, `stopped` or
/// `disabled`) is a failure too (`DROID_NOT_STARTED`).
#[must_use]
pub fn started(report: &Report) -> Value {
    if let Some(p) = &report.problem {
        return json!({"boot": {"stage": "failed", "reason": p.reason, "message": p.message}});
    }
    match report.droid_status.as_deref() {
        Some(status @ ("backoff" | "stopped" | "disabled")) => {
            let why = report.droid_error.as_deref().map_or_else(|| format!("its status is {status}"), str::to_owned);
            json!({"boot": {"stage": "failed", "reason": "DROID_NOT_STARTED", "message": format!("The droid did not start: {why}")}})
        }
        _ => json!({"boot": {"stage": "ready"}}),
    }
}

/// The setup page's Codex, camera and agents. The setup worker supplies Wifedive state.
#[must_use]
pub fn state(portos: &dyn Portos, home: &Home, agents: &Agents) -> Value {
    let mut state = first_run::page_state(portos, home);
    state["agents"] = agents.page_state(home);
    state["grokAccountAvailable"] = json!(portos_voice::grok::profile::client_id().is_some());
    state["grokAccountSet"] = json!(portos_voice::grok::profile::account_set(&home.private_dir()));
    state["grokKeySet"] = json!(portos_runtime::FileSecrets::new(home).is_set(portos::INSTANCE, crate::settings::editable::GROK_KEY));
    let mut config = first_run::droid_config(home).unwrap_or_default();
    state["grokAuth"] = config.remove("grok_auth").unwrap_or(Value::Null);
    state["grokBackgroundTasks"] = json!(config.get("delegate_provider").is_none_or(|v| v != "off"));
    state
}

/// [`Command::Choose`]: makes `id` the droid, shows the droid once it has
/// restarted with it, and returns the page's new agents state: `chosen`,
/// or `error` with what went wrong.
#[must_use]
pub fn choose(portos: &dyn Portos, home: &Home, agents: &Agents, id: &str, poll: Duration) -> Value {
    let result = agents.choose(portos, home, id).map(|a| a.name.clone()).and_then(|name| {
        portos::show_droid_when_up(portos, poll)
            .map_err(|p| Problem { message: format!("{name} is your agent now, but the droid did not open: {}", p.message), ..p })
    });
    let mut state = agents.page_state(home);
    match result {
        Ok(()) => state["chosen"] = json!(id),
        Err(p) => state["error"] = json!({"reason": p.reason, "message": p.message}),
    }
    json!({"agents": state})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setup_window_can_be_resized_and_maximized() {
        let w = std::hint::black_box(SETUP_WINDOW);
        assert!(w.resizable && w.maximizable, "{w:?}");
        assert!(w.min_size.0 <= w.size.0 && w.min_size.1 <= w.size.1, "{w:?}");
    }

    #[test]
    fn the_page_and_its_files_are_served() {
        let agents = Agents::new(None);
        for path in [
            "/",
            "/setup.html",
            "/setup.js",
            "/carousel.js",
            "/carousel-slides.js",
            "/oobe.js",
            "/poses.js",
            "/vrm.js",
            "/outline.js",
            "/tokens.css",
            "/type.css",
            "/error-card.css",
            "/errors.js",
            "/agents/droid/line-1.webm",
            "/settings.html",
            "/settings.js",
            "/settings-wifedive.js",
            "/build.js",
            "/timings.html",
            "/timings.js",
        ] {
            let file = serve(path, &agents);
            assert_eq!(file.status, 200, "{path}");
            assert!(!file.body.is_empty(), "{path}");
        }
        assert_eq!(serve("/agents/vita/model.vrm", &agents).status, 404, "no models in a development build");
        assert_eq!(serve("/../Cargo.toml", &agents).status, 404);
        let html = String::from_utf8_lossy(&serve("/", &agents).body).into_owned();
        assert!(html.contains("Content-Security-Policy"));
    }

    #[test]
    fn the_build_script_names_this_build() {
        let script = build_script();
        let json = script.strip_prefix("window.portosBuild = ").and_then(|s| s.trim_end().strip_suffix(';')).unwrap();
        let build: Value = serde_json::from_str(json).unwrap();
        assert_eq!(build["name"], portos_config::PRODUCT_NAME);
        assert_eq!(build["version"], env!("CARGO_PKG_VERSION"));
        let sha = build["sha"].as_str().unwrap();
        assert!(sha == "unknown" || (sha.len() == 7 && sha.bytes().all(|b| b.is_ascii_hexdigit())), "{sha}");
        assert!(build["dirty"].is_boolean() && build["built_unix"].as_u64().is_some_and(|t| t > 1_700_000_000), "{build}");
        assert!(build["built_utc"].as_str().is_some_and(|t| t.ends_with(" UTC")), "{build}");
    }

    #[test]
    fn the_first_voice_requires_an_explicit_provider() {
        for (name, voice) in [("chatgpt", portos::FirstVoice::ChatGpt), ("grok", portos::FirstVoice::Grok)] {
            let body = json!({"cmd": "first-voice", "provider": name});
            assert_eq!(Command::parse(&body.to_string()), Some(Command::FirstVoice(voice)));
        }
        assert_eq!(Command::parse(r#"{"cmd":"first-voice"}"#), None);
        assert_eq!(Command::parse(r#"{"cmd":"first-voice","provider":"other"}"#), None);
    }

    #[test]
    fn page_commands() {
        assert_eq!(Command::parse(r#"{"cmd":"choose","agent":"vita"}"#), Some(Command::Choose("vita".into())));
        assert_eq!(Command::parse(r#"{"cmd":"camera","on":true}"#), Some(Command::Camera(true)));
        assert_eq!(Command::parse(r#"{"cmd":"camera"}"#), Some(Command::Camera(false)));
        assert_eq!(Command::parse(r#"{"cmd":"retry"}"#), Some(Command::Retry));
        assert_eq!(Command::parse(r#"{"cmd":"cloud"}"#), Some(Command::Cloud));
        assert_eq!(
            Command::parse(r#"{"cmd":"cloud-link","url":"https://evil.example"}"#),
            Some(Command::CloudLink),
            "no address from the page"
        );
        assert_eq!(Command::parse(r#"{"cmd":"analytics","on":true}"#), Some(Command::Wifedive(wifedive::Change::Analytics(true), None)));
        let saved = Command::parse(r#"{"cmd":"microphone","name":"Mic","save":"k3x9-7"}"#);
        assert_eq!(saved, Some(Command::Wifedive(wifedive::Change::Microphone("Mic".into()), Some("k3x9-7".into()))));
        assert_eq!(
            Command::parse(r#"{"cmd":"open-statistics","url":"https://evil.example"}"#),
            Some(Command::OpenStatistics),
            "no address from the page"
        );
        assert_eq!(Command::parse(r#"{"cmd":"open-microphone-settings"}"#), Some(Command::OpenMicrophoneSettings));
        assert_eq!(
            Command::parse(r#"{"cmd":"setup-step","step":5,"outcome":"done"}"#),
            Some(Command::SetupStep(json!({"event": "wd_setup_step", "step": 5, "outcome": "done"})))
        );
        assert_eq!(Command::parse(r#"{"cmd":"setup-step","step":"five","outcome":"done"}"#), None);
        assert_eq!(Command::parse(r#"{"cmd":"choose"}"#), None);
        assert_eq!(Command::parse(r#"{"cmd":"format-disk"}"#), None);
        assert_eq!(Command::parse("not json"), None);
    }

    #[test]
    fn grok_setup_can_only_toggle_tasks_and_commit_the_original_request() {
        use grok::{AccountAction, Selection};
        for cmd in ["grok-sign-in", "grok-verify-account", "grok-activate"] {
            let expected = |selection| match cmd {
                "grok-sign-in" => Command::GrokAccount(AccountAction::SignIn(selection)),
                "grok-verify-account" => Command::GrokAccount(AccountAction::Verify(selection)),
                _ => Command::ActivateGrok(String::new().into(), selection),
            };
            let mut msg = json!({"cmd":cmd, "key":"", "speech":false, "agentModel":"from-page", "delegate_provider":"chatgpt"});
            assert_eq!(Command::parse(&msg.to_string()), Some(expected(Selection::SetupVoiceAndTasks)));
            msg["backgroundTasks"] = json!(true);
            assert_eq!(Command::parse(&msg.to_string()), Some(expected(Selection::SetupVoiceAndTasks)));
            msg["backgroundTasks"] = json!(false);
            assert_eq!(Command::parse(&msg.to_string()), Some(expected(Selection::SetupVoice)));
            for bad in [json!("false"), json!(0), Value::Null] {
                msg["backgroundTasks"] = bad;
                assert!(Command::parse(&msg.to_string()).is_none());
            }
        }
        let commit = r#"{"cmd":"grok-commit","request":42,"backgroundTasks":true,"agentModel":"from-page"}"#;
        assert_eq!(Command::parse(commit), Some(Command::GrokAccount(AccountAction::Commit(42))));
        assert_eq!(Command::parse(r#"{"cmd":"grok-sign-out","confirmed":true}"#), None);
    }

    #[test]
    fn only_plain_https_links_open() {
        assert!(is_plain_https("https://portoperatingsystem.com/device?user_code=ABCD-EFGH"));
        for url in [
            "http://portoperatingsystem.com/device",
            "http://127.0.0.1:8080/device",
            "https://",
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            "https://example.com/a b",
            "https://example.com/\"&calc",
            "https://example.com/|calc",
            "https://example.com/^calc",
        ] {
            assert!(!is_plain_https(url), "{url}");
        }
    }

    #[test]
    fn the_boot_screen_follows_the_start() {
        assert_eq!(starting(Stage::Daemon), json!({"boot": {"stage": "daemon"}}));
        assert_eq!(starting(Stage::Droid), json!({"boot": {"stage": "droid"}}));
        let ok = Report { daemon: Some("started"), droid: Some("existing"), droid_status: Some("ready".into()), ..Report::default() };
        assert_eq!(started(&ok), json!({"boot": {"stage": "ready"}}));
        // Codex missing leaves the droid degraded: the setup page says what to do.
        let degraded = Report { droid_status: Some("degraded".into()), ..ok.clone() };
        assert_eq!(started(&degraded)["boot"]["stage"], "ready");

        let timeout = Report {
            problem: Some(Problem::new("TIMEOUT", "DAEMON_TIMEOUT", "the daemon did not answer within 30 seconds")),
            ..Report::default()
        };
        let v = started(&timeout);
        assert_eq!((&v["boot"]["stage"], &v["boot"]["reason"]), (&json!("failed"), &json!("DAEMON_TIMEOUT")));
        assert_eq!(v["boot"]["message"], "the daemon did not answer within 30 seconds");

        let backoff = Report { droid_status: Some("backoff".into()), droid_error: Some("Codex exited".into()), ..ok };
        let v = started(&backoff);
        assert_eq!((&v["boot"]["stage"], &v["boot"]["reason"]), (&json!("failed"), &json!("DROID_NOT_STARTED")));
        assert_eq!(v["boot"]["message"], "The droid did not start: Codex exited");
    }
}
