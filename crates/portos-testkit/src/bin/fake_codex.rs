//! `portos-fake-codex`: a deterministic stand-in for `codex app-server`,
//! for the agent plugin's tests. It speaks the subset the droid uses, over
//! newline-delimited JSON without the `"jsonrpc"` member, as Codex does:
//!
//! - `--version` prints `codex-cli 0.0.0-portos`.
//! - `initialize`, `account/read`, `account/login/start` (device code;
//!   signed out while `CODEX_HOME/fake-signed-out` exists, which the sign-in
//!   removes; with `CODEX_HOME/fake-login-early` the sign-in's completion is
//!   sent before its reply), `thread/start`, `turn/start`, `thread/realtime/start` and
//!   `thread/realtime/stop`.
//! - A turn whose text is "turn off [the] <name>" starts the
//!   `[mcp_servers.portos]` server from `CODEX_HOME/config.toml` and calls
//!   its `control` tool with `power/turn-off` on `<name>`, as the real agent
//!   would. A turn whose text starts with "hold" does not finish until
//!   `turn/interrupt`, which completes it as `interrupted` and appends
//!   `interrupted <turn id>` to `CODEX_HOME/turns.log`. A turn whose text
//!   starts with "look" calls the client's `camera` tool and answers with
//!   what came back. A turn whose text is "gesture <name>" calls the
//!   client's `gesture` tool with that name and answers with what came back.
//!   A turn whose text is `end_call` calls the client's `end_call` tool and
//!   answers with what came back.
//!   A turn whose text starts with "show" calls the client's `show_surface`
//!   tool with a kitchen-light card ([`kitchen_card`]) and appends the answer
//!   to `CODEX_HOME/surfaces.jsonl` as `{"success", "text"}`. A turn that
//!   starts with "Screen action" (a click on the card's button) runs the
//!   `control` call its context names (`{"device", "message"}`). A turn
//!   "open <app>", "open <url>" or "open <url> in <app>" opens it with
//!   computer use's `open` when `CODEX_HOME/AGENTS.md` says to, and
//!   otherwise appends the shell command it would have run to `exec.log`
//!   ([`open_app`]). Any other text is echoed. Each turn's text is appended to `CODEX_HOME/turns.log`.
//! - `thread/start` appends `<thread id> tools: <names>` (the client's
//!   `dynamicTools`, or `none`) to `CODEX_HOME/threads.log`. On a thread with
//!   a `camera` tool, a realtime start also calls it once, as the agent
//!   would when asked what it sees.
//! - `thread/realtime/start` appends `<version> voice: <voice>` (`none`
//!   when it names none) to `CODEX_HOME/calls.log`.
//! - `thread/realtime/appendText` and `thread/realtime/appendSpeech` on a
//!   thread whose call is up append `{method, thread, role, text}` to
//!   `CODEX_HOME/appended.jsonl`; on any other thread they are refused.
//! - `thread/realtime/listVoices` answers the voices Codex 0.171 lists
//!   ([`VOICES_0_171`]), or, with `CODEX_HOME/fake-voices` (holding JSON),
//!   `{"voices": <that JSON>}`. With `CODEX_HOME/fake-no-list-voices` it is
//!   refused as a Codex without the method refuses it.
//! - Each `camera` answer is appended to `CODEX_HOME/camera.jsonl` as
//!   `{"success", "image": {"mime", "bytes", "jpeg"} | null, "reason"}`
//!   (the failure's `data.reason`), never the picture itself. Each `gesture`
//!   answer is appended to `CODEX_HOME/gesture.jsonl` as `{"name",
//!   "success", "reason"}`. Each `end_call` answer is appended to
//!   `CODEX_HOME/end_call.jsonl` as `{"success", "text"}`.
//! - With `CODEX_HOME/fake-gesture-in-call` (holding a gesture name), a
//!   realtime start with a real offer also calls the `gesture` tool with
//!   that name [`realtime::script::GESTURE_MS`] into the call's script
//!   (see [`FakePeer::opened`]): while the droid is speaking.
//! - With `CODEX_HOME/fake-end-call-in-call`, a realtime start with a real
//!   offer also calls the `end_call` tool at the same moment, while the
//!   droid is speaking, as the agent would when the user says goodbye.
//! - With `CODEX_HOME/fake-transcript-in-call` (lines of `user: words` or
//!   `assistant: words`), a realtime start with a real offer also passes
//!   that transcript on, [`realtime::script::GESTURE_MS`] into the call's
//!   script: each line word by word (`thread/realtime/transcript/delta`),
//!   then whole (`.../done`), as Codex passes on what is said on the call.
//! - With `CODEX_HOME/fake-direct-lines` (lines of words), a realtime start
//!   passes each line on as the user's (`thread/realtime/transcript/done`)
//!   right after its SDP, as a direct call's client hears them.
//! - `thread/inject_items` appends each item's text to
//!   `CODEX_HOME/injected.log`; while a "hold" turn runs, it then finishes
//!   that turn with the message "Heard: <text>".
//! - With `CODEX_HOME/fake-long-reply`, a GPT-Live call (`v3`) plays
//!   [`realtime::live_long_script`] instead: one long reply, word by word;
//!   or, when the file has words, [`realtime::live_reply_script`] of them.
//! - With `CODEX_HOME/fake-stock`, a realtime start on the Realtime API
//!   (`version` `v2`) is refused as the stock Codex refuses it: started,
//!   then `thread/realtime/error` with its message about AVAS.
//! - With `CODEX_HOME/fake-call-delay-ms` (holding a number), a realtime
//!   start's SDP answer comes that many milliseconds late, as from a slow
//!   network.
//! - With `CODEX_HOME/fake-call-drop-ms` (holding a number), each call is
//!   lost that many milliseconds after its SDP answer, as when Codex's
//!   realtime connection is reset: the peer hangs up and Codex sends
//!   `thread/realtime/closed` (reason `transport_closed`) on its own, and
//!   `dropped` is appended to `calls.log`. A call stopped or replaced first
//!   is not dropped. With `CODEX_HOME/fake-call-drop-recovery` too, the
//!   drop leaves the thread needing history recovery, as Codex does when it
//!   cannot save a lost call's history: every later realtime start on that
//!   thread fails (`thread/realtime/error`, "realtime history recovery
//!   required; reload the thread before continuing"), and a stop on it
//!   sends `thread/realtime/closed` with reason `history_recovery_required`.
//! - A realtime start on a thread whose call is still up first closes that
//!   call, as Codex does (`thread/realtime/closed`, reason
//!   `transport_closed`, for the same thread, before the new call's SDP).
//! - Each request is appended to `CODEX_HOME/requests.log` as `<pid>
//!   <method>`, so a test can tell which process got it.
//! - With `CODEX_HOME/fake-hang-thread-start` (holding a number N), the next
//!   N `thread/start` requests, counted across processes (each one lowers
//!   the number in the file), are never answered, as by a wedged Codex.
//!   Each such process first starts a child of its own (`portos-fake-codex
//!   idle`, which only waits) and appends `<pid> <child pid>` to
//!   `CODEX_HOME/hung.log`, so a test can check that both are killed.
//! - With `CODEX_HOME/fake-hang-initialize` (holding a number N), the same
//!   for the next N `initialize` requests: a Codex that never starts.
//! - With `CODEX_HOME/fake-initialize-delay-ms` (holding a number), every
//!   `initialize` is answered that many milliseconds late: a Codex that is
//!   slow to start, as one was for 10 to 14 seconds on the user's machine.
//! - A realtime start with a real SDP offer (the droid's page) is answered
//!   by a fake realtime peer on loopback ([`portos_testkit::realtime`]): it
//!   plays the barge-in script on the `oai-events` data channel and appends
//!   what the page sends to `CODEX_HOME/realtime-received.jsonl`. Any other
//!   offer is answered with the SDP `v=0 fake-answer`. `thread/realtime/stop`
//!   hangs the peer up.
//!
//! Run as `portos-fake-codex app-server`; `--version` prints
//! `codex-cli 0.0.0-portos`; `idle` waits a minute and exits: long enough
//! for a test to see it killed, short enough that one a failing test leaks
//! (which holds the test's output pipes on Windows) does not hold up the run
//! for long.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine as _;
use portos_testkit::realtime::{self, FakePeer};
use serde_json::{Value, json};

