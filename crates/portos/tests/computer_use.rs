//! Phase A loop, locally (architecture plan §11a "Local MCP server
//! contract"): the real `portos mcp` and the real computer-use worker with
//! its fake backend. observe → act → observe, with MCP image blocks, and
//! desktop control refused to MCP until the local opt-in.
//!
//! Needs `cargo build --workspace` first.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use portos_testkit::{TestHome, workspace_bin};
use serde_json::{Value, json};

fn install_computer_use(th: &TestHome, extra_portos_toml: &str) {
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
        "schema_version = 1\n[instance]\nid = \"computer\"\nplugin = \"computer-use\"\nversion = \"0.1.0\"\n[config]\nbackend = \"fake\"\nallowed_apps = [\"fixture-app\"]\n",
    )
    .unwrap();
    if !extra_portos_toml.is_empty() {
        let text = std::fs::read_to_string(th.home.config_file()).unwrap();
        std::fs::write(th.home.config_file(), text.replace("allow_computer_use = false", extra_portos_toml)).unwrap();
    }
}

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
    next: i64,
}

impl Mcp {
    fn start(home: &Path) -> Self {
        let mut m = Self::spawn(home, "mcp");
        m.call("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}));
        m
    }

    /// `portos app-server` on stdio: the local API instead of MCP.
    fn app_server(home: &Path) -> Self {
        let mut m = Self::spawn(home, "app-server");
        m.call("initialize", json!({"clientInfo": {"name": "t"}}));
        m
    }

    fn spawn(home: &Path, command: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_portos"))
            .arg("--home")
            .arg(home)
            .arg(command)
            .env("PORTOS_LOG", "warn")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let out = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for l in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(l).is_err() {
                    break;
                }
            }
        });
        Self { child, stdin, lines, next: 0 }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let v = self.call_raw(method, params);
        v["result"].clone()
    }

    /// The whole response, error included.
    fn call_raw(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        writeln!(self.stdin, "{}", json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params})).unwrap();
        self.stdin.flush().unwrap();
        loop {
            let v: Value = serde_json::from_str(&self.lines.recv_timeout(Duration::from_secs(20)).unwrap()).unwrap();
            if v["id"] == self.next {
                return v;
            }
        }
    }

    fn control(&mut self, message: &str, body: Value) -> Value {
        self.call("tools/call", json!({"name": "control", "arguments": {"target": "computer/computer", "message": message, "body": body}}))
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn mcp_is_refused_desktop_control_without_local_opt_in() {
    let th = TestHome::new();
    install_computer_use(&th, "");
    let mut m = Mcp::start(th.home.root());
    let r = m.control("computer-use/start-session", json!({}));
    assert_eq!(r["isError"], true);
    assert_eq!(r["structuredContent"]["error"], "DENIED");
    assert!(r["content"][0]["text"].as_str().unwrap().contains("allow_computer_use"));
}

#[test]
fn mcp_observe_act_observe_with_image_blocks() {
    let th = TestHome::new();
    install_computer_use(&th, "allow_computer_use = true");
    let mut m = Mcp::start(th.home.root());

    // C13: the existing discovery tool finds the computer by its new
    // interface, and the route advertises only the operations it supports.
    let q = m.call("tools/call", json!({"name": "endpoint_query", "arguments": {"interface": "computer-use"}}));
    let routes = q["structuredContent"]["routes"].as_array().unwrap();
    assert_eq!(routes.len(), 1, "{q}");
    assert_eq!((&routes[0]["instanceId"], &routes[0]["nativeId"]), (&json!("computer"), &json!("computer")));
    let ops: Vec<&str> = routes[0]["attributes"]["supported-operations"].as_array().unwrap().iter().map(|o| o.as_str().unwrap()).collect();
    assert!(ops.contains(&"observe") && ops.contains(&"perform-actions") && !ops.contains(&"click"), "{ops:?}");

    let s = m.control("computer-use/start-session", json!({}));
    assert_eq!(s["isError"], false, "{s}");
    let sid = s["structuredContent"]["response"]["body"]["sessionId"].as_str().unwrap().to_owned();

    let o1 = m.control("computer-use/observe", json!({"sessionId": sid, "windowId": "win-1", "responseFormat": "BASE64"}));
    let blocks = o1["content"].as_array().unwrap();
    let image = blocks.iter().find(|b| b["type"] == "image").expect("image content block");
    assert_eq!(image["mimeType"], "image/png");
    let body = &o1["structuredContent"]["response"]["body"]["observation"];
    assert!(body["image"].get("data").is_none(), "bytes only in the image block");
    let obs = body["observationId"].as_str().unwrap().to_owned();

    let click = json!([{"type": "CLICK", "position": {"x": 20, "y": 20}}]);
    let c = m.control("computer-use/perform-actions", json!({"sessionId": sid, "observationId": obs, "actions": click}));
    assert_eq!(c["structuredContent"]["response"]["body"]["outcome"], "COMPLETED", "{c}");

    let o2 = m.control("computer-use/observe", json!({"sessionId": sid}));
    let image2 = o2["content"].as_array().unwrap().iter().find(|b| b["type"] == "image").unwrap().clone();
    assert_ne!(image["data"], image2["data"], "the click is visible in the next observation");

    let attrs = m.call("tools/call", json!({"name": "endpoint_show", "arguments": {"target": "This computer"}}));
    assert_eq!(attrs["structuredContent"]["attributes"]["session-state"], "active");
    let r = m.control("computer-use/end-session", json!({"sessionId": sid}));
    assert_eq!(r["isError"], false);
}

/// Runs `portos` for `home` and returns (exit code, stdout as JSON or text, stderr).
fn portos(home: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_portos"))
        .arg("--home")
        .arg(home)
        .args(args)
        .env_remove("PORTOS_HOME")
        .env("PORTOS_LOG", "warn")
        .output()
        .unwrap();
    let (out, err) = (String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned());
    eprintln!("$ portos {}\n[{:?}]\n{out}{err}", args.join(" "), o.status.code());
    (o.status.code(), out, err)
}

/// Kills the daemon if the test fails before `portos stop`.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// M11: the foreground `portos daemon` hosts computer use with the
/// worker's in-process backend (no helper broker), with the same consent,
/// stale-observation and stop behaviour. Also C01's local half: the
/// computer is one route that declares its interfaces and operations.
#[test]
fn m11_the_foreground_daemon_hosts_computer_use() {
    let th = TestHome::new();
    install_computer_use(&th, "");
    std::fs::write(
        th.home.instances_dir().join("locked.toml"),
        "schema_version = 1
[instance]
id = \"locked\"
plugin = \"computer-use\"
version = \"0.1.0\"
[config]
backend = \"fake\"
allowed_apps = []
",
    )
    .unwrap();
    let h = th.home.root();
    let mut daemon = Daemon(
        Command::new(env!("CARGO_BIN_EXE_portos"))
            .arg("--home")
            .arg(h)
            .arg("daemon")
            .env_remove("PORTOS_HOME")
            .env("PORTOS_LOG", "warn")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let (code, out, _) = portos(h, &["--no-ephemeral", "--json", "status"]);
        if code == Some(0) {
            let v: Value = serde_json::from_str(&out).unwrap();
            if v["instances"]["ready"] == 2 {
                break;
            }
        }
        assert!(Instant::now() < deadline, "daemon did not become ready");
        std::thread::sleep(Duration::from_millis(100));
    }

    // C01, locally: one route per computer, with both interfaces and the
    // operations it supports.
    let (_, out, _) = portos(h, &["--no-ephemeral", "--json", "devices", "list"]);
    let routes: Value = serde_json::from_str(&out).unwrap();
    let route = routes["routes"].as_array().unwrap().iter().find(|r| r["instanceId"] == "computer").unwrap().clone();
    let interfaces: Vec<&str> = route["interfaces"].as_array().unwrap().iter().map(|i| i["name"].as_str().unwrap()).collect();
    assert!(
        interfaces.iter().any(|i| i.ends_with("/computer-use")) && interfaces.iter().any(|i| i.ends_with("/snapshot")),
        "{interfaces:?}"
    );
    assert_eq!(route["attributes"]["backend"], "fake");
    assert!(route["attributes"]["supported-operations"].as_array().unwrap().iter().any(|o| o == "observe"));

    let control = |instance: &str, message: &str, body: &Value| {
        let body = body.to_string();
        let target = format!("{instance}/computer");
        portos(h, &["--no-ephemeral", "--json", "devices", "control", &target, "computer-use", message, "--body", &body])
    };
    let ok = |r: (Option<i32>, String, String)| -> Value {
        assert_eq!(r.0, Some(0), "{}", r.2);
        serde_json::from_str::<Value>(&r.1).unwrap()["response"]["body"].clone()
    };

    // Consent: an instance with no allowed apps refuses every session.
    let (code, _, err) = control("locked", "start-session", &json!({}));
    assert_eq!(code, Some(8));
    assert!(err.contains("allowed_apps"), "{err}");

    let sid = ok(control("computer", "start-session", &json!({})))["sessionId"].as_str().unwrap().to_owned();
    let (code, _, err) = control("computer", "observe", &json!({"sessionId": sid, "windowId": "win-2"}));
    assert_eq!(code, Some(8), "{err}");
    let o = ok(control("computer", "observe", &json!({"sessionId": sid, "windowId": "win-1"})))["observation"].clone();

    // Stale: an unknown observation is refused, nothing is applied.
    let list = |observation: &Value, actions: Value| json!({"sessionId": sid, "observationId": observation, "actions": actions});
    let click = json!([{"type": "CLICK", "position": {"x": 20, "y": 20}}]);
    let (code, _, err) = control("computer", "perform-actions", &list(&json!("obs-x"), click.clone()));
    assert_eq!(code, Some(7));
    assert!(err.contains("observe again"), "{err}");
    let r = ok(control("computer", "perform-actions", &list(&o["observationId"], click)));
    assert_eq!(r["outcome"], "COMPLETED");

    // A stop from another client reaches a list that is running.
    let long = list(&o["observationId"], json!([{"type": "KEY_DOWN", "key": "Shift"}, {"type": "WAIT", "durationMs": 10_000}]));
    std::thread::scope(|scope| {
        let running = scope.spawn(|| ok(control("computer", "perform-actions", &long)));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !running.is_finished() {
            // Until one lands while the list runs: an earlier one stops nothing.
            assert!(Instant::now() < deadline, "the list was never stopped");
            ok(control("computer", "stop-actions", &json!({"sessionId": sid})));
        }
        let r = running.join().unwrap();
        assert_eq!((&r["outcome"], &r["stopReason"], &r["heldKeys"]), (&json!("STOPPED"), &json!("STOP_REQUESTED"), &json!([])), "{r}");
    });

    // Stop: an ended session is gone, and the daemon stops cleanly.
    ok(control("computer", "end-session", &json!({"sessionId": sid})));
    let (code, _, _) = control("computer", "observe", &json!({"sessionId": sid}));
    assert_eq!(code, Some(7));
    assert_eq!(portos(h, &["stop"]).0, Some(0));
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(s) = daemon.0.try_wait().unwrap() {
            break s;
        }
        assert!(Instant::now() < deadline, "daemon did not stop");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0));
}

