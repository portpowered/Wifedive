//! The tray's window (`assets/setup.html` and `setup.js`) in a headless
//! browser, against a real daemon and droid: the page the tray serves, with
//! the tray's own handlers for its commands (`page::state`, `page::choose`).
//! Only the window is stood in for: a small HTTP server serves the page's
//! files with [`page::serve`] and takes its `window.ipc` messages, which a
//! script in the page posts to `/ipc`, answering with the state the tray
//! would push.
//!
//! The agents list in the carousel, which moves with its dots and the arrow
//! keys; each agent's first line pops up as a toast and plays, and can be
//! dismissed; a click on the character says a line with a gesture;
//! choosing an agent saves its model and voice in the droid's settings, and
//! the droid restarts with that model and comes forward. A tiny VRM stands in for
//! the agent's model; the droid has no window and a fake Codex. The setup
//! steps after the agent are a line each: Codex signed in, the camera and
//! done. Signing in to Port OS, against a loopback token service. Needs
//! `cargo build --workspace` first, and Chrome or Edge (skipped without
//! one, except in CI).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portos_config::Home;
use portos_testkit::browser::{self, Browser, Cdp};
use portos_testkit::{FakeTokenService, TestHome, workspace_bin};
use portos_tray::agents::Agents;
use portos_tray::cloud;
use portos_tray::first_run;
use portos_tray::page::{self, Command as PageCommand};
use portos_tray::portos::{self as tray, Cli};
use serde_json::{Value, json};

const POLL: Duration = Duration::from_millis(100);

fn run(home: &Path, args: &[&str]) -> Output {
    Command::new(workspace_bin("portos")).arg("--home").arg(home).args(args).stdin(Stdio::null()).output().unwrap()
}

/// A home with the agent plugin installed and the droid's instance: no
/// window, no voice, a fake Codex.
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
    let toml_path = |p: &Path| toml::Value::String(p.display().to_string()).to_string();
    let body = format!(
        "schema_version = 1\n[instance]\nid = \"agent\"\nplugin = \"agent\"\nversion = \"0.1.0\"\n[config]\navatar = \"none\"\n\
         voice = \"off\"\nwake_engine = \"off\"\ncodex_path = {}\nportos_path = {}\n",
        toml_path(&workspace_bin("portos-fake-codex")),
        toml_path(&workspace_bin("portos")),
    );
    std::fs::write(th.home.instances_dir().join("agent.toml"), body).unwrap();
    th
}

/// Stops the daemon, and waits until it has exited, so no process outlives
/// the test.
struct StopDaemon<'a>(&'a TestHome);

impl Drop for StopDaemon<'_> {
    fn drop(&mut self) {
        let _ = run(self.0.path(), &["stop"]);
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if portos_runtime::HomeLock::try_acquire(&self.0.home).is_ok() {
                return;
            }
            std::thread::sleep(POLL);
        }
    }
}

/// What the tray does for the window, over HTTP: the page's files, and its
/// commands answered with the state the tray would push.
struct Tray {
    cli: Cli,
    home: Home,
    agents: Agents,
    boot: Value,
    /// Every command the page sent, in order.
    commands: Mutex<Vec<PageCommand>>,
    /// Files served in place of the page's own: `(path, type, body)`.
    files: Vec<(&'static str, &'static str, &'static str)>,
    /// The page state, when the test sets it rather than asking Port OS.
    state: Option<Value>,
    /// The sign-in pages the tray would have opened again in the browser
    /// (Open the page again: the address the sign-in's child printed, the
    /// daemon's): recorded, not opened.
    opened: Mutex<Vec<String>>,
    /// The browser sign-in running, as the tray holds it.
    sign_in: Mutex<Option<cloud::SignIn>>,
}

impl Tray {
    fn command(&self, body: &str) -> Value {
        let Some(command) = PageCommand::parse(body) else { return json!({}) };
        self.commands.lock().unwrap().push(command.clone());
        match command {
            PageCommand::Refresh if self.state.is_some() => self.state.clone().unwrap_or_default(),
            PageCommand::Refresh => {
                let mut state = page::state(&self.cli, &self.home, &self.agents);
                state["boot"] = self.boot["boot"].clone();
                state
            }
            PageCommand::Choose(id) => page::choose(&self.cli, &self.home, &self.agents, &id, POLL),
            PageCommand::Cloud => {
                let running = self.sign_in.lock().unwrap().as_ref().is_some_and(cloud::SignIn::running);
                cloud::status(&self.cli, running)
            }
            // As the tray does, except that the answer waits for the first
            // report (the tray pushes it when it comes).
            PageCommand::CloudLink => {
                let (tx, rx) = std::sync::mpsc::channel();
                let cli = self.cli.clone();
                cloud::SignIn::restart(&mut self.sign_in.lock().unwrap(), || {
                    let child = self.cli.spawn(cloud::SIGN_IN)?;
                    Ok(cloud::SignIn::watch(child, move || cloud::status(&cli, true), move |state| drop(tx.send(state))))
                })
                .unwrap();
                rx.recv_timeout(Duration::from_secs(30)).unwrap()
            }
            PageCommand::CloudReopen => {
                let url = self.sign_in.lock().unwrap().as_ref().and_then(cloud::SignIn::url);
                self.opened.lock().unwrap().extend(url);
                json!({})
            }
            PageCommand::CloudDevice => {
                *self.sign_in.lock().unwrap() = None;
                cloud::device_link(&self.cli)
            }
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
        } else if let Some((_, kind, body)) = self.files.iter().find(|(p, _, _)| *p == path) {
            (200, *kind, body.as_bytes().to_vec())
        } else {
            let file = page::serve(path, &self.agents);
            (file.status, file.kind, file.body.into_owned())
        };
        let head = format!("HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len());
        let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&bytes));
    }
}

/// The page's server, on a loopback port; stops when dropped.
struct Server {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    fn start(tray: Arc<Tray>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stopping.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(stream) = stream else { continue };
                let tray = tray.clone();
                std::thread::spawn(move || tray.respond(stream));
            }
        });
        Self { port, stop, thread: Some(thread) }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The window's `window.ipc`: each message goes to the tray, and the state