/// What Codex 0.171's `thread/realtime/listVoices` lists, as read from it.
const VOICES_0_171: &str = r#"{
    "v1": ["juniper", "maple", "spruce", "ember", "vale", "breeze", "arbor", "sol", "cove"],
    "v2": ["alloy", "ash", "ballad", "coral", "echo", "sage", "shimmer", "verse", "marin", "cedar"],
    "v3": ["juniper", "maple", "spruce", "ember", "vale", "breeze", "arbor", "sol", "cove", "marin", "aube", "bubbie", "haetsal",
           "hanul", "himari", "leher", "miko", "neer", "porto", "rindo", "rio", "rivage", "selva", "sonna", "tinta", "viola"],
    "defaultV1": "cove", "defaultV2": "marin"}"#;

fn send(out: &mut impl Write, v: &Value) {
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME").map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// The `[mcp_servers.portos]` command and arguments from `config.toml`.
fn portos_server(home: &Path) -> Result<(String, Vec<String>), String> {
    let text = std::fs::read_to_string(home.join("config.toml")).map_err(|e| format!("no config.toml: {e}"))?;
    let doc: toml::Value = toml::from_str(&text).map_err(|e| format!("config.toml: {e}"))?;
    let server = doc.get("mcp_servers").and_then(|s| s.get("portos")).ok_or("no [mcp_servers.portos]")?;
    let command = server.get("command").and_then(toml::Value::as_str).ok_or("no command")?.to_owned();
    let args = server
        .get("args")
        .and_then(toml::Value::as_array)
        .map_or_else(Vec::new, |a| a.iter().filter_map(toml::Value::as_str).map(str::to_owned).collect());
    Ok((command, args))
}

/// Calls one of the `portos` MCP server's tools once and returns its
/// structured result, or the tool error's text.
fn mcp_tool(home: &Path, tool: &str, arguments: &Value) -> Result<Value, String> {
    let (command, args) = portos_server(home)?;
    let mut child = Command::new(&command)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot start {command}: {e}"))?;
    let result = (|| {
        let mut stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "fake-codex", "version": "0"}}});
        send(&mut stdin, &init);
        send(&mut stdin, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        let call = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": tool, "arguments": arguments}});
        send(&mut stdin, &call);
        for line in BufReader::new(stdout).lines() {
            let line = line.map_err(|e| e.to_string())?;
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            if v.get("id") == Some(&json!(2)) {
                if let Some(e) = v.get("error") {
                    return Err(e.to_string());
                }
                if v.pointer("/result/isError") == Some(&json!(true)) {
                    return Err(v.pointer("/result/content/0/text").and_then(Value::as_str).unwrap_or("tool error").to_owned());
                }
                return Ok(v.pointer("/result/structuredContent").cloned().unwrap_or(Value::Null));
            }
        }
        Err("the MCP server closed".to_owned())
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// Calls the `portos` MCP server's `control` tool once.
fn control(home: &Path, target: &str, message: &str) -> Result<(), String> {
    mcp_tool(home, "control", &json!({"target": target, "message": message})).map(drop)
}

/// `control` with a body; returns the response message's body.
fn control_body(home: &Path, target: &str, message: &str, body: &Value) -> Result<Value, String> {
    let r = mcp_tool(home, "control", &json!({"target": target, "message": message, "body": body}))?;
    Ok(r.pointer("/response/body").cloned().unwrap_or(Value::Null))
}

/// An "open <app>" or "open <url> in <app>" turn, as the real agent does it
/// when its `AGENTS.md` says to: computer use's `open` on this computer's
/// route, inside a session. Without that instruction it would have used a
/// shell, which it records in `exec.log` instead of running. Each `open`
/// answer is appended to `opened.jsonl` as `{"success", "body", "error"}`.
fn open_app(home: &Path, what: &str) -> String {
    let told = std::fs::read_to_string(home.join("AGENTS.md")).unwrap_or_default();
    if !told.contains("`computer-use/open`") {
        append(home, "exec.log", &format!("start \"\" {what}"));
        return format!("Ran: start \"\" {what}");
    }
    let (url, app) = match what.split_once(" in ") {
        Some((url, app)) => (Some(url.trim()), app.trim()),
        None if what.starts_with("http") => (Some(what), ""),
        None => (None, what),
    };
    let result = (|| {
        let routes = mcp_tool(home, "endpoint_query", &json!({"interface": "computer-use"}))?;
        let route = routes.pointer("/routes/0/localRouteId").and_then(Value::as_str).ok_or("no computer-use route")?.to_owned();
        let session = control_body(home, &route, "computer-use/start-session", &json!({}))?;
        let sid = session["sessionId"].as_str().ok_or("no session")?.to_owned();
        let mut body = json!({"sessionId": sid});
        if !app.is_empty() {
            body["app"] = json!(app);
        }
        if let Some(url) = url {
            body["url"] = json!(url);
        }
        let opened = control_body(home, &route, "computer-use/open", &body);
        let _ = control_body(home, &route, "computer-use/end-session", &json!({"sessionId": sid}));
        opened
    })();
    match result {
        Ok(body) => {
            append(home, "opened.jsonl", &json!({"success": true, "body": body, "error": null}).to_string());
            format!("Opened {}.", body["name"].as_str().unwrap_or("it"))
        }
        Err(e) => {
            append(home, "opened.jsonl", &json!({"success": false, "body": null, "error": e}).to_string());
            format!("Failed: {e}")
        }
    }
}

fn reply_to(home: &Path, text: &str) -> String {
    let lower = text.trim().trim_end_matches('.').to_lowercase();
    if let Some(rest) = lower.strip_prefix("turn off ") {
        let name = rest.strip_prefix("the ").unwrap_or(rest).trim();
        return match control(home, name, "power/turn-off") {
            Ok(()) => format!("Done: {name} is off."),
            Err(e) => format!("Failed: {e}"),
        };
    }
    if lower.starts_with("open ") {
        return open_app(home, text.trim().trim_end_matches('.')[5..].trim());
    }
    format!("You said: {}", text.trim())
}

/// The SDP answer to a realtime start, and the fake peer when the offer was
/// a real one.
fn answer_call(home: &Path, params: &Value) -> (String, Option<FakePeer>) {
    let offer = params.pointer("/transport/sdp").and_then(Value::as_str).unwrap_or_default();
    // GPT-Live (`v3`) or the Realtime API (`v2`): each has its own events.
    let script = if params["version"] == "v2" {
        realtime::barge_in_script()
    } else if let Ok(words) = std::fs::read_to_string(home.join("fake-long-reply")) {
        if words.trim().is_empty() { realtime::live_long_script() } else { realtime::live_reply_script(words.trim()) }
    } else {
        realtime::live_script()
    };
    match FakePeer::answer(offer, script, &home.join(realtime::RECEIVED_FILE)) {
        Ok((answer, call)) => (answer, Some(call)),
        Err(_) => ("v=0 fake-answer".to_owned(), None),
    }
}

/// Appends one line to a file in the Codex home.
fn append(home: &Path, file: &str, line: &str) {
    if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(home.join(file)) {
        let _ = writeln!(log, "{line}");
    }
}

/// The card a "show" turn asks the client to draw: the kitchen light's
/// status and a button that turns it off.
fn kitchen_card() -> Value {
    json!({"surfaceId": "kitchen", "a2ui": [
        {"version": "1.0", "createSurface": {"surfaceId": "kitchen",
            "catalogId": "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json"}},
        {"version": "1.0", "updateComponents": {"surfaceId": "kitchen", "components": [
            {"id": "root", "component": "Card", "child": "body"},
            {"id": "body", "component": "Column", "children": ["title", "status", "off"]},
            {"id": "title", "component": "Text", "text": "## Kitchen light"},
            {"id": "status", "component": "Text", "text": {"@path": "/light/status"}},
            {"id": "off", "component": "Button", "variant": "primary", "child": "off-label",
                "action": {"event": {"name": "turn-off", "context": {"device": "kitchen", "message": "power/turn-off"}}}},
            {"id": "off-label", "component": "Text", "text": "Turn off"},
        ]}},
        {"version": "1.0", "updateDataModel": {"surfaceId": "kitchen", "path": "/light", "value": {"status": "On"}}},
    ]})
}

/// A click's turn, "Screen action <name> on surface <id>. Context: <json>.
/// Screen data: <json>": runs the `control` call its context names.
fn screen_action(home: &Path, text: &str) -> String {
    let context = text
        .split_once(" Context: ")
        .and_then(|(_, rest)| rest.split_once(". Screen data:"))
        .and_then(|(json, _)| serde_json::from_str::<Value>(json).ok());
    let field = |key: &str| context.as_ref().and_then(|c| c.get(key)).and_then(Value::as_str).map(str::to_owned);
    match (field("device"), field("message")) {
        (Some(device), Some(message)) => match control(home, &device, &message) {
            Ok(()) => format!("Done: {device} {message}."),
            Err(e) => format!("Failed: {e}"),
        },
        _ => "Nothing to do.".to_owned(),
    }
}

/// Records a `show_surface` answer in `surfaces.jsonl` and says what came
/// back.
fn surface_answered(home: &Path, msg: &Value) -> String {
    let result = msg.get("result").cloned().unwrap_or(Value::Null);
    let text = result.pointer("/contentItems/0/text").and_then(Value::as_str).unwrap_or_default().to_owned();
    let success = result.get("success").and_then(Value::as_bool).unwrap_or(false);
    append(home, "surfaces.jsonl", &json!({"success": success, "text": text}).to_string());
    format!("surface: {text}")
}

/// Asks the client's `camera` tool for a picture, as request `id`.
fn call_camera(out: &mut impl Write, id: &str, thread: &Value, turn: &str) {
    send(
        out,
        &json!({"id": id, "method": "item/tool/call", "params": {"threadId": thread, "turnId": turn, "callId": format!("call-{id}"),
            "tool": "camera", "arguments": {}}}),
    );
}

/// Calls the client's tool `tool` with `arguments`, as request `id`.
fn call_tool(out: &mut impl Write, id: &str, thread: &Value, turn: &str, tool: &str, arguments: &Value) {
    send(
        out,
        &json!({"id": id, "method": "item/tool/call", "params": {"threadId": thread, "turnId": turn, "callId": format!("call-{id}"),
            "tool": tool, "arguments": arguments}}),
    );
}

/// Asks the client's `gesture` tool to show `name`, as request `id`.
fn call_gesture(out: &mut impl Write, id: &str, thread: &Value, turn: &str, name: &str) {
    call_tool(out, id, thread, turn, "gesture", &json!({"name": name}));
}

/// Records an `end_call` answer in `end_call.jsonl` and says what came back.
fn end_call_answered(home: &Path, msg: &Value) -> String {
    let result = msg.get("result").cloned().unwrap_or(Value::Null);
    let success = result.get("success").and_then(Value::as_bool).unwrap_or(false);
    let text = result.pointer("/contentItems/0/text").and_then(Value::as_str).unwrap_or_default();
    append(home, "end_call.jsonl", &json!({"success": success, "text": text}).to_string());
    format!("end_call: {text}")
}

/// Records a `gesture` answer in `gesture.jsonl` and says what came back.
fn gesture_answered(home: &Path, name: &str, msg: &Value) -> String {
    let result = msg.get("result").cloned().unwrap_or(Value::Null);
    let success = result.get("success").and_then(Value::as_bool).unwrap_or(false);
    let text = result.pointer("/contentItems/0/text").and_then(Value::as_str).unwrap_or_default();
    let reason = serde_json::from_str::<Value>(text).ok().and_then(|e| e.pointer("/data/reason")?.as_str().map(str::to_owned));
    append(home, "gesture.jsonl", &json!({"name": name, "success": success, "reason": reason}).to_string());
    match (success, reason) {
        (true, _) => format!("gesture: {name}"),
        (false, Some(reason)) => format!("gesture: {reason}"),
        (false, None) => "gesture: failed".to_owned(),
    }
}

/// Records a `camera` answer in `camera.jsonl` and says what came back.
fn camera_answered(home: &Path, msg: &Value) -> String {
    let result = msg.get("result").cloned().unwrap_or(Value::Null);
    let items = result.get("contentItems").and_then(Value::as_array).cloned().unwrap_or_default();
    let image = items.iter().find_map(|i| i.get("imageUrl").and_then(Value::as_str)).and_then(|url| {
        let (head, data) = url.strip_prefix("data:")?.split_once(";base64,")?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
        Some(json!({"mime": head, "bytes": bytes.len(), "jpeg": bytes.starts_with(&[0xFF, 0xD8, 0xFF])}))
    });
    let reason = items
        .iter()
        .filter_map(|i| i.get("text").and_then(Value::as_str))
        .find_map(|t| serde_json::from_str::<Value>(t).ok()?.pointer("/data/reason")?.as_str().map(str::to_owned));
    let success = result.get("success").and_then(Value::as_bool).unwrap_or(false);
    let record = json!({"success": success, "image": image, "reason": reason});
    append(home, "camera.jsonl", &record.to_string());
    match (&image, &reason) {
        (Some(image), _) => format!("camera: a picture of {} bytes", image["bytes"]),
        (None, Some(reason)) => format!("camera: {reason}"),
        (None, None) => "camera: nothing".to_owned(),
    }
}

/// Calls the client's tool `tool` [`realtime::script::GESTURE_MS`] into
/// the call's script, from its own thread (stdout is shared; each
/// message is one locked write).
fn tool_in_call(
    opened: std::sync::Arc<std::sync::OnceLock<std::time::Instant>>,
    id: String,
    thread: Value,
    tool: &'static str,
    arguments: Value,
) {
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let at = loop {
            if let Some(opened) = opened.get() {
                break *opened + std::time::Duration::from_millis(realtime::script::GESTURE_MS);
            }
            if std::time::Instant::now() > deadline {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        std::thread::sleep(at.saturating_duration_since(std::time::Instant::now()));
        call_tool(&mut std::io::stdout(), &id, &thread, "turn-call", tool, &arguments);
    });
}

/// The voice calls: the current one's fake realtime peer, held until it is
/// hung up (dropped), which call is the current one (a dropped call's
/// thread checks it), the threads with a call up, and the threads a drop
/// left needing history recovery.
#[derive(Clone, Default)]
struct Calls {
    peer: Arc<Mutex<Option<FakePeer>>>,
    current: Arc<AtomicU64>,
    up: Arc<Mutex<HashSet<String>>>,
    spoiled: Arc<Mutex<HashSet<String>>>,
}

/// Loses call `this_call` `ms` after its answer, from its own thread, as
/// Codex does when its realtime connection is reset: the peer hangs up and
/// `thread/realtime/closed` follows, unasked. Nothing when the call was
/// stopped or replaced before then.
fn drop_call(calls: Calls, this_call: u64, thread: Value, ms: u64) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(ms));
        let mut held = calls.peer.lock().unwrap_or_else(PoisonError::into_inner);
        if calls.current.load(Ordering::SeqCst) != this_call {
            return;
        }
        *held = None;
        drop(held);
        let home = codex_home();
        if let Some(t) = thread.as_str() {
            let mut up = calls.up.lock().unwrap_or_else(PoisonError::into_inner);
            up.remove(t);
            if home.join("fake-call-drop-recovery").exists() {
                calls.spoiled.lock().unwrap_or_else(PoisonError::into_inner).insert(t.to_owned());
            }
        }
        append(&home, "calls.log", "dropped");
        let params = json!({"threadId": thread, "reason": "transport_closed"});
        send(&mut std::io::stdout(), &json!({"method": "thread/realtime/closed", "params": params}));
    });
}

