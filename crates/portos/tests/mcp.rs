//! `portos mcp` end to end (test plan M07): the real binary on stdio, as an
//! MCP client runs it, against the mock light worker process.
//!
//! - Discovery and control through a daemon: `initialize`, `tools/list`,
//!   `endpoint_query`, `control` off and on, `endpoint_show` agreeing.
//! - Protocol: version negotiation, notifications get no reply, and stdout
//!   carries nothing but JSON-RPC responses, even with every log line on.
//! - Errors: bad IDs, unknown and malformed messages, unknown tools and
//!   methods, a plugin that crashes mid-call (`OUTCOME_UNKNOWN`), a daemon
//!   killed mid-call (`OUTCOME_UNKNOWN`) or stopped (`UNAVAILABLE`,
//!   `DAEMON_STOPPED`), and a restarted daemon picked up again.
//! - Concurrency: several clients share one daemon; a client that hangs up
//!   mid-call leaves no process behind, with or without a daemon; a daemon
//!   that starts while a session holds the home takes it over.
//!
//! `portos mcp` without a daemon (an ephemeral runtime) is also covered by
//! `mcp_controls_devices_for_an_mcp_client` in `run_modes.rs`, and the
//! droid through MCP (`start-session`, and `show-avatar` refused as
//! `LOCAL_ONLY`) in `agent.rs`. Needs `cargo build --workspace` first.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::zombie_processes)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use portos_testkit::{TestHome, workspace_bin};
use serde_json::{Value, json};

const PORTOS: &str = env!("CARGO_BIN_EXE_portos");
const LATEST: &str = "2025-06-18";

fn portos(home: &Path) -> Command {
    let mut c = Command::new(PORTOS);
    c.arg("--home").arg(home).env_remove("PORTOS_HOME").env("PORTOS_LOG", "warn");
    c
}

/// A home with the mock light: `lights/living-room` and `lights/kitchen`,
/// both on. `extra` is appended to the instance file.
fn home_with_lights(extra: &str) -> TestHome {
    let th = TestHome::new();
    th.install_mock_light(&workspace_bin("portos-mock-light-worker"));
    th.add_mock_instance("lights", extra);
    th
}

fn worker_pid(th: &TestHome, instance: &str) -> Option<u32> {
    std::fs::read_to_string(th.home.instance_data_dir(instance).join("worker.pid")).ok()?.trim().parse().ok()
}

