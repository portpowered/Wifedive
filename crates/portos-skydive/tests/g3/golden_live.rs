//! The `audio-input` and `audio-active-action` goldens run live (wire Task 24c), scored with
//! their manifests' checks through the core's evaluator, as the G3 piano gate scores its own.
//!
//! A recording's checks name things a new run cannot repeat: the account's task numbers, the
//! server's own summary of what it heard, how much the model reasons, the commands it picks. So a
//! live run scores each manifest check after these rules, and nothing else is changed:
//!
//! 1. **Task ids** (`tasks[].id`, 209 in the recordings: the account's task counter) are
//!    renumbered in the run's trace, not dropped from the checks: the run's k-th distinct task id
//!    of a source becomes the recording's k-th of that source (its first `typed` task 209, its
//!    second 212), and a task the recording has no counterpart for gets an id no check names
//!    ([`renumber`]). So `typed_task_209` and `typed_task_212` still need two typed tasks, and
//!    `spoken_task_210` and `spoken_task_211` two spoken ones.
//! 2. **Spoken request text** (`tasks[].request` on a `spoken_summary` task) gives way to the id
//!    the recording's task with that text had (then rule 1): the two recordings of the same WAV
//!    wrote `“Mic”` and `Mic`, so the server's words cannot be matched, but the k-th spoken
//!    request must still be there. Typed text is kept: the run sends it.
//! 3. **Volume floors** fall to one: a `min` above one on a reasoning-item count, and `ack_links`'
//!    `min_updates` (`all` is kept: every update is still acknowledged).
//! 4. **`command_status_by_type`** is reported, not asserted: the model picks its own commands.
//! 5. **`client_log` `input_accepted_matched`** (the recorder's own log line) is evaluated on lines
//!    derived from the trace: an `input.accepted` whose `client_event_id` is a typed input's
//!    `event_id` ([`with_client_log`]).
//! 6. **The inspect still's size** (`inspect_frame` `data.w` and `data.h`, the recorded Mac's
//!    1376×890) becomes the size this display's still has (the expected picture size): the run sends the still
//!    `geom::inspect_size` gives, in the display's aspect (wire Task 38).
//! 7. **The inspect `client_log` lines** (the reference recorder's own) are derived from the trace
//!    and the RTC writer's accepted IDRs ([`super::inspect::with_inspect_log`]). The
//!    derived still, acknowledgement and result must correlate to the same command.
//!
//! `audio-input`'s other recording, `local-echo-speech-run5`, is a pair with the reference's local
//! echo server (its checks read that server's trace and the decoded audio); it has no live form
//! here, and its RTP checks are G2's (`tests/audio.rs`).
#![allow(dead_code, unreachable_pub)]

use std::path::PathBuf;

use serde_json::{Value, json};

use super::checks::{self, Outcome, Traces};

/// A golden scenario and the real-server recording a live run is scored against.
#[derive(Clone, Copy, Debug)]
pub struct Golden {
    pub scenario: &'static str,
    pub recording: &'static str,
}

pub const AUDIO_INPUT: Golden = Golden { scenario: "audio-input", recording: "real-server-audio-replay-141" };
pub const AUDIO_ACTIVE: Golden = Golden { scenario: "audio-active-action", recording: "real-server-audio-active-submit-145" };
/// The inspect success path (`highres-143`: one 1376×890 still, `inspect` succeeded).
pub const IMAGE_INSPECTION: Golden = Golden { scenario: "image-inspection", recording: "real-server-highres-143" };

/// The two spoken requests of both scenarios, as recording 145's tasks name them.
pub const SPOKEN: [&str; 2] = ["Draw a green square in Excalidraw.", "Add the text Mic to the green square."];
/// `audio-active-action`'s two typed inputs, verbatim (its checks compare the text).
pub const ACTIVE_TYPED: [&str; 2] = ["Click at 400,300 on the screen.", "Now click at 500,300 on the screen."];

/// Whether a live run must pass a check, or only prints it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Use {
    Assert,
    Report,
}

/// A manifest check in its live form, and the rules (numbers above) that changed it.
#[derive(Clone, Debug)]
pub struct LiveCheck {
    pub id: String,
    pub check: Value,
    pub use_: Use,
    pub rules: Vec<u8>,
}

impl Golden {
    /// The scenario's folder in the private goldens (tests check `private_goldens::require()` first).
    fn dir(self) -> PathBuf {
        super::private_goldens::dir().join(self.scenario)
    }

