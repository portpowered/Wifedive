//! The Wifedive drivers the tray's tests share (wire Task 26's, kept in one place for Task 27):
//! `portos` runs, the daemon (stopped with `portos stop` when dropped), the setup window in a
//! headless browser with the tray's own handlers for its steps ([`Setup`]), and the microphone
//! and screen steps as a person takes them.

use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portos_config::Home;
use portos_testkit::browser::{self, Browser, Cdp};
use portos_testkit::skydive::FakeSkydive;
use portos_testkit::{TestHome, workspace_bin};
use portos_tray::agents::Agents;
use portos_tray::page::Command as PageCommand;
use portos_tray::portos::Cli;
use portos_tray::wifedive;
use serde_json::{Map, Value, json};

use super::Server;

pub const POLL: Duration = Duration::from_millis(100);
pub const WAIT: Duration = Duration::from_secs(20);

/// `portos --home <home> <args>`, logging warnings only.
pub fn run(home: &Path, args: &[&str]) -> Output {
    Command::new(workspace_bin("portos"))
        .arg("--home")
        .arg(home)
        .env("PORTOS_LOG", "warn")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// What a run printed, both streams.
pub fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

/// The tray's way of running `portos` for this home.
pub fn cli(th: &TestHome) -> Cli {
    Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() }
}

/// The daemon. Dropped, it is stopped with `portos stop`, so it takes its plugin workers down with
/// it, and waited for; killed only if it has not gone by the deadline.
pub struct Daemon {
    child: Child,
    home: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = run(&self.home, &["stop"]);
        let deadline = Instant::now() + WAIT;
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(POLL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The daemon for `home`, ready once every instance is. `codex_home` is its `CODEX_HOME` (where
/// the fake sign-in is); without one it has none.
pub fn start_daemon(home: &Path, codex_home: Option<&Path>) -> Daemon {
    let mut c = Command::new(workspace_bin("portos"));
    c.arg("--home").arg(home).env("PORTOS_LOG", "warn").arg("daemon");
    match codex_home {
        Some(dir) => c.env("CODEX_HOME", dir),
        None => c.env_remove("CODEX_HOME"),
    };
    let child = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let daemon = Daemon { child, home: home.to_owned() };
    wait_ready(home);
    daemon
}

/// Waits until the daemon has started and every instance it has is ready.
pub fn wait_ready(home: &Path) {
    wait_for("the daemon did not become ready", || {
        let o = run(home, &["--no-ephemeral", "--json", "status"]);
        serde_json::from_slice::<Value>(&o.stdout)
            .is_ok_and(|v| v["starting"] == false && v["instances"]["ready"] == v["instances"]["configured"])
    });
}

/// Polls `ok` until it holds; fails with `what` after [`WAIT`].
pub fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ok() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(POLL);
    }
}

/// The `wifedive` instance's `[config]`.
pub fn config(home: &Home) -> Map<String, Value> {
    wifedive::config(home).unwrap()
}

/// `portos wifedive analytics`: (the choice, whether anything would be sent).
pub fn analytics(th: &TestHome) -> (Value, Value) {
    let status = analytics_status(th);
    (status["analytics"].clone(), status["enabled"].clone())
}

/// `portos wifedive analytics`, whole.
pub fn analytics_status(th: &TestHome) -> Value {
    serde_json::from_slice(&run(th.path(), &["--json", "wifedive", "analytics"]).stdout).unwrap()
}

/// What the tray does for the setup window: its state (`base`, which a test may change) with the
/// Wifedive steps' own, and their changes; every command the page sent is kept.
pub struct SetupTray {
    pub cli: Cli,
    pub home: Home,
    pub agents: Agents,
    pub base: Mutex<Value>,
    pub commands: Mutex<Vec<PageCommand>>,
}

impl SetupTray {
    fn command(&self, body: &str) -> Value {
        let Some(command) = PageCommand::parse(body) else { return json!({}) };
        self.commands.lock().unwrap().push(command.clone());
        match command {
            PageCommand::Refresh => {
                let mut state = self.base.lock().unwrap().clone();
                if self.home.instances_dir().join("agent.toml").is_file() {
                    state["codex"] = portos_tray::first_run::page_state(&self.cli, &self.home)["codex"].take();
                }
                state["wifedive"] = wifedive::state(&self.cli, &self.home);
                state
            }
            PageCommand::Wifedive(change, save) => wifedive::answer(&self.cli, &self.home, &change, save),
            // The tray makes the agent the droid, then answers with it chosen.
            PageCommand::Choose(agent) => {
                let mut base = self.base.lock().unwrap();
                base["agents"]["chosen"] = json!(agent);
                json!({"agents": base["agents"].clone()})
            }
            _ => json!({}),
        }
    }

