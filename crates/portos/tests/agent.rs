//! The droid end to end, with fakes: a daemon runs the mock light and the
//! agent plugin, whose brain is `portos-fake-codex` and whose microphone is
//! a WAV file. No window opens (`avatar = "none"`) and no network is used.
//!
//! - Wake: a 1 kHz tone in the WAV starts a session (`wake_engine = "tone"`).
//! - Told to do things: `start-session` with "turn off the kitchen" runs a
//!   Codex turn, the fake Codex calls `portos mcp` `control`, and the light
//!   goes off. Once through the local API, once as Claude would, through
//!   `portos mcp`.
//! - Sessions end, and unknown ones are `NOT_FOUND`.
//! - "Open Chrome" goes through computer use's `open` (the plugin with its
//!   fake backend), not a shell command.
//! - Another agent's session (Claude Code saying "your code just finished"
//!   through `portos mcp`) brings the window forward with the reply.
//! - `portos agent setup` and `doctor`.
//!
//! Needs `cargo build --workspace` first.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use portos_agent::wake::wav;
use portos_testkit::{TestHome, workspace_bin};
use serde_json::{Value, json};

#[path = "agent/usage.rs"]
mod usage;

const PORTOS: &str = env!("CARGO_BIN_EXE_portos");
const TARGET: &str = "agent/assistant";

fn portos(home: &Path) -> Command {
    let mut c = Command::new(PORTOS);
    c.arg("--home").arg(home).env("PORTOS_LOG", "warn");
    c
}

fn run(home: &Path, args: &[&str]) -> Output {
    portos(home).args(args).stdin(Stdio::null()).output().unwrap()
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn plugin_src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-agent/plugin")
}

/// A release directory for the agent plugin, as the packages lay it out.
fn agent_release(dir: &Path) -> PathBuf {
    let rel = dir.join("agent-release");
    std::fs::create_dir_all(rel.join("bin")).unwrap();
    for f in ["plugin.toml", "config.schema.json"] {
        std::fs::copy(plugin_src().join(f), rel.join(f)).unwrap();
    }
    let exe = format!("portos-agent-worker{}", std::env::consts::EXE_SUFFIX);
    std::fs::copy(workspace_bin("portos-agent-worker"), rel.join("bin").join(exe)).unwrap();
    rel
}

/// 16 kHz mono: `silence` seconds, then `tone` seconds of 1 kHz.
fn tone_wav(path: &Path, silence: f32, tone: f32) {
    let rate = 16_000u32;
    let mut samples = vec![0i16; (silence * 16_000.0) as usize];
    let n = (tone * 16_000.0) as usize;
    samples.extend((0..n).map(|i| ((i as f32 * 2.0 * std::f32::consts::PI * 1000.0 / 16_000.0).sin() * 12_000.0) as i16));
    wav::write(path, rate, &samples).unwrap();
}

