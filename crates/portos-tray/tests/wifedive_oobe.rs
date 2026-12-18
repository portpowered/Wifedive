//! G2 first run. The tray page runs in a headless browser with fake media. A real
//! daemon and worker use only the loopback server, synthetic frames, offscreen
//! overlay and fake input. The CLI's say stands in for pressing Talk and speaking.
//! The sign-in retry test uses a real droid worker with fake Codex and no native window.
//! Requires cargo build --workspace first. Live account sign-in is never used.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::wifedive::{
    Daemon, Setup, WAIT, analytics, analytics_status, click, config, displays, eval, fake_microphone, fresh_install, grant_the_screen,
    not_interactive, on, pick_microphone, run, say, screen_step_before_the_tick, start_daemon, status, text, texts, type_scale, until,
    wait_for, wait_ready,
};
use portos_testkit::browser::{self, Cdp};
use portos_testkit::skydive::{FAKE_SECRETS, FakeSkydive, Script, Step};
use portos_testkit::{TestHome, workspace_bin};
use portos_tray::page::Command as PageCommand;
use portos_tray::wifedive::{self, Change};
use portos_tray::{first_run, usage};
use serde_json::{Map, Value, json};

/// What the Try it step tells the person to say.
const PROMPT: &str = "Circle the clock on my screen.";

/// How a run takes the steps.
#[derive(Clone, Copy)]
struct Plan {
    /// A microphone is plugged in (the browser's fake one), and picked.
    microphone: bool,
    statistics: bool,
    practice: Practice,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Practice {
    Refused,
    Ink,
    NoInk,
}

/// A fresh install, the setup window open on it. Fields drop in order: the window, the daemon (and
/// its worker), the fake server, then the home.
struct FirstRun {
    setup: Setup,
    _daemon: Daemon,
    fake: FakeSkydive,
    th: TestHome,
}

impl FirstRun {
    fn install(exe: &std::path::Path, droid: bool, ink: bool) -> Self {
        let fake = FakeSkydive::start(if ink { ink_script() } else { Script::input_text() });
        let th = TestHome::new();
        let codex_home = fresh_install(&th, &fake);
        assert_eq!(config(&th.home), expected(&fake, &[]), "install state");
        let auth_home = if droid { install_droid(&th) } else { codex_home };
        let daemon = start_daemon(th.path(), Some(&auth_home));
        let mut base = Setup::ready_state(&th);
        base["boot"] = json!({"stage": "daemon"});
        if !droid {
            base["codex"] = signing_in();
        }
        let setup = Setup::open(exe, &th, base);
        Self { setup, _daemon: daemon, fake, th }
    }

