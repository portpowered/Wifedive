//! The Droid settings window (`assets/settings.html` and `settings.js`) in
//! a headless browser, with the tray's own handlers for its commands
//! (`settings::load` and `settings::save`, which run `portos agent
//! settings`). As in `setup_page.rs`, only the window is stood in for: a
//! small HTTP server serves the page's files and takes its `window.ipc`
//! messages.
//!
//! The page shows the droid's settings in rows of one height (a name on
//! the left, its control on the right) with no descriptions but an ⓘ,
//! puts the quiet time in its range, refuses a field that is wrong where it
//! is (saving nothing), and saves the rest in the droid's instance. No daemon: `portos agent settings set` changes the instance
//! for the next start. Needs `cargo build --workspace` first, and Chrome
//! or Edge (skipped without one, except in CI).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::Server;
use portos_config::Home;
use portos_testkit::browser::{self, Browser, Cdp};
use portos_testkit::{TestHome, workspace_bin};
use portos_tray::agents::Agents;
use portos_tray::first_run;
use portos_tray::page;
use portos_tray::portos::Cli;
use portos_tray::settings::{self, Command as SettingsCommand};
use serde_json::{Value, json};

const POLL: Duration = Duration::from_millis(100);

fn run(home: &Path, args: &[&str]) -> Output {
    Command::new(workspace_bin("portos")).arg("--home").arg(home).args(args).stdin(Stdio::null()).output().unwrap()
}

/// A home with the agent plugin installed and the droid's instance, with
/// its GPT-Live voice (the default) and no window.
fn home_with_droid() -> TestHome {
    let th = TestHome::new();
    let rel = th.path().join("agent-release");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-agent/plugin");
    std::fs::create_dir_all(rel.join("bin")).unwrap();
    for f in ["plugin.toml", "config.schema.json"] {
        std::fs::copy(src.join(f), rel.join(f)).unwrap();
    }
    let worker = format!("portos-agent-worker{}", std::env::consts::EXE_SUFFIX);
    std::fs::copy(workspace_bin("portos-agent-worker"), rel.join("bin").join(worker)).unwrap();
    let o = run(th.path(), &["plugin", "install", "--from", rel.to_str().unwrap()]);
    assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let body = "schema_version = 1\n[instance]\nid = \"agent\"\nplugin = \"agent\"\nversion = \"0.1.0\"\n[config]\navatar = \"none\"\n\
                wake_engine = \"off\"\nmodel = \"gpt-test\"\n";
    std::fs::write(th.home.instances_dir().join("agent.toml"), body).unwrap();
    th
}

/// What the tray does for the window, over HTTP.
struct Tray {
    cli: Cli,
    home: Home,
    agents: Agents,
    commands: Mutex<Vec<SettingsCommand>>,
}

impl Tray {
    fn command(&self, body: &str) -> Value {
        let Some(command) = SettingsCommand::parse(body) else { return json!({}) };
        self.commands.lock().unwrap().push(command.clone());
        match command {
            SettingsCommand::Load => settings::load(&self.cli, &self.home, &self.agents),
            SettingsCommand::Save(changes) => settings::save(&self.cli, &self.home, &self.agents, &changes),
            _ => json!({}),
        }
    }

    fn respond(&self, mut stream: TcpStream) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let mut parts = line.split_whitespace();
        let (method, target) = (parts.next().unwrap_or("").to_owned(), parts.next().unwrap_or("/").to_owned());
        let mut length = 0;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap_or(0);
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let path = target.split('?').next().unwrap_or("/");
        let (status, kind, bytes): (u16, &str, Vec<u8>) = if method == "POST" && path == "/ipc" {
            (200, "application/json", self.command(&String::from_utf8_lossy(&body)).to_string().into_bytes())
        } else {
            let file = page::serve(path, &self.agents);
            (file.status, file.kind, file.body.into_owned())
        };
        let head = format!("HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len());
        let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&bytes));
    }
}