    pub fn sent(&self, command: &PageCommand) -> bool {
        self.commands.lock().unwrap().contains(command)
    }
}

impl super::Respond for SetupTray {
    fn respond(&self, stream: TcpStream) {
        super::answer(stream, &self.agents, |body| self.command(body));
    }
}

/// The window's `window.ipc`, over `/ipc`, as in `setup_page.rs`.
const IPC: &str = r"
window.ipc = {
  postMessage(body) {
    fetch('/ipc', { method: 'POST', body })
      .then((r) => r.json())
      .then((state) => {
        if (JSON.parse(body).cmd === 'microphone') {
          window.microphoneAnswer = { name: state.wifedive?.microphone, reason: state.wifediveError?.reason };
        }
        if (Object.keys(state).length) window.portosSetup(state);
      });
  },
};
";

/// The setup window open on the tray's page, with the tray's handlers. Fields drop in order: the
/// page, the browser, then the server.
pub struct Setup {
    pub page: Cdp,
    _browser: Browser,
    _server: Server,
    pub tray: Arc<SetupTray>,
}

impl Setup {
    /// Opens `setup.html` in the browser at `exe`, with `base` as the tray's state.
    pub fn open(exe: &Path, th: &TestHome, base: Value) -> Self {
        Self::open_with_ipc(exe, th, base, IPC)
    }

    pub fn open_with_ipc(exe: &Path, th: &TestHome, base: Value, ipc: &str) -> Self {
        let tray = Arc::new(SetupTray {
            cli: cli(th),
            home: th.home.clone(),
            agents: Agents::new(None),
            base: Mutex::new(base),
            commands: Mutex::new(vec![]),
        });
        let server = Server::start(tray.clone());
        let dir = th.path().join("browser");
        // Keep the fake microphone's Web Audio graph ticking when the Mac
        // has no active output device. The meter and echo checks still read
        // the real analyser and the browser's synthetic audio stream.
        let extra = if cfg!(target_os = "macos") { vec!["--disable-audio-output".into()] } else { Vec::new() };
        let browser = Browser::launch(exe, &dir.join("profile"), &dir.join("browser.log"), &extra);
        let mut page = browser.page();
        page.open_with(ipc, &format!("http://127.0.0.1:{}/setup.html", server.port)).unwrap();
        Self { page, _browser: browser, _server: server, tray }
    }

    /// The tray's state for a page past the start: Port OS ready and linked, the agents listed and
    /// Codex signed in.
    pub fn ready_state(th: &TestHome) -> Value {
        let signed_in = json!({"state": "signed-in", "message": "Codex, signed in.", "login": null});
        json!({"boot": {"stage": "ready"}, "standaloneVoice": false, "cloud": {"state": "linked"}, "agents": Agents::new(None).page_state(&th.home), "codex": signed_in})
    }
}

/// Waits until `expression` is true in the page.
pub fn until(page: &mut Cdp, expression: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        if page.eval(expression).unwrap_or(Value::Null) == Value::Bool(true) {
            return;
        }
        assert!(Instant::now() < deadline, "the page never had {expression}");
        std::thread::sleep(POLL);
    }
}

pub fn eval(page: &mut Cdp, expression: &str) -> Value {
    page.eval(expression).unwrap()
}

/// Waits until the step `view` is the one on show.
pub fn on(page: &mut Cdp, view: &str) {
    let deadline = Instant::now() + WAIT;
    let expression = format!("document.getElementById('{view}').classList.contains('on')");
    while page.eval(&expression).unwrap_or(Value::Null) != Value::Bool(true) {
        let showing = page.eval("[...document.querySelectorAll('body > section.on')].map((s) => s.id).join()");
        assert!(Instant::now() < deadline, "the page never showed {view}; it shows {showing:?}");
        std::thread::sleep(POLL);
    }
}

pub fn click(page: &mut Cdp, id: &str) {
    eval(page, &format!("document.getElementById('{id}').click()"));
}

pub fn type_scale(page: &mut Cdp, at: &str) {
    let problems = browser::type_scale_problems(page, "");
    assert!(problems.is_empty(), "{at}:\n{}", problems.join("\n"));
}

/// `portos wifedive displays`, once the worker (restarted by a change) answers again.
pub fn displays(th: &TestHome) -> Value {
    let mut listed = Value::Null;
    wait_for("the wifedive worker did not answer get-displays", || {
        let o = run(th.path(), &["--no-ephemeral", "--json", "wifedive", "displays"]);
        listed = serde_json::from_slice(&o.stdout).unwrap_or_default();
        o.status.success()
    });
    listed
}

/// The value of the browser's fake microphone in the picker, once listed.
pub fn fake_microphone(page: &mut Cdp) -> String {
    until(
        page,
        "!document.getElementById('mic-test').disabled && [...document.getElementById('mic-pick').options].some((o) => o.value.startsWith('Fake'))",
    );
    let fake = eval(page, "[...document.getElementById('mic-pick').options].find((o) => o.value.startsWith('Fake')).value");
    fake.as_str().unwrap().to_owned()
}

/// Picks `name` and waits for the page to receive the save reply before clicking Next.
pub fn pick_microphone(page: &mut Cdp, home: &Home, name: &str) {
    eval(
        page,
        &format!(
            "window.microphoneAnswer = null; const p = document.getElementById('mic-pick'); p.value = {name:?}; p.dispatchEvent(new Event('change'))"
        ),
    );
    until(page, "window.microphoneAnswer !== null");
    assert_eq!(eval(page, "window.microphoneAnswer"), json!({"name": name}), "the microphone save must succeed");
    assert_eq!(config(home).get("microphone"), Some(&json!(name)), "the microphone save reply follows persistence");
}