fn alive(pid: u32) -> bool {
    if cfg!(windows) {
        let out = Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    } else {
        Command::new("kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().unwrap().success()
    }
}

fn until<T>(within: Duration, what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + within;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Kills the child on drop so a failing test leaves nothing running.
struct Guard(Child);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Guard {
    /// The exit code, once the process has exited within `within`.
    fn exit_code(&mut self, within: Duration) -> Option<i32> {
        let status = until(within, "the process to exit", || self.0.try_wait().unwrap());
        status.code()
    }
}

fn start_daemon(home: &Path) -> Guard {
    let child = portos(home).arg("daemon").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let guard = Guard(child);
    until(Duration::from_secs(20), "the daemon to be ready", || {
        let o = portos(home).args(["--no-ephemeral", "--json", "status"]).output().unwrap();
        let v: Value = serde_json::from_slice(&o.stdout).ok()?;
        (v["starting"] == false && v["instances"]["ready"] == v["instances"]["configured"]).then_some(())
    });
    guard
}

/// An MCP client: `portos mcp` on stdio, as Codex or Claude Code start it.
struct Mcp {
    child: Guard,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    /// Every line the server wrote on stdout, for the cleanliness check.
    stdout: Arc<Mutex<Vec<String>>>,
    stderr: PathBuf,
    next: i64,
}

impl Mcp {
    /// `portos mcp` with logs at `log` (stderr goes to a file in `dir`).
    fn spawn_logging(home: &Path, log: &str, dir: &Path) -> Self {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let stderr = dir.join(format!("mcp-{n}.stderr"));
        let mut child = portos(home)
            .env("PORTOS_LOG", log)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(std::fs::File::create(&stderr).unwrap())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let out = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        let stdout = Arc::new(Mutex::new(Vec::new()));
        let seen = stdout.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                seen.lock().unwrap().push(line.clone());
                let _ = tx.send(line);
            }
        });
        Self { child: Guard(child), stdin, lines, stdout, stderr, next: 0 }
    }

    fn spawn(home: &Path, dir: &Path) -> Self {
        Self::spawn_logging(home, "warn", dir)
    }

    fn send(&mut self, v: &Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    }

    /// Sends a request without waiting; returns its ID.
    fn start(&mut self, method: &str, params: Value) -> i64 {
        self.next += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params}));
        self.next
    }

    fn wait(&mut self, id: i64) -> Value {
        loop {
            let line = self.lines.recv_timeout(Duration::from_secs(30)).unwrap_or_else(|_| panic!("no answer to {id}; {}", self.log()));
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == id {
                return v;
            }
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.start(method, params);
        self.wait(id)
    }

    fn initialize(&mut self, version: &str) -> Value {
        let r = self
            .call("initialize", json!({"protocolVersion": version, "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}));
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        r["result"].clone()
    }

    /// `tools/call`: the tool's result (`content`, `structuredContent`,
    /// `isError`).
    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let r = self.call("tools/call", json!({"name": name, "arguments": arguments}));
        assert!(r.get("error").is_none(), "{name} is a protocol error: {r}");
        r["result"].clone()
    }

    fn control(&mut self, target: &str, message: &str) -> Value {
        self.tool("control", json!({"target": target, "message": message}))
    }

    fn power(&mut self, target: &str) -> String {
        let r = self.tool("endpoint_show", json!({"target": target}));
        assert_eq!(r["isError"], false, "{r}");
        r["structuredContent"]["attributes"]["power"].as_str().unwrap().to_owned()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.stderr).unwrap_or_default()
    }

    /// Hangs up (closes stdin) and returns the exit code.
    fn close(&mut self) -> Option<i32> {
        drop(self.stdin.take());
        self.child.exit_code(Duration::from_secs(20))
    }

    /// Everything the server wrote on stdout must be a JSON-RPC 2.0
    /// response to a request this client sent: no log lines, no banners and
    /// no replies to notifications. Call after the server has exited.
    fn assert_clean_stdout(&self) {
        let lines = self.stdout.lock().unwrap();
        assert!(!lines.is_empty());
        for line in lines.iter() {
            let v: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("not JSON on stdout ({e}): {line:?}"));
            assert_eq!(v["jsonrpc"], "2.0", "{line}");
            let id = v["id"].as_i64().unwrap_or_else(|| panic!("not a response to a request: {line}"));
            assert!((1..=self.next).contains(&id), "{line}");
            assert!(v.get("result").is_some() != v.get("error").is_some(), "{line}");
        }
    }
}

/// An MCP client that sends a `control` call and hangs up before the
/// answer: stdin and stdout closed. The server reads the call before it
/// reads the end of its input, so the call is running when the client goes.
fn hang_up_mid_call(home: &Path, target: &str) -> Guard {
    let mut child = portos(home).arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let child = Guard(child);
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": LATEST, "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}});
    writeln!(stdin, "{init}").unwrap();
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    assert!(line.contains("\"protocolVersion\""), "{line}");
    writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).unwrap();
    let call = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "control", "arguments": {"target": target, "message": "power/turn-off"}}});
    writeln!(stdin, "{call}").unwrap();
    stdin.flush().unwrap();
    drop(stdin);
    drop(out);
    child
}

/// The tool error's `structuredContent`: `{error, code, message, data}`.
fn tool_error(r: &Value) -> &Value {
    assert_eq!(r["isError"], true, "{r}");
    assert!(r["content"][0]["text"].as_str().is_some_and(|t| !t.is_empty()), "{r}");
    &r["structuredContent"]
}