impl common::Respond for Tray {
    fn respond(&self, stream: TcpStream) {
        Tray::respond(self, stream);
    }
}

/// The window's `window.ipc`, answered as the tray's `evaluate_script` does.
const IPC: &str = r"
window.ipc = {
  postMessage(body) {
    fetch('/ipc', { method: 'POST', body })
      .then((r) => r.json())
      .then((state) => { if (Object.keys(state).length) window.portosSettings(state); });
  },
};
";

/// Waits until `expression` is true in the page, or fails after `within`.
fn until(page: &mut Cdp, expression: &str, within: Duration) {
    let deadline = Instant::now() + within;
    loop {
        if page.eval(expression).unwrap_or(Value::Null) == Value::Bool(true) {
            return;
        }
        assert!(Instant::now() < deadline, "the page never had {expression}");
        std::thread::sleep(POLL);
    }
}

/// Fails unless every piece of text the page shows is at a level of the
/// desktop's type scale (`assets/brand/type.css`), 12px or more, in the UI
/// or code face.
fn keeps_to_the_type_scale(page: &mut Cdp, at: &str) {
    let problems = browser::type_scale_problems(page, "");
    assert!(problems.is_empty(), "{at}:\n{}", problems.join("\n"));
}

fn eval(page: &mut Cdp, expression: &str) -> Value {
    page.eval(expression).unwrap()
}

/// Types into a field without leaving it (an `input` event, no `change`).
fn type_in(page: &mut Cdp, id: &str, value: &str) {
    eval(
        page,
        &format!(
            "(() => {{ const el = document.getElementById('{id}'); el.value = {}; el.dispatchEvent(new Event('input', {{ bubbles: true }})); }})()",
            json!(value)
        ),
    );
}

/// Whether the tray was asked for `command` within 10 seconds.
fn until_command(tray: &Tray, command: &SettingsCommand) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let commands = tray.commands.lock().unwrap();
        if commands.contains(command) {
            return;
        }
        assert!(Instant::now() < deadline, "no {command:?} in {commands:?}");
        drop(commands);
        std::thread::sleep(POLL);
    }
}

/// Sets a field as a person would, so the page hears it.
fn set(page: &mut Cdp, id: &str, value: &Value) {
    let property = if value.is_boolean() { "checked" } else { "value" };
    eval(
        page,
        &format!(
            "(() => {{ const el = document.getElementById('{id}'); el.{property} = {value}; el.dispatchEvent(new Event('input', {{ bubbles: true }})); el.dispatchEvent(new Event('change', {{ bubbles: true }})); }})()"
        ),
    );
}