/// it answers with goes to the page, as the tray's `evaluate_script` does.
const IPC: &str = r"
window.ipc = {
  postMessage(body) {
    fetch('/ipc', { method: 'POST', body })
      .then((r) => r.json())
      .then((state) => { if (Object.keys(state).length) window.portosSetup(state); });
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

fn text(page: &mut Cdp, expression: &str) -> Value {
    page.eval(expression).unwrap()
}

/// Fails unless every piece of text the page shows is at a level of the
/// desktop's type scale (`assets/brand/type.css`), 12px or more, in the UI
/// or code face.
fn keeps_to_the_type_scale(page: &mut Cdp, at: &str) {
    let problems = browser::type_scale_problems(page, "");
    assert!(problems.is_empty(), "{at}:\n{}", problems.join("\n"));
}

/// Fails unless the window shows one header, the Port OS logo and `title`
/// alone (no subtitle under it), one Port OS logo in all (no second one in
/// the body) and no heading over the boot stepper.
fn has_one_header(page: &mut Cdp, title: &str, at: &str) {
    assert_eq!(text(page, "document.querySelector('header').innerText.trim()"), title, "{at}: the header is the title alone");
    assert_eq!(text(page, "!!document.querySelector('#subtitle, .sub, header p')"), false, "{at}: no subtitle under the header");
    let logos = "[...document.querySelectorAll('img')].filter((e) => e.src.endsWith('/portos.svg') && e.getClientRects().length).length";
    assert_eq!(text(page, logos), 1, "{at}: one Port OS logo");
    assert_eq!(text(page, "document.querySelector('header .mark').getClientRects().length"), 1, "{at}: the logo is the header's");
    let headings = "[...document.querySelectorAll('#view-boot h1, #view-boot h2, #view-boot h3:not(.error-card-title)')].length";
    assert_eq!(text(page, headings), 0, "{at}: no heading over the stepper");
}

/// `GET path` from the droid's page server (its `avatar-url`).
fn droid_get(home: &TestHome, path: &str) -> (u16, Vec<u8>) {
    let url = std::fs::read_to_string(home.home.instance_data_dir("agent").join("avatar-url")).unwrap();
    let rest = url.trim().strip_prefix("http://").unwrap();
    let (host, query) = rest.split_once('/').unwrap();
    let token = query.split_once("t=").unwrap().1;
    let mut stream = TcpStream::connect(host).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    write!(stream, "GET {path}?t={token} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    let split = reply.windows(4).position(|w| w == b"\r\n\r\n").expect("an HTTP reply");
    let head = String::from_utf8_lossy(&reply[..split]).into_owned();
    let status = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    (status, reply[split + 4..].to_vec())
}

/// A dot moves the carousel to Claudia; her first line pops up and plays,
/// its × dismisses it, and a click on her says her next line with a wave.
fn claudia_says_her_lines(page: &mut Cdp) {
    let toast = "document.querySelector('#toasts .toast')";
    // A dot changes the slide: Claudia, her character pack drawn as the
    // droid draws it (through its loader). Her first line
    // replaces the droid's and plays.
    text(page, "document.querySelectorAll('#dots button')[0].click()");
    assert_eq!(text(page, "document.getElementById('agent-name').textContent"), "Claudia");
    assert_eq!(text(page, "document.querySelector('#dots [aria-selected=true]').getAttribute('aria-label')"), "Claudia");
    until(page, "document.getElementById('stage').dataset.ready === 'claudia'", Duration::from_secs(30));
    // She rests listening (her pose, poses.js), or speaks her line.
    let states = "window.fakeCharacter.states.every((s) => s.animation === 'Ear' || s.animation === 'Talk')";
    assert_eq!(text(page, states), true, "listening, or speaking her line");
    assert_eq!(text(page, "document.querySelectorAll('#stage .fake-character').length"), 1);
    assert_eq!(text(page, "document.getElementById('next').disabled"), false, "she can be chosen");
    // The first slide does not wait for the other characters: no model was
    // fetched before she was drawn.
    let models = "performance.getEntriesByType('resource').filter((r) => r.name.endsWith('/model.vrm')).length";
    assert_eq!(text(page, models), 0);
    until(page, &format!("{toast}?.dataset.agent === 'claudia' && {toast}.dataset.played === 'true'"), Duration::from_secs(20));
    assert_eq!(text(page, "document.querySelectorAll('#toasts .toast').length"), 1, "one line at a time");
    until(page, "window.fakeCharacter.states.some((s) => s.animation === 'Talk')", Duration::from_secs(10));

    // Its × dismisses it and stops the line.
    text(page, &format!("{toast}.querySelector('.dismiss').click()"));
    until(page, "!document.querySelector('#toasts .toast')", Duration::from_secs(5));
    until(page, "window.fakeCharacter.states.at(-1).animation === 'Ear'", Duration::from_secs(5));
    assert_eq!(text(page, "document.getElementById('player').paused"), true);
    assert_eq!(text(page, "document.getElementById('toast-live').textContent"), "");

    // A click on her says her next line, with a gesture (a wave: her pack's
    // `Hello`), her mouth moving with it. A second click straight after is
    // the same click.
    assert_eq!(text(page, "document.getElementById('hi').getAttribute('aria-label')"), "Say hi to Claudia");
    text(page, "document.getElementById('hi').click(); document.getElementById('hi').click()");
    assert_eq!(text(page, "document.getElementById('carousel').dataset.says"), "1");
    assert_eq!(text(page, "document.getElementById('carousel').dataset.emote"), "wave");
    assert_eq!(text(page, "window.fakeCharacter.gestures"), json!(["Hello"]));
    assert_eq!(text(page, &format!("{toast}.dataset.line")), "1");
    until(page, &format!("{toast}.dataset.played === 'true'"), Duration::from_secs(20));
    until(page, "window.fakeCharacter.loudest > 0", Duration::from_secs(10));
}

#[test]
fn the_carousel_lists_the_agents_plays_a_sample_and_chooses_one() {
    let Some(exe) = browser::find_or_skip("the_carousel_lists_the_agents_plays_a_sample_and_chooses_one") else { return };
    let th = home_with_droid();
    let _stop = StopDaemon(&th);
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };

    // The tray's start, as the window shows it: each step, then ready.
    let mut stages = vec![];
    let report = tray::ensure_with(&cli, POLL, &mut |stage| stages.push(stage.as_str()));
    assert_eq!(stages, ["daemon", "droid"]);
    let boot = page::started(&report);
    assert_eq!(boot, json!({"boot": {"stage": "ready"}}), "{report:?}");

    // An installation with two agents' characters: Shibu's, a tiny VRM, and
    // Claudia's, the tests' fake character pack.
    let install = th.path().join("install").join("agents");
    std::fs::create_dir_all(install.join("shibu")).unwrap();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-agent/tests/fixtures/character");
    portos_agent::character::install(&portos_agent::character::check(&fixture).unwrap(), &install.join("claudia")).unwrap();
    let model = install.join("shibu").join("model.vrm");
    let fixture = portos_agent::vrm::sample("VRM");
    std::fs::write(&model, &fixture).unwrap();
    let tray = Arc::new(Tray {
        cli: cli.clone(),
        home: th.home.clone(),
        agents: Agents::new(Some(install)),
        boot,
        commands: Mutex::new(vec![]),
        files: vec![],
        state: None,
        opened: Mutex::new(vec![]),
        sign_in: Mutex::new(None),
    });
    let server = Server::start(tray.clone());

    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/setup.html?view=agents", server.port)).unwrap();

    // The carousel lists every agent, one dot each under the character,
    // and starts at the droid's face: the droid has no model yet. The
    // header has no subtitle, and there is no list of lines.
    until(&mut page, "document.querySelectorAll('#dots button').length === 5", Duration::from_secs(30));
    let names = text(&mut page, "[...document.querySelectorAll('#dots button')].map((b) => b.getAttribute('aria-label'))");
    assert_eq!(names, json!(["Claudia", "Vita", "Shibu", "Shino", "Droid"]));
    assert_eq!(text(&mut page, "document.querySelectorAll('.dots, [role=tablist]').length"), 1, "one dot indicator");
    assert_eq!(text(&mut page, "document.getElementById('agent-name').textContent"), "Droid");
    assert_eq!(text(&mut page, "document.getElementById('agent-current').hidden"), false, "the droid is the agent now");
    assert_eq!(text(&mut page, "document.getElementById('carousel').getAttribute('aria-roledescription')"), "carousel");
    has_one_header(&mut page, "Choose your agent", "Choose your agent");
    assert_eq!(text(&mut page, "!!document.querySelector('#lines, #agent-voice, ul.lines')"), false, "no list of lines");
    keeps_to_the_type_scale(&mut page, "Choose your agent");

    // The droid's first line pops up under its face, is said in its voice,
    // and is told to a screen reader (politely).
    let toast = "document.querySelector('#toasts .toast')";
    until(&mut page, &format!("{toast}?.dataset.agent === 'droid'"), Duration::from_secs(10));
    assert_eq!(text(&mut page, &format!("{toast}.dataset.line")), "0");
    until(&mut page, &format!("{toast}?.dataset.played === 'true'"), Duration::from_secs(20));
    assert_eq!(text(&mut page, "document.getElementById('toast-live').getAttribute('aria-live')"), "polite");
    assert!(text(&mut page, "document.getElementById('toast-live').textContent").as_str().unwrap().starts_with("Droid: "));

    claudia_says_her_lines(&mut page);
    let models = "performance.getEntriesByType('resource').filter((r) => r.name.endsWith('/model.vrm')).length";

    // The arrow keys change the slide. Claudia stays drawn out of sight, so
    // coming back to her is instant.
    let key = |k: &str| {
        format!("document.getElementById('carousel').dispatchEvent(new KeyboardEvent('keydown', {{ key: '{k}', bubbles: true }}))")
    };
    text(&mut page, &key("ArrowRight"));
    assert_eq!(text(&mut page, "document.getElementById('agent-name').textContent"), "Vita");
    until(&mut page, "document.querySelector('#stage .pane[data-agent=claudia]').classList.contains('parked')", Duration::from_secs(5));
    assert_eq!(text(&mut page, "window.fakeCharacter.destroyed"), false, "Claudia is kept");
    assert_eq!(text(&mut page, "document.getElementById('player').src.endsWith('vita/line-1.webm')"), true, "Vita's first line");
    // Vita's model is not installed here, so she cannot be chosen.
    assert_eq!(text(&mut page, "document.getElementById('next').disabled"), true);
    // Shibu, next, is made ready while Vita shows: her model is fetched once.
    until(&mut page, "!!document.querySelector('#stage .pane[data-agent=shibu]')", Duration::from_secs(10));
    text(&mut page, &key("ArrowLeft"));
    assert_eq!(text(&mut page, "document.getElementById('stage').dataset.ready"), "claudia", "Claudia at once");
    text(&mut page, &key("ArrowRight"));
    text(&mut page, &key("ArrowRight"));
    assert_eq!(text(&mut page, "document.getElementById('agent-name').textContent"), "Shibu");
    assert_eq!(text(&mut page, "document.getElementById('agents-live').textContent.startsWith('Shibu, 3 of 5.')"), true);
    // Her model is fetched once: wait for the fetch to finish, then count.
    until(&mut page, &format!("{models} >= 1"), Duration::from_secs(10));
    assert_eq!(text(&mut page, models), 1, "Shibu's model, once");

    // Choose Shibu: her model and voice are saved in the droid's settings.
    assert_eq!(text(&mut page, "document.getElementById('next').textContent"), "Choose Shibu");
    text(&mut page, "document.getElementById('next').click()");
    let chosen = "document.getElementById('agents-live').textContent === 'Shibu is your agent now.'";
    let deadline = Instant::now() + Duration::from_secs(60);
    while page.eval(chosen).unwrap_or(Value::Null) != Value::Bool(true) {
        let error = browser::error_card(&mut page, "#agents-error");
        assert_eq!(error["hidden"], true, "choosing Shibu failed: {error}");
        assert!(Instant::now() < deadline, "Shibu was never chosen");
        std::thread::sleep(POLL);
    }
    let config = first_run::droid_config(&th.home).unwrap();
    assert_eq!(config["vrm"], json!(model.display().to_string()));
    assert_eq!(config["voice_name"], "juniper");
    assert_eq!(config["avatar"], "none", "the rest of the droid's settings are kept");
    // The page closes once the droid has come forward.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !tray.commands.lock().unwrap().contains(&PageCommand::Done) {
        assert!(Instant::now() < deadline, "the page did not close: {:?}", tray.commands.lock().unwrap());
        std::thread::sleep(POLL);
    }

    // The droid restarted with Shibu's model, and serves it to its window.
    let (status, body) = droid_get(&th, "/v1/model.vrm");
    assert_eq!(status, 200);
    assert_eq!(body, fixture);
    // Chosen again, the page says she is the agent now.
    let state = tray.command(r#"{"cmd":"refresh"}"#);
    assert_eq!(state["agents"]["current"], "shibu");

    drop(page);
    drop(browser);
    drop(server);
}

#[test]
#[allow(clippy::too_many_lines)] // one story, read top to bottom
fn the_boot_screen_says_why_port_os_did_not_start_and_retries() {
    let Some(exe) = browser::find_or_skip("the_boot_screen_says_why_port_os_did_not_start_and_retries") else { return };
    let th = TestHome::new();
    // A `portos` that is not there: the start fails at its first step.
    let missing = th.path().join("bin").join(format!("portos{}", std::env::consts::EXE_SUFFIX));
    let cli = Cli { exe: missing, home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let mut stages = vec![];
    let report = tray::ensure_with(&cli, POLL, &mut |stage| stages.push(stage.as_str()));
    assert_eq!(stages, ["daemon"]);
    let boot = page::started(&report);
    assert_eq!(boot["boot"]["stage"], "failed");
    assert_eq!(boot["boot"]["reason"], "PORTOS_FAILED");

    let tray = Arc::new(Tray {
        cli,
        home: th.home.clone(),
        agents: Agents::new(None),
        boot,
        commands: Mutex::new(vec![]),
        files: vec![],
        state: None,
        opened: Mutex::new(vec![]),
        sign_in: Mutex::new(None),
    });
    let server = Server::start(tray.clone());
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/setup.html?view=boot", server.port)).unwrap();

    // The first step failed, plainly: the error card, with a title, what
    // happened and what to do in one paragraph of plain words, and at the
    // bottom the code, small, the start's own words under Details, and Try
    // again at the right. No x: the start cannot be dismissed.
    until(&mut page, "!document.getElementById('boot-error').hidden", Duration::from_secs(30));
    // The window is the header, the stepper and the error card: no second
    // logo, subtitle or heading. A screen reader hears what they said.
    has_one_header(&mut page, "Port OS", "the boot screen, failed");
    let live = "document.getElementById('boot-live')";
    assert_eq!(text(&mut page, &format!("{live}.getAttribute('aria-live')")), "polite");
    assert_eq!(text(&mut page, &format!("{live}.textContent")), "Port OS did not start. Couldn't start Port OS");
    let card = browser::error_card(&mut page, "#boot-error");
    assert_eq!(card["role"], "alert", "{card}");
    assert_eq!(card["heading"], "H3", "{card}");
    assert_eq!(card["title"], "Couldn't start Port OS", "{card}");
    assert_eq!(card["code"], "PORTOS_FAILED", "{card}");
    let caption = text(&mut page, "parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--type-caption-size'))");
    assert_eq!((&card["code_size"], &card["code_below"]), (&caption, &json!(true)), "the code, small, at the bottom left: {card}");
    assert_eq!(card["paragraphs"], 1, "what happened and what to do, one paragraph: {card}");
    assert_eq!(card["dismiss"], Value::Null, "{card}");
    assert_eq!(card["what"], "Port OS couldn't run its own program (portos).", "{card}");
    assert_eq!(card["fix"], "Try again. If it keeps failing, run portos doctor to see what's wrong.", "{card}");
    assert!(card["detail"].as_str().unwrap().contains("cannot run"), "{card}");
    assert_eq!(card["actions"], json!(["Try again"]), "{card}");
    assert_eq!((&card["last"], &card["right_gap"]), (&json!(true), &json!(0)), "Try again, at the bottom right: {card}");
    assert_eq!(card["details_open"], false, "Details, closed: {card}");
    // Details opens the start's own words, and closes them.
    text(&mut page, "document.querySelector('#boot-error .error-card-more').click()");
    assert_eq!(browser::error_card(&mut page, "#boot-error")["details_open"], true);
    text(&mut page, "document.querySelector('#boot-error .error-card-more').click()");
    assert_eq!(browser::error_card(&mut page, "#boot-error")["details_open"], false);
    let steps = text(&mut page, "[...document.querySelectorAll('#boot-steps li')].filter((li) => !li.hidden).map((li) => li.className)");
    assert_eq!(steps, json!(["failed", "", ""]));
    keeps_to_the_type_scale(&mut page, "the boot screen, failed");
    // Try again is a button the keyboard reaches.
    text(&mut page, "document.getElementById('boot-retry').focus()");
    assert_eq!(text(&mut page, "document.activeElement.id"), "boot-retry");

    // The droid's plugin missing from the installation: what that means and
    // what to do, not the command's words (those are under Details).
    let missing = "`portos agent setup` failed: the agent plugin is not bundled with this portos; pass --from <plugin dir>";
    let failed = json!({"boot": {"stage": "failed", "reason": "DROID_SETUP_FAILED", "message": missing}});
    text(&mut page, &format!("window.portosSetup({failed})"));
    let card = browser::error_card(&mut page, "#boot-error");
    assert_eq!(card["title"], "Couldn't set up the droid", "{card}");
    assert_eq!(card["code"], "DROID_SETUP_FAILED", "{card}");
    assert_eq!(card["what"], "Port OS couldn't find the droid's plugin that comes with it.", "{card}");
    assert_eq!(card["fix"], "Reinstall Port OS, then try again.", "{card}");
    assert_eq!(card["detail"], missing, "{card}");
    assert_eq!(card["right_gap"], 0, "{card}");
    keeps_to_the_type_scale(&mut page, "the boot screen, the droid not set up");
    browser::screenshot(&mut page, "error-card-setup-droid-setup-failed", Some((520, 720)));
    // A code the page does not know: Error, the code, and the generic advice.
    let odd = json!({"boot": {"stage": "failed", "reason": "SOMETHING_NEW", "message": "a new kind of failure"}});
    text(&mut page, &format!("window.portosSetup({odd})"));
    let card = browser::error_card(&mut page, "#boot-error");
    assert_eq!(card["title"], "Error", "{card}");
    assert_eq!(card["code"], "SOMETHING_NEW", "{card}");
    assert_eq!(card["what"], "Something went wrong.", "{card}");
    assert_eq!(card["fix"], "Try again. If it keeps failing, run portos doctor or check logs\\daemon.log in the Port OS home.", "{card}");
    assert_eq!(card["detail"], "a new kind of failure", "{card}");
    keeps_to_the_type_scale(&mut page, "the boot screen, an unknown code");
    browser::screenshot(&mut page, "error-card-setup-unknown-code", Some((520, 720)));

    // Try again: the page goes back to the first step and asks the tray.
    text(&mut page, "document.getElementById('boot-retry').click()");
    assert_eq!(text(&mut page, "document.getElementById('boot-error').hidden"), true);
    let steps = text(&mut page, "[...document.querySelectorAll('#boot-steps li')].filter((li) => !li.hidden).map((li) => li.className)");
    assert_eq!(steps, json!(["active", "", ""]));
    assert_eq!(text(&mut page, &format!("{live}.textContent")), "Starting Port OS...");
    has_one_header(&mut page, "Port OS", "the boot screen, starting");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !tray.commands.lock().unwrap().contains(&PageCommand::Retry) {
        assert!(Instant::now() < deadline, "the page did not ask to retry");
        std::thread::sleep(POLL);
    }

    // The tray pushes each step, then ready.
    for (state, classes, said) in [
        (page::starting(tray::Stage::Droid), json!(["done", "active", ""]), "Setting up your agent..."),
        (json!({"boot": {"stage": "ready"}}), json!(["done", "done", "done"]), "Port OS is ready."),
    ] {
        text(&mut page, &format!("window.portosSetup({state})"));
        let steps =
            text(&mut page, "[...document.querySelectorAll('#boot-steps li')].filter((li) => !li.hidden).map((li) => li.className)");
        assert_eq!(steps, classes, "{state}");
        assert_eq!(text(&mut page, &format!("{live}.textContent")), said, "{state}");
    }
    has_one_header(&mut page, "Port OS", "the boot screen, ready");
    keeps_to_the_type_scale(&mut page, "the boot screen, ready");

    drop(page);
    drop(browser);
    drop(server);
}

/// The text `id` shows: each visible element's own text, in order, leaving
/// out what only a screen reader reads (`.sr-only`).
fn shown(page: &mut Cdp, id: &str) -> Value {
    text(
        page,
        &format!(
            "[...document.getElementById('{id}').querySelectorAll('*')]\
             .filter((e) => !e.closest('.sr-only') && e.getClientRects().length)\
             .map((e) => [...e.childNodes].filter((n) => n.nodeType === 3).map((n) => n.textContent.trim()).join(''))\
             .filter(Boolean)"
        ),
    )
}

/// The buttons `id` shows, by name.
fn buttons(page: &mut Cdp, id: &str) -> Value {
    text(
        page,
        &format!("[...document.querySelectorAll('#{id} button')].filter((b) => b.getClientRects().length).map((b) => b.textContent)"),
    )
}

#[test]
#[allow(clippy::too_many_lines)] // one story, read top to bottom
fn the_setup_steps_after_the_agent_are_a_line_each() {
    let Some(exe) = browser::find_or_skip("the_setup_steps_after_the_agent_are_a_line_each") else { return };
    let th = TestHome::new();
    let agents = Agents::new(None);
    // Codex installed and signed in, as `portos agent doctor` and the droid
    // say it.
    let doctor = json!({"codex": {"path": "codex", "version": "0.171.0"}});
    let signed_in = first_run::codex_step(&doctor, Some(&json!({"state": "idle", "login": null})));
    assert_eq!(signed_in["state"], "signed-in");
    let state = json!({
        "boot": {"stage": "ready"}, "cloud": {"state": "linked"}, "agents": agents.page_state(&th.home), "codex": signed_in, "camera": false,
        "droid": true,
    });
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let tray = Arc::new(Tray {
        cli,
        home: th.home.clone(),
        agents,
        boot: json!({}),
        commands: Mutex::new(vec![]),
        files: vec![],
        state: Some(state.clone()),
        opened: Mutex::new(vec![]),
        sign_in: Mutex::new(None),
    });
    let server = Server::start(tray.clone());
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/setup.html", server.port)).unwrap();

    // The agent, chosen: the tray says so, and the page goes on to Codex.
    until(&mut page, "document.getElementById('view-agents').classList.contains('on')", Duration::from_secs(30));
    has_one_header(&mut page, "Set up Port OS", "the agent step");
    let mut chosen = state["agents"].clone();
    chosen["chosen"] = json!("droid");
    text(&mut page, &format!("window.portosSetup({})", json!({"agents": chosen})));
    until(&mut page, "document.getElementById('view-codex').classList.contains('on')", Duration::from_secs(5));

    // Signed in: one line, with no status light, version or buttons, and the
    // step's own Back and Next.
    has_one_header(&mut page, "Set up Port OS", "the Codex step");
    assert_eq!(text(&mut page, "document.querySelectorAll('#progress li.on').length"), 2, "the progress bar");
    assert_eq!(shown(&mut page, "view-codex"), json!(["You've already logged in! Using Codex."]));
    assert_eq!(text(&mut page, "document.getElementById('h-codex').tagName"), "H2", "the line is the step's heading");
    assert_eq!(buttons(&mut page, "view-codex"), json!([]), "no Check again or Open the droid");
    assert_eq!(text(&mut page, "document.getElementById('codex-dot').getClientRects().length"), 0, "no status light");
    assert_eq!(buttons(&mut page, "footer"), json!(["Back", "Next"]));
    keeps_to_the_type_scale(&mut page, "the Codex step, signed in");

    // Not signed in: the code, the sign-in page and Check again.
    let login = json!({"state": "setup", "login": {"url": "https://auth.openai.com/codex/device", "code": "ABCD-1234"}});
    let signing_in = first_run::codex_step(&doctor, Some(&login));
    text(&mut page, &format!("window.portosSetup({})", json!({"codex": signing_in})));
    assert_eq!(text(&mut page, "document.getElementById('h-codex').textContent"), "Codex");
    let fix = shown(&mut page, "view-codex");
    assert!(fix.as_array().unwrap().contains(&json!("ABCD-1234")), "{fix}");
    assert_eq!(buttons(&mut page, "view-codex"), json!(["Open the sign-in page", "Check again", "Open the droid"]));
    assert_eq!(text(&mut page, "document.getElementById('codex-dot').className"), "dot wait");
    keeps_to_the_type_scale(&mut page, "the Codex step, signing in");
    // Codex missing: how to install it, and Check again.
    let missing = first_run::codex_step(&json!({"codex": {"path": null}, "advice": "Install Codex: npm install -g @openai/codex"}), None);
    text(&mut page, &format!("window.portosSetup({})", json!({"codex": missing})));
    let fix = shown(&mut page, "view-codex");
    assert!(fix.as_array().unwrap().contains(&json!("Install Codex: npm install -g @openai/codex")), "{fix}");
    assert!(buttons(&mut page, "view-codex").as_array().unwrap().contains(&json!("Check again")));
    // The droid cannot run Codex: the error card, with Try again (Check
    // again) and Open the droid, and no status line or other buttons.
    let error = json!({"state": "error", "reason": "CODEX_EXITED", "caption": "Codex stopped"});
    let failed = first_run::codex_step(&doctor, Some(&error));
    text(&mut page, &format!("window.portosSetup({})", json!({"codex": failed})));
    let card = browser::error_card(&mut page, "#codex-error");
    assert_eq!(card["title"], "Codex stopped", "{card}");
    assert_eq!(card["code"], "CODEX_EXITED", "{card}");
    assert_eq!(card["what"], "Codex, which the droid thinks with, stopped running.", "{card}");
    assert_eq!(card["detail"], "Codex stopped", "{card}");
    assert_eq!(card["actions"], json!(["Open the droid", "Try again"]), "{card}");
    assert_eq!(card["right_gap"], 0, "{card}");
    assert_eq!(card["dismiss"], Value::Null, "{card}");
    assert_eq!(buttons(&mut page, "view-codex"), json!(["Details", "Open the droid", "Try again"]));
    keeps_to_the_type_scale(&mut page, "the Codex step, failed");
    browser::screenshot(&mut page, "error-card-codex-step", Some((520, 720)));
    let before = tray.commands.lock().unwrap().len();
    text(&mut page, "document.getElementById('codex-retry').click()");
    let deadline = Instant::now() + Duration::from_secs(10);
    while tray.commands.lock().unwrap().len() == before {
        assert!(Instant::now() < deadline, "Try again did not ask the tray");
        std::thread::sleep(POLL);
    }
    // Signed in again, it is one line again.
    text(&mut page, &format!("window.portosSetup({})", json!({"codex": signed_in})));
    assert_eq!(shown(&mut page, "view-codex"), json!(["You've already logged in! Using Codex."]));
    assert_eq!(browser::error_card(&mut page, "#codex-error")["hidden"], true);

    // The camera: one switch, "Grant permissions to camera", by that name.
    text(&mut page, "document.getElementById('next').click()");
    until(&mut page, "document.getElementById('view-devices').classList.contains('on')", Duration::from_secs(5));
    has_one_header(&mut page, "Set up Port OS", "the camera step");
    assert_eq!(shown(&mut page, "view-devices"), json!(["Grant permissions to camera"]));
    assert_eq!(text(&mut page, "document.getElementById('camera').labels[0].textContent.trim()"), "Grant permissions to camera");
    assert_eq!(text(&mut page, "document.getElementById('camera').getAttribute('role')"), "switch");
    assert_eq!(text(&mut page, "document.getElementById('h-devices').textContent"), "Camera", "a heading for screen readers");
    keeps_to_the_type_scale(&mut page, "the camera step");
    text(&mut page, "document.getElementById('camera').click()");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !tray.commands.lock().unwrap().contains(&PageCommand::Camera(true)) {
        assert!(Instant::now() < deadline, "the switch did not ask for the camera");
        std::thread::sleep(POLL);
    }

    // Done: "Done!", large, and Finish, which closes the window.
    text(&mut page, "document.getElementById('next').click()");
    until(&mut page, "document.getElementById('view-done').classList.contains('on')", Duration::from_secs(5));
    has_one_header(&mut page, "Set up Port OS", "the done step");
    assert_eq!(shown(&mut page, "view-done"), json!(["Done!"]));
    let size = text(&mut page, "parseFloat(getComputedStyle(document.getElementById('h-done')).fontSize)");
    assert!(size.as_f64().unwrap() >= 40.0, "Done! is {size}px");
    assert_eq!(buttons(&mut page, "footer"), json!(["Finish"]));
    keeps_to_the_type_scale(&mut page, "the done step");
    assert_eq!(text(&mut page, "document.querySelectorAll('#progress li.on').length"), 4);
    text(&mut page, "document.getElementById('next').click()");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !tray.commands.lock().unwrap().contains(&PageCommand::Done) {
        assert!(Instant::now() < deadline, "Finish did not close the window");
        std::thread::sleep(POLL);
    }

    drop(page);
    drop(browser);
    drop(server);
}

/// A stand-in for Echo's VRM runtime (`vrm.js`): a canvas over the stage it
/// is given, as the runtime's, drawn at once. It keeps what it was given:
/// the model's JSON, the end of its binary chunk, the stage's size and
/// each emote it was told to play, by agent, with where it would fetch it. As
/// three.js does, it announces its scene to `__THREE_DEVTOOLS__` when made,
/// and the model's `MToon` materials (a surface and its outline pass, with a
/// rim) are added to it before the first frame.
const FAKE_VRM: &str = r"
window.fakeVrm = { models: [], emotions: [] };
window.echoVrm = {
  mount(o) {
    const canvas = document.createElement('canvas');
    canvas.className = 'pack-vrm';
    o.stage.append(canvas);
    let gone = false;
    const scene = new EventTarget();
    scene.isScene = true;
    scene.children = [];
    scene.traverse = (f) => { f(scene); scene.children.forEach((c) => c.traverse(f)); };
    window.__THREE_DEVTOOLS__?.dispatchEvent(new CustomEvent('observe', { detail: scene }));
    fetch(o.model).then((r) => r.arrayBuffer()).then((b) => {
      const length = new DataView(b).getUint32(12, true);
      const json = JSON.parse(new TextDecoder().decode(new Uint8Array(b, 20, length)));
      const tail = new TextDecoder().decode(new Uint8Array(b, b.byteLength - 8));
      const mtoon = (isOutline) => ({ isMToonMaterial: true, isOutline, visible: true, outlineWidthFactor: 0.004,
        matcapFactor: { r: 1, g: 1, b: 1 }, parametricRimColorFactor: { r: 0.5, g: 0.5, b: 0.5 } });
      const materials = [mtoon(false), mtoon(true)];
      window.fakeVrm.models.push({ json, tail, stage: [o.stage.clientWidth, o.stage.clientHeight], materials });
      const model = { material: materials, traverse(f) { f(model); } };
      scene.children.push(model);
      const added = new Event('childadded');
      added.child = model;
      scene.dispatchEvent(added);
      if (!gone) o.ready();
    });
    const agent = o.stage.closest('.pane')?.dataset.agent;
    const emotion = (name) => window.fakeVrm.emotions.push({ agent, name, url: name ? o.emote(name) : null });
    return { state() {}, emotion, mouth() {}, dispose() { gone = true; canvas.remove(); } };
  },
};
";

/// Starts the daemon for `th` as the tray does, and waits until it answers.
fn start_daemon(cli: &Cli, th: &TestHome) {
    use portos_tray::portos::Portos as _;
    cli.start_daemon().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let o = run(th.path(), &["--no-ephemeral", "--json", "status"]);
        if o.status.success() && serde_json::from_slice::<Value>(&o.stdout).is_ok_and(|v| v["starting"] == false) {
            return;
        }
        assert!(Instant::now() < deadline, "the daemon did not start: {}", String::from_utf8_lossy(&o.stderr));
        std::thread::sleep(POLL);
    }
}

/// Clicks the button `id`.
fn click(page: &mut Cdp, id: &str) {
    text(page, &format!("document.getElementById('{id}').click()"));
}

/// The stepper: each step's label and class.
fn stepper(page: &mut Cdp) -> Value {
    text(
        page,
        "[...document.querySelectorAll('#boot-steps li')].filter((li) => !li.hidden).map((li) => [li.textContent.trim(), li.className])",
    )
}

/// The address the running sign-in's child printed (the daemon's), once
/// it has (an ended one's does not count).
fn sign_in_url(tray: &Tray) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(url) = tray.sign_in.lock().unwrap().as_ref().filter(|s| s.running()).and_then(cloud::SignIn::url) {
            return url;
        }
        assert!(Instant::now() < deadline, "the sign-in printed no address");
        std::thread::sleep(POLL);
    }
}