/// M07: an MCP client finds the fake lights and turns one off and on
/// through the daemon; the CLI sees the same state, and `portos mcp` starts
/// no worker of its own.
#[test]
fn mcp_finds_and_controls_fake_lights_through_the_daemon() {
    let th = home_with_lights("");
    let h = th.path();
    let _daemon = start_daemon(h);
    let worker = worker_pid(&th, "lights").unwrap();
    // Every log line on: none may reach stdout.
    let mut m = Mcp::spawn_logging(h, "trace", h);
    let init = m.initialize(LATEST);
    assert_eq!(init["protocolVersion"], LATEST);
    assert_eq!(init["serverInfo"]["name"], "portos");
    assert_eq!(init["capabilities"]["tools"]["listChanged"], false);
    assert!(init["instructions"].as_str().unwrap().contains("endpoint_query"));

    let tools = m.call("tools/list", json!({}));
    let tools = tools["result"]["tools"].as_array().unwrap().clone();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["endpoint_query", "endpoint_show", "control"]);
    assert_eq!(tools[2]["inputSchema"]["required"], json!(["target", "message"]));
    assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);

    // Discovery: both fake lights by interface, the kitchen by name.
    let q = m.tool("endpoint_query", json!({"interface": "power"}));
    let mut found: Vec<&str> =
        q["structuredContent"]["routes"].as_array().unwrap().iter().map(|r| r["displayName"].as_str().unwrap()).collect();
    found.sort_unstable();
    assert_eq!(found, ["Kitchen", "Living room"]);
    let q = m.tool("endpoint_query", json!({"query": "kitchen"}));
    let routes = q["structuredContent"]["routes"].as_array().unwrap();
    assert_eq!(routes.len(), 1, "{q}");
    let kitchen = routes[0]["localRouteId"].as_str().unwrap().to_owned();
    assert_eq!(routes[0]["attributes"]["power"], "on");

    // Control: off, then on; endpoint_show follows, the other light does not move.
    let off = m.control(&kitchen, "power/turn-off");
    assert_eq!(off["isError"], false, "{off}");
    assert_eq!(off["structuredContent"]["outcome"], "completed");
    assert_eq!(m.power(&kitchen), "off");
    assert_eq!(m.power("Living room"), "on");
    let cli = portos(h).args(["--no-ephemeral", "devices", "show", "lights/kitchen"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&cli.stdout).trim(), "power = off");
    let on = m.control("Kitchen", "power/turn-on@1.0");
    assert_eq!(on["structuredContent"]["outcome"], "completed", "{on}");
    assert_eq!(m.power("lights/kitchen"), "on");

    assert_eq!(m.close(), Some(0), "{}", m.log());
    m.assert_clean_stdout();
    assert!(m.log().contains("serving on stdio"), "logs go to stderr: {}", m.log());
    assert_eq!(worker_pid(&th, "lights"), Some(worker), "the daemon's worker served every call");
    assert!(alive(worker), "closing the MCP client leaves the daemon's worker alone");
}

