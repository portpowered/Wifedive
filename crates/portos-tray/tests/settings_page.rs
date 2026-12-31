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
    let body = format!(
        "schema_version = 1\n[instance]\nid = \"agent\"\nplugin = \"agent\"\nversion = \"0.1.0\"\n[config]\navatar = \"none\"\n\
         wake_engine = \"off\"\nmodel = \"gpt-test\"\ncodex_path = {}\n",
        toml::Value::String(workspace_bin("portos-fake-codex").display().to_string())
    );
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
            SettingsCommand::GrokKey(key, access) => {
                common::grok_key(&self.cli, &self.home, &key, settings::grok::Selection::Settings(access))
            }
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

/// An unset droid shows its default, GPT Live. A profile without the
/// separate Skydive worker cannot switch into a broken call route.
fn picks_the_voice_model(page: &mut Cdp, th: &TestHome) {
    assert_eq!(eval(page, "document.getElementById('voice').value"), "live");
    assert_eq!(
        eval(page, "[...document.getElementById('voice').options].map((o) => [o.value, o.disabled])"),
        json!([["wifedive", true], ["live", false], ["realtime", false], ["grok", false], ["off", false]])
    );
    picks_realtime_and_off(page, th);
    picks_grok_and_back(page, th);
}

fn save_and_read(page: &mut Cdp, th: &TestHome) -> serde_json::Map<String, Value> {
    assert_eq!(eval(page, "document.getElementById('save').disabled"), false);
    eval(page, "document.getElementById('save').click()");
    until(page, "document.getElementById('status').textContent.startsWith('Saved')", Duration::from_secs(30));
    first_run::droid_config(&th.home).unwrap()
}

/// Switch the menu in place, show only supported controls and avoid
/// replacing the saved Live voice with the default of another runtime.
fn picks_realtime_and_off(page: &mut Cdp, th: &TestHome) {
    let visible = "['voice_name','voice-play','camera','live_instructions','model','grok_voice'].map(id => document.getElementById(id).getClientRects().length > 0)";
    set(page, "voice", &json!("realtime"));
    assert_eq!(eval(page, visible), json!([true, false, true, false, true, false]));
    assert_eq!(eval(page, "[...document.getElementById('voice_name').options].map(o => o.value)"), json!(["", "marin", "cedar"]));
    assert_eq!(eval(page, "document.getElementById('voice_name').value"), "");
    assert_eq!(eval(page, "document.getElementById('voice-requirement').innerText.includes('patched Codex')"), true);
    let realtime = save_and_read(page, th);
    assert_eq!(realtime["voice"], "realtime");
    assert_eq!(realtime["voice_name"], "juniper");
    assert!(realtime.get("grok_voice").is_none() && realtime.get("grok_model").is_none());
    set(page, "voice_name", &json!("cedar"));
    set(page, "voice", &json!("live"));
    assert_eq!(eval(page, "document.getElementById('voice_name').value"), "juniper");
    set(page, "voice", &json!("realtime"));
    assert_eq!(eval(page, "document.getElementById('voice_name').value"), "cedar");
    set(page, "voice", &json!("off"));
    assert_eq!(eval(page, visible), json!([false, false, false, false, true, false]));
    let off = save_and_read(page, th);
    assert_eq!(off["voice"], "off");
    assert_eq!(off["voice_name"], "juniper");
    set(page, "voice", &json!("live"));
    assert_eq!(eval(page, "document.getElementById('voice_name').value"), "juniper");
    assert_eq!(save_and_read(page, th)["voice"], "live");
}

