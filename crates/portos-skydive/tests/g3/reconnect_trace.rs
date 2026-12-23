//! M5 keeps the first leg as metadata so G0 sees just one handshake per recording.
//! Only known event shapes cross the boundary. The shared G3 recorder scrubs and
//! numbers IDs, but is not by itself a filter for text, opaque items or server errors.

use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use portos_skydive_session::edge::transport::tap::{self, Dir, Tapped};
use portos_skydive_transport::{Secret, SessionInit};
use serde_json::{Value, json};

use crate::g3::{Recorder, TAP_CAP};

pub(crate) struct Trace {
    rx: Receiver<Tapped>,
    rec: Recorder,
    resumed_history: Option<Secret>,
}

impl Drop for Trace {
    fn drop(&mut self) {
        tap::remove();
    }
}

impl Trace {
    pub(crate) fn start() -> Self {
        Self { rx: tap::install_wire(TAP_CAP), rec: Recorder::starting(Instant::now()), resumed_history: None }
    }

    pub(crate) fn meta(&mut self, msg: Value) {
        self.meta_at(Instant::now(), msg);
    }

    pub(crate) fn meta_at(&mut self, at: Instant, msg: Value) {
        self.push(at, Dir::Observation, &msg);
    }

    fn push(&mut self, at: Instant, dir: Dir, msg: &Value) {
        self.rec.push(Tapped { at, dir, text: msg.to_string() });
        if dir == Dir::Observation {
            self.rec.lines.last_mut().unwrap()["signal"] = json!("client_meta");
        }
    }

    pub(crate) fn offer(&mut self, init: &SessionInit) {
        self.resumed_history = init.history.resume.then(|| Secret::new(init.history.id.clone()));
        self.meta(json!({"type":"probe.offer", "history":{"id":init.history.id, "number":init.history.number,
            "resume":init.history.resume, "remaining_items":init.history.remaining_items},
            "revision":init.state_snapshot["revision"].as_u64(), "instant_connect":init.instant_connect}));
    }

    pub(crate) fn drain(&mut self) {
        while let Ok(t) = self.rx.try_recv() {
            self.take(t);
        }
    }

    pub(crate) fn poll(&mut self, deadline: Instant) {
        let left = deadline.saturating_duration_since(Instant::now());
        if let Ok(t) = self.rx.recv_timeout(left.min(Duration::from_millis(10))) {
            self.take(t);
        }
    }

    pub(crate) fn has(&self, kind: &str) -> bool {
        self.rec.lines.iter().any(|l| l["type"] == kind)
    }

    /// Match the prompt receipt and the press result independently. An early
    /// save (or its delayed acknowledgement) cannot finish the submitted task.
    pub(crate) fn completed_turn(&self) -> bool {
        let lines = &self.rec.lines;
        let Some(at) = lines.iter().position(|l| l["type"] == "initial.turn") else { return false };
        let id = &lines[at]["data"]["event_id"];
        let after = &lines[at + 1..];
        if !id.is_string() || !after.iter().any(|l| l["type"] == "initial.accepted" && l["data"]["client_event_id"] == *id) {
            return false;
        }
        let Some(command) = after.iter().position(|l| l["type"] == "initial.press") else { return false };
        let press = &after[command]["data"]["command_id"];
        let sent = &after[command + 1..];
        let Some(result) = sent.iter().position(|l| l["type"] == "initial.results" && l["data"]["command_id"] == *press) else {
            return false;
        };
        let later = &sent[result + 1..];
        later.iter().enumerate().any(|(i, done)| {
            done["type"] == "initial.done"
                && done["data"]["submission_id"] == *id
                && later[i + 1..]
                    .iter()
                    .any(|ack| ack["type"] == "initial.committed" && ack["data"]["update_id"] == done["data"]["update_id"])
        })
    }

    pub(crate) fn jsonl(&self) -> String {
        assert_eq!(tap::dropped(), 0, "incomplete probe trace");
        self.rec.jsonl()
    }

    fn take(&mut self, t: Tapped) {
        let Ok(v) = serde_json::from_str::<Value>(&t.text) else { return };
        let kind = v["type"].as_str().unwrap_or_default();
        let meta = Dir::Observation;
        let (dir, mut msg) = match (self.resumed_history.is_some(), t.dir, kind) {
            (false, Dir::In, "session.created") => (meta, json!({"type":"initial.created"})),
            (false, Dir::Out, "input.text.append") => (meta, json!({"type":"initial.turn"})),
            (false, Dir::In, "input.accepted") if v.get("submission_id").is_none_or(|id| id == &v["client_event_id"]) => {
                (meta, json!({"type":"initial.accepted","client_event_id":v["client_event_id"].as_str()}))
            }
            (false, Dir::In, "computer.commands") => {
                let Some(press) = v["updates"].as_array().and_then(|updates| {
                    updates.iter().find(|u| {
                        u["op"] == "ready"
                            && u["command"]["type"] == "computer.press"
                            && (u["command"]["character"] == "a" || u["command"]["key"] == "a")
                    })
                }) else {
                    return;
                };
                let Some(id) = press["command_id"].as_str() else { return };
                (meta, json!({"type":"initial.press","command_id":id}))
            }
            (false, Dir::In, "memory.update") => return self.done_tasks(t.at, &v["update"]),
            (false, Dir::Out, "memory.updated") if v["outcome"] == "committed" => {
                (meta, json!({"type":"initial.committed","revision":v["revision"].as_u64(),"update_id":v["update_id"].as_str()}))
            }
            (false, Dir::Out, "computer.command.results") if v["results"][0]["status"] == "succeeded" => {
                (meta, json!({"type":"initial.results","command_id":v["results"][0]["command_id"].as_str()}))
            }
            (false, Dir::Out, "session.close") => (meta, json!({"type":"initial.close"})),
            (true, Dir::In, "session.created") => {
                let s = &v["session"];
                let matched = s["history"]["id"].as_str().is_some_and(|id| Some(id) == self.resumed_history.as_ref().map(Secret::expose));
                self.push(t.at, meta, &json!({"type":"probe.echo","same_history_id":matched}));
                (Dir::In, created(s))
            }
            (true, Dir::In, "memory.history.request") => (Dir::In, history_request(&v)),
            (true, Dir::In, "session.closed" | "error") => (meta, json!({"type":kind})),
            (true, Dir::Out, "session.close") => (Dir::Out, json!({"type":"session.close"})),
            _ => return,
        };
        if let Some(id) = v["event_id"].as_str() {
            msg["event_id"] = json!(id);
        }
        self.push(t.at, dir, &msg);
    }