    /// Tells the page what the tray now says (`key` of its state), as the tray's window does.
    fn tray_says(&mut self, key: &str, value: Value) {
        self.setup.tray.base.lock().unwrap()[key] = value.clone();
        eval(&mut self.setup.page, &format!("window.portosSetup({})", json!({key: value})));
    }
}

/// The Codex step's state while the person signs in: a code and the sign-in page.
fn signing_in() -> Value {
    let login = json!({"state": "setup", "login": {"url": "https://auth.openai.com/codex/device", "code": "ABCD-1234"}});
    first_run::codex_step(&json!({"codex": {"path": "codex", "version": "0.175.0"}}), Some(&login))
}

#[test]
fn an_already_signed_in_wifedive_droid_skips_the_sign_in_page() {
    let Some(exe) = browser::find_or_skip("already signed in Wifedive setup") else { return };
    let mut fr = FirstRun::install(&exe, false, false);
    on(&mut fr.setup.page, "view-boot");
    until(&mut fr.setup.page, "document.body.classList.contains('wifedive') && document.querySelectorAll('#dots button').length > 0");
    fr.tray_says("boot", json!({"stage": "ready"}));
    fr.tray_says("skipCodex", json!(true));
    let page = &mut fr.setup.page;
    on(page, "view-agents");
    eval(page, "document.querySelector('#dots button:last-child').click()");
    until(page, "!document.getElementById('next').disabled");
    click(page, "next");
    on(page, "view-mic");
    assert_eq!(eval(page, "document.querySelectorAll('#progress li').length"), 5);
}

/// A first Wifedive start is one line, "Starting Port OS Wifedive": no step list, no Port OS sign-in. Once
/// the droid is up, the agents step does not greet: no toast and no voice until the person clicks.
#[test]
fn a_first_wifedive_start_is_one_line_and_does_not_greet() {
    let Some(exe) = browser::find_or_skip("first Wifedive start") else { return };
    let mut fr = FirstRun::install(&exe, false, false);
    let page = &mut fr.setup.page;
    on(page, "view-boot");
    until(page, "document.body.classList.contains('wifedive') && document.querySelectorAll('#dots button').length > 0");
    let line = "document.getElementById('boot-line')";
    assert_eq!(eval(page, &format!("!{line}.hidden && {line}.textContent")), json!("Starting Port OS Wifedive"));
    assert_eq!(eval(page, "document.getElementById('boot-steps').hidden"), json!(true), "no step list");
    assert_eq!(eval(page, "document.getElementById('cloud-step').hidden"), json!(true), "no Port OS sign-in");
    assert_eq!(eval(page, "document.getElementById('boot-live').textContent"), json!("Starting Port OS Wifedive..."));
    fr.tray_says("boot", json!({"stage": "ready"}));
    let page = &mut fr.setup.page;
    on(page, "view-agents");
    // The greeting, were there one, starts as the carousel comes into view (the non-Wifedive page test pins that).
    assert_eq!(eval(page, "document.querySelectorAll('#toasts .toast').length"), json!(0), "no greeting toast");
    assert_eq!(eval(page, "document.getElementById('carousel').dataset.says || '0'"), json!("0"));
}

/// The instance's `[config]` a run should leave: the test server's address and `set`.
fn expected(fake: &FakeSkydive, set: &[(&str, Value)]) -> Map<String, Value> {
    let mut config = Map::from_iter([
        ("endpoint".to_owned(), json!(fake.endpoint())),
        ("analytics_endpoint".to_owned(), json!(portos_testkit::NO_ANALYTICS_ENDPOINT)),
    ]);
    config.extend(set.iter().map(|(k, v)| ((*k).to_owned(), v.clone())));
    config
}

fn choose_droid(fr: &mut FirstRun) {
    let page = &mut fr.setup.page;
    on(page, "view-boot");
    until(page, "document.querySelector('#boot-steps li[data-stage=\"daemon\"]').className === 'active'");
    // The page's first look has come back (it lists the agents), so it cannot undo what follows.
    until(page, "document.querySelectorAll('#dots button').length > 0 && document.body.classList.contains('wifedive')");
    fr.tray_says("boot", json!({"stage": "ready"}));
    let page = &mut fr.setup.page;
    on(page, "view-agents");
    until(page, "document.body.classList.contains('wifedive')");
    eval(page, "document.querySelector('#dots button:last-child').click()");
    until(page, "document.getElementById('agent-name').textContent === 'Droid' && !document.getElementById('next').disabled");
    click(page, "next");
    on(page, "view-codex");
    assert_eq!(eval(page, "document.querySelectorAll('#progress li').length"), 6, "the camera's place taken by three steps");
}

#[test]
fn cancelled_and_expired_codes_are_replaced_by_the_droid() {
    let Some(exe) = browser::find_or_skip("retry ChatGPT sign-in") else { return };
    let mut fr = FirstRun::install(&exe, true, false);
    choose_droid(&mut fr);
    let dir = fr.th.home.instance_data_dir("agent").join("codex");
    let page = &mut fr.setup.page;
    wait_for("the droid never offered a code", || login_code(&fr.th).is_some());
    click(page, "codex-refresh");
    until(page, "!document.getElementById('codex-login').hidden && document.getElementById('codex-code').innerText === 'FAKE-CODE'");
    for (reason, code) in [("cancelled", "FAKE-2"), ("expired", "FAKE-3")] {
        std::fs::write(dir.join(format!("fake-login-{reason}")), b"").unwrap();
        wait_for("the droid did not renew the code", || login_code(&fr.th).as_deref() == Some(code));
        assert!(!dir.join("auth.json").exists());
        click(page, "codex-refresh");
        until(page, &format!("document.getElementById('codex-code').innerText === '{code}'"));
        let link = PageCommand::OpenUrl("https://auth.example.test/device".into());
        let clicks = || fr.setup.tray.commands.lock().unwrap().iter().filter(|cmd| **cmd == link).count();
        let before = clicks();
        click(page, "codex-link");
        wait_for("the sign-in link was not offered", || clicks() > before);
    }
    std::fs::remove_file(dir.join("fake-login-pending")).unwrap();
    wait_for("the renewed login did not finish", || {
        first_run::read_frame(&fr.th.home, WAIT).is_some_and(|f| f["state"] == "idle" && f["login"].is_null())
    });
    click(page, "codex-refresh");
    until(page, "document.getElementById('view-codex').classList.contains('ready')");
    assert!(dir.join("auth.json").is_file());
    for file in [dir.join("requests.log"), fr.th.home.logs_dir().join("daemon.log")] {
        assert_redacted(&std::fs::read_to_string(file).unwrap());
    }
}

fn login_code(th: &TestHome) -> Option<String> {
    let frame = first_run::read_frame(&th.home, WAIT)?;
    frame["login"]["code"].as_str().map(str::to_owned)
}

#[test]
fn sign_in_errors_explain_how_to_refresh_the_card() {
    let Some(exe) = browser::find_or_skip("sign-in recovery") else { return };
    let mut fr = FirstRun::install(&exe, false, false);
    choose_droid(&mut fr);
    fr.tray_says("codex", json!({"state":"error", "message":"Sign-in unavailable", "login":null}));
    let page = &mut fr.setup.page;
    let card = browser::error_card(page, "#codex-error");
    assert_eq!(card["what"], "Open the droid to check your sign-in.");
    assert_eq!(card["fix"], "Then select Try again to refresh the code.");
    fr.setup.tray.base.lock().unwrap()["codex"] = signing_in();
    click(page, "codex-retry");
    until(page, "!document.getElementById('codex-login').hidden");
    assert_eq!(eval(page, "document.getElementById('codex-error').hidden"), true);
}

fn start_choose_and_sign_in(fr: &mut FirstRun) {
    choose_droid(fr);
    let page = &mut fr.setup.page;
    let codex = eval(page, "document.getElementById('view-codex').innerText");
    let shown = codex.as_str().unwrap();
    assert!(shown.contains("ABCD-1234"));
    assert!(shown.contains("Use the ChatGPT account that has Skydive access."));
    assert!(!shown.contains("Copy my existing Codex sign-in"));
    assert!(PageCommand::parse(r#"{"cmd":"copy-codex-auth","save":"1"}"#).is_none());
    type_scale(page, "sign in with ChatGPT");
    assert!(!fr.th.home.instance_data_dir("agent").join("codex/auth.json").exists());
    fr.tray_says("codex", json!({"state": "signed-in", "message": "Codex, signed in.", "login": null}));
    assert!(fr.setup.tray.sent(&PageCommand::Choose("droid".into())), "the droid was chosen");
}

/// Step 4 with no microphone at all: the card says so (CX A2), and Next goes on with the
/// Windows default, storing nothing.
fn no_microphone(page: &mut Cdp) {
    on(page, "view-mic");
    until(page, "!document.getElementById('mic-error').hidden");
    let card = browser::error_card(page, "#mic-error");
    assert_eq!((&card["title"], &card["code"]), (&json!("Couldn't use the microphone"), &json!("MICROPHONE_UNAVAILABLE")), "{card}");
    assert_eq!(card["what"], "There's no microphone.", "{card}");
    assert_eq!(eval(page, "document.getElementById('mic-pick').value"), "", "the Windows default");
    type_scale(page, "the microphone step, no microphone");
}

/// Refusing needs no tick. A grant still does (the box starts ticked; unticked, Next waits).
fn refuse_the_screen(fr: &mut FirstRun, listed: &Value) {
    screen_step_before_the_tick(&mut fr.setup.page, &fr.th, listed);
    click(&mut fr.setup.page, "screen-ok");
    click(&mut fr.setup.page, "next");
    on(&mut fr.setup.page, "view-screen");
    let tray = &fr.setup.tray;
    let answer = wifedive::apply(&tray.cli, &tray.home, &Change::Display { display: "primary".into(), understood: false });
    assert_eq!(answer["wifediveError"]["reason"], "DISPLAY_NOT_CONFIRMED", "{answer}");
    assert!(!config(&fr.th.home).contains_key("display"), "nothing granted");
    click(&mut fr.setup.page, "screen-refuse");
    on(&mut fr.setup.page, "view-stats");
    assert_eq!(config(&fr.th.home)["display"], "off");
}

fn statistics_and_try_it(fr: &mut FirstRun, on_: bool, grant: bool) {
    let page = &mut fr.setup.page;
    assert_eq!(eval(page, "document.getElementById('stats-status').textContent"), "Usage statistics are on.", "on by default");
    click(page, if on_ { "next" } else { "stats-off" });
    on(page, "view-done");
    assert_eq!(analytics(&fr.th), (json!(on_), json!(on_)), "the choice is stored and `portos wifedive analytics` reports it");
    let tray = &fr.setup.tray;
    assert!(!tray.sent(&PageCommand::SetupStep(usage::setup_step(7, "done", None))));
    if grant {
        wait_for("Try it did not open the droid", || tray.sent(&PageCommand::OpenDroid));
        assert_eq!(
            eval(page, "document.getElementById('try-it').innerText"),
            format!("Click your agent, or press Talk, and say: {PROMPT}")
        );
    } else {
        assert_eq!(eval(page, "document.getElementById('screen-later').innerText"), "Choose a screen in Settings to start a call");
        assert_eq!(eval(page, "document.getElementById('try-it').hidden"), true);
        assert!(!tray.sent(&PageCommand::OpenDroid));
    }
    for step in [5, 6] {
        wait_for("missing setup step", || tray.sent(&PageCommand::SetupStep(usage::setup_step(step, "done", None))));
    }
    let mut sender = Value::Null;
    wait_for("the worker never said whether it can send", || {
        sender = analytics_status(&fr.th)["sender"].clone();
        !sender.is_null()
    });
    let queued = usage::record(&tray.cli, &usage::setup_step(6, "done", None));
    assert_eq!(queued, Some(on_ && sender == true), "queued only when on, with a sender; declined, none at all");
}

/// Walks the setup as `plan` says; returns what the run stored.
fn walk(fr: &mut FirstRun, plan: Plan) -> Map<String, Value> {
    if !plan.microphone {
        let none = "navigator.mediaDevices.enumerateDevices = async () => []; \
                    navigator.mediaDevices.getUserMedia = () => Promise.reject(new DOMException('none', 'NotFoundError'))";
        eval(&mut fr.setup.page, none);
    }
    start_choose_and_sign_in(fr);
    click(&mut fr.setup.page, "next");
    let mut set = vec![];
    if plan.microphone {
        on(&mut fr.setup.page, "view-mic");
        let fake = fake_microphone(&mut fr.setup.page);
        pick_microphone(&mut fr.setup.page, &fr.th.home, &fake);
        set.push(("microphone", json!(fake)));
    } else {
        no_microphone(&mut fr.setup.page);
    }
    let listed = displays(&fr.th);
    click(&mut fr.setup.page, "next");
    let grant = plan.practice != Practice::Refused;
    if grant {
        grant_the_screen(&mut fr.setup.page, &fr.th, &listed);
    } else {
        refuse_the_screen(fr, &listed);
    }
    statistics_and_try_it(fr, plan.statistics, grant);
    set.extend([("display", json!(if grant { "primary" } else { "off" })), ("analytics", json!(plan.statistics))]);
    expected(&fr.fake, &set)
}

fn practice(fr: &mut FirstRun, ink: bool) {
    wait_ready(fr.th.path());
    assert_eq!(status(fr.th.path())["inkDrawn"], 0);
    let said = say(fr.th.path(), PROMPT);
    if not_interactive(&said) {
        return;
    }
    assert!(said.status.success() && text(&said).contains("Said. The call is open."));
    wait_for("the server did not see the prompt", || !texts(&fr.fake).is_empty());
    if ink {
        wait_for("the server did not receive an ink result", || fr.fake.script_finished());
        assert!(fr.fake.script_error().is_none());
        assert_eq!(status(fr.th.path())["inkDrawn"], 1);
    }
    let stop = run(fr.th.path(), &["wifedive", "stop"]);
    assert!(stop.status.success() && text(&stop).contains("Call ended."));
    assert_eq!(texts(&fr.fake), [PROMPT], "said once");
    assert_eq!(status(fr.th.path())["inkDrawn"], u64::from(ink));
    let result = if ink { "Ink drawn. Practice complete." } else { "Didn't see any ink. Try again?" };
    until(&mut fr.setup.page, &format!("document.getElementById('practice-result').innerText === {result:?}"));
    let passed = || fr.setup.tray.sent(&PageCommand::SetupStep(usage::setup_step(7, "done", None)));
    if ink {
        wait_for("no practice completion", passed);
    } else {
        assert!(!passed());
    }
    assert_redacted(&(text(&said) + &text(&stop)));
}

fn assert_redacted(seen: &str) {
    for secret in FAKE_SECRETS {
        assert!(!seen.contains(secret), "fixture output carries a credential or session identifier");
    }
}

fn first_run(test: &str, plan: Plan) {
    let Some(exe) = browser::find_or_skip(test) else { return };
    let ink = plan.practice == Practice::Ink;
    let mut fr = FirstRun::install(&exe, false, ink);
    let stored = walk(&mut fr, plan);
    assert_eq!(config(&fr.th.home), stored, "the [config] the first run wrote");
    if plan.practice == Practice::Refused {
        assert_eq!(status(fr.th.path())["callsStarted"], 0);
        assert_eq!(fr.fake.received().len(), 0, "no messages reached the server");
        assert!(!fr.setup.tray.commands.lock().unwrap().iter().any(|m| matches!(m, PageCommand::Wifedive(Change::Practice, _))));
    } else {
        practice(&mut fr, ink);
    }
    click(&mut fr.setup.page, "next");
    wait_for("Finish did not close setup", || fr.setup.tray.sent(&PageCommand::Done));
}

#[test]
#[cfg_attr(not(debug_assertions), ignore = "fake sign-in is debug-only")]
fn a_fresh_install_set_up_with_statistics_off_practises_on_the_fake_server() {
    first_run("a_fresh_install_set_up_with_statistics_off", Plan { microphone: true, statistics: false, practice: Practice::Ink });
}

#[test]
#[cfg_attr(not(debug_assertions), ignore = "fake sign-in is debug-only")]
fn a_fresh_install_with_no_microphone_and_statistics_on_practises_on_the_fake_server() {
    first_run("a_fresh_install_with_no_microphone", Plan { microphone: false, statistics: true, practice: Practice::Ink });
}

#[test]
#[cfg_attr(not(debug_assertions), ignore = "fake sign-in is debug-only")]
fn a_fresh_install_that_refuses_the_screen_cannot_practise_and_sends_nothing() {
    first_run("a_fresh_install_that_refuses_the_screen", Plan { microphone: true, statistics: false, practice: Practice::Refused });
}

#[test]
#[cfg_attr(not(debug_assertions), ignore = "fake sign-in is debug-only")]
fn a_practice_call_without_ink_offers_another_try() {
    first_run("practice without ink", Plan { microphone: false, statistics: false, practice: Practice::NoInk });
}

fn ink_script() -> Script {
    let batch = json!({"type":"computer.commands", "batch_seq":1, "updates":[{
        "op":"ready", "command_id":"clock", "command":{"type":"computer.ink", "tool":"pen", "points":["30,40","55,47","30,40"]}
    }]});
    let mut script = Script::input_text();
    script.steps.extend([
        Step::AwaitClient { type_: "input.text.append".into(), timeout: WAIT },
        Step::SendFresh(batch),
        Step::AwaitClient { type_: "computer.command.results".into(), timeout: WAIT },
    ]);
    script
}

fn install_droid(th: &TestHome) -> std::path::PathBuf {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-agent/plugin");
    let release = th.path().join("agent-release");
    std::fs::create_dir_all(release.join("bin")).unwrap();
    for name in ["plugin.toml", "config.schema.json"] {
        std::fs::copy(src.join(name), release.join(name)).unwrap();
    }
    let worker = workspace_bin("portos-agent-worker");
    std::fs::copy(&worker, release.join("bin").join(worker.file_name().unwrap())).unwrap();
    portos_config::install_plugin(&th.home, &release, true).unwrap();
    let config = json!({"avatar":"none", "wake_engine":"off", "voice":"wifedive",
        "codex_path":workspace_bin("portos-fake-codex"), "portos_path":workspace_bin("portos")});
    portos_config::create_instance(&th.home, "agent", "agent", "0.1.0", &config).unwrap();
    let dir = th.home.instance_data_dir("agent").join("codex");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("fake-login-pending"), b"").unwrap();
    dir
}