/// The media contract (architecture plan §10): a `URL` snapshot from the
/// real worker process is written to the host's media store through
/// `media/create` and `media/commit`, comes back as a `portos-media:` URL,
/// and a local client reads it with `media/get`. Removing the instance
/// removes its media.
#[test]
fn url_snapshots_are_stored_by_the_host_and_read_with_media_get() {
    let th = TestHome::new();
    install_computer_use(&th, "");
    let file = th.home.instances_dir().join("computer.toml");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(
        &file,
        format!(
            "{text}allow_display_capture = true
"
        ),
    )
    .unwrap();
    let mut s = Mcp::app_server(th.home.root());

    let snapshot = |s: &mut Mcp, format: &str| {
        let params = json!({"target": "computer/computer", "message": "snapshot/get-snapshot", "body": {"responseFormat": format}});
        s.call_raw("message/dispatch", params)
    };
    let inline = snapshot(&mut s, "BASE64");
    let inline = &inline["result"]["response"]["body"]["image"];
    let r = snapshot(&mut s, "URL");
    let image = &r["result"]["response"]["body"]["image"];
    let url = image["url"].as_str().unwrap_or_else(|| panic!("no url: {r}"));
    assert!(url.starts_with("portos-media:"), "{url}");
    assert!(image.get("data").is_none(), "URL media is not inline: {image}");
    assert_eq!((image["mimeType"].clone(), image["byteLength"].clone()), (json!("image/png"), inline["byteLength"].clone()));

    let got = s.call_raw("media/get", json!({"mediaId": url}));
    assert_eq!(got["result"]["data"], inline["data"], "the stored bytes are the snapshot");
    assert_eq!(got["result"]["sha256"], image["sha256"]);
    let objects = th.home.private_dir().join("media").join("objects");
    assert_eq!(std::fs::read_dir(&objects).unwrap().count(), 1);
    assert_eq!(s.call_raw("media/get", json!({"mediaId": "../grant"}))["error"]["code"], -32007);

    std::fs::remove_file(&file).unwrap();
    assert!(s.call_raw("config/apply", Value::Null)["result"].is_object());
    assert_eq!(s.call_raw("media/get", json!({"mediaId": url}))["error"]["code"], -32007, "removed with the instance");
    assert_eq!(std::fs::read_dir(&objects).unwrap().count(), 0);
}

#[test]
fn mcp_cannot_borrow_or_end_a_local_computer_session() {
    let home = TestHome::new();
    install_computer_use(&home, "allow_computer_use = true");
    let mut server = Mcp::app_server(home.home.root());
    let start = server.call(
        "message/dispatch",
        json!({
            "target":"computer/computer","message":"computer-use/start-session","body":{}
        }),
    );
    let id = &start["response"]["body"]["sessionId"];
    assert!(id.is_string(), "{start}");
    let request = |message: &str, origin: &str| {
        json!({
            "target":"computer/computer","origin":origin,"message":message,"body":{"sessionId":id}
        })
    };
    for action in ["computer-use/list-windows", "computer-use/end-session"] {
        let rejected = server.call_raw("message/dispatch", request(action, "mcp"));
        assert_eq!(rejected["error"]["data"]["reason"], "SESSION_EXPIRED", "{rejected}");
    }
    let works = server.call("message/dispatch", request("computer-use/list-windows", "local"));
    assert!(works["response"]["body"]["windows"].is_array(), "{works}");
}