/// The page's layout: no subtitle or descriptions, ⓘ explanations, named
/// controls, and rows of one height (Character and Voice among them).
fn has_rows_and_no_descriptions(page: &mut Cdp) {
    // The title bar names the window and shows the icon: the page repeats
    // neither, but still has its heading for screen readers. Nothing
    // describes a field in plain view: an ⓘ beside its name has the
    // explanation, shown on hover and keyboard focus, and named for screen
    // readers.
    assert_eq!(eval(page, "document.querySelectorAll('header, img').length"), 0, "no header or logo of its own");
    assert_eq!(eval(page, "document.querySelector('h1').textContent"), "Droid settings");
    assert_eq!(eval(page, "document.querySelector('h1').getBoundingClientRect().width <= 1"), true, "for screen readers only");
    let shown = eval(
        page,
        "[...document.querySelectorAll('main p, main .note, main .tip')].filter((el) => el.getClientRects().length).map((el) => el.textContent)",
    );
    assert_eq!(shown, json!([]), "no description is shown");
    let text = eval(page, "document.querySelector('main').innerText");
    for gone in ["GPT-Live voices", "GPT-Live hears these first", "From 5 to 3600", "How your droid looks"] {
        assert!(!text.as_str().unwrap().contains(gone), "{gone:?} is still shown");
    }
    let infos = eval(
        page,
        "[...document.querySelectorAll('button.info')].map((b) => [b.getAttribute('aria-label'), document.getElementById(b.getAttribute('aria-describedby')).textContent.trim() !== ''])",
    );
    assert_eq!(
        infos,
        json!([
            ["About Voice model", true],
            ["About Voice", true],
            ["About Voice agent instructions", true],
            ["About Delegate agent instructions", true],
            ["About Model", true]
        ])
    );
    eval(page, "document.querySelector('button.info[aria-describedby=voice-note]').focus()");
    let tip = "getComputedStyle(document.getElementById('voice-note')).display !== 'none'";
    assert_eq!(eval(page, tip), true, "the ⓘ shows its explanation on focus");
    keeps_to_the_type_scale(page, "the settings, with an ⓘ open");
    eval(page, "document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))");
    assert_eq!(eval(page, tip), false, "Escape hides it");
    eval(page, "document.activeElement.blur()");

    // Every control is named by a label (or, an icon button, its own name).
    let unnamed = eval(
        page,
        "[...document.querySelectorAll('main select, main textarea, main input, main button')].filter((el) => !(el.labels && el.labels.length) && !el.getAttribute('aria-label') && !el.textContent.trim()).map((el) => el.outerHTML)",
    );
    assert_eq!(unnamed, json!([]));

    // Rows: each the same height and width, its name on the left and its
    // control on the right, the names in the toggles' type.
    let rows = eval(
        page,
        "[...document.querySelectorAll('main section:not([hidden])')].map((s) => [...s.querySelectorAll('.setting')].map((r) => { const b = r.getBoundingClientRect(); return [Math.round(b.height), Math.round(b.width)]; }))",
    );
    let rows: Vec<Vec<(u64, u64)>> = serde_json::from_value(rows).unwrap();
    let all: Vec<_> = rows.iter().flatten().collect();
    assert!(all.len() >= 8 && all.iter().all(|r| *r == all[0]), "rows: {rows:?}");
    let fonts = eval(
        page,
        "['camera', 'session_idle_seconds', 'voice_name', 'model'].map((id) => { const name = document.getElementById(id).closest('.setting').querySelector('.name'); const cs = getComputedStyle(name); return [cs.fontSize, cs.fontWeight, cs.fontFamily]; })",
    );
    let fonts = fonts.as_array().unwrap();
    assert!(fonts.iter().all(|f| *f == fonts[0]), "row names: {fonts:?}");
    // Character: the name, then an icon button that opens Choose agent.
    let character = eval(
        page,
        "(() => { const row = document.getElementById('choose-agent').closest('.setting'); return [row.querySelector('.name').textContent.trim(), row.querySelector('#character-name').textContent, document.getElementById('choose-agent').getAttribute('aria-label'), document.getElementById('choose-agent').textContent.trim()]; })()",
    );
    assert_eq!(character, json!(["Character", "Droid", "Choose agent…", ""]));
    // Voice: the select, then ▶; the select's caret has room.
    let voice =
        eval(page, "[...document.getElementById('voice_name').closest('.control').querySelectorAll('select, button')].map((el) => el.id)");
    assert_eq!(voice, json!(["voice_name", "voice-play"]));
    let padding = eval(page, "parseFloat(getComputedStyle(document.getElementById('voice_name')).paddingRight)");
    assert!(padding.as_f64().unwrap() >= 32.0, "the caret's room: {padding}");
}

