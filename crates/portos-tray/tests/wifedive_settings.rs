//! The Wifedive section of the Droid settings window (`assets/settings-wifedive.js`) in a headless
//! browser, with the tray's own handlers (`settings::load` and `settings::save`, which run `portos
//! agent settings` and `portos instances update wifedive`), as `settings_page.rs` drives the rest
//! of the window. No daemon: the instance files change for the next start, and with no worker to
//! list the displays the section offers the primary one.
//!
//! The section shows only with a `wifedive` instance. A new display grant needs the "I understand"
//! tick (refused where it is otherwise, nothing saved); the microphone, the administrator-prompt
//! wait (in seconds, put in its range) and usage statistics are saved together in the instance,
//! and "See exactly what is sent" opens the statistics page. Needs `cargo build --workspace`
//! first, and Chrome or Edge (skipped without one, except in CI).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;
#[cfg(windows)]
#[path = "wifedive_settings/hotkey_report.rs"]
mod hotkey_report;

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
use portos_tray::portos::{self, Cli};
use portos_tray::settings::{self, Command as SettingsCommand};
use portos_tray::wifedive::{self, STATISTICS_PAGE};
use serde_json::{Value, json};

const POLL: Duration = Duration::from_millis(100);
const WAIT: Duration = Duration::from_secs(20);

fn run(home: &Path, args: &[&str]) -> Output {
    Command::new(workspace_bin("portos")).arg("--home").arg(home).args(args).stdin(Stdio::null()).output().unwrap()
}

/// Installs the plugin in `dir` (its `plugin.toml`, schema and `worker`) and writes its instance.
fn install(th: &TestHome, dir: &str, worker: &str, instance: &str) {
    let rel = th.path().join(format!("{dir}-release"));
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../{dir}/plugin"));
    std::fs::create_dir_all(rel.join("bin")).unwrap();
    for f in ["plugin.toml", "config.schema.json"] {
        std::fs::copy(src.join(f), rel.join(f)).unwrap();
    }
    let exe = format!("{worker}{}", std::env::consts::EXE_SUFFIX);
    std::fs::copy(workspace_bin(worker), rel.join("bin").join(exe)).unwrap();
    let o = run(th.path(), &["plugin", "install", "--from", rel.to_str().unwrap()]);
    assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let id = instance.split('"').nth(1).unwrap();
    std::fs::write(th.home.instances_dir().join(format!("{id}.toml")), instance).unwrap();
}

const DROID: &str = "schema_version = 1\n[instance]\nid = \"agent\"\nplugin = \"agent\"\nversion = \"0.1.0\"\n[config]\n\
                     avatar = \"none\"\nwake_engine = \"off\"\nmodel = \"gpt-test\"\nvoice = \"wifedive\"\n";
const WIFEDIVE: &str = "schema_version = 1\n[instance]\nid = \"wifedive\"\nplugin = \"wifedive\"\nversion = \"0.1.0\"\n[config]\n\
                        display = \"off\"\nendpoint = \"http://127.0.0.1:9\"\n";

/// A voice switch can check both the app's Codex home and the droid's
/// private one. Neither may use the account of the person running this test.
struct TestSettings<'a>(&'a Cli);

impl portos::Portos for TestSettings<'_> {
    fn run(&self, args: &[&str]) -> std::io::Result<portos::Output> {
        let result = Command::new(&self.0.exe)
            .arg("--home")
            .arg(&self.0.home)
            .env("CODEX_HOME", self.0.home.join("test-codex"))
            .env("PORTOS_ERROR_FORMAT", "json")
            .args(args)
            .stdin(Stdio::null())
            .output()?;
        Ok(portos::Output {
            code: result.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&result.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&result.stderr).into_owned(),
        })
    }

    fn start_daemon(&self) -> std::io::Result<()> {
        panic!("settings need no daemon")
    }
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
            SettingsCommand::Hotkey => settings::hotkey_status(&self.cli, &self.home),
            SettingsCommand::ForgetHistory => portos_tray::wifedive_settings::forget_history(&self.cli),
            SettingsCommand::DeleteData => portos_tray::wifedive_settings::delete_data(&self.cli),
            SettingsCommand::Save(changes) => settings::save(&TestSettings(&self.cli), &self.home, &self.agents, &changes),
            _ => json!({}),
        }
    }
}