/// Switching in either direction retains both providers' choices. Grok
/// has its own catalogue even with no account or daemon.
fn picks_grok_and_back(page: &mut Cdp, th: &TestHome) {
    let visible = "['grok_voice','grok_model','grok_reasoning_effort','grok_instructions','voice_name','camera','model','sounds'].map(id => document.getElementById(id).getClientRects().length > 0)";
    let live = json!([false, false, false, false, true, true, true, true]);
    assert_eq!(eval(page, visible), live);
    set(page, "voice", &json!("grok"));
    set(page, "grok_auth", &json!("api_key"));
    assert_eq!(eval(page, visible), json!([true, true, true, true, false, false, false, true]));
    assert_eq!(eval(page, "document.getElementById('session_idle_seconds').getClientRects().length"), 0);
    assert_eq!(eval(page, "document.getElementById('grok_session_idle_seconds').value"), "20");
    assert_eq!(eval(page, "document.getElementById('grok_session_idle_seconds').getClientRects().length"), 1);
    assert_eq!(eval(page, "document.getElementById('grok_voice').value"), "eve");
    assert_eq!(eval(page, "document.getElementById('grok_model').value"), "grok-voice-latest");
    let voices = eval(page, "[...document.getElementById('grok_voice').options].slice(0, -1).map(o => o.value)");
    assert_eq!(voices, json!(portos_voice::grok::VOICES));
    assert_eq!(eval(page, "document.getElementById('grok-key-setup').hidden"), false);
    let cmd = eval(page, "document.getElementById('grok-key-command').textContent");
    assert!(cmd.as_str().unwrap().ends_with("secrets set agent xai-api-key"));
    assert!(cmd.as_str().unwrap().contains(&format!("--home '{}'", th.path().display())));
    keeps_to_the_type_scale(page, "Grok settings");
    eval(page, "document.getElementById('form').scrollTop = 0");
    browser::screenshot(page, "grok-settings", Some((600, 920)));
    checks_grok_key_before_switching(page, th);
    picks_background_agent(page);
    let switches = ["grok_web_search", "grok_x_search", "grok_live_transcript", "grok_resumption"];
    for id in switches {
        assert_eq!(eval(page, &format!("document.getElementById('{id}').checked")), true);
        set(page, id, &json!(false));
    }
    assert_eq!(eval(page, "document.getElementById('grok_speed').value"), "1");
    set(page, "grok_speed", &json!("1.25"));
    set(page, "grok_session_idle_seconds", &json!("11"));
    set(page, "grok_voice", &json!("custom"));
    assert_eq!(eval(page, "document.getElementById('grok-custom-row').hidden"), false);
    set(page, "grok-custom", &json!("custom_123456"));
    let custom = save_and_read(page, th);
    assert_eq!(custom["grok_voice"], "custom_123456");
    assert_eq!(custom["grok_speed"], 1.25);
    assert_eq!(custom["grok_session_idle_seconds"], 11);
    assert!(custom.get("session_idle_seconds").is_none());
    for id in switches {
        assert_eq!(custom[id], false);
    }
    assert_eq!(eval(page, "document.getElementById('grok-custom').value"), "custom_123456");
    eval(page, "window.portosSettings({grokKey:{ok:true,voices:['eve', 'ara']}})");
    set(page, "grok_voice", &json!("ara"));
    set(page, "grok_model", &json!("grok-voice-3.0"));
    set(page, "grok_reasoning_effort", &json!("high"));
    set(page, "grok_instructions", &json!("Answer briefly."));
    set(page, "grok_agent_instructions", &json!("Check the result."));
    set(page, "grok_agent_model", &json!("grok-4.7-fast"));
    set(page, "grok_camera", &json!(true));
    set(page, "grok_local_tools", &json!(false));
    set(page, "voice", &json!("live"));
    assert_eq!(eval(page, "document.getElementById('voice_name').value"), "juniper");
    set(page, "voice", &json!("grok"));
    assert_eq!(eval(page, "document.getElementById('grok_voice').value"), "ara");
    verify_model_switch(page, th);
    let grok = save_and_read(page, th);
    assert_eq!(grok["voice"], "grok");
    assert_eq!(grok["grok_voice"], "ara");
    assert_eq!(grok["grok_model"], "grok-voice-3.0");
    assert_eq!(grok["grok_reasoning_effort"], "high");
    assert_eq!(grok["grok_instructions"], "Answer briefly.");
    assert_eq!(grok["grok_agent_instructions"], "Check the result.");
    assert_eq!(grok["grok_agent_model"], "grok-4.7-fast");
    assert_eq!(grok["grok_camera"], true);
    assert_eq!(grok["grok_local_tools"], false);
    assert_eq!(grok["voice_name"], "juniper");
    assert_eq!(grok["camera"], true, "preserve the saved GPT Live preference");
    set(page, "voice", &json!("live"));
    assert_eq!(eval(page, visible), live);
    eval(page, "document.getElementById('save').click()");
    until(page, "!document.getElementById('settings-error').hidden", Duration::from_secs(10));
    assert_eq!(browser::error_card(page, "#settings-error")["code"], "CODEX_SIGN_IN_REQUIRED");
    assert_eq!(first_run::droid_config(&th.home).unwrap()["voice"], "grok");
    let codex = th.home.instance_data_dir("agent").join("codex");
    std::fs::create_dir_all(&codex).unwrap();
    std::fs::write(codex.join("auth.json"), "{}").unwrap();
    let back = save_and_read(page, th);
    assert_eq!(back["voice"], "live");
    assert_eq!(back["voice_name"], "juniper");
    assert_eq!(back["grok_voice"], "ara");
}