/// Step 5 as it opens: the displays (asked for again as the step comes), the primary one
/// chosen and the screen ticked already, so Next is ready; nothing is granted until Next. The
/// person can untick it, and Next waits again.
pub fn screen_step_before_the_tick(page: &mut Cdp, th: &TestHome, listed: &Value) {
    on(page, "view-screen");
    let count = listed["displays"].as_array().map_or(0, Vec::len).max(1);
    until(page, &format!("document.querySelectorAll('#displays .display').length === {count}"));
    assert_eq!(eval(page, "document.querySelector('#displays input:checked').value"), "primary");
    assert_eq!(eval(page, "document.getElementById('screen-ok').checked"), true, "the screen starts ticked");
    assert_eq!(eval(page, "document.getElementById('next').disabled"), false, "Next is ready with the tick");
    click(page, "screen-ok");
    assert_eq!(eval(page, "document.getElementById('screen-ok').checked"), false, "the person can untick it");
    assert_eq!(eval(page, "document.getElementById('next').disabled"), true, "Next waits for the tick");
    click(page, "screen-ok");
    assert_eq!(eval(page, "document.getElementById('next').disabled"), false);
    // "off" is the default (config.md): an install that has no display line yet has no grant either.
    let display = config(&th.home).get("display").cloned().unwrap_or_else(|| json!("off"));
    assert_eq!(display, "off", "no grant before Next");
}

/// Step 5: the tick is already there; Next stores the grant before the next step.
pub fn grant_the_screen(page: &mut Cdp, th: &TestHome, listed: &Value) {
    screen_step_before_the_tick(page, th, listed);
    type_scale(page, "the screen step");
    assert_eq!(eval(page, "document.getElementById('next').disabled"), false);
    // Deliver a late microphone acknowledgement in the same JS turn as Next, before the
    // display request can answer. Only the display acknowledgement may advance the step.
    let late_mic =
        json!({"wifedive": {"displays": listed["displays"], "display": "off"}, "save": "earlier-microphone-save", "wifediveError": null});
    assert_eq!(
        eval(
            page,
            &format!(
                "document.getElementById('next').click(); window.portosSetup({late_mic}); document.getElementById('view-screen').classList.contains('on')"
            ),
        ),
        true,
        "a late microphone reply does not confirm the screen grant"
    );
    on(page, "view-stats");
    assert_eq!(config(&th.home).get("display"), Some(&json!("primary")), "the grant is stored before the next step");
}

/// Install state: the wifedive plugin installed with its instance calling `fake`, and nothing
/// chosen yet (no display line); the fake sign-in is `auth.json` in the returned folder, for the
/// daemon's `CODEX_HOME`.
pub fn fresh_install(th: &TestHome, fake: &FakeSkydive) -> PathBuf {
    let codex_home = th.install_wifedive_with_codex_home(&workspace_bin("portos-skydive-worker"), &fake.endpoint());
    let file = th.home.instances_dir().join("wifedive.toml");
    let written = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, written.replace("display = \"primary\"\n", "")).unwrap();
    codex_home
}

/// `portos wifedive say <said>`, with the typed error line the droid reads
/// (`PORTOS_ERROR_FORMAT=json`).
pub fn say(home: &Path, said: &str) -> Output {
    let mut c = Command::new(workspace_bin("portos"));
    c.arg("--home").arg(home).env("PORTOS_LOG", "warn").env("PORTOS_ERROR_FORMAT", "json");
    c.args(["wifedive", "say", said]).stdin(Stdio::null()).output().unwrap()
}

/// The texts the fake server was sent, in order.
pub fn texts(fake: &FakeSkydive) -> Vec<String> {
    let typed = fake.received().into_iter().filter(|m| m["type"] == "input.text.append");
    typed.map(|m| m["text"].as_str().unwrap_or("?").to_owned()).collect()
}

/// `SKYDIVE_NOT_INTERACTIVE`: this computer is locked or not at the user's desktop. A skip, unless
/// `PORTOS_REQUIRE_INTERACTIVE=1` makes it a failure.
pub fn not_interactive(said: &Output) -> bool {
    if said.status.success() || !text(said).contains("calls need the user's desktop") {
        return false;
    }
    let required = std::env::var("PORTOS_REQUIRE_INTERACTIVE").is_ok_and(|v| v == "1");
    assert!(!required, "PORTOS_REQUIRE_INTERACTIVE=1, but the desktop is not interactive: {}", text(said));
    eprintln!("skipped a call: the desktop is not interactive here");
    true
}

/// `portos wifedive status --json`, once the worker answers.
pub fn status(home: &Path) -> Value {
    let mut status = Value::Null;
    wait_for("the wifedive worker did not answer get-status", || {
        let o = run(home, &["--json", "wifedive", "status"]);
        status = serde_json::from_slice(&o.stdout).unwrap_or_default();
        o.status.success()
    });
    status
}
