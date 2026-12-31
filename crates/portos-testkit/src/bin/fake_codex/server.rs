//! JSON requests, turns, and realtime calls handled by fake Codex.

use std::collections::HashMap;
use std::io::{BufRead as _, Write};
use std::path::PathBuf;
use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use super::{
    Calls, FakePeer, VOICES_0_171, answer_call, append, call_camera, call_gesture, call_tool, camera_answered, drop_call,
    end_call_answered, gesture_answered, hang, kitchen_card, login, reply_to, screen_action, send, surface_answered, tool_in_call,
    transcript_in_call,
};

type Turn = (Value, String);

#[derive(Default)]
struct Server {
    home: PathBuf,
    threads: u32,
    turns: u32,
    logins: u32,
    held: Option<Turn>,
    voice_calls: Calls,
    tools: HashMap<String, Vec<String>>,
    looks: HashMap<String, Option<Turn>>,
    gestures: HashMap<String, (String, Option<Turn>)>,
    shows: HashMap<String, Turn>,
    ends: HashMap<String, Option<Turn>>,
    asked: u32,
}

pub(super) fn run(home: PathBuf) {
    if home.join("fake-secret-diagnostic").exists() {
        use portos_testkit::{FAKE_ACCOUNT_ID, FAKE_SESSION_ID, FAKE_TOKEN};
        let mut stderr = std::io::stderr().lock();
        if writeln!(stderr, "authorization: Bearer {FAKE_TOKEN} chatgpt-account-id: {FAKE_ACCOUNT_ID} session: {FAKE_SESSION_ID}").is_ok() {
            append(&home, "diagnostic-sent.log", "sent");
        }
    }
    let mut server = Server { home, ..Server::default() };
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if let Ok(msg) = serde_json::from_str::<Value>(&line) {
            let lost = std::fs::read_to_string(server.home.join("fake-lose-reply")).unwrap_or_default();
            if let Some((mode, method)) = lost.split_once(' ')
                && msg["method"] == method
            {
                // Execute the request normally, discarding its entire response.
                server.message(&msg, &mut std::io::sink());
                if mode == "disconnect" {
                    break;
                }
                continue;
            }
            server.message(&msg, &mut out);
        }
    }
}

impl Server {
    fn message(&mut self, msg: &Value, out: &mut impl Write) {
        if msg.get("method").is_none() {
            if let Some(id) = msg.get("id").and_then(Value::as_str) {
                self.tool_answer(id, msg, out);
            }
            return;
        }
        let (Some(id), Some(method)) = (msg.get("id"), msg.get("method").and_then(Value::as_str)) else { return };
        let params = &msg["params"];
        let thread = params["threadId"].clone();
        append(&self.home, "requests.log", &format!("{} {method}", std::process::id()));
        if hang(&self.home, method) {
            return;
        }
        if let Ok(text) = std::fs::read_to_string(self.home.join("fake-refusal.json"))
            && let Ok(refusal) = serde_json::from_str::<Value>(&text)
            && refusal["method"] == method
        {
            send(out, &json!({"id":id,"error":refusal["error"]}));
            return;
        }
        match method {
            "initialize" => self.initialize(id, out),
            "account/read" => self.account(id, out),
            "account/rateLimits/read" => self.usage(id, out),
            "account/login/start" => {
                self.logins += 1;
                login::start(&self.home, id.clone(), self.logins, out);
            }
            "model/list" => self.models(id, out),
            "thread/start" => self.start_thread(id, params, out),
            "turn/start" => self.start_turn(id, params, thread, out),
            "thread/inject_items" => self.inject_items(id, params, out),
            "turn/interrupt" => self.interrupt_turn(id, out),
            "thread/realtime/start" => self.start_call(id, params, thread, out),
            "thread/realtime/appendText" | "thread/realtime/appendSpeech" => self.append_to_call(method, id, params, &thread, out),
            "thread/realtime/listVoices" => self.list_voices(id, out),
            "thread/realtime/stop" => self.stop_call(id, &thread, out),
            other => send(out, &json!({"id": id, "error": {"code": -32601, "message": format!("fake codex: no {other}")}})),
        }
    }