/// The voice model: an unset droid shows its default, GPT Live. Skydive hides GPT Live's own
/// settings and is saved; so is GPT Live again.
fn picks_the_voice_model(page: &mut Cdp, th: &TestHome) {
    assert_eq!(eval(page, "document.getElementById('voice').value"), "live");
    assert_eq!(
        eval(page, "[...document.getElementById('voice').options].map((o) => [o.value, o.textContent])"),
        json!([["wifedive", "Skydive"], ["live", "GPT Live"]])
    );
    set(page, "voice", &json!("wifedive"));
    let shown = "['voice_name', 'live_instructions', 'model', 'camera', 'session_idle_seconds', 'sounds'].map((id) => document.getElementById(id).closest('.setting, .block').getClientRects().length > 0)";
    assert_eq!(eval(page, shown), json!([false, false, false, false, false, true]));
    eval(page, "document.getElementById('save').click()");
    until(page, "document.getElementById('status').textContent === 'Saved — applies to your next call'", Duration::from_secs(30));
    assert_eq!(first_run::droid_config(&th.home).unwrap()["voice"], "wifedive");
    set(page, "voice", &json!("live"));
    assert_eq!(eval(page, shown), json!([true, true, true, true, true, true]));
    eval(page, "document.getElementById('save').click()");
    until(
        page,
        "document.getElementById('save').disabled && document.getElementById('status').textContent.startsWith('Saved')",
        Duration::from_secs(30),
    );
    wait_for_gpt_live(th);
}

/// GPT Live picked again: the droid's `voice` is saved as `live` (a deadline loop: the status can
/// show before the read-back on a slow machine).
fn wait_for_gpt_live(th: &TestHome) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while first_run::droid_config(&th.home).unwrap().get("voice") == Some(&json!("wifedive")) {
        assert!(std::time::Instant::now() < deadline, "GPT Live was not saved");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(first_run::droid_config(&th.home).unwrap()["voice"], "live");
}

/// The quiet time is put in its range; − and + step it by 5 seconds.
fn clamps_the_quiet_time(page: &mut Cdp) {
    // The quiet time is put in its range when the field is left; empty is
    // the default.
    for (typed, kept) in [("2", "5"), ("99999", "3600"), ("", "30"), ("45", "45")] {
        set(page, "session_idle_seconds", &json!(typed));
        assert_eq!(eval(page, "document.getElementById('session_idle_seconds').value"), kept, "{typed:?}");
    }
    eval(page, "document.querySelector('[data-step=\"5\"]').click()");
    assert_eq!(eval(page, "document.getElementById('session_idle_seconds').value"), "50", "+ adds 5 seconds");
    set(page, "session_idle_seconds", &json!("30"));
    assert_eq!(eval(page, "document.getElementById('save').disabled"), false, "a voice was chosen");
}

/// The voices the droid's Codex listed, Japanese and Korean ones among
/// them, kept as the droid keeps them.
fn keep_codexs_voices(th: &TestHome) {
    let listed = json!({"voices": {"v2": ["marin", "cedar"], "v3": ["juniper", "himari", "miko", "hanul", "haetsal"]}});
    let catalogue = portos_agent::voices::Catalogue::from_codex(&listed).unwrap();
    portos_agent::voices::write(&th.home.instance_data_dir("agent"), &catalogue).unwrap();
}

/// The Voice menu: the account's voice, then every voice Codex lists
/// ([`keep_codexs_voices`]), in its order, each by its name.
fn offers_every_voice_codex_lists(page: &mut Cdp) {
    let voices = eval(page, "[...document.getElementById('voice_name').options].map((o) => [o.value, o.textContent])");
    assert_eq!(
        voices,
        json!([
            ["", "Your ChatGPT account's voice"],
            ["juniper", "Juniper"],
            ["himari", "Himari"],
            ["miko", "Miko"],
            ["hanul", "Hanul"],
            ["haetsal", "Haetsal"]
        ])
    );
    let note = eval(page, "document.getElementById('voice-note').textContent");
    assert!(
        note.as_str().unwrap().starts_with("The GPT-Live voices your Codex lists.") && !note.as_str().unwrap().contains("built-in"),
        "{note}"
    );
}