/// Passes `lines` (`role: words`) on as the call's transcript,
/// [`realtime::script::GESTURE_MS`] into the call's script, from its own
/// thread, as [`tool_in_call`] does.
fn transcript_in_call(opened: std::sync::Arc<std::sync::OnceLock<std::time::Instant>>, thread: Value, lines: String) {
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let at = loop {
            if let Some(opened) = opened.get() {
                break *opened + std::time::Duration::from_millis(realtime::script::GESTURE_MS);
            }
            if std::time::Instant::now() > deadline {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        std::thread::sleep(at.saturating_duration_since(std::time::Instant::now()));
        let mut out = std::io::stdout();
        for line in lines.lines() {
            let Some((role, words)) = line.split_once(": ") else { continue };
            for delta in words.split_inclusive(' ') {
                let params = json!({"threadId": thread, "role": role, "delta": delta});
                send(&mut out, &json!({"method": "thread/realtime/transcript/delta", "params": params}));
            }
            let params = json!({"threadId": thread, "role": role, "text": words});
            send(&mut out, &json!({"method": "thread/realtime/transcript/done", "params": params}));
        }
    });
}

/// Whether this `method` request goes unanswered (`fake-hang-thread-start`,
/// `fake-hang-initialize`). If so, a child of this process is started, and
/// both are recorded.
fn hang(home: &Path, method: &str) -> bool {
    let file = match method {
        "thread/start" => home.join("fake-hang-thread-start"),
        "initialize" => home.join("fake-hang-initialize"),
        _ => return false,
    };
    let left: u32 = std::fs::read_to_string(&file).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
    if left == 0 {
        return false;
    }
    let _ = std::fs::write(&file, (left - 1).to_string());
    let child = std::env::current_exe()
        .ok()
        .and_then(|exe| Command::new(exe).arg("idle").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok());
    let child = child.map_or_else(|| "none".to_owned(), |c| c.id().to_string());
    append(home, "hung.log", &format!("{} {child}", std::process::id()));
    true
}