/// The protocol version is negotiated as the MCP lifecycle says: a version
/// the server speaks is echoed, any other gets the server's latest. Pings,
/// optional lists and unknown methods are answered; notifications are not.
/// Without a daemon (a temporary runtime, which also prints a hint), stdout
/// still carries nothing else.
#[test]
fn mcp_negotiates_the_protocol_version_and_keeps_stdout_clean() {
    let th = TestHome::new();
    let h = th.path();
    for (asked, answered) in
        [("2025-06-18", "2025-06-18"), ("2025-03-26", "2025-03-26"), ("2024-11-05", "2024-11-05"), ("2099-01-01", LATEST), ("", LATEST)]
    {
        let mut m = Mcp::spawn(h, h);
        let params = if asked.is_empty() {
            json!({"capabilities": {}, "clientInfo": {"name": "test", "version": "0"}})
        } else {
            json!({"protocolVersion": asked, "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}})
        };
        let r = m.call("initialize", params);
        assert_eq!(r["result"]["protocolVersion"], answered, "asked {asked:?}: {r}");
        assert_eq!(m.close(), Some(0), "{}", m.log());
    }

    let th = home_with_lights("");
    let h = th.path();
    let mut m = Mcp::spawn_logging(h, "trace", h);
    m.initialize(LATEST);
    assert_eq!(m.call("ping", json!({}))["result"], json!({}));
    // A cancellation for a request that is not running is ignored.
    m.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 99, "reason": "test"}}));
    assert_eq!(m.call("resources/list", json!({}))["result"]["resources"], json!([]));
    assert_eq!(m.call("prompts/list", json!({}))["result"]["prompts"], json!([]));
    assert_eq!(m.call("completion/complete", json!({}))["error"]["code"], -32601);
    // String IDs are answered with the same ID.
    m.send(&json!({"jsonrpc": "2.0", "id": "s-1", "method": "ping"}));
    let ping = until(Duration::from_secs(10), "the ping with a string ID", || m.lines.recv_timeout(Duration::from_secs(1)).ok());
    assert_eq!(serde_json::from_str::<Value>(&ping).unwrap()["id"], "s-1");
    m.stdout.lock().unwrap().retain(|l| l != &ping);
    assert_eq!(m.control("Kitchen", "power/turn-off")["isError"], false);
    assert_eq!(m.close(), Some(0), "{}", m.log());
    m.assert_clean_stdout();
    let log = m.log();
    assert!(log.contains("hint: no daemon is running"), "{log}");
    assert!(log.contains("TRACE") || log.contains("DEBUG"), "every log line is on: {log}");
    // Everything answered (initialize, ping, three lists, control): six lines.
    assert_eq!(m.stdout.lock().unwrap().len(), 6, "{:?}", m.stdout.lock().unwrap());
}

/// Errors reach the model as typed tool errors (`isError`, with the
/// `data.type` of docs/reference/errors.md and its JSON-RPC code); a
/// malformed call, an unknown tool or method is a protocol error. Nothing
/// reaches the light.
#[test]
fn mcp_errors_are_typed() {
    let th = home_with_lights("");
    let h = th.path();
    let mut m = Mcp::spawn(h, h);
    m.initialize(LATEST);

    let e = m.control("no-such-light", "power/turn-off");
    assert_eq!(tool_error(&e)["error"], "NOT_FOUND");
    assert_eq!(tool_error(&e)["code"], -32007);
    let e = m.tool("endpoint_show", json!({"target": "lights/no-such-light"}));
    assert_eq!(tool_error(&e)["error"], "NOT_FOUND", "{e}");
    // A message the light does not have, from the plugin; an interface it
    // does not implement, from the runtime.
    let e = m.control("Kitchen", "power/explode");
    assert_eq!(tool_error(&e)["error"], "UNSUPPORTED", "{e}");
    assert_eq!(tool_error(&e)["code"], -32009);
    let e = m.control("Kitchen", "fan/turn-on");
    assert_eq!(tool_error(&e)["error"], "UNSUPPORTED", "{e}");
    // Not capability/message: invalid parameters, a standard JSON-RPC error
    // without a data.type.
    let e = m.control("Kitchen", "turn-off");
    assert_eq!(tool_error(&e)["code"], -32602, "{e}");
    // An empty query matches everything; a query that matches nothing is no error.
    let q = m.tool("endpoint_query", json!({"query": "nothing-is-called-this"}));
    assert_eq!(q["structuredContent"]["routes"], json!([]));

    // Protocol errors: a missing argument, an unknown tool, an unknown method.
    let r = m.call("tools/call", json!({"name": "control", "arguments": {"target": "Kitchen"}}));
    assert_eq!(r["error"]["code"], -32602, "{r}");
    let r = m.call("tools/call", json!({"name": "turn_everything_off", "arguments": {}}));
    assert_eq!(r["error"]["code"], -32602, "{r}");
    let r = m.call("devices/explode", json!({}));
    assert_eq!(r["error"]["code"], -32601, "{r}");

    assert_eq!(m.power("Kitchen"), "on", "no error changed the light");
    assert_eq!(m.close(), Some(0), "{}", m.log());
    m.assert_clean_stdout();
}