/// Sign in to Port OS, against a real daemon and a loopback token service
/// (never Port OS Cloud): the step comes after Port OS has started and is
/// required; Sign in runs the browser sign-in (the page names no address)
/// and says to finish in the browser, with Open the page again; the window
/// goes on by itself once the daemon has the link; already linked is done;
/// Cancel in the browser, an expired device code and an unreachable Port OS
/// are the error card with Try again; Sign in on another device shows the
/// code small.
#[test]
#[allow(clippy::too_many_lines)] // one story, read top to bottom
fn sign_in_to_port_os_opens_the_sign_in_page_and_goes_on_once_linked() {
    let Some(exe) = browser::find_or_skip("sign_in_to_port_os_opens_the_sign_in_page_and_goes_on_once_linked") else { return };
    let th = TestHome::new();
    let service = FakeTokenService::start();
    service.configure(&th);
    service.set_device_code_error(Some("authorization_pending"));
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let _stop = StopDaemon(&th);
    start_daemon(&cli, &th);

    // Port OS has started; the droid is still being set up.
    let tray = Arc::new(Tray {
        cli: cli.clone(),
        home: th.home.clone(),
        agents: Agents::new(None),
        boot: json!({}),
        commands: Mutex::new(vec![]),
        files: vec![],
        state: Some(json!({"boot": {"stage": "droid"}})),
        opened: Mutex::new(vec![]),
        sign_in: Mutex::new(None),
    });
    let server = Server::start(tray.clone());
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    let url = format!("http://127.0.0.1:{}/setup.html?view=setup", server.port);
    page.open_with(IPC, &url).unwrap();

    // The step, after Starting Port OS: one line, Sign in, and the small
    // other-device link. No skip.
    until(&mut page, "!document.getElementById('cloud-step').hidden", Duration::from_secs(30));
    // The step shows as the page asks, so the question may still be on its way.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !tray.commands.lock().unwrap().contains(&PageCommand::Cloud) {
        assert!(Instant::now() < deadline, "the page asks for the sign-in's state");
        std::thread::sleep(POLL);
    }
    has_one_header(&mut page, "Port OS", "the sign-in step");
    assert_eq!(
        stepper(&mut page),
        json!([["Starting Port OS", "done"], ["Sign in to Port OS", "active"], ["Setting up your agent", ""], ["Ready", ""]])
    );
    assert_eq!(buttons(&mut page, "cloud-step"), json!(["Sign in", "Sign in on another device"]));
    assert_eq!(text(&mut page, "document.getElementById('boot-live').textContent"), "Sign in to Port OS...");
    keeps_to_the_type_scale(&mut page, "the sign-in step");
    browser::screenshot(&mut page, "setup-signin", Some((520, 720)));

    // Sign in: the browser sign-in starts (its child opens the daemon's
    // page only if it is https://; the loopback token service's is http),
    // and the window says to finish in the browser.
    click(&mut page, "cloud-sign-in");
    until(&mut page, "document.getElementById('cloud-sign-in').textContent === 'Open the page again'", Duration::from_secs(30));
    assert_eq!(
        text(&mut page, "document.getElementById('cloud-text').textContent"),
        "Finish signing in in your browser. This window goes on by itself."
    );
    assert_eq!(buttons(&mut page, "cloud-step"), json!(["Open the page again", "Sign in on another device"]));
    assert_eq!(
        text(&mut page, "document.getElementById('boot-live').textContent"),
        "Sign in to Port OS: finish signing in in your browser."
    );
    keeps_to_the_type_scale(&mut page, "the sign-in step, waiting");
    browser::screenshot(&mut page, "setup-signin-waiting", Some((520, 720)));

    // Open the page again: the daemon's address, never one from the page;
    // pressing it starts no second sign-in.
    click(&mut page, "cloud-sign-in");
    let deadline = Instant::now() + Duration::from_secs(30);
    while tray.opened.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "Open the page again opened nothing");
        std::thread::sleep(POLL);
    }
    let authorize = tray.opened.lock().unwrap()[0].clone();
    assert!(authorize.starts_with(&format!("{}/oauth/authorize?", service.url())), "{authorize}");
    let commands = tray.commands.lock().unwrap().clone();
    assert_eq!(commands.iter().filter(|c| **c == PageCommand::CloudLink).count(), 1, "{commands:?}");
    assert!(commands.contains(&PageCommand::CloudReopen));

    // Required: the droid is ready, but the setup waits for the sign-in.
    text(&mut page, "window.portosSetup({boot: {stage: 'ready'}})");
    assert_eq!(text(&mut page, "document.getElementById('view-boot').classList.contains('on')"), true);
    assert_eq!(stepper(&mut page)[1], json!(["Sign in to Port OS", "active"]));

    // Signed in in the browser: it comes back to Port OS, the daemon stores
    // the link and the window goes on to the agent by itself.
    let (status, tab) = portos_testkit::sign_in_with_browser(&authorize).unwrap_or_else(|e| panic!("the browser at {authorize}: {e}"));
    assert_eq!(status, 200);
    assert!(tab.contains("You're signed in to Port OS"), "{tab}");
    until(&mut page, "document.getElementById('view-agents').classList.contains('on')", Duration::from_secs(30));
    assert_eq!(text(&mut page, "document.getElementById('title').textContent"), "Set up Port OS");
    assert_eq!(serde_json::from_slice::<Value>(&run(th.path(), &["--json", "cloud", "status"]).stdout).unwrap()["linked"], true);

    // Already linked: the step is done (the droid is being set up again
    // here), and signing in on another device is signed in too.
    page.open_with(IPC, &url).unwrap();
    until(&mut page, "document.querySelector('#boot-steps li[data-stage=\"cloud\"]').className === 'done'", Duration::from_secs(30));
    assert_eq!(stepper(&mut page)[2], json!(["Setting up your agent", "active"]));
    assert_eq!(text(&mut page, "document.getElementById('cloud-step').hidden"), true);
    assert_eq!(cloud::device_link(&cli), json!({"cloud": {"state": "linked", "connection": "disabled"}}), "ALREADY_LINKED");

    // Cancel on the sign-in page: the tab says so, and the window shows
    // the error card with Try again alone.
    assert!(run(th.path(), &["cloud", "unlink"]).status.success());
    service.set_authorize_error(Some("access_denied"));
    page.open_with(IPC, &url).unwrap();
    until(&mut page, "!document.getElementById('cloud-step').hidden", Duration::from_secs(30));
    click(&mut page, "cloud-sign-in");
    let (_, tab) = portos_testkit::sign_in_with_browser(&sign_in_url(&tray)).unwrap();
    assert!(tab.contains("Sign-in was cancelled"), "{tab}");
    until(&mut page, "!document.getElementById('cloud-error').hidden", Duration::from_secs(30));
    let card = browser::error_card(&mut page, "#cloud-error");
    assert_eq!((card["title"].clone(), card["code"].clone()), (json!("Sign-in was cancelled"), json!("LINK_DENIED")), "{card}");
    assert_eq!(buttons(&mut page, "cloud-error"), json!(["Details", "Try again"]), "no skip");
    assert_eq!(text(&mut page, "document.getElementById('cloud-step').hidden"), true);
    assert_eq!(stepper(&mut page)[1], json!(["Sign in to Port OS", "failed"]));
    assert_eq!(text(&mut page, "document.getElementById('boot-live').textContent"), "Sign in to Port OS: Sign-in was cancelled");
    keeps_to_the_type_scale(&mut page, "the sign-in step, cancelled");
    browser::screenshot(&mut page, "setup-signin-cancelled", Some((520, 720)));

    // Try again, then Sign in on another device: the browser sign-in
    // stops, and the daemon's code is there small, with Copy.
    service.set_authorize_error(None);
    click(&mut page, "cloud-retry");
    until(&mut page, "document.getElementById('cloud-sign-in').textContent === 'Open the page again'", Duration::from_secs(30));
    click(&mut page, "cloud-device");
    until(&mut page, "document.getElementById('cloud-code').textContent === 'TEST-CODE'", Duration::from_secs(30));
    assert_eq!(
        text(&mut page, "document.getElementById('cloud-text').textContent"),
        "Sign in on your phone or another computer. This window goes on by itself."
    );
    let page_text = service.url().trim_start_matches("http://").to_owned() + "/device";
    assert_eq!(text(&mut page, "document.getElementById('cloud-page').textContent"), page_text.as_str());
    assert_eq!(buttons(&mut page, "cloud-step"), json!(["Sign in on this computer", "Copy"]));
    assert!(!tray.sign_in.lock().unwrap().as_ref().is_some_and(cloud::SignIn::running), "the browser sign-in stopped");
    browser::screenshot(&mut page, "setup-signin-device", Some((520, 720)));

    // The code expires before it is approved: the error card.
    service.set_device_code_error(Some("expired_token"));
    until(
        &mut page,
        "document.querySelector('#cloud-error .error-card-code code')?.textContent === 'LINK_EXPIRED'",
        Duration::from_secs(30),
    );
    assert_eq!(browser::error_card(&mut page, "#cloud-error")["title"], "The sign-in took too long");

    // Port OS Cloud stops answering after the browser came back: the code
    // could not be redeemed, and the error card says to check the network.
    click(&mut page, "cloud-retry");
    until(&mut page, "document.getElementById('cloud-sign-in').textContent === 'Open the page again'", Duration::from_secs(30));
    let (_, location, _) = portos_testkit::http_get(&sign_in_url(&tray)).unwrap();
    drop(service);
    let (status, _, _) = portos_testkit::http_get(&location.unwrap()).unwrap();
    assert_eq!(status, 200);
    until(
        &mut page,
        "document.querySelector('#cloud-error .error-card-code code')?.textContent === 'CLOUD_UNREACHABLE'",
        Duration::from_secs(30),
    );
    assert_eq!(browser::error_card(&mut page, "#cloud-error")["title"], "Couldn't reach Port OS");
    keeps_to_the_type_scale(&mut page, "the sign-in step, failed");
    browser::screenshot(&mut page, "setup-signin-error", Some((520, 720)));
    *tray.sign_in.lock().unwrap() = None;
}