#[allow(clippy::too_many_lines)] // one scripted Codex, read top to bottom
fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("codex-cli 0.0.0-portos");
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("idle") {
        std::thread::sleep(std::time::Duration::from_mins(1));
        return;
    }
    if std::env::args().nth(1).as_deref() != Some("app-server") {
        eprintln!("usage: portos-fake-codex app-server");
        std::process::exit(2);
    }
    let home = codex_home();
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    let mut threads = 0u32;
    let mut turns = 0u32;
    // A "hold" turn waiting for `turn/interrupt`: its thread and id.
    let mut held: Option<(Value, String)> = None;
    let voice_calls = Calls::default();
    // Each thread's `dynamicTools` names.
    let mut tools: HashMap<String, Vec<String>> = HashMap::new();
    // `camera` calls waiting for the client: request id -> the "look" turn
    // to finish with the answer (thread, turn), if any.
    let mut looks: HashMap<String, Option<(Value, String)>> = HashMap::new();
    // `gesture` calls waiting for the client: request id -> the name, and
    // the "gesture" turn to finish with the answer, if any.
    let mut gestures: HashMap<String, (String, Option<(Value, String)>)> = HashMap::new();
    // `show_surface` calls waiting for the client: request id -> the "show"
    // turn to finish with the answer (thread, turn).
    let mut shows: HashMap<String, (Value, String)> = HashMap::new();
    // `end_call` calls waiting for the client: request id -> the "end_call"
    // turn to finish with the answer, if any.
    let mut ends: HashMap<String, Option<(Value, String)>> = HashMap::new();
    let mut asked = 0u32;
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        // The client's answer to one of our requests.
        let answer = if msg.get("method").is_none()
            && let Some(id) = msg.get("id").and_then(Value::as_str)
        {
            if let Some(turn) = looks.remove(id) {
                Some((camera_answered(&home, &msg), turn))
            } else if let Some((name, turn)) = gestures.remove(id) {
                Some((gesture_answered(&home, &name, &msg), turn))
            } else if let Some(turn) = ends.remove(id) {
                Some((end_call_answered(&home, &msg), turn))
            } else {
                shows.remove(id).map(|turn| (surface_answered(&home, &msg), Some(turn)))
            }
        } else {
            None
        };
        if let Some((said, turn)) = answer {
            if let Some((thread, turn)) = turn {
                send(
                    &mut out,
                    &json!({"method": "item/completed", "params": {"threadId": thread, "turnId": turn, "completedAtMs": 0,
                    "item": {"type": "agentMessage", "id": "m1", "text": said}}}),
                );
                send(
                    &mut out,
                    &json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "completed"}}}),
                );
            }
            continue;
        }
        let (Some(id), Some(method)) = (msg.get("id").cloned(), msg.get("method").and_then(Value::as_str)) else { continue };
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let thread = params.get("threadId").cloned().unwrap_or(Value::Null);
        append(&home, "requests.log", &format!("{} {method}", std::process::id()));
        if hang(&home, method) {
            continue;
        }
        match method {
            "initialize" => {
                let delay = std::fs::read_to_string(home.join("fake-initialize-delay-ms")).ok().and_then(|t| t.trim().parse().ok());
                std::thread::sleep(std::time::Duration::from_millis(delay.unwrap_or(0)));
                send(&mut out, &json!({"id": id, "result": {"userAgent": "portos-fake-codex/0"}}));
            }
            "account/read" => {
                let account = if home.join("fake-signed-out").exists() { Value::Null } else { json!({"type": "apiKey"}) };
                send(&mut out, &json!({"id": id, "result": {"account": account, "requiresOpenaiAuth": true}}));
            }
            "account/login/start" => {
                let reply = json!({"id": id, "result": {"type": "chatgptDeviceCode", "loginId": "login-1",
                    "verificationUrl": "https://auth.example.test/device", "userCode": "FAKE-CODE"}});
                let completed = json!({"method": "account/login/completed", "params": {"loginId": "login-1", "success": true}});
                let _ = std::fs::remove_file(home.join("fake-signed-out"));
                // `fake-login-early`: the completion comes before the reply.
                if home.join("fake-login-early").exists() {
                    send(&mut out, &completed);
                    send(&mut out, &reply);
                } else {
                    send(&mut out, &reply);
                    send(&mut out, &completed);
                }
            }
            // The account's models, as Codex lists them: `fake-models.json`
            // when the test writes one.
            "model/list" => {
                let data = std::fs::read_to_string(home.join("fake-models.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or_else(
                    || json!([{"model": "gpt-hidden", "hidden": true, "isDefault": false}, {"model": "gpt-listed-default", "hidden": false, "isDefault": true}]),
                );
                send(&mut out, &json!({"id": id, "result": {"data": data}}));
            }
            "thread/start" => {
                threads += 1;
                let thread = format!("thread-{threads}");
                let names: Vec<String> = params
                    .get("dynamicTools")
                    .and_then(Value::as_array)
                    .map_or_else(Vec::new, |a| a.iter().filter_map(|t| t.get("name")?.as_str().map(str::to_owned)).collect());
                append(
                    &home,
                    "threads.log",
                    &format!("{thread} tools: {}", if names.is_empty() { "none".to_owned() } else { names.join(",") }),
                );
                tools.insert(thread.clone(), names);
                append(&home, "thread-models.log", params.get("model").and_then(Value::as_str).unwrap_or("none"));
                send(&mut out, &json!({"id": id, "result": {"thread": {"id": thread}}}));
            }
            "turn/start" => {
                turns += 1;
                let turn = format!("turn-{turns}");
                send(&mut out, &json!({"id": id, "result": {"turn": {"id": turn, "status": "inProgress"}}}));
                send(
                    &mut out,
                    &json!({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": turn, "status": "inProgress"}}}),
                );
                let text = params.pointer("/input/0/text").and_then(Value::as_str).unwrap_or_default().to_owned();
                if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(home.join("turns.log")) {
                    let _ = writeln!(log, "{text}");
                }
                if text.starts_with("hold") {
                    held = Some((thread, turn));
                    continue;
                }
                if text.starts_with("look") {
                    asked += 1;
                    let ask = format!("camera-{asked}");
                    call_camera(&mut out, &ask, &thread, &turn);
                    looks.insert(ask, Some((thread, turn)));
                    continue;
                }
                if let Some(name) = text.strip_prefix("gesture ") {
                    asked += 1;
                    let ask = format!("gesture-{asked}");
                    call_gesture(&mut out, &ask, &thread, &turn, name.trim());
                    gestures.insert(ask, (name.trim().to_owned(), Some((thread, turn))));
                    continue;
                }
                if text.trim() == "end_call" {
                    asked += 1;
                    let ask = format!("end-call-{asked}");
                    call_tool(&mut out, &ask, &thread, &turn, "end_call", &json!({}));
                    ends.insert(ask, Some((thread, turn)));
                    continue;
                }
                if text.starts_with("show") {
                    asked += 1;
                    let ask = format!("surface-{asked}");
                    send(
                        &mut out,
                        &json!({"id": ask, "method": "item/tool/call", "params": {"threadId": thread, "turnId": turn,
                            "callId": format!("call-{ask}"), "tool": "show_surface", "arguments": kitchen_card()}}),
                    );
                    shows.insert(ask, (thread, turn));
                    continue;
                }
                let reply = if text.starts_with("Screen action ") { screen_action(&home, &text) } else { reply_to(&home, &text) };
                send(
                    &mut out,
                    &json!({"method": "item/agentMessage/delta",
                    "params": {"threadId": thread, "turnId": turn, "itemId": "m1", "delta": reply}}),
                );
                send(
                    &mut out,
                    &json!({"method": "item/completed", "params": {"threadId": thread, "turnId": turn, "completedAtMs": 0,
                    "item": {"type": "agentMessage", "id": "m1", "text": reply}}}),
                );
                send(
                    &mut out,
                    &json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "completed"}}}),
                );
            }
            "thread/inject_items" => {
                send(&mut out, &json!({"id": id, "result": {}}));
                let texts: Vec<String> = params["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|item| item.pointer("/content/0/text").and_then(Value::as_str).map(str::to_owned))
                    .collect();
                for text in &texts {
                    append(&home, "injected.log", text);
                }
                if let Some((thread, turn)) = held.take() {
                    let said = format!("Heard: {}", texts.join(" "));
                    send(
                        &mut out,
                        &json!({"method": "item/completed", "params": {"threadId": thread, "turnId": turn, "completedAtMs": 0,
                        "item": {"type": "agentMessage", "id": "m1", "text": said}}}),
                    );
                    send(
                        &mut out,
                        &json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "completed"}}}),
                    );
                }
            }
            "turn/interrupt" => {
                send(&mut out, &json!({"id": id, "result": {}}));
                if let Some((thread, turn)) = held.take() {
                    if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(home.join("turns.log")) {
                        let _ = writeln!(log, "interrupted {turn}");
                    }
                    send(
                        &mut out,
                        &json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "interrupted"}}}),
                    );
                }
            }
            "thread/realtime/start" => {
                let voice = params["voice"].as_str().unwrap_or("none");
                append(&home, "calls.log", &format!("{} voice: {voice}", params["version"].as_str().unwrap_or("?")));
                // What the call starts GPT-Live with (not the SDP).
                let mut start = json!({
                    "version": params["version"],
                    "initialItems": params["initialItems"],
                    "codexResponseHandoffMode": params["codexResponseHandoffMode"],
                });
                if !params["clientManagedHandoffs"].is_null() {
                    start["clientManagedHandoffs"] = params["clientManagedHandoffs"].clone();
                }
                append(&home, "realtime.jsonl", &start.to_string());
                send(&mut out, &json!({"id": id, "result": {}}));
                if params["version"] == "v2" && home.join("fake-stock").exists() {
                    send(&mut out, &json!({"method": "thread/realtime/started", "params": {"threadId": thread}}));
                    let message = "invalid request: AVAS realtime calls require realtime v1 or v3";
                    send(&mut out, &json!({"method": "thread/realtime/error", "params": {"threadId": thread, "message": message}}));
                    continue;
                }
                let key = thread.as_str().unwrap_or_default().to_owned();
                if voice_calls.spoiled.lock().unwrap_or_else(PoisonError::into_inner).contains(&key) {
                    let message = "realtime history recovery required; reload the thread before continuing";
                    send(&mut out, &json!({"method": "thread/realtime/error", "params": {"threadId": thread, "message": message}}));
                    continue;
                }
                // One call at a time: a new one hangs the last up, and a
                // call still up on this thread is closed first.
                let this_call = voice_calls.current.fetch_add(1, Ordering::SeqCst) + 1;
                *voice_calls.peer.lock().unwrap_or_else(PoisonError::into_inner) = None;
                if voice_calls.up.lock().unwrap_or_else(PoisonError::into_inner).remove(&key) {
                    let params = json!({"threadId": thread, "reason": "transport_closed"});
                    send(&mut out, &json!({"method": "thread/realtime/closed", "params": params}));
                }
                // A slow answer: before the peer exists, whose ICE would
                // otherwise give up on a page that has not had its answer.
                if let Some(ms) = std::fs::read_to_string(home.join("fake-call-delay-ms")).ok().and_then(|t| t.trim().parse().ok()) {
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                }
                let (sdp, call) = answer_call(&home, &params);
                // Asked to gesture: while the droid speaks, as the agent would.
                if let (Some(peer), Ok(name)) = (&call, std::fs::read_to_string(home.join("fake-gesture-in-call"))) {
                    asked += 1;
                    let ask = format!("gesture-{asked}");
                    gestures.insert(ask.clone(), (name.trim().to_owned(), None));
                    tool_in_call(peer.opened(), ask, thread.clone(), "gesture", json!({"name": name.trim()}));
                }
                // Told goodbye: the agent hangs up, while the droid speaks.
                if let Some(peer) = call.as_ref().filter(|_| home.join("fake-end-call-in-call").exists()) {
                    asked += 1;
                    let ask = format!("end-call-{asked}");
                    ends.insert(ask.clone(), None);
                    tool_in_call(peer.opened(), ask, thread.clone(), "end_call", json!({}));
                }
                if let (Some(peer), Ok(lines)) = (&call, std::fs::read_to_string(home.join("fake-transcript-in-call"))) {
                    transcript_in_call(peer.opened(), thread.clone(), lines);
                }
                *voice_calls.peer.lock().unwrap_or_else(PoisonError::into_inner) = call;
                voice_calls.up.lock().unwrap_or_else(PoisonError::into_inner).insert(key);
                send(&mut out, &json!({"method": "thread/realtime/sdp", "params": {"threadId": thread, "sdp": sdp}}));
                if let Ok(lines) = std::fs::read_to_string(home.join("fake-direct-lines")) {
                    for words in lines.lines().filter(|l| !l.trim().is_empty()) {
                        let params = json!({"threadId": thread, "role": "user", "text": words});
                        send(&mut out, &json!({"method": "thread/realtime/transcript/done", "params": params}));
                    }
                }
                if let Some(ms) = std::fs::read_to_string(home.join("fake-call-drop-ms")).ok().and_then(|t| t.trim().parse().ok()) {
                    drop_call(voice_calls.clone(), this_call, thread.clone(), ms);
                }
                // Asked what it sees: the agent looks.
                let sees = thread.as_str().and_then(|t| tools.get(t)).is_some_and(|names| names.iter().any(|n| n == "camera"));
                if sees {
                    asked += 1;
                    let ask = format!("camera-{asked}");
                    call_camera(&mut out, &ask, &thread, "turn-look");
                    looks.insert(ask, None);
                }
            }
            // Text and speech into the call that is up, as Codex 0.171 takes
            // them; refused on a thread with no call, as Codex refuses them.
            "thread/realtime/appendText" | "thread/realtime/appendSpeech" => {
                let key = thread.as_str().unwrap_or_default();
                if !voice_calls.up.lock().unwrap_or_else(PoisonError::into_inner).contains(key) {
                    let message = "no active realtime conversation";
                    send(&mut out, &json!({"id": id, "error": {"code": -32600, "message": message}}));
                    continue;
                }
                let line = json!({"method": method, "thread": thread, "role": params["role"], "text": params["text"]});
                append(&home, "appended.jsonl", &line.to_string());
                send(&mut out, &json!({"id": id, "result": {}}));
            }
            "thread/realtime/listVoices" if home.join("fake-no-list-voices").exists() => {
                let message = "Invalid request: unknown variant `thread/realtime/listVoices`";
                send(&mut out, &json!({"id": id, "error": {"code": -32600, "message": message}}));
            }
            "thread/realtime/listVoices" => {
                let voices = std::fs::read_to_string(home.join("fake-voices"))
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                    .unwrap_or_else(|| serde_json::from_str(VOICES_0_171).unwrap_or(Value::Null));
                send(&mut out, &json!({"id": id, "result": {"voices": voices}}));
            }
            "thread/realtime/stop" => {
                voice_calls.current.fetch_add(1, Ordering::SeqCst);
                *voice_calls.peer.lock().unwrap_or_else(PoisonError::into_inner) = None;
                let key = thread.as_str().unwrap_or_default();
                voice_calls.up.lock().unwrap_or_else(PoisonError::into_inner).remove(key);
                send(&mut out, &json!({"id": id, "result": {}}));
                if voice_calls.spoiled.lock().unwrap_or_else(PoisonError::into_inner).contains(key) {
                    let params = json!({"threadId": thread, "reason": "history_recovery_required"});
                    send(&mut out, &json!({"method": "thread/realtime/closed", "params": params}));
                } else {
                    send(&mut out, &json!({"method": "thread/realtime/closed", "params": {"threadId": thread}}));
                }
            }
            other => send(&mut out, &json!({"id": id, "error": {"code": -32601, "message": format!("fake codex: no {other}")}})),
        }
    }
}