/// A plugin that crashes while it runs the command: the model is told the
/// outcome is unknown (the light may have acted), the session goes on, and
/// nothing is left running when it ends.
#[test]
fn a_plugin_that_crashes_mid_call_is_outcome_unknown() {
    let th = home_with_lights("[config]\nexit_on_dispatch = true\n");
    let h = th.path();
    let mut m = Mcp::spawn(h, h);
    m.initialize(LATEST);
    let first = until(Duration::from_secs(20), "the worker", || worker_pid(&th, "lights"));
    let e = m.control("Kitchen", "power/turn-off");
    let err = tool_error(&e);
    assert_eq!(err["error"], "OUTCOME_UNKNOWN", "{e}");
    assert_eq!(err["code"], -32006);
    assert!(err["data"]["dispatchId"].as_str().is_some(), "{e}");
    // The session still answers.
    let q = m.tool("endpoint_query", json!({"interface": "power"}));
    assert_eq!(q["isError"], false, "{q}");
    assert_eq!(m.close(), Some(0), "{}", m.log());
    // The crashed worker, and the one the runtime may have started since,
    // are gone with the session. (Checked once `portos mcp` has exited, so
    // an exited worker it has not reaped yet cannot look alive on Unix.)
    let last = worker_pid(&th, "lights").unwrap();
    for pid in [first, last] {
        until(Duration::from_secs(10), "the workers to exit", || (!alive(pid)).then_some(()));
    }
    m.assert_clean_stdout();
}

/// The daemon behind an MCP session goes away. Killed while the light runs
/// a command: `OUTCOME_UNKNOWN`. Gone: every call is `UNAVAILABLE`
/// (`DAEMON_STOPPED`), and nothing is sent. Started again: the session uses
/// it, without restarting the MCP client.
#[test]
fn a_daemon_that_goes_away_is_outcome_unknown_mid_call_and_unavailable_after() {
    let th = home_with_lights("[config]\ndispatch_delay_ms = 30000\n");
    let h = th.path();
    let mut daemon = start_daemon(h);
    let worker = worker_pid(&th, "lights").unwrap();
    let mut m = Mcp::spawn(h, h);
    m.initialize(LATEST);
    let id = m.start("tools/call", json!({"name": "control", "arguments": {"target": "Kitchen", "message": "power/turn-off"}}));
    // The worker has the command (it reports progress before it waits).
    until(Duration::from_secs(20), "the command to reach the worker", || {
        let o = portos(h).args(["--no-ephemeral", "--json", "devices", "commands"]).output().unwrap();
        let v: Value = serde_json::from_slice(&o.stdout).ok()?;
        v["messages"].as_array()?.iter().any(|c| c["state"] == "running" && c["progress"]["message"] == "waiting").then_some(())
    });
    daemon.0.kill().unwrap();
    daemon.0.wait().unwrap();
    let r = m.wait(id);
    let err = tool_error(&r["result"]);
    assert_eq!(err["error"], "OUTCOME_UNKNOWN", "{r}");
    assert_eq!(err["code"], -32006);
    until(Duration::from_secs(10), "the daemon's worker to exit", || (!alive(worker)).then_some(()));

    // No daemon: reads and commands are UNAVAILABLE, never OUTCOME_UNKNOWN.
    for r in [m.tool("endpoint_query", json!({})), m.control("Kitchen", "power/turn-on")] {
        let err = tool_error(&r);
        assert_eq!(err["error"], "UNAVAILABLE", "{r}");
        assert_eq!(err["data"]["reason"], "DAEMON_STOPPED", "{r}");
    }

    // A new daemon: the same MCP session reaches it. `portos stop` then
    // stops it the ordinary way.
    let _daemon = start_daemon(h);
    let q = m.tool("endpoint_query", json!({"query": "kitchen"}));
    assert_eq!(q["structuredContent"]["routes"].as_array().map(Vec::len), Some(1), "{q}");
    assert!(portos(h).arg("stop").status().unwrap().success());
    until(Duration::from_secs(20), "the stopped daemon to hang up", || {
        let r = m.tool("endpoint_show", json!({"target": "Kitchen"}));
        (r["structuredContent"]["data"]["reason"] == "DAEMON_STOPPED").then_some(())
    });
    assert_eq!(m.close(), Some(0), "{}", m.log());
    m.assert_clean_stdout();
}