#[test]
fn delete_requires_confirmation_lists_recordings_and_offers_no_sign_out() {
    assert!(SettingsCommand::parse(r#"{"cmd":"settings-delete-data"}"#).is_none());
    let Some(exe) = browser::find_or_skip("wifedive_delete") else { return };
    let th = TestHome::new();
    install(&th, "portos-agent", "portos-agent-worker", DROID);
    install(&th, "portos-skydive", "portos-skydive-worker", WIFEDIVE);
    let cli = common::wifedive::cli(&th);
    let tray = Arc::new(Tray { cli, home: th.home.clone(), agents: Agents::new(None), commands: Mutex::new(vec![]) });
    let server = Server::start(tray);
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/settings.html", server.port)).unwrap();
    until(&mut page, "!document.getElementById('wd-section').hidden", WAIT);
    // Leave startup IPC alone. Capture just the confirmed command after the form has loaded.
    eval(
        &mut page,
        r"(() => {
        window.sent = [];
        const post = window.ipc.postMessage;
        window.ipc.postMessage = body => {
            const msg = JSON.parse(body);
            if (['settings-delete-data','settings-forget-history'].includes(msg.cmd)) window.sent.push(msg);
            else post(body);
        };
        window.el = name => document.getElementById('wd-' + name);
    })()",
    );
    // No sign-in note and no Sign out: wifedive uses the droid's sign-in (owner decision).
    assert_eq!(eval(&mut page, "el('sign-in') === null && !document.body.innerText.includes('Sign out')"), true);
    set(&mut page, "wd-wait", &json!("99"));
    check_forget_history(&mut page);
    eval(&mut page, "el('delete').click()");
    assert_eq!(eval(&mut page, "el('forget-result').hidden"), true);
    assert_eq!(eval(&mut page, "!el('delete-confirm').hidden && el('delete-confirm').innerText.includes('recordings')"), true);
    eval(&mut page, "el('cancel-delete').click()");
    assert_eq!(eval(&mut page, "el('delete-confirm').hidden && sent.length === 0"), true);
    eval(&mut page, "el('delete').click(); el('confirm-delete').click(); el('confirm-delete').click()");
    assert_eq!(eval(&mut page, "sent"), json!([{"cmd":"settings-delete-data","confirmed":true}]));
    assert_eq!(eval(&mut page, "document.getElementById('save').disabled"), true);
    eval(&mut page, "portosSettings({deleteResult:{error:{reason:'SKYDIVE_BUSY',type:'OVERLOADED'}}})");
    assert_eq!(eval(&mut page, "el('delete-result').innerText"), "End the call first");
    eval(&mut page, "el('delete').click(); el('confirm-delete').click()");
    eval(&mut page, "portosSettings({deleteResult:{removed:['recordings','traces'],analytics:{sent:[]}}})");
    assert_eq!(eval(&mut page, "[...el('delete-result').querySelectorAll('li')].map(i => i.textContent)"), json!(["recordings", "traces"]));
    assert_eq!(eval(&mut page, "!el('delete-result').hidden && el('forget-result').hidden"), true);
    eval(&mut page, "el('forget').click()");
    assert_eq!(eval(&mut page, "!el('forget-confirm').hidden && el('delete-result').hidden"), true);
    assert_eq!(eval(&mut page, "el('wait').value"), "99");
    assert_eq!(eval(&mut page, "document.getElementById('save').disabled"), false);
}