/// A VRM with a rim matcap, as the agents' models have: a VRM 0.x material
/// with `_SphereAdd` and a VRM 1.0 one with `matcapTexture`, and a binary
/// chunk ending `BINDATA!`.
fn rimmed_vrm() -> Vec<u8> {
    let gltf = json!({
        "asset": {"version": "2.0"},
        "extensionsUsed": ["VRM"],
        "materials": [{"name": "Body", "extensions": {"VRMC_materials_mtoon": {"specVersion": "1.0", "matcapTexture": {"index": 1}}}}],
        "extensions": {"VRM": {"materialProperties": [{"name": "Body", "textureProperties": {"_MainTex": 0, "_SphereAdd": 1}}]}},
    });
    let mut json = gltf.to_string().into_bytes();
    while !json.len().is_multiple_of(4) {
        json.push(b' ');
    }
    let bin = b"some model data, BINDATA!";
    let mut bin = bin.to_vec();
    while !bin.len().is_multiple_of(4) {
        bin.insert(0, 0);
    }
    let len = |n: usize| u32::try_from(n).unwrap().to_le_bytes();
    let mut out = Vec::new();
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&len(12 + 8 + json.len() + 8 + bin.len()));
    out.extend_from_slice(&len(json.len()));
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&json);
    out.extend_from_slice(&len(bin.len()));
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&bin);
    out
}