/// The page's links: the two prompting guides and, in the Wifedive section, the statistics page.
fn links_open_in_the_browser(page: &mut Cdp) {
    let guides = eval(page, "[...document.querySelectorAll('a.guide')].map((a) => [a.id, a.getAttribute('href')])");
    let statistics = portos_tray::wifedive::STATISTICS_PAGE;
    let want =
        json!([["live-guide", settings::VOICE_PROMPTING_GUIDE], ["codex-guide", settings::CODEX_PROMPTING_GUIDE], ["wd-what", statistics]]);
    assert_eq!(guides, want);
}

#[test]
fn the_settings_window_shows_refuses_and_saves_the_droids_settings() {
    let Some(exe) = browser::find_or_skip("the_settings_window_shows_refuses_and_saves_the_droids_settings") else { return };
    let th = home_with_droid();
    keep_codexs_voices(&th);
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let tray = Arc::new(Tray { cli, home: th.home.clone(), agents: Agents::new(None), commands: Mutex::new(vec![]) });
    let server = Server::start(tray.clone());
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    // A headless page has no focus of its own: focus moves as in a window.
    page.call("Emulation.setFocusEmulationEnabled", json!({"enabled": true})).unwrap();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/settings.html", server.port)).unwrap();

    // The settings as they are: the droid's face, its account's voice, the
    // model it was given, nothing else set, and Save off until a change.
    until(&mut page, "document.getElementById('form').getAttribute('aria-busy') === 'false'", Duration::from_secs(30));
    assert_eq!(eval(&mut page, "document.getElementById('character-name').textContent"), "Droid");
    offers_every_voice_codex_lists(&mut page);
    assert_eq!(eval(&mut page, "document.getElementById('model').value"), "gpt-test", "a model Codex does not list yet is kept");
    assert_eq!(eval(&mut page, "document.getElementById('live_instructions').value"), "");
    assert_eq!(eval(&mut page, "document.getElementById('live_instructions-count').textContent"), "0 / 4,000 characters");
    assert_eq!(eval(&mut page, "document.getElementById('camera').checked"), false);
    assert_eq!(eval(&mut page, "document.getElementById('sounds').checked"), true, "sounds are on by default");
    assert_eq!(eval(&mut page, "document.getElementById('session_idle_seconds').value"), "30", "the default, shown");
    assert_eq!(eval(&mut page, "document.getElementById('save').disabled"), true);
    let base = eval(&mut page, "document.getElementById('codex-base').textContent");
    assert!(base.as_str().unwrap().starts_with("# You are Droid"), "what Codex is told already: {base}");
    // A voice with a recording plays a sample; the account's voice has none.
    assert_eq!(eval(&mut page, "document.getElementById('voice-play').disabled"), true);
    set(&mut page, "voice_name", &json!("juniper"));
    assert_eq!(eval(&mut page, "document.getElementById('voice-play').disabled"), false);
    eval(&mut page, "document.getElementById('voice-play').click()");
    until(&mut page, "document.getElementById('voice-play').dataset.played === 'true'", Duration::from_secs(20));

    has_rows_and_no_descriptions(&mut page);
    clamps_the_quiet_time(&mut page);

    eval(&mut page, "document.getElementById('base').open = true");
    keeps_to_the_type_scale(&mut page, "the settings");

    // Too long: the field says so, and nothing is saved. Too short a wait
    // is not refused: the page makes it the shortest.
    set(&mut page, "live_instructions", &json!("a".repeat(4001)));
    set(&mut page, "session_idle_seconds", &json!("3"));
    assert_eq!(eval(&mut page, "document.getElementById('session_idle_seconds').value"), "5");
    assert_eq!(eval(&mut page, "document.getElementById('live_instructions-count').classList.contains('over')"), true);
    assert_eq!(eval(&mut page, "document.getElementById('save').disabled"), false);
    eval(&mut page, "document.getElementById('save').click()");
    until(&mut page, "document.getElementById('live_instructions-error').textContent !== ''", Duration::from_secs(30));
    let error = eval(&mut page, "document.getElementById('live_instructions-error').textContent");
    assert_eq!(error, "live_instructions is 4001 characters; it may have at most 4000");
    assert_eq!(eval(&mut page, "document.getElementById('live_instructions').getAttribute('aria-invalid')"), "true");
    assert_eq!(eval(&mut page, "document.getElementById('session_idle_seconds-error').textContent"), "");
    assert_eq!(eval(&mut page, "document.getElementById('voice_name-error').textContent"), "", "only the wrong fields");
    assert_eq!(eval(&mut page, "document.activeElement.id"), "live_instructions", "the first wrong field has the focus");
    keeps_to_the_type_scale(&mut page, "the settings, with errors");
    let config = first_run::droid_config(&th.home).unwrap();
    assert!(config.get("live_instructions").is_none() && config.get("voice_name").is_none(), "nothing saved: {config:?}");

    // Put right, the settings are saved in the droid's instance.
    set(&mut page, "live_instructions", &json!("You are a pirate.\nSay ahoy."));
    // Typed and saved without leaving the field, it is put in range on Save.
    type_in(&mut page, "session_idle_seconds", "99999");
    set(&mut page, "codex_instructions", &json!("Never shut down the computer."));
    set(&mut page, "codex_reasoning_effort", &json!("high"));
    set(&mut page, "camera", &json!(true));
    set(&mut page, "sounds", &json!(false));
    eval(&mut page, "document.getElementById('save').click()");
    until(&mut page, "document.getElementById('status').textContent === 'Saved — applies to your next call'", Duration::from_secs(30));
    assert_eq!(eval(&mut page, "document.getElementById('save').disabled"), true);
    assert_eq!(eval(&mut page, "document.getElementById('live_instructions-error').textContent"), "");
    let config = first_run::droid_config(&th.home).unwrap();
    assert_eq!(config["live_instructions"], "You are a pirate.\nSay ahoy.");
    assert_eq!(config["codex_instructions"], "Never shut down the computer.");
    assert_eq!(config["codex_reasoning_effort"], "high");
    assert_eq!(config["voice_name"], "juniper");
    assert_eq!(config["camera"], true);
    assert_eq!(config["sounds"], false);
    assert_eq!(config["session_idle_seconds"], 3600);
    assert_eq!(eval(&mut page, "document.getElementById('session_idle_seconds').value"), "3600");
    assert_eq!(config["model"], "gpt-test", "the unchanged settings are kept");
    assert_eq!(config["avatar"], "none");

    // Reset to default, the model back to Codex's and the quiet time
    // emptied: they are unset, and the quiet time shows its default.
    eval(&mut page, "document.querySelector('[data-reset=live_instructions]').click()");
    type_in(&mut page, "session_idle_seconds", "");
    set(&mut page, "model", &json!(""));
    eval(&mut page, "document.getElementById('save').click()");
    until(
        &mut page,
        "document.getElementById('status').textContent === 'Saved — applies to your next call' && document.getElementById('save').disabled",
        Duration::from_secs(30),
    );
    let config = first_run::droid_config(&th.home).unwrap();
    assert!(
        config.get("live_instructions").is_none() && config.get("model").is_none() && config.get("session_idle_seconds").is_none(),
        "{config:?}"
    );
    assert_eq!(eval(&mut page, "document.getElementById('session_idle_seconds').value"), "30");
    assert_eq!(config["codex_instructions"], "Never shut down the computer.");

    picks_the_voice_model(&mut page, &th);

    // Each prompting guide opens in the browser (the tray opens it), not
    // in the window. The page posts each command on its own request, so
    // they may reach the tray in any order.
    links_open_in_the_browser(&mut page);
    eval(&mut page, "document.getElementById('live-guide').click()");
    eval(&mut page, "document.getElementById('codex-guide').click()");
    until_command(&tray, &SettingsCommand::OpenUrl(settings::VOICE_PROMPTING_GUIDE));
    until_command(&tray, &SettingsCommand::OpenUrl(settings::CODEX_PROMPTING_GUIDE));
    assert!(eval(&mut page, "location.pathname").as_str().unwrap().ends_with("/settings.html"), "the window stayed");

    // The Character row's button opens the agents picker; Cancel closes
    // the window.
    eval(&mut page, "document.getElementById('choose-agent').click()");
    eval(&mut page, "document.getElementById('cancel').click()");
    until_command(&tray, &SettingsCommand::ChooseAgent);
    until_command(&tray, &SettingsCommand::Close);

    drop(page);
    drop(browser);
    drop(server);
}