    fn done_tasks(&mut self, at: Instant, update: &Value) {
        let Some(id) = update["update_id"].as_str() else { return };
        let tasks = update.get("tasks").or_else(|| update.get("upsert_tasks")).and_then(Value::as_array);
        for task in tasks.into_iter().flatten() {
            if task["state"] == "done"
                && let Some(submission) = task["submission_id"].as_str()
            {
                self.meta_at(at, json!({"type":"initial.done","submission_id":submission,"update_id":id}));
            }
        }
    }
}

fn created(s: &Value) -> Value {
    let h = &s["history"];
    let mut msg = json!({"type":"session.created","session":{
        "id":s["id"].as_str(),"window_index":s["window_index"].as_u64(),"state_revision":s["state_revision"].as_u64(),
        "history":{"id":h["id"].as_str(),"number":h["number"].as_u64()}}});
    if let Some(resume) = h["resume"].as_bool() {
        msg["session"]["history"]["resume"] = json!(resume);
    }
    if let Some(items) = h["remaining_items"].as_u64() {
        msg["session"]["history"]["remaining_items"] = json!(items);
    }
    msg
}

fn history_request(v: &Value) -> Value {
    let mut msg = json!({"type":"memory.history.request","origin_revision":v["origin_revision"].as_u64(),
        "page_index":v["page_index"].as_u64()});
    if let Some(stream) = v.get("stream") {
        msg["stream"] = json!(if stream == "gzip-binary-v1" { "gzip-binary-v1" } else { "other" });
    }
    msg
}

#[test]
fn only_the_submitted_turns_post_result_commit_allows_a_cut() {
    let _lock = crate::g3::tap_lock();
    let mut trace = Trace::start();
    let send = |trace: &mut Trace, dir, msg: Value| trace.take(Tapped { at: Instant::now(), dir, text: msg.to_string() });
    let done = |id, submission| {
        json!({"type":"memory.update","update":{"update_id":id,
        "upsert_tasks":[{"state":"done","submission_id":submission,"title":"private-title"}]}})
    };
    let commit = |id| json!({"type":"memory.updated","outcome":"committed","update_id":id,"revision":101});
    send(&mut trace, Dir::Out, json!({"type":"input.text.append","event_id":"private-prompt"}));
    send(&mut trace, Dir::In, json!({"type":"input.accepted","client_event_id":"private-prompt"}));
    send(&mut trace, Dir::In, done("private-early", "private-prompt"));
    send(
        &mut trace,
        Dir::In,
        json!({"type":"computer.commands","updates":[{"op":"ready","command_id":"private-press",
        "command":{"type":"computer.press","character":"a"}}]}),
    );
    send(&mut trace, Dir::Out, json!({"type":"computer.command.results","results":[{"status":"succeeded","command_id":"private-press"}]}));
    send(&mut trace, Dir::Out, commit("private-early"));
    assert!(!trace.completed_turn(), "an early update committed late");
    send(&mut trace, Dir::In, done("private-other", "private-unrelated"));
    send(&mut trace, Dir::Out, commit("private-other"));
    assert!(!trace.completed_turn(), "a different turn finished");
    send(&mut trace, Dir::In, done("private-final", "private-prompt"));
    send(&mut trace, Dir::Out, commit("private-another"));
    assert!(!trace.completed_turn(), "the completion is still pending");
    send(&mut trace, Dir::Out, commit("private-final"));
    assert!(trace.completed_turn());
    assert!(!trace.jsonl().contains("private-"));
}

#[test]
fn opaque_fields_and_mismatched_ids_never_reach_the_recording() {
    let _lock = crate::g3::tap_lock();
    let mut trace = Trace::start();
    let mut init = portos_skydive_transport::Profile::macos_recorded().unwrap().first_run_init(1);
    init.history.resume = true;
    trace.offer(&init);
    let messages = [
        json!({"type":"session.created","event_id":"private-event","session":{"id":"private-session",
            "history":{"id":"private-other","number":1},"tools":[{"name":"private-tool"}]}}),
        json!({"type":"memory.history.request","stream":"private-unknown","data":"private-base64","page_index":"private-page"}),
        json!({"type":"error","error":{"message":"private-message"}}),
        json!({"type":"private-type","authorization":"private-token"}),
    ];
    for msg in messages {
        trace.take(Tapped { at: Instant::now(), dir: Dir::In, text: msg.to_string() });
    }
    let text = trace.jsonl();
    assert!(!text.contains("private-") && !text.contains(&init.history.id));
    assert!(trace.rec.lines.iter().any(|l| l["type"] == "probe.echo" && l["data"]["same_history_id"] == false));
}