/// The fake runtime's last model's materials: the surface's and the outline
/// pass's outline width, whether the outline pass is drawn, and the matcap's
/// and rim colour's red.
const OUTLINE: &str = "(([surface, pass]) => [surface.outlineWidthFactor, pass.outlineWidthFactor, pass.visible, \
                       surface.matcapFactor.r, surface.parametricRimColorFactor.r])(window.fakeVrm.models.at(-1).materials)";
const OUTLINE_ON: &str = "[0.004,0.004,true,1,0.5]";
const OUTLINE_OFF: &str = "[0,0,false,0,0]";

/// The bottom of `selector`'s box, less the top of the dots: how far the
/// character stops short of the dots (negative: over them).
fn short_of_dots(page: &mut Cdp, selector: &str) -> f64 {
    let gap = format!(
        "document.getElementById('dots').getBoundingClientRect().top - document.querySelector('{selector}').getBoundingClientRect().bottom"
    );
    text(page, &gap).as_f64().unwrap()
}

#[test]
fn each_character_fills_the_space_down_to_the_dots_and_has_no_rim() {
    let Some(exe) = browser::find_or_skip("each_character_fills_the_space_down_to_the_dots_and_has_no_rim") else { return };
    // ... and its outline shows only while the pointer or the focus is on it.
    let th = TestHome::new();
    // Claudia's pack (the tests' fake) and Shibu's VRM, with a rim matcap.
    let install = th.path().join("install").join("agents");
    std::fs::create_dir_all(install.join("shibu")).unwrap();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-agent/tests/fixtures/character");
    portos_agent::character::install(&portos_agent::character::check(&fixture).unwrap(), &install.join("claudia")).unwrap();
    std::fs::write(install.join("shibu").join("model.vrm"), rimmed_vrm()).unwrap();
    let agents = Agents::new(Some(install));
    let state = json!({"boot": {"stage": "ready"}, "agents": agents.page_state(&th.home)});
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let tray = Arc::new(Tray {
        cli,
        home: th.home.clone(),
        agents,
        boot: json!({}),
        commands: Mutex::new(vec![]),
        files: vec![("/vrm.js", "text/javascript", FAKE_VRM)],
        state: Some(state),
        opened: Mutex::new(vec![]),
        sign_in: Mutex::new(None),
    });
    let server = Server::start(tray);
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();

    // The setup window's size, and a narrow one.
    for (width, height) in [(520, 720), (380, 640)] {
        let size = json!({"width": width, "height": height, "deviceScaleFactor": 1, "mobile": false});
        page.call("Emulation.setDeviceMetricsOverride", size).unwrap();
        page.open_with(IPC, &format!("http://127.0.0.1:{}/setup.html?view=agents", server.port)).unwrap();
        until(&mut page, "document.querySelectorAll('#dots button').length === 5", Duration::from_secs(30));

        // Claudia's box reaches the dots: no gap under her.
        text(&mut page, "document.querySelectorAll('#dots button')[0].click()");
        until(&mut page, "document.getElementById('stage').dataset.ready === 'claudia'", Duration::from_secs(30));
        let short = short_of_dots(&mut page, ".pane[data-agent=claudia] .view");
        assert!((0.0..=10.0).contains(&short), "{width}x{height}: Claudia stops {short}px short of the dots");

        // So does Shibu's canvas, half as wide as tall (from the top of her
        // head to mid-thigh), faded at the bottom.
        text(&mut page, "document.querySelectorAll('#dots button')[2].click()");
        until(&mut page, "document.getElementById('stage').dataset.ready === 'shibu'", Duration::from_secs(30));
        let canvas = ".pane[data-agent=shibu] canvas";
        let short = short_of_dots(&mut page, canvas);
        assert!((0.0..=10.0).contains(&short), "{width}x{height}: Shibu stops {short}px short of the dots");
        let shape = text(
            &mut page,
            &format!("(({{width, height}}) => height / width)(document.querySelector('{canvas}').getBoundingClientRect())"),
        );
        assert!((shape.as_f64().unwrap() - 2.0).abs() < 0.02, "{width}x{height}: Shibu's canvas is {shape} times as tall as wide");
        let mask = text(&mut page, "getComputedStyle(document.querySelector('.pane[data-agent=shibu] .view')).maskImage");
        // A gradient down, from opaque to transparent.
        let down = mask.as_str().unwrap().split("linear-gradient(rgb(0, 0, 0) ").nth(1).unwrap_or_default();
        assert!(down.ends_with("rgba(0, 0, 0, 0))"), "{width}x{height}: no fade at the bottom: {mask}");
        // The runtime draws her at twice the size, shown at half: smooth edges.
        let stage =
            text(&mut page, "window.fakeVrm.models.at(-1).stage[1] / document.querySelector('.pane[data-agent=shibu] .view').clientHeight");
        assert!((stage.as_f64().unwrap() - 2.0).abs() < 0.01, "{width}x{height}: drawn at {stage} times the size");
    }

    // The runtime got her model without its rim matcap, the rest kept.
    let model = text(&mut page, "window.fakeVrm.models[0]");
    assert_eq!(model["json"]["extensions"]["VRM"]["materialProperties"][0]["textureProperties"], json!({"_MainTex": 0}));
    assert_eq!(model["json"]["materials"][0]["extensions"]["VRMC_materials_mtoon"], json!({"specVersion": "1.0"}));
    assert_eq!(model["tail"], "BINDATA!");

    // Her outline and rim are off until the pointer is over her, and fade in.
    assert_eq!(text(&mut page, OUTLINE), json!([0, 0, false, 0, 0]), "no outline before the pointer is over her");
    let hi = text(
        &mut page,
        "(({x, y, width, height}) => [x + width / 2, y + height / 2])(document.getElementById('hi').getBoundingClientRect())",
    );
    let over = json!({"type": "mouseMoved", "x": hi[0], "y": hi[1]});
    let away = json!({"type": "mouseMoved", "x": -1, "y": -1});
    page.call("Input.dispatchMouseEvent", over.clone()).unwrap();
    until(&mut page, &format!("JSON.stringify({OUTLINE}) === '{OUTLINE_ON}'"), Duration::from_secs(5));
    page.call("Input.dispatchMouseEvent", away.clone()).unwrap();
    until(&mut page, &format!("JSON.stringify({OUTLINE}) === '{OUTLINE_OFF}'"), Duration::from_secs(5));
    // The keyboard focus on her shows it too.
    page.call("Input.dispatchKeyEvent", json!({"type": "keyDown", "key": "Shift", "windowsVirtualKeyCode": 16})).unwrap();
    page.call("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": "Shift", "windowsVirtualKeyCode": 16})).unwrap();
    text(&mut page, "document.getElementById('hi').focus()");
    until(&mut page, &format!("JSON.stringify({OUTLINE}) === '{OUTLINE_ON}'"), Duration::from_secs(5));
    text(&mut page, "document.getElementById('hi').blur()");
    until(&mut page, &format!("JSON.stringify({OUTLINE}) === '{OUTLINE_OFF}'"), Duration::from_secs(5));
    // With reduced motion it comes and goes at once.
    page.call("Emulation.setEmulatedMedia", json!({"features": [{"name": "prefers-reduced-motion", "value": "reduce"}]})).unwrap();
    page.call("Input.dispatchMouseEvent", over).unwrap();
    assert_eq!(text(&mut page, &format!("JSON.stringify({OUTLINE})")), OUTLINE_ON);
    page.call("Input.dispatchMouseEvent", away).unwrap();
    assert_eq!(text(&mut page, &format!("JSON.stringify({OUTLINE})")), OUTLINE_OFF);

    drop(page);
    drop(browser);
}