    /// The recording's checks, from the scenario's manifest.
    pub fn checks(self) -> Vec<Value> {
        let m: Value =
            serde_json::from_str(&std::fs::read_to_string(self.dir().join("manifest.json")).unwrap_or_default()).unwrap_or_default();
        m["recordings"][self.recording]["checks"].as_array().cloned().unwrap_or_default()
    }

    /// The recorded client trace.
    pub fn trace(self) -> Vec<Value> {
        let path = self.dir().join("recordings").join(self.recording).join("client-trace.jsonl");
        std::fs::read_to_string(path).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    /// The checks in their live form.
    pub fn live_checks(self) -> Vec<LiveCheck> {
        let recorded = self.trace();
        self.checks().into_iter().map(|c| live(c, &recorded)).collect()
    }
}

/// The tasks of a trace's memory updates: each distinct id once, in order, with its first source.
fn task_ids(trace: &[Value]) -> Vec<(Value, Value)> {
    let mut seen: Vec<(Value, Value)> = Vec::new();
    for l in trace.iter().filter(|l| l["signal"] == "client_in" && l["type"] == "memory.update") {
        for t in l["data"]["update"]["tasks"].as_array().into_iter().flatten() {
            if !seen.iter().any(|(id, _)| id == &t["id"]) {
                seen.push((t["id"].clone(), t["source"].clone()));
            }
        }
    }
    seen
}

/// An id no recording has: the n-th task of a run with no counterpart in the recording.
const UNMATCHED_ID: i64 = 1_000_000;

/// Rule 1: `trace` with each task id replaced by the recording's id of the same rank among its
/// source's tasks, or by an id no check names.
pub fn renumber(trace: &[Value], recorded: &[Value]) -> Vec<Value> {
    let (theirs, ours) = (task_ids(recorded), task_ids(trace));
    let map: Vec<(Value, Value)> = ours
        .iter()
        .enumerate()
        .map(|(n, (id, source))| {
            let rank = ours[..n].iter().filter(|(_, s)| s == source).count();
            let same = theirs.iter().filter(|(_, s)| s == source).nth(rank).map(|(id, _)| id.clone());
            (id.clone(), same.unwrap_or_else(|| json!(UNMATCHED_ID + i64::try_from(n).unwrap_or(0))))
        })
        .collect();
    let mut out = trace.to_vec();
    for l in out.iter_mut().filter(|l| l["signal"] == "client_in" && l["type"] == "memory.update") {
        for t in l["data"]["update"]["tasks"].as_array_mut().into_iter().flatten() {
            if let Some((_, to)) = map.iter().find(|(from, _)| from == &t["id"]) {
                t["id"] = to.clone();
            }
        }
    }
    out
}

/// Rules 1 and 2 on one `where`; the rules applied.
fn loosen_where(w: &mut serde_json::Map<String, Value>, recorded: &[Value]) -> Vec<u8> {
    let mut rules = Vec::new();
    let (id_key, source_key, request_key) = ("data.update.tasks[].id", "data.update.tasks[].source", "data.update.tasks[].request");
    if w.get(source_key).is_some_and(|s| s == "spoken_summary")
        && let Some(text) = w.remove(request_key)
    {
        rules.push(2);
        let task = recorded
            .iter()
            .filter(|l| l["type"] == "memory.update")
            .flat_map(|l| l["data"]["update"]["tasks"].as_array().cloned().unwrap_or_default())
            .find(|t| t["source"] == "spoken_summary" && t["request"] == text);
        if let Some(t) = task {
            w.insert(id_key.into(), t["id"].clone());
        }
    }
    if w.contains_key(id_key) {
        rules.push(1);
    }
    rules
}

/// One manifest check in its live form.
fn live(mut check: Value, recorded: &[Value]) -> LiveCheck {
    let id = check["id"].as_str().unwrap_or("?").to_owned();
    let mut rules = Vec::new();
    if let Some(w) = check.get_mut("where").and_then(Value::as_object_mut) {
        rules.extend(loosen_where(w, recorded));
    }
    for step in check.get_mut("steps").and_then(Value::as_array_mut).into_iter().flatten() {
        if let Some(w) = step.get_mut("where").and_then(Value::as_object_mut) {
            rules.extend(loosen_where(w, recorded));
        }
    }
    let reasoning = check["where"].get("data.update.items[].kind").is_some_and(|k| k == "reasoning");
    if check["op"] == "count" && reasoning && check["min"].as_u64().is_some_and(|m| m > 1) {
        check["min"] = json!(1);
        rules.push(3);
    }
    if check["op"] == "ack_links" && check["min_updates"].as_u64().is_some_and(|m| m > 1) {
        check["min_updates"] = json!(1);
        rules.push(3);
    }
    if check["signal"] == "client_log" && check["kind"] == "input_accepted_matched" {
        rules.push(5);
    }
    let use_ = if check["op"] == "command_status_by_type" {
        rules.push(4);
        Use::Report
    } else {
        Use::Assert
    };
    rules.sort_unstable();
    rules.dedup();
    LiveCheck { id, check, use_, rules }
}

/// `trace` with a `client_log` `input_accepted_matched` line after each `input.accepted` that
/// answers a typed input the client sent (rule 5), unless it already has such lines (a recording).
pub fn with_client_log(trace: &[Value]) -> Vec<Value> {
    if trace.iter().any(|l| l["signal"] == "client_log") {
        return trace.to_vec();
    }
    let sent: Vec<&Value> =
        trace.iter().filter(|l| l["signal"] == "client_out" && l["type"] == "input.text.append").map(|l| &l["data"]["event_id"]).collect();
    let mut out = Vec::with_capacity(trace.len());
    for l in trace {
        out.push(l.clone());
        if sent.iter().any(|id| accepts(l, id)) {
            out.push(json!({"dt_ms": l["dt_ms"], "signal": "client_log", "kind": "input_accepted_matched",
                "data": {"client_event_id": l["data"]["client_event_id"]}}));
        }
    }
    out
}

/// Whether `l` is the server's `input.accepted` for the input the client sent as `event_id`.
pub fn accepts(l: &Value, event_id: &Value) -> bool {
    l["signal"] == "client_in" && l["type"] == "input.accepted" && &l["data"]["client_event_id"] == event_id
}

/// The ids of the `computer.inspect` commands a batch line made ready.
pub fn inspect_ids(l: &Value) -> Vec<Value> {
    if l["signal"] != "client_in" || l["type"] != "computer.commands" {
        return Vec::new();
    }
    let updates = l["data"]["updates"].as_array().into_iter().flatten();
    updates.filter(|u| u["op"] == "ready" && u["command"]["type"] == "computer.inspect").map(|u| u["command_id"].clone()).collect()
}

/// Rule 6 on one check: its `inspect_frame` size becomes the run's still size.
fn still_size(check: &mut LiveCheck, expected: portos_skydive_media::Size, measured: usize) {
    if check.check["kind"] != "inspect_frame" {
        return;
    }
    let Some(w) = check.check.get_mut("where").and_then(Value::as_object_mut) else { return };
    for (key, v) in [("data.w", expected.width), ("data.h", expected.height)] {
        if let Some(want) = w.get_mut(key) {
            *want = json!(v);
            check.rules.push(6);
        }
    }
    if check.rules.contains(&6) {
        // Every measured still must match, and the golden still needs at least one.
        check.check["min"] = json!(measured.max(1));
        check.rules.push(7);
    }
}

impl Golden {
    /// Every live check's outcome on a live run's `trace` (renumbered, rule 1; with the derived
    /// input log, rule 5).
    pub fn score(self, trace: &[Value]) -> Vec<(String, Use, Outcome)> {
        self.score_with(trace, None)
    }