/// A home with the mock light (`kitchen`, on) and the droid.
fn home_with_droid(extra_config: &str) -> TestHome {
    let th = TestHome::new();
    th.install_mock_light(&workspace_bin("portos-mock-light-worker"));
    th.add_mock_instance("lights", "");
    let rel = agent_release(th.path());
    let o = run(th.path(), &["plugin", "install", "--from", rel.to_str().unwrap()]);
    assert!(o.status.success(), "{}", text(&o));
    let toml_path = |p: &Path| toml::Value::String(p.display().to_string()).to_string();
    let body = format!(
        "schema_version = 1\n[instance]\nid = \"agent\"\nplugin = \"agent\"\nversion = \"0.1.0\"\n[config]\navatar = \"none\"\n\
         voice = \"off\"\ncodex_path = {}\nportos_path = {}\n{extra_config}",
        toml_path(&workspace_bin("portos-fake-codex")),
        toml_path(Path::new(PORTOS)),
    );
    std::fs::write(th.home.instances_dir().join("agent.toml"), body).unwrap();
    th
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for<T>(within: Duration, what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + within;
    loop {
        if let Some(v) = check() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn start_daemon(home: &Path) -> Daemon {
    let child = portos(home).arg("daemon").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let d = Daemon(child);
    wait_for(Duration::from_secs(30), "the daemon", || {
        let o = run(home, &["--no-ephemeral", "--json", "status"]);
        let v: Value = serde_json::from_slice(&o.stdout).ok()?;
        (v["starting"] == false && v["instances"]["ready"] == v["instances"]["configured"]).then_some(())
    });
    d
}

/// The droid's attributes, from the daemon.
fn droid(home: &Path) -> Value {
    let o = run(home, &["--no-ephemeral", "--json", "devices", "show", TARGET]);
    assert!(o.status.success(), "{}", text(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    v["attributes"].clone()
}

fn wait_state(home: &Path, state: &str) -> Value {
    wait_for(Duration::from_secs(20), &format!("state {state}"), || {
        let a = droid(home);
        (a["state"] == state).then_some(a)
    })
}

fn light(home: &Path) -> String {
    let o = run(home, &["--no-ephemeral", "devices", "show", "lights/kitchen"]);
    String::from_utf8_lossy(&o.stdout).trim().to_owned()
}

fn control(home: &Path, message: &str, body: &Value) -> Output {
    run(home, &["--no-ephemeral", "--json", "devices", "control", TARGET, "assistant-session", message, "--body", &body.to_string()])
}

#[test]
fn wake_tone_starts_listening() {
    let th = home_with_droid("wake_engine = \"tone\"\nwake_wav = \"wake.wav\"\n");
    // The WAV path is relative to nothing the worker knows: make it absolute.
    let wav_path = th.path().join("wake.wav");
    tone_wav(&wav_path, 1.0, 1.0);
    let f = th.home.instances_dir().join("agent.toml");
    let body =
        std::fs::read_to_string(&f).unwrap().replace("\"wake.wav\"", &toml::Value::String(wav_path.display().to_string()).to_string());
    std::fs::write(&f, body).unwrap();
    let _d = start_daemon(th.path());
    let a = wait_state(th.path(), "listening");
    assert_eq!(a["origin"], "wake");
    assert!(a["session-id"].as_str().is_some_and(|s| s.starts_with("s-")));
    // The page knows a wake word listens: idle, it says "Waiting".
    assert_eq!(PageEvents::open(&th).first["wake_word"], true);
}

#[test]
fn told_to_do_things_through_the_local_api_and_mcp() {
    let th = home_with_droid("wake_engine = \"off\"\n");
    let h = th.path();
    let _d = start_daemon(h);
    wait_state(h, "idle");
    assert_eq!(light(h), "power = on");

    // The local API (what `portos devices control` uses).
    let o = control(h, "start-session", &json!({"initialText": "Turn off the kitchen"}));
    assert!(o.status.success(), "{}", text(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let session = v["response"]["body"]["sessionId"].as_str().unwrap().to_owned();
    assert_eq!(v["response"]["body"]["state"], "thinking");
    wait_for(Duration::from_secs(20), "the light to go off", || (light(h) == "power = off").then_some(()));
    let a = wait_state(h, "speaking");
    assert_eq!(a["session-id"], session.as_str());
    assert_eq!(a["origin"], "port-os");

    // Ending: an unknown session is NOT_FOUND (exit 7); the real one idles.
    let o = control(h, "end-session", &json!({"sessionId": "s-999"}));
    assert_eq!(o.status.code(), Some(7), "{}", text(&o));
    let o = control(h, "end-session", &json!({"sessionId": session}));
    assert!(o.status.success(), "{}", text(&o));
    wait_state(h, "idle");

    // As Claude would: `portos mcp`, `control` on the droid's display name.
    let o = run(h, &["--no-ephemeral", "devices", "control", "lights/kitchen", "power", "turn-on"]);
    assert!(o.status.success(), "{}", text(&o));
    let r = mcp_control(h, "Droid", "assistant-session/start-session", &json!({"initialText": "turn off the kitchen"}));
    assert_eq!(r["isError"], false, "{r}");
    wait_for(Duration::from_secs(20), "the light to go off again", || (light(h) == "power = off").then_some(()));
    let turns = std::fs::read_to_string(th.home.instance_data_dir("agent").join("codex/turns.log")).unwrap();
    assert_eq!(turns.lines().collect::<Vec<_>>(), ["Turn off the kitchen", "turn off the kitchen"]);
}

/// One MCP `tools/call control` through `portos mcp`.
/// The avatar page's event stream (`/v1/events`), read as the window does.
struct PageEvents {
    lines: BufReader<std::net::TcpStream>,
    /// The first frame: the latest when it connected.
    first: Value,
}

impl PageEvents {
    /// Connects to the droid's page and waits for its first frame.
    fn open(home: &TestHome) -> PageEvents {
        let url = std::fs::read_to_string(home.home.instance_data_dir("agent").join("avatar-url")).unwrap();
        let rest = url.trim().strip_prefix("http://").unwrap();
        let (host, query) = rest.split_once('/').unwrap();
        let token = query.split_once("t=").unwrap().1;
        let mut stream = std::net::TcpStream::connect(host).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        write!(stream, "GET /v1/events?t={token} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
        let mut events = PageEvents { lines: BufReader::new(stream), first: Value::Null };
        events.first = events.next_where(|_| true);
        events
    }

    fn next_where(&mut self, pred: impl Fn(&Value) -> bool) -> Value {
        let mut line = String::new();
        loop {
            line.clear();
            assert!(self.lines.read_line(&mut line).unwrap() > 0, "the page's event stream ended");
            if let Some(v) = line.trim_end().strip_prefix("data: ").and_then(|d| serde_json::from_str::<Value>(d).ok())
                && pred(&v)
            {
                return v;
            }
        }
    }
}

/// Claude Code (for example from its Stop hook) tells the user its work is
/// done through the existing `start-session`: the droid comes forward and
/// says the reply, with no new message type.
#[test]
fn another_agent_starts_a_session_through_mcp_and_the_droid_comes_forward() {
    let th = home_with_droid("wake_engine = \"off\"\n");
    let h = th.path();
    let _d = start_daemon(h);
    wait_state(h, "idle");
    let mut page = PageEvents::open(&th);
    // No wake word: idle, the page says "Sleeping".
    assert_eq!(page.first["wake_word"], false);

    // `show-avatar` and `close-avatar` are for local clients only: an MCP
    // client is refused as docs/reference/errors.md#local_only says, before
    // anything reaches the droid.
    for message in ["assistant-session/show-avatar", "assistant-session/close-avatar"] {
        let r = mcp_control(h, "Droid", message, &json!({}));
        assert_eq!(r["isError"], true, "{r}");
        let e = &r["structuredContent"];
        assert_eq!(e["error"], "DENIED", "{r}");
        assert_eq!(e["code"], -32003, "{r}");
        assert_eq!(e["data"]["reason"], "LOCAL_ONLY", "{r}");
        assert!(e["message"].as_str().unwrap().contains("only to local clients"), "{r}");
    }

    let r = mcp_control(h, "Droid", "assistant-session/start-session", &json!({"initialText": "Tell me my code just finished"}));
    assert_eq!(r["isError"], false, "{r}");
    // The window comes forward for it, once: the refused `show-avatar`s
    // never reached the droid.
    let (shown, said) = (RefCell::new(Value::Null), RefCell::new(Value::Null));
    page.next_where(|v| {
        if v["show"].is_number() {
            *shown.borrow_mut() = v["show"].clone();
        }
        if v["say"].is_object() {
            *said.borrow_mut() = v.clone();
        }
        !shown.borrow().is_null() && !said.borrow().is_null()
    });
    assert_eq!(shown.take(), json!(1));
    let frame = said.take();
    // `voice = "off"`: no call; the window shows the answer, silently.
    assert_eq!(frame["say"], json!({"id": 1, "text": "You said: Tell me my code just finished"}));
    assert_eq!(frame["state"], "speaking");
}

/// The computer-use plugin with its fake backend, allowing `allowed_apps`,
/// and computer use offered to MCP clients (the droid's Codex is one).
fn install_computer_use(th: &TestHome, allowed_apps: &str) {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-computer-use/plugin");
    let dir = th.home.plugin_dir("computer-use", "0.1.0");
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    for f in ["plugin.toml", "config.schema.json"] {
        std::fs::copy(src.join(f), dir.join(f)).unwrap();
    }
    let exe = format!("portos-computer-use-worker{}", std::env::consts::EXE_SUFFIX);
    std::fs::copy(workspace_bin("portos-computer-use-worker"), dir.join("bin").join(exe)).unwrap();
    std::fs::write(
        th.home.instances_dir().join("computer.toml"),
        format!(
            "schema_version = 1\n[instance]\nid = \"computer\"\nplugin = \"computer-use\"\nversion = \"0.1.0\"\n[config]\n\
             backend = \"fake\"\nallowed_apps = {allowed_apps}\n"
        ),
    )
    .unwrap();
    let text = std::fs::read_to_string(th.home.config_file()).unwrap();
    assert!(text.contains("allow_computer_use = false"), "{text}");
    std::fs::write(th.home.config_file(), text.replace("allow_computer_use = false", "allow_computer_use = true")).unwrap();
}

/// "Open Chrome" (the owner's request that Codex once tried with a shell
/// command, which Codex refused, then with a dozen clicks): the droid's
/// instructions send it to computer use's `open`, which starts the
/// browser by name, and a page in it, and refuses an application the
/// owner has not allowed. The fake Codex records a shell command in
/// `exec.log` instead of the `open` call when its instructions do not
/// mention `computer-use/open`.
#[test]
fn opening_chrome_goes_through_computer_use_not_the_shell() {
    let th = home_with_droid("wake_engine = \"off\"\n");
    install_computer_use(&th, "[\"chrome.exe\"]");
    let h = th.path();
    let _d = start_daemon(h);
    wait_state(h, "idle");
    let codex = th.home.instance_data_dir("agent").join("codex");
    let opened = |n: usize| {
        wait_for(Duration::from_secs(30), &format!("open #{n}"), || {
            let text = std::fs::read_to_string(codex.join("opened.jsonl")).unwrap_or_default();
            let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
            (lines.len() >= n).then(|| lines[n - 1].clone())
        })
    };
    let ask = |words: &str| {
        let o = control(h, "start-session", &json!({"initialText": words}));
        assert!(o.status.success(), "{}", text(&o));
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        v["response"]["body"]["sessionId"].as_str().unwrap().to_owned()
    };
    let done = |session: String| {
        let o = control(h, "end-session", &json!({"sessionId": session}));
        assert!(o.status.success(), "{}", text(&o));
        wait_state(h, "idle");
    };

    let s = ask("Open Chrome");
    let r = opened(1);
    assert_eq!(r["success"], true, "{r}");
    assert_eq!(
        (&r["body"]["appId"], &r["body"]["name"], &r["body"]["status"]),
        (&json!("chrome.exe"), &json!("Google Chrome"), &json!("executed"))
    );
    done(s);

    let s = ask("open https://www.youtube.com/ in chrome");
    let r = opened(2);
    assert_eq!((&r["body"]["appId"], &r["body"]["url"]), (&json!("chrome.exe"), &json!("https://www.youtube.com/")), "{r}");
    done(s);

    // Installed, but not in `allowed_apps`: refused, and the droid can say why.
    let s = ask("open other-app");
    let r = opened(3);
    assert_eq!(r["success"], false, "{r}");
    assert!(r["error"].as_str().unwrap().contains("allowed_apps"), "{r}");
    done(s);

    assert!(!codex.join("exec.log").exists(), "no shell command was used to open anything");
}

fn mcp_control(home: &Path, target: &str, message: &str, body: &Value) -> Value {
    let mut child = portos(home).arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let out = BufReader::new(child.stdout.take().unwrap());
    for m in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "control", "arguments": {"target": target, "message": message, "body": body}}}),
    ] {
        writeln!(stdin, "{m}").unwrap();
    }
    stdin.flush().unwrap();
    let mut result = Value::Null;
    for line in out.lines().map_while(Result::ok) {
        let v: Value = serde_json::from_str(&line).unwrap();
        if v["id"] == 2 {
            result = v["result"].clone();
            break;
        }
    }
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    result
}

#[test]
fn agent_setup_and_doctor() {
    let th = TestHome::new();
    let h = th.path();
    // No Codex anywhere: the doctor says how to get one, and exits 69.
    let o = portos(h).args(["--json", "agent", "doctor"]).env("PATH", "").output().unwrap();
    assert_eq!(o.status.code(), Some(69), "{}", text(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["ready"], false);
    assert_eq!(v["advice"][0], portos_agent::doctor::INSTALL_CODEX);
    assert_eq!(v["bundled_codex"].as_str(), portos_agent::codex_bundle::pinned_version());

    // Setup installs the plugin, adds the instance, and the doctor passes.
    let rel = agent_release(h);
    let fake = workspace_bin("portos-fake-codex");
    let o = portos(h)
        .args(["--json", "agent", "setup", "--from", rel.to_str().unwrap(), "--codex", fake.to_str().unwrap()])
        .env("PATH", "")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let file = std::fs::read_to_string(th.home.instances_dir().join("agent.toml")).unwrap();
    assert!(file.contains("portos_path"), "{file}");
    let o = portos(h).args(["--json", "agent", "doctor"]).env("PATH", "").output().unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["ready"], true);
    assert_eq!(v["codex"]["version"], "0.0.0-portos");
    assert_eq!(v["codex"]["source"], "configured", "--codex sets codex_path");
    assert_eq!(v["instance"], true);
    assert!(v.get("realtime").is_none(), "{v}");
    // On `live` the stock Codex has what it needs: no code mode host check.
    assert!(v["codex"].get("code_mode_host").is_none(), "{v}");
    assert!(!v["advice"].to_string().contains(portos_agent::doctor::CODE_MODE_HOST), "{v}");

    // With `voice = "realtime"`, whether it works is unknown until a call
    // with this Codex; a call it refused makes it `refused`, with advice.
    let instance = th.home.instances_dir().join("agent.toml");
    let file = std::fs::read_to_string(&instance).unwrap();
    assert!(
        file.contains(
            "[config]
"
        ) && !file.contains("voice ="),
        "{file}"
    );
    std::fs::write(
        &instance,
        file.replace(
            "[config]
",
            "[config]
voice = \"realtime\"
",
        ),
    )
    .unwrap();
    let doctor = || {
        let o = portos(h).args(["--json", "agent", "doctor"]).env("PATH", "").output().unwrap();
        assert!(o.status.success(), "{}", text(&o));
        serde_json::from_slice::<Value>(&o.stdout).unwrap()
    };
    let v = doctor();
    assert_eq!(v["realtime"], json!({"state": "unknown"}));
    // The fake Codex has no code mode host beside it: reported, with
    // advice, and (like a refused call) not a failure.
    assert_eq!(v["codex"]["code_mode_host"], false, "{v}");
    assert_eq!(v["ready"], true, "{v}");
    let host = portos_agent::doctor::code_mode_host_file();
    assert!(v["advice"].to_string().contains(&format!("{host} is not beside this Codex")), "{v}");
    let data = th.home.instance_data_dir("agent");
    std::fs::create_dir_all(&data).unwrap();
    portos_agent::doctor::record_realtime(&data, &fake, Some("invalid request: AVAS realtime calls require realtime v1 or v3".into()));
    let v = doctor();
    assert_eq!(v["realtime"]["state"], "refused", "{v}");
    assert!(v["advice"].to_string().contains("refused `voice = \\\"realtime\\\"`: set `voice = \\\"live\\\"`"), "{v}");
    let o = portos(h).args(["agent", "doctor"]).env("PATH", "").output().unwrap();
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(stdout.contains("Realtime: refused by this Codex (invalid request: AVAS"), "{}", text(&o));
    assert!(stdout.contains(&format!("Code mode: missing ({host} is not beside Codex")), "{}", text(&o));
    portos_agent::doctor::record_realtime(&data, &fake, None);
    assert_eq!(doctor()["realtime"], json!({"state": "works"}));

    // A custom character: a bad file is refused, a VRM is copied and set.
    let bad = h.join("bad.vrm");
    std::fs::write(&bad, b"not a model").unwrap();
    let o = run(h, &["agent", "avatar", bad.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(3), "{}", text(&o));
    let good = h.join("droid.vrm");
    std::fs::write(&good, portos_agent::vrm::sample("VRMC_vrm")).unwrap();
    let o = run(h, &["agent", "avatar", good.to_str().unwrap()]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(th.home.instance_data_dir("agent").join("avatar.vrm").is_file());
    let file = std::fs::read_to_string(th.home.instances_dir().join("agent.toml")).unwrap();
    assert!(file.contains("avatar.vrm"), "{file}");

    avatar_packs(&th, &good);

    // Port OS 0.5.0's window left its WebView2 data folder in the installed
    // release, beside itself; setup takes it out again.
    let installed = std::fs::read_dir(th.home.plugins_dir().join("agent"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.join("plugin.toml").is_file());
    let bin = installed.unwrap().join("bin");
    let stray = bin.join("portos-avatar.exe.WebView2").join("EBWebView");
    std::fs::create_dir_all(&stray).unwrap();
    std::fs::write(stray.join("Local State"), "{}").unwrap();
    let o = portos(h)
        .args(["--json", "agent", "setup", "--from", rel.to_str().unwrap(), "--codex", fake.to_str().unwrap()])
        .env("PATH", "")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let left: Vec<String> = std::fs::read_dir(&bin).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(left, [format!("portos-agent-worker{}", std::env::consts::EXE_SUFFIX)], "{left:?}");
}

/// `portos agent avatar` with a character pack (its folder or its
/// character.json): checked against its manifest; a "script" pack (code for
/// the droid's window) only with --trust. It replaces the VRM (`good`), and
/// a VRM replaces it.
fn avatar_packs(th: &TestHome, good: &Path) {
    let h = th.path();
    let config = || -> toml::Value {
        let file = std::fs::read_to_string(th.home.instances_dir().join("agent.toml")).unwrap();
        toml::from_str::<toml::Value>(&file).unwrap()["config"].clone()
    };
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-agent/tests/fixtures/character");
    let o = run(h, &["--json", "agent", "avatar", fixture.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(8), "{}", text(&o));
    assert!(text(&o).contains("--trust"), "{}", text(&o));
    assert!(config().get("character").is_none(), "nothing was changed");
    let pack = h.join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    for f in ["character.json", "character.js", "look.json"] {
        std::fs::copy(fixture.join(f), pack.join(f)).unwrap();
    }
    // The same size, another colour.
    std::fs::write(pack.join("look.json"), b"{\"colour\": \"#ff0000\"}\n").unwrap();
    let o = run(h, &["--json", "agent", "avatar", "--trust", pack.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(3), "an asset that is not the manifest's: {}", text(&o));
    assert!(text(&o).contains("SHA-256"), "{}", text(&o));
    std::fs::remove_file(pack.join("character.json")).unwrap();
    let o = run(h, &["--json", "agent", "avatar", "--trust", pack.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(3), "no manifest: {}", text(&o));
    assert!(text(&o).contains("cannot read"), "{}", text(&o));
    let mut newer: Value = serde_json::from_slice(&std::fs::read(fixture.join("character.json")).unwrap()).unwrap();
    newer["kind"] = json!("live2d");
    std::fs::write(pack.join("character.json"), newer.to_string()).unwrap();
    let o = run(h, &["--json", "agent", "avatar", "--trust", pack.join("character.json").to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(1), "a reserved kind: {}", text(&o));
    assert!(text(&o).contains("reserved"), "{}", text(&o));

    let o = run(h, &["--json", "agent", "avatar", "--trust", fixture.join("character.json").to_str().unwrap()]);
    assert!(o.status.success(), "{}", text(&o));
    let installed = th.home.instance_data_dir("agent").join("character");
    assert_eq!(config()["character"].as_str(), Some(installed.display().to_string().as_str()));
    assert!(config().get("vrm").is_none(), "the pack replaces the VRM");
    assert_eq!(portos_agent::character::check(&installed).unwrap().manifest.name, "Fake");
    let o = run(h, &["agent", "avatar", good.to_str().unwrap()]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(config().get("character").is_none() && config().get("vrm").is_some(), "the VRM replaces the pack");
}

#[test]
fn changing_voice_waits_until_the_current_session_has_ended() {
    let th = home_with_droid("wake_engine = \"off\"\n");
    let home = th.path();
    let _daemon = start_daemon(home);
    wait_state(home, "idle");
    let started = control(home, "start-session", &json!({}));
    assert!(started.status.success(), "{}", text(&started));
    let session = wait_state(home, "listening")["session-id"].clone();
    let switch = || portos(home).env("PORTOS_ERROR_FORMAT", "json").args(["agent", "settings", "set", "voice=live"]).output().unwrap();
    let refused = switch();
    assert_eq!(refused.status.code(), Some(7), "{}", text(&refused));
    assert!(text(&refused).contains("VOICE_CALL_ACTIVE"));
    let edited = portos(home).env("PORTOS_ERROR_FORMAT", "json").args(["agent", "settings", "set", "grok_voice=eve"]).output().unwrap();
    assert_eq!(edited.status.code(), Some(7), "{}", text(&edited));
    assert!(text(&edited).contains("VOICE_CALL_ACTIVE"));
    assert_eq!(droid(home)["session-id"], session);
    let end = control(home, "end-session", &json!({"sessionId":session}));
    assert!(end.status.success(), "{}", text(&end));
    wait_state(home, "idle");
    let switched = switch();
    assert!(switched.status.success(), "{}", text(&switched));
}

fn invalid_delegate_keeps_old_settings(th: &TestHome) {
    for pairs in [
        ["voice=live", "delegate_provider=grok"],
        ["voice=off", "delegate_provider=grok"],
        ["voice=live", "delegate_provider=off"],
        ["voice=realtime", "delegate_provider=grok"],
        ["voice=wifedive", "delegate_provider=grok"],
        ["voice=grok", "grok_agent_model=https://example.invalid"],
    ] {
        let rejected = run(th.path(), &["agent", "settings", "set", pairs[0], pairs[1], "grok_camera=true"]);
        assert!(!rejected.status.success(), "{pairs:?}");
        let unchanged: Value = serde_json::from_slice(&run(th.path(), &["--json", "agent", "settings"]).stdout).unwrap();
        assert_eq!(unchanged["voice"], "off");
        assert_eq!(unchanged["settings"]["delegate_provider"], Value::Null);
        assert_eq!(unchanged["settings"]["grok_camera"], Value::Null);
    }
}

#[test]
fn changing_the_active_grok_model_checks_the_credential_before_saving() {
    let th = home_with_droid("wake_engine = \"off\"\n");
    let changed = run(th.path(), &["instances", "update", "agent", "--set", r#"{"voice":"grok"}"#]);
    assert!(changed.status.success(), "{}", text(&changed));
    let change_model = portos(th.path())
        .env("PORTOS_ERROR_FORMAT", "json")
        .args(["agent", "settings", "set", "grok_agent_model=grok-4.7-test"])
        .output()
        .unwrap();
    assert!(text(&change_model).contains("GROK_KEY_REQUIRED"), "{}", text(&change_model));
    let settings = run(th.path(), &["--json", "agent", "settings"]);
    assert!(settings.status.success(), "{}", text(&settings));
    let after: Value = serde_json::from_slice(&settings.stdout).unwrap();
    assert_eq!(after["settings"]["grok_agent_model"], Value::Null);
}

#[test]
fn grok_settings_are_independent_and_never_show_the_key() {
    let th = home_with_droid("wake_engine = \"off\"\nvoice_name = \"juniper\"\n");
    let settings = || {
        let o = run(th.path(), &["--json", "agent", "settings"]);
        assert!(o.status.success(), "{}", text(&o));
        assert!(!text(&o).contains("test-secret-value"));
        serde_json::from_slice::<Value>(&o.stdout).unwrap()
    };
    let before = settings();
    assert_eq!(before["grokKeySet"], false);
    assert_eq!(before["grokAccountSet"], false);
    assert_eq!(before["defaults"]["grok_auth"], "api_key");
    assert_eq!(before["defaults"]["delegate_provider"], "auto");
    assert_eq!(before["defaults"]["grok_agent_model"], "grok-4.7");
    assert_eq!(before["defaults"]["grok_local_tools"], true);
    assert_eq!(before["defaults"]["grok_camera"], false);
    assert_eq!(before["defaults"]["grok_voice"], "eve");
    assert_eq!(before["defaults"]["grok_model"], "grok-voice-latest");
    assert_eq!(before["limits"]["grok_instructions"], 4000);
    assert_eq!(before["grokEfforts"], json!(["none", "high"]));
    assert!(before["grokModels"].as_array().unwrap().contains(&json!("grok-voice-3.0")));
    assert!(before["voices"]["grok"].as_array().unwrap().contains(&json!("ara")));
    let invalid = run(th.path(), &["agent", "settings", "set", "voice=grok", "grok_voice=juniper"]);
    assert_eq!(invalid.status.code(), Some(2), "{}", text(&invalid));
    assert_eq!(settings()["voice"], "off", "a rejected change is atomic");

    for first in ["voice=off", " voice ="] {
        let duplicate = run(th.path(), &["agent", "settings", "set", first, "voice=grok"]);
        assert_eq!(duplicate.status.code(), Some(2), "{}", text(&duplicate));
        assert_eq!(settings()["voice"], "off");
    }
    let missing = portos(th.path())
        .env("PORTOS_ERROR_FORMAT", "json")
        .args(["agent", "settings", "set", "voice=grok", "grok_voice=ara"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1), "{}", text(&missing));
    assert!(text(&missing).contains("GROK_KEY_REQUIRED"));
    assert_eq!(settings()["voice"], "off");
    assert_eq!(settings()["settings"]["grok_voice"], Value::Null);

    invalid_delegate_keeps_old_settings(&th);

    // Simulate a previously verified profile. Tests never send a key over the network.
    let changed = run(th.path(), &["instances", "update", "agent", "--set", r#"{"voice":"grok"}"#]);
    assert!(changed.status.success(), "{}", text(&changed));
    let mut secret =
        portos(th.path()).args(["secrets", "set", "agent", "xai-api-key"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    secret.stdin.take().unwrap().write_all(b"test-secret-value\n").unwrap();
    let stored = secret.wait_with_output().unwrap();
    assert!(stored.status.success() && !text(&stored).contains("test-secret-value"));
    let o = run(
        th.path(),
        &[
            "agent",
            "settings",
            "set",
            "voice=grok",
            "grok_voice=ara",
            "grok_model=grok-voice-3.0",
            "grok_reasoning_effort=none",
            "grok_instructions=Use short sentences.",
        ],
    );
    assert!(o.status.success(), "{}", text(&o));
    // Neither path may silently use the other one's credential.
    let no_account =
        portos(th.path()).env("PORTOS_ERROR_FORMAT", "json").args(["agent", "settings", "set", "grok_auth=account"]).output().unwrap();
    assert!(text(&no_account).contains("GROK_SIGNIN_EXPIRED"), "{}", text(&no_account));
    let grok = settings();
    assert_eq!(grok["settings"]["grok_auth"], Value::Null);
    assert_eq!(grok["voice"], "grok");
    assert_eq!(grok["grokKeySet"], true);
    assert_eq!(grok["settings"]["voice_name"], "juniper");
    assert_eq!(grok["settings"]["grok_model"], "grok-voice-3.0");
    assert_eq!(grok["settings"]["grok_reasoning_effort"], "none");
    assert_eq!(grok["settings"]["grok_instructions"], "Use short sentences.");
    let no_agent_account = portos(th.path())
        .env("PORTOS_ERROR_FORMAT", "json")
        .args(["agent", "settings", "set", "delegate_provider=chatgpt", "grok_local_tools=false"])
        .output()
        .unwrap();
    assert!(text(&no_agent_account).contains("CODEX_SIGN_IN_REQUIRED"), "{}", text(&no_agent_account));
    assert_eq!(settings()["settings"]["grok_local_tools"], Value::Null);
    let no_sign_in =
        portos(th.path()).env("PORTOS_ERROR_FORMAT", "json").args(["agent", "settings", "set", "voice=live"]).output().unwrap();
    assert!(text(&no_sign_in).contains("CODEX_SIGN_IN_REQUIRED"), "{}", text(&no_sign_in));
    assert_eq!(settings()["voice"], "grok");
    let codex = th.home.instance_data_dir("agent").join("codex");
    std::fs::create_dir_all(&codex).unwrap();
    std::fs::write(codex.join("auth.json"), "{}").unwrap();
    std::fs::write(codex.join("fake-signed-out"), "").unwrap();
    let refused = run(th.path(), &["agent", "settings", "set", "voice=live"]);
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused));
    assert_eq!(settings()["voice"], "grok");
    std::fs::remove_file(codex.join("fake-signed-out")).unwrap();
    let o = run(th.path(), &["agent", "settings", "set", "voice=live", "grok_reasoning_effort="]);
    assert!(o.status.success(), "{}", text(&o));
    let live = settings();
    assert_eq!(live["voice"], "live");
    assert_eq!(live["settings"]["voice_name"], "juniper");
    assert_eq!(live["settings"]["grok_voice"], "ara");
    assert_eq!(live["settings"]["grok_reasoning_effort"], Value::Null);
}

/// `portos agent settings`: checked before anything is written, saved in
/// the droid's instance, and given to its Codex (`AGENTS.md` and
/// `config.toml` in its `CODEX_HOME`) when the droid starts, and again,
/// with the droid restarted, when they change while it runs.
#[test]
fn settings_from_the_cli_reach_the_droids_codex() {
    let th = home_with_droid("wake_engine = \"off\"\n");
    let o = run(th.path(), &["agent", "settings", "set", "codex_reasoning_effort=extreme"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("codex_reasoning_effort \"extreme\" is not one of minimal, low"), "{}", text(&o));
    let o = run(th.path(), &["agent", "settings", "set", &format!("live_instructions={}", "a".repeat(4001))]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let o = run(th.path(), &["agent", "settings", "set", "nope=1"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));

    let o = run(
        th.path(),
        &[
            "agent",
            "settings",
            "set",
            "codex_instructions=Always answer like a pirate: say ahoy.",
            "codex_reasoning_effort=high",
            "camera=on",
        ],
    );
    assert!(o.status.success(), "{}", text(&o));
    let o = run(th.path(), &["--json", "agent", "settings"]);
    assert!(o.status.success(), "{}", text(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["settings"]["codex_instructions"], "Always answer like a pirate: say ahoy.");
    assert_eq!(v["settings"]["codex_reasoning_effort"], "high");
    assert_eq!(v["settings"]["camera"], true);
    assert_eq!(v["settings"]["live_instructions"], Value::Null);
    assert_eq!(v["defaults"]["session_idle_seconds"], 30);
    assert_eq!(v["limits"]["live_instructions"], 4000);
    assert!(v["codexBase"].as_str().unwrap().starts_with("# You are Droid"), "{v}");
    assert!(!v["codexBase"].as_str().unwrap().contains("pirate"), "the base is without the person's own");
    // No droid running has asked Codex for its voices: the built-in ones.
    assert_eq!(v["voicesFrom"], "fallback");
    assert_eq!(v["voices"]["live"], json!(portos_agent::editable::FALLBACK_LIVE_VOICES));
    assert_eq!(v["voices"]["realtime"], json!(portos_agent::editable::FALLBACK_REALTIME_VOICES));

    let codex = th.home.instance_data_dir("agent").join("codex");
    std::fs::create_dir_all(&codex).unwrap();
    let listed = json!({"v2": ["marin", "cedar"], "v3": ["juniper", "himari", "miko", "hanul", "haetsal"]});
    std::fs::write(codex.join("fake-voices"), listed.to_string()).unwrap();
    let read = |file: &str| std::fs::read_to_string(codex.join(file)).unwrap_or_default();
    let _d = start_daemon(th.path());
    // The droid asks its Codex for the voices as it starts; the settings
    // offer every one it lists, the Japanese and Korean ones too.
    let kept = th.home.instance_data_dir("agent").join(portos_agent::voices::FILE);
    wait_for(Duration::from_secs(30), "the voices Codex lists", || kept.is_file().then_some(()));
    let settings = || {
        let o = run(th.path(), &["--json", "agent", "settings"]);
        assert!(o.status.success(), "{}", text(&o));
        serde_json::from_slice::<Value>(&o.stdout).unwrap()
    };
    let v = settings();
    assert_eq!(v["voicesFrom"], "codex");
    assert_eq!(v["voices"]["live"], json!(["juniper", "himari", "miko", "hanul", "haetsal"]));
    assert_eq!(v["voices"]["realtime"], json!(["marin", "cedar"]));
    assert!(v["voices"]["grok"].as_array().unwrap().contains(&json!("ara")));
    // A list gone stale is asked for again as the settings open.
    std::fs::write(codex.join("fake-voices"), json!({"v2": ["marin"], "v3": ["himari", "leher"]}).to_string()).unwrap();
    let mut stale: Value = serde_json::from_str(&std::fs::read_to_string(&kept).unwrap()).unwrap();
    stale["fetchedAt"] = json!(0);
    std::fs::write(&kept, stale.to_string()).unwrap();
    assert_eq!(settings()["voices"]["live"], json!(["himari", "leher"]), "asked again");
    let agents = wait_for(Duration::from_secs(30), "AGENTS.md", || Some(read("AGENTS.md")).filter(|t| t.contains("pirate")));
    let (base, theirs) = agents.split_once("## Your person's own instructions").expect("the heading");
    assert!(base.starts_with("# You are Droid"));
    assert!(theirs.trim_end().ends_with("Always answer like a pirate: say ahoy."), "{agents}");
    assert!(read("config.toml").contains("model_reasoning_effort = \"high\""), "{}", read("config.toml"));

    // Changed while the droid runs: it restarts with them.
    let o = run(th.path(), &["agent", "settings", "set", "codex_instructions=", "codex_reasoning_effort=low"]);
    assert!(o.status.success(), "{}", text(&o));
    wait_for(Duration::from_secs(30), "the new config.toml", || {
        read("config.toml").contains("model_reasoning_effort = \"low\"").then_some(())
    });
    assert!(!read("AGENTS.md").contains("pirate"), "an emptied setting goes back to none");
}

#[test]
fn skydive_switch_checks_installed_route_and_the_correct_codex_home() {
    let th = home_with_droid("wake_engine = \"off\"\n");
    let own = th.path().join("own-codex");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join("auth.json"), "{}").unwrap();
    let switch = |voice: &str| {
        portos(th.path())
            .env("PORTOS_ERROR_FORMAT", "json")
            .env("CODEX_HOME", &own)
            .args(["agent", "settings", "set", voice])
            .output()
            .unwrap()
    };
    let missing = switch("voice=wifedive");
    assert!(text(&missing).contains("WIFEDIVE_NOT_AVAILABLE"), "{}", text(&missing));
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-skydive/plugin");
    let bundle = th.home.plugin_dir("wifedive", "0.1.0");
    std::fs::create_dir_all(bundle.join("bin")).unwrap();
    for file in ["plugin.toml", "config.schema.json"] {
        std::fs::copy(src.join(file), bundle.join(file)).unwrap();
    }
    let worker = workspace_bin("portos-skydive-worker");
    std::fs::copy(&worker, bundle.join("bin").join(worker.file_name().unwrap())).unwrap();
    std::fs::write(
        th.home.instances_dir().join("wifedive.toml"),
        "schema_version = 1\n[instance]\nid = \"wifedive\"\nplugin = \"wifedive\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let selected = switch("voice=wifedive");
    assert!(selected.status.success(), "{}", text(&selected));
    let refused = switch("voice=live");
    assert!(text(&refused).contains("CODEX_SIGN_IN_REQUIRED"), "{}", text(&refused));
    assert!(std::fs::read_to_string(th.home.instances_dir().join("agent.toml")).unwrap().contains("voice = \"wifedive\""));
    let private = th.home.instance_data_dir("agent").join("codex");
    std::fs::create_dir_all(&private).unwrap();
    std::fs::write(private.join("auth.json"), "{}").unwrap();
    let live = switch("voice=live");
    assert!(live.status.success(), "{}", text(&live));
    std::fs::write(own.join("fake-signed-out"), "").unwrap();
    let refused = switch("voice=wifedive");
    assert!(text(&refused).contains("CODEX_SIGN_IN_REQUIRED"), "{}", text(&refused));
}