/// The last emote the fake runtime was told to play for `agent`, and its
/// definition as the runtime would fetch it.
fn last_emote(page: &mut Cdp, agent: &str) -> (String, Value) {
    let last = format!("window.fakeVrm.emotions.filter((e) => e.agent === '{agent}').at(-1)");
    let name = text(page, &format!("{last}?.name ?? null"));
    let definition = text(page, &format!("(async (e) => e?.url ? (await fetch(e.url)).json() : null)({last})"));
    (name.as_str().unwrap_or_default().to_owned(), definition)
}

#[test]
fn each_vrm_agent_rests_in_its_own_pose() {
    let Some(exe) = browser::find_or_skip("each_vrm_agent_rests_in_its_own_pose") else { return };
    let th = TestHome::new();
    let install = th.path().join("install").join("agents");
    for id in ["vita", "shibu", "shino"] {
        std::fs::create_dir_all(install.join(id)).unwrap();
        std::fs::write(install.join(id).join("model.vrm"), rimmed_vrm()).unwrap();
    }
    let agents = Agents::new(Some(install));
    let state = json!({"boot": {"stage": "ready"}, "agents": agents.page_state(&th.home)});
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let tray = Arc::new(Tray {
        cli,
        home: th.home.clone(),
        agents,
        boot: json!({}),
        commands: Mutex::new(vec![]),
        files: vec![("/vrm.js", "text/javascript", FAKE_VRM)],
        state: Some(state),
        opened: Mutex::new(vec![]),
        sign_in: Mutex::new(None),
    });
    let server = Server::start(tray);
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    let size = json!({"width": 520, "height": 720, "deviceScaleFactor": 1, "mobile": false});
    page.call("Emulation.setDeviceMetricsOverride", size).unwrap();
    // Motion, whatever the machine prefers (CI's runners ask for less).
    let motion = json!({"features": [{"name": "prefers-reduced-motion", "value": "no-preference"}]});
    page.call("Emulation.setEmulatedMedia", motion).unwrap();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/setup.html?view=agents", server.port)).unwrap();
    until(&mut page, "document.querySelectorAll('#dots button').length === 5", Duration::from_secs(30));

    // Each VRM agent, when its slide shows, is put in its own pose: a looping
    // emote that moves a little (a breath), its own bones.
    let mut poses: Vec<(String, Value)> = vec![];
    for (dot, id) in [(1, "vita"), (2, "shibu"), (3, "shino")] {
        text(&mut page, &format!("document.querySelectorAll('#dots button')[{dot}].click()"));
        until(&mut page, &format!("document.getElementById('stage').dataset.ready === '{id}'"), Duration::from_secs(30));
        let pane = format!("document.querySelector('.pane[data-agent={id}]').dataset.pose");
        until(&mut page, &format!("({pane} || '').startsWith('pose_')"), Duration::from_secs(10));
        let (name, definition) = last_emote(&mut page, id);
        assert_eq!(text(&mut page, &pane), name, "{id}: its pane names the pose it is in");
        assert_eq!(definition["name"], name, "{id}");
        assert_eq!(definition["loop"], true, "{id}: {definition}");
        let keys = definition["keyframes"].as_array().unwrap();
        assert!(keys.len() >= 2 && keys[0]["bones"] != keys[1]["bones"], "{id}: the pose does not move: {definition}");
        assert!(keys[0]["bones"].get("rightUpperArm").is_some(), "{id}: the pose leaves the arms hanging: {definition}");
        poses.push((name, keys[0]["bones"].clone()));
    }
    for (i, (name, bones)) in poses.iter().enumerate() {
        for (other, other_bones) in &poses[i + 1..] {
            assert_ne!(name, other, "two agents share a pose");
            assert_ne!(bones, other_bones, "{name} and {other} stand the same");
        }
    }
    let (shino, shino_bones) = poses[2].clone();

    // A click plays a gesture, then she goes back to her pose.
    text(&mut page, "document.getElementById('hi').click()");
    let gesture = text(&mut page, "document.getElementById('carousel').dataset.emote");
    assert_eq!(last_emote(&mut page, "shino").0, gesture.as_str().unwrap());
    let back = format!("window.fakeVrm.emotions.filter((e) => e.agent === 'shino').at(-1).name === '{shino}'");
    until(&mut page, &back, Duration::from_secs(10));

    // With reduced motion she keeps her pose, held still: one frame, the
    // same at each end, which also holds the bones the pose leaves out.
    let reduce = json!({"features": [{"name": "prefers-reduced-motion", "value": "reduce"}]});
    page.call("Emulation.setEmulatedMedia", reduce).unwrap();
    let held = format!("{shino}_still");
    until(&mut page, &format!("document.querySelector('.pane[data-agent=shino]').dataset.pose === '{held}'"), Duration::from_secs(10));
    let (name, definition) = last_emote(&mut page, "shino");
    assert_eq!(name, held);
    assert_eq!(definition["loop"], false, "{definition}");
    let keys = definition["keyframes"].as_array().unwrap();
    assert!(keys.iter().all(|k| k["bones"] == keys[0]["bones"]), "the held pose moves: {definition}");
    let bones = keys[0]["bones"].as_object().unwrap();
    for (bone, r) in shino_bones.as_object().unwrap() {
        assert_eq!(&bones[bone], r, "the held pose is not her pose: {bone}");
    }
    assert!(bones.contains_key("hips") && bones.contains_key("spine"), "the held pose lets her sway: {definition}");

    drop(page);
    drop(browser);
}