    /// [`Golden::score`], and with an expected still size the inspect rules too (6 and 7).
    pub fn score_with(self, trace: &[Value], expected: Option<portos_skydive_media::Size>) -> Vec<(String, Use, Outcome)> {
        let recorded = self.trace();
        let mut trace = with_client_log(&renumber(trace, &recorded));
        if expected.is_some() {
            trace = super::inspect::with_inspect_log(&trace);
        }
        let eval = |c: &LiveCheck| checks::eval_raw(&c.check, Traces { client: &trace, server: &[] }, &json!({}));
        let mut live_checks: Vec<LiveCheck> = self.checks().into_iter().map(|c| live(c, &recorded)).collect();
        if let Some(s) = expected {
            let measured = trace.iter().filter(|l| l["signal"] == "client_log" && l["kind"] == "inspect_frame").count();
            for c in &mut live_checks {
                still_size(c, s, measured);
            }
        }
        live_checks.into_iter().map(|c| (c.id.clone(), c.use_, eval(&c))).collect()
    }
}

/// The asserted checks that failed, by id.
pub fn failed(scored: &[(String, Use, Outcome)]) -> Vec<String> {
    scored.iter().filter(|(_, u, o)| *u == Use::Assert && !o.passed()).map(|(id, _, _)| id.clone()).collect()
}