/// Several MCP clients at once share the daemon and its one worker per
/// instance; one hangs up while its command runs. Every `portos mcp` exits,
/// the daemon keeps serving, and after `portos stop` no worker is left.
#[test]
fn several_mcp_clients_share_the_daemon_and_leave_nothing_behind() {
    let th = home_with_lights(
        "[config]\nlights = [{id = \"a\", name = \"Lamp A\"}, {id = \"b\", name = \"Lamp B\"}, {id = \"c\", name = \"Lamp C\"}, \
         {id = \"d\", name = \"Lamp D\"}]\n",
    );
    th.add_mock_instance("slow", "[config]\ndispatch_delay_ms = 1500\nlights = [{id = \"s\", name = \"Slow lamp\"}]\n");
    let h = th.path().to_path_buf();
    let mut daemon = start_daemon(&h);
    let workers = [worker_pid(&th, "lights").unwrap(), worker_pid(&th, "slow").unwrap()];

    // One hangs up while the slow lamp runs its command.
    let mut gone = hang_up_mid_call(&h, "Slow lamp");

    let clients: Vec<_> = ["Lamp A", "Lamp B", "Lamp C", "Lamp D"]
        .into_iter()
        .map(|lamp| {
            let h = h.clone();
            std::thread::spawn(move || {
                let mut m = Mcp::spawn(&h, &h);
                m.initialize(LATEST);
                let r = m.control(lamp, "power/turn-off");
                assert_eq!(r["isError"], false, "{lamp}: {r}");
                // Each sees the others' lamps too.
                let q = m.tool("endpoint_query", json!({"query": "lamp"}));
                assert_eq!(q["structuredContent"]["routes"].as_array().unwrap().len(), 5, "{q}");
                assert_eq!(m.close(), Some(0), "{}", m.log());
                m.assert_clean_stdout();
            })
        })
        .collect();
    for c in clients {
        c.join().unwrap();
    }
    assert_eq!(gone.exit_code(Duration::from_secs(20)), Some(0));

    // The daemon still serves, with the same workers.
    let mut m = Mcp::spawn(&h, &h);
    m.initialize(LATEST);
    for lamp in ["Lamp A", "Lamp B", "Lamp C", "Lamp D"] {
        assert_eq!(m.power(lamp), "off", "{lamp}");
    }
    assert_eq!(m.close(), Some(0));
    assert_eq!([worker_pid(&th, "lights").unwrap(), worker_pid(&th, "slow").unwrap()], workers);

    assert!(portos(&h).arg("stop").status().unwrap().success());
    assert_eq!(daemon.exit_code(Duration::from_secs(20)), Some(0));
    for pid in workers {
        until(Duration::from_secs(10), "the workers to exit", || (!alive(pid)).then_some(()));
    }
}