const CHARACTERS: &str = include_str!("../../portos-agent/assets/characters.js");
const POSTER: &str = include_str!("../../../scripts/character_poster.js");
const CLAUDIA_MANIFEST: &str = include_str!("../../../assets/agents/claudia/character.json");
const CLAUDIA: &str = include_str!("../../../assets/agents/claudia/character.js");

/// In a page with `characters.js` and `scripts/character_poster.js`: a
/// stand-in for Claudia's portrait (it is in Git LFS, which CI does not
/// fetch: figures in flat colours, her art's size), and her poster drawn
/// from it by her real script, as the poster script draws it, in the state
/// her slide rests her in (poses.js). Both as PNG bytes.
const STAND_INS: &str = r##"
(async () => {
  const art = document.createElement("canvas");
  art.width = 1122;
  art.height = 1402;
  const c = art.getContext("2d");
  c.fillStyle = "#3b3150";
  c.fillRect(200, 60, 720, 700);
  c.fillStyle = "#d9a07a";
  c.fillRect(380, 200, 360, 440);
  c.fillStyle = "#c8551f";
  c.fillRect(160, 700, 800, 702);
  c.fillStyle = "#202020";
  c.fillRect(420, 640, 280, 762);
  const portrait = art.toDataURL("image/png");
  const files = {
    "character.json": "data:application/json," + encodeURIComponent(MANIFEST),
    "character.js": "data:text/javascript," + encodeURIComponent(SCRIPT),
    "portrait.png": portrait,
  };
  const poster = await window.portosPoster({ files, state: "listening", scale: 1 });
  const bytes = (url) => Array.from(atob(url.slice(url.indexOf(",") + 1)), (ch) => ch.charCodeAt(0));
  return [bytes(portrait), bytes(poster)];
})()
"##;