    fn tool_answer(&mut self, id: &str, msg: &Value, out: &mut impl Write) {
        let reply = if let Some(turn) = self.looks.remove(id) {
            Some((camera_answered(&self.home, msg), turn))
        } else if let Some((name, turn)) = self.gestures.remove(id) {
            Some((gesture_answered(&self.home, &name, msg), turn))
        } else if let Some(turn) = self.ends.remove(id) {
            Some((end_call_answered(&self.home, msg), turn))
        } else {
            self.shows.remove(id).map(|turn| (surface_answered(&self.home, msg), Some(turn)))
        };
        if let Some((said, Some((thread, turn)))) = reply {
            complete_turn(out, &thread, &turn, &said);
        }
    }

    fn initialize(&self, id: &Value, out: &mut impl Write) {
        let delay = std::fs::read_to_string(self.home.join("fake-initialize-delay-ms")).ok().and_then(|t| t.trim().parse().ok());
        std::thread::sleep(std::time::Duration::from_millis(delay.unwrap_or(0)));
        send(out, &json!({"id": id, "result": {"userAgent": "portos-fake-codex/0"}}));
    }

    fn account(&self, id: &Value, out: &mut impl Write) {
        let account = if self.home.join("fake-signed-out").exists() { Value::Null } else { json!({"type": "apiKey"}) };
        send(out, &json!({"id": id, "result": {"account": account, "requiresOpenaiAuth": true}}));
    }