fn check_forget_history(page: &mut Cdp) {
    assert!(SettingsCommand::parse(r#"{"cmd":"settings-forget-history"}"#).is_none());
    assert!(SettingsCommand::parse(r#"{"cmd":"settings-forget-history","confirmed":"true"}"#).is_none());
    assert_eq!(SettingsCommand::parse(r#"{"cmd":"settings-forget-history","confirmed":true}"#), Some(SettingsCommand::ForgetHistory));
    let stats = eval(page, "el('sent-list').textContent");
    eval(page, "el('delete').click(); el('forget').click()");
    assert_eq!(eval(page, "el('delete-confirm').hidden && !el('forget-confirm').hidden"), true);
    assert_eq!(eval(page, "el('forget-confirm').innerText.includes('start fresh')"), true);
    eval(page, "el('cancel-forget').click()");
    assert_eq!(eval(page, "el('forget-confirm').hidden && sent.length === 0"), true);
    eval(page, "el('forget').click(); el('confirm-forget').click(); el('confirm-forget').click()");
    assert_eq!(eval(page, "sent"), json!([{"cmd":"settings-forget-history","confirmed":true}]));
    assert_eq!(eval(page, "el('delete').disabled && document.getElementById('save').disabled"), true);
    eval(page, "portosSettings({deleteResult:{error:{reason:'SKYDIVE_BUSY',type:'OVERLOADED'}}})");
    assert_eq!(eval(page, "el('forget-result').innerText"), "End the call first");
    eval(page, "el('forget').click(); el('confirm-forget').click()");
    eval(page, "portosSettings({deleteResult:{removed:['tasks, notes and history']}}); sent.length = 0");
    assert_eq!(eval(page, "!el('forget-result').hidden && el('forget-result').innerText.includes('start fresh')"), true);
    let unchanged = eval(page, "el('sent-list').textContent") == stats;
    assert!(unchanged, "forgetting history changed the statistics list");
    assert_eq!(eval(page, "el('wait').value"), "99");
}

impl common::Respond for Tray {
    fn respond(&self, stream: TcpStream) {
        common::answer(stream, &self.agents, |body| self.command(body));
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

fn keeps_to_the_type_scale(page: &mut Cdp, at: &str) {
    let problems = browser::type_scale_problems(page, "");
    assert!(problems.is_empty(), "{at}:\n{}", problems.join("\n"));
}

fn eval(page: &mut Cdp, expression: &str) -> Value {
    page.eval(expression).unwrap()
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

fn config(home: &Home) -> serde_json::Map<String, Value> {
    wifedive::config(home).unwrap()
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ok() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(POLL);
    }
}

fn save(page: &mut Cdp) {
    until(page, "!document.getElementById('save').disabled", WAIT);
    eval(page, "document.getElementById('save').click()");
}

/// Neither an unconfirmed display grant nor an unsaved recording choice
/// follows the user into another provider's settings.
fn switch_without_applying_hidden_changes(page: &mut Cdp, home: &Home) {
    let before = config(home);
    set(page, "wd-display", &json!("primary"));
    set(page, "wd-record", &json!(true));
    set(page, "voice", &json!("grok"));
    assert_eq!(eval(page, "document.getElementById('wd-record').getClientRects().length"), 0);
    assert_eq!(eval(page, "document.getElementById('save').disabled"), true, "Grok needs a verified key");
    // Off still uses the droid's private Codex for typed tasks.
    set(page, "voice", &json!("off"));
    eval(
        page,
        "window.mics = 0; const gum = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices); navigator.mediaDevices.getUserMedia = (...args) => { window.mics++; return gum(...args); }; true",
    );
    save(page);
    until(page, "document.getElementById('status').textContent.startsWith('Saved')", WAIT);
    assert_eq!(first_run::droid_config(home).unwrap()["voice"], "off");
    assert_eq!(eval(page, "window.mics"), 0, "hidden microphone list didn't request permission");
    assert_eq!(config(home), before);
    set(page, "voice", &json!("wifedive"));
    assert_eq!(eval(page, "window.mics"), 1);
    save(page);
    until(page, "document.getElementById('status').textContent.startsWith('Saved')", WAIT);
    assert_eq!(eval(page, "document.getElementById('wd-display').value"), "off");
    assert_eq!(eval(page, "document.getElementById('wd-record').checked"), false);
}

/// A new grant: the tick shows, and without it nothing is saved. **Screen...** brings the display
/// setting into focus.
fn grants_the_screen_with_the_tick(page: &mut Cdp, home: &Home) {
    eval(page, "document.activeElement.blur(); window.PortosWifediveSettings.focusScreen()");
    assert_eq!(eval(page, "document.activeElement.id"), "wd-display", "Screen... focuses the display setting");
    set(page, "wd-display", &json!("primary"));
    assert_eq!(eval(page, "document.getElementById('wd-understand').hidden"), false);
    save(page);
    until(page, "document.getElementById('wd-display-error').textContent.startsWith('Tick')", WAIT);
    assert_eq!(config(home).get("display"), Some(&json!("off")), "nothing saved");
    set(page, "wd-ok", &json!(true));
    save(page);
    until(page, "document.getElementById('status').textContent.startsWith('Saved')", WAIT);
    assert_eq!(config(home).get("display"), Some(&json!("primary")));
    assert_eq!(eval(page, "document.getElementById('wd-understand').hidden"), true, "granted: no tick to ask for");
}

/// The microphone, the wait (put in its range) and statistics off: one save. Back to the default
/// wait, the key goes.
fn saves_the_rest_in_one_save(page: &mut Cdp, home: &Home) {
    until(page, "[...document.getElementById('wd-microphone').options].some((o) => o.value.startsWith('Fake'))", WAIT);
    let fake = eval(page, "[...document.getElementById('wd-microphone').options].find((o) => o.value.startsWith('Fake')).value");
    set(page, "wd-microphone", &fake);
    set(page, "wd-wait", &json!("9999"));
    assert_eq!(eval(page, "document.getElementById('wd-wait').value"), "600");
    set(page, "wd-analytics", &json!(false));
    assert_eq!(eval(page, "document.getElementById('wd-record').checked"), false, "not recorded by default");
    set(page, "wd-record", &json!(true));
    assert_eq!(eval(page, "document.getElementById('wd-perf').checked"), false, "no performance panel by default");
    set(page, "wd-perf", &json!(true));
    save(page);
    wait_for("the section was not saved", || config(home).get("analytics") == Some(&json!(false)));
    let saved = config(home);
    assert_eq!((saved.get("microphone"), saved.get("secure_desktop_wait_ms")), (Some(&fake), Some(&json!(600_000))), "{saved:?}");
    assert_eq!(saved.get("record"), Some(&json!(true)), "{saved:?}");
    assert_eq!(saved.get("performance_stats"), Some(&json!(true)), "{saved:?}");
    assert_eq!(saved.get("endpoint"), Some(&json!("http://127.0.0.1:9")), "the rest of the config is kept");
    until(page, "document.getElementById('status').textContent.startsWith('Saved')", WAIT);
    set(page, "wd-wait", &json!("30"));
    save(page);
    wait_for("the default wait was not saved", || !config(home).contains_key("secure_desktop_wait_ms"));
}

#[test]
fn the_wifedive_section_grants_the_screen_with_the_tick_and_saves_the_rest_together() {
    let Some(exe) = browser::find_or_skip("the_wifedive_section") else { return };
    let th = TestHome::new();
    for profile in [th.home.instance_data_dir("agent").join("codex"), th.path().join("test-codex")] {
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("auth.json"), "{}").unwrap();
    }
    let fake = toml::Value::String(workspace_bin("portos-fake-codex").display().to_string());
    install(&th, "portos-agent", "portos-agent-worker", &format!("{DROID}codex_path = {fake}\n"));
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let tray = Arc::new(Tray { cli, home: th.home.clone(), agents: Agents::new(None), commands: Mutex::new(vec![]) });
    let server = Server::start(tray.clone());
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/settings.html", server.port)).unwrap();

    // No wifedive instance: no section.
    until(&mut page, "document.getElementById('form').getAttribute('aria-busy') === 'false'", WAIT);
    assert_eq!(eval(&mut page, "document.getElementById('wd-section').hidden"), true);
    install(&th, "portos-skydive", "portos-skydive-worker", WIFEDIVE);
    eval(&mut page, "window.ipc.postMessage(JSON.stringify({ cmd: 'settings-load' }))");
    until(&mut page, "!document.getElementById('wd-section').hidden", WAIT);
    // Skydive: GPT Live's own settings are not shown.
    assert_eq!(eval(&mut page, "document.getElementById('voice').value"), "wifedive");
    let shown = "['voice_name', 'live_instructions', 'codex_instructions', 'model', 'camera', 'session_idle_seconds', 'sounds', 'wd-record'].map((id) => document.getElementById(id).closest('.setting, .block').getClientRects().length > 0)";
    assert_eq!(eval(&mut page, shown), json!([false, false, false, false, false, false, true, true]));
    assert_eq!(eval(&mut page, "document.getElementById('wd-display').value"), "off");
    assert_eq!(eval(&mut page, "[...document.getElementById('wd-display').options].map((o) => o.value)"), json!(["off", "primary"]));
    assert_eq!(eval(&mut page, "document.getElementById('wd-wait').value"), "30", "the default, in seconds");
    assert_eq!(eval(&mut page, "document.getElementById('wd-analytics').checked"), true, "on by default");
    assert_eq!(eval(&mut page, "document.getElementById('wd-hotkey').textContent"), "Off");
    assert_eq!(eval(&mut page, "window.PortosWifediveSettings.changes()"), Value::Null);
    sections_are_grouped(&mut page);
    controls_share_the_tokens(&mut page, &th.home);
    keeps_to_the_type_scale(&mut page, "the wifedive section");
    let rows = eval(
        &mut page,
        "[...document.querySelectorAll('main .setting')].filter((r) => r.getClientRects().length).map((r) => Math.round(r.getBoundingClientRect().height))",
    );
    let rows: Vec<u64> = serde_json::from_value(rows).unwrap();
    assert!(rows.iter().all(|h| *h == rows[0]), "the section's rows are the window's height: {rows:?}");

    switch_without_applying_hidden_changes(&mut page, &th.home);
    grants_the_screen_with_the_tick(&mut page, &th.home);
    saves_the_rest_in_one_save(&mut page, &th.home);
    eval(&mut page, "document.getElementById('wd-open-folder').click()");
    wait_for("Open folder did not ask the tray", || tray.commands.lock().unwrap().contains(&SettingsCommand::OpenFolder));
    eval(&mut page, "document.getElementById('wd-open-timings').click()");
    wait_for("Call timings did not ask the tray", || tray.commands.lock().unwrap().contains(&SettingsCommand::OpenTimings));
    eval(&mut page, "document.getElementById('wd-what').click()");
    wait_for("See exactly what is sent did not ask the tray", || {
        tray.commands.lock().unwrap().contains(&SettingsCommand::OpenUrl(STATISTICS_PAGE))
    });
}

/// The headings, in order, and the settings under each.
fn sections_are_grouped(page: &mut Cdp) {
    let headings = "[...document.querySelectorAll('main section')].filter((s) => s.getClientRects().length).map((s) => s.querySelector('h2').textContent)";
    assert_eq!(
        eval(page, headings),
        json!([
            "Voice model",
            "Character & voice",
            "Computer access",
            "Behaviour",
            "Screen and microphone",
            "Data / History",
            "Ease of use",
            "Analytics"
        ])
    );
    let under = "Object.fromEntries(['voice', 'computer-apply', 'sounds', 'wd-display', 'wd-microphone', 'wd-wait', 'wd-record', 'wd-forget', 'wd-delete', 'wd-hotkey', 'wd-perf', 'wd-analytics', 'wd-sent-list'].map((id) => [id, document.getElementById(id).closest('section').querySelector('h2').textContent]))";
    assert_eq!(
        eval(page, under),
        json!({
            "voice": "Voice model", "computer-apply": "Computer access", "sounds": "Behaviour", "wd-display": "Screen and microphone", "wd-microphone": "Screen and microphone",
            "wd-wait": "Screen and microphone", "wd-record": "Data / History", "wd-forget": "Data / History", "wd-delete": "Data / History",
            "wd-hotkey": "Ease of use", "wd-perf": "Ease of use", "wd-analytics": "Analytics", "wd-sent-list": "Analytics"
        })
    );
}

/// Every button, select, field and switch has the same border colour, radius and background (the
/// tokens), a switch that is on is not the brand yellow, and descriptions sit right under their setting.
fn controls_share_the_tokens(page: &mut Cdp, home: &Home) {
    let look = r"(() => {
      const visible = (e) => e.getClientRects().length > 0;
      const css = (e) => { const c = getComputedStyle(e); return [c.borderTopColor, c.borderTopWidth, c.borderTopLeftRadius, c.backgroundColor].join('|'); };
      const boxes = [...document.querySelectorAll('select, textarea, .stepper, input.short, button.icon, button.keys, #wd-hotkey-off, #wd-forget, #wd-delete, #wd-open-folder, #wd-open-timings, #cancel')].filter(visible);
      return { names: boxes.map((e) => e.id || e.className || e.tagName), looks: [...new Set(boxes.map(css))] };
    })()";
    let found = eval(page, look);
    let looks = found["looks"].as_array().unwrap();
    assert_eq!(looks.len(), 1, "one look for every control, got {looks:?} for {}", found["names"]);
    // A switch that is on: near-black, not the brand yellow, and its track and border agree.
    eval(page, "document.getElementById('wd-record').nextElementSibling.style.transition = 'none'");
    set(page, "wd-record", &json!(true));
    let track = eval(
        page,
        "(() => { const c = getComputedStyle(document.getElementById('wd-record').nextElementSibling); return [c.backgroundColor, c.borderTopColor]; })()",
    );
    let yellow = eval(
        page,
        "(() => { const e = document.createElement('i'); e.style.color = 'var(--color-primary)'; document.body.append(e); const c = getComputedStyle(e).color; e.remove(); return c; })()",
    );
    assert_ne!(track[0], yellow, "on is not the primary yellow");
    assert_eq!(track[0], track[1]);
    set(page, "wd-record", &json!(false));
    // Descriptions: small, light and directly under the row they describe.
    let help = eval(
        page,
        "(() => { const n = document.getElementById('wd-record-note'); const row = document.getElementById('wd-record').closest('.setting'); const c = getComputedStyle(n); const gap = n.getBoundingClientRect().top - row.getBoundingClientRect().bottom; return { gap, size: parseFloat(c.fontSize), muted: c.color !== getComputedStyle(row).color, next: row.nextElementSibling === n || row.nextElementSibling.id === 'wd-record-error' }; })()",
    );
    assert!(help["gap"].as_f64().unwrap() <= 4.0, "{help}");
    assert!(help["size"].as_f64().unwrap() < 14.0 && help["muted"] == true && help["next"] == true, "{help}");
    // The data folder, under Data / History.
    let folder = home.instance_data_dir("wifedive").display().to_string();
    assert_eq!(eval(page, "document.getElementById('wd-data-folder').textContent"), folder.as_str());
    assert_eq!(
        eval(page, "document.getElementById('wd-open-folder').closest('section').querySelector('h2').textContent"),
        "Data / History"
    );
}

/// Presses `combo` (`ctrl+alt+w`, `shift+f9`, `escape`) on the shortcut control.
fn press(page: &mut Cdp, combo: &str) {
    let parts: Vec<&str> = combo.split('+').collect();
    let key = parts[parts.len() - 1];
    let code = match key {
        "escape" => "Escape".to_owned(),
        "control" | "alt" | "shift" => key[..1].to_uppercase() + &key[1..],
        k if k.len() == 1 => format!("Key{}", k.to_uppercase()),
        k => k.to_uppercase(),
    };
    let key = if key == code.to_lowercase() { code.as_str() } else { key };
    let has = |m: &str| parts[..parts.len() - 1].contains(&m);
    eval(
        page,
        &format!(
            "document.getElementById('wd-hotkey').dispatchEvent(new KeyboardEvent('keydown', {{ key: '{key}', code: '{code}', ctrlKey: {}, altKey: {}, shiftKey: {}, bubbles: true, cancelable: true }}))",
            has("ctrl"),
            has("alt"),
            has("shift")
        ),
    );
}

fn shortcut_text(page: &mut Cdp) -> Value {
    eval(page, "document.getElementById('wd-hotkey').textContent")
}

/// The shortcut control records the next combination, saves it, and cancels on Escape. A refused one is not kept.
#[test]
fn the_shortcut_control_records_the_pressed_combination() {
    let Some(exe) = browser::find_or_skip("shortcut_capture") else { return };
    let th = TestHome::new();
    install(&th, "portos-agent", "portos-agent-worker", DROID);
    install(&th, "portos-skydive", "portos-skydive-worker", WIFEDIVE);
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let tray = Arc::new(Tray { cli, home: th.home.clone(), agents: Agents::new(None), commands: Mutex::new(vec![]) });
    let server = Server::start(tray);
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/settings.html", server.port)).unwrap();
    until(&mut page, "!document.getElementById('wd-section').hidden", WAIT);
    eval(
        &mut page,
        r"(() => {
        window.sent = [];
        window.hold = true;
        const post = window.ipc.postMessage;
        window.ipc.postMessage = body => {
            const msg = JSON.parse(body);
            if (window.hold && msg.cmd === 'settings-save') window.sent.push(msg.changes); else post(body);
        };
    })()",
    );
    let label = "document.getElementById('wd-hotkey').getAttribute('aria-label')";
    assert_eq!(shortcut_text(&mut page), "Off");
    assert!(eval(&mut page, label).as_str().unwrap().contains("Talk or end call shortcut: off"));
    assert_eq!(eval(&mut page, "document.getElementById('wd-hotkey').tagName"), "BUTTON", "keyboard reachable");
    assert_eq!(eval(&mut page, "document.getElementById('wd-hotkey-off').hidden"), true, "no clear button while the shortcut is off");
    assert_eq!(eval(&mut page, "document.getElementById('wd-hotkey-off').getClientRects().length"), 0);

    // Click, then Escape: nothing recorded.
    eval(&mut page, "document.getElementById('wd-hotkey').click()");
    assert_eq!(shortcut_text(&mut page), "Press the shortcut…");
    press(&mut page, "escape");
    assert_eq!(shortcut_text(&mut page), "Off");
    assert_eq!(eval(&mut page, "sent"), json!([]));

    // A modifier alone and a bare letter are not a shortcut.
    eval(&mut page, "document.getElementById('wd-hotkey').click()");
    press(&mut page, "shift");
    assert_eq!(shortcut_text(&mut page), "Press the shortcut…", "still waiting");
    press(&mut page, "a");
    assert_eq!(shortcut_text(&mut page), "Press the shortcut…");
    assert_ne!(eval(&mut page, "document.getElementById('wd-hotkey-error').textContent"), "");

    // Ctrl+Alt+W: shown as keycaps and saved.
    press(&mut page, "ctrl+alt+w");
    assert_eq!(eval(&mut page, "[...document.querySelectorAll('#wd-hotkey kbd')].map((k) => k.textContent)"), json!(["Ctrl", "Alt", "W"]));
    assert_eq!(eval(&mut page, "sent"), json!([{"wifedive": {"hotkey": "ctrl+alt+w"}}]));
    assert!(eval(&mut page, label).as_str().unwrap().contains("Ctrl plus Alt plus W"));

    // The backend refuses (here: no worker to confirm it): the saved choice shows again, with a reason.
    // A fresh window (the held save never answered), now talking to the real tray.
    page.open_with(IPC, &format!("http://127.0.0.1:{}/settings.html", server.port)).unwrap();
    until(&mut page, "!document.getElementById('wd-section').hidden && document.getElementById('wd-hotkey').textContent === 'Off'", WAIT);
    eval(&mut page, "document.getElementById('wd-hotkey').click()");
    press(&mut page, "shift+f9");
    until(&mut page, "document.getElementById('wd-hotkey-error').textContent !== ''", WAIT);
    until(&mut page, "document.getElementById('wd-hotkey').textContent === 'Off'", WAIT);
    assert!(!config(&th.home).contains_key("hotkey"), "nothing was saved");
}

/// Off clears the shortcut and saves.
#[test]
fn the_off_button_clears_the_shortcut() {
    let Some(exe) = browser::find_or_skip("shortcut_off") else { return };
    let th = TestHome::new();
    install(&th, "portos-agent", "portos-agent-worker", DROID);
    install(&th, "portos-skydive", "portos-skydive-worker", WIFEDIVE);
    std::fs::write(th.home.instances_dir().join("wifedive.toml"), format!("{WIFEDIVE}hotkey = \"shift+f9\"\n")).unwrap();
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let tray = Arc::new(Tray { cli, home: th.home.clone(), agents: Agents::new(None), commands: Mutex::new(vec![]) });
    let server = Server::start(tray);
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/settings.html", server.port)).unwrap();
    until(&mut page, "!document.getElementById('wd-section').hidden", WAIT);
    until(&mut page, "document.getElementById('wd-hotkey').textContent === 'Shift+F9'", WAIT);
    assert_eq!(eval(&mut page, "document.getElementById('wd-hotkey-off').hidden"), false, "clear button shows when a shortcut is set");
    eval(&mut page, "document.getElementById('wd-hotkey-off').click()");
    wait_for("the shortcut was not cleared", || config(&th.home).get("hotkey") == Some(&json!("off")));
    until(&mut page, "document.getElementById('wd-hotkey').textContent === 'Off'", WAIT);
    assert_eq!(eval(&mut page, "document.getElementById('wd-hotkey-off').hidden"), true);
}

/// The phase changes when the actual Windows result arrives. The saved value
/// stays put after a post-probe refusal and while editing another preference.
#[test]
fn shortcut_activation_updates_after_the_old_polling_window_without_resetting_edits() {
    let Some(exe) = browser::find_or_skip("shortcut_activation") else { return };
    let th = TestHome::new();
    install(&th, "portos-agent", "portos-agent-worker", DROID);
    install(&th, "portos-skydive", "portos-skydive-worker", WIFEDIVE);
    let file = th.home.instances_dir().join("wifedive.toml");
    std::fs::write(file, format!("{WIFEDIVE}hotkey = \"ctrl+alt+w\"\n")).unwrap();
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let tray = Arc::new(Tray { cli, home: th.home.clone(), agents: Agents::new(None), commands: Mutex::new(vec![]) });
    let server = Server::start(tray);
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    // Advance the polling timer explicitly. No wall-clock wait for the old cap.
    let manual_timer = r"
      const realTimeout = window.setTimeout;
      const realClear = window.clearTimeout;
      const hotkeyTimer = -1;
      window.setTimeout = (fn, delay, ...args) => {
        if (delay !== 1000) return realTimeout(fn, delay, ...args);
        window.pollHotkey = () => { window.pollHotkey = null; fn(...args); };
        return hotkeyTimer;
      };
      window.clearTimeout = (id) => {
        if (id === hotkeyTimer) window.pollHotkey = null;
        else realClear(id);
      };
    ";
    page.open_with(&format!("{IPC}{manual_timer}"), &format!("http://127.0.0.1:{}/settings.html", server.port)).unwrap();
    until(&mut page, "document.getElementById('wd-hotkey-note').textContent.includes('Waiting')", WAIT);
    for _ in 0..12 {
        until(&mut page, "typeof window.pollHotkey === 'function'", WAIT);
        eval(&mut page, "window.pollHotkey()");
    }
    until(&mut page, "typeof window.pollHotkey === 'function'", WAIT);
    eval(&mut page, "(() => { window.ipc.postMessage = () => {}; document.getElementById('wd-hotkey').click(); })()");
    press(&mut page, "alt+f9");
    eval(
        &mut page,
        "window.portosSettings({ hotkeyActivation: { hotkey: 'ctrl+alt+w', hotkeyState: 'taken', hotkeyError: { message: 'Ctrl+Alt+W is in use by another program', data: { type: 'CONFLICT', reason: 'HOTKEY_IN_USE', nativeCode: 1409 } } } })",
    );
    assert_eq!(eval(&mut page, "document.getElementById('wd-hotkey-note').textContent"), "Ctrl+Alt+W is in use by another program");
    assert_eq!(shortcut_text(&mut page), "Alt+F9");
    assert_eq!(config(&th.home)["hotkey"], "ctrl+alt+w");
}