#[test]
fn the_settings_window_says_why_the_settings_did_not_load_and_tries_again() {
    let Some(exe) = browser::find_or_skip("the_settings_window_says_why_the_settings_did_not_load_and_tries_again") else { return };
    // No droid set up: `portos agent settings` refuses.
    let th = TestHome::new();
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let tray = Arc::new(Tray { cli, home: th.home.clone(), agents: Agents::new(None), commands: Mutex::new(vec![]) });
    let server = Server::start(tray.clone());
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/settings.html", server.port)).unwrap();

    // The error card: a title, what happened and what to do in one
    // paragraph, and at the bottom the code, the command's words under
    // Details, and Try again at the right.
    until(&mut page, "!document.getElementById('settings-error').hidden", Duration::from_secs(30));
    let card = browser::error_card(&mut page, "#settings-error");
    assert_eq!(card["role"], "alert", "{card}");
    assert_eq!(card["title"], "Couldn't set up the droid", "{card}");
    assert_eq!(card["code"], "DROID_SETUP_FAILED", "{card}");
    assert_eq!((&card["code_size"], &card["code_below"]), (&json!(12), &json!(true)), "the code, small, at the bottom left: {card}");
    assert_eq!((&card["paragraphs"], &card["dismiss"]), (&json!(1), &Value::Null), "{card}");
    assert_eq!(card["what"], "The droid isn't set up yet.", "{card}");
    assert_eq!(card["fix"], "Run portos agent setup in a terminal, then try again.", "{card}");
    assert_eq!(card["detail"], "there is no droid yet; run `portos agent setup` first", "{card}");
    assert_eq!(card["actions"], json!(["Try again"]), "{card}");
    assert_eq!((&card["last"], &card["right_gap"]), (&json!(true), &json!(0)), "Try again, at the bottom right: {card}");
    assert_eq!(eval(&mut page, "document.getElementById('status').textContent"), "", "the card says it, not the footer");
    // Which build is running, under the footer, whether or not the settings loaded.
    let build = eval(&mut page, "document.getElementById('build-stamp').textContent");
    let build = build.as_str().unwrap();
    let version = format!("{} {} · ", portos_config::PRODUCT_NAME, env!("CARGO_PKG_VERSION"));
    assert!(build.starts_with(&version) && build.contains(" · built 2"), "{build}");
    keeps_to_the_type_scale(&mut page, "the settings, not loaded");
    browser::screenshot(&mut page, "error-card-settings", Some((600, 780)));

    // Try again loads the settings again.
    eval(&mut page, "document.getElementById('settings-retry').click()");
    let deadline = Instant::now() + Duration::from_secs(10);
    while tray.commands.lock().unwrap().iter().filter(|c| **c == SettingsCommand::Load).count() < 2 {
        assert!(Instant::now() < deadline, "Try again did not load: {:?}", tray.commands.lock().unwrap());
        std::thread::sleep(POLL);
    }
    until(&mut page, "!document.getElementById('settings-error').hidden", Duration::from_secs(30));

    drop(page);
    drop(browser);
    drop(server);
}