/// Without a daemon, `portos mcp` owns a temporary runtime. A client that
/// hangs up mid-call ends it: the worker exits and the home is free again.
/// A second client while one owns the home is refused with exit code 5 and
/// writes nothing on stdout (run `portos daemon` for several clients).
#[test]
fn without_a_daemon_a_client_that_hangs_up_mid_call_leaves_nothing_behind() {
    let th = home_with_lights("[config]\ndispatch_delay_ms = 1500\n");
    let h = th.path();
    let mut first = Mcp::spawn(h, h);
    first.initialize(LATEST);
    let worker = until(Duration::from_secs(20), "the worker", || worker_pid(&th, "lights"));

    let mut second = Mcp::spawn(h, h);
    second.start("initialize", json!({"protocolVersion": LATEST, "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}));
    assert_eq!(second.child.exit_code(Duration::from_secs(20)), Some(5), "{}", second.log());
    assert!(second.log().contains("another Port OS runtime owns"), "{}", second.log());
    assert!(second.stdout.lock().unwrap().is_empty(), "{:?}", second.stdout.lock().unwrap());

    assert_eq!(first.close(), Some(0), "{}", first.log());
    until(Duration::from_secs(10), "the first worker to exit", || (!alive(worker)).then_some(()));

    let mut gone = hang_up_mid_call(h, "Kitchen");
    let worker = until(Duration::from_secs(20), "the second worker", || worker_pid(&th, "lights").filter(|&p| p != worker));
    assert_eq!(gone.exit_code(Duration::from_secs(20)), Some(0));
    until(Duration::from_secs(10), "the worker to exit", || (!alive(worker)).then_some(()));
    let o = portos(h).args(["devices", "show", "lights/living-room"]).output().unwrap();
    assert!(o.status.success(), "the home is free: {}", String::from_utf8_lossy(&o.stderr));
}

/// An MCP session that began with no daemon holds the home with a temporary
/// runtime, and can run for days. A daemon that starts meanwhile asks for the
/// home: the session stops its runtime and worker, the daemon starts, and the
/// session's calls go to the daemon from then on. Closing the session leaves
/// the daemon running.
#[test]
fn a_daemon_that_starts_while_an_mcp_session_holds_the_home_takes_it_over() {
    let th = home_with_lights("");
    let h = th.path();
    let mut m = Mcp::spawn_logging(h, "info", h);
    m.initialize(LATEST);
    assert_eq!(m.control("Kitchen", "power/turn-off")["isError"], false);
    let temporary = until(Duration::from_secs(20), "the session's worker", || worker_pid(&th, "lights"));

    let mut daemon = start_daemon(h);
    until(Duration::from_secs(10), "the session's worker to exit", || (!alive(temporary)).then_some(()));
    let served = worker_pid(&th, "lights").expect("the daemon's worker");
    assert_ne!(served, temporary);
    assert_eq!(m.control("Kitchen", "power/turn-on")["isError"], false);
    assert_eq!(m.power("Kitchen"), "on");
    assert!(m.log().contains("handing the home over"), "{}", m.log());
    assert!(m.log().contains("now using the Port OS daemon"), "{}", m.log());
    assert_eq!(worker_pid(&th, "lights"), Some(served), "the daemon's worker served the calls");

    assert_eq!(m.close(), Some(0), "{}", m.log());
    assert!(portos(h).args(["--no-ephemeral", "status"]).output().unwrap().status.success(), "the daemon keeps running");
    assert!(portos(h).arg("stop").status().unwrap().success());
    assert_eq!(daemon.exit_code(Duration::from_secs(20)), Some(0));
    until(Duration::from_secs(10), "the daemon's worker to exit", || (!alive(served)).then_some(()));
}

/// L3, opt-in (`PORTOS_L3_CODEX=1`), local only: the real, stock Codex as
/// the MCP client. A temporary Codex home's `config.toml` adds `portos mcp`
/// on a test home with the mock light, and a non-interactive `codex exec`
/// is asked to turn off the kitchen light. The kitchen light must go off
/// through MCP, and the living room light stay on.
///
/// Needs `codex` on `PATH` (or `PORTOS_L3_CODEX_PATH`), signed in: its
/// `auth.json` (from `CODEX_HOME` or `~/.codex`) is copied into the
/// temporary Codex home only. Nothing about the account is printed: what
/// the test prints of Codex's output has anything shaped like an email
/// address removed.
#[test]
fn l3_real_codex_turns_off_the_kitchen_light_through_mcp() {
    if std::env::var("PORTOS_L3_CODEX").as_deref() != Ok("1") {
        eprintln!("skipped: set PORTOS_L3_CODEX=1 to run the real Codex");
        return;
    }
    let started = Instant::now();
    let th = home_with_lights("");
    let h = th.path();
    let codex = std::env::var_os("PORTOS_L3_CODEX_PATH")
        .map(PathBuf::from)
        .or_else(|| portos_agent::plugin::find_codex(None, None))
        .expect("no codex on PATH; set PORTOS_L3_CODEX_PATH");

    let codex_home = h.join("codex-home");
    std::fs::create_dir_all(&codex_home).unwrap();
    let user_home = PathBuf::from(std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap());
    let user_codex = std::env::var_os("CODEX_HOME").map_or_else(|| user_home.join(".codex"), PathBuf::from);
    std::fs::copy(user_codex.join("auth.json"), codex_home.join("auth.json")).expect("Codex is not signed in (~/.codex/auth.json)");
    let q = |p: &Path| toml::Value::String(p.display().to_string()).to_string();
    // The documented setup (docs/guides/cli.md), with this home. Codex asks
    // before it calls a tool that is not read-only, and `codex exec` has no
    // one to ask: `control` is approved in advance, as the guide says.
    let config = format!(
        "approval_policy = \"never\"\nsandbox_mode = \"read-only\"\nmodel_reasoning_effort = \"low\"\n\n\
         [mcp_servers.portos]\ncommand = {}\nargs = [\"--home\", {}, \"mcp\"]\n\n\
         [mcp_servers.portos.tools.control]\napproval_mode = \"approve\"\n",
        q(Path::new(PORTOS)),
        q(h),
    );
    std::fs::write(codex_home.join("config.toml"), config).unwrap();
    let work = h.join("work");
    std::fs::create_dir_all(&work).unwrap();

    let last = h.join("last-message.txt");
    let out = Command::new(&codex)
        .args(["exec", "--json", "--skip-git-repo-check", "--ephemeral", "-o"])
        .arg(&last)
        .arg("-C")
        .arg(&work)
        .arg("Turn off the kitchen light.")
        .env("CODEX_HOME", &codex_home)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let took = started.elapsed();
    let events = String::from_utf8_lossy(&out.stdout).into_owned();
    // The MCP tool calls Codex made, and what it said, without the account.
    let calls: Vec<Value> = events
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["item"]["type"] == "mcp_tool_call")
        .map(|v| json!({"type": v["type"], "tool": v["item"]["tool"], "arguments": v["item"]["arguments"], "status": v["item"]["status"]}))
        .collect();
    eprintln!("codex exec: exit {:?} in {:.1} s", out.status.code(), took.as_secs_f64());
    for c in &calls {
        eprintln!("  {c}");
    }
    let said = std::fs::read_to_string(&last).unwrap_or_default();
    eprintln!("codex said: {}", redact(said.trim()));
    let cli = |target: &str| {
        let o = portos(h).args(["devices", "show", target]).output().unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_owned()
    };
    let kitchen = cli("lights/kitchen");
    assert!(
        out.status.success() && kitchen == "power = off",
        "kitchen: {kitchen}; codex exit {:?}\n{}\n{}",
        out.status.code(),
        redact(&events),
        redact(&String::from_utf8_lossy(&out.stderr))
    );
    assert_eq!(cli("lights/living-room"), "power = on", "only the kitchen light goes off");
    assert!(
        calls.iter().any(|c| c["tool"] == "control" && c["type"] == "item.completed"),
        "the light went off through the MCP control tool: {calls:?}"
    );
}

/// Removes anything shaped like an email address.
fn redact(text: &str) -> String {
    text.split_inclusive(char::is_whitespace)
        .map(|w| if w.contains('@') && w.contains('.') && !w.contains("power/") { "[redacted] " } else { w })
        .collect()
}
