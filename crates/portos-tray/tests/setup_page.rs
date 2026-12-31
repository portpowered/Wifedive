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

#[path = "setup_page/boot.rs"]
mod boot;
#[path = "setup_page/carousel.rs"]
mod carousel;
#[path = "setup_page/characters.rs"]
mod characters;
mod common;
#[path = "setup_page/poster.rs"]
mod poster;
#[path = "setup_page/sign_in.rs"]
mod sign_in;
#[path = "setup_page/steps.rs"]
mod steps;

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
    /// The sign-in pages the tray would have opened in the browser
    /// (`cloud::link`'s, from the daemon): recorded, not opened.
    opened: Mutex<Vec<String>>,
}

impl Tray {
    fn command(&self, body: &str) -> Value {
        let Some(command) = PageCommand::parse(body) else { return json!({}) };
        self.commands.lock().unwrap().push(command.clone());
        match command {
            PageCommand::Refresh => {
                let mut state = self.state.clone().unwrap_or_else(|| {
                    let mut state = page::state(&self.cli, &self.home, &self.agents);
                    state["boot"] = self.boot["boot"].clone();
                    state
                });
                state["wifedive"] = Value::Null;
                state
            }
            PageCommand::Choose(id) => page::choose(&self.cli, &self.home, &self.agents, &id, POLL),
            PageCommand::Cloud => cloud::status(&self.cli).state,
            PageCommand::ActivateGrok(key, selection) => common::grok_key(&self.cli, &self.home, &key, selection),
            PageCommand::CloudLink => {
                let step = cloud::link(&self.cli);
                self.opened.lock().unwrap().extend(step.sign_in_page);
                step.state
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

impl common::Respond for Tray {
    fn respond(&self, stream: TcpStream) {
        Tray::respond(self, stream);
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

/// The buttons `id` shows, by name.
fn buttons(page: &mut Cdp, id: &str) -> Value {
    text(
        page,
        &format!("[...document.querySelectorAll('#{id} button')].filter((b) => b.getClientRects().length).map((b) => b.textContent)"),
    )
}