    fn usage(&self, id: &Value, out: &mut impl Write) {
        if self.home.join("fake-signed-out").exists() || self.home.join("fake-usage-rejected").exists() {
            send(out, &json!({"id":id,"error":{"code":-32000,"message":"sign in"}}));
            return;
        }
        let fixture = |name| std::fs::read_to_string(self.home.join(name)).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok());
        let result = fixture("fake-usage.json").unwrap_or_else(|| {
            json!({"rateLimits":{
                "limitId":"codex","primary":{"usedPercent":23,"windowDurationMins":300,"resetsAt":2_000_000_000},
                "secondary":{"usedPercent":47,"windowDurationMins":10080,"resetsAt":2_000_100_000},
                "credits":{"hasCredits":true,"unlimited":false,"balance":"12.345"}
            }})
        });
        let update = fixture("fake-usage-update.json");
        // The test releases this reply only after the droid has processed
        // the live update. Bound the wait in case the test fails.
        let gate = self.home.join("fake-usage-before-reply.json");
        if let Some(params) = fixture("fake-usage-before-reply.json") {
            send(out, &json!({"method":"account/rateLimits/updated","params":params}));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while gate.exists() && std::time::Instant::now() < deadline {
                std::thread::park_timeout(std::time::Duration::from_millis(10));
            }
        }
        send(out, &json!({"id":id,"result":result}));
        if let Some(params) = update {
            // A single rolling event, followed by the authoritative response
            // from the next read. Never echo a notification on every reread.
            let _ = std::fs::remove_file(self.home.join("fake-usage-update.json"));
            if let Some(next) = fixture("fake-usage-next.json") {
                let _ = std::fs::write(self.home.join("fake-usage.json"), next.to_string());
            }
            send(out, &json!({"method":"account/rateLimits/updated","params":params}));
        }
    }

    fn models(&self, id: &Value, out: &mut impl Write) {
        let data = std::fs::read_to_string(self.home.join("fake-models.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or_else(
            || json!([{"model": "gpt-hidden", "hidden": true, "isDefault": false}, {"model": "gpt-listed-default", "hidden": false, "isDefault": true}]),
        );
        send(out, &json!({"id": id, "result": {"data": data}}));
    }

    fn start_thread(&mut self, id: &Value, params: &Value, out: &mut impl Write) {
        self.threads += 1;
        let thread = format!("thread-{}", self.threads);
        let names: Vec<String> = params
            .get("dynamicTools")
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |a| a.iter().filter_map(|t| t.get("name")?.as_str().map(str::to_owned)).collect());
        append(
            &self.home,
            "threads.log",
            &format!("{thread} tools: {}", if names.is_empty() { "none".to_owned() } else { names.join(",") }),
        );
        let gate = self.home.join("fake-wait-thread-start");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while gate.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        self.tools.insert(thread.clone(), names);
        append(&self.home, "thread-models.log", params.get("model").and_then(Value::as_str).unwrap_or("none"));
        send(out, &json!({"id": id, "result": {"thread": {"id": thread}}}));
    }

    fn start_turn(&mut self, id: &Value, params: &Value, thread: Value, out: &mut impl Write) {
        self.turns += 1;
        let turn = format!("turn-{}", self.turns);
        send(out, &json!({"id": id, "result": {"turn": {"id": turn, "status": "inProgress"}}}));
        send(out, &json!({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": turn, "status": "inProgress"}}}));
        let text = params.pointer("/input/0/text").and_then(Value::as_str).unwrap_or_default().to_owned();
        if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(self.home.join("turns.log")) {
            let _ = writeln!(log, "{text}");
        }
        if self.script_turn_tools(out, &thread, &turn, &text) {
            return;
        }
        let reply = if text.starts_with("Screen action ") { screen_action(&self.home, &text) } else { reply_to(&self.home, &text) };
        send(
            out,
            &json!({"method": "item/agentMessage/delta",
            "params": {"threadId": thread, "turnId": turn, "itemId": "m1", "delta": reply}}),
        );
        complete_turn(out, &thread, &turn, &reply);
    }

    fn script_turn_tools(&mut self, out: &mut impl Write, thread: &Value, turn: &str, text: &str) -> bool {
        if text.starts_with("hold") {
            self.held = Some((thread.clone(), turn.to_owned()));
            if self.home.join("fake-close-held-call").exists() {
                let params = json!({"threadId": thread, "reason": "transport_closed"});
                send(out, &json!({"method": "thread/realtime/closed", "params": params}));
            }
            return true;
        }
        if text.starts_with("look") {
            self.asked += 1;
            let ask = format!("camera-{}", self.asked);
            call_camera(out, &ask, thread, turn);
            self.looks.insert(ask, Some((thread.clone(), turn.to_owned())));
            return true;
        }
        if let Some(name) = text.strip_prefix("gesture ") {
            self.asked += 1;
            let ask = format!("gesture-{}", self.asked);
            call_gesture(out, &ask, thread, turn, name.trim());
            self.gestures.insert(ask, (name.trim().to_owned(), Some((thread.clone(), turn.to_owned()))));
            return true;
        }
        if text.trim() == "end_call" {
            self.asked += 1;
            let ask = format!("end-call-{}", self.asked);
            call_tool(out, &ask, thread, turn, "end_call", &json!({}));
            self.ends.insert(ask, Some((thread.clone(), turn.to_owned())));
            return true;
        }
        if text.starts_with("show") {
            self.asked += 1;
            let ask = format!("surface-{}", self.asked);
            send(
                out,
                &json!({"id": ask, "method": "item/tool/call", "params": {"threadId": thread, "turnId": turn,
                    "callId": format!("call-{ask}"), "tool": "show_surface", "arguments": kitchen_card()}}),
            );
            self.shows.insert(ask, (thread.clone(), turn.to_owned()));
            return true;
        }

        false
    }

    fn inject_items(&mut self, id: &Value, params: &Value, out: &mut impl Write) {
        send(out, &json!({"id": id, "result": {}}));
        let texts: Vec<_> =
            params["items"].as_array().into_iter().flatten().filter_map(|item| item.pointer("/content/0/text")?.as_str()).collect();
        for text in &texts {
            append(&self.home, "injected.log", text);
        }
        if let Some((thread, turn)) = self.held.take() {
            complete_turn(out, &thread, &turn, &format!("Heard: {}", texts.join(" ")));
        }
    }

    fn interrupt_turn(&mut self, id: &Value, out: &mut impl Write) {
        send(out, &json!({"id": id, "result": {}}));
        if let Some((thread, turn)) = self.held.take() {
            if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(self.home.join("turns.log")) {
                let _ = writeln!(log, "interrupted {turn}");
            }
            send(out, &json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "interrupted"}}}));
        }
    }

    fn start_call(&mut self, id: &Value, params: &Value, thread: Value, out: &mut impl Write) {
        let voice = params["voice"].as_str().unwrap_or("none");
        append(&self.home, "calls.log", &format!("{} voice: {voice}", params["version"].as_str().unwrap_or("?")));
        // What the call starts GPT-Live with (not the SDP).
        let mut start = json!({
            "version": params["version"],
            "initialItems": params["initialItems"],
            "codexResponseHandoffMode": params["codexResponseHandoffMode"],
        });
        if !params["clientManagedHandoffs"].is_null() {
            start["clientManagedHandoffs"] = params["clientManagedHandoffs"].clone();
        }
        append(&self.home, "realtime.jsonl", &start.to_string());
        send(out, &json!({"id": id, "result": {}}));
        if params["version"] == "v2" && self.home.join("fake-stock").exists() {
            send(out, &json!({"method": "thread/realtime/started", "params": {"threadId": thread}}));
            let message = "invalid request: AVAS realtime calls require realtime v1 or v3";
            send(out, &json!({"method": "thread/realtime/error", "params": {"threadId": thread, "message": message}}));
            return;
        }
        let key = thread.as_str().unwrap_or_default().to_owned();
        if self.voice_calls.spoiled.lock().unwrap_or_else(PoisonError::into_inner).contains(&key) {
            let message = "realtime history recovery required; reload the thread before continuing";
            send(out, &json!({"method": "thread/realtime/error", "params": {"threadId": thread, "message": message}}));
            return;
        }
        // One call at a time: a new one hangs the last up, and a
        // call still up on this thread is closed first.
        let this_call = self.voice_calls.current.fetch_add(1, Ordering::SeqCst) + 1;
        *self.voice_calls.peer.lock().unwrap_or_else(PoisonError::into_inner) = None;
        if self.voice_calls.up.lock().unwrap_or_else(PoisonError::into_inner).remove(&key) {
            let params = json!({"threadId": thread, "reason": "transport_closed"});
            send(out, &json!({"method": "thread/realtime/closed", "params": params}));
        }
        // A slow answer: before the peer exists, whose ICE would
        // otherwise give up on a page that has not had its answer.
        if let Some(ms) = std::fs::read_to_string(self.home.join("fake-call-delay-ms")).ok().and_then(|t| t.trim().parse().ok()) {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        let (sdp, call) = answer_call(&self.home, params);
        self.script_call_tools(call.as_ref(), &thread);
        *self.voice_calls.peer.lock().unwrap_or_else(PoisonError::into_inner) = call;
        self.voice_calls.up.lock().unwrap_or_else(PoisonError::into_inner).insert(key);
        send(out, &json!({"method": "thread/realtime/sdp", "params": {"threadId": thread, "sdp": sdp}}));
        self.direct_lines(&thread, out);
        if let Some(ms) = std::fs::read_to_string(self.home.join("fake-call-drop-ms")).ok().and_then(|t| t.trim().parse().ok()) {
            drop_call(self.voice_calls.clone(), this_call, thread.clone(), ms);
        }
        // Asked what it sees: the agent self.looks.
        let sees = thread.as_str().and_then(|t| self.tools.get(t)).is_some_and(|names| names.iter().any(|n| n == "camera"));
        if sees {
            self.asked += 1;
            let ask = format!("camera-{}", self.asked);
            call_camera(out, &ask, &thread, "turn-look");
            self.looks.insert(ask, None);
        }
    }

    fn direct_lines(&mut self, thread: &Value, out: &mut impl Write) {
        if self.home.join("fake-late-answer").exists()
            && let Some((old, turn)) = self.held.take()
        {
            // Deliver the first call's answer only after the second call is up.
            complete_turn(out, &old, &turn, "late answer");
            let params = json!({"threadId": old, "role": "user", "text": "late transcript"});
            send(out, &json!({"method": "thread/realtime/transcript/done", "params": params}));
            send(out, &json!({"method": "thread/realtime/closed", "params": {"threadId": old}}));
            send(out, &json!({"method": "turn/started", "params": {"threadId": old, "turn": {"id": "unrelated"}}}));
        }
        if let Ok(lines) = std::fs::read_to_string(self.home.join("fake-direct-lines")) {
            for (index, words) in lines.lines().filter(|l| !l.trim().is_empty()).enumerate() {
                if index == 1 {
                    // Let a test start a blocked job before the next utterance.
                    let gate = self.home.join("fake-wait-direct-after-first");
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    while gate.exists() && std::time::Instant::now() < deadline {
                        std::thread::park_timeout(std::time::Duration::from_millis(10));
                    }
                }
                if words.starts_with("<realtime_delegation>") {
                    self.turns += 1;
                    let turn = format!("handoff-{}", self.turns);
                    send(out, &json!({"method":"turn/started","params":{"threadId":thread,"turn":{"id":turn,"status":"inProgress"}}}));
                    let item = json!({"type":"userMessage","content":[{"type":"text","text":words}]});
                    send(out, &json!({"method":"item/started","params":{"threadId":thread,"turnId":turn,"item":item}}));
                    self.held = Some((thread.clone(), turn));
                    continue;
                }
                let params = json!({"threadId": thread, "role": "user", "text": words});
                send(out, &json!({"method": "thread/realtime/transcript/done", "params": params}));
            }
        }
    }

    fn script_call_tools(&mut self, call: Option<&FakePeer>, thread: &Value) {
        // Asked to gesture: while the droid speaks, as the agent would.
        if let (Some(peer), Ok(name)) = (call, std::fs::read_to_string(self.home.join("fake-gesture-in-call"))) {
            self.asked += 1;
            let ask = format!("gesture-{}", self.asked);
            self.gestures.insert(ask.clone(), (name.trim().to_owned(), None));
            tool_in_call(peer.opened(), ask, thread.clone(), "gesture", json!({"name": name.trim()}));
        }
        // Told goodbye: the agent hangs up, while the droid speaks.
        if let Some(peer) = call.filter(|_| self.home.join("fake-end-call-in-call").exists()) {
            self.asked += 1;
            let ask = format!("end-call-{}", self.asked);
            self.ends.insert(ask.clone(), None);
            tool_in_call(peer.opened(), ask, thread.clone(), "end_call", json!({}));
        }
        if let (Some(peer), Ok(lines)) = (call, std::fs::read_to_string(self.home.join("fake-transcript-in-call"))) {
            transcript_in_call(peer.opened(), thread.clone(), lines);
        }
    }

    fn append_to_call(&self, method: &str, id: &Value, params: &Value, thread: &Value, out: &mut impl Write) {
        let key = thread.as_str().unwrap_or_default();
        if !self.voice_calls.up.lock().unwrap_or_else(PoisonError::into_inner).contains(key) {
            let message = "no active realtime conversation";
            send(out, &json!({"id": id, "error": {"code": -32600, "message": message}}));
            return;
        }
        let line = json!({"method": method, "thread": thread, "role": params["role"], "text": params["text"]});
        append(&self.home, "appended.jsonl", &line.to_string());
        send(out, &json!({"id": id, "result": {}}));
    }

    fn list_voices(&self, id: &Value, out: &mut impl Write) {
        if self.home.join("fake-no-list-voices").exists() {
            let message = "Invalid request: unknown variant `thread/realtime/listVoices`";
            send(out, &json!({"id": id, "error": {"code": -32600, "message": message}}));
            return;
        }
        let voices = std::fs::read_to_string(self.home.join("fake-voices"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .unwrap_or_else(|| serde_json::from_str(VOICES_0_171).unwrap_or(Value::Null));
        send(out, &json!({"id": id, "result": {"voices": voices}}));
    }

    fn stop_call(&mut self, id: &Value, thread: &Value, out: &mut impl Write) {
        self.voice_calls.current.fetch_add(1, Ordering::SeqCst);
        *self.voice_calls.peer.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let key = thread.as_str().unwrap_or_default();
        self.voice_calls.up.lock().unwrap_or_else(PoisonError::into_inner).remove(key);
        send(out, &json!({"id": id, "result": {}}));
        if self.voice_calls.spoiled.lock().unwrap_or_else(PoisonError::into_inner).contains(key) {
            let params = json!({"threadId": thread, "reason": "history_recovery_required"});
            send(out, &json!({"method": "thread/realtime/closed", "params": params}));
        } else {
            send(out, &json!({"method": "thread/realtime/closed", "params": {"threadId": thread}}));
        }
    }
}

fn complete_turn(out: &mut impl Write, thread: &Value, turn: &str, text: &str) {
    send(
        out,
        &json!({"method": "item/completed", "params": {"threadId": thread, "turnId": turn, "completedAtMs": 0,
        "item": {"type": "agentMessage", "id": "m1", "text": text}}}),
    );
    send(out, &json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "completed"}}}));
}