fn verify_model_switch(page: &mut Cdp, th: &TestHome) {
    // A different agent model needs a new check even though voice did not
    // change. No credential is present, so this stays offline.
    eval(page, "document.getElementById('save').click()");
    until(page, "!document.getElementById('settings-error').hidden", Duration::from_secs(10));
    assert_eq!(browser::error_card(page, "#settings-error")["code"], "GROK_KEY_REQUIRED");
    let config = first_run::droid_config(&th.home).unwrap();
    assert!(config.get("grok_agent_model").is_none());
    assert_eq!(config["grok_voice"], "custom_123456");
    // Model approval is simulated as it was for the speech credential.
    let setup = run(th.path(), &["instances", "update", "agent", "--set", r#"{"grok_agent_model":"grok-4.7-fast"}"#]);
    assert!(setup.status.success(), "{}", String::from_utf8_lossy(&setup.stderr));
}

fn picks_background_agent(page: &mut Cdp) {
    let visible = "['grok_agent_model','grok_camera','grok_local_tools','grok_voice','model','camera','grok_web_search'].map(id => !!document.getElementById(id).getClientRects().length)";
    assert_eq!(eval(page, "document.getElementById('delegate_provider').value"), "auto");
    assert_eq!(eval(page, "document.getElementById('grok_agent_model').value"), "grok-4.7");
    assert_eq!(eval(page, visible), json!([true, true, true, true, false, false, true]));
    set(page, "delegate_provider", &json!("chatgpt"));
    assert_eq!(eval(page, visible), json!([false, false, false, true, true, false, true]));
    set(page, "voice", &json!("realtime"));
    set(page, "voice", &json!("grok"));
    assert_eq!(eval(page, "document.getElementById('delegate_provider').value"), "chatgpt");
    set(page, "delegate_provider", &json!("off"));
    assert_eq!(eval(page, visible), json!([false, false, false, true, false, false, true]));
    set(page, "voice", &json!("live"));
    assert_eq!(eval(page, "document.getElementById('delegate_provider').value"), "auto");
    set(page, "voice", &json!("grok"));
    assert_eq!(eval(page, "document.getElementById('delegate_provider').value"), "off");
    set(page, "delegate_provider", &json!("grok"));
    set(page, "voice", &json!("live"));
    assert_eq!(eval(page, visible), json!([true, true, true, false, false, false, true]));
    set(page, "voice", &json!("off"));
    assert_eq!(eval(page, visible), json!([true, false, true, false, false, false, true]));
    set(page, "voice", &json!("grok"));
    set(page, "delegate_provider", &json!("auto"));
}

fn checks_grok_key_before_switching(page: &mut Cdp, th: &TestHome) {
    assert_eq!(eval(page, "document.getElementById('save').disabled"), true);
    // Spaces make this a local refusal, before any network request.
    set(page, "grok-key", &json!("invalid key"));
    eval(page, "document.getElementById('grok-verify').click()");
    until(page, "document.getElementById('grok-key-error').textContent !== ''", Duration::from_secs(10));
    assert_eq!(eval(page, "document.getElementById('grok-key').value"), "");
    assert_eq!(eval(page, "document.getElementById('save').disabled"), true);
    assert_eq!(first_run::droid_config(&th.home).unwrap()["voice"], "live");
    // Supply the verified state and seed a Grok profile offline. A real
    // provider switch must ask xAI, so the CLI exercises that guard separately.
    let setup = run(th.path(), &["instances", "update", "agent", "--set", r#"{"voice":"grok"}"#]);
    assert!(setup.status.success(), "{}", String::from_utf8_lossy(&setup.stderr));
    eval(page, "window.portosSettings({grokKey:{ok:true,voices:['eve','ara']}})");
    let voices = eval(page, "[...document.getElementById('grok_voice').options].map(o => o.value)");
    assert_eq!(voices, json!(["eve", "ara", "custom"]));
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

fn check_grok_agent_only_catalogue(page: &mut Cdp) {
    set(page, "voice", &json!("off"));
    set(page, "delegate_provider", &json!("grok"));
    let check = eval(page, "window.outgoing.at(-1)");
    assert_eq!(check["cmd"], "grok-verify-account");
    assert_eq!(check["speech"], false);
    assert!(check["agentModel"].is_string());
    eval(page, "window.portosSettings({grokAccount:{phase:'ready', voices:[]}})");
    set(page, "voice", &json!("grok"));
    let menu = eval(page, "[...document.getElementById('grok_voice').options].map(o => o.value)");
    for name in ["eve", "ara", "custom"] {
        assert!(menu.as_array().unwrap().contains(&json!(name)), "missing {name}");
    }
    assert_eq!(eval(page, "document.getElementById('grok_voice').value"), "eve");
}

/// Exercise the public device-flow messages without a real account, a
/// system browser launch or a request to xAI.
#[test]
fn grok_account_checks_before_switching_and_discards_cancelled_approvals() {
    let Some(exe) = browser::find_or_skip("grok_account_device_code") else { return };
    let th = home_with_droid();
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let tray = Arc::new(Tray { cli, home: th.home.clone(), agents: Agents::new(None), commands: Mutex::new(vec![]) });
    let mut state = settings::load(&tray.cli, &th.home, &tray.agents);
    state["loaded"]["grokAccountAvailable"] = json!(true);
    let server = Server::start(tray);
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    let ipc = r"
        window.outgoing = [];
        window.ipc = {postMessage: body => window.outgoing.push(JSON.parse(body))};
        Object.defineProperty(navigator, 'clipboard', {value:{writeText: async value => window.copied = value}});
    ";
    page.open_with(ipc, &format!("http://127.0.0.1:{}/settings.html", server.port)).unwrap();
    until(&mut page, "typeof window.portosSettings === 'function'", Duration::from_secs(30));
    let load = format!("window.portosSettings({state})");
    eval(&mut page, &load);
    let save = "document.getElementById('save').disabled";
    let last = "window.outgoing.at(-1)";
    assert_eq!(eval(&mut page, save), true);
    set(&mut page, "camera", &json!(true));
    eval(&mut page, "document.getElementById('save').click()");
    assert_eq!(eval(&mut page, last)["changes"], json!({"camera":true}), "suggesting account must not change unrelated settings");
    eval(&mut page, &load);
    set(&mut page, "voice", &json!("grok"));
    assert_eq!(eval(&mut page, "document.getElementById('grok_auth').value"), "account");
    assert_eq!(eval(&mut page, "document.getElementById('grok-key-block').hidden"), true);
    assert_eq!(eval(&mut page, save), true);
    let sign_in = "document.getElementById('grok-sign-in').click()";
    eval(&mut page, sign_in);
    assert_eq!(eval(&mut page, last), json!({"cmd":"grok-sign-in","speech":true,"agentModel":"grok-4.7"}));
    eval(&mut page, "window.portosSettings({grokAccount:{phase:'device',url:'https://auth.x.ai/device',code:'DEMO-CODE'}})");
    keeps_to_the_type_scale(&mut page, "Grok account");
    browser::screenshot(&mut page, "grok-account", Some((600, 920)));
    eval(&mut page, "document.getElementById('grok-copy').click()");
    assert_eq!(eval(&mut page, "window.copied"), "DEMO-CODE");
    eval(&mut page, "document.getElementById('grok-open').click()");
    assert_eq!(eval(&mut page, last), json!({"cmd":"grok-open"}), "the page sends no URL");
    eval(&mut page, "document.getElementById('grok-stop').click()");
    let approve = "window.portosSettings({grokAccount:{phase:'approved',request:7}})";
    eval(&mut page, approve);
    assert_eq!(eval(&mut page, last), json!({"cmd":"grok-cancel"}), "cancelled approvals do not commit");
    assert_eq!(eval(&mut page, "document.getElementById('grok-code').textContent"), "");
    assert_eq!(eval(&mut page, save), true);
    eval(&mut page, sign_in);
    eval(&mut page, "window.portosSettings({grokAccount:{phase:'error',message:'This plan lacks voice access.'}})");
    assert_eq!(eval(&mut page, "document.getElementById('grok-account-error').innerText"), "This plan lacks voice access.");
    assert_eq!(eval(&mut page, save), true);
    eval(&mut page, sign_in);
    eval(&mut page, approve);
    assert_eq!(eval(&mut page, last), json!({"cmd":"grok-commit", "request":7}));
    assert_eq!(eval(&mut page, "document.getElementById('cancel').disabled"), true);
    assert_eq!(eval(&mut page, "document.getElementById('grok-stop').hidden"), true);
    eval(&mut page, "window.portosSettings({grokAccount:{phase:'ready', voices:['eve','ara']}})");
    assert_eq!(eval(&mut page, save), false);
    eval(&mut page, "document.getElementById('save').click()");
    assert_eq!(eval(&mut page, last)["changes"], json!({"voice":"grok", "grok_auth":"account"}));
    state["loaded"]["grokAccountSet"] = json!(true);
    state["loaded"]["voice"] = json!("grok");
    state["loaded"]["settings"]["voice"] = json!("grok");
    state["loaded"]["settings"]["grok_auth"] = json!("account");
    eval(&mut page, &format!("window.portosSettings({state})"));
    assert_eq!(eval(&mut page, "document.getElementById('grok-account-status').innerText"), "Grok account saved");
    // Verifying only the background agent must not replace the voice menu with
    // an empty catalogue. Switching back works without reopening Settings.
    check_grok_agent_only_catalogue(&mut page);
    eval(&mut page, &format!("window.portosSettings({state})"));
    set(&mut page, "grok_voice", &json!("ara"));
    assert_eq!(eval(&mut page, save), false, "editing a voice with the existing account can work offline");
    eval(&mut page, "document.getElementById('grok-sign-out').click()");
    assert_eq!(eval(&mut page, "document.getElementById('grok-confirm').hidden"), false);
    eval(&mut page, "document.getElementById('grok-confirm-out').click()");
    assert_eq!(eval(&mut page, last), json!({"cmd":"grok-sign-out", "confirmed":true}));
    eval(&mut page, "window.portosSettings({grokAccount:{phase:'signed-out'}})");
    assert_eq!(eval(&mut page, "document.getElementById('grok-sign-out').hidden"), true);
    assert_eq!(eval(&mut page, save), true);

    // A rejected stored key and a pending replacement. Browsing providers
    // cannot send the draft, even though it would normally recheck the key.
    state["loaded"]["grokKeySet"] = json!(true);
    state["loaded"]["grokAccountSet"] = json!(false);
    eval(&mut page, &format!("window.portosSettings({state})"));
    set(&mut page, "grok_auth", &json!("api_key"));
    assert_eq!(eval(&mut page, last)["key"], "");
    eval(&mut page, "window.portosSettings({grokKey:{message:'Check failed'}}); window.outgoing = []");
    set(&mut page, "grok-key", &json!("draft-key"));
    set(&mut page, "delegate_provider", &json!("off"));
    assert_eq!(eval(&mut page, "window.outgoing"), json!([]));
    eval(&mut page, "document.getElementById('grok-verify').click()");
    assert_eq!(eval(&mut page, last), json!({"cmd":"grok-key","key":"draft-key","speech":true,"agentModel":null}));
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