/// Keeps a copy of Claudia's live canvas as it is when her slide is first
/// drawn (`live`): her first frame, before the next one replaces it. Runs
/// before the page's own scripts.
const KEEP_FIRST_FRAME: &str = r#"
window.firstFrame = null;
new MutationObserver((_, watch) => {
  const pane = document.querySelector(".pane[data-agent=claudia]");
  if (!pane?.classList.contains("live")) return;
  const live = pane.querySelector(".view canvas");
  const copy = document.createElement("canvas");
  copy.width = live.width;
  copy.height = live.height;
  copy.getContext("2d").drawImage(live, 0, 0);
  window.firstFrame = copy;
  watch.disconnect();
}).observe(document, { subtree: true, attributes: true, attributeFilter: ["class"] });
"#;

/// Claudia's poster layer drawn where the page places it, against her
/// first live frame, pixel for pixel: each one's bounds (where it is
/// opaque) and the share of pixels that differ.
const POSTER_AGAINST_LIVE: &str = r#"
(async () => {
  const pane = document.querySelector(".pane[data-agent=claudia]");
  const view = pane.querySelector(".view");
  const layer = pane.querySelector(".poster");
  const style = getComputedStyle(layer);
  const [sw, sh] = style.backgroundSize.split(" ").map(parseFloat);
  const [px, py] = style.backgroundPosition.split(" ").map(parseFloat);
  const url = style.backgroundImage.slice(5, -2);
  const img = new Image();
  img.src = url;
  await img.decode();
  const first = window.firstFrame;
  const { width: w, height: h } = first;
  const [kx, ky] = [w / view.clientWidth, h / view.clientHeight];
  const still = document.createElement("canvas");
  still.width = w;
  still.height = h;
  const g = still.getContext("2d");
  g.drawImage(img, px * kx, py * ky, sw * kx, sh * ky);
  const a = g.getImageData(0, 0, w, h).data;
  const b = first.getContext("2d").getImageData(0, 0, w, h).data;
  const bounds = (d) => {
    let [x0, y0, x1, y1] = [w, h, -1, -1];
    for (let y = 0; y < h; y++) {
      for (let x = 0; x < w; x++) {
        if (d[(y * w + x) * 4 + 3] < 128) continue;
        [x0, y0, x1, y1] = [Math.min(x0, x), Math.min(y0, y), Math.max(x1, x), Math.max(y1, y)];
      }
    }
    return [x0, y0, x1, y1];
  };
  // Premultiplied: a pixel differs when a channel is off by more than 48.
  const channel = (d, i, k) => (k < 3 ? (d[i + k] * d[i + 3]) / 255 : d[i + 3]);
  let differ = 0;
  for (let i = 0; i < a.length; i += 4) {
    if ([0, 1, 2, 3].some((k) => Math.abs(channel(a, i, k) - channel(b, i, k)) > 48)) differ++;
  }
  return { url, poster: bounds(a), live: bounds(b), differ: differ / (w * h) };
})()
"#;

/// Claudia's slide shows her poster at once: a frame of her own renderer,
/// in the pose her slide rests her in, placed where her live character
/// then draws. Her first live frame is the poster, with motion or without:
/// the switch from one to the other moves nothing.
#[test]
fn claudia_s_poster_is_her_first_frame() {
    let Some(exe) = browser::find_or_skip("claudia_s_poster_is_her_first_frame") else { return };
    let th = TestHome::new();
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    // Her poster, as scripts/character_poster.mjs draws it (still).
    let reduce = json!({"features": [{"name": "prefers-reduced-motion", "value": "reduce"}]});
    page.call("Emulation.setEmulatedMedia", reduce).unwrap();
    page.eval(CHARACTERS).unwrap();
    page.eval(POSTER).unwrap();
    let stand_ins = STAND_INS.replace("MANIFEST", &json!(CLAUDIA_MANIFEST).to_string()).replace("SCRIPT", &json!(CLAUDIA).to_string());
    let stand_ins = page.eval(&stand_ins).unwrap();
    let png = |v: &Value| v.as_array().unwrap().iter().map(|b| u8::try_from(b.as_u64().unwrap()).unwrap()).collect::<Vec<u8>>();

    // Her pack, installed: her real manifest and script, the stand-ins for
    // her art.
    let install = th.path().join("install").join("agents");
    let pack = install.join("claudia");
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(pack.join("character.json"), CLAUDIA_MANIFEST).unwrap();
    std::fs::write(pack.join("character.js"), CLAUDIA).unwrap();
    std::fs::write(pack.join("portrait.png"), png(&stand_ins[0])).unwrap();
    std::fs::write(pack.join("poster.png"), png(&stand_ins[1])).unwrap();
    let agents = Agents::new(Some(install));
    let state = json!({"boot": {"stage": "ready"}, "agents": agents.page_state(&th.home)});
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let tray = Arc::new(Tray {
        cli,
        home: th.home.clone(),
        agents,
        boot: json!({}),
        commands: Mutex::new(vec![]),
        files: vec![],
        state: Some(state),
        opened: Mutex::new(vec![]),
        sign_in: Mutex::new(None),
    });
    let server = Server::start(tray);

    let size = json!({"width": 520, "height": 720, "deviceScaleFactor": 1, "mobile": false});
    page.call("Emulation.setDeviceMetricsOverride", size).unwrap();
    for motion in ["no-preference", "reduce"] {
        page.call("Emulation.setEmulatedMedia", json!({"features": [{"name": "prefers-reduced-motion", "value": motion}]})).unwrap();
        page.open_with(&format!("{IPC}{KEEP_FIRST_FRAME}"), &format!("http://127.0.0.1:{}/setup.html?view=agents", server.port)).unwrap();
        // Her slide shows first, and her line plays: she still starts in
        // her pose.
        until(&mut page, "document.getElementById('agent-name').textContent === 'Claudia'", Duration::from_secs(30));
        until(&mut page, "!!document.querySelector('.pane[data-agent=claudia] .poster')", Duration::from_secs(30));
        until(&mut page, "!!window.firstFrame", Duration::from_secs(30));

        let seen = text(&mut page, POSTER_AGAINST_LIVE);
        assert!(seen["url"].as_str().unwrap().ends_with("/agents/claudia/poster.png"), "{motion}: her poster, not her art: {seen}");
        for (p, l) in seen["poster"].as_array().unwrap().iter().zip(seen["live"].as_array().unwrap()) {
            let (p, l) = (p.as_f64().unwrap(), l.as_f64().unwrap());
            assert!((p - l).abs() <= 3.0, "{motion}: the poster's bounds are not her first frame's: {seen}");
        }
        let differ = seen["differ"].as_f64().unwrap();
        assert!(differ < 0.02, "{motion}: {:.1}% of the poster differs from her first frame: {seen}", differ * 100.0);
    }

    drop(page);
    drop(browser);
}
